// The box assertions decode with `mp4-atom`, an independent ISO BMFF parser,
// so a writer bug cannot hide behind a test helper that shares its layout
// assumptions.
use mp4_atom::{Codec, Decode, Ftyp, Mdat, Moof, Moov};

use super::*;

const SPS: [u8; 6] = [0x67, 0x64, 0x00, 0x2a, 0xac, 0x2b];
const PPS: [u8; 3] = [0x68, 0xee, 0x3c];

fn track() -> Track {
  Track::new(
    1920,
    948,
    ParameterSets {
      sps: &SPS,
      pps: &PPS,
    },
  )
  .expect("valid track")
}

#[test]
fn track_rejects_what_the_boxes_cannot_carry() {
  assert_eq!(
    Track::new(
      0,
      948,
      ParameterSets {
        sps: &SPS,
        pps: &PPS
      }
    ),
    Err(TrackError::SizeOutOfRange {
      width: 0,
      height: 948
    })
  );
  assert_eq!(
    Track::new(
      1920,
      65_536,
      ParameterSets {
        sps: &SPS,
        pps: &PPS
      }
    ),
    Err(TrackError::SizeOutOfRange {
      width: 1920,
      height: 65_536
    })
  );
  // ROOT CAUSE:
  //
  // If the SPS was shorter than four bytes, the writer indexed `sps[1..=3]`
  // and panicked, because only the caller's order of checks kept it safe.
  //
  // Before the fix, `Track` was a plain struct with public fields.
  // The fix validates in `Track::new`, so the writer never sees a short SPS.
  assert_eq!(
    Track::new(
      1920,
      948,
      ParameterSets {
        sps: &SPS[..3],
        pps: &PPS
      }
    ),
    Err(TrackError::InvalidSps)
  );
  assert_eq!(
    Track::new(
      1920,
      948,
      ParameterSets {
        sps: &PPS,
        pps: &PPS
      }
    ),
    Err(TrackError::InvalidSps)
  );
  assert_eq!(
    Track::new(
      1920,
      948,
      ParameterSets {
        sps: &SPS,
        pps: &SPS
      }
    ),
    Err(TrackError::InvalidPps)
  );
  let huge_pps = [&PPS[..], &vec![0x11; 65_536]].concat();
  assert_eq!(
    Track::new(
      1920,
      948,
      ParameterSets {
        sps: &SPS,
        pps: &huge_pps
      }
    ),
    Err(TrackError::ParameterSetTooLarge)
  );
}

#[test]
fn init_segment_decodes_to_one_avc1_track_with_the_parameter_sets() {
  let init = init_segment(&track());
  let buf = &mut std::io::Cursor::new(&init[..]);

  let ftyp = Ftyp::decode(buf).expect("ftyp");
  assert_eq!(ftyp.major_brand, b"iso5".into());
  let moov = Moov::decode(buf).expect("moov");
  assert_eq!(buf.position() as usize, init.len(), "ftyp and moov cover the init segment");

  assert_eq!(moov.mvhd.timescale, TIMESCALE);
  let mvex = moov.mvex.expect("fragmented files need mvex");
  assert_eq!(mvex.trex.len(), 1);
  assert_eq!(mvex.trex[0].track_id, 1);

  let [trak] = &moov.trak[..] else {
    panic!("one track, got {}", moov.trak.len());
  };
  assert_eq!(trak.tkhd.track_id, 1);
  assert_eq!((trak.tkhd.width.integer(), trak.tkhd.height.integer()), (1920, 948));
  assert_eq!(trak.mdia.mdhd.timescale, TIMESCALE);
  assert_eq!(trak.mdia.hdlr.handler, b"vide".into());

  let stbl = &trak.mdia.minf.stbl;
  assert!(stbl.stts.entries.is_empty() && stbl.stsc.entries.is_empty(), "samples live in trun");
  let [Codec::Avc1(avc1)] = &stbl.stsd.codecs[..] else {
    panic!("one avc1 sample entry, got {:?}", stbl.stsd.codecs);
  };
  assert_eq!((avc1.visual.width, avc1.visual.height), (1920, 948));
  let avcc = &avc1.avcc;
  assert_eq!((avcc.avc_profile_indication, avcc.profile_compatibility, avcc.avc_level_indication), (0x64, 0x00, 0x2a));
  assert_eq!(avcc.length_size, 4);
  assert_eq!(avcc.sequence_parameter_sets, vec![SPS.to_vec()]);
  assert_eq!(avcc.picture_parameter_sets, vec![PPS.to_vec()]);
  let ext = avcc.ext.as_ref().expect("High profile carries the avcC extension");
  assert_eq!((ext.chroma_format, ext.bit_depth_luma, ext.bit_depth_chroma), (1, 8, 8));
}

#[test]
fn init_segment_omits_the_avcc_extension_below_high_profile() {
  let main_sps = [0x67, 0x4d, 0x40, 0x1f, 0xe9];
  let init = init_segment(
    &Track::new(
      640,
      480,
      ParameterSets {
        sps: &main_sps,
        pps: &PPS,
      },
    )
    .expect("valid track"),
  );
  let buf = &mut std::io::Cursor::new(&init[..]);
  Ftyp::decode(buf).expect("ftyp");
  let moov = Moov::decode(buf).expect("moov");
  let Codec::Avc1(avc1) = &moov.trak[0].mdia.minf.stbl.stsd.codecs[0] else {
    panic!("avc1 sample entry");
  };
  assert_eq!(avc1.avcc.avc_profile_indication, 0x4d);
  assert_eq!(avc1.avcc.ext, None);
}

