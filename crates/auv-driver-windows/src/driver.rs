use auv_driver_common::{CaptureStreamCapability, Driver, DriverDescriptor, DriverResult, DriverSession};

use crate::descriptor::{WindowsDriverDescriptor, windows_driver_descriptor};

#[derive(Clone, Copy, Debug, Default)]
pub struct WindowsDriver;

impl WindowsDriver {
  pub fn new() -> Self {
    Self
  }

  pub fn windows_descriptor(&self) -> WindowsDriverDescriptor {
    windows_driver_descriptor()
  }
}

#[derive(Clone, Copy, Debug)]
pub struct WindowsDriverSession {
  pub(crate) _private: (),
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
    Ok(WindowsDriverSession { _private: () })
  }
}

/// Windows streams windows through Windows.Graphics.Capture.
///
/// TODO(windows-display-streams): display streams keep the Unsupported default; no Runner
/// consumer needs them yet. A WGC monitor item (`item_for_monitor`) can back them when one does.
impl CaptureStreamCapability for WindowsDriverSession {
  #[cfg(target_os = "windows")]
  fn open_window_stream(
    &self,
    window: &auv_driver_common::Window,
    config: auv_driver_common::StreamConfig,
    sink: std::sync::Arc<dyn auv_driver_common::FrameSink>,
  ) -> DriverResult<Box<dyn auv_driver_common::CaptureStream>> {
    Ok(Box::new(crate::capture_stream::open_window_stream(window, config, sink)?))
  }
}

/// Windows encodes resident stream frames with a hardware Media Foundation H.264 encoder on the
/// device the streams capture into, without a CPU copy.
impl auv_driver_common::VideoEncoderCapability for WindowsDriverSession {
  #[cfg(target_os = "windows")]
  fn open_video_encoder(
    &self,
    config: auv_driver_common::VideoEncoderConfig,
    sink: std::sync::Arc<dyn auv_driver_common::EncodedSink>,
  ) -> DriverResult<Box<dyn auv_driver_common::VideoEncoder>> {
    Ok(Box::new(crate::wgc::open_video_encoder(config, sink)?))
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
