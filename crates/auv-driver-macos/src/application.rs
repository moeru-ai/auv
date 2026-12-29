//! Application-scoped control for macOS workflows that do not require a
//! WindowServer capture target.

use std::time::Duration;

use auv_driver_common::application::{
  ApplicationActivationMethod, ApplicationActivationResult, ApplicationActivationVerification, ApplicationIdKind,
};
use auv_driver_common::error::{DriverError, DriverResult};

use crate::MacosDriverSession;
use crate::native::window::FrontmostUnavailable;

/// Typed application control that is independent of `CGWindowID` discovery.
///
/// Use this for foreground AX/keyboard workflows that target an application by
/// application id, which on macOS is the bundle id that `window.list` reports.
/// Screenshot, coordinate, and window-targeted input paths should continue to
/// resolve a concrete window through `WindowApi`.
#[derive(Clone, Copy, Debug)]
pub struct ApplicationApi<'a> {
  session: &'a MacosDriverSession,
}

impl MacosDriverSession {
  pub fn applications(&self) -> ApplicationApi<'_> {
    ApplicationApi { session: self }
  }
}

impl ApplicationApi<'_> {
  /// Activates the application with this bundle id, waits `settle`, and
  /// reports whether live AX focus confirms it is frontmost.
  pub fn activate(&self, application_id: &str, settle: Duration) -> DriverResult<ApplicationActivationResult> {
    let _ = self.session;
    let application_id = application_id.trim();
    if application_id.is_empty() {
      return Err(DriverError::InvalidInput {
        message: "application activation requires a non-empty bundle id".into(),
      });
    }
    let launched = crate::native::window::activate_application(application_id)?;

    let _ = settle;
    #[cfg(target_os = "macos")]
    if !settle.is_zero() {
      std::thread::sleep(settle);
    }

    let requested_application_id = application_id.to_string();
    let verify_within = if launched {
      LAUNCH_VERIFY_TIMEOUT
    } else {
      ACTIVATE_VERIFY_TIMEOUT
    };
    let verification = wait_for_foreground(&requested_application_id, verify_within, || {
      crate::native::window::live_frontmost_application_id(&requested_application_id)
    });
    Ok(ApplicationActivationResult {
      verification,
      requested_application_id,
      application_id_kind: ApplicationIdKind::BundleId,
      // TODO(macos-application-activation-method): retain the legacy wire value
      // until the proto and JS SDK can add native activation together.
      method: ApplicationActivationMethod::AppleScriptActivate,
      // Application activation does not identify which window came forward.
      activated_window: None,
      // TODO(macos-activation-window-observation): populate the #324 window
      // observation by matching the window-list snapshot's owner bundle ids
      // once that matching is validated on macOS. This phase establishes the
      // shared contract and the Windows producer; `None` means this driver
      // version did not observe, never that the app owns no window.
      window_observation: None,
    })
  }
}

/// How long activation keeps checking the frontmost application after a
/// LaunchServices launch.
///
/// NOTICE: LaunchServices can return before a launched application reaches the
/// front, so one check right after the 150 ms `application.activate` settle reported
/// `foreground_mismatch` for an activation that succeeded. Live AX focus
/// can also be briefly unavailable while the foreground application changes.
const LAUNCH_VERIFY_TIMEOUT: Duration = Duration::from_secs(5);

/// How long activation keeps checking the frontmost application after
/// a request to bring a running application forward.
///
/// NOTICE: activation can return before WindowServer reports the
/// application frontmost. On macOS 26, activating TextEdit while Calculator
/// was frontmost observed Calculator after the 150 ms settle, and TextEdit
/// came forward a moment later. A running application comes forward much
/// sooner than a launch, so this budget is shorter.
const ACTIVATE_VERIFY_TIMEOUT: Duration = Duration::from_secs(2);
const ACTIVATION_VERIFY_INTERVAL: Duration = Duration::from_millis(50);

/// Re-observes the frontmost application until it is the requested one or
/// `timeout` runs out, and returns the last verification.
fn wait_for_foreground(
  requested_bundle_id: &str,
  timeout: Duration,
  mut observe: impl FnMut() -> Result<String, FrontmostUnavailable>,
) -> ApplicationActivationVerification {
  let deadline = std::time::Instant::now() + timeout;
  loop {
    let observation = observe();
    let permanent = matches!(&observation, Err(error) if !error.retryable);
    let verification = activation_verification(requested_bundle_id, observation.map_err(|error| error.reason));
    if permanent || matches!(verification, ApplicationActivationVerification::VerifiedForeground { .. }) {
      return verification;
    }
    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
    if remaining <= ACTIVATION_VERIFY_INTERVAL {
      return verification;
    }
    std::thread::sleep(ACTIVATION_VERIFY_INTERVAL);
    if std::time::Instant::now() >= deadline {
      return verification;
    }
  }
}

fn activation_verification(requested_bundle_id: &str, observation: Result<String, String>) -> ApplicationActivationVerification {
  match observation {
    Ok(observed_bundle_id) if observed_bundle_id.eq_ignore_ascii_case(requested_bundle_id) => {
      ApplicationActivationVerification::VerifiedForeground {
        observed_application_id: observed_bundle_id,
      }
    }
    Ok(observed_bundle_id) if observed_bundle_id.trim().is_empty() => ApplicationActivationVerification::Unavailable {
      reason: "live AX focus did not identify a frontmost application bundle id".to_string(),
    },
    Ok(observed_bundle_id) => ApplicationActivationVerification::ForegroundMismatch {
      observed_application_id: observed_bundle_id,
    },
    Err(reason) => ApplicationActivationVerification::Unavailable { reason },
  }
}

#[cfg(test)]
#[path = "application_test.rs"]
mod tests;
