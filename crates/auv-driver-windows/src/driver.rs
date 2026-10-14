use auv_driver_common::{Driver, DriverDescriptor, DriverResult, DriverSession, InputPacing};

use crate::descriptor::{WindowsDriverDescriptor, windows_driver_descriptor};

#[derive(Clone, Copy, Debug, Default)]
pub struct WindowsDriver {
  input_pacing: InputPacing,
}

impl WindowsDriver {
  pub fn new() -> Self {
    Self::default()
  }

  /// Overrides fixed waits for newly opened sessions. SendInput pointer and
  /// key paths have no fixed waits; only the paste clipboard hold reads this.
  /// The default keeps every wait unchanged.
  pub fn with_input_pacing(mut self, pacing: InputPacing) -> Self {
    self.input_pacing = pacing;
    self
  }

  pub fn windows_descriptor(&self) -> WindowsDriverDescriptor {
    windows_driver_descriptor()
  }
}

#[derive(Clone, Copy, Debug)]
pub struct WindowsDriverSession {
  pub(crate) _private: (),
  pub(crate) pacing: InputPacing,
}

impl WindowsDriverSession {
  pub fn windows_descriptor(&self) -> WindowsDriverDescriptor {
    windows_driver_descriptor()
  }
}

impl Driver for WindowsDriver {
  type Session = WindowsDriverSession;

  fn descriptor(&self) -> DriverDescriptor {
    self.windows_descriptor().as_driver_descriptor()
  }

  fn open_local(&self) -> DriverResult<Self::Session> {
    // The host owns its DPI awareness; the driver only reports a host that would get
    // virtualized coordinates. See NOTICE(windows-dpi-awareness).
    #[cfg(target_os = "windows")]
    crate::dpi::warn_if_not_per_monitor_aware();
    Ok(WindowsDriverSession {
      _private: (),
      pacing: self.input_pacing,
    })
  }
}

impl DriverSession for WindowsDriverSession {
  fn descriptor(&self) -> DriverDescriptor {
    self.windows_descriptor().as_driver_descriptor()
  }
}

#[cfg(test)]
#[path = "driver_test.rs"]
mod tests;
