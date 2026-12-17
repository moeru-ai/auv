use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::media::{MediaCommand, MediaControlOutcome, NowPlayingState};
use crate::{
  ApplicationActivationResult, AxFocusResult, Capture, CaptureOptions, Click, ClickModifiers, DisplayCapture, DriverResult,
  FocusTextOptions, InputActionResult, InputPolicy, InputTarget, KeyPressOptions, KeyboardHold, KeyboardHoldId, KeyboardInput,
  KeyboardInputError, MouseButton, MoveMouseRequest, ObservedDisplays, OcrMatches, PasteTextOptions, PermissionProbe, Point, RegionCapture,
  RelativeRect, ScreenPoint, Scroll, Size, TextRecognition, TextRecognitionOptions, TypeTextOptions, WaitOptions, Window,
  WindowMutationOptions, WindowMutationResult, WindowPoint, WindowSelector, WindowStateTarget,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
#[serde(rename_all = "snake_case")]
pub enum PlatformKind {
  Macos,
  Windows,
  Linux,
  Android,
  Ios,
  Browser,
  Fixture,
  Remote,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriverDescriptor {
  pub id: &'static str,
  pub platform: PlatformKind,
  pub description: &'static str,
}

pub trait Driver {
  type Session: DriverSession;

  fn descriptor(&self) -> DriverDescriptor;

  fn open_local(&self) -> DriverResult<Self::Session>;
}

/// Session identity. Consumers add only the capability bounds they need;
/// implementing this trait alone does not promise desktop automation support.
pub trait DriverSession {
  fn descriptor(&self) -> DriverDescriptor;
}

/// Typed display operations; unsupported backends return `DriverError::Unsupported`.
pub trait DisplayCapability {
  fn list_displays(&self) -> DriverResult<ObservedDisplays>;
  fn capture_display(&self, options: CaptureOptions) -> DriverResult<DisplayCapture>;
  fn capture_display_region(&self, options: CaptureOptions) -> DriverResult<RegionCapture>;
}

/// Typed window operations; unsupported backends return `DriverError::Unsupported`.
pub trait WindowCapability {
  fn list_windows(&self) -> DriverResult<Vec<Window>>;
  fn get_window(&self, window_id: &str) -> DriverResult<Window>;
  fn resolve_window(&self, selector: WindowSelector) -> DriverResult<Window>;
  fn capture_window(&self, window: &Window) -> DriverResult<Capture>;
  fn capture_window_with(&self, window: &Window, options: CaptureOptions) -> DriverResult<Capture>;
  fn find_window_text(&self, window: &Window, query: &str, region: RelativeRect, wait: WaitOptions) -> DriverResult<OcrMatches>;
  fn wait_window_text(&self, window: &Window, query: &str, region: RelativeRect, wait: WaitOptions) -> DriverResult<OcrMatches>;
  fn window_to_screen_point(&self, window: &Window, point: WindowPoint) -> DriverResult<ScreenPoint>;
  fn screen_to_window_point(&self, window: &Window, point: ScreenPoint) -> DriverResult<WindowPoint>;
  fn set_window_frame(
    &self,
    window: &Window,
    origin: Option<Point>,
    size: Option<Size>,
    options: WindowMutationOptions,
  ) -> DriverResult<WindowMutationResult>;
  fn set_window_state(
    &self,
    window: &Window,
    state: WindowStateTarget,
    options: WindowMutationOptions,
  ) -> DriverResult<WindowMutationResult>;
  fn focus_window(&self, window: &Window, options: WindowMutationOptions) -> DriverResult<WindowMutationResult>;
}

/// Keyboard delivery and clipboard-assisted text entry. Results describe delivery,
/// not semantic success; sequence failures preserve partial progress.
pub trait KeyboardCapability {
  fn key_down(&self, target: &InputTarget, keys: Vec<String>, policy: InputPolicy, timeout: Duration) -> DriverResult<KeyboardHold>;
  fn key_up(&self, hold: KeyboardHoldId) -> DriverResult<InputActionResult>;
  fn hold_keys(&self, target: &InputTarget, keys: Vec<String>, policy: InputPolicy, duration: Duration) -> DriverResult<InputActionResult>;
  fn input_keyboard(
    &self,
    target: &InputTarget,
    inputs: Vec<KeyboardInput>,
    dry_run: bool,
  ) -> Result<Option<Vec<InputActionResult>>, KeyboardInputError>;
  fn type_text(&self, text: &str, options: TypeTextOptions) -> DriverResult<InputActionResult>;
  fn press_key(&self, options: KeyPressOptions) -> DriverResult<InputActionResult>;
  fn paste_text(&self, options: PasteTextOptions) -> DriverResult<InputActionResult>;
  fn copy(&self) -> DriverResult<()>;
  fn paste(&self) -> DriverResult<()>;
}

/// Pointer delivery and bounded logical mouse lifetimes. These operations do not
/// verify application semantics or own visual cursor overlays.
pub trait PointerCapability {
  fn drag_mouse(&self, request: MoveMouseRequest, button: MouseButton) -> DriverResult<(Point, InputActionResult)>;
  fn move_mouse(
    &self,
    request: MoveMouseRequest,
    notify: impl FnMut(crate::mouse_input::MotionEvent) -> bool,
  ) -> DriverResult<(Point, InputActionResult)>;
  fn hold_mouse(
    &self,
    target: &crate::InputTarget,
    mouse: u64,
    point: Point,
    button: MouseButton,
    duration: std::time::Duration,
  ) -> DriverResult<InputActionResult>;
  fn create_mouse(&self) -> DriverResult<u64>;
  fn remove_mouse(&self, mouse: u64) -> DriverResult<InputActionResult>;
  fn mouse_down(
    &self,
    target: &crate::InputTarget,
    mouse: u64,
    point: Point,
    button: MouseButton,
    timeout: std::time::Duration,
  ) -> DriverResult<InputActionResult>;
  fn mouse_up(&self, mouse: u64) -> DriverResult<InputActionResult>;
  fn move_mouse_to(&self, mouse: u64, point: Point) -> DriverResult<InputActionResult>;
  fn current_position(&self) -> DriverResult<Point>;
  fn move_to(&self, point: Point) -> DriverResult<InputActionResult>;
  fn click_at(&self, point: Point, button: MouseButton, click: Click, modifiers: ClickModifiers) -> DriverResult<InputActionResult>;
  fn scroll_at(&self, point: Point, scroll: Scroll, settle: Duration) -> DriverResult<InputActionResult>;
}

/// Typed clipboard operations; unsupported backends return `DriverError::Unsupported`.
pub trait ClipboardCapability {
  fn snapshot_clipboard(&self) -> DriverResult<String>;
  fn restore_clipboard(&self, snapshot: &str) -> DriverResult<()>;
  fn set_clipboard_text(&self, text: &str) -> DriverResult<()>;
}

/// Typed vision operations; unsupported backends return `DriverError::Unsupported`.
pub trait VisionCapability {
  fn recognize_text_in_capture(&self, capture: &Capture, region: RelativeRect) -> DriverResult<TextRecognition>;
  fn recognize_text_in_capture_with_options(
    &self,
    capture: &Capture,
    region: RelativeRect,
    options: TextRecognitionOptions,
  ) -> DriverResult<TextRecognition>;
  fn find_text_in_capture(&self, capture: &Capture, query: &str, region: RelativeRect) -> DriverResult<OcrMatches>;
  fn find_text_in_capture_with_options(
    &self,
    capture: &Capture,
    query: &str,
    region: RelativeRect,
    options: TextRecognitionOptions,
  ) -> DriverResult<OcrMatches>;
}

/// Typed applications operations; unsupported backends return `DriverError::Unsupported`.
pub trait ApplicationCapability {
  fn activate_application(&self, application_id: &str, settle: Duration) -> DriverResult<ApplicationActivationResult>;
}

/// Typed accessibility operations; unsupported backends return `DriverError::Unsupported`.
pub trait AccessibilityCapability {
  fn focus_text(&self, options: FocusTextOptions) -> DriverResult<AxFocusResult>;
}

/// The existing macOS permission categories. Other platforms return unsupported;
/// their portal/UIPI diagnostics remain explicit native extensions.
pub trait PermissionCapability {
  fn probe_permissions(&self) -> DriverResult<PermissionProbe>;
}

/// Visual presentation, independent of input delivery and semantic verification.
/// Associated types belong to the overlay domain, which depends on driver-common;
/// naming them here avoids a dependency cycle with native rendering crates.
pub trait OverlayCapability {
  /// Scene type owned by the overlay domain.
  type Overlay;
  /// Presentation options owned by the overlay domain.
  type ShowOptions;
  fn show_overlay(&self, overlay: &Self::Overlay, options: Self::ShowOptions) -> DriverResult<()>;
  fn remove_overlay(&self) -> DriverResult<()>;
}

/// System-wide media reads and controls. Delivery and semantic verification remain separate.
pub trait MediaCapability {
  fn now_playing(&self) -> DriverResult<NowPlayingState>;
  /// A failure can follow delivery; inspect state before retrying a control.
  fn control_media(&self, command: MediaCommand) -> DriverResult<MediaControlOutcome>;
}

#[cfg(test)]
#[path = "traits_test.rs"]
mod tests;
