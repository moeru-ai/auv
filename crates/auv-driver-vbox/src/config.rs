use std::path::{Path, PathBuf};

use auv_driver_common::{DriverError, DriverResult};

pub const ENV_VBOX_VM: &str = "AUV_VBOX_VM";
pub const ENV_VBOXMANAGE: &str = "AUV_VBOXMANAGE";
pub const ENV_VBOX_GUEST_USER: &str = "AUV_VBOX_GUEST_USER";
pub const ENV_VBOX_GUEST_PASSWORD: &str = "AUV_VBOX_GUEST_PASSWORD";
pub const ENV_VBOX_GUEST_OS: &str = "AUV_VBOX_GUEST_OS";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuestOs {
  Windows,
  Linux,
}

impl GuestOs {
  pub fn parse_hint(raw: &str) -> DriverResult<Self> {
    match raw.trim().to_ascii_lowercase().as_str() {
      "windows" | "win" => Ok(Self::Windows),
      "linux" => Ok(Self::Linux),
      other => Err(DriverError::InvalidInput {
        message: format!("{ENV_VBOX_GUEST_OS} must be 'windows' or 'linux', got {other:?}"),
      }),
    }
  }

  /// Infers guest OS family from VirtualBox `showvminfo --machinereadable` `ostype="..."`.
  pub fn from_ostype(ostype: &str) -> Self {
    if ostype.to_ascii_lowercase().contains("win") {
      Self::Windows
    } else {
      Self::Linux
    }
  }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VboxConfig {
  pub vm: String,
  pub vboxmanage_path: Option<PathBuf>,
  pub guest_user: Option<String>,
  pub guest_password: Option<String>,
  pub guest_os: Option<GuestOs>,
}

impl VboxConfig {
  pub fn new(vm: impl Into<String>) -> Self {
    Self {
      vm: vm.into(),
      vboxmanage_path: None,
      guest_user: None,
      guest_password: None,
      guest_os: None,
    }
  }

  /// Reads VirtualBox configuration from environment variables.
  ///
  /// Returns `Ok(None)` when `AUV_VBOX_VM` is unset or empty/whitespace.
  pub fn from_env() -> DriverResult<Option<Self>> {
    Self::from_lookup(|name| std::env::var(name).ok())
  }

  pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> DriverResult<Option<Self>> {
    let Some(vm) = lookup(ENV_VBOX_VM).map(|value| value.trim().to_string()).filter(|value| !value.is_empty()) else {
      return Ok(None);
    };
    let vboxmanage_path = lookup(ENV_VBOXMANAGE).map(|value| value.trim().to_string()).filter(|value| !value.is_empty()).map(PathBuf::from);
    let guest_user = lookup(ENV_VBOX_GUEST_USER).map(|value| value.trim().to_string()).filter(|value| !value.is_empty());
    let guest_password = lookup(ENV_VBOX_GUEST_PASSWORD).filter(|value| !value.is_empty());
    let guest_os = lookup(ENV_VBOX_GUEST_OS)
      .map(|value| value.trim().to_string())
      .filter(|value| !value.is_empty())
      .map(|value| GuestOs::parse_hint(&value))
      .transpose()?;

    Ok(Some(Self {
      vm,
      vboxmanage_path,
      guest_user,
      guest_password,
      guest_os,
    }))
  }

  pub fn validate(&self) -> DriverResult<()> {
    if self.vm.trim().is_empty() {
      return Err(DriverError::InvalidInput {
        message: format!("{ENV_VBOX_VM} must be a non-empty VirtualBox VM name or UUID"),
      });
    }
    Ok(())
  }

  pub fn guest_credentials(&self) -> DriverResult<(&str, &str)> {
    let user = self.guest_user.as_deref().filter(|value| !value.trim().is_empty());
    let password = self.guest_password.as_deref().filter(|value| !value.is_empty());
    match (user, password) {
      (Some(user), Some(password)) => Ok((user, password)),
      _ => Err(DriverError::FailedPrecondition {
        message: format!(
          "VirtualBox Guest Additions credentials are required for this operation; set {ENV_VBOX_GUEST_USER} and {ENV_VBOX_GUEST_PASSWORD}"
        ),
        recovery: Some(format!("export {ENV_VBOX_GUEST_USER} and {ENV_VBOX_GUEST_PASSWORD} for VM {:?}", self.vm)),
      }),
    }
  }

