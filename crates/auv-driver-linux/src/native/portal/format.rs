//! PipeWire stream params, built from typed SPA pod objects.
//!
//! Each builder returns the serialized pod bytes; the caller wraps them with
//! `Pod::from_bytes` for `connect` or `update_params`.

use drm_fourcc::DrmFourcc;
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
///
/// TODO(linux-dmabuf-fourcc-type): the table keeps raw `u32` fourccs, not
/// `DrmFourcc`, because `GpuCopier`, the rejected-modifier set and the PipeWire
/// tests key on them; switch together with those consumers.
pub(super) const DMABUF_FORMATS: [(VideoFormat, u32); 4] = [
  (VideoFormat::BGRx, DrmFourcc::Xrgb8888 as u32),
  (VideoFormat::BGRA, DrmFourcc::Argb8888 as u32),
  (VideoFormat::RGBx, DrmFourcc::Xbgr8888 as u32),
  (VideoFormat::RGBA, DrmFourcc::Abgr8888 as u32),
];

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
    flags: PropertyFlags::MANDATORY | PropertyFlags::DONT_FIXATE,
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
    spa::pod::property!(FormatProperties::MediaType, Id, MediaType::Video),
    spa::pod::property!(FormatProperties::MediaSubtype, Id, MediaSubtype::Raw),
    spa::pod::property!(FormatProperties::VideoFormat, formats),
    // Choice ranges list default, min, max.
    spa::pod::property!(
      FormatProperties::VideoSize,
      Choice,
      Range,
      Rectangle,
      Rectangle {
        width: 1920,
        height: 1080
      },
      Rectangle {
        width: 1,
        height: 1
      },
      Rectangle {
        width: 8192,
        height: 8192
      }
    ),
    spa::pod::property!(
      FormatProperties::VideoFramerate,
      Choice,
      Range,
      Fraction,
      Fraction { num: 0, denom: 1 },
      Fraction { num: 0, denom: 1 },
      Fraction { num: 240, denom: 1 }
    ),
    spa::pod::property!(
      FormatProperties::VideoMaxFramerate,
      Choice,
      Range,
      Fraction,
      Fraction {
        num: max_fps,
        denom: 1
      },
      Fraction { num: 1, denom: 1 },
      Fraction {
        num: max_fps,
        denom: 1
      }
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
  serialize(spa::pod::object!(
    SpaTypes::ObjectParamBuffers,
    spa::param::ParamType::Buffers,
    Property::new(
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
    Property::new(spa::sys::SPA_PARAM_BUFFERS_blocks, Value::Int(1)),
    Property::new(
      spa::sys::SPA_PARAM_BUFFERS_dataType,
      Value::Choice(ChoiceValue::Int(Choice(
        ChoiceFlags::empty(),
        ChoiceEnum::Flags {
          default: data_types,
          flags: vec![data_types],
        },
      ))),
    ),
  ))
}

/// A Meta param that asks the producer to attach `meta_type` of `size` bytes
/// to every buffer.
pub(super) fn meta_param(meta_type: u32, size: usize) -> Vec<u8> {
  serialize(spa::pod::object!(
    SpaTypes::ObjectParamMeta,
    spa::param::ParamType::Meta,
    Property::new(spa::sys::SPA_PARAM_META_type, Value::Id(Id(meta_type))),
    Property::new(spa::sys::SPA_PARAM_META_size, Value::Int(size as i32)),
  ))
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

fn serialize(object: Object) -> Vec<u8> {
  spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &Value::Object(object))
    .expect("PipeWire pod serialization should be valid")
    .0
    .into_inner()
}

#[cfg(test)]
#[path = "format_test.rs"]
mod tests;
