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

// ROOT CAUSE:
//
// If `open_window_stream` received a negative or above-`u32::MAX` window id,
// `window_number` parsed it as `i64` and crossed into Swift, returning a
// `Backend` error instead of `InvalidInput`.
//
// Before the fix, `open_window_stream` differed from `open_display_stream`,
// which rejects non-`u32` ids as `InvalidInput` before calling ScreenCaptureKit.
// The fix validates `CGWindowID` (`u32`) bounds in Rust and returns
// `InvalidInput`.
#[cfg(target_os = "macos")]
#[test]
fn window_streams_reject_out_of_range_window_ids_as_invalid_input() {
  use auv_driver_common::{CaptureStreamCapability, CoordinateSpace, DriverError, Rect, StreamConfig, Window, WindowRef};

  let session = MacosDriver::new().open_local().expect("session should open");
  for bad_id in ["-1", "4294967296"] {
    let window = Window {
      reference: WindowRef {
        id: bad_id.to_string(),
      },
      title: None,
      app_name: None,
      application_id: None,
      process_id: None,
      frame: Rect::new(0., 0., 400., 300.),
      coordinate_space: CoordinateSpace::Screen,
      is_main: false,
      is_visible: true,
      state: Default::default(),
    };
    let error = session
      .open_window_stream(&window, StreamConfig::default(), std::sync::Arc::new(NoSink))
      .err()
      .expect("an out-of-range window id is refused");
    assert!(matches!(&error, DriverError::InvalidInput { message } if message.contains(bad_id)), "{error:?}");
  }
}
