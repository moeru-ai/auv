//! Fixed waits that input backends insert between injected events.
//!
//! Every backend keeps its own measured default next to the event sequence it
//! paces (see the `NOTICE` comments at each call site). `InputPacing` carries
//! only caller overrides: `None` keeps the backend default, so
//! `InputPacing::default()` preserves current delivery behavior.
//!
//! The waits are workarounds for compositor, toolkit, or game sampling
//! behavior. Lowering them can drop or reorder input on some targets. Use
//! `InputPacing::minimal()` to measure injection latency without them, not as a
//! production setting.
use std::time::Duration;

use crate::error::{DriverError, DriverResult};

/// Selects the overall pacing profile in `InputPacing::from_env`.
pub const INPUT_PACING_ENV: &str = "AUV_INPUT_PACING";

/// Overrides for backend input waits. `None` keeps the backend default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InputPacing {
  /// Wait after a new virtual input device is created, before its first event.
  /// Linux uinput: 250 ms.
  pub device_ready: Option<Duration>,
  /// Wait after the pointer moves to a click target, before the first press.
  /// Linux uinput and portal: 20 ms. macOS global HID and Chromium-compatible
  /// window clicks: 15 ms.
  pub pointer_settle: Option<Duration>,
  /// Wait after each modifier transition around a click.
  /// Linux uinput: 40 ms.
  pub modifier_settle: Option<Duration>,
  /// Time a mouse button stays down within one click.
  /// Linux uinput and portal: 34 ms. macOS Chromium-compatible window clicks:
  /// 1 ms (primer and target pairs).
  pub button_hold: Option<Duration>,
  /// Wait after the off-screen primer click, before the target click.
  /// macOS Chromium-compatible window clicks: 100 ms.
  pub primer_settle: Option<Duration>,
  /// Wait after a window is activated for a foreground click or drag.
  /// macOS foreground window click and drag: 50 ms.
  pub activation_settle: Option<Duration>,
  /// Wait between the key steps of one text edit (select-all, delete, type,
  /// paste, submit). macOS foreground: 50 ms; macOS window-targeted: 100 ms
  /// after the delete step.
  pub key_step_gap: Option<Duration>,
  /// Time pasted text stays on the clipboard after the paste shortcut, before
  /// the user's clipboard is restored. macOS: 150 ms. Windows: 500 ms when a
  /// process other than the foreground application read the text first.
  /// Zero can restore the clipboard before the target reads the pasted text.
  pub paste_hold: Option<Duration>,
}

/// One named pacing field, used for environment overrides and reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputPacingField {
  DeviceReady,
  PointerSettle,
  ModifierSettle,
  ButtonHold,
  PrimerSettle,
  ActivationSettle,
  KeyStepGap,
  PasteHold,
}

impl InputPacingField {
  pub const ALL: [Self; 8] = [
    Self::DeviceReady,
    Self::PointerSettle,
    Self::ModifierSettle,
    Self::ButtonHold,
    Self::PrimerSettle,
    Self::ActivationSettle,
    Self::KeyStepGap,
    Self::PasteHold,
  ];

  /// Environment variable that overrides this field in milliseconds.
  pub fn env_var(self) -> &'static str {
    match self {
      Self::DeviceReady => "AUV_INPUT_PACING_DEVICE_READY_MS",
      Self::PointerSettle => "AUV_INPUT_PACING_POINTER_SETTLE_MS",
      Self::ModifierSettle => "AUV_INPUT_PACING_MODIFIER_SETTLE_MS",
      Self::ButtonHold => "AUV_INPUT_PACING_BUTTON_HOLD_MS",
      Self::PrimerSettle => "AUV_INPUT_PACING_PRIMER_SETTLE_MS",
      Self::ActivationSettle => "AUV_INPUT_PACING_ACTIVATION_SETTLE_MS",
      Self::KeyStepGap => "AUV_INPUT_PACING_KEY_STEP_GAP_MS",
      Self::PasteHold => "AUV_INPUT_PACING_PASTE_HOLD_MS",
    }
  }
}

impl InputPacing {
  /// Every wait set to zero, for latency measurement.
  pub fn minimal() -> Self {
    let mut pacing = Self::default();
    for field in InputPacingField::ALL {
      pacing.set(field, Duration::ZERO);
    }
    pacing
  }

  /// The override for `field`, or the backend's `default` when none is set.
  pub fn resolve(&self, field: InputPacingField, default: Duration) -> Duration {
    self.get(field).unwrap_or(default)
  }

  pub fn get(&self, field: InputPacingField) -> Option<Duration> {
    match field {
      InputPacingField::DeviceReady => self.device_ready,
      InputPacingField::PointerSettle => self.pointer_settle,
      InputPacingField::ModifierSettle => self.modifier_settle,
      InputPacingField::ButtonHold => self.button_hold,
      InputPacingField::PrimerSettle => self.primer_settle,
      InputPacingField::ActivationSettle => self.activation_settle,
      InputPacingField::KeyStepGap => self.key_step_gap,
      InputPacingField::PasteHold => self.paste_hold,
    }
  }

  pub fn set(&mut self, field: InputPacingField, value: Duration) {
    let slot = match field {
      InputPacingField::DeviceReady => &mut self.device_ready,
      InputPacingField::PointerSettle => &mut self.pointer_settle,
      InputPacingField::ModifierSettle => &mut self.modifier_settle,
      InputPacingField::ButtonHold => &mut self.button_hold,
      InputPacingField::PrimerSettle => &mut self.primer_settle,
      InputPacingField::ActivationSettle => &mut self.activation_settle,
      InputPacingField::KeyStepGap => &mut self.key_step_gap,
      InputPacingField::PasteHold => &mut self.paste_hold,
    };
    *slot = Some(value);
  }

  /// Reads `AUV_INPUT_PACING` (`default` or `minimal`), then applies each
  /// `AUV_INPUT_PACING_<FIELD>_MS` override on top of that profile.
  pub fn from_env() -> DriverResult<Self> {
    Self::from_lookup(|name| std::env::var(name).ok())
  }

  pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> DriverResult<Self> {
    let mut pacing = match lookup(INPUT_PACING_ENV).as_deref().map(str::trim) {
      None | Some("" | "default") => Self::default(),
      Some("minimal") => Self::minimal(),
      Some(other) => return Err(invalid(format!("{INPUT_PACING_ENV} must be default or minimal, got {other:?}"))),
    };
    for field in InputPacingField::ALL {
      if let Some(raw) = lookup(field.env_var()) {
        let millis = raw
          .trim()
          .parse::<f64>()
          .ok()
          .filter(|value| value.is_finite() && *value >= 0.0 && *value <= 60_000.0)
          .ok_or_else(|| invalid(format!("{} must be milliseconds between 0 and 60000, got {raw:?}", field.env_var())))?;
        pacing.set(field, Duration::from_secs_f64(millis / 1000.0));
      }
    }
    Ok(pacing)
  }
}

fn invalid(message: String) -> DriverError {
  DriverError::InvalidInput { message }
}

#[cfg(test)]
#[path = "input_pacing_test.rs"]
mod tests;
