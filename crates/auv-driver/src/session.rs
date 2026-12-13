//! Runtime-dispatched session capability APIs for [`crate::LocalDriverSession`].
//!
//! Each wrapper delegates either to the host platform driver (`Linux` / `Macos` /
//! `Windows`) or to [`auv_driver_vbox::VboxDriverSession`] when an out-of-band
//! VirtualBox VM is configured.

use std::time::Duration;

use auv_driver_common::application::ApplicationActivationResult;
use auv_driver_common::capture::{Capture, CaptureOptions, DisplayCapture, RegionCapture};
use auv_driver_common::display::ObservedDisplays;
use auv_driver_common::error::{DriverError, DriverResult};
use auv_driver_common::geometry::{Point, RelativeRect, ScreenPoint, Size, WindowPoint};
use auv_driver_common::input::{
  Click, ClickModifiers, ClickOptions, InputActionResult, InputPolicy, InputTarget, KeyPressOptions, KeyboardInput, KeyboardInputError,
  MouseButton, PasteTextOptions, Scroll, ScrollOptions, TypeTextOptions, WaitOptions, WindowInput,
};
use auv_driver_common::mouse_input::MotionEvent;
use auv_driver_common::selector::WindowSelector;
use auv_driver_common::vision::{OcrMatches, TextRecognition, TextRecognitionOptions};
use auv_driver_common::window::{Window, WindowMutationOptions, WindowMutationResult, WindowStateTarget};
use auv_driver_common::{KeyboardHold, KeyboardHoldId, MoveMouseRequest};

use crate::LocalDriverSession;

macro_rules! dispatch_session {
  ($session:expr, |$inner:ident| $body:expr) => {
    match $session {
      #[cfg(target_os = "linux")]
      LocalDriverSession::Linux($inner) => $body,
      #[cfg(target_os = "macos")]
      LocalDriverSession::Macos($inner) => $body,
      #[cfg(target_os = "windows")]
      LocalDriverSession::Windows($inner) => $body,
      LocalDriverSession::Vbox($inner) => $body,
    }
  };
}

macro_rules! dispatch_variant {
  ($session:expr, $variant:ident, $op:literal, |$inner:ident| $body:expr) => {
    match $session {
      LocalDriverSession::$variant($inner) => $body,
      LocalDriverSession::Vbox(_) => Err(DriverError::unsupported($op)),
    }
  };
}

#[derive(Clone, Copy, Debug)]
pub struct LocalDisplayApi<'a> {
  session: &'a LocalDriverSession,
}

#[derive(Clone, Copy, Debug)]
pub struct LocalWindowApi<'a> {
  session: &'a LocalDriverSession,
}

#[derive(Clone, Copy, Debug)]
pub struct LocalVisionApi<'a> {
  session: &'a LocalDriverSession,
}

#[derive(Clone, Copy, Debug)]
pub struct LocalInputApi<'a> {
  session: &'a LocalDriverSession,
}

#[derive(Clone, Copy, Debug)]
pub struct LocalClipboardApi<'a> {
  session: &'a LocalDriverSession,
}

#[derive(Clone, Copy, Debug)]
pub struct LocalPermissionApi<'a> {
  session: &'a LocalDriverSession,
}

#[derive(Clone, Copy, Debug)]
pub struct LocalAccessibilityApi<'a> {
  session: &'a LocalDriverSession,
}

#[derive(Clone, Copy, Debug)]
pub struct LocalApplicationApi<'a> {
  session: &'a LocalDriverSession,
}

#[cfg(feature = "overlay")]
#[derive(Clone, Copy, Debug)]
pub struct LocalOverlayApi<'a> {
  session: &'a LocalDriverSession,
}

