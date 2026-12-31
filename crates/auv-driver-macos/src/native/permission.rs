// File: src/driver/macos/native/permission.rs
#[cfg(target_os = "macos")]
use super::binding::ffi::{NativePermissionProbeResponse, NativePermissionStatus, probe_permissions};
use super::types::AuvResult;

#[cfg(target_os = "macos")]
pub fn probe_native_permissions() -> AuvResult<NativePermissionProbe> {
  Ok(NativePermissionProbe::from(probe_permissions()))
}

#[cfg(not(target_os = "macos"))]
pub fn probe_native_permissions() -> AuvResult<NativePermissionProbe> {
  Err("macOS native permission probe is unsupported on this target".to_string())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativePermissionProbe {
  pub screen_recording: &'static str,
  pub screen_capture_kit: &'static str,
  pub screen_capture_kit_error: Option<String>,
  pub accessibility: &'static str,
  pub automation_to_system_events: &'static str,
}

#[cfg(target_os = "macos")]
impl From<NativePermissionProbeResponse> for NativePermissionProbe {
  fn from(value: NativePermissionProbeResponse) -> Self {
    Self {
      screen_recording: permission_status_label(value.screen_recording),
      screen_capture_kit: permission_status_label(value.screen_capture_kit),
      screen_capture_kit_error: value.screen_capture_kit_error,
      accessibility: permission_status_label(value.accessibility),
      automation_to_system_events: permission_status_label(value.automation_to_system_events),
    }
  }
}

#[cfg(target_os = "macos")]
fn permission_status_label(status: NativePermissionStatus) -> &'static str {
  match status {
    NativePermissionStatus::Granted => "granted",
    NativePermissionStatus::Missing => "missing",
    NativePermissionStatus::TimedOut => "timed_out",
    NativePermissionStatus::Unknown => "unknown",
    NativePermissionStatus::Failed => "failed",
  }
}

#[cfg(all(test, target_os = "macos"))]
#[path = "permission_test.rs"]
mod tests;
