//! PipeWire stream params, built from typed SPA pod objects.
//!
//! Each builder returns the serialized pod bytes; the caller wraps them with
//! `Pod::from_bytes` for `connect` or `update_params`.

use pipewire::spa;
use spa::param::format::{FormatProperties, MediaSubtype, MediaType};
use spa::param::video::VideoFormat;
use spa::pod::{ChoiceValue, Object, Pod, Property, PropertyFlags, Value};
use spa::utils::{Choice, ChoiceEnum, ChoiceFlags, Fraction, Id, Rectangle, SpaTypes};

/// Raw video formats a consumer accepts for SHM frames, in preference order.
/// `FrameLayout` converts each of them to RGBA.
const SHM_FORMATS: [VideoFormat; 7] = [
  VideoFormat::RGBx,
  VideoFormat::RGBA,
  VideoFormat::BGRx,
  VideoFormat::BGRA,
  VideoFormat::xRGB,
  VideoFormat::RGB,
  VideoFormat::BGR,
];

/// SPA video format -> DRM fourcc of the 32-bit formats mutter and wlroots
/// export as DMA-BUF (`drm_fourcc.h`: `XR24` is `DRM_FORMAT_XRGB8888`, whose
/// little-endian byte order is SPA `BGRx`).
pub(super) const DMABUF_FORMATS: [(VideoFormat, u32); 4] = [
  (VideoFormat::BGRx, fourcc(b"XR24")),
  (VideoFormat::BGRA, fourcc(b"AR24")),
  (VideoFormat::RGBx, fourcc(b"XB24")),
  (VideoFormat::RGBA, fourcc(b"AB24")),
];

/// DRM fourcc of a format, as `drm_fourcc.h` packs it.
const fn fourcc(code: &[u8; 4]) -> u32 {
  u32::from_le_bytes(*code)
}

/// The EnumFormat for DMA-BUF frames of `format` with any of `modifiers`,
/// capped at `max_fps` frames per second.
///
/// The modifier is MANDATORY (a producer that cannot allocate one of them
/// skips this format) and DONT_FIXATE (the producer allocates and fixates
/// it, then announces the fixated Format). Sunshine and OBS offer the same
/// shape (`pipewire.cpp:765-777`, `obs pipewire.c:343-361`).
///
/// TODO(linux-dmabuf-implicit-modifier): OBS also offers
/// `DRM_FORMAT_MOD_INVALID` (implicit modifier) when the driver imports it.
/// NVIDIA lists explicit modifiers only; add it once a Mesa host that needs
/// it is probed.
pub(super) fn dmabuf_enum_format(format: VideoFormat, modifiers: &[u64], max_fps: u32) -> Vec<u8> {
  let modifier = match modifiers {
    [modifier] => Value::Long(*modifier as i64),
    _ => Value::Choice(ChoiceValue::Long(Choice(
      ChoiceFlags::empty(),
      ChoiceEnum::Enum {
        default: modifiers.first().map_or(0, |modifier| *modifier as i64),
        alternatives: modifiers.iter().map(|modifier| *modifier as i64).collect(),
      },
    ))),
  };
  let mut properties = video_properties(Value::Id(Id(format.as_raw())), max_fps);
  properties.push(Property {
    key: spa::sys::SPA_FORMAT_VIDEO_modifier,
    // NOTICE: libspa 0.10 gates `PropertyFlags::DONT_FIXATE` behind its
    // `v0_3_33` feature, so the flag comes from the sys constant.
    flags: PropertyFlags::MANDATORY | PropertyFlags::from_bits_retain(spa::sys::SPA_POD_PROP_FLAG_DONT_FIXATE),
    value: modifier,
  });
  serialize(Object {
    type_: SpaTypes::ObjectParamFormat.as_raw(),
    id: spa::param::ParamType::EnumFormat.as_raw(),
    properties,
  })
}

/// The EnumFormat param for raw video in mapped memory (no DMA-BUF
/// modifier), capped at `max_fps` frames per second. It is offered after the
/// DMA-BUF formats, as the fallback.
pub(super) fn shm_enum_format(max_fps: u32) -> Vec<u8> {
  let formats = Value::Choice(ChoiceValue::Id(Choice(
    ChoiceFlags::empty(),
    ChoiceEnum::Enum {
      default: Id(SHM_FORMATS[0].as_raw()),
      alternatives: SHM_FORMATS.iter().map(|format| Id(format.as_raw())).collect(),
    },
  )));
  serialize(Object {
    type_: SpaTypes::ObjectParamFormat.as_raw(),
    id: spa::param::ParamType::EnumFormat.as_raw(),
    properties: video_properties(formats, max_fps),
  })
}

