use auv_driver_common::{Driver, DriverSession, PlatformKind};

use crate::LinuxDriver;

#[test]
fn descriptor_uses_desktop_namespace() {
  let descriptor = LinuxDriver::new().linux_descriptor();

  assert_eq!(descriptor.id, "linux.desktop");
  assert_eq!(descriptor.platform, PlatformKind::Linux);
}

#[test]
fn session_exposes_driver_descriptor() {
  let driver = LinuxDriver::new();
  let session = driver.open_local().expect("session should open");

  assert_eq!(session.linux_descriptor(), driver.linux_descriptor());
  assert_eq!(DriverSession::descriptor(&session), driver.linux_descriptor().as_driver_descriptor());
}

#[cfg(target_os = "linux")]
#[test]
fn portal_identity_accepts_ashpd_app_id_at_configuration() {
  // The former three-component rule rejected IDs accepted by Portal registration.
  let driver = LinuxDriver::new().with_portal_app_id("org.Example".into()).unwrap();
  let session = driver.open_local().unwrap();
  let state = session.state.lock().unwrap();
  assert_eq!(state.portal_app_id.as_deref(), Some("org.Example"));
}

#[cfg(target_os = "linux")]
#[test]
fn portal_identity_reports_invalid_input_before_opening_a_session() {
  assert!(matches!(
    LinuxDriver::new().with_portal_app_id("org.123.Example".into()),
    Err(auv_driver_common::DriverError::InvalidInput { .. })
  ));
}

#[test]
fn input_timing_defaults_keep_each_backend_s_previous_waits() {
  use std::time::Duration;

  use crate::{InputBackend, InputTiming};
  let ms = Duration::from_millis;
  let portal = InputTiming::for_backend(InputBackend::Portal);
  assert_eq!((portal.pointer_settle, portal.button_hold, portal.modifier_settle, portal.device_ready), (ms(20), ms(34), ms(0), ms(0)));
  assert_eq!(InputTiming::for_backend(InputBackend::WaylandVirtual), portal);
  assert_eq!(InputTiming::default(), portal);
  let uinput = InputTiming::for_backend(InputBackend::Uinput);
  assert_eq!((uinput.pointer_settle, uinput.button_hold, uinput.modifier_settle, uinput.device_ready), (ms(20), ms(34), ms(40), ms(250)));
}

#[test]
fn sessions_use_the_selected_backend_s_timing_unless_one_is_configured() {
  use crate::{InputBackend, InputTiming};
  let timing = |driver: LinuxDriver| driver.open_local().unwrap().state.lock().unwrap().input_timing;

  assert_eq!(timing(LinuxDriver::new().with_input_backend(InputBackend::Uinput)), InputTiming::for_backend(InputBackend::Uinput));
  // The configured timing wins whichever builder call runs first.
  assert_eq!(timing(LinuxDriver::new().with_input_timing(InputTiming::ZERO).with_input_backend(InputBackend::Uinput)), InputTiming::ZERO);
  assert_eq!(timing(LinuxDriver::new().with_input_backend(InputBackend::Uinput).with_input_timing(InputTiming::ZERO)), InputTiming::ZERO);
}
