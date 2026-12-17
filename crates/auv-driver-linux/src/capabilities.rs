use auv_driver_common::media::{MediaCommand, MediaControlOutcome, NowPlayingState};
use auv_driver_common::*;
#[cfg(feature = "overlay")]
use auv_driver_overlay_common::{Overlay, ShowOptions};
use std::time::Duration;
impl DisplayCapability for crate::LinuxDriverSession {
  fn list_displays(&self) -> DriverResult<ObservedDisplays> {
    self.display().list()
  }
  fn capture_display(&self, options: CaptureOptions) -> DriverResult<DisplayCapture> {
    self.display().capture(options)
  }
  fn capture_display_region(&self, options: CaptureOptions) -> DriverResult<RegionCapture> {
    self.display().capture_region(options)
  }
}

impl WindowCapability for crate::LinuxDriverSession {
  fn list_windows(&self) -> DriverResult<Vec<Window>> {
    self.window().list()
  }
  fn get_window(&self, window_id: &str) -> DriverResult<Window> {
    self.window().get(window_id)
  }
  fn resolve_window(&self, selector: WindowSelector) -> DriverResult<Window> {
    self.window().resolve(selector)
  }
  fn capture_window(&self, window: &Window) -> DriverResult<Capture> {
    self.window().capture(window)
  }
  fn capture_window_with(&self, window: &Window, options: CaptureOptions) -> DriverResult<Capture> {
    self.window().capture_with(window, options)
  }
  fn find_window_text(&self, window: &Window, query: &str, region: RelativeRect, wait: WaitOptions) -> DriverResult<OcrMatches> {
    self.window().find_text(window, query, region, wait)
  }
  fn wait_window_text(&self, window: &Window, query: &str, region: RelativeRect, wait: WaitOptions) -> DriverResult<OcrMatches> {
    self.window().wait_text(window, query, region, wait)
  }
  fn window_to_screen_point(&self, window: &Window, point: WindowPoint) -> DriverResult<ScreenPoint> {
    self.window().to_screen_point(window, point)
  }
  fn screen_to_window_point(&self, window: &Window, point: ScreenPoint) -> DriverResult<WindowPoint> {
    self.window().to_window_point(window, point)
  }
  fn set_window_frame(
    &self,
    window: &Window,
    origin: Option<Point>,
    size: Option<Size>,
    options: WindowMutationOptions,
  ) -> DriverResult<WindowMutationResult> {
    self.window().set_frame(window, origin, size, options)
  }
  fn set_window_state(
    &self,
    window: &Window,
    state: WindowStateTarget,
    options: WindowMutationOptions,
  ) -> DriverResult<WindowMutationResult> {
    self.window().set_state(window, state, options)
  }
  fn focus_window(&self, window: &Window, options: WindowMutationOptions) -> DriverResult<WindowMutationResult> {
    self.window().focus(window, options)
  }
}

impl KeyboardCapability for crate::LinuxDriverSession {
  fn key_down(
    &self,
    target: &InputTarget,
    keys: Vec<String>,
    policy: InputPolicy,
    timeout: Duration,
  ) -> DriverResult<auv_driver_common::KeyboardHold> {
    self.input().key_down(target, keys, policy, timeout)
  }
  fn key_up(&self, hold: auv_driver_common::KeyboardHoldId) -> DriverResult<InputActionResult> {
    self.input().key_up(hold)
  }
  fn hold_keys(&self, target: &InputTarget, keys: Vec<String>, policy: InputPolicy, duration: Duration) -> DriverResult<InputActionResult> {
    self.input().hold_keys(target, keys, policy, duration)
  }
  fn input_keyboard(
    &self,
    target: &InputTarget,
    inputs: Vec<KeyboardInput>,
    dry_run: bool,
  ) -> Result<Option<Vec<InputActionResult>>, KeyboardInputError> {
    self.input().input_keyboard(target, inputs, dry_run)
  }
  fn type_text(&self, text: &str, options: TypeTextOptions) -> DriverResult<InputActionResult> {
    self.input().type_text(text, options)
  }
  fn press_key(&self, options: KeyPressOptions) -> DriverResult<InputActionResult> {
    self.input().press_key(options)
  }
  fn paste_text(&self, options: PasteTextOptions) -> DriverResult<InputActionResult> {
    self.input().paste_text(options)
  }
  fn copy(&self) -> DriverResult<()> {
    self.input().copy()
  }
  fn paste(&self) -> DriverResult<()> {
    self.input().paste()
  }
}

