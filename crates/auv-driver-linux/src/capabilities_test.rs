use super::*;

#[test]
fn unsupported_capabilities_fail_without_opening_a_portal_or_delivering_input() {
  let session = crate::LinuxDriver::new().open_local().unwrap();
  assert!(matches!(session.now_playing(), Err(DriverError::Unsupported { .. })));
  assert!(matches!(session.control_media(MediaCommand::Play), Err(DriverError::Unsupported { .. })));
  assert!(matches!(
    session.focus_text(FocusTextOptions {
      app: "fixture".into(),
      selector: AxTextSelector::Query("fixture".into()),
      expected_role: None,
    }),
    Err(DriverError::Unsupported { .. })
  ));
  assert!(matches!(session.probe_permissions(), Err(DriverError::Unsupported { .. })));
}
