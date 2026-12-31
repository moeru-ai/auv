//! First-party local driver configuration and explicit Linux Portal setup.
//!
//! Library hosts can configure `auv_driver::LocalDriver` with their own identity.
//! This module owns the AUV executable's identity and persistent authorization.

use auv_driver::{Driver, DriverResult, LocalDriver, LocalDriverSession};
use std::path::PathBuf;

/// Stable desktop-entry identity used by AUV's direct and Runner frontends.
pub const PORTAL_APP_ID: &str = "ai.moeru.auv";

/// Creates an AUV-owned driver. `None` keeps Linux portal restore tokens in
/// the user's durable AUV state directory, which the direct path and the
/// first-party local Runner share; a library host may pass its own directory.
pub fn driver(portal_state_root: Option<PathBuf>) -> DriverResult<LocalDriver> {
  let driver = LocalDriver::new();
  #[cfg(target_os = "linux")]
  {
    let probe = auv_driver::probe_portals();
    let backend = configured_input_backend(&probe)?;
    let timing = configured_input_timing(backend)?;
    let capture_backend = configured_capture_backend(&probe)?;
    Ok(
      driver
        .with_linux_input_backend(backend)
        .with_linux_input_timing(timing)
        .with_linux_capture_backend(capture_backend)
        .with_linux_portal_app_id(PORTAL_APP_ID.to_string())?
        .with_linux_portal_state_root(match portal_state_root {
          Some(root) => root,
          None => default_portal_state_root()?,
        }),
    )
  }
  #[cfg(not(target_os = "linux"))]
  {
    let _ = portal_state_root;
    Ok(driver)
  }
}

/// Opens a direct AUV operation with the same identity policy as its Runner.
pub fn open() -> DriverResult<LocalDriverSession> {
  driver(None)?.open_local()
}

#[cfg(target_os = "linux")]
fn configured_input_backend(probe: &auv_driver::LinuxPortalProbe) -> DriverResult<auv_driver::LinuxInputBackend> {
  match std::env::var("AUV_LINUX_INPUT_BACKEND") {
    Ok(value) => selected_input_backend(Some(value.as_str()), probe),
    Err(std::env::VarError::NotPresent) => selected_input_backend(None, probe),
    Err(std::env::VarError::NotUnicode(_)) => Err(config_error("AUV_LINUX_INPUT_BACKEND must be auto, portal, wayland, or uinput")),
  }
}

#[cfg(target_os = "linux")]
fn selected_input_backend(configured: Option<&str>, probe: &auv_driver::LinuxPortalProbe) -> DriverResult<auv_driver::LinuxInputBackend> {
  match configured {
    None | Some("auto") => {
      if probe.remote_desktop.available != auv_driver::PermissionStatus::Granted
        && probe.wayland_virtual_input.available == auv_driver::PermissionStatus::Granted
      {
        Ok(auv_driver::LinuxInputBackend::WaylandVirtual)
      } else {
        Ok(auv_driver::LinuxInputBackend::Portal)
      }
    }
    Some("portal") => Ok(auv_driver::LinuxInputBackend::Portal),
    Some("wayland") => Ok(auv_driver::LinuxInputBackend::WaylandVirtual),
    Some("uinput") => Ok(auv_driver::LinuxInputBackend::Uinput),
    _ => Err(config_error("AUV_LINUX_INPUT_BACKEND must be auto, portal, wayland, or uinput")),
  }
}

/// Input waits for `backend`, from `AUV_LINUX_INPUT_TIMING`.
///
/// The value is a comma-separated list. It may start with a profile, `default`
/// (the backend's own waits, also used when the variable is unset) or `zero`
/// (no waits). Then `<wait>_ms=<0..=1000>` items override single waits:
/// `pointer_settle`, `button_hold`, `modifier_settle`, `device_ready`. Example:
/// `AUV_LINUX_INPUT_TIMING=zero,button_hold_ms=34`.
///
/// TODO(input-timing-fast-profile): a measured-safe `fast` profile (uinput
/// keeps `button_hold` above the libinput debounce) needs live receipts for
/// uinput and portal on GNOME first; only `zero` exists for measurement.
#[cfg(target_os = "linux")]
fn configured_input_timing(backend: auv_driver::LinuxInputBackend) -> DriverResult<auv_driver::LinuxInputTiming> {
  match std::env::var(INPUT_TIMING_ENV) {
    Ok(value) => input_timing(&value, backend),
    Err(std::env::VarError::NotPresent) => Ok(auv_driver::LinuxInputTiming::for_backend(backend)),
    Err(std::env::VarError::NotUnicode(_)) => Err(config_error(format!("{INPUT_TIMING_ENV} must be UTF-8"))),
  }
}