impl PointerCapability for crate::LinuxDriverSession {
  fn drag_mouse(
    &self,
    request: auv_driver_common::MoveMouseRequest,
    button: auv_driver_common::MouseButton,
  ) -> DriverResult<(Point, InputActionResult)> {
    self.input().drag_mouse(request, button)
  }
  fn move_mouse(
    &self,
    request: auv_driver_common::MoveMouseRequest,
    notify: impl FnMut(auv_driver_common::mouse_input::MotionEvent) -> bool,
  ) -> DriverResult<(Point, InputActionResult)> {
    self.input().move_mouse(request, notify)
  }
  fn hold_mouse(
    &self,
    target: &auv_driver_common::InputTarget,
    mouse: u64,
    point: Point,
    button: auv_driver_common::MouseButton,
    duration: std::time::Duration,
  ) -> DriverResult<InputActionResult> {
    self.input().hold_mouse(target, mouse, point, button, duration)
  }
  fn create_mouse(&self) -> DriverResult<u64> {
    self.input().create_mouse()
  }
  fn remove_mouse(&self, mouse: u64) -> DriverResult<InputActionResult> {
    self.input().remove_mouse(mouse)
  }
  fn mouse_down(
    &self,
    target: &auv_driver_common::InputTarget,
    mouse: u64,
    point: Point,
    button: auv_driver_common::MouseButton,
    timeout: std::time::Duration,
  ) -> DriverResult<InputActionResult> {
    self.input().mouse_down(target, mouse, point, button, timeout)
  }
  fn mouse_up(&self, mouse: u64) -> DriverResult<InputActionResult> {
    self.input().mouse_up(mouse)
  }
  fn move_mouse_to(&self, mouse: u64, point: Point) -> DriverResult<InputActionResult> {
    self.input().move_mouse_to(mouse, point)
  }
  fn current_position(&self) -> DriverResult<Point> {
    self.input().current_position()
  }
  fn move_to(&self, point: Point) -> DriverResult<InputActionResult> {
    self.input().move_to(point)
  }
  fn click_at(
    &self,
    point: Point,
    button: auv_driver_common::MouseButton,
    click: Click,
    modifiers: auv_driver_common::ClickModifiers,
  ) -> DriverResult<InputActionResult> {
    self.input().click_at(point, button, click, modifiers)
  }
  fn scroll_at(&self, point: Point, scroll: Scroll, settle: Duration) -> DriverResult<InputActionResult> {
    self.input().scroll_at(point, scroll, settle)
  }
}

impl ClipboardCapability for crate::LinuxDriverSession {
  fn snapshot_clipboard(&self) -> DriverResult<String> {
    self.clipboard().snapshot()
  }
  fn restore_clipboard(&self, snapshot: &str) -> DriverResult<()> {
    self.clipboard().restore(snapshot)
  }
  fn set_clipboard_text(&self, text: &str) -> DriverResult<()> {
    self.clipboard().set_text(text)
  }
}

impl VisionCapability for crate::LinuxDriverSession {
  fn recognize_text_in_capture(&self, capture: &Capture, region: RelativeRect) -> DriverResult<TextRecognition> {
    self.vision().recognize_text_in_capture(capture, region)
  }
  fn recognize_text_in_capture_with_options(
    &self,
    capture: &Capture,
    region: RelativeRect,
    options: TextRecognitionOptions,
  ) -> DriverResult<TextRecognition> {
    self.vision().recognize_text_in_capture_with_options(capture, region, options)
  }
  fn find_text_in_capture(&self, capture: &Capture, query: &str, region: RelativeRect) -> DriverResult<OcrMatches> {
    self.vision().find_text_in_capture(capture, query, region)
  }
  fn find_text_in_capture_with_options(
    &self,
    capture: &Capture,
    query: &str,
    region: RelativeRect,
    options: TextRecognitionOptions,
  ) -> DriverResult<OcrMatches> {
    self.vision().find_text_in_capture_with_options(capture, query, region, options)
  }
}