#[test]
fn fragment_decodes_with_the_data_offset_at_the_samples_in_mdat() {
  let samples = [
    Sample::from_annex_b(&[0, 0, 0, 1, 0x65, 0x88], 1500),
    Sample::from_annex_b(&[0, 0, 1, 0x41, 0x9a, 0x01], 1501),
  ];
  let fragment = fragment(7, 90_000, &samples);
  let buf = &mut std::io::Cursor::new(&fragment[..]);

  let moof = Moof::decode(buf).expect("moof");
  let mdat_start = buf.position() as usize;
  let mdat = Mdat::decode(buf).expect("mdat");
  assert_eq!(buf.position() as usize, fragment.len(), "moof and mdat cover the fragment");

  assert_eq!(moof.mfhd.sequence_number, 7);
  let [traf] = &moof.traf[..] else {
    panic!("one traf, got {}", moof.traf.len());
  };
  assert_eq!(traf.tfhd.track_id, 1);
  assert!(traf.tfhd.default_base_is_moof);
  assert_eq!(traf.tfdt.as_ref().map(|tfdt| tfdt.base_media_decode_time), Some(90_000));

  let [trun] = &traf.trun[..] else {
    panic!("one trun, got {}", traf.trun.len());
  };
  let entries: Vec<_> = trun.samples.iter().map(|entry| (entry.duration, entry.size, entry.flags)).collect();
  assert_eq!(
    entries,
    [
      (Some(1500), Some(6), Some(0x0200_0000)),
      (Some(1501), Some(7), Some(0x0101_0000)),
    ]
  );
  // default-base-is-moof: the offset counts from the first byte of `moof`,
  // which is the first byte of the fragment.
  let data_offset = usize::try_from(trun.data_offset.expect("data offset present")).unwrap();
  assert_eq!(data_offset, mdat_start + 8, "offset points past the mdat header");
  assert_eq!(&fragment[data_offset..], &mdat.data[..]);
  assert_eq!(mdat.data, [0, 0, 0, 2, 0x65, 0x88, 0, 0, 0, 3, 0x41, 0x9a, 0x01]);
}

#[test]
fn sample_drops_parameter_sets_and_length_prefixes_units() {
  let annex_b = [
    &[0, 0, 0, 1][..],
    &SPS,
    &[0, 0, 0, 1],
    &PPS,
    &[0, 0, 1, 0x65, 0x88, 0x80],
  ]
  .concat();
  let sample = Sample::from_annex_b(&annex_b, 1500);
  assert_eq!(sample.data, [0, 0, 0, 3, 0x65, 0x88, 0x80]);
}

#[test]
fn a_sample_is_a_sync_sample_exactly_when_it_holds_an_idr_slice() {
  assert!(Sample::from_annex_b(&[0, 0, 1, 0x65, 0x88], 1500).key);
  assert!(!Sample::from_annex_b(&[0, 0, 1, 0x41, 0x9a], 1500).key);
  // Parameter sets alone do not make a key frame.
  let sets = [
    &[0, 0, 1][..],
    &SPS,
    &[0, 0, 1],
    &PPS,
    &[0, 0, 1, 0x41, 0x9a],
  ]
  .concat();
  assert!(!Sample::from_annex_b(&sets, 1500).key);
}

#[test]
fn fragmenter_numbers_fragments_from_one_on_one_decode_timeline() {
  let mut writer = Fragmenter::new(&track());
  assert_eq!(writer.init_segment(), &init_segment(&track())[..]);
  let samples = [
    Sample::from_annex_b(&[0, 0, 1, 0x65, 0x88], 1500),
    Sample::from_annex_b(&[0, 0, 1, 0x41, 0x9a], 1501),
  ];

  let first = Moof::decode(&mut std::io::Cursor::new(writer.fragment(&samples))).expect("moof");
  assert_eq!(writer.decode_time(), 3001);
  // A gap moves the timeline forward; an earlier time does not move it back.
  writer.skip_to(10_000);
  writer.skip_to(5_000);
  let second = Moof::decode(&mut std::io::Cursor::new(writer.fragment(&samples[..1]))).expect("moof");

  assert_eq!(first.mfhd.sequence_number, 1);
  assert_eq!(second.mfhd.sequence_number, 2);
  let base = |moof: &Moof| moof.traf[0].tfdt.as_ref().map(|tfdt| tfdt.base_media_decode_time);
  assert_eq!(base(&first), Some(0));
  assert_eq!(base(&second), Some(10_000));
  assert_eq!(writer.decode_time(), 11_500);
}

#[test]
fn sample_debug_reports_the_payload_size_without_its_bytes() {
  let mut access_unit = vec![0, 0, 0, 1, 0x65];
  access_unit.extend([0xab; 4096]);
  let debug = format!("{:?}", Sample::from_annex_b(&access_unit, 1500));
  // 4 length bytes + the 4097-byte IDR unit.
  assert!(debug.contains("data_len: 4101"), "{debug}");
  assert!(!debug.contains("171"), "the payload bytes leaked into Debug: {debug}");
}