impl LocalDriverSession {
  pub fn display(&self) -> LocalDisplayApi<'_> {
    LocalDisplayApi { session: self }
  }

  pub fn window(&self) -> LocalWindowApi<'_> {
    LocalWindowApi { session: self }
  }

  pub fn vision(&self) -> LocalVisionApi<'_> {
    LocalVisionApi { session: self }
  }

  pub fn input(&self) -> LocalInputApi<'_> {
    LocalInputApi { session: self }
  }

  pub fn clipboard(&self) -> LocalClipboardApi<'_> {
    LocalClipboardApi { session: self }
  }

  pub fn permission(&self) -> LocalPermissionApi<'_> {
    LocalPermissionApi { session: self }
  }

  pub fn accessibility(&self) -> LocalAccessibilityApi<'_> {
    LocalAccessibilityApi { session: self }
  }

  pub fn applications(&self) -> LocalApplicationApi<'_> {
    LocalApplicationApi { session: self }
  }

  #[cfg(feature = "overlay")]
  pub fn overlay(&self) -> LocalOverlayApi<'_> {
    LocalOverlayApi { session: self }
  }

  #[cfg(target_os = "windows")]
  pub fn background(&self) -> DriverResult<auv_driver_windows::BackgroundSession> {
    dispatch_variant!(self, Windows, "background_session", |s| s.background())
  }
}

impl LocalDisplayApi<'_> {
  pub fn list(&self) -> DriverResult<ObservedDisplays> {
    dispatch_session!(self.session, |s| s.display().list())
  }

  pub fn capture(&self, options: CaptureOptions) -> DriverResult<DisplayCapture> {
    dispatch_session!(self.session, |s| s.display().capture(options))
  }

  pub fn capture_region(&self, options: CaptureOptions) -> DriverResult<RegionCapture> {
    dispatch_session!(self.session, |s| s.display().capture_region(options))
  }

  #[cfg(target_os = "windows")]
  pub fn capture_wgc(&self, selector: Option<&str>) -> DriverResult<DisplayCapture> {
    dispatch_variant!(self.session, Windows, "display.capture_wgc", |s| s.display().capture_wgc(selector))
  }
}

impl LocalWindowApi<'_> {
  pub fn list(&self) -> DriverResult<Vec<Window>> {
    dispatch_session!(self.session, |s| s.window().list())
  }

  pub fn get(&self, window_id: &str) -> DriverResult<Window> {
    dispatch_session!(self.session, |s| s.window().get(window_id))
  }

  pub fn resolve(&self, selector: WindowSelector) -> DriverResult<Window> {
    dispatch_session!(self.session, |s| s.window().resolve(selector))
  }

  pub fn activate(&self, window: &Window) -> DriverResult<()> {
    dispatch_session!(self.session, |s| s.window().activate(window))
  }

  pub fn capture(&self, window: &Window) -> DriverResult<Capture> {
    dispatch_session!(self.session, |s| s.window().capture(window))
  }

  pub fn capture_with(&self, window: &Window, options: CaptureOptions) -> DriverResult<Capture> {
    dispatch_session!(self.session, |s| s.window().capture_with(window, options))
  }

  #[cfg(target_os = "windows")]
  pub fn capture_wgc(&self, window: &Window) -> DriverResult<Capture> {
    dispatch_variant!(self.session, Windows, "window.capture_wgc", |s| s.window().capture_wgc(window))
  }

  pub fn to_screen_point(&self, window: &Window, point: WindowPoint) -> DriverResult<ScreenPoint> {
    dispatch_session!(self.session, |s| s.window().to_screen_point(window, point))
  }

  pub fn to_window_point(&self, window: &Window, point: ScreenPoint) -> DriverResult<WindowPoint> {
    dispatch_session!(self.session, |s| s.window().to_window_point(window, point))
  }

  pub fn find_text(&self, window: &Window, query: &str, region: RelativeRect, wait: WaitOptions) -> DriverResult<OcrMatches> {
    dispatch_session!(self.session, |s| s.window().find_text(window, query, region, wait))
  }

  pub fn wait_text(&self, window: &Window, query: &str, region: RelativeRect, wait: WaitOptions) -> DriverResult<OcrMatches> {
    dispatch_session!(self.session, |s| s.window().wait_text(window, query, region, wait))
  }

  pub fn set_frame(
    &self,
    window: &Window,
    origin: Option<Point>,
    size: Option<Size>,
    options: WindowMutationOptions,
  ) -> DriverResult<WindowMutationResult> {
    dispatch_session!(self.session, |s| s.window().set_frame(window, origin, size, options))
  }

  pub fn set_state(&self, window: &Window, state: WindowStateTarget, options: WindowMutationOptions) -> DriverResult<WindowMutationResult> {
    dispatch_session!(self.session, |s| s.window().set_state(window, state, options))
  }

  pub fn focus(&self, window: &Window, options: WindowMutationOptions) -> DriverResult<WindowMutationResult> {
    dispatch_session!(self.session, |s| s.window().focus(window, options))
  }

  #[cfg(target_os = "macos")]
  pub fn click_target(
    &self,
    target: &(impl auv_driver_common::Positional + ?Sized),
    options: ClickOptions,
  ) -> DriverResult<InputActionResult> {
    dispatch_variant!(self.session, Macos, "window.click_target", |s| s.window().click_target(target, options))
  }

  #[cfg(target_os = "macos")]
  pub fn prepare_for_input(
    &self,
    window: &Window,
    options: auv_driver_common::PrepareForInputOptions,
  ) -> DriverResult<auv_driver_common::InputPreparationLease> {
    dispatch_variant!(self.session, Macos, "window.prepare_for_input", |s| s.window().prepare_for_input(window, options))
  }

  #[cfg(target_os = "macos")]
  pub fn restore_input(&self, lease: auv_driver_common::InputPreparationLease) -> DriverResult<()> {
    dispatch_variant!(self.session, Macos, "window.restore_input", |s| s.window().restore_input(lease))
  }
}

