// File: src/driver/macos/native/window.rs
#[cfg(target_os = "macos")]
use super::binding::ffi::{
  NativeBundleIdsByPidRequest, NativeBundleIdsByPidResponse, NativeDisplayListResponse, NativeWindowFrameWriteRequest,
  NativeWindowListRequest, NativeWindowListResponse, NativeWindowMutationKind, NativeWindowMutationRequest, NativeWindowMutationResponse,
  bundle_ids_by_pid as native_bundle_ids_by_pid, list_displays, list_windows as native_list_windows, mutate_window as native_mutate_window,
};
use super::types::{
  AuvResult, ObservedDisplay, ObservedDisplaySnapshot, ObservedRect, ObservedWindow, ObservedWindowSnapshot, ObservedWindowState,
  compute_combined_bounds,
};
use auv_driver_common::error::{DriverError, DriverResult};
use std::collections::{HashMap, HashSet};

#[cfg(target_os = "macos")]
pub fn enumerate_displays() -> AuvResult<ObservedDisplaySnapshot> {
  decode_display_response(DecodedDisplayListResponse::from(list_displays()))
}

#[cfg(not(target_os = "macos"))]
pub fn enumerate_displays() -> AuvResult<ObservedDisplaySnapshot> {
  Err("macOS native display enumeration is unsupported on this target".to_string())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListWindowsOptions {
  pub limit: i64,
  pub scope: WindowListScope,
  /// Also list minimized windows and read AX window state. Costs one AX round
  /// trip per regular application, so selector resolution keeps it off.
  pub include_offscreen: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WindowListScope {
  /// Best-effort global enumeration. On some macOS/app combinations this is
  /// not guaranteed to be a superset of app-scoped queries.
  AllVisible,
  /// App-scoped query for resolving or inspecting a known target application.
  App(String),
}

impl ListWindowsOptions {
  pub fn all_visible(limit: i64) -> Self {
    Self {
      limit,
      scope: WindowListScope::AllVisible,
      include_offscreen: false,
    }
  }

  /// Every window a user could switch to on the current Space, including
  /// minimized ones, with AX state.
  pub fn all_windows(limit: i64) -> Self {
    Self {
      include_offscreen: true,
      ..Self::all_visible(limit)
    }
  }

  pub fn app(limit: i64, app: impl Into<String>) -> Self {
    Self {
      limit,
      scope: WindowListScope::App(app.into()),
      include_offscreen: false,
    }
  }

  /// Every window of one application, minimized ones included, with AX state.
  /// AX is asked only for the matching application, so this costs one AX
  /// round trip instead of one per running application.
  pub fn app_windows(limit: i64, app: impl Into<String>) -> Self {
    Self {
      include_offscreen: true,
      ..Self::app(limit, app)
    }
  }
}

#[cfg(target_os = "macos")]
pub fn list_windows(options: ListWindowsOptions) -> AuvResult<ObservedWindowSnapshot> {
  let response = native_list_windows(NativeWindowListRequest {
    limit: options.limit,
    app_filter: options.scope.app_filter(),
    include_offscreen: options.include_offscreen,
  });
  decode_window_response(DecodedWindowListResponse::from(response))
}

#[cfg(not(target_os = "macos"))]
pub fn list_windows(_options: ListWindowsOptions) -> AuvResult<ObservedWindowSnapshot> {
  Err("macOS native window listing is unsupported on this target".to_string())
}

#[cfg(target_os = "macos")]
pub fn mutate_window(request: DecodedWindowMutationRequest) -> AuvResult<DecodedWindowMutationResponse> {
  let response = native_mutate_window(NativeWindowMutationRequest {
    pid: request.pid,
    window_number: request.window_number,
    title: request.title,
    kind: NativeWindowMutationKind::from(request.kind),
  });
  decode_window_mutation_response(DecodedWindowMutationResponse::from(response))
}

#[cfg(not(target_os = "macos"))]
pub fn mutate_window(_request: DecodedWindowMutationRequest) -> AuvResult<DecodedWindowMutationResponse> {
  Err("macOS native window mutation is unsupported on this target".to_string())
}

/// One AX geometry pass: `AXPosition` when `origin` is set, then `AXSize` when
/// `size` is set.
pub fn write_window_frame(pid: i64, window_number: i64, origin: Option<(f64, f64)>, size: Option<(f64, f64)>) -> AuvResult<()> {
  #[cfg(target_os = "macos")]
  {
    let (x, y) = origin.unwrap_or_default();
    let (width, height) = size.unwrap_or_default();
    let response = super::binding::ffi::write_window_frame(NativeWindowFrameWriteRequest {
      pid,
      window_number,
      write_position: origin.is_some(),
      x,
      y,
      write_size: size.is_some(),
      width,
      height,
    });
    super::input::action_result("write_window_frame", response)
  }
  #[cfg(not(target_os = "macos"))]
  {
    let _ = (pid, window_number, origin, size);
    Err("macOS native window mutation is unsupported on this target".to_string())
  }
}

/// Current global frame and backing scale, unavailable for disconnected or mirrored displays.
#[cfg(target_os = "macos")]
pub(crate) fn display_server_frame(display_id: u32) -> Option<(auv_driver_common::Rect, f64)> {
  let response = super::binding::ffi::display_server_frame(display_id);
  response.found.then(|| (auv_driver_common::Rect::new(response.x, response.y, response.width, response.height), response.scale_factor))
}

pub(crate) struct WindowServerOwner {
  pub pid: i64,
  pub owner_name: Option<String>,
  pub executable_name: Option<String>,
  pub localized_name: Option<String>,
  pub bundle_id: Option<String>,
}

#[cfg(target_os = "macos")]
pub(crate) fn window_server_owner(number: i64) -> DriverResult<Option<WindowServerOwner>> {
  let response = super::binding::ffi::window_server_owner(number);
  Ok(response.found.then_some(WindowServerOwner {
    pid: response.owner_pid,
    owner_name: response.owner_name,
    executable_name: response.executable_name,
    localized_name: response.localized_name,
    bundle_id: response.bundle_id,
  }))
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn window_server_owner(_number: i64) -> DriverResult<Option<WindowServerOwner>> {
  Err(DriverError::unsupported("application.activate"))
}

/// The WindowServer frame `(x, y, width, height)` of a window, or `None` when
/// the window no longer exists.
pub fn window_server_frame(window_number: i64) -> AuvResult<Option<(f64, f64, f64, f64)>> {
  #[cfg(target_os = "macos")]
  {
    let response = super::binding::ffi::window_server_frame(window_number);
    Ok(response.found.then_some((response.x, response.y, response.width, response.height)))
  }
  #[cfg(not(target_os = "macos"))]
  {
    let _ = window_number;
    Err("macOS native window listing is unsupported on this target".to_string())
  }
}

impl WindowListScope {
  fn app_filter(&self) -> String {
    match self {
      Self::AllVisible => String::new(),
      Self::App(app) => app.clone(),
    }
  }
}

pub fn decode_display_response(response: DecodedDisplayListResponse) -> AuvResult<ObservedDisplaySnapshot> {
  if response.error_message.is_some() {
    return super::error::native_result("list_displays", None, response.error_message, response.recovery_hint);
  }

  let count = response.ids.len();
  let lengths = [
    response.main_flags.len(),
    response.built_in_flags.len(),
    response.bounds_x_values.len(),
    response.bounds_y_values.len(),
    response.bounds_width_values.len(),
    response.bounds_height_values.len(),
    response.visible_bounds_known.len(),
    response.visible_x_values.len(),
    response.visible_y_values.len(),
    response.visible_width_values.len(),
    response.visible_height_values.len(),
    response.scale_factors.len(),
    response.pixel_width_values.len(),
    response.pixel_height_values.len(),
  ];
  if lengths.iter().any(|length| *length != count) {
    return Err("native display response had mismatched vector lengths".to_string());
  }

  // The primary display (first in the response) has its Cocoa origin
  // at 0,0, so its height maps Cocoa y to global CG y.
  let primary_height = response.bounds_height_values.first().copied().unwrap_or_default();
  let displays = (0..count)
    .map(|index| {
      let display_id = u32::try_from(response.ids[index])
        .map_err(|error| format!("native display response had invalid display id {}: {error}", response.ids[index]))?;
      Ok(ObservedDisplay {
        display_id,
        is_main: response.main_flags[index],
        is_built_in: response.built_in_flags[index],
        bounds: cocoa_to_global(
          ObservedRect {
            x: response.bounds_x_values[index],
            y: response.bounds_y_values[index],
            width: response.bounds_width_values[index],
            height: response.bounds_height_values[index],
          },
          primary_height,
        ),
        visible_bounds: (response.visible_bounds_known[index]
          && response.visible_width_values[index] > 0
          && response.visible_height_values[index] > 0)
          .then(|| {
            cocoa_to_global(
              ObservedRect {
                x: response.visible_x_values[index],
                y: response.visible_y_values[index],
                width: response.visible_width_values[index],
                height: response.visible_height_values[index],
              },
              primary_height,
            )
          }),
        scale_factor: response.scale_factors[index],
        pixel_width: response.pixel_width_values[index],
        pixel_height: response.pixel_height_values[index],
      })
    })
    .collect::<AuvResult<Vec<_>>>()?;

  Ok(ObservedDisplaySnapshot {
    combined_bounds: compute_combined_bounds(&displays),
    displays,
    captured_at: response.captured_at,
  })
}

/// Converts a Cocoa screen rect (origin at the primary display's bottom-left,
/// y up) to global CG coordinates (origin at its top-left, y down), the space
/// of `Window.frame`. Only the primary display's height matters; `NSScreen.main`
/// is the display with the key window and must not be the reference.
fn cocoa_to_global(rect: ObservedRect, primary_height: i64) -> ObservedRect {
  ObservedRect {
    y: primary_height - rect.y - rect.height,
    ..rect
  }
}

pub fn decode_window_response(response: DecodedWindowListResponse) -> AuvResult<ObservedWindowSnapshot> {
  if response.error_message.is_some() {
    return super::error::native_result("list_windows", None, response.error_message, response.recovery_hint);
  }

  let count = response.app_names.len();
  let lengths = [
    response.owner_pids.len(),
    response.owner_bundle_ids.len(),
    response.window_numbers.len(),
    response.layers.len(),
    response.titles.len(),
    response.x_values.len(),
    response.y_values.len(),
    response.width_values.len(),
    response.height_values.len(),
    response.on_screen_flags.len(),
    response.ax_state_flags.len(),
    response.minimized_flags.len(),
    response.fullscreen_flags.len(),
    response.focused_flags.len(),
  ];
  if lengths.iter().any(|length| *length != count) {
    return Err("native window response had mismatched vector lengths".to_string());
  }

  let windows = (0..count)
    .map(|index| ObservedWindow {
      app_name: response.app_names[index].clone(),
      owner_pid: response.owner_pids[index],
      owner_bundle_id: response.owner_bundle_ids[index].clone(),
      window_number: response.window_numbers[index],
      layer: response.layers[index],
      title: response.titles[index].clone(),
      bounds: ObservedRect {
        x: response.x_values[index],
        y: response.y_values[index],
        width: response.width_values[index],
        height: response.height_values[index],
      },
      state: ObservedWindowState {
        off_screen: !response.on_screen_flags[index],
        minimized: response.ax_state_flags[index].then_some(response.minimized_flags[index]),
        fullscreen: response.ax_state_flags[index].then_some(response.fullscreen_flags[index]),
        focused: response.focus_known.then_some(response.focused_flags[index]),
      },
    })
    .collect();

  Ok(ObservedWindowSnapshot {
    frontmost_app_name: response.frontmost_app_name,
    frontmost_app_bundle_id: response.frontmost_app_bundle_id,
    frontmost_window_title: response.frontmost_window_title,
    observed_at: response.observed_at,
    windows,
  })
}

#[cfg(target_os = "macos")]
pub fn bundle_ids_by_pid(pids: &HashSet<u32>) -> AuvResult<HashMap<u32, String>> {
  let mut sorted_pids = pids.iter().copied().collect::<Vec<_>>();
  sorted_pids.sort_unstable();
  let response = native_bundle_ids_by_pid(NativeBundleIdsByPidRequest {
    pids: sorted_pids.into_iter().map(i64::from).collect(),
  });
  decode_bundle_ids_by_pid_response(DecodedBundleIdsByPidResponse::from(response))
}

#[cfg(not(target_os = "macos"))]
pub fn bundle_ids_by_pid(_pids: &HashSet<u32>) -> AuvResult<HashMap<u32, String>> {
  Err("macOS native bundle id lookup is unsupported on this target".to_string())
}

pub fn decode_bundle_ids_by_pid_response(response: DecodedBundleIdsByPidResponse) -> AuvResult<HashMap<u32, String>> {
  if response.error_message.is_some() {
    return super::error::native_result("bundle_ids_by_pid", None, response.error_message, response.recovery_hint);
  }
  if response.pids.len() != response.bundle_ids.len() {
    return Err("native bundle id response had mismatched vector lengths".to_string());
  }

  let mut bundle_ids = HashMap::new();
  for (pid, bundle_id) in response.pids.into_iter().zip(response.bundle_ids) {
    let pid = u32::try_from(pid).map_err(|error| format!("native bundle id response had invalid pid: {error}"))?;
    if !bundle_id.trim().is_empty() {
      bundle_ids.insert(pid, bundle_id);
    }
  }
  Ok(bundle_ids)
}

pub fn decode_window_mutation_response(response: DecodedWindowMutationResponse) -> AuvResult<DecodedWindowMutationResponse> {
  if response.error_message.is_some() {
    return super::error::native_result("mutate_window", None, response.error_message, response.recovery_hint);
  }
  Ok(response)
}

#[derive(Clone, Debug)]
pub struct DecodedDisplayListResponse {
  pub captured_at: String,
  pub ids: Vec<i64>,
  pub main_flags: Vec<bool>,
  pub built_in_flags: Vec<bool>,
  pub bounds_x_values: Vec<i64>,
  pub bounds_y_values: Vec<i64>,
  pub bounds_width_values: Vec<i64>,
  pub bounds_height_values: Vec<i64>,
  pub visible_bounds_known: Vec<bool>,
  pub visible_x_values: Vec<i64>,
  pub visible_y_values: Vec<i64>,
  pub visible_width_values: Vec<i64>,
  pub visible_height_values: Vec<i64>,
  pub scale_factors: Vec<f64>,
  pub pixel_width_values: Vec<i64>,
  pub pixel_height_values: Vec<i64>,
  pub error_message: Option<String>,
  pub recovery_hint: Option<String>,
}

#[derive(Clone, Debug)]
pub struct DecodedWindowListResponse {
  pub observed_at: String,
  pub frontmost_app_name: String,
  pub frontmost_app_bundle_id: String,
  pub frontmost_window_title: String,
  pub app_names: Vec<String>,
  pub owner_pids: Vec<i64>,
  pub owner_bundle_ids: Vec<String>,
  pub window_numbers: Vec<i64>,
  pub layers: Vec<i64>,
  pub titles: Vec<String>,
  pub x_values: Vec<i64>,
  pub y_values: Vec<i64>,
  pub width_values: Vec<i64>,
  pub height_values: Vec<i64>,
  pub on_screen_flags: Vec<bool>,
  pub ax_state_flags: Vec<bool>,
  pub minimized_flags: Vec<bool>,
  pub fullscreen_flags: Vec<bool>,
  pub focused_flags: Vec<bool>,
  pub focus_known: bool,
  pub error_message: Option<String>,
  pub recovery_hint: Option<String>,
}

#[derive(Clone, Debug)]
pub struct DecodedBundleIdsByPidResponse {
  pub pids: Vec<i64>,
  pub bundle_ids: Vec<String>,
  pub error_message: Option<String>,
  pub recovery_hint: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodedWindowMutationKind {
  Minimize,
  Unminimize,
  /// `kAXRaiseAction`.
  Raise,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedWindowMutationRequest {
  pub pid: i64,
  pub window_number: i64,
  pub title: String,
  pub kind: DecodedWindowMutationKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedWindowMutationResponse {
  pub performed_action: String,
  pub path: String,
  pub error_message: Option<String>,
  pub recovery_hint: Option<String>,
}

#[cfg(target_os = "macos")]
impl From<DecodedWindowMutationKind> for NativeWindowMutationKind {
  fn from(value: DecodedWindowMutationKind) -> Self {
    match value {
      DecodedWindowMutationKind::Minimize => Self::Minimize,
      DecodedWindowMutationKind::Unminimize => Self::Unminimize,
      DecodedWindowMutationKind::Raise => Self::Raise,
    }
  }
}

#[cfg(target_os = "macos")]
impl From<NativeDisplayListResponse> for DecodedDisplayListResponse {
  fn from(value: NativeDisplayListResponse) -> Self {
    Self {
      captured_at: value.captured_at,
      ids: value.ids,
      main_flags: value.main_flags,
      built_in_flags: value.built_in_flags,
      bounds_x_values: value.bounds_x_values,
      bounds_y_values: value.bounds_y_values,
      bounds_width_values: value.bounds_width_values,
      bounds_height_values: value.bounds_height_values,
      visible_bounds_known: value.visible_bounds_known,
      visible_x_values: value.visible_x_values,
      visible_y_values: value.visible_y_values,
      visible_width_values: value.visible_width_values,
      visible_height_values: value.visible_height_values,
      scale_factors: value.scale_factors,
      pixel_width_values: value.pixel_width_values,
      pixel_height_values: value.pixel_height_values,
      error_message: value.error_message,
      recovery_hint: value.recovery_hint,
    }
  }
}

#[cfg(target_os = "macos")]
impl From<NativeWindowListResponse> for DecodedWindowListResponse {
  fn from(value: NativeWindowListResponse) -> Self {
    Self {
      observed_at: value.observed_at,
      frontmost_app_name: value.frontmost_app_name,
      frontmost_app_bundle_id: value.frontmost_app_bundle_id,
      frontmost_window_title: value.frontmost_window_title,
      app_names: value.app_names,
      owner_pids: value.owner_pids,
      owner_bundle_ids: value.owner_bundle_ids,
      window_numbers: value.window_numbers,
      layers: value.layers,
      titles: value.titles,
      x_values: value.x_values,
      y_values: value.y_values,
      width_values: value.width_values,
      height_values: value.height_values,
      on_screen_flags: value.on_screen_flags,
      ax_state_flags: value.ax_state_flags,
      minimized_flags: value.minimized_flags,
      fullscreen_flags: value.fullscreen_flags,
      focused_flags: value.focused_flags,
      focus_known: value.focus_known,
      error_message: value.error_message,
      recovery_hint: value.recovery_hint,
    }
  }
}

#[cfg(target_os = "macos")]
impl From<NativeBundleIdsByPidResponse> for DecodedBundleIdsByPidResponse {
  fn from(value: NativeBundleIdsByPidResponse) -> Self {
    Self {
      pids: value.pids,
      bundle_ids: value.bundle_ids,
      error_message: value.error_message,
      recovery_hint: value.recovery_hint,
    }
  }
}

#[cfg(target_os = "macos")]
impl From<NativeWindowMutationResponse> for DecodedWindowMutationResponse {
  fn from(value: NativeWindowMutationResponse) -> Self {
    Self {
      performed_action: value.performed_action,
      path: value.path,
      error_message: value.error_message,
      recovery_hint: value.recovery_hint,
    }
  }
}

#[cfg(test)]
#[path = "window_test.rs"]
mod tests;

/// Resolve a running bundle without launching it or requiring a WindowServer window.
pub fn running_application_pid(bundle_id: &str) -> AuvResult<i64> {
  #[cfg(target_os = "macos")]
  {
    Ok(super::binding::ffi::running_application_pid(bundle_id.into()))
  }
  #[cfg(not(target_os = "macos"))]
  {
    let _ = bundle_id;
    Err("application resolution is unavailable".into())
  }
}

fn ambiguous_application(identifier: &str) -> DriverError {
  DriverError::InvalidInput {
    message: format!("application {identifier:?} has multiple running instances; select a window"),
  }
}

/// Application-scoped input requires an existing, unambiguous instance.
pub(crate) fn resolve_running_bundle(bundle_id: &str) -> DriverResult<i64> {
  let bundle_id = bundle_id.trim();
  if bundle_id.is_empty() {
    return Err(DriverError::InvalidInput {
      message: "application bundle id must not be empty".into(),
    });
  }
  let pid = running_application_pid(bundle_id).map_err(|message| DriverError::Backend { message })?;
  decode_running_pid(bundle_id, pid)
}

fn decode_running_pid(identifier: &str, pid: i64) -> DriverResult<i64> {
  match pid {
    0 => Err(DriverError::NotFound {
      target: format!("running application {identifier:?}"),
    }),
    -1 => Err(ambiguous_application(identifier)),
    -2 => Err(DriverError::Backend {
      message: format!("could not verify live process identity for {identifier:?}"),
    }),
    pid if pid > 0 => Ok(pid),
    _ => Err(DriverError::Backend {
      message: "invalid running application pid".into(),
    }),
  }
}

pub(crate) fn activate_input_process(pid: i64) -> AuvResult<()> {
  #[cfg(target_os = "macos")]
  {
    super::input::action_result("activate_input_process", super::binding::ffi::activate_input_process(pid))
  }
  #[cfg(not(target_os = "macos"))]
  {
    let _ = pid;
    Err("input process activation is unavailable".into())
  }
}

#[derive(Debug)]
pub(crate) struct FrontmostUnavailable {
  pub reason: String,
  pub retryable: bool,
}

/// Activation verification must never consult the workspace's cached frontmost app.
#[cfg(target_os = "macos")]
pub(crate) fn live_frontmost_application_id(requested_bundle_id: &str) -> Result<String, FrontmostUnavailable> {
  let response = super::binding::ffi::live_frontmost_application_id(requested_bundle_id.into());
  if let Some(reason) = response.unavailable_reason {
    return Err(FrontmostUnavailable {
      reason,
      retryable: response.retryable,
    });
  }
  response.bundle_id.ok_or_else(|| FrontmostUnavailable {
    reason: "live AX focus returned no application bundle id".into(),
    retryable: true,
  })
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn live_frontmost_application_id(_requested_bundle_id: &str) -> Result<String, FrontmostUnavailable> {
  Err(FrontmostUnavailable {
    reason: "live macOS AX focus is unavailable on this platform".into(),
    retryable: false,
  })
}

/// Returns true only when activation launched a stopped application.
#[cfg(target_os = "macos")]
pub(crate) fn activate_application(bundle_id: &str) -> DriverResult<bool> {
  decode_application_activation(bundle_id, super::binding::ffi::activate_application(bundle_id.into()))
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn activate_application(_bundle_id: &str) -> DriverResult<bool> {
  Err(DriverError::unsupported("application.activate"))
}

#[cfg(target_os = "macos")]
fn decode_application_activation(bundle_id: &str, response: super::binding::ffi::NativeApplicationActivationResponse) -> DriverResult<bool> {
  use super::binding::ffi::NativeApplicationActivationStatus as Status;
  match response.status {
    Status::Activated => Ok(false),
    Status::Launched => Ok(true),
    Status::NotFound => Err(DriverError::NotFound {
      target: format!("application {bundle_id:?}"),
    }),
    Status::Ambiguous => Err(ambiguous_application(bundle_id)),
    Status::Failed => super::error::native_result("activate_application", None, response.error_message, response.recovery_hint)
      .map_err(|message| DriverError::Backend { message }),
  }
}

pub fn validate_input_target(pid: i64, number: i64, require_window_focus: bool) -> AuvResult<()> {
  #[cfg(target_os = "macos")]
  {
    super::input::action_result("validate_input_target", super::binding::ffi::validate_input_target(pid, number, require_window_focus))
  }
  #[cfg(not(target_os = "macos"))]
  {
    let _ = (pid, number, require_window_focus);
    Err("input target validation is unavailable".into())
  }
}

pub fn confirm_input_focus(pid: i64, number: i64) -> AuvResult<()> {
  #[cfg(target_os = "macos")]
  {
    super::input::action_result("confirm_input_focus", super::binding::ffi::confirm_input_focus(pid, number))
  }
  #[cfg(not(target_os = "macos"))]
  {
    let _ = (pid, number);
    Err("input focus confirmation is unavailable".into())
  }
}