#[cfg(target_os = "linux")]
const INPUT_TIMING_ENV: &str = "AUV_LINUX_INPUT_TIMING";

#[cfg(target_os = "linux")]
fn input_timing(value: &str, backend: auv_driver::LinuxInputBackend) -> DriverResult<auv_driver::LinuxInputTiming> {
  // NOTICE: one second bounds a mistyped value (seconds for milliseconds)
  // without limiting any wait the backends have needed so far (at most 250 ms).
  const MAX_WAIT_MS: u64 = 1000;
  let mut timing = auv_driver::LinuxInputTiming::for_backend(backend);
  for (index, item) in value.split(',').map(str::trim).enumerate() {
    match item {
      "default" if index == 0 => {}
      "zero" if index == 0 => timing = auv_driver::LinuxInputTiming::ZERO,
      _ => {
        let (name, ms) = item
          .split_once('=')
          .ok_or_else(|| config_error(format!("{INPUT_TIMING_ENV}: expected default, zero or <wait>_ms=<milliseconds>, found {item:?}")))?;
        let wait = match name.trim() {
          "pointer_settle_ms" => &mut timing.pointer_settle,
          "button_hold_ms" => &mut timing.button_hold,
          "modifier_settle_ms" => &mut timing.modifier_settle,
          "device_ready_ms" => &mut timing.device_ready,
          other => {
            return Err(config_error(format!(
              "{INPUT_TIMING_ENV}: unknown wait {other:?}; use pointer_settle_ms, button_hold_ms, modifier_settle_ms or device_ready_ms"
            )));
          }
        };
        let ms = ms
          .trim()
          .parse::<u64>()
          .ok()
          .filter(|ms| *ms <= MAX_WAIT_MS)
          .ok_or_else(|| config_error(format!("{INPUT_TIMING_ENV}: {} must be whole milliseconds in 0..={MAX_WAIT_MS}", name.trim())))?;
        *wait = std::time::Duration::from_millis(ms);
      }
    }
  }
  Ok(timing)
}

#[cfg(target_os = "linux")]
fn configured_capture_backend(probe: &auv_driver::LinuxPortalProbe) -> DriverResult<auv_driver::LinuxCaptureBackend> {
  match std::env::var("AUV_LINUX_CAPTURE_BACKEND") {
    Ok(value) => selected_capture_backend(Some(value.as_str()), probe),
    Err(std::env::VarError::NotPresent) => selected_capture_backend(None, probe),
    Err(std::env::VarError::NotUnicode(_)) => Err(config_error("AUV_LINUX_CAPTURE_BACKEND must be auto, portal, or wayland")),
  }
}

#[cfg(target_os = "linux")]
fn selected_capture_backend(
  configured: Option<&str>,
  probe: &auv_driver::LinuxPortalProbe,
) -> DriverResult<auv_driver::LinuxCaptureBackend> {
  match configured {
    None | Some("auto") => {
      if probe.wayland_screencopy.available == auv_driver::PermissionStatus::Granted {
        Ok(auv_driver::LinuxCaptureBackend::WaylandScreencopy)
      } else {
        Ok(auv_driver::LinuxCaptureBackend::Portal)
      }
    }
    Some("portal") => Ok(auv_driver::LinuxCaptureBackend::Portal),
    Some("wayland") => Ok(auv_driver::LinuxCaptureBackend::WaylandScreencopy),
    _ => Err(config_error("AUV_LINUX_CAPTURE_BACKEND must be auto, portal, or wayland")),
  }
}

#[cfg(target_os = "linux")]
fn config_error(message: impl Into<String>) -> auv_driver::DriverError {
  auv_driver::DriverError::InvalidInput {
    message: message.into(),
  }
}

#[cfg(target_os = "linux")]
pub fn default_portal_state_root() -> DriverResult<PathBuf> {
  let directories =
    directories::ProjectDirs::from("ai", "moeru", "auv").ok_or_else(|| config_error("cannot resolve the AUV user state directory"))?;
  Ok(directories.state_dir().unwrap_or_else(|| directories.data_local_dir()).join("portal"))
}

#[cfg(target_os = "linux")]
fn desktop_entry() -> DriverResult<PathBuf> {
  let directories = directories::BaseDirs::new().ok_or_else(|| config_error("cannot resolve the user data directory"))?;
  Ok(directories.data_dir().join("applications").join(format!("{PORTAL_APP_ID}.desktop")))
}

