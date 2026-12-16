#[cfg(target_os = "macos")]
use super::binding::ffi::{
  NativeActionResponse, click_window_point as native_click_window_point, hotkey_foreground as native_hotkey_foreground,
  hotkey_in_window as native_hotkey_in_window, press_key_foreground as native_press_key_foreground,
  press_key_in_window as native_press_key_in_window, scroll_window_point as native_scroll_window_point,
  type_text_foreground as native_type_text_foreground, type_text_in_window as native_type_text_in_window,
};
use super::types::AuvResult;

/// Waits inside the Chromium-compatible window click sequence. The
/// pid-targeted strategy has no fixed waits and ignores these values.
#[derive(Clone, Copy, Debug)]
pub struct CompatibleClickPacing {
  /// After the move event, before the primer click.
  pub pointer_settle: std::time::Duration,
  /// Down-to-up gap of the primer and target click pairs.
  pub button_hold: std::time::Duration,
  /// After the primer click, before the target click.
  pub primer_settle: std::time::Duration,
}

#[cfg(target_os = "macos")]
pub fn click_window_point(
  pid: i64,
  window_number: i64,
  screen_x: f64,
  screen_y: f64,
  window_x: f64,
  window_y: f64,
  button_code: i32,
  click_count: i64,
  click_interval_ms: u64,
  window_strategy_code: i32,
  modifiers: auv_driver_common::ClickModifiers,
  pacing: CompatibleClickPacing,
) -> AuvResult<()> {
  action_result(
    "click_window_point",
    native_click_window_point(
      pid,
      window_number,
      screen_x,
      screen_y,
      window_x,
      window_y,
      button_code,
      click_count,
      click_interval_ms,
      window_strategy_code,
      super::pointer::click_flags(modifiers),
      super::pointer::duration_micros(pacing.pointer_settle),
      super::pointer::duration_micros(pacing.button_hold),
      super::pointer::duration_micros(pacing.primer_settle),
    ),
  )
}

#[cfg(not(target_os = "macos"))]
pub fn click_window_point(
  _pid: i64,
  _window_number: i64,
  _screen_x: f64,
  _screen_y: f64,
  _window_x: f64,
  _window_y: f64,
  _button_code: i32,
  _click_count: i64,
  _click_interval_ms: u64,
  _window_strategy_code: i32,
  _modifiers: auv_driver_common::ClickModifiers,
  _pacing: CompatibleClickPacing,
) -> AuvResult<()> {
  Err("macOS native window-targeted click is unsupported on this target".to_string())
}

#[cfg(target_os = "macos")]
pub fn type_text_in_window(pid: i64, window_number: i64, text: String, inter_char_delay_ms: u64) -> AuvResult<()> {
  action_result("type_text_in_window", native_type_text_in_window(pid, window_number, text, inter_char_delay_ms))
}

#[cfg(not(target_os = "macos"))]
pub fn type_text_in_window(_pid: i64, _window_number: i64, _text: String, _inter_char_delay_ms: u64) -> AuvResult<()> {
  Err("macOS native window-targeted text input is unsupported on this target".to_string())
}

#[cfg(target_os = "macos")]
pub fn type_text_foreground(text: String, inter_char_delay_ms: u64) -> AuvResult<()> {
  action_result("type_text_foreground", native_type_text_foreground(text, inter_char_delay_ms))
}

#[cfg(not(target_os = "macos"))]
pub fn type_text_foreground(_text: String, _inter_char_delay_ms: u64) -> AuvResult<()> {
  Err("macOS native foreground text input is unsupported on this target".to_string())
}

#[cfg(target_os = "macos")]
pub fn scroll_window_point(
  pid: i64,
  window_number: i64,
  screen_x: f64,
  screen_y: f64,
  window_x: f64,
  window_y: f64,
  delta_x: f64,
  delta_y: f64,
) -> AuvResult<()> {
  action_result(
    "scroll_window_point",
    native_scroll_window_point(pid, window_number, screen_x, screen_y, window_x, window_y, delta_x, delta_y),
  )
}