  pub fn resolve_vboxmanage(&self) -> DriverResult<PathBuf> {
    let path_env = std::env::var_os("PATH");
    resolve_vboxmanage_with(self.vboxmanage_path.as_deref(), path_env.as_deref(), cfg!(windows), Path::is_file)
  }
}

pub(crate) fn resolve_vboxmanage_with(
  configured: Option<&Path>,
  path_env: Option<&std::ffi::OsStr>,
  is_windows: bool,
  exists: impl Fn(&Path) -> bool,
) -> DriverResult<PathBuf> {
  if let Some(path) = configured {
    if exists(path) {
      return Ok(path.to_path_buf());
    }
    return Err(DriverError::NotFound {
      target: format!("VBoxManage executable at {}", path.display()),
    });
  }

  let exe_name = if is_windows {
    "VBoxManage.exe"
  } else {
    "VBoxManage"
  };
  if let Some(path_env) = path_env {
    for dir in std::env::split_paths(path_env) {
      let candidate = dir.join(exe_name);
      if exists(&candidate) {
        return Ok(candidate);
      }
    }
  }

  let fallbacks: &[&str] = if is_windows {
    &[r"C:\Program Files\Oracle\VirtualBox\VBoxManage.exe"]
  } else {
    &[
      "/usr/local/bin/VBoxManage",
      "/Applications/VirtualBox.app/Contents/MacOS/VBoxManage",
    ]
  };
  for candidate in fallbacks {
    let path = PathBuf::from(candidate);
    if exists(&path) {
      return Ok(path);
    }
  }

  Err(DriverError::NotFound {
    target: format!("VBoxManage executable (searched PATH and default install locations; override with {ENV_VBOXMANAGE})"),
  })
}

#[cfg(test)]
mod tests {
  use std::collections::HashMap;
  use std::ffi::OsString;

  use super::*;

  #[test]
  fn from_lookup_returns_none_when_vm_unset_or_blank() {
    assert_eq!(VboxConfig::from_lookup(|_| None).unwrap(), None);
    assert_eq!(VboxConfig::from_lookup(|k| (k == ENV_VBOX_VM).then(|| "   ".into())).unwrap(), None);
  }

  #[test]
  fn from_lookup_parses_all_supported_env_vars() {
    let vars = HashMap::from([
      (ENV_VBOX_VM, "win11-eval"),
      (ENV_VBOXMANAGE, r"D:\Tools\VBoxManage.exe"),
      (ENV_VBOX_GUEST_USER, "tester"),
      (ENV_VBOX_GUEST_PASSWORD, "s3cr3t"),
      (ENV_VBOX_GUEST_OS, "Windows"),
    ]);
    let config = VboxConfig::from_lookup(|k| vars.get(k).map(|v| (*v).to_string())).unwrap().expect("config should be present");
    assert_eq!(config.vm, "win11-eval");
    assert_eq!(config.vboxmanage_path, Some(PathBuf::from(r"D:\Tools\VBoxManage.exe")));
    assert_eq!(config.guest_user.as_deref(), Some("tester"));
    assert_eq!(config.guest_password.as_deref(), Some("s3cr3t"));
    assert_eq!(config.guest_os, Some(GuestOs::Windows));
  }

  #[test]
  fn from_lookup_rejects_invalid_guest_os() {
    let vars = HashMap::from([(ENV_VBOX_VM, "vm-1"), (ENV_VBOX_GUEST_OS, "solaris")]);
    let err = VboxConfig::from_lookup(|k| vars.get(k).map(|v| (*v).to_string())).unwrap_err();
    assert!(matches!(err, DriverError::InvalidInput { .. }));
  }

  #[test]
  fn guest_os_detects_windows_and_linux_ostypes() {
    assert_eq!(GuestOs::from_ostype("Windows11_64"), GuestOs::Windows);
    assert_eq!(GuestOs::from_ostype("Windows10_64"), GuestOs::Windows);
    assert_eq!(GuestOs::from_ostype("Ubuntu_64"), GuestOs::Linux);
    assert_eq!(GuestOs::from_ostype("Debian_64"), GuestOs::Linux);
  }

  #[test]
  fn missing_guest_credentials_returns_clear_error() {
    let config = VboxConfig::new("vm-1");
    let err = config.guest_credentials().unwrap_err();
    assert!(matches!(err, DriverError::FailedPrecondition { .. }));
    assert!(err.to_string().contains(ENV_VBOX_GUEST_USER));
    assert!(err.to_string().contains(ENV_VBOX_GUEST_PASSWORD));
  }

  #[test]
  fn resolve_vboxmanage_checks_configured_path_and_fallbacks() {
    let configured = PathBuf::from(r"C:\Custom\VBoxManage.exe");
    let found = resolve_vboxmanage_with(Some(&configured), None, true, |p| p == configured).unwrap();
    assert_eq!(found, configured);

    let win_default = PathBuf::from(r"C:\Program Files\Oracle\VirtualBox\VBoxManage.exe");
    let found = resolve_vboxmanage_with(None, Some(&OsString::from("")), true, |p| p == win_default).unwrap();
    assert_eq!(found, win_default);

    let mac_default = PathBuf::from("/Applications/VirtualBox.app/Contents/MacOS/VBoxManage");
    let found = resolve_vboxmanage_with(None, None, false, |p| p == mac_default).unwrap();
    assert_eq!(found, mac_default);

    let err = resolve_vboxmanage_with(None, None, true, |_| false).unwrap_err();
    assert!(matches!(err, DriverError::NotFound { .. }));
  }
}
