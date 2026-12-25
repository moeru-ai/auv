//! A minimal fragmented MP4 (ISO/IEC 14496-12) writer for one H.264 track.
//!
//! Recordings are fragmented because a fragmented file stays playable up to
//! its last complete fragment when the writer dies (a killed Media Foundation
//! recorder kept 5.1 s of fMP4, while a plain MP4 lost its `moov`; see
//! `docs/ai/references/driver/2026-10-22-video-stream-first-capture-design.md`
//! §3.4). A [`Fragmenter`] writes a file: one init segment, then any number
//! of fragments that it numbers and places on one decode timeline. Samples are encoder access units muxed as-is, without
//! re-encoding, and only the boxes a single-track, video-only file needs are
//! written.
//!
//! NOTICE: samples are written in decode order with no composition offsets
//! (`ctts` / `trun` sample composition time offsets), so the stream must not
//! use B-frames. AUV's platform encoders are configured without them.
//! TODO(fmp4-composition-offsets): write composition offsets when an encoder
//! needs B-frames.

use std::fmt;

use crate::h264::{self, NalType, ParameterSets};

/// Media timescale in ticks per second: 90 kHz, so a 60 Hz frame is exactly
/// 1500 ticks. Sample durations and decode times use this unit.
pub const TIMESCALE: u32 = 90_000;

/// The decoder configuration of the single video track.
///
/// Built with [`Track::new`], which validates what the boxes need.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Track {
  width: u16,
  height: u16,
  sps: Vec<u8>,
  pps: Vec<u8>,
}

/// Why a [`Track`] could not be built.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TrackError {
  /// Width or height is zero or above 65535, which `avc1` cannot carry.
  SizeOutOfRange {
    /// The rejected width.
    width: u32,
    /// The rejected height.
    height: u32,
  },
  /// The SPS is not an SPS NAL unit or is shorter than its profile, constraint
  /// and level bytes.
  InvalidSps,
  /// The PPS is not a PPS NAL unit.
  InvalidPps,
  /// A parameter set is 64 KiB or larger, which `avcC` cannot carry.
  ParameterSetTooLarge,
}

impl fmt::Display for TrackError {
  fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    match self {
      Self::SizeOutOfRange { width, height } => write!(formatter, "track size {width}x{height} is outside 1..=65535"),
      Self::InvalidSps => formatter.write_str("track SPS is not an H.264 SPS NAL unit"),
      Self::InvalidPps => formatter.write_str("track PPS is not an H.264 PPS NAL unit"),
      Self::ParameterSetTooLarge => formatter.write_str("track parameter set is 64 KiB or larger"),
    }
  }
}

impl std::error::Error for TrackError {}

impl Track {
  /// A track of `width` x `height` pixels decoded with `parameter_sets`, as
  /// [`h264::parameter_sets`] reads them from a key frame.
  pub fn new(width: u32, height: u32, parameter_sets: ParameterSets<'_>) -> Result<Self, TrackError> {
    let ParameterSets { sps, pps } = parameter_sets;
    let size = (u16::try_from(width), u16::try_from(height));
    let (Ok(narrow_width @ 1..), Ok(narrow_height @ 1..)) = size else {
      return Err(TrackError::SizeOutOfRange { width, height });
    };
    // `h264::codec_string` checks the NAL type and the profile, constraint
    // and level bytes that `avcC` copies.
    if h264::codec_string(sps).is_none() {
      return Err(TrackError::InvalidSps);
    }
    if NalType::of(pps) != Some(NalType::PPS) {
      return Err(TrackError::InvalidPps);
    }
    if u16::try_from(sps.len()).is_err() || u16::try_from(pps.len()).is_err() {
      return Err(TrackError::ParameterSetTooLarge);
    }
    Ok(Self {
      width: narrow_width,
      height: narrow_height,
      sps: sps.to_vec(),
      pps: pps.to_vec(),
    })
  }
}

/// One sample of a fragment: an access unit in AVCC form and its duration.
#[derive(Clone, PartialEq, Eq)]
pub struct Sample {
  /// NAL units with 4-byte big-endian length prefixes.
  data: Vec<u8>,
  duration: u32,
  key: bool,
}

impl fmt::Debug for Sample {
  // The payload is elided: a key sample is hundreds of KiB.
  fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    formatter.debug_struct("Sample").field("data_len", &self.data.len()).field("duration", &self.duration).field("key", &self.key).finish()
  }
}

