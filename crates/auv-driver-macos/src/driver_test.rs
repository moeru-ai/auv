use auv_driver_common::{Driver, DriverSession, PlatformKind};

use crate::MacosDriver;

#[test]
fn descriptor_uses_desktop_namespace() {
  let descriptor = MacosDriver::new().macos_descriptor();

  assert_eq!(descriptor.id, "macos.desktop");
  assert_eq!(descriptor.platform, PlatformKind::Macos);
}

#[test]
fn session_exposes_driver_descriptor() {
  let driver = MacosDriver::new();
  let session = driver.open_local().expect("session should open");

  assert_eq!(session.macos_descriptor(), driver.macos_descriptor());
  assert_eq!(DriverSession::descriptor(&session), driver.macos_descriptor().as_driver_descriptor());
}

/// Discards everything; the stream must not open.
#[cfg(target_os = "macos")]
struct NoSink;

#[cfg(target_os = "macos")]
impl auv_driver_common::FrameSink for NoSink {
  fn frame(&self, _: auv_driver_common::StreamFrame) {}
  fn unchanged(&self, _: i64) {}
  fn interrupted(&self, _: auv_driver_common::StreamInterruption) {}
  fn resumed(&self) {}
}

// A display id that is not a `CGDirectDisplayID` is the caller's error and is
// rejected before ScreenCaptureKit is asked for anything.
#[cfg(target_os = "macos")]
#[test]
fn display_streams_reject_a_display_id_that_is_not_native() {
  use auv_driver_common::{CaptureStreamCapability, CoordinateSpace, Display, DriverError, Rect, StreamConfig};

  let session = MacosDriver::new().open_local().expect("session should open");
  let display = Display {
    id: "primary".to_string(),
    name: None,
    frame: Rect::new(0., 0., 1512., 982.),
    coordinate_space: CoordinateSpace::Screen,
    scale_factor: 2.,
    is_primary: true,
    is_builtin: None,
  };
  let error = session
    .open_display_stream(&display, StreamConfig::default(), std::sync::Arc::new(NoSink))
    .err()
    .expect("a non-numeric display id is refused");
  assert!(matches!(&error, DriverError::InvalidInput { message } if message.contains("primary")), "{error:?}");
}
