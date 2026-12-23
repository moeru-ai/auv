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

fn hex(bytes: &[u8]) -> String {
  bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

// Pins the bytes a producer parses. The expected pods were serialized from
// the hand-built `Object` / `Property` values before the builders moved to
// the libspa `property!` / `object!` macros, so the move is proven
// byte-identical; a real param change updates these on purpose.
#[test]
fn shm_enum_format_serializes_to_the_pinned_pod() {
  assert_eq!(
    hex(&shm_enum_format(30)),
    "200100000f0000000300040003000000010000000000000004000000030000000200000000000000020000000000000004000000030000000100000000000000\
    010002000000000030000000130000000300000000000000040000000300000007000000070000000b000000080000000c000000090000000f00000010000000\
    030002000000000028000000130000000100000000000000080000000a0000008007000038040000010000000100000000200000002000000400020000000000\
    28000000130000000100000000000000080000000b00000000000000010000000000000001000000f00000000100000005000200000000002800000013000000\
    0100000000000000080000000b0000001e0000000100000001000000010000001e00000001000000"
  );
}

#[test]
fn shm_buffers_param_serializes_to_the_pinned_pod() {
  assert_eq!(
    hex(&buffers_param(false)),
    "780000000f000000040004000500000001000000000000001c000000130000000100000000000000040000000400000004000000020000001000000000000000\
    02000000000000000400000004000000010000000000000006000000000000001800000013000000040000000000000004000000040000000600000006000000"
  );
}

#[test]
fn meta_param_serializes_to_the_pinned_pod() {
  assert_eq!(
    hex(&meta_param(spa::sys::SPA_META_Header, 32)),
    "380000000f0000000500040006000000010000000000000004000000030000000100000000000000020000000000000004000000040000002000000000000000"
  );
}

#[test]
fn dmabuf_buffers_param_serializes_to_the_pinned_pod() {
  assert_eq!(
    hex(&buffers_param(true)),
    "780000000f000000040004000500000001000000000000001c000000130000000100000000000000040000000400000004000000020000001000000000000000\
    02000000000000000400000004000000010000000000000006000000000000001800000013000000040000000000000004000000040000000800000008000000"
  );
}

#[test]
fn dmabuf_enum_format_serializes_to_the_pinned_pod() {
  assert_eq!(
    hex(&dmabuf_enum_format(VideoFormat::BGRx, &[0x0300_0000_0060_6014, 0], 30)),
    "300100000f0000000300040003000000010000000000000004000000030000000200000000000000020000000000000004000000030000000100000000000000\
    010002000000000004000000030000000800000000000000030002000000000028000000130000000100000000000000080000000a0000008007000038040000\
    01000000010000000020000000200000040002000000000028000000130000000100000000000000080000000b00000000000000010000000000000001000000\
    f000000001000000050002000000000028000000130000000100000000000000080000000b0000001e0000000100000001000000010000001e00000001000000\
    0200020018000000280000001300000003000000000000000800000005000000146060000000000314606000000000030000000000000000"
  );
  assert_eq!(
    hex(&dmabuf_enum_format(VideoFormat::BGRA, &[0], 30)),
    "100100000f0000000300040003000000010000000000000004000000030000000200000000000000020000000000000004000000030000000100000000000000\
    010002000000000004000000030000000c00000000000000030002000000000028000000130000000100000000000000080000000a0000008007000038040000\
    01000000010000000020000000200000040002000000000028000000130000000100000000000000080000000b00000000000000010000000000000001000000\
    f000000001000000050002000000000028000000130000000100000000000000080000000b0000001e0000000100000001000000010000001e00000001000000\
    020002001800000008000000050000000000000000000000"
  );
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
  assert!(modifier.flags.contains(PropertyFlags::DONT_FIXATE), "the producer fixates the modifier it allocates");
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