impl WindowInput for LocalWindowApi<'_> {
  fn click(&self, window: &Window, point: WindowPoint, options: ClickOptions) -> DriverResult<InputActionResult> {
    dispatch_session!(self.session, |s| s.window().click(window, point, options))
  }

  fn scroll(&self, window: &Window, point: WindowPoint, scroll: Scroll, options: ScrollOptions) -> DriverResult<InputActionResult> {
    dispatch_session!(self.session, |s| s.window().scroll(window, point, scroll, options))
  }

  fn scroll_quantum(&self) -> f64 {
    dispatch_session!(self.session, |s| s.window().scroll_quantum())
  }

  fn drag(
    &self,
    window: &Window,
    movement: MoveMouseRequest,
    button: MouseButton,
    policy: InputPolicy,
  ) -> DriverResult<(Point, InputActionResult)> {
    dispatch_session!(self.session, |s| s.window().drag(window, movement, button, policy))
  }
}

impl LocalVisionApi<'_> {
  pub fn recognize_text_in_capture(&self, capture: &Capture, region: RelativeRect) -> DriverResult<TextRecognition> {
    dispatch_session!(self.session, |s| s.vision().recognize_text_in_capture(capture, region))
  }

  pub fn recognize_text_in_capture_with_options(
    &self,
    capture: &Capture,
    region: RelativeRect,
    options: TextRecognitionOptions,
  ) -> DriverResult<TextRecognition> {
    dispatch_session!(self.session, |s| s.vision().recognize_text_in_capture_with_options(capture, region, options))
  }

  pub fn find_text_in_capture(&self, capture: &Capture, query: &str, region: RelativeRect) -> DriverResult<OcrMatches> {
    dispatch_session!(self.session, |s| s.vision().find_text_in_capture(capture, query, region))
  }

  pub fn find_text_in_capture_with_options(
    &self,
    capture: &Capture,
    query: &str,
    region: RelativeRect,
    options: TextRecognitionOptions,
  ) -> DriverResult<OcrMatches> {
    dispatch_session!(self.session, |s| s.vision().find_text_in_capture_with_options(capture, query, region, options))
  }
}

