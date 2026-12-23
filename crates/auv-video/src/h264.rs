//! H.264 (ISO/IEC 14496-10) Annex B bitstream helpers.
//!
//! An Annex B byte stream separates NAL units with `00 00 01` or
//! `00 00 00 01` start codes. AUV encoders emit one access unit per chunk in
//! this form, and key chunks start with their SPS and PPS.

/// The `nal_unit_type` of an H.264 NAL unit: the low five bits of its header
/// byte (ISO/IEC 14496-10 Table 7-1).
///
/// Only the types AUV inspects have named constants; any other value is still
/// representable through [`NalType::value`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NalType(u8);

impl NalType {
  /// Coded slice of a non-IDR picture.
  pub const SLICE: Self = Self(1);
  /// Coded slice of an IDR picture: a key frame.
  pub const IDR: Self = Self(5);
  /// Sequence parameter set.
  pub const SPS: Self = Self(7);
  /// Picture parameter set.
  pub const PPS: Self = Self(8);

  /// The type of `unit`, read from its header byte. `None` for an empty unit.
  pub fn of(unit: &[u8]) -> Option<Self> {
    unit.first().map(|header| Self(header & 0x1f))
  }

  /// The raw `nal_unit_type`, `0..=31`.
  pub fn value(self) -> u8 {
    self.0
  }
}

/// The NAL units of an Annex B byte stream, without their start codes.
///
/// Bytes before the first start code are skipped. Trailing zero bytes of a
/// unit are dropped: they are either the leading zero of a 4-byte start code
/// or `trailing_zero_8bits` (Annex B.1), and a NAL unit itself always ends with
/// a non-zero byte (its `rbsp_stop_one_bit`). Empty units are skipped.
pub fn annex_b_nal_units(data: &[u8]) -> impl Iterator<Item = &[u8]> {
  let mut rest = find_start_code(data).map(|index| &data[index + 3..]);
  std::iter::from_fn(move || {
    loop {
      let current = rest?;
      let (unit, next) = match find_start_code(current) {
        Some(index) => (&current[..index], Some(&current[index + 3..])),
        None => (current, None),
      };
      rest = next;
      let end = unit.iter().rposition(|&byte| byte != 0).map_or(0, |last| last + 1);
      if end > 0 {
        return Some(&unit[..end]);
      }
    }
  })
}

/// Index of the first `00 00 01` in `data`.
fn find_start_code(data: &[u8]) -> Option<usize> {
  data.windows(3).position(|window| window == [0, 0, 1])
}

/// The SPS and PPS NAL units of an access unit, without start codes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParameterSets<'a> {
  /// The sequence parameter set; its first byte is the NAL header.
  pub sps: &'a [u8],
  /// The picture parameter set; its first byte is the NAL header.
  pub pps: &'a [u8],
}

/// The first SPS and the first PPS of an Annex B access unit, or `None` when
/// either is missing.
///
/// NOTICE: a stream with several SPS/PPS ids, or an SPS extension (type 13),
/// keeps only the first of each. AUV's platform encoders emit one of each per
/// key frame; revisit when an encoder emits more.
pub fn parameter_sets(data: &[u8]) -> Option<ParameterSets<'_>> {
  let mut sps = None;
  let mut pps = None;
  for unit in annex_b_nal_units(data) {
    match NalType::of(unit) {
      Some(NalType::SPS) if sps.is_none() => sps = Some(unit),
      Some(NalType::PPS) if pps.is_none() => pps = Some(unit),
      _ => {}
    }
    if let (Some(sps), Some(pps)) = (sps, pps) {
      return Some(ParameterSets { sps, pps });
    }
  }
  None
}

/// `access_unit` with the SPS and PPS of `sequence_header` in front, unless it
/// already carries both or `sequence_header` lacks them.
///
/// An encoder that sends its parameter sets only out of band (Media
/// Foundation's `MF_MT_MPEG_SEQUENCE_HEADER`, in Annex B form) uses this to
/// make every key chunk decodable on its own. `sequence_header` is prepended
/// whole, start codes included.
pub fn prepend_parameter_sets(access_unit: Vec<u8>, sequence_header: &[u8]) -> Vec<u8> {
  if parameter_sets(&access_unit).is_some() || parameter_sets(sequence_header).is_none() {
    return access_unit;
  }
  let mut data = Vec::with_capacity(sequence_header.len() + access_unit.len());
  data.extend_from_slice(sequence_header);
  data.extend_from_slice(&access_unit);
  data
}

/// The RFC 6381 / WebCodecs codec string of an SPS NAL unit, `avc1.PPCCLL`
/// (profile, constraint flags, level in hex), for example `avc1.64002a`.
///
/// `None` when `sps` is not an SPS or is too short to hold those three bytes.
pub fn codec_string(sps: &[u8]) -> Option<String> {
  match sps {
    [_, profile, constraints, level, ..] if NalType::of(sps) == Some(NalType::SPS) => {
      Some(format!("avc1.{profile:02x}{constraints:02x}{level:02x}"))
    }
    _ => None,
  }
}

#[cfg(test)]
#[path = "h264_test.rs"]
mod tests;