impl Sample {
  /// A sample from one Annex B access unit lasting `duration` ticks of
  /// [`TIMESCALE`]. It is a sync sample when the unit holds an IDR slice, so
  /// the flag cannot disagree with the bytes.
  ///
  /// SPS and PPS units are dropped because the track's `avcC` carries them.
  ///
  /// NOTICE: in-band parameter sets that differ from the track's are dropped
  /// too. A resolution or profile change needs a new init segment.
  ///
  /// # Panics
  ///
  /// If a NAL unit is 4 GiB or larger.
  pub fn from_annex_b(access_unit: &[u8], duration: u32) -> Self {
    let mut data = Vec::with_capacity(access_unit.len());
    let mut key = false;
    for unit in h264::annex_b_nal_units(access_unit) {
      match NalType::of(unit) {
        Some(NalType::SPS | NalType::PPS) => continue,
        Some(NalType::IDR) => key = true,
        _ => {}
      }
      data.extend_from_slice(&u32::try_from(unit.len()).expect("NAL unit under 4 GiB").to_be_bytes());
      data.extend_from_slice(unit);
    }
    Self {
      data,
      duration,
      key,
    }
  }
}

fn boxed(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
  let mut out = Vec::with_capacity(body.len() + 8);
  out.extend_from_slice(&u32::try_from(body.len() + 8).expect("box under 4 GiB").to_be_bytes());
  out.extend_from_slice(kind);
  out.extend_from_slice(body);
  out
}

fn full_box(kind: &[u8; 4], version: u8, flags: u32, body: &[u8]) -> Vec<u8> {
  let mut content = Vec::with_capacity(body.len() + 4);
  content.extend_from_slice(&((u32::from(version) << 24) | (flags & 0x00ff_ffff)).to_be_bytes());
  content.extend_from_slice(body);
  boxed(kind, &content)
}

/// The identity matrix of `mvhd` and `tkhd`.
const MATRIX: [u32; 9] = [0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000];

fn matrix() -> Vec<u8> {
  MATRIX.iter().flat_map(|value| value.to_be_bytes()).collect()
}

/// Writes one fragmented MP4 file: the init segment, then movie fragments
/// numbered from 1 on one decode timeline.
#[derive(Clone, Debug)]
pub struct Fragmenter {
  init_segment: Vec<u8>,
  /// `mfhd` sequence number of the next fragment.
  sequence: u32,
  /// Decode time of the next fragment's first sample, in [`TIMESCALE`] ticks.
  decode_time: u64,
}

impl Fragmenter {
  /// A writer for `track`. Write [`Fragmenter::init_segment`] before the
  /// first fragment.
  pub fn new(track: &Track) -> Self {
    Self {
      init_segment: init_segment(track),
      sequence: 1,
      decode_time: 0,
    }
  }

  /// `ftyp` + `moov`: everything a player needs before the first fragment.
  pub fn init_segment(&self) -> &[u8] {
    &self.init_segment
  }

  /// Where the next fragment starts, in [`TIMESCALE`] ticks: the durations
  /// written so far plus any gap from [`Fragmenter::skip_to`].
  pub fn decode_time(&self) -> u64 {
    self.decode_time
  }

  /// Starts the next fragment at `decode_time` instead, leaving a gap that
  /// players fill with the last picture. An earlier time is ignored: decode
  /// times never go backwards.
  pub fn skip_to(&mut self, decode_time: u64) {
    self.decode_time = self.decode_time.max(decode_time);
  }

  /// The next movie fragment, `moof` + `mdat`, holding `samples` in decode
  /// order. Advances the sequence number and the decode time past them.
  ///
  /// # Panics
  ///
  /// If the fragment is 4 GiB or larger.
  pub fn fragment(&mut self, samples: &[Sample]) -> Vec<u8> {
    let bytes = fragment(self.sequence, self.decode_time, samples);
    self.sequence = self.sequence.wrapping_add(1).max(1);
    self.decode_time += samples.iter().map(|sample| u64::from(sample.duration)).sum::<u64>();
    bytes
  }
}

