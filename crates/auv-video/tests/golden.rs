//! Muxes a known-good x264 stream and compares the file with a golden fMP4.
//!
//! `fixtures/testsrc2-128x72.h264` is 30 frames of FFmpeg's `testsrc2` at
//! 30 fps, High profile 4:2:0, a key frame every 10 frames, no B-frames, and
//! SPS/PPS repeated on every key frame like AUV's platform encoders:
//!
//! ```text
//! ffmpeg -f lavfi -i testsrc2=size=128x72:rate=30 -frames:v 30 -c:v libx264 \
//!   -preset veryfast -profile:v high -pix_fmt yuv420p -bf 0 -g 10 -keyint_min 10 \
//!   -sc_threshold 0 -threads 1 -x264-params repeat-headers=1:slices=1 \
//!   -bsf:v filter_units=remove_types=6 testsrc2-128x72.h264
//! ```
//!
//! `fixtures/testsrc2-128x72.mp4` is this writer's output, checked once with
//! FFmpeg: `ffprobe` reports 30 frames of 128x72 High profile H.264, and the
//! decoded frames are identical to decoding the raw stream
//! (`ffmpeg -i <file> -f framemd5 -`). Regenerate it with
//! `AUV_VIDEO_BLESS=1 cargo test -p auv-video --test golden` after an intended
//! layout change, and repeat that FFmpeg check.

use std::path::{Path, PathBuf};

use auv_video::fmp4::{self, Sample, Track};
use auv_video::h264::{self, NalType};
use mp4_atom::{Decode, Ftyp, Mdat, Moof, Moov};

const WIDTH: u32 = 128;
const HEIGHT: u32 = 72;
const FRAMES_PER_FRAGMENT: usize = 10;
/// One frame at 30 fps in ticks of [`fmp4::TIMESCALE`].
const FRAME_TICKS: u32 = fmp4::TIMESCALE / 30;

fn fixture(name: &str) -> PathBuf {
  Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join(name)
}

/// Access units in Annex B form. The fixture has one slice per picture, so
/// each VCL NAL unit closes an access unit.
fn access_units(stream: &[u8]) -> Vec<Vec<u8>> {
  let mut units = Vec::new();
  let mut current = Vec::new();
  for nal in h264::annex_b_nal_units(stream) {
    current.extend_from_slice(&[0, 0, 0, 1]);
    current.extend_from_slice(nal);
    if matches!(NalType::of(nal), Some(NalType::SLICE | NalType::IDR)) {
      units.push(std::mem::take(&mut current));
    }
  }
  assert!(current.is_empty(), "stream ends with a complete access unit");
  units
}

fn is_key(access_unit: &[u8]) -> bool {
  h264::annex_b_nal_units(access_unit).any(|nal| NalType::of(nal) == Some(NalType::IDR))
}

fn mux(stream: &[u8]) -> Vec<u8> {
  let units = access_units(stream);
  let sets = h264::parameter_sets(&units[0]).expect("first access unit carries SPS and PPS");
  let track = Track::new(WIDTH, HEIGHT, sets.sps, sets.pps).expect("valid track");
  let mut file = fmp4::init_segment(&track);
  let mut decode_time = 0;
  for (index, group) in units.chunks(FRAMES_PER_FRAGMENT).enumerate() {
    assert!(is_key(&group[0]), "every fragment starts with a key frame");
    let samples: Vec<_> = group.iter().map(|unit| Sample::from_annex_b(unit, FRAME_TICKS, is_key(unit))).collect();
    file.extend(fmp4::fragment(index as u32 + 1, decode_time, &samples));
    decode_time += u64::from(FRAME_TICKS) * group.len() as u64;
  }
  file
}

#[test]
fn muxed_x264_stream_matches_the_golden_fmp4() {
  let stream = std::fs::read(fixture("testsrc2-128x72.h264")).expect("read H.264 fixture");
  let file = mux(&stream);
  let golden_path = fixture("testsrc2-128x72.mp4");
  if std::env::var_os("AUV_VIDEO_BLESS").is_some() {
    std::fs::write(&golden_path, &file).expect("write golden fMP4");
  }
  let golden = std::fs::read(&golden_path).expect("read golden fMP4");
  assert!(file == golden, "fMP4 output differs from {}", golden_path.display());
}

#[test]
fn muxed_x264_stream_decodes_back_to_its_access_units() {
  let stream = std::fs::read(fixture("testsrc2-128x72.h264")).expect("read H.264 fixture");
  let units = access_units(&stream);
  assert_eq!(units.len(), 30);
  let file = mux(&stream);
  let buf = &mut std::io::Cursor::new(&file[..]);

  Ftyp::decode(buf).expect("ftyp");
  let moov = Moov::decode(buf).expect("moov");
  let sets = h264::parameter_sets(&units[0]).unwrap();
  assert_eq!(h264::codec_string(sets.sps).as_deref(), Some("avc1.64000a"));
  let mp4_atom::Codec::Avc1(avc1) = &moov.trak[0].mdia.minf.stbl.stsd.codecs[0] else {
    panic!("avc1 sample entry");
  };
  assert_eq!(avc1.avcc.sequence_parameter_sets, vec![sets.sps.to_vec()]);

  // Walk every fragment and rebuild the access units from `trun` sizes and
  // AVCC length prefixes, without the writer's help.
  let mut decoded = Vec::new();
  let mut decode_time = 0;
  for sequence in 1..=3 {
    let moof = Moof::decode(buf).expect("moof");
    let mdat = Mdat::decode(buf).expect("mdat");
    assert_eq!(moof.mfhd.sequence_number, sequence);
    let traf = &moof.traf[0];
    assert_eq!(traf.tfdt.as_ref().unwrap().base_media_decode_time, decode_time);
    let mut rest = &mdat.data[..];
    for entry in traf.trun[0].samples.iter() {
      let (sample, tail) = rest.split_at(entry.size.unwrap() as usize);
      rest = tail;
      let mut nals = Vec::new();
      let mut avcc = sample;
      while !avcc.is_empty() {
        let (length, tail) = avcc.split_at(4);
        let (nal, tail) = tail.split_at(u32::from_be_bytes(length.try_into().unwrap()) as usize);
        nals.push(nal.to_vec());
        avcc = tail;
      }
      let key = entry.flags.unwrap() == 0x0200_0000;
      decoded.push((key, nals));
      decode_time += u64::from(entry.duration.unwrap());
    }
    assert!(rest.is_empty(), "trun sizes cover mdat");
  }
  assert_eq!(buf.position() as usize, file.len(), "three fragments end the file");

  let expected: Vec<_> = units
    .iter()
    .map(|unit| {
      let nals = h264::annex_b_nal_units(unit)
        .filter(|nal| !matches!(NalType::of(nal), Some(NalType::SPS | NalType::PPS)))
        .map(<[u8]>::to_vec)
        .collect();
      (is_key(unit), nals)
    })
    .collect();
  assert_eq!(decoded, expected);
  assert_eq!(decoded.iter().enumerate().filter(|(_, (key, _))| *key).map(|(index, _)| index).collect::<Vec<_>>(), [0, 10, 20]);
}