/// Media type, subtype, formats, size and frame-rate properties of a raw
/// video EnumFormat.
///
/// `framerate` 0/1 asks for a variable, damage-driven rate, as
/// xdg-desktop-portal-wlr, OBS and Sunshine negotiate it; `maxFramerate`
/// carries the cap.
fn video_properties(formats: Value, max_fps: u32) -> Vec<Property> {
  let max_fps = max_fps.max(1);
  vec![
    property(FormatProperties::MediaType.as_raw(), Value::Id(Id(MediaType::Video.as_raw()))),
    property(FormatProperties::MediaSubtype.as_raw(), Value::Id(Id(MediaSubtype::Raw.as_raw()))),
    property(FormatProperties::VideoFormat.as_raw(), formats),
    property(
      FormatProperties::VideoSize.as_raw(),
      Value::Choice(ChoiceValue::Rectangle(Choice(
        ChoiceFlags::empty(),
        ChoiceEnum::Range {
          default: Rectangle {
            width: 1920,
            height: 1080,
          },
          min: Rectangle {
            width: 1,
            height: 1,
          },
          max: Rectangle {
            width: 8192,
            height: 8192,
          },
        },
      ))),
    ),
    property(
      FormatProperties::VideoFramerate.as_raw(),
      Value::Choice(ChoiceValue::Fraction(Choice(
        ChoiceFlags::empty(),
        ChoiceEnum::Range {
          default: Fraction { num: 0, denom: 1 },
          min: Fraction { num: 0, denom: 1 },
          max: Fraction { num: 240, denom: 1 },
        },
      ))),
    ),
    property(
      FormatProperties::VideoMaxFramerate.as_raw(),
      Value::Choice(ChoiceValue::Fraction(Choice(
        ChoiceFlags::empty(),
        ChoiceEnum::Range {
          default: Fraction {
            num: max_fps,
            denom: 1,
          },
          min: Fraction { num: 1, denom: 1 },
          max: Fraction {
            num: max_fps,
            denom: 1,
          },
        },
      ))),
    ),
  ]
}

/// The Buffers param for the negotiated memory: `SPA_DATA_DmaBuf`, or
/// `SPA_DATA_MemFd` / `SPA_DATA_MemPtr` for SHM. The producer picks the
/// buffer count inside the range.
pub(super) fn buffers_param(dmabuf: bool) -> Vec<u8> {
  let data_types = if dmabuf {
    1 << spa::sys::SPA_DATA_DmaBuf
  } else {
    (1 << spa::sys::SPA_DATA_MemFd) | (1 << spa::sys::SPA_DATA_MemPtr)
  };
  serialize(Object {
    type_: SpaTypes::ObjectParamBuffers.as_raw(),
    id: spa::param::ParamType::Buffers.as_raw(),
    properties: vec![
      property(
        spa::sys::SPA_PARAM_BUFFERS_buffers,
        Value::Choice(ChoiceValue::Int(Choice(
          ChoiceFlags::empty(),
          ChoiceEnum::Range {
            default: 4,
            min: 2,
            max: 16,
          },
        ))),
      ),
      property(spa::sys::SPA_PARAM_BUFFERS_blocks, Value::Int(1)),
      property(
        spa::sys::SPA_PARAM_BUFFERS_dataType,
        Value::Choice(ChoiceValue::Int(Choice(
          ChoiceFlags::empty(),
          ChoiceEnum::Flags {
            default: data_types,
            flags: vec![data_types],
          },
        ))),
      ),
    ],
  })
}

/// A Meta param that asks the producer to attach `meta_type` of `size` bytes
/// to every buffer.
pub(super) fn meta_param(meta_type: u32, size: usize) -> Vec<u8> {
  serialize(Object {
    type_: SpaTypes::ObjectParamMeta.as_raw(),
    id: spa::param::ParamType::Meta.as_raw(),
    properties: vec![
      property(spa::sys::SPA_PARAM_META_type, Value::Id(Id(meta_type))),
      property(spa::sys::SPA_PARAM_META_size, Value::Int(size as i32)),
    ],
  })
}

/// What a fixated Format says about the DMA-BUF modifier.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum FormatModifier {
  /// No modifier: SHM frames.
  None,
  /// One modifier: DMA-BUF frames with that layout.
  Fixated(u64),
  /// The producer left a choice of modifiers open for the consumer to fixate.
  Open(Vec<u64>),
}

/// Reads the modifier property of a negotiated Format.
pub(super) fn format_modifier(param: &Pod) -> FormatModifier {
  let Ok((_, Value::Object(object))) = spa::pod::deserialize::PodDeserializer::deserialize_any_from(param.as_bytes()) else {
    return FormatModifier::None;
  };
  let Some(property) = object.properties.iter().find(|property| property.key == spa::sys::SPA_FORMAT_VIDEO_modifier) else {
    return FormatModifier::None;
  };
  match &property.value {
    Value::Long(modifier) => FormatModifier::Fixated(*modifier as u64),
    Value::Choice(ChoiceValue::Long(Choice(_, ChoiceEnum::Enum { alternatives, .. }))) if alternatives.len() > 1 => {
      FormatModifier::Open(alternatives.iter().map(|modifier| *modifier as u64).collect())
    }
    Value::Choice(ChoiceValue::Long(Choice(_, ChoiceEnum::Enum { default, .. }))) => FormatModifier::Fixated(*default as u64),
    Value::Choice(ChoiceValue::Long(Choice(_, ChoiceEnum::None(modifier)))) => FormatModifier::Fixated(*modifier as u64),
    _ => FormatModifier::None,
  }
}

fn property(key: u32, value: Value) -> Property {
  Property {
    key,
    flags: PropertyFlags::empty(),
    value,
  }
}

fn serialize(object: Object) -> Vec<u8> {
  spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &Value::Object(object))
    .expect("PipeWire pod serialization should be valid")
    .0
    .into_inner()
}

#[cfg(test)]
#[path = "format_test.rs"]
mod tests;