/// `ftyp` + `moov`: everything a player needs before the first fragment.
fn init_segment(track: &Track) -> Vec<u8> {
  let mut ftyp = Vec::new();
  ftyp.extend_from_slice(b"iso5");
  ftyp.extend_from_slice(&512u32.to_be_bytes());
  for brand in [b"iso5", b"iso6", b"avc1", b"mp41"] {
    ftyp.extend_from_slice(brand);
  }

  let mut mvhd = Vec::new();
  mvhd.extend_from_slice(&[0; 8]); // creation, modification
  mvhd.extend_from_slice(&TIMESCALE.to_be_bytes());
  mvhd.extend_from_slice(&0u32.to_be_bytes()); // duration: fragments carry it
  mvhd.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // rate 1.0
  mvhd.extend_from_slice(&0x0100u16.to_be_bytes()); // volume 1.0
  mvhd.extend_from_slice(&[0; 10]);
  mvhd.extend_from_slice(&matrix());
  mvhd.extend_from_slice(&[0; 24]);
  mvhd.extend_from_slice(&2u32.to_be_bytes()); // next track id

  let mut tkhd = Vec::new();
  tkhd.extend_from_slice(&[0; 8]);
  tkhd.extend_from_slice(&1u32.to_be_bytes()); // track id
  tkhd.extend_from_slice(&[0; 4]);
  tkhd.extend_from_slice(&0u32.to_be_bytes()); // duration
  tkhd.extend_from_slice(&[0; 8]);
  tkhd.extend_from_slice(&[0; 8]); // layer, alternate group, volume, reserved
  tkhd.extend_from_slice(&matrix());
  // 16.16 fixed point.
  tkhd.extend_from_slice(&(u32::from(track.width) << 16).to_be_bytes());
  tkhd.extend_from_slice(&(u32::from(track.height) << 16).to_be_bytes());

  let mut mdhd = Vec::new();
  mdhd.extend_from_slice(&[0; 8]);
  mdhd.extend_from_slice(&TIMESCALE.to_be_bytes());
  mdhd.extend_from_slice(&0u32.to_be_bytes());
  mdhd.extend_from_slice(&0x55c4u16.to_be_bytes()); // language "und"
  mdhd.extend_from_slice(&[0; 2]);

  let mut hdlr = Vec::new();
  hdlr.extend_from_slice(&[0; 4]);
  hdlr.extend_from_slice(b"vide");
  hdlr.extend_from_slice(&[0; 12]);
  hdlr.extend_from_slice(b"AUV capture stream\0");

  let dref = full_box(b"dref", 0, 0, &[&1u32.to_be_bytes()[..], &full_box(b"url ", 0, 1, &[])].concat());
  let minf = boxed(
    b"minf",
    &[
      full_box(b"vmhd", 0, 1, &[0; 8]),
      boxed(b"dinf", &dref),
      stbl(track),
    ]
    .concat(),
  );
  let mdia = boxed(
    b"mdia",
    &[
      full_box(b"mdhd", 0, 0, &mdhd),
      full_box(b"hdlr", 0, 0, &hdlr),
      minf,
    ]
    .concat(),
  );
  let trak = boxed(b"trak", &[full_box(b"tkhd", 0, 3, &tkhd), mdia].concat());

  let mut trex = Vec::new();
  trex.extend_from_slice(&1u32.to_be_bytes()); // track id
  trex.extend_from_slice(&1u32.to_be_bytes()); // sample description index
  trex.extend_from_slice(&[0; 12]); // default duration, size, flags
  let mvex = boxed(b"mvex", &full_box(b"trex", 0, 0, &trex));

  let moov = boxed(b"moov", &[full_box(b"mvhd", 0, 0, &mvhd), trak, mvex].concat());
  [boxed(b"ftyp", &ftyp), moov].concat()
}

