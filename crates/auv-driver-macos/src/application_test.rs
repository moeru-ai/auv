use super::*;

// ROOT CAUSE:
//
// AppleScript errors for missing applications depended on localized stderr.
// Validate before launch and keep a missing bundle distinct from backend failures.
#[test]
fn activation_rejects_blank_bundle_id() {
  let error = MacosDriverSession::new().applications().activate("  ", Duration::ZERO).unwrap_err();
  assert!(matches!(error, DriverError::InvalidInput { message } if message == "application activation requires a non-empty bundle id"));
}

#[cfg(target_os = "macos")]
#[test]
fn activation_reports_missing_bundle_id() {
  let error = MacosDriverSession::new().applications().activate("  invalid.example.auv.no-such-application  ", Duration::ZERO).unwrap_err();
  assert!(matches!(error, DriverError::NotFound { target } if target == r#"application "invalid.example.auv.no-such-application""#));
}

#[test]
fn activation_verification_distinguishes_verified_foreground_from_activation_only() {
  assert_eq!(
    activation_verification("com.apple.TextEdit", Ok("com.apple.TextEdit".to_string())),
    ApplicationActivationVerification::VerifiedForeground {
      observed_application_id: "com.apple.TextEdit".to_string(),
    }
  );
  assert_eq!(
    activation_verification("com.apple.TextEdit", Ok("com.apple.finder".to_string())),
    ApplicationActivationVerification::ForegroundMismatch {
      observed_application_id: "com.apple.finder".to_string(),
    }
  );
  assert_eq!(
    activation_verification("com.apple.TextEdit", Err("observation denied".to_string())),
    ApplicationActivationVerification::Unavailable {
      reason: "observation denied".to_string(),
    }
  );
}

#[test]
fn activation_verification_reports_unavailable_when_no_frontmost_bundle_id_was_observed() {
  assert_eq!(
    activation_verification("com.apple.TextEdit", Ok("  ".to_string())),
    ApplicationActivationVerification::Unavailable {
      reason: "live AX focus did not identify a frontmost application bundle id".to_string(),
    }
  );
}

// ROOT CAUSE:
//
// A stale workspace match cannot confirm activation. Missing AX permission
// must return immediately without waiting for another observation.
#[test]
fn missing_ax_permission_stops_without_retrying_or_using_a_cached_match() {
  let requested = "com.apple.TextEdit";
  let reason = "Accessibility permission missing";
  let mut observations = [
    Err(FrontmostUnavailable {
      reason: reason.into(),
      retryable: false,
    }),
    Ok(requested.to_owned()),
  ]
  .into_iter();
  let started = std::time::Instant::now();
  let result = wait_for_foreground(requested, LAUNCH_VERIFY_TIMEOUT, || observations.next().unwrap());
  assert!(started.elapsed() < Duration::from_secs(1));
  assert_eq!(
    result,
    ApplicationActivationVerification::Unavailable {
      reason: reason.into()
    }
  );
  assert_eq!(observations.len(), 1);
}

// ROOT CAUSE:
//
// AX can briefly return cannotComplete (-25204) or no focused application
// while foreground ownership changes. The first gap used to end verification.
#[test]
fn transient_ax_focus_gap_retries_until_a_live_match() {
  let requested = "com.apple.TextEdit";
  let mut observations = [
    Err(FrontmostUnavailable {
      reason: "AX cannot complete (-25204)".into(),
      retryable: true,
    }),
    Ok("com.apple.finder".into()),
    Err(FrontmostUnavailable {
      reason: "AX no value".into(),
      retryable: true,
    }),
    Ok(requested.to_owned()),
  ]
  .into_iter();
  let result = wait_for_foreground(requested, ACTIVATE_VERIFY_TIMEOUT, || observations.next().unwrap());
  assert_eq!(
    result,
    ApplicationActivationVerification::VerifiedForeground {
      observed_application_id: requested.into()
    }
  );
  assert_eq!(observations.len(), 0);
}

#[test]
fn transient_ax_focus_at_deadline_preserves_the_last_reason() {
  let mut reads = 0;
  let result = wait_for_foreground("com.apple.TextEdit", ACTIVATION_VERIFY_INTERVAL * 3, || {
    reads += 1;
    Err(FrontmostUnavailable {
      reason: format!("AX focus missing on read {reads}"),
      retryable: true,
    })
  });
  assert!(reads > 1);
  assert_eq!(
    result,
    ApplicationActivationVerification::Unavailable {
      reason: format!("AX focus missing on read {reads}")
    }
  );
}

#[test]
fn activation_verification_matches_bundle_ids_case_insensitively() {
  assert_eq!(
    activation_verification("com.apple.textedit", Ok("com.apple.TextEdit".to_string())),
    ApplicationActivationVerification::VerifiedForeground {
      observed_application_id: "com.apple.TextEdit".to_string(),
    }
  );
}

// ROOT CAUSE:
//
// If application.activate had to launch an application through `open -b` (AppleScript
// cannot launch some apps, such as Calculator: error -600), the single
// frontmost check ran 150 ms later, before the application reached the
// front, so a successful activation reported a foreground mismatch.
//
// The fix keeps re-observing until the requested application is frontmost or
// the verification budget runs out.
#[test]
fn foreground_wait_returns_once_the_launched_application_is_frontmost() {
  let mut observations = [
    "com.apple.finder",
    "com.apple.finder",
    "com.apple.calculator",
  ]
  .into_iter();
  let verification = wait_for_foreground("com.apple.calculator", Duration::from_secs(5), || {
    Ok(observations.next().unwrap_or("com.apple.finder").to_string())
  });
  assert_eq!(
    verification,
    ApplicationActivationVerification::VerifiedForeground {
      observed_application_id: "com.apple.calculator".to_string(),
    }
  );
  assert_eq!(
    wait_for_foreground("com.apple.calculator", Duration::ZERO, || Ok("com.apple.finder".to_string())),
    ApplicationActivationVerification::ForegroundMismatch {
      observed_application_id: "com.apple.finder".to_string(),
    }
  );
}

// ROOT CAUSE:
//
// LaunchServices sends Reopen to a running application, which can open an
// unwanted window or document panel. Prefer AX when it can bring the app forward.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "activates an already-running AUV_TEST_BUNDLE_ID; requires AX and Screen Recording"]
fn activating_running_application_preserves_window_count() {
  use crate::native::window::ListWindowsOptions;

  let bundle = std::env::var("AUV_TEST_BUNDLE_ID").expect("set AUV_TEST_BUNDLE_ID to an AX-activatable running app");
  let pid = crate::native::window::running_application_pid(&bundle).unwrap();
  assert!(pid > 0, "select one running instance");
  let count = || {
    crate::native::window::list_windows(ListWindowsOptions::app_windows(256, &bundle))
      .unwrap()
      .windows
      .into_iter()
      .filter(|window| window.owner_pid == pid)
      .count()
  };
  let before = count();
  let result = MacosDriverSession::new().applications().activate(&bundle, Duration::from_millis(500)).unwrap();
  assert!(matches!(result.verification, ApplicationActivationVerification::VerifiedForeground { .. }));
  assert_eq!(crate::native::window::running_application_pid(&bundle).unwrap(), pid);
  assert_eq!(count(), before);
}
