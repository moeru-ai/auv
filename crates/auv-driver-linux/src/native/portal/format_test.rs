use spa::pod::Pod;

use super::*;

fn object_of(bytes: &[u8]) -> Object {
  let pod = Pod::from_bytes(bytes).expect("valid pod");
  match spa::pod::deserialize::PodDeserializer::deserialize_any_from(pod.as_bytes()) {
    Ok((_, Value::Object(object))) => object,
    other => panic!("expected an object pod, got {other:?}"),
  }
}

fn value(object: &Object, key: FormatProperties) -> &Value {
  &object.properties.iter().find(|property| property.key == key.as_raw()).unwrap_or_else(|| panic!("{key:?} is offered")).value
}

#[test]
fn shm_enum_format_is_a_raw_video_enum_format() {
  let object = object_of(&shm_enum_format(10));

  assert_eq!(object.type_, SpaTypes::ObjectParamFormat.as_raw());
  assert_eq!(object.id, spa::param::ParamType::EnumFormat.as_raw());
  assert_eq!(value(&object, FormatProperties::MediaType), &Value::Id(Id(MediaType::Video.as_raw())));
  assert_eq!(value(&object, FormatProperties::MediaSubtype), &Value::Id(Id(MediaSubtype::Raw.as_raw())));
  assert!(
    object.properties.iter().all(|property| property.key != spa::sys::SPA_FORMAT_VIDEO_modifier),
    "an SHM format must not offer a DMA-BUF modifier"
  );
}

#[test]
fn shm_enum_format_offers_every_format_the_layout_converts() {
  let object = object_of(&shm_enum_format(10));

  match value(&object, FormatProperties::VideoFormat) {
    Value::Choice(ChoiceValue::Id(Choice(
      _,
      ChoiceEnum::Enum {
        default,
        alternatives,
      },
    ))) => {
      assert_eq!(*default, Id(VideoFormat::RGBx.as_raw()));
      assert_eq!(alternatives, &SHM_FORMATS.iter().map(|format| Id(format.as_raw())).collect::<Vec<_>>());
    }
    other => panic!("unexpected formats {other:?}"),
  }
}

#[test]
fn shm_enum_format_caps_a_variable_frame_rate_at_max_fps() {
  let object = object_of(&shm_enum_format(10));

  assert_eq!(
    value(&object, FormatProperties::VideoMaxFramerate),
    &Value::Choice(ChoiceValue::Fraction(Choice(
      ChoiceFlags::empty(),
      ChoiceEnum::Range {
        default: Fraction { num: 10, denom: 1 },
        min: Fraction { num: 1, denom: 1 },
        max: Fraction { num: 10, denom: 1 },
      },
    )))
  );
  assert_eq!(
    value(&object, FormatProperties::VideoFramerate),
    &Value::Choice(ChoiceValue::Fraction(Choice(
      ChoiceFlags::empty(),
      ChoiceEnum::Range {
        default: Fraction { num: 0, denom: 1 },
        min: Fraction { num: 0, denom: 1 },
        max: Fraction { num: 240, denom: 1 },
      },
    )))
  );
}

#[test]
fn a_zero_frame_rate_cap_is_raised_to_one() {
  let object = object_of(&shm_enum_format(0));

  match value(&object, FormatProperties::VideoMaxFramerate) {
    Value::Choice(ChoiceValue::Fraction(Choice(_, ChoiceEnum::Range { max, .. }))) => assert_eq!(*max, Fraction { num: 1, denom: 1 }),
    other => panic!("unexpected maxFramerate {other:?}"),
  }
}

fn object_value(object: &Object, key: u32) -> &Value {
  &object.properties.iter().find(|property| property.key == key).unwrap_or_else(|| panic!("property {key} is set")).value
}

fn buffer_data_types(dmabuf: bool) -> i32 {
  match object_value(&object_of(&buffers_param(dmabuf)), spa::sys::SPA_PARAM_BUFFERS_dataType) {
    Value::Choice(ChoiceValue::Int(Choice(_, ChoiceEnum::Flags { default, .. }))) => *default,
    other => panic!("unexpected dataType {other:?}"),
  }
}

#[test]
fn shm_buffers_param_accepts_only_mapped_memory() {
  assert_eq!(object_of(&buffers_param(false)).type_, SpaTypes::ObjectParamBuffers.as_raw());
  assert_eq!(buffer_data_types(false), (1 << spa::sys::SPA_DATA_MemFd) | (1 << spa::sys::SPA_DATA_MemPtr));
}