fn stbl(track: &Track) -> Vec<u8> {
  // `Track::new` checked that the SPS holds the profile, constraint and level
  // bytes and that both parameter sets fit a u16 length.
  let (profile, constraints, level) = (track.sps[1], track.sps[2], track.sps[3]);
  // configurationVersion, profile, compatibility, level, 4-byte NAL lengths,
  // one SPS.
  let mut avcc = vec![1, profile, constraints, level, 0xfc | 3, 0xe0 | 1];
  avcc.extend_from_slice(&(track.sps.len() as u16).to_be_bytes());
  avcc.extend_from_slice(&track.sps);
  avcc.push(1);
  avcc.extend_from_slice(&(track.pps.len() as u16).to_be_bytes());
  avcc.extend_from_slice(&track.pps);
  // High profiles carry the chroma format and bit depths (ISO/IEC 14496-15
  // §5.3.3.1). NOTICE(fmp4-avcc-high-420): this writes 4:2:0 8-bit, which is
  // what AUV's platform encoders emit; read them from the SPS if another chroma
  // format or bit depth appears.
  if matches!(profile, 100 | 110 | 122 | 144) {
    avcc.extend_from_slice(&[0xfc | 1, 0xf8, 0xf8, 0]);
  }

  let mut entry = Vec::new();
  entry.extend_from_slice(&[0; 6]);
  entry.extend_from_slice(&1u16.to_be_bytes()); // data reference index
  entry.extend_from_slice(&[0; 16]);
  entry.extend_from_slice(&track.width.to_be_bytes());
  entry.extend_from_slice(&track.height.to_be_bytes());
  entry.extend_from_slice(&0x0048_0000u32.to_be_bytes()); // 72 dpi
  entry.extend_from_slice(&0x0048_0000u32.to_be_bytes());
  entry.extend_from_slice(&[0; 4]);
  entry.extend_from_slice(&1u16.to_be_bytes()); // frame count
  entry.extend_from_slice(&[0; 32]); // compressor name
  entry.extend_from_slice(&0x0018u16.to_be_bytes()); // depth
  entry.extend_from_slice(&(-1i16).to_be_bytes());
  entry.extend_from_slice(&boxed(b"avcC", &avcc));
  let stsd = full_box(b"stsd", 0, 0, &[&1u32.to_be_bytes()[..], &boxed(b"avc1", &entry)].concat());

  // Fragmented files keep the sample tables empty; samples live in `trun`.
  let empty = 0u32.to_be_bytes();
  boxed(
    b"stbl",
    &[
      stsd,
      full_box(b"stts", 0, 0, &empty),
      full_box(b"stsc", 0, 0, &empty),
      full_box(b"stsz", 0, 0, &[0; 8]),
      full_box(b"stco", 0, 0, &empty),
    ]
    .concat(),
  )
}

/// One movie fragment, `moof` + `mdat`, holding `samples` in decode order.
///
/// `sequence` is the `mfhd` sequence number: start at 1 and add 1 per
/// fragment. `base_decode_time` is the decode time of the first sample in
/// [`TIMESCALE`] ticks, usually the sum of all earlier sample durations.
/// [`Fragmenter`] owns both.
fn fragment(sequence: u32, base_decode_time: u64, samples: &[Sample]) -> Vec<u8> {
  let mfhd = full_box(b"mfhd", 0, 0, &sequence.to_be_bytes());
  // default-base-is-moof: data offsets count from the start of `moof`.
  let tfhd = full_box(b"tfhd", 0, 0x02_0000, &1u32.to_be_bytes());
  let tfdt = full_box(b"tfdt", 1, 0, &base_decode_time.to_be_bytes());
  let trun_with = |data_offset: u32| {
    let mut trun = Vec::with_capacity(8 + samples.len() * 12);
    trun.extend_from_slice(&u32::try_from(samples.len()).expect("sample count").to_be_bytes());
    trun.extend_from_slice(&data_offset.to_be_bytes());
    for sample in samples {
      trun.extend_from_slice(&sample.duration.to_be_bytes());
      trun.extend_from_slice(&u32::try_from(sample.data.len()).expect("sample under 4 GiB").to_be_bytes());
      // Key: depends on nothing. Others: depend on earlier samples and are
      // not sync samples.
      let flags: u32 = if sample.key { 0x0200_0000 } else { 0x0101_0000 };
      trun.extend_from_slice(&flags.to_be_bytes());
    }
    // data offset, duration, size and flags present
    full_box(b"trun", 0, 0x0000_0001 | 0x0000_0100 | 0x0000_0200 | 0x0000_0400, &trun)
  };
  let moof_with = |data_offset: u32| {
    boxed(
      b"moof",
      &[
        mfhd.clone(),
        boxed(b"traf", &[tfhd.clone(), tfdt.clone(), trun_with(data_offset)].concat()),
      ]
      .concat(),
    )
  };
  // The `moof` size does not depend on the offset value, so measure it once
  // and point the offset just past the `mdat` header.
  let moof_len = moof_with(0).len();
  let moof = moof_with(u32::try_from(moof_len + 8).expect("moof under 4 GiB"));
  let mdat_body: Vec<u8> = samples.iter().flat_map(|sample| sample.data.iter().copied()).collect();
  [moof, boxed(b"mdat", &mdat_body)].concat()
}

#[cfg(test)]
#[path = "fmp4_test.rs"]
mod tests;