impl LocalInputApi<'_> {
  pub fn drag_mouse(&self, request: MoveMouseRequest, button: MouseButton) -> DriverResult<(Point, InputActionResult)> {
    dispatch_session!(self.session, |s| s.input().drag_mouse(request, button))
  }

  pub fn move_mouse(&self, request: MoveMouseRequest, notify: impl FnMut(MotionEvent) -> bool) -> DriverResult<(Point, InputActionResult)> {
    dispatch_session!(self.session, |s| s.input().move_mouse(request, notify))
  }

  pub fn hold_mouse(
    &self,
    target: &InputTarget,
    mouse: u64,
    point: Point,
    button: MouseButton,
    duration: Duration,
  ) -> DriverResult<InputActionResult> {
    dispatch_session!(self.session, |s| s.input().hold_mouse(target, mouse, point, button, duration))
  }

  pub fn create_mouse(&self) -> DriverResult<u64> {
    dispatch_session!(self.session, |s| s.input().create_mouse())
  }

  pub fn remove_mouse(&self, mouse: u64) -> DriverResult<InputActionResult> {
    dispatch_session!(self.session, |s| s.input().remove_mouse(mouse))
  }

  pub fn mouse_down(
    &self,
    target: &InputTarget,
    mouse: u64,
    point: Point,
    button: MouseButton,
    timeout: Duration,
  ) -> DriverResult<InputActionResult> {
    dispatch_session!(self.session, |s| s.input().mouse_down(target, mouse, point, button, timeout))
  }

  pub fn mouse_up(&self, mouse: u64) -> DriverResult<InputActionResult> {
    dispatch_session!(self.session, |s| s.input().mouse_up(mouse))
  }

  pub fn move_mouse_to(&self, mouse: u64, point: Point) -> DriverResult<InputActionResult> {
    dispatch_session!(self.session, |s| s.input().move_mouse_to(mouse, point))
  }

  pub fn current_position(&self) -> DriverResult<Point> {
    dispatch_session!(self.session, |s| s.input().current_position())
  }

  pub fn move_to(&self, point: Point) -> DriverResult<InputActionResult> {
    dispatch_session!(self.session, |s| s.input().move_to(point))
  }

  pub fn click_at(&self, point: Point, button: MouseButton, click: Click, modifiers: ClickModifiers) -> DriverResult<InputActionResult> {
    dispatch_session!(self.session, |s| s.input().click_at(point, button, click, modifiers))
  }

  pub fn scroll_at(&self, point: Point, scroll: Scroll, settle: Duration) -> DriverResult<InputActionResult> {
    match self.session {
      #[cfg(target_os = "linux")]
      LocalDriverSession::Linux(s) => s.input().scroll_at(point, scroll, settle),
      #[cfg(target_os = "macos")]
      LocalDriverSession::Macos(_) => {
        let _ = (point, scroll, settle);
        Err(DriverError::unsupported("input.scroll_at"))
      }
      #[cfg(target_os = "windows")]
      LocalDriverSession::Windows(s) => s.input().scroll_at(point, scroll, settle),
      LocalDriverSession::Vbox(s) => s.input().scroll_at(point, scroll, settle),
    }
  }

  pub fn type_text(&self, text: &str, options: TypeTextOptions) -> DriverResult<InputActionResult> {
    dispatch_session!(self.session, |s| s.input().type_text(text, options))
  }

  pub fn press_key(&self, options: KeyPressOptions) -> DriverResult<InputActionResult> {
    dispatch_session!(self.session, |s| s.input().press_key(options))
  }

  pub fn input_keyboard(
    &self,
    target: &InputTarget,
    inputs: Vec<KeyboardInput>,
    dry_run: bool,
  ) -> Result<Option<Vec<InputActionResult>>, KeyboardInputError> {
    dispatch_session!(self.session, |s| s.input().input_keyboard(target, inputs, dry_run))
  }

  pub fn key_down(&self, target: &InputTarget, keys: Vec<String>, policy: InputPolicy, timeout: Duration) -> DriverResult<KeyboardHold> {
    dispatch_session!(self.session, |s| s.input().key_down(target, keys, policy, timeout))
  }

  pub fn key_up(&self, hold: KeyboardHoldId) -> DriverResult<InputActionResult> {
    dispatch_session!(self.session, |s| s.input().key_up(hold))
  }

  pub fn hold_keys(
    &self,
    target: &InputTarget,
    keys: Vec<String>,
    policy: InputPolicy,
    duration: Duration,
  ) -> DriverResult<InputActionResult> {
    dispatch_session!(self.session, |s| s.input().hold_keys(target, keys, policy, duration))
  }

  pub fn paste_text(&self, options: PasteTextOptions) -> DriverResult<InputActionResult> {
    dispatch_session!(self.session, |s| s.input().paste_text(options))
  }

  pub fn copy(&self) -> DriverResult<()> {
    dispatch_session!(self.session, |s| s.input().copy())
  }

  pub fn paste(&self) -> DriverResult<()> {
    dispatch_session!(self.session, |s| s.input().paste())
  }
}

