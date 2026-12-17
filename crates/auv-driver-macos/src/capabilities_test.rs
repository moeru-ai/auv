use super::*;

#[test]
fn media_provider_errors_keep_the_shared_failure_category() {
  assert!(matches!(media_error(auv_media_macos::MediaError::Unsupported), DriverError::Unsupported { .. }));
  let error = media_error(auv_media_macos::MediaError::Native {
    message: "verification read failed".into(),
    recovery_hint: "inspect state before retrying".into(),
  });
  assert!(matches!(error, DriverError::Backend { .. }));
  assert!(error.to_string().contains("verification read failed"));
  assert!(error.to_string().contains("inspect state before retrying"));
}
