use super::*;

const SPS: [u8; 6] = [0x67, 0x64, 0x00, 0x2a, 0xac, 0x2b];
const PPS: [u8; 3] = [0x68, 0xee, 0x3c];
const IDR: [u8; 4] = [0x65, 0x88, 0x80, 0x40];

fn key_chunk() -> Vec<u8> {
  // VideoToolbox output converted to Annex B: 4-byte start codes, then a
  // 3-byte one.
  [
    &[0, 0, 0, 1][..],
    &SPS,
    &[0, 0, 0, 1],
    &PPS,
    &[0, 0, 1],
    &IDR,
  ]
  .concat()
}

#[test]
fn annex_b_splits_three_and_four_byte_start_codes() {
  let data = key_chunk();
  let units: Vec<_> = annex_b_nal_units(&data).collect();
  assert_eq!(units, vec![&SPS[..], &PPS[..], &IDR[..]]);
}

#[test]
fn annex_b_skips_leading_bytes_trailing_zeros_and_empty_units() {
  let data = [
    &[0xff, 0, 0, 1][..],
    &PPS,
    &[0, 0],
    &[0, 0, 0, 1],
    &[0, 0, 1],
    &IDR,
    &[0, 0],
  ]
  .concat();
  let units: Vec<_> = annex_b_nal_units(&data).collect();
  assert_eq!(units, vec![&PPS[..], &IDR[..]]);
  assert_eq!(annex_b_nal_units(&IDR).count(), 0, "no start code, no units");
}

#[test]
fn nal_type_reads_the_low_five_header_bits() {
  assert_eq!(NalType::of(&SPS), Some(NalType::SPS));
  assert_eq!(NalType::of(&PPS), Some(NalType::PPS));
  assert_eq!(NalType::of(&IDR), Some(NalType::IDR));
  assert_eq!(NalType::of(&[0x41, 0x9a]), Some(NalType::SLICE));
  assert_eq!(NalType::of(&[0x09, 0xf0]).map(NalType::value), Some(9));
  assert_eq!(NalType::of(&[]), None);
}

#[test]
fn parameter_sets_come_from_the_key_chunk() {
  let data = key_chunk();
  let sets = parameter_sets(&data).expect("key chunk carries SPS and PPS");
  assert_eq!(sets.sps, &SPS[..]);
  assert_eq!(sets.pps, &PPS[..]);
  assert_eq!(parameter_sets(&[0, 0, 0, 1, 0x41, 0x9a]), None);
  assert_eq!(parameter_sets(&[&[0, 0, 1][..], &SPS].concat()), None, "an SPS alone is not enough");
}

#[test]
fn codec_string_is_profile_constraints_level() {
  assert_eq!(codec_string(&SPS).as_deref(), Some("avc1.64002a"));
  assert_eq!(codec_string(&PPS), None);
  assert_eq!(codec_string(&SPS[..3]), None, "too short for the level byte");
}

#[test]
fn a_key_chunk_without_parameter_sets_gets_the_sequence_header_in_front() {
  let header = [&[0, 0, 0, 1][..], &SPS, &[0, 0, 0, 1], &PPS].concat();
  let idr_only = [&[0, 0, 0, 1][..], &IDR].concat();
  let chunk = prepend_parameter_sets(idr_only.clone(), &header);
  assert_eq!(annex_b_nal_units(&chunk).collect::<Vec<_>>(), vec![&SPS[..], &PPS[..], &IDR[..]]);
  // A chunk that already carries them, or a header without them, is left alone.
  assert_eq!(prepend_parameter_sets(key_chunk(), &header), key_chunk());
  assert_eq!(prepend_parameter_sets(idr_only.clone(), &[]), idr_only);
}