impl LocalClipboardApi<'_> {
  pub fn snapshot(&self) -> DriverResult<String> {
    dispatch_session!(self.session, |s| s.clipboard().snapshot())
  }

  pub fn restore(&self, snapshot: &str) -> DriverResult<()> {
    dispatch_session!(self.session, |s| s.clipboard().restore(snapshot))
  }

  pub fn set_text(&self, text: &str) -> DriverResult<()> {
    dispatch_session!(self.session, |s| s.clipboard().set_text(text))
  }

  #[cfg(target_os = "windows")]
  pub fn snapshot_rich(&self) -> DriverResult<auv_driver_windows::ClipboardSnapshot> {
    dispatch_variant!(self.session, Windows, "clipboard.snapshot_rich", |s| s.clipboard().snapshot_rich())
  }

  #[cfg(target_os = "windows")]
  pub fn restore_rich(&self, snapshot: &auv_driver_windows::ClipboardSnapshot) -> DriverResult<()> {
    dispatch_variant!(self.session, Windows, "clipboard.restore_rich", |s| s.clipboard().restore_rich(snapshot))
  }
}

impl LocalPermissionApi<'_> {
  #[cfg(target_os = "macos")]
  pub fn probe(&self) -> DriverResult<auv_driver_common::PermissionProbe> {
    dispatch_variant!(self.session, Macos, "permission.probe", |s| s.permission().probe())
  }

  #[cfg(target_os = "linux")]
  pub fn probe(&self) -> auv_driver_common::PermissionProbe {
    match self.session {
      LocalDriverSession::Linux(s) => s.permission().probe(),
      LocalDriverSession::Vbox(_) => auv_driver_common::PermissionProbe::default(),
    }
  }

  #[cfg(target_os = "linux")]
  pub fn authorize_portals(&self) -> DriverResult<()> {
    dispatch_variant!(self.session, Linux, "permission.authorize_portals", |s| s.permission().authorize_portals())
  }

  #[cfg(target_os = "windows")]
  pub fn probe(&self) -> auv_driver_windows::WindowsPermissionProbe {
    match self.session {
      LocalDriverSession::Windows(s) => s.permission().probe(),
      LocalDriverSession::Vbox(_) => auv_driver_windows::WindowsPermissionProbe::default(),
    }
  }
}

