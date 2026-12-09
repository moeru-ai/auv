pub use auv_driver_common::*;
pub use auv_driver_vbox::{
  ENV_VBOX_GUEST_OS, ENV_VBOX_GUEST_PASSWORD, ENV_VBOX_GUEST_USER, ENV_VBOX_VM, ENV_VBOXMANAGE, GuestOs, VBOX_DRIVER_ID, VboxConfig,
  VboxDriver, VboxDriverSession,
};

#[cfg(feature = "overlay")]
pub use auv_driver_overlay as overlay;

mod session;

#[cfg(feature = "overlay")]
pub use session::LocalOverlayApi;
pub use session::{
  LocalAccessibilityApi, LocalApplicationApi, LocalClipboardApi, LocalDisplayApi, LocalInputApi, LocalPermissionApi, LocalVisionApi,
  LocalWindowApi,
};

use std::ops::{Deref, DerefMut};

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
use auv_driver_common::{DriverError, PlatformKind};

#[derive(Clone, Debug, Default)]
pub struct LocalDriver {
  #[cfg(target_os = "linux")]
  inner: auv_driver_linux::LinuxDriver,
  #[cfg(target_os = "macos")]
  inner: auv_driver_macos::MacosDriver,
  #[cfg(target_os = "windows")]
  inner: auv_driver_windows::WindowsDriver,
  vbox: Option<VboxDriver>,
}

impl LocalDriver {
  pub fn new() -> Self {
    Self {
      #[cfg(target_os = "linux")]
      inner: auv_driver_linux::LinuxDriver::new(),
      #[cfg(target_os = "macos")]
      inner: auv_driver_macos::MacosDriver::new(),
      #[cfg(target_os = "windows")]
      inner: auv_driver_windows::WindowsDriver::new(),
      vbox: None,
    }
  }

  /// Configures this local driver to dispatch to an out-of-band VirtualBox VM
  /// instead of the host OS desktop.
  pub fn with_vbox(mut self, config: VboxConfig) -> Self {
    self.vbox = Some(VboxDriver::new(config));
    self
  }

  /// Selects the Linux foreground input backend without affecting other platforms.
  #[cfg(target_os = "linux")]
  pub fn with_linux_input_backend(mut self, backend: LinuxInputBackend) -> Self {
    self.inner = self.inner.with_input_backend(backend);
    self
  }

  #[cfg(target_os = "linux")]
  pub fn with_linux_portal_app_id(mut self, app_id: String) -> DriverResult<Self> {
    self.inner = self.inner.with_portal_app_id(app_id)?;
    Ok(self)
  }

  #[cfg(target_os = "linux")]
  pub fn with_linux_portal_state_root(mut self, root: std::path::PathBuf) -> Self {
    self.inner = self.inner.with_portal_state_root(root);
    self
  }
}

#[derive(Clone, Debug)]
pub enum LocalDriverSession {
  #[cfg(target_os = "linux")]
  Linux(auv_driver_linux::LinuxDriverSession),
  #[cfg(target_os = "macos")]
  Macos(auv_driver_macos::MacosDriverSession),
  #[cfg(target_os = "windows")]
  Windows(auv_driver_windows::WindowsDriverSession),
  Vbox(VboxDriverSession),
}

impl LocalDriverSession {
  pub fn is_vbox(&self) -> bool {
    matches!(self, Self::Vbox(_))
  }

  pub fn vbox(&self) -> Option<&VboxDriverSession> {
    match self {
      Self::Vbox(session) => Some(session),
      #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
      _ => None,
    }
  }
}

pub fn open_local() -> DriverResult<LocalDriverSession> {
  LocalDriver::new().open_local()
}

// NOTICE(local-driver-deref): Inherent delegating methods on `LocalDriverSession`
// (see `session.rs`) shadow `Deref` for all cross-platform capability APIs so
// `LocalDriverSession::Vbox` dispatches cleanly at runtime. `Deref` remains only
// for legacy native-platform callers and tests when no VirtualBox VM is configured.
#[cfg(target_os = "linux")]
impl Deref for LocalDriverSession {
  type Target = auv_driver_linux::LinuxDriverSession;