#[test]
fn dmabuf_buffers_param_accepts_only_dmabuf() {
  assert_eq!(buffer_data_types(true), 1 << spa::sys::SPA_DATA_DmaBuf);
}

fn modifier_property(object: &Object) -> &Property {
  object.properties.iter().find(|property| property.key == spa::sys::SPA_FORMAT_VIDEO_modifier).expect("a modifier is offered")
}

#[test]
fn dmabuf_enum_format_offers_its_modifiers_for_the_producer_to_fixate() {
  let object = object_of(&dmabuf_enum_format(VideoFormat::BGRx, &[0x0300_0000_0060_6014, 0], 30));

  assert_eq!(value(&object, FormatProperties::VideoFormat), &Value::Id(Id(VideoFormat::BGRx.as_raw())));
  let modifier = modifier_property(&object);
  assert!(modifier.flags.contains(PropertyFlags::MANDATORY), "a producer without these modifiers must skip the format");
  assert_eq!(modifier.flags.bits() & spa::sys::SPA_POD_PROP_FLAG_DONT_FIXATE, spa::sys::SPA_POD_PROP_FLAG_DONT_FIXATE);
  assert_eq!(
    modifier.value,
    Value::Choice(ChoiceValue::Long(Choice(
      ChoiceFlags::empty(),
      ChoiceEnum::Enum {
        default: 0x0300_0000_0060_6014,
        alternatives: vec![0x0300_0000_0060_6014, 0],
      },
    )))
  );
}

#[test]
fn dmabuf_enum_format_offers_a_single_modifier_as_a_plain_value() {
  let object = object_of(&dmabuf_enum_format(VideoFormat::BGRA, &[0], 30));

  assert_eq!(modifier_property(&object).value, Value::Long(0));
}

#[test]
fn dmabuf_formats_map_to_their_drm_fourcc() {
  // `DRM_FORMAT_XRGB8888` and `DRM_FORMAT_ABGR8888` from `drm_fourcc.h`.
  assert!(DMABUF_FORMATS.contains(&(VideoFormat::BGRx, 0x3432_5258)));
  assert!(DMABUF_FORMATS.contains(&(VideoFormat::RGBA, 0x3432_4241)));
}

fn format_with_modifier(modifier: Option<Value>) -> Vec<u8> {
  let mut properties = vec![Property {
    key: FormatProperties::MediaType.as_raw(),
    flags: PropertyFlags::empty(),
    value: Value::Id(Id(MediaType::Video.as_raw())),
  }];
  properties.extend(modifier.map(|value| Property {
    key: spa::sys::SPA_FORMAT_VIDEO_modifier,
    flags: PropertyFlags::MANDATORY,
    value,
  }));
  serialize(Object {
    type_: SpaTypes::ObjectParamFormat.as_raw(),
    id: spa::param::ParamType::Format.as_raw(),
    properties,
  })
}

#[test]
fn a_format_without_a_modifier_is_shm_and_one_with_a_modifier_is_dmabuf() {
  let shm = format_with_modifier(None);
  let fixated = format_with_modifier(Some(Value::Long(0x0300_0000_0060_6014)));

  assert_eq!(format_modifier(Pod::from_bytes(&shm).unwrap()), FormatModifier::None);
  assert_eq!(format_modifier(Pod::from_bytes(&fixated).unwrap()), FormatModifier::Fixated(0x0300_0000_0060_6014));
}

#[test]
fn a_format_that_leaves_modifiers_open_lists_them() {
  let open = format_with_modifier(Some(Value::Choice(ChoiceValue::Long(Choice(
    ChoiceFlags::empty(),
    ChoiceEnum::Enum {
      default: 7,
      alternatives: vec![7, 0],
    },
  )))));

  assert_eq!(format_modifier(Pod::from_bytes(&open).unwrap()), FormatModifier::Open(vec![7, 0]));
}

#[test]
fn meta_param_requests_the_meta_type_and_size() {
  let object = object_of(&meta_param(spa::sys::SPA_META_Header, 32));

  assert_eq!(object.type_, SpaTypes::ObjectParamMeta.as_raw());
  assert_eq!(object_value(&object, spa::sys::SPA_PARAM_META_type), &Value::Id(Id(spa::sys::SPA_META_Header)));
  assert_eq!(object_value(&object, spa::sys::SPA_PARAM_META_size), &Value::Int(32));
}