impl LocalAccessibilityApi<'_> {
  #[cfg(any(target_os = "macos", target_os = "windows"))]
  pub fn focus_text(&self, options: auv_driver_common::FocusTextOptions) -> DriverResult<auv_driver_common::AxFocusResult> {
    match self.session {
      #[cfg(target_os = "macos")]
      LocalDriverSession::Macos(s) => s.accessibility().focus_text(options),
      #[cfg(target_os = "windows")]
      LocalDriverSession::Windows(s) => s.accessibility().focus_text(options),
      LocalDriverSession::Vbox(s) => s.accessibility().focus_text(options),
    }
  }

  #[cfg(target_os = "windows")]
  pub fn snapshot_window(&self, window: &Window) -> DriverResult<auv_driver_windows::AxTreeSnapshot> {
    dispatch_variant!(self.session, Windows, "accessibility.snapshot_window", |s| s.accessibility().snapshot_window(window))
  }

  #[cfg(target_os = "windows")]
  pub fn focus_node(&self, window: &Window, node_path: &str) -> DriverResult<InputActionResult> {
    dispatch_variant!(self.session, Windows, "accessibility.focus_node", |s| s.accessibility().focus_node(window, node_path))
  }

  #[cfg(target_os = "windows")]
  pub fn select_node(&self, window: &Window, node_path: &str) -> DriverResult<InputActionResult> {
    dispatch_variant!(self.session, Windows, "accessibility.select_node", |s| s.accessibility().select_node(window, node_path))
  }

  #[cfg(target_os = "linux")]
  pub fn snapshot_window(&self, window: &Window) -> DriverResult<auv_driver_linux::AxTreeSnapshot> {
    dispatch_variant!(self.session, Linux, "accessibility.snapshot_window", |s| s.accessibility().snapshot_window(window))
  }

  #[cfg(target_os = "linux")]
  pub fn focus_node(&self, window: &Window, node_path: &str) -> DriverResult<InputActionResult> {
    dispatch_variant!(self.session, Linux, "accessibility.focus_node", |s| s.accessibility().focus_node(window, node_path))
  }

  #[cfg(target_os = "linux")]
  pub fn select_node(&self, window: &Window, node_path: &str) -> DriverResult<InputActionResult> {
    dispatch_variant!(self.session, Linux, "accessibility.select_node", |s| s.accessibility().select_node(window, node_path))
  }

  #[cfg(target_os = "macos")]
  pub fn capture_app_tree(&self, app: &str, max_depth: i64, max_children: i64) -> DriverResult<auv_driver_macos::ObservedAxTreeSnapshot> {
    dispatch_variant!(self.session, Macos, "accessibility.capture_app_tree", |s| s.accessibility().capture_app_tree(
      app,
      max_depth,
      max_children
    ))
  }

  #[cfg(target_os = "macos")]
  pub fn focus_node_path(&self, pid: i32, path: &str, expected_role: &str) -> DriverResult<InputActionResult> {
    dispatch_variant!(self.session, Macos, "accessibility.focus_node_path", |s| s.accessibility().focus_node_path(pid, path, expected_role))
  }

  #[cfg(target_os = "macos")]
  pub fn verify_text(&self, app: &str, expected_text: &str, expected_role: &str) -> DriverResult<auv_driver_common::AxTextRead> {
    dispatch_variant!(self.session, Macos, "accessibility.verify_text", |s| s.accessibility().verify_text(app, expected_text, expected_role))
  }
}

impl LocalApplicationApi<'_> {
  pub fn activate(&self, application_id: &str, settle: Duration) -> DriverResult<ApplicationActivationResult> {
    dispatch_session!(self.session, |s| s.applications().activate(application_id, settle))
  }
}

#[cfg(feature = "overlay")]
impl LocalOverlayApi<'_> {
  pub fn show(&self, overlay: &auv_driver_overlay::Overlay, options: auv_driver_overlay::ShowOptions) -> DriverResult<()> {
    match self.session {
      #[cfg(target_os = "linux")]
      LocalDriverSession::Linux(_) => {
        let _ = (overlay, options);
        Err(DriverError::unsupported("overlay.show"))
      }
      #[cfg(target_os = "macos")]
      LocalDriverSession::Macos(s) => s.overlay().show(overlay, options),
      #[cfg(target_os = "windows")]
      LocalDriverSession::Windows(s) => s.overlay().show(overlay, options),
      LocalDriverSession::Vbox(_) => Err(DriverError::unsupported("overlay.show")),
    }
  }

  pub fn remove(&self) -> DriverResult<()> {
    match self.session {
      #[cfg(target_os = "linux")]
      LocalDriverSession::Linux(_) => Err(DriverError::unsupported("overlay.remove")),
      #[cfg(target_os = "macos")]
      LocalDriverSession::Macos(s) => s.overlay().remove(),
      #[cfg(target_os = "windows")]
      LocalDriverSession::Windows(s) => s.overlay().remove(),
      LocalDriverSession::Vbox(_) => Err(DriverError::unsupported("overlay.remove")),
    }
  }

  #[cfg(target_os = "windows")]
  pub fn follow_operations(&self, lifecycle: auv_driver_overlay::LifecycleOptions) -> DriverResult<auv_driver_windows::OperationFollower> {
    dispatch_variant!(self.session, Windows, "overlay.follow_operations", |s| s.overlay().follow_operations(lifecycle))
  }
}
