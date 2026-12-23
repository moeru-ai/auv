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
fn shm_enum_format_caps_the_frame_rate_at_max_fps() {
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
        default: Fraction { num: 30, denom: 1 },
        min: Fraction { num: 0, denom: 1 },
        max: Fraction { num: 120, denom: 1 },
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
