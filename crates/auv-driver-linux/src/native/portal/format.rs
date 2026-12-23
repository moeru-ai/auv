//! PipeWire stream params, built from typed SPA pod objects.
//!
//! Each builder returns the serialized pod bytes; the caller wraps them with
//! `Pod::from_bytes` for `connect` or `update_params`.

use pipewire::spa;
use spa::param::format::{FormatProperties, MediaSubtype, MediaType};
use spa::param::video::VideoFormat;
use spa::pod::{ChoiceValue, Object, Property, PropertyFlags, Value};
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

/// The EnumFormat param for raw video in mapped memory (no DMA-BUF
/// modifier), capped at `max_fps` frames per second.
///
/// TODO(linux-stream-dmabuf): a DMA-BUF variant with EGL-importable modifiers
/// is offered before this one once the EGL import slice lands.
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
          default: Fraction { num: 30, denom: 1 },
          min: Fraction { num: 0, denom: 1 },
          max: Fraction { num: 120, denom: 1 },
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