/// Installs only AUV's user desktop entry. It grants no capture or input rights.
#[cfg(target_os = "linux")]
pub fn setup_portal() -> DriverResult<PathBuf> {
  let path = desktop_entry()?;
  std::fs::create_dir_all(path.parent().expect("desktop entry has a parent"))
    .map_err(|error| config_error(format!("cannot create desktop-entry directory: {error}")))?;
  let executable = std::env::current_exe().map_err(|error| config_error(format!("cannot resolve AUV executable: {error}")))?;
  std::fs::write(&path, desktop_entry_contents(&executable)?)
    .map_err(|error| config_error(format!("cannot install {}: {error}", path.display())))?;
  Ok(path)
}

/// Exec resolves against the desktop service's PATH, which often excludes an
/// SDK-bundled or locally built AUV binary. Use the installing executable.
/// https://specifications.freedesktop.org/desktop-entry/latest/exec-variables.html
#[cfg(target_os = "linux")]
fn desktop_entry_contents(executable: &std::path::Path) -> DriverResult<String> {
  let executable = executable.to_str().ok_or_else(|| config_error("desktop entry requires a UTF-8 executable path"))?;
  if executable.contains('=') || executable.chars().any(char::is_control) {
    return Err(config_error("desktop entry executable path cannot contain '=' or control characters"));
  }
  // Desktop string unescaping precedes Exec argument unquoting.
  let mut argument = String::from("\"");
  for character in executable.chars() {
    match character {
      '\\' => argument.push_str(r"\\\\"),
      '"' => argument.push_str(r#"\\""#),
      '`' => argument.push_str(r"\\`"),
      '$' => argument.push_str(r"\\$"),
      '%' => argument.push_str("%%"),
      other => argument.push(other),
    }
  }
  argument.push('"');
  Ok(format!("[Desktop Entry]\nType=Application\nName=AUV\nComment=Application Use Via\nExec={argument}\nNoDisplay=true\nTerminal=false\n"))
}

#[cfg(target_os = "linux")]
#[derive(serde::Serialize)]
pub struct PortalStatus {
  pub app_id: &'static str,
  pub desktop_entry: PathBuf,
  pub desktop_entry_installed: bool,
  pub state_root: PathBuf,
  pub input_backend: &'static str,
  /// The effective input waits of `input_backend`, in milliseconds.
  pub input_timing: InputTimingStatus,
  pub capture_backend: &'static str,
  pub capture_token_present: bool,
  pub input_token_present: bool,
  pub identity_registered: bool,
  pub identity_error: Option<String>,
  pub interfaces: auv_driver::LinuxPortalProbe,
  pub kde_authorization: Option<auv_driver::PermissionStatus>,
  pub kde_error: Option<String>,
}

/// Input waits as `auv doctor` reports them.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct InputTimingStatus {
  pub pointer_settle_ms: u64,
  pub button_hold_ms: u64,
  pub modifier_settle_ms: u64,
  pub device_ready_ms: u64,
}

#[cfg(target_os = "linux")]
impl From<auv_driver::LinuxInputTiming> for InputTimingStatus {
  fn from(timing: auv_driver::LinuxInputTiming) -> Self {
    let millis = |wait: std::time::Duration| u64::try_from(wait.as_millis()).unwrap_or(u64::MAX);
    Self {
      pointer_settle_ms: millis(timing.pointer_settle),
      button_hold_ms: millis(timing.button_hold),
      modifier_settle_ms: millis(timing.modifier_settle),
      device_ready_ms: millis(timing.device_ready),
    }
  }
}

/// Presence of a token or Portal interface is not proof of restored permission.
#[cfg(target_os = "linux")]
pub fn portal_status(state_root: Option<PathBuf>) -> DriverResult<PortalStatus> {
  let path = desktop_entry()?;
  let state_root = match state_root {
    Some(root) => root,
    None => default_portal_state_root()?,
  };
  let interfaces = auv_driver::probe_portals();
  let backend = configured_input_backend(&interfaces)?;
  let input_timing = configured_input_timing(backend)?.into();
  let input_backend = input_backend_name(backend);
  let capture_backend = capture_backend_name(configured_capture_backend(&interfaces)?);
  let identity = auv_driver::verify_portal_identity(PORTAL_APP_ID);
  let kde = interfaces.desktop.as_deref().is_some_and(|desktop| desktop.split(':').any(|part| part.eq_ignore_ascii_case("KDE")));
  let authorization = kde.then(|| auv_driver::kde_authorization(PORTAL_APP_ID));
  Ok(PortalStatus {
    app_id: PORTAL_APP_ID,
    desktop_entry_installed: path.is_file(),
    desktop_entry: path,
    input_backend,
    input_timing,
    capture_backend,
    capture_token_present: state_root.join("screencast-token").is_file(),
    input_token_present: state_root.join("remote-desktop-input-token").is_file(),
    state_root,
    identity_registered: identity.is_ok(),
    identity_error: identity.err().map(|error| error.to_string()),
    interfaces,
    kde_authorization: authorization.as_ref().and_then(|value| value.as_ref().ok().copied()),
    kde_error: authorization.and_then(Result::err).map(|error| error.to_string()),
  })
}

