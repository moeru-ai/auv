use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::error::DriverResult;
use crate::geometry::WindowPoint;
use crate::window::Window;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseButton {
  #[default]
  Left,
  Right,
  Middle,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Click {
  Single,
  Double { interval: Duration },
  Repeated { count: u8, interval: Duration },
}

impl Click {
  /// Interval between presses when a caller asks for repeated clicks without
  /// one. Frontends and Runners apply this same value, so a CLI, SDK or Runner
  /// caller that omits the interval gets the same click.
  pub const DEFAULT_INTERVAL: Duration = Duration::from_millis(75);

  pub const fn count(&self) -> u8 {
    match self {
      Self::Single => 1,
      Self::Double { .. } => 2,
      Self::Repeated { count, .. } => *count,
    }
  }

  pub const fn interval(&self) -> Option<Duration> {
    match self {
      Self::Single => None,
      Self::Double { interval } | Self::Repeated { interval, .. } => Some(*interval),
    }
  }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PasteTextOptions {
  pub text: String,
  pub replace_existing: bool,
  pub submit: TextSubmit,
  pub settle: Duration,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextSubmit {
  #[default]
  No,
  Return,
  Search,
  Done,
  Go,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WaitOptions {
  pub timeout: Duration,
  pub poll_interval: Duration,
}

impl Default for WaitOptions {
  fn default() -> Self {
    Self {
      timeout: Duration::from_secs(5),
      poll_interval: Duration::from_millis(100),
    }
  }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputPolicy {
  BackgroundOnly,
  #[default]
  BackgroundPreferred,
  ForegroundPreferred,
  // TODO(input-policy-foreground-only): An exact forced-foreground mode is
  // deferred because foreground activation/restoration semantics are not yet
  // represented by ClickOptions; add it when that lifecycle contract lands.
}

impl InputPolicy {
  pub const fn as_str(self) -> &'static str {
    match self {
      Self::BackgroundOnly => "background_only",
      Self::BackgroundPreferred => "background_preferred",
      Self::ForegroundPreferred => "foreground_preferred",
    }
  }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivationPolicy {
  #[default]
  NoChange,
  Background,
  FocusWithoutRaise,
  Foreground {
    settle: Duration,
  },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrepareForInputOptions {
  pub activation: ActivationPolicy,
  pub preserve_frontmost: bool,
  pub install_focus_guard: bool,
  pub settle: Duration,
}

impl Default for PrepareForInputOptions {
  fn default() -> Self {
    Self {
      activation: ActivationPolicy::NoChange,
      preserve_frontmost: true,
      install_focus_guard: false,
      settle: Duration::ZERO,
    }
  }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct InputPreparationLease {
  restored: bool,
}

impl InputPreparationLease {
  pub const fn noop() -> Self {
    Self { restored: false }
  }

  pub fn mark_restored(&mut self) {
    self.restored = true;
  }

  pub const fn is_restored(&self) -> bool {
    self.restored
  }
}

/// Standard modifier state attached to a complete mouse click. Alt/Meta mean
/// Option/Command on macOS. This does not identify physical keyboard keys.
/// macOS stamps mouse-event flags without synthesizing keyboard transitions;
/// input-forwarding applications may need a different delivery contract.
/// Windows foreground and Linux portal input use scoped key transitions;
/// Meta means Windows/Super. Windows background supports Shift/Control only.
/// TODO(click-held-keys): ClickOptions does not bind a keyboard hold ID.
/// Cross-action modifier ownership awaits an approved combined input contract.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ClickModifiers {
  pub shift: bool,
  pub control: bool,
  pub alt: bool,
  pub meta: bool,
}

impl ClickModifiers {
  pub const fn is_empty(self) -> bool {
    !(self.shift || self.control || self.alt || self.meta)
  }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClickOptions {
  /// Mouse button for every down/up pair. Defaults to left.
  #[serde(default)]
  pub button: MouseButton,
  pub policy: InputPolicy,
  pub click: Click,
  pub window_strategy: WindowClickStrategy,
  /// Missing modifiers in existing recorded requests retain ordinary clicks.
  #[serde(default)]
  pub modifiers: ClickModifiers,
}

impl Default for ClickOptions {
  fn default() -> Self {
    Self {
      button: MouseButton::Left,
      policy: InputPolicy::BackgroundPreferred,
      click: Click::Single,
      window_strategy: WindowClickStrategy::default(),
      modifiers: ClickModifiers::default(),
    }
  }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowClickStrategy {
  /// Use the Chromium-compatible background window click route.
  ///
  /// This stamps extra window-routing fields and sends a CUA-derived synthetic
  /// event sequence for Chromium/WebView/Catalyst-style targets that ignore
  /// the narrower pid-targeted route.
  #[default]
  ChromiumCompatible,
  /// Use a direct pid-targeted mouse pair with window-local routing fields.
  PidTargeted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypeTextOptions {
  pub policy: InputPolicy,
  pub replace_existing: bool,
  pub submit: TextSubmit,
  pub inter_char_delay: Duration,
  pub allow_clipboard_fallback: bool,
  pub settle: Duration,
}

impl Default for TypeTextOptions {
  fn default() -> Self {
    Self {
      policy: InputPolicy::BackgroundPreferred,
      replace_existing: false,
      submit: TextSubmit::No,
      inter_char_delay: Duration::from_millis(8),
      allow_clipboard_fallback: false,
      settle: Duration::ZERO,
    }
  }
}

/// One action in an ordered keyboard input request. Policy is owned by each action,
/// so text options and the enclosing request cannot disagree.
/// This is also the payload of the Runner's target-bound keyboard RPC.
/// NOTICE(keyboard-hold-batch): held keys use separate KeyDown/KeyUp operations;
/// a cross-call hold cannot be represented as one completed batch action.
/// TODO(control-target): control selectors are intentionally separate; see
/// `2026-09-08-targeted-keyboard-contract.md`. Reopen only with an approved
/// driver contract for selecting and verifying an application-owned control.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyboardInput {
  PressKeys {
    options: PressKeysOptions,
    policy: InputPolicy,
  },
  TypeText {
    text: String,
    options: TypeTextOptions,
  },
  PasteText {
    options: PasteTextOptions,
    policy: InputPolicy,
  },
}

impl KeyboardInput {
  pub fn policy(&self) -> InputPolicy {
    match self {
      Self::PressKeys { policy, .. } | Self::PasteText { policy, .. } => *policy,
      Self::TypeText { options, .. } => options.policy,
    }
  }
}

/// Recipient scope for input preparation and delivery. Application selection
/// does not imply a window or text-control selection. A Window retains its
/// observed owner and id for exact-window validation.
#[derive(Clone, Debug, PartialEq)]
pub enum InputTarget {
  /// Explicit global input. No activation or recipient guarantee.
  Foreground,
  Application {
    /// Platform application id, as `Window::application_id` reports it.
    id: String,
  },
  Window(Window),
}

/// A key combination: keys go down in order and come up in reverse order. Modifiers
/// precede ordinary keys. Each repetition releases every key before the next.
/// Held input uses KeyDown/KeyUp or HoldKeys; counts are discrete presses.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PressKeysOptions {
  pub keys: Vec<String>,
  /// Complete key combination repetitions, in 1..=255.
  pub count: u32,
  /// Required and positive for repeated presses; zero for a single press.
  pub interval: Duration,
  pub settle: Duration,
}

impl Default for PressKeysOptions {
  fn default() -> Self {
    Self {
      keys: Vec::new(),
      count: 1,
      interval: Duration::ZERO,
      settle: Duration::ZERO,
    }
  }
}

impl From<KeyPressOptions> for PressKeysOptions {
  /// NOTICE: Released PressKey callers can supply shortcut strings. Retain this
  /// conversion until a versioned migration makes PressKey strictly single-key.
  /// Validation remains in the keyboard driver before any input or activation.
  fn from(options: KeyPressOptions) -> Self {
    let keys = crate::keyboard::split_key_combination(&options.key);
    Self {
      keys,
      settle: options.settle,
      ..Default::default()
    }
  }
}

/// Failure of an ordered input request. Completed actions are submission
/// evidence, not semantic verification. The failed action may have partial
/// effects; `completed_presses` counts only fully submitted key combination repetitions.
#[derive(Debug)]
pub struct KeyboardInputError {
  pub cause: crate::DriverError,
  pub progress: KeyboardInputProgress,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyboardInputProgress {
  pub action_index: usize,
  pub completed: Vec<InputActionResult>,
  pub completed_presses: u32,
}

impl std::fmt::Display for KeyboardInputError {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    write!(
      f,
      "keyboard action {} failed after {} complete actions and {} presses: {}",
      self.progress.action_index,
      self.progress.completed.len(),
      self.progress.completed_presses,
      self.cause
    )
  }
}

impl std::error::Error for KeyboardInputError {
  fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
    Some(&self.cause)
  }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyPressOptions {
  /// Physical key name/ANSI character, or a released shortcut spelling.
  /// Use TypeText for Unicode or layout-independent literal text.
  pub key: String,
  pub settle: Duration,
}

/// Scroll amount for one wheel-style scroll action.
///
/// Deltas are logical pixels in the target's window coordinate space (macOS
/// points, DPI-scaled Windows pixels, Wayland logical pixels). Positive
/// `delta_y` moves the viewport toward later content (scrolls down) and
/// positive `delta_x` moves it right, matching DOM `WheelEvent` and Playwright
/// `mouse.wheel`. Platform adapters own the conversion to native wheel units
/// and signs; the user's natural-scrolling preference does not apply to
/// synthetic input. See `docs/ai/references/driver/2026-10-06-scroll-delta-contract.md`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Scroll {
  pub delta_x: f64,
  pub delta_y: f64,
}

impl Scroll {
  pub const fn new(delta_x: f64, delta_y: f64) -> Self {
    Self { delta_x, delta_y }
  }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrollOptions {
  pub policy: InputPolicy,
  pub delivery_strategy: ScrollDeliveryStrategy,
  pub settle: Duration,
}

impl Default for ScrollOptions {
  fn default() -> Self {
    Self {
      policy: InputPolicy::BackgroundPreferred,
      delivery_strategy: ScrollDeliveryStrategy::default(),
      settle: Duration::ZERO,
    }
  }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScrollDeliveryCandidate {
  AxScroll,
  WindowTargetedWheel,
  WindowTargetedKeyboardScroll,
  ForegroundHid,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrollDeliveryStrategy {
  pub candidates: Vec<ScrollDeliveryCandidate>,
}

impl Default for ScrollDeliveryStrategy {
  fn default() -> Self {
    Self {
      candidates: vec![
        ScrollDeliveryCandidate::AxScroll,
        ScrollDeliveryCandidate::WindowTargetedWheel,
        ScrollDeliveryCandidate::ForegroundHid,
      ],
    }
  }
}

impl ScrollDeliveryStrategy {
  pub fn foreground_hid() -> Self {
    Self {
      candidates: vec![ScrollDeliveryCandidate::ForegroundHid],
    }
  }
}

/// Window-relative pointer input exposed consistently by desktop drivers.
///
/// Each platform adapter must either implement the operation or reject it as
/// unsupported. This keeps the capability contract shared without copying
/// another platform's delivery policy into an adapter that cannot provide it.
pub trait WindowInput {
  fn click(&self, window: &Window, point: WindowPoint, options: ClickOptions) -> DriverResult<InputActionResult>;

  fn scroll(&self, window: &Window, point: WindowPoint, scroll: Scroll, options: ScrollOptions) -> DriverResult<InputActionResult>;

  /// Logical pixels per native wheel unit. Timed scroll motion quantizes its
  /// cumulative target in this unit so the delivered total stays exact.
  fn scroll_quantum(&self) -> f64 {
    1.0
  }

  /// Spreads one scroll over time with a timing function. The first non-empty
  /// sample selects the delivery path; later samples reuse it. `notify`
  /// receives latest progress after each delivered or skipped sample.
  fn scroll_motion(
    &self,
    window: &Window,
    point: WindowPoint,
    motion: &crate::ScrollMotion,
    options: ScrollOptions,
    notify: &mut dyn FnMut(crate::ScrollMotionProgress),
  ) -> DriverResult<crate::ScrollMotionResult> {
    crate::scroll_motion::run_window_scroll_motion(self, window, point, motion, options, notify)
  }

  /// Delivers wheel input while the caller steers velocity through `control`,
  /// until it stops or cancels or the lease expires. The first non-empty
  /// sample selects the delivery path; later samples reuse it.
  fn scroll_stream(
    &self,
    window: &Window,
    point: WindowPoint,
    control: &crate::ScrollStreamControl,
    stream: crate::ScrollStreamOptions,
    options: ScrollOptions,
    notify: &mut dyn FnMut(crate::ScrollStreamProgress),
  ) -> DriverResult<crate::ScrollStreamResult> {
    crate::scroll_stream::run_window_scroll_stream(self, window, point, control, stream, options, notify)
  }

  /// Drags along `movement` while holding `button`, under one input admission.
  /// Movement points are screen coordinates, and the adapter sets
  /// `movement.target`. `ForegroundPreferred` foregrounds the window the same
  /// way as `click` and then uses desktop input. Background policies use the
  /// adapter's window-targeted route when it has one; otherwise the adapter
  /// follows its `click` policy.
  fn drag(
    &self,
    window: &Window,
    movement: crate::MoveMouseRequest,
    button: MouseButton,
    policy: InputPolicy,
  ) -> DriverResult<(crate::Point, InputActionResult)>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputDeliveryPath {
  Noop,
  AxPress,
  AxFocus,
  AxSetValue,
  AxScroll,
  AxSelectedText,
  WindowTargetedMouse,
  WindowTargetedWheel,
  WindowTargetedKeyboard,
  WindowTargetedKeyboardScroll,
  ClipboardPaste,
  ForegroundSystemEvents,
  Unsupported,
}

impl InputDeliveryPath {
  pub const fn as_str(self) -> &'static str {
    match self {
      Self::Noop => "noop",
      Self::AxPress => "ax_press",
      Self::AxFocus => "ax_focus",
      Self::AxSetValue => "ax_set_value",
      Self::AxScroll => "ax_scroll",
      Self::AxSelectedText => "ax_selected_text",
      Self::WindowTargetedMouse => "window_targeted_mouse",
      Self::WindowTargetedWheel => "window_targeted_wheel",
      Self::WindowTargetedKeyboard => "window_targeted_keyboard",
      Self::WindowTargetedKeyboardScroll => "window_targeted_keyboard_scroll",
      Self::ClipboardPaste => "clipboard_paste",
      Self::ForegroundSystemEvents => "foreground_system_events",
      Self::Unsupported => "unsupported",
    }
  }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisturbanceLevel {
  #[default]
  None,
  Temporary,
  Foreground,
  Unknown,
}

impl DisturbanceLevel {
  pub const fn as_str(self) -> &'static str {
    match self {
      Self::None => "none",
      Self::Temporary => "temporary",
      Self::Foreground => "foreground",
      Self::Unknown => "unknown",
    }
  }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputAttempt {
  pub path: InputDeliveryPath,
  pub succeeded: bool,
  pub message: Option<String>,
}

impl InputAttempt {
  pub fn success(path: InputDeliveryPath) -> Self {
    Self {
      path,
      succeeded: true,
      message: None,
    }
  }

  pub fn failure(path: InputDeliveryPath, message: impl Into<String>) -> Self {
    Self {
      path,
      succeeded: false,
      message: Some(message.into()),
    }
  }
}

/// Canonical artifact purpose used by recording adapters for
/// [`InputActionResult`] JSON.
pub const INPUT_ACTION_RESULT_PURPOSE: &str = "auv.driver.input_action_result";

/// Persisted record of one driver input delivery — clicks, scrolls,
/// text submission, etc. Captures the attempt sequence, the path that
/// ultimately succeeded (or the failure mode), and the disturbance
/// levels the delivery caused on user-visible state (mouse, focus,
/// clipboard).
///
/// # Seam role
///
/// Current "what actually happened" input delivery evidence for action-
/// bearing operations. The archived candidate-action `ActionResolverDecision`
/// peer schema was removed; method-selection details should now be represented
/// through current operation records, verification records, and delivery
/// evidence instead of a separate resolver-decision artifact.
///
/// - **Upstream**: AUV's macOS smart-press path produces an
///   `InputActionResult` when it attempts typed delivery. Direct driver-
///   API consumers (recipes, typed commands invoking driver primitives)
///   construct `InputActionResult` the same way.
/// - **Downstream**: persisted as a standalone `input-action-result` JSON
///   artifact — **not** embedded in `OperationResult`. Read-side seam:
///   see the owning runtime or frontend's purpose-specific reader.
///
/// Do not introduce a new action-result schema beside `InputActionResult`
/// without owner approval.
///
/// TODO(operation-result-iar-ref): whether `OperationResult.evidence_artifacts`
/// should explicitly cite the standalone artifact is a separate slice.
///
/// TODO(input-action-result-api-version): this existing wire shape has no
/// version discriminator. Add producer stamping and reader validation together
/// only when an owner-approved versioning slice defines the compatibility rule.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputActionResult {
  pub selected_path: InputDeliveryPath,
  pub attempts: Vec<InputAttempt>,
  /// Whether a post-action readback proved the requested semantic effect.
  ///
  /// NOTICE(input-delivery-verification): A successful OS/driver dispatch is
  /// not consumption evidence. Raw CGEvent, SendInput, XTest, and AX action
  /// APIs can report success while the target ignores the event, so producers
  /// must leave this false unless they performed an explicit read-back.
  pub verified: bool,
  pub mouse_disturbance: DisturbanceLevel,
  pub focus_disturbance: DisturbanceLevel,
  pub clipboard_disturbance: DisturbanceLevel,
  /// The configurable waits the driver inserted while delivering this action.
  ///
  /// NOTICE(input-timing-evidence): only drivers with configurable input
  /// timing report this. Today that is Linux clicks (`LinuxInputTiming`).
  /// macOS and Windows waits are fixed delivery constants, and actions without
  /// configurable waits (moves, scrolls, keys, AX actions) insert none, so they
  /// report `None`. Records written before this field existed read as `None`.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub applied_timing: Option<AppliedInputTiming>,
}

/// Configurable waits one input action used, in whole milliseconds.
///
/// A wait is the per-event value the driver's schedule applied; `0` means the
/// schedule skipped it (configured as zero, or no event it follows, such as
/// `modifier_settle_ms` on a click without modifiers). The request (click
/// count, modifiers) tells how often each wait ran.
///
/// TODO(input-timing-evidence-device-ready): the Linux uinput `device_ready`
/// wait runs once when the input session opens, not per action, so it is not
/// recorded here; `auv doctor` reports it. Add it when a consumer needs to
/// attribute session-open latency to the action that opened the session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppliedInputTiming {
  /// After the pointer moved, before the first modifier or button press.
  pub pointer_settle_ms: u64,
  /// Between each successful button press and its release.
  pub button_hold_ms: u64,
  /// After each modifier press and release.
  pub modifier_settle_ms: u64,
}

impl InputActionResult {
  pub fn single_success(path: InputDeliveryPath) -> Self {
    Self {
      selected_path: path,
      attempts: vec![InputAttempt::success(path)],
      verified: false,
      mouse_disturbance: DisturbanceLevel::None,
      focus_disturbance: DisturbanceLevel::None,
      clipboard_disturbance: DisturbanceLevel::None,
      applied_timing: None,
    }
  }

  /// Returns the first failed delivery attempt's diagnostic.
  pub fn fallback_reason(&self) -> Option<&str> {
    self.attempts.iter().find(|attempt| !attempt.succeeded).and_then(|attempt| attempt.message.as_deref())
  }

  /// Validates invariants shared by direct results and persisted evidence.
  pub fn validate(&self) -> Result<(), String> {
    if self.attempts.iter().any(|attempt| attempt.succeeded && attempt.path != self.selected_path) {
      return Err("successful input attempt must match selected_path".to_string());
    }
    Ok(())
  }
}

/// Progress of one failed native input action. Submission never proves that
/// the target consumed the action. Inspect current state before another action.
///
/// NOTICE: absent progress is unknown, never `NotDelivered`. This receipt is
/// distinct from the completed-action/repetition counts in keyboard batches.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum InputActionProgress {
  /// The operation refused before calling its native input boundary.
  NotDelivered,
  /// A native call failed and may already have changed application state.
  DeliveryUncertain { action: InputActionResult },
  /// The native call accepted input, but the requested effect is unverified.
  Submitted { action: InputActionResult },
}

impl InputActionProgress {
  /// Rejects contradictory failure receipts before transport or recording.
  pub fn validate(&self) -> Result<(), String> {
    let (action, submitted) = match self {
      Self::NotDelivered => return Ok(()),
      Self::DeliveryUncertain { action } => (action, false),
      Self::Submitted { action } => (action, true),
    };
    action.validate()?;
    if action.verified || matches!(action.selected_path, InputDeliveryPath::Noop | InputDeliveryPath::Unsupported) {
      return Err("failed input progress requires an unverified native delivery path".into());
    }
    let last = action.attempts.last().ok_or("failed input progress requires a native attempt")?;
    if last.path != action.selected_path || last.succeeded != submitted {
      return Err("failed input progress contradicts its final native attempt".into());
    }
    Ok(())
  }
}

#[cfg(test)]
#[path = "input_test.rs"]
mod tests;