#[cfg(not(target_os = "macos"))]
pub fn scroll_window_point(
  _pid: i64,
  _window_number: i64,
  _screen_x: f64,
  _screen_y: f64,
  _window_x: f64,
  _window_y: f64,
  _delta_x: f64,
  _delta_y: f64,
) -> AuvResult<()> {
  Err("macOS native window-targeted scroll is unsupported on this target".to_string())
}

/// Submit a complete key combination. The Swift backend creates every down/up event
/// before posting and releases keys in reverse order.
pub fn press_keys(target: Option<(i64, i64)>, key_codes: Vec<i32>) -> AuvResult<()> {
  #[cfg(test)]
  if let Some(result) = tests::record_combination(target, &key_codes) {
    return result;
  }
  #[cfg(target_os = "macos")]
  {
    let response = match target {
      Some((pid, number)) => super::binding::ffi::press_keys_in_window(pid, number, key_codes),
      None => super::binding::ffi::press_keys_foreground(key_codes),
    };
    action_result("press_keys", response)
  }
  #[cfg(not(target_os = "macos"))]
  {
    let _ = (target, key_codes);
    Err("macOS native key combinations are unsupported on this target".into())
  }
}

pub fn key_transition(target: Option<(i64, i64)>, key_code: i32, down: bool, flags: u64) -> AuvResult<()> {
  #[cfg(test)]
  if let Some(result) = tests::record_transition(target, key_code, down, flags) {
    return result;
  }
  #[cfg(target_os = "macos")]
  {
    let (pid, number) = target.unwrap_or((0, 0));
    action_result("key_transition", super::binding::ffi::key_transition(pid, number, key_code, down, flags))
  }
  #[cfg(not(target_os = "macos"))]
  {
    let _ = (target, key_code, down, flags);
    Err("macOS native held keyboard input is unsupported on this target".into())
  }
}

#[cfg(target_os = "macos")]
pub fn press_key_in_window(pid: i64, window_number: i64, key_code: i32) -> AuvResult<()> {
  action_result("press_key_in_window", native_press_key_in_window(pid, window_number, key_code))
}

#[cfg(not(target_os = "macos"))]
pub fn press_key_in_window(_pid: i64, _window_number: i64, _key_code: i32) -> AuvResult<()> {
  Err("macOS native window-targeted key press is unsupported on this target".to_string())
}

#[cfg(target_os = "macos")]
pub fn press_key_foreground(key_code: i32) -> AuvResult<()> {
  action_result("press_key_foreground", native_press_key_foreground(key_code))
}

#[cfg(not(target_os = "macos"))]
pub fn press_key_foreground(_key_code: i32) -> AuvResult<()> {
  Err("macOS native foreground key press is unsupported on this target".to_string())
}

#[cfg(target_os = "macos")]
pub fn hotkey_in_window(
  pid: i64,
  window_number: i64,
  key_code: i32,
  command: bool,
  shift: bool,
  option: bool,
  control: bool,
) -> AuvResult<()> {
  action_result("hotkey_in_window", native_hotkey_in_window(pid, window_number, key_code, command, shift, option, control))
}

#[cfg(not(target_os = "macos"))]
pub fn hotkey_in_window(
  _pid: i64,
  _window_number: i64,
  _key_code: i32,
  _command: bool,
  _shift: bool,
  _option: bool,
  _control: bool,
) -> AuvResult<()> {
  Err("macOS native window-targeted hotkey is unsupported on this target".to_string())
}

#[cfg(target_os = "macos")]
pub fn hotkey_foreground(key_code: i32, command: bool, shift: bool, option: bool, control: bool) -> AuvResult<()> {
  action_result("hotkey_foreground", native_hotkey_foreground(key_code, command, shift, option, control))
}

#[cfg(not(target_os = "macos"))]
pub fn hotkey_foreground(_key_code: i32, _command: bool, _shift: bool, _option: bool, _control: bool) -> AuvResult<()> {
  Err("macOS native foreground hotkey is unsupported on this target".to_string())
}

#[cfg(target_os = "macos")]
pub(super) fn action_result(operation: &str, response: NativeActionResponse) -> AuvResult<()> {
  super::error::native_result(operation, response.ok.then_some(()), response.error_message, response.recovery_hint)
}

#[cfg(test)]
#[path = "input_test.rs"]
pub(crate) mod tests;
