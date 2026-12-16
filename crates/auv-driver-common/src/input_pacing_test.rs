use std::collections::HashMap;
use std::time::Duration;

use super::{INPUT_PACING_ENV, InputPacing, InputPacingField};

fn from(vars: &[(&str, &str)]) -> crate::DriverResult<InputPacing> {
  let vars: HashMap<String, String> = vars.iter().map(|(key, value)| (key.to_string(), value.to_string())).collect();
  InputPacing::from_lookup(|name| vars.get(name).cloned())
}

#[test]
fn default_pacing_keeps_every_backend_default() {
  let pacing = InputPacing::default();
  for field in InputPacingField::ALL {
    assert_eq!(pacing.get(field), None);
    assert_eq!(pacing.resolve(field, Duration::from_millis(34)), Duration::from_millis(34));
  }
  assert_eq!(from(&[]).unwrap(), pacing);
  assert_eq!(from(&[(INPUT_PACING_ENV, "default")]).unwrap(), pacing);
}

#[test]
fn minimal_pacing_zeroes_every_wait() {
  let pacing = from(&[(INPUT_PACING_ENV, "minimal")]).unwrap();
  assert_eq!(pacing, InputPacing::minimal());
  for field in InputPacingField::ALL {
    assert_eq!(pacing.resolve(field, Duration::from_millis(250)), Duration::ZERO);
  }
}

#[test]
fn field_overrides_apply_on_top_of_the_profile() {
  let pacing = from(&[
    (INPUT_PACING_ENV, "minimal"),
    ("AUV_INPUT_PACING_BUTTON_HOLD_MS", "0.5"),
  ])
  .unwrap();
  assert_eq!(pacing.button_hold, Some(Duration::from_micros(500)));
  assert_eq!(pacing.pointer_settle, Some(Duration::ZERO));
  let pacing = from(&[("AUV_INPUT_PACING_DEVICE_READY_MS", "100")]).unwrap();
  assert_eq!(pacing.device_ready, Some(Duration::from_millis(100)));
  assert_eq!(pacing.modifier_settle, None);
}

#[test]
fn invalid_pacing_values_are_rejected() {
  assert!(from(&[(INPUT_PACING_ENV, "fast")]).is_err());
  assert!(from(&[("AUV_INPUT_PACING_POINTER_SETTLE_MS", "-1")]).is_err());
  assert!(from(&[("AUV_INPUT_PACING_POINTER_SETTLE_MS", "NaN")]).is_err());
  assert!(from(&[("AUV_INPUT_PACING_POINTER_SETTLE_MS", "ms")]).is_err());
}