impl ApplicationCapability for crate::LinuxDriverSession {
  fn activate_application(&self, application_id: &str, settle: Duration) -> DriverResult<ApplicationActivationResult> {
    self.applications().activate(application_id, settle)
  }
}

impl AccessibilityCapability for crate::LinuxDriverSession {
  fn focus_text(&self, options: auv_driver_common::FocusTextOptions) -> DriverResult<auv_driver_common::AxFocusResult> {
    // TODO: Native support is deferred until an owner-approved backend slice.
    let _ = (options,);
    Err(DriverError::unsupported("accessibility.focus_text"))
  }
}

impl PermissionCapability for crate::LinuxDriverSession {
  fn probe_permissions(&self) -> DriverResult<PermissionProbe> {
    // NOTICE: macOS permission categories cannot express native diagnostics.
    // Use the platform accessor until an owner approves a shared permission model.
    Err(DriverError::unsupported("permission.probe_permissions"))
  }
}

#[cfg(feature = "overlay")]
impl OverlayCapability for crate::LinuxDriverSession {
  type Overlay = auv_driver_overlay_common::Overlay;
  type ShowOptions = auv_driver_overlay_common::ShowOptions;
  fn show_overlay(&self, overlay: &Overlay, options: ShowOptions) -> DriverResult<()> {
    // TODO: Native support is deferred until an owner-approved backend slice.
    let _ = (overlay, options);
    Err(DriverError::unsupported("overlay.show_overlay"))
  }
  fn remove_overlay(&self) -> DriverResult<()> {
    // TODO: Native support is deferred until an owner-approved backend slice.
    Err(DriverError::unsupported("overlay.remove_overlay"))
  }
}

// TODO: Linux media has no provider in this slice; add one only with owner approval.
impl MediaCapability for crate::LinuxDriverSession {
  fn now_playing(&self) -> DriverResult<NowPlayingState> {
    Err(DriverError::unsupported("media.now_playing"))
  }
  fn control_media(&self, command: MediaCommand) -> DriverResult<MediaControlOutcome> {
    let _ = command;
    Err(DriverError::unsupported("media.control_media"))
  }
}
impl WindowInput for crate::LinuxDriverSession {
  fn click(&self, window: &Window, point: WindowPoint, options: ClickOptions) -> DriverResult<InputActionResult> {
    self.window().click(window, point, options)
  }
  fn scroll(&self, window: &Window, point: WindowPoint, scroll: Scroll, options: ScrollOptions) -> DriverResult<InputActionResult> {
    self.window().scroll(window, point, scroll, options)
  }
  fn scroll_quantum(&self) -> f64 {
    self.window().scroll_quantum()
  }
  fn scroll_motion(
    &self,
    window: &Window,
    point: WindowPoint,
    motion: &auv_driver_common::ScrollMotion,
    options: ScrollOptions,
    notify: &mut dyn FnMut(auv_driver_common::ScrollMotionProgress),
  ) -> DriverResult<auv_driver_common::ScrollMotionResult> {
    self.window().scroll_motion(window, point, motion, options, notify)
  }
  fn scroll_stream(
    &self,
    window: &Window,
    point: WindowPoint,
    control: &auv_driver_common::ScrollStreamControl,
    stream: auv_driver_common::ScrollStreamOptions,
    options: ScrollOptions,
    notify: &mut dyn FnMut(auv_driver_common::ScrollStreamProgress),
  ) -> DriverResult<auv_driver_common::ScrollStreamResult> {
    self.window().scroll_stream(window, point, control, stream, options, notify)
  }
  fn drag(
    &self,
    window: &Window,
    movement: auv_driver_common::MoveMouseRequest,
    button: MouseButton,
    policy: InputPolicy,
  ) -> DriverResult<(auv_driver_common::Point, InputActionResult)> {
    self.window().drag(window, movement, button, policy)
  }
}

#[cfg(test)]
#[path = "capabilities_test.rs"]
mod tests;
