use crate::WindowCapability as _;

use crate::{Driver, DriverDescriptor, DriverResult, DriverSession, LocalDriver, PlatformKind};

#[derive(Clone, Copy)]
struct TestDriver;

#[derive(Clone, Copy)]
struct TestSession;

impl Driver for TestDriver {
  type Session = TestSession;

  fn descriptor(&self) -> DriverDescriptor {
    DriverDescriptor {
      id: "test",
      platform: PlatformKind::Fixture,
      description: "test driver",
    }
  }

  fn open_local(&self) -> DriverResult<Self::Session> {
    Ok(TestSession)
  }
}

impl DriverSession for TestSession {
  fn descriptor(&self) -> DriverDescriptor {
    DriverDescriptor {
      id: "test-session",
      platform: PlatformKind::Fixture,
      description: "test session",
    }
  }
}

#[test]
fn driver_traits_use_typed_sessions() -> DriverResult<()> {
  let driver = TestDriver;
  let session = driver.open_local()?;

  assert_eq!(driver.descriptor().id, "test");
  assert_eq!(session.descriptor().description, "test session");

  let _ = PlatformKind::Macos;
  let _ = PlatformKind::Windows;
  let _ = PlatformKind::Linux;
  let _ = PlatformKind::Android;
  let _ = PlatformKind::Ios;
  let _ = PlatformKind::Browser;
  let _ = PlatformKind::Fixture;
  let _ = PlatformKind::Remote;

  Ok(())
}

#[test]
fn local_driver_descriptor_matches_target_platform() {
  let descriptor = LocalDriver::new().descriptor();

  assert_eq!(descriptor.id, expected_driver_id());
  assert_eq!(descriptor.platform, expected_platform());
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
#[test]
fn open_local_returns_target_platform_session() -> DriverResult<()> {
  let session = crate::open_local()?;
  let descriptor = session.descriptor();

  assert_eq!(descriptor.id, expected_driver_id());
  assert_eq!(descriptor.platform, expected_platform());

  Ok(())
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
#[test]
fn facade_dispatches_geometry_without_desktop_access() -> DriverResult<()> {
  let session = crate::open_local()?;

  let window = crate::Window {
    frame: crate::Rect::new(10.0, 20.0, 300.0, 200.0),
    reference: crate::WindowRef {
      id: "fixture".into(),
    },
    title: None,
    app_name: None,
    application_id: None,
    process_id: None,
    coordinate_space: crate::CoordinateSpace::Screen,
    is_main: false,
    is_visible: true,
    state: Default::default(),
  };
  let point = session.window_to_screen_point(&window, crate::WindowPoint::new(5.0, 6.0))?;
  assert_eq!(point.point(), crate::Point::new(15.0, 26.0));
  assert_eq!(session.screen_to_window_point(&window, point)?, crate::WindowPoint::new(5.0, 6.0));

  Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
#[test]
fn open_local_rejects_targets_without_local_desktop_driver() {
  let error = crate::open_local().expect_err("non-desktop target should not have a local desktop driver");

  assert_eq!(error.to_string(), "driver.open_local is not supported by this driver");
}

#[cfg(target_os = "linux")]
fn expected_platform() -> PlatformKind {
  PlatformKind::Linux
}

#[cfg(target_os = "macos")]
fn expected_platform() -> PlatformKind {
  PlatformKind::Macos
}

#[cfg(target_os = "windows")]
fn expected_platform() -> PlatformKind {
  PlatformKind::Windows
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn expected_platform() -> PlatformKind {
  PlatformKind::Remote
}

#[cfg(target_os = "linux")]
fn expected_driver_id() -> &'static str {
  "linux.desktop"
}

#[cfg(target_os = "macos")]
fn expected_driver_id() -> &'static str {
  "macos.desktop"
}

#[cfg(target_os = "windows")]
fn expected_driver_id() -> &'static str {
  "windows.desktop"
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn expected_driver_id() -> &'static str {
  "unsupported.local"
}

// The facade must preserve backend validation before any desktop IO.
#[test]
fn facade_preserves_display_validation_before_native_capture() {
  use crate::{CaptureOptions, DisplayCapability, DriverError};
  let session = crate::open_local().unwrap();
  let options = CaptureOptions {
    window: Some(crate::WindowRef {
      id: "fixture".into(),
    }),
    ..Default::default()
  };
  let error = session.capture_display(options.clone()).unwrap_err();
  assert!(matches!(error, DriverError::InvalidInput { .. }));
  let direct = match &session {
    #[cfg(target_os = "macos")]
    crate::LocalDriverSession::Macos(native) => native.capture_display(options),
    #[cfg(target_os = "windows")]
    crate::LocalDriverSession::Windows(native) => native.capture_display(options),
    #[cfg(target_os = "linux")]
    crate::LocalDriverSession::Linux(native) => native.capture_display(options),
  }
  .unwrap_err();
  assert_eq!(error.to_string(), direct.to_string());
}

#[test]
fn local_session_implements_each_independent_capability() {
  fn requires_capabilities<
    T: crate::DriverSession
      + crate::DisplayCapability
      + crate::WindowCapability
      + crate::WindowInput
      + crate::KeyboardCapability
      + crate::PointerCapability
      + crate::ClipboardCapability
      + crate::VisionCapability
      + crate::ApplicationCapability
      + crate::AccessibilityCapability
      + crate::PermissionCapability
      + crate::MediaCapability,
  >() {
  }
  requires_capabilities::<crate::LocalDriverSession>();
  #[cfg(feature = "overlay")]
  fn requires_overlay<T: crate::OverlayCapability>() {}
  #[cfg(feature = "overlay")]
  requires_overlay::<crate::LocalDriverSession>();
}