#[cfg(target_os = "linux")]
fn input_backend_name(backend: auv_driver::LinuxInputBackend) -> &'static str {
  match backend {
    auv_driver::LinuxInputBackend::Portal => "portal",
    auv_driver::LinuxInputBackend::WaylandVirtual => "wayland",
    auv_driver::LinuxInputBackend::Uinput => "uinput",
  }
}

#[cfg(target_os = "linux")]
fn capture_backend_name(backend: auv_driver::LinuxCaptureBackend) -> &'static str {
  match backend {
    auv_driver::LinuxCaptureBackend::Portal => "portal",
    auv_driver::LinuxCaptureBackend::WaylandScreencopy => "wayland",
  }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
  use super::*;
  use auv_driver::{LinuxInputBackend, LinuxPortalProbe, PermissionStatus};

  fn probe(remote_desktop: PermissionStatus, wayland_virtual: PermissionStatus) -> LinuxPortalProbe {
    let mut probe = LinuxPortalProbe::default();
    probe.remote_desktop.available = remote_desktop;
    probe.wayland_virtual_input.available = wayland_virtual;
    probe
  }

  #[test]
  fn auto_backend_prefers_portal_and_falls_back_to_wayland_virtual() {
    assert_eq!(
      selected_input_backend(None, &probe(PermissionStatus::Granted, PermissionStatus::Granted)).unwrap(),
      LinuxInputBackend::Portal
    );
    assert_eq!(
      selected_input_backend(Some("auto"), &probe(PermissionStatus::Missing, PermissionStatus::Granted)).unwrap(),
      LinuxInputBackend::WaylandVirtual
    );
    assert_eq!(
      selected_input_backend(None, &probe(PermissionStatus::Missing, PermissionStatus::Missing)).unwrap(),
      LinuxInputBackend::Portal
    );
    assert_eq!(
      selected_input_backend(Some("wayland"), &probe(PermissionStatus::Granted, PermissionStatus::Missing)).unwrap(),
      LinuxInputBackend::WaylandVirtual
    );
    assert_eq!(
      selected_input_backend(Some("uinput"), &probe(PermissionStatus::Granted, PermissionStatus::Granted)).unwrap(),
      LinuxInputBackend::Uinput
    );
    assert!(selected_input_backend(Some("invalid"), &probe(PermissionStatus::Granted, PermissionStatus::Granted)).is_err());
  }

  #[test]
  fn auto_backend_falls_back_to_wayland_virtual_when_portal_probe_is_unknown() {
    assert_eq!(
      selected_input_backend(None, &probe(PermissionStatus::Unknown, PermissionStatus::Granted)).unwrap(),
      LinuxInputBackend::WaylandVirtual
    );
    assert_eq!(
      selected_input_backend(Some("auto"), &probe(PermissionStatus::Unknown, PermissionStatus::Granted)).unwrap(),
      LinuxInputBackend::WaylandVirtual
    );
    assert_eq!(
      selected_input_backend(None, &probe(PermissionStatus::Unknown, PermissionStatus::Missing)).unwrap(),
      LinuxInputBackend::Portal
    );
  }

  #[test]
  fn portal_status_serializes_input_backend() {
    let status = PortalStatus {
      app_id: PORTAL_APP_ID,
      desktop_entry: PathBuf::from("/tmp/ai.moeru.auv.desktop"),
      desktop_entry_installed: true,
      state_root: PathBuf::from("/tmp/portal"),
      input_backend: input_backend_name(LinuxInputBackend::WaylandVirtual),
      input_timing: auv_driver::LinuxInputTiming::for_backend(LinuxInputBackend::WaylandVirtual).into(),
      capture_backend: capture_backend_name(auv_driver::LinuxCaptureBackend::WaylandScreencopy),
      capture_token_present: true,
      input_token_present: false,
      identity_registered: true,
      identity_error: None,
      interfaces: probe(PermissionStatus::Missing, PermissionStatus::Granted),
      kde_authorization: None,
      kde_error: None,
    };
    let value = serde_json::to_value(status).unwrap();
    assert_eq!(value["input_backend"], "wayland");
    assert_eq!(
      value["input_timing"],
      serde_json::json!({"pointer_settle_ms": 20, "button_hold_ms": 34, "modifier_settle_ms": 0, "device_ready_ms": 0})
    );
    assert_eq!(value["capture_backend"], "wayland");
  }

  #[test]
  fn input_timing_starts_from_the_backend_default_or_zero_and_overrides_single_waits() {
    use auv_driver::LinuxInputTiming;
    use std::time::Duration;
    let uinput = LinuxInputTiming::for_backend(LinuxInputBackend::Uinput);
    assert_eq!(input_timing("default", LinuxInputBackend::Uinput).unwrap(), uinput);
    assert_eq!(input_timing("zero", LinuxInputBackend::Uinput).unwrap(), LinuxInputTiming::ZERO);

    let tuned = input_timing("button_hold_ms=5, device_ready_ms=1000", LinuxInputBackend::Uinput).unwrap();
    assert_eq!(tuned.button_hold, Duration::from_millis(5));
    assert_eq!(tuned.device_ready, Duration::from_secs(1));
    assert_eq!((tuned.pointer_settle, tuned.modifier_settle), (uinput.pointer_settle, uinput.modifier_settle));

    let zero_hold = input_timing("zero,button_hold_ms=34", LinuxInputBackend::Portal).unwrap();
    assert_eq!(zero_hold.button_hold, Duration::from_millis(34));
    assert_eq!(zero_hold.pointer_settle, Duration::ZERO);
  }

  #[test]
  fn input_timing_rejects_unknown_waits_out_of_range_values_and_late_profiles() {
    for value in [
      "fast",
      "hold_ms=1",
      "button_hold_ms=1001",
      "button_hold_ms=-1",
      "button_hold_ms=1.5",
      "button_hold_ms",
      "button_hold_ms=1,zero",
      "",
    ] {
      let error = input_timing(value, LinuxInputBackend::Uinput).unwrap_err();
      assert!(error.to_string().contains(INPUT_TIMING_ENV), "{value:?}: {error}");
    }
  }

  #[test]
  fn auto_capture_backend_prefers_wlr_screencopy_when_available() {
    let mut with_screencopy = LinuxPortalProbe::default();
    with_screencopy.wayland_screencopy.available = PermissionStatus::Granted;
    assert_eq!(selected_capture_backend(None, &with_screencopy).unwrap(), auv_driver::LinuxCaptureBackend::WaylandScreencopy);
    assert_eq!(selected_capture_backend(Some("portal"), &with_screencopy).unwrap(), auv_driver::LinuxCaptureBackend::Portal);
    let mut without_screencopy = LinuxPortalProbe::default();
    without_screencopy.wayland_screencopy.available = PermissionStatus::Missing;
    assert_eq!(selected_capture_backend(Some("auto"), &without_screencopy).unwrap(), auv_driver::LinuxCaptureBackend::Portal);
    assert_eq!(selected_capture_backend(Some("wayland"), &without_screencopy).unwrap(), auv_driver::LinuxCaptureBackend::WaylandScreencopy);
    assert!(selected_capture_backend(Some("invalid"), &with_screencopy).is_err());
  }
}

/// Explicit authorization can show Portal consent dialogs, but sends no input.
#[cfg(target_os = "linux")]
pub fn authorize_portal(state_root: Option<PathBuf>) -> DriverResult<()> {
  let session = driver(state_root)?.open_local()?;
  session.permission().authorize_portals()
}

/// KDE has a separate application-level allow rule. Ordinary operations never
/// call this function; revocation removes this rule, not existing Portal grants.
#[cfg(target_os = "linux")]
pub fn set_kde_portal_authorization(allow: bool) -> DriverResult<()> {
  let status = portal_status(None)?;
  if status.kde_authorization.is_none() && status.kde_error.is_none() {
    return Err(config_error("KDE Portal authorization requires a KDE desktop session"));
  }
  if !status.identity_registered {
    return Err(config_error(status.identity_error.unwrap_or_else(|| "Portal identity is not registered".into())));
  }
  auv_driver::set_kde_authorization(PORTAL_APP_ID, allow)
}
