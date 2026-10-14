use auv_driver_common::ClickModifiers;
// File: src/driver/macos/native/pointer.rs
#[cfg(target_os = "macos")]
use super::binding::ffi::{
  NativeActionResponse, NativeMouseLocationResponse, NativeTeachClickResponse, click_point as native_click_point,
  current_mouse_location as native_current_mouse_location, move_point as native_move_point, scroll_point as native_scroll_point,
  teach_next_click as native_teach_next_click,
};
use super::types::AuvResult;

#[derive(Clone, Debug)]
pub struct TaughtClick {
  pub x: f64,
  pub y: f64,
  pub button_code: i32,
  pub captured_at_unix_ms: i64,
}

#[cfg(target_os = "macos")]
pub fn click_point(
  x: f64,
  y: f64,
  button_code: i32,
  click_count: i64,
  click_interval_ms: u64,
  modifiers: ClickModifiers,
  pointer_settle: std::time::Duration,
) -> AuvResult<()> {
  action_result(
    "click_point",
    native_click_point(x, y, button_code, click_count, click_interval_ms, click_flags(modifiers), duration_micros(pointer_settle)),
  )
}

/// Whole microseconds for native `usleep` waits, saturating at one minute.
pub(crate) fn duration_micros(duration: std::time::Duration) -> u64 {
  duration.min(std::time::Duration::from_secs(60)).as_micros() as u64
}

#[cfg(not(target_os = "macos"))]
pub fn click_point(
  _x: f64,
  _y: f64,
  _button_code: i32,
  _click_count: i64,
  _click_interval_ms: u64,
  _modifiers: ClickModifiers,
  _pointer_settle: std::time::Duration,
) -> AuvResult<()> {
  Err("macOS native pointer click is unsupported on this target".to_string())
}

#[cfg(target_os = "macos")]
pub fn move_point(x: f64, y: f64, button_code: i32) -> AuvResult<()> {
  action_result("move_point", native_move_point(x, y, button_code))
}

#[cfg(not(target_os = "macos"))]
pub fn move_point(_x: f64, _y: f64, _button_code: i32) -> AuvResult<()> {
  Err("macOS native pointer move is unsupported on this target".to_string())
}

#[cfg(target_os = "macos")]
pub fn scroll_point(x: f64, y: f64, delta_x: f64, delta_y: f64) -> AuvResult<()> {
  action_result("scroll_point", native_scroll_point(x, y, delta_x, delta_y))
}

#[cfg(target_os = "macos")]
pub fn current_mouse_logical_point() -> AuvResult<(f64, f64)> {
  mouse_location_result("current_mouse_location", native_current_mouse_location())
}

#[cfg(target_os = "macos")]
pub fn teach_next_click(prompt: &str, timeout_ms: u64) -> AuvResult<TaughtClick> {
  teach_click_result("teach_next_click", native_teach_next_click(prompt.to_string(), timeout_ms))
}

#[cfg(not(target_os = "macos"))]
pub fn scroll_point(_x: f64, _y: f64, _delta_x: f64, _delta_y: f64) -> AuvResult<()> {
  Err("macOS native pointer scroll is unsupported on this target".to_string())
}

#[cfg(not(target_os = "macos"))]
pub fn current_mouse_logical_point() -> AuvResult<(f64, f64)> {
  Err("macOS native mouse location is unsupported on this target".to_string())
}

#[cfg(not(target_os = "macos"))]
pub fn teach_next_click(_prompt: &str, _timeout_ms: u64) -> AuvResult<TaughtClick> {
  Err("macOS native teach click capture is unsupported on this target".to_string())
}

#[cfg(target_os = "macos")]
fn action_result(operation: &str, response: NativeActionResponse) -> AuvResult<()> {
  super::error::native_result(operation, response.ok.then_some(()), response.error_message, response.recovery_hint)
}

#[cfg(target_os = "macos")]
fn mouse_location_result(operation: &str, response: NativeMouseLocationResponse) -> AuvResult<(f64, f64)> {
  super::error::native_result(
    operation,
    response.error_message.is_none().then_some((response.x, response.y)),
    response.error_message,
    response.recovery_hint,
  )
}

#[cfg(target_os = "macos")]
fn teach_click_result(operation: &str, response: NativeTeachClickResponse) -> AuvResult<TaughtClick> {
  super::error::native_result(
    operation,
    response.error_message.is_none().then_some(TaughtClick {
      x: response.x,
      y: response.y,
      button_code: response.button_code,
      captured_at_unix_ms: response.captured_at_unix_ms,
    }),
    response.error_message,
    response.recovery_hint,
  )
}

/// Translate portable click state only at the macOS native boundary.
#[cfg(target_os = "macos")]
pub(super) fn click_flags(modifiers: ClickModifiers) -> u64 {
  use objc2_core_graphics::CGEventFlags;
  let mut flags = CGEventFlags::empty();
  if modifiers.shift {
    flags |= CGEventFlags::MaskShift;
  }
  if modifiers.control {
    flags |= CGEventFlags::MaskControl;
  }
  if modifiers.alt {
    flags |= CGEventFlags::MaskAlternate;
  }
  if modifiers.meta {
    flags |= CGEventFlags::MaskCommand;
  }
  flags.bits()
}

#[cfg(test)]
#[path = "pointer_test.rs"]
mod tests;

/// Phase 0 moves (button -1 means unheld), 1 presses, and 2 releases.
#[cfg(target_os = "macos")]
pub fn pointer_event(x: f64, y: f64, button_code: i32, phase: u8) -> AuvResult<()> {
  action_result("pointer_event", super::binding::ffi::pointer_event(x, y, button_code, phase))
}
#[cfg(not(target_os = "macos"))]
pub fn pointer_event(_x: f64, _y: f64, _button_code: i32, _phase: u8) -> AuvResult<()> {
  Err("macOS native pointer input is unsupported on this target".into())
}

#[cfg(target_os = "macos")]
pub fn window_pointer_event(
  pid: i64,
  window: i64,
  point: auv_driver_common::Point,
  local: auv_driver_common::Point,
  button: i32,
  phase: u8,
) -> AuvResult<()> {
  action_result(
    "window_pointer_event",
    super::binding::ffi::window_pointer_event(pid, window, point.x, point.y, local.x, local.y, button, phase),
  )
}
#[cfg(not(target_os = "macos"))]
pub fn window_pointer_event(
  _pid: i64,
  _window: i64,
  _point: auv_driver_common::Point,
  _local: auv_driver_common::Point,
  _button: i32,
  _phase: u8,
) -> AuvResult<()> {
  Err("macOS window pointer input is unsupported on this target".into())
}