  fn deref(&self) -> &Self::Target {
    match self {
      Self::Linux(session) => session,
      Self::Vbox(_) => panic!("cannot dereference LocalDriverSession::Vbox as LinuxDriverSession"),
    }
  }
}

#[cfg(target_os = "macos")]
impl Deref for LocalDriverSession {
  type Target = auv_driver_macos::MacosDriverSession;

  fn deref(&self) -> &Self::Target {
    match self {
      Self::Macos(session) => session,
      Self::Vbox(_) => panic!("cannot dereference LocalDriverSession::Vbox as MacosDriverSession"),
    }
  }
}

#[cfg(target_os = "windows")]
impl Deref for LocalDriverSession {
  type Target = auv_driver_windows::WindowsDriverSession;

  fn deref(&self) -> &Self::Target {
    match self {
      Self::Windows(session) => session,
      Self::Vbox(_) => panic!("cannot dereference LocalDriverSession::Vbox as WindowsDriverSession"),
    }
  }
}

#[cfg(target_os = "linux")]
impl DerefMut for LocalDriverSession {
  fn deref_mut(&mut self) -> &mut Self::Target {
    match self {
      Self::Linux(session) => session,
      Self::Vbox(_) => panic!("cannot dereference LocalDriverSession::Vbox as LinuxDriverSession"),
    }
  }
}

#[cfg(target_os = "macos")]
impl DerefMut for LocalDriverSession {
  fn deref_mut(&mut self) -> &mut Self::Target {
    match self {
      Self::Macos(session) => session,
      Self::Vbox(_) => panic!("cannot dereference LocalDriverSession::Vbox as MacosDriverSession"),
    }
  }
}

#[cfg(target_os = "windows")]
impl DerefMut for LocalDriverSession {
  fn deref_mut(&mut self) -> &mut Self::Target {
    match self {
      Self::Windows(session) => session,
      Self::Vbox(_) => panic!("cannot dereference LocalDriverSession::Vbox as WindowsDriverSession"),
    }
  }
}

impl Driver for LocalDriver {
  type Session = LocalDriverSession;

  fn descriptor(&self) -> DriverDescriptor {
    if let Some(vbox) = &self.vbox {
      return vbox.descriptor();
    }

    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    {
      return self.inner.descriptor();
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
      unsupported_local_descriptor()
    }
  }

  fn open_local(&self) -> DriverResult<Self::Session> {
    if let Some(vbox) = &self.vbox {
      return vbox.open_local().map(LocalDriverSession::Vbox);
    }

    #[cfg(target_os = "linux")]
    {
      return self.inner.open_local().map(LocalDriverSession::Linux);
    }

    #[cfg(target_os = "macos")]
    {
      return self.inner.open_local().map(LocalDriverSession::Macos);
    }

    #[cfg(target_os = "windows")]
    {
      return self.inner.open_local().map(LocalDriverSession::Windows);
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
      Err(DriverError::unsupported("driver.open_local"))
    }
  }
}

impl DriverSession for LocalDriverSession {
  fn descriptor(&self) -> DriverDescriptor {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => session.descriptor(),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => session.descriptor(),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => session.descriptor(),
      Self::Vbox(session) => session.descriptor(),
    }
  }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn unsupported_local_descriptor() -> DriverDescriptor {
  DriverDescriptor {
    id: "unsupported.local",
    platform: PlatformKind::Remote,
    description: "unsupported local driver",
  }
}

#[cfg(test)]
#[path = "lib_test.rs"]
mod tests;

#[cfg(target_os = "linux")]
pub use auv_driver_linux::{LinuxPortalProbe, kde_authorization, probe_portals, set_kde_authorization, verify_portal_identity};

#[cfg(target_os = "linux")]
pub use auv_driver_linux::InputBackend as LinuxInputBackend;
