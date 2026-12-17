pub use auv_driver_common::*;
use media::MediaCommand;
use std::time::Duration;

#[cfg(feature = "overlay")]
pub use auv_driver_overlay as overlay;

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
use auv_driver_common::{DriverError, PlatformKind};

#[derive(Clone, Debug, Default)]
pub struct LocalDriver {
  #[cfg(target_os = "linux")]
  inner: auv_driver_linux::LinuxDriver,
  #[cfg(target_os = "macos")]
  inner: auv_driver_macos::MacosDriver,
  #[cfg(target_os = "windows")]
  inner: auv_driver_windows::WindowsDriver,
}

impl LocalDriver {
  pub fn new() -> Self {
    Self {
      #[cfg(target_os = "linux")]
      inner: auv_driver_linux::LinuxDriver::new(),
      #[cfg(target_os = "macos")]
      inner: auv_driver_macos::MacosDriver::new(),
      #[cfg(target_os = "windows")]
      inner: auv_driver_windows::WindowsDriver::new(),
    }
  }

  /// Selects the Linux foreground input backend without affecting other platforms.
  #[cfg(target_os = "linux")]
  pub fn with_linux_input_backend(mut self, backend: LinuxInputBackend) -> Self {
    self.inner = self.inner.with_input_backend(backend);
    self
  }

  #[cfg(target_os = "linux")]
  pub fn with_linux_portal_app_id(mut self, app_id: String) -> DriverResult<Self> {
    self.inner = self.inner.with_portal_app_id(app_id)?;
    Ok(self)
  }

  #[cfg(target_os = "linux")]
  pub fn with_linux_portal_state_root(mut self, root: std::path::PathBuf) -> Self {
    self.inner = self.inner.with_portal_state_root(root);
    self
  }
}

#[derive(Clone, Debug)]
pub enum LocalDriverSession {
  #[cfg(target_os = "linux")]
  Linux(auv_driver_linux::LinuxDriverSession),
  #[cfg(target_os = "macos")]
  Macos(auv_driver_macos::MacosDriverSession),
  #[cfg(target_os = "windows")]
  Windows(auv_driver_windows::WindowsDriverSession),
}

pub fn open_local() -> DriverResult<LocalDriverSession> {
  LocalDriver::new().open_local()
}

impl Driver for LocalDriver {
  type Session = LocalDriverSession;

  fn descriptor(&self) -> DriverDescriptor {
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    {
      return self.inner.descriptor();
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
      unsupported_local_descriptor()
    }
  }

  fn open_local(&self) -> DriverResult<Self::Session> {
    #[cfg(target_os = "linux")]
    {
      return self.inner.open_local().map(LocalDriverSession::Linux);
    }

    #[cfg(target_os = "macos")]
    {
      return self.inner.open_local().map(LocalDriverSession::Macos);
    }

    #[cfg(target_os = "windows")]
    {
      return self.inner.open_local().map(LocalDriverSession::Windows);
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
      Err(DriverError::unsupported("driver.open_local"))
    }
  }
}

impl DriverSession for LocalDriverSession {
  fn descriptor(&self) -> DriverDescriptor {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => session.descriptor(),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => session.descriptor(),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => session.descriptor(),
    }
  }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn unsupported_local_descriptor() -> DriverDescriptor {
  DriverDescriptor {
    id: "unsupported.local",
    platform: PlatformKind::Remote,
    description: "unsupported local driver",
  }
}

#[cfg(test)]
#[path = "lib_test.rs"]
mod tests;

#[cfg(target_os = "linux")]
pub use auv_driver_linux::{LinuxPortalProbe, kde_authorization, probe_portals, set_kde_authorization, verify_portal_identity};

#[cfg(target_os = "linux")]
pub use auv_driver_linux::InputBackend as LinuxInputBackend;

impl DisplayCapability for LocalDriverSession {
  fn list_displays(&self) -> DriverResult<ObservedDisplays> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => DisplayCapability::list_displays(session),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => DisplayCapability::list_displays(session),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => DisplayCapability::list_displays(session),
    }
  }
  fn capture_display(&self, options: CaptureOptions) -> DriverResult<DisplayCapture> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => DisplayCapability::capture_display(session, options),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => DisplayCapability::capture_display(session, options),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => DisplayCapability::capture_display(session, options),
    }
  }
  fn capture_display_region(&self, options: CaptureOptions) -> DriverResult<RegionCapture> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => DisplayCapability::capture_display_region(session, options),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => DisplayCapability::capture_display_region(session, options),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => DisplayCapability::capture_display_region(session, options),
    }
  }
}

impl WindowCapability for LocalDriverSession {
  fn list_windows(&self) -> DriverResult<Vec<Window>> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => WindowCapability::list_windows(session),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => WindowCapability::list_windows(session),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => WindowCapability::list_windows(session),
    }
  }
  fn get_window(&self, window_id: &str) -> DriverResult<Window> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => WindowCapability::get_window(session, window_id),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => WindowCapability::get_window(session, window_id),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => WindowCapability::get_window(session, window_id),
    }
  }
  fn resolve_window(&self, selector: WindowSelector) -> DriverResult<Window> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => WindowCapability::resolve_window(session, selector),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => WindowCapability::resolve_window(session, selector),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => WindowCapability::resolve_window(session, selector),
    }
  }
  fn capture_window(&self, window: &Window) -> DriverResult<Capture> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => WindowCapability::capture_window(session, window),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => WindowCapability::capture_window(session, window),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => WindowCapability::capture_window(session, window),
    }
  }
  fn capture_window_with(&self, window: &Window, options: CaptureOptions) -> DriverResult<Capture> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => WindowCapability::capture_window_with(session, window, options),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => WindowCapability::capture_window_with(session, window, options),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => WindowCapability::capture_window_with(session, window, options),
    }
  }
  fn find_window_text(&self, window: &Window, query: &str, region: RelativeRect, wait: WaitOptions) -> DriverResult<OcrMatches> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => WindowCapability::find_window_text(session, window, query, region, wait),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => WindowCapability::find_window_text(session, window, query, region, wait),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => WindowCapability::find_window_text(session, window, query, region, wait),
    }
  }
  fn wait_window_text(&self, window: &Window, query: &str, region: RelativeRect, wait: WaitOptions) -> DriverResult<OcrMatches> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => WindowCapability::wait_window_text(session, window, query, region, wait),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => WindowCapability::wait_window_text(session, window, query, region, wait),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => WindowCapability::wait_window_text(session, window, query, region, wait),
    }
  }
  fn window_to_screen_point(&self, window: &Window, point: WindowPoint) -> DriverResult<ScreenPoint> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => WindowCapability::window_to_screen_point(session, window, point),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => WindowCapability::window_to_screen_point(session, window, point),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => WindowCapability::window_to_screen_point(session, window, point),
    }
  }
  fn screen_to_window_point(&self, window: &Window, point: ScreenPoint) -> DriverResult<WindowPoint> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => WindowCapability::screen_to_window_point(session, window, point),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => WindowCapability::screen_to_window_point(session, window, point),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => WindowCapability::screen_to_window_point(session, window, point),
    }
  }
  fn set_window_frame(
    &self,
    window: &Window,
    origin: Option<Point>,
    size: Option<Size>,
    options: WindowMutationOptions,
  ) -> DriverResult<WindowMutationResult> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => WindowCapability::set_window_frame(session, window, origin, size, options),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => WindowCapability::set_window_frame(session, window, origin, size, options),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => WindowCapability::set_window_frame(session, window, origin, size, options),
    }
  }
  fn set_window_state(
    &self,
    window: &Window,
    state: WindowStateTarget,
    options: WindowMutationOptions,
  ) -> DriverResult<WindowMutationResult> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => WindowCapability::set_window_state(session, window, state, options),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => WindowCapability::set_window_state(session, window, state, options),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => WindowCapability::set_window_state(session, window, state, options),
    }
  }
  fn focus_window(&self, window: &Window, options: WindowMutationOptions) -> DriverResult<WindowMutationResult> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => WindowCapability::focus_window(session, window, options),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => WindowCapability::focus_window(session, window, options),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => WindowCapability::focus_window(session, window, options),
    }
  }
}

impl KeyboardCapability for LocalDriverSession {
  fn key_down(&self, target: &InputTarget, keys: Vec<String>, policy: InputPolicy, timeout: Duration) -> DriverResult<crate::KeyboardHold> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => KeyboardCapability::key_down(session, target, keys, policy, timeout),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => KeyboardCapability::key_down(session, target, keys, policy, timeout),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => KeyboardCapability::key_down(session, target, keys, policy, timeout),
    }
  }
  fn key_up(&self, hold: crate::KeyboardHoldId) -> DriverResult<InputActionResult> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => KeyboardCapability::key_up(session, hold),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => KeyboardCapability::key_up(session, hold),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => KeyboardCapability::key_up(session, hold),
    }
  }
  fn hold_keys(&self, target: &InputTarget, keys: Vec<String>, policy: InputPolicy, duration: Duration) -> DriverResult<InputActionResult> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => KeyboardCapability::hold_keys(session, target, keys, policy, duration),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => KeyboardCapability::hold_keys(session, target, keys, policy, duration),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => KeyboardCapability::hold_keys(session, target, keys, policy, duration),
    }
  }
  fn input_keyboard(
    &self,
    target: &InputTarget,
    inputs: Vec<KeyboardInput>,
    dry_run: bool,
  ) -> Result<Option<Vec<InputActionResult>>, KeyboardInputError> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => KeyboardCapability::input_keyboard(session, target, inputs, dry_run),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => KeyboardCapability::input_keyboard(session, target, inputs, dry_run),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => KeyboardCapability::input_keyboard(session, target, inputs, dry_run),
    }
  }
  fn type_text(&self, text: &str, options: TypeTextOptions) -> DriverResult<InputActionResult> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => KeyboardCapability::type_text(session, text, options),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => KeyboardCapability::type_text(session, text, options),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => KeyboardCapability::type_text(session, text, options),
    }
  }
  fn press_key(&self, options: KeyPressOptions) -> DriverResult<InputActionResult> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => KeyboardCapability::press_key(session, options),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => KeyboardCapability::press_key(session, options),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => KeyboardCapability::press_key(session, options),
    }
  }
  fn paste_text(&self, options: PasteTextOptions) -> DriverResult<InputActionResult> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => KeyboardCapability::paste_text(session, options),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => KeyboardCapability::paste_text(session, options),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => KeyboardCapability::paste_text(session, options),
    }
  }
  fn copy(&self) -> DriverResult<()> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => KeyboardCapability::copy(session),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => KeyboardCapability::copy(session),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => KeyboardCapability::copy(session),
    }
  }
  fn paste(&self) -> DriverResult<()> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => KeyboardCapability::paste(session),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => KeyboardCapability::paste(session),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => KeyboardCapability::paste(session),
    }
  }
}

impl PointerCapability for LocalDriverSession {
  fn drag_mouse(&self, request: crate::MoveMouseRequest, button: crate::MouseButton) -> DriverResult<(Point, InputActionResult)> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => PointerCapability::drag_mouse(session, request, button),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => PointerCapability::drag_mouse(session, request, button),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => PointerCapability::drag_mouse(session, request, button),
    }
  }
  fn move_mouse(
    &self,
    request: crate::MoveMouseRequest,
    notify: impl FnMut(crate::mouse_input::MotionEvent) -> bool,
  ) -> DriverResult<(Point, InputActionResult)> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => PointerCapability::move_mouse(session, request, notify),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => PointerCapability::move_mouse(session, request, notify),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => PointerCapability::move_mouse(session, request, notify),
    }
  }
  fn hold_mouse(
    &self,
    target: &crate::InputTarget,
    mouse: u64,
    point: Point,
    button: crate::MouseButton,
    duration: std::time::Duration,
  ) -> DriverResult<InputActionResult> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => PointerCapability::hold_mouse(session, target, mouse, point, button, duration),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => PointerCapability::hold_mouse(session, target, mouse, point, button, duration),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => PointerCapability::hold_mouse(session, target, mouse, point, button, duration),
    }
  }
  fn create_mouse(&self) -> DriverResult<u64> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => PointerCapability::create_mouse(session),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => PointerCapability::create_mouse(session),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => PointerCapability::create_mouse(session),
    }
  }
  fn remove_mouse(&self, mouse: u64) -> DriverResult<InputActionResult> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => PointerCapability::remove_mouse(session, mouse),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => PointerCapability::remove_mouse(session, mouse),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => PointerCapability::remove_mouse(session, mouse),
    }
  }
  fn mouse_down(
    &self,
    target: &crate::InputTarget,
    mouse: u64,
    point: Point,
    button: crate::MouseButton,
    timeout: std::time::Duration,
  ) -> DriverResult<InputActionResult> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => PointerCapability::mouse_down(session, target, mouse, point, button, timeout),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => PointerCapability::mouse_down(session, target, mouse, point, button, timeout),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => PointerCapability::mouse_down(session, target, mouse, point, button, timeout),
    }
  }
  fn mouse_up(&self, mouse: u64) -> DriverResult<InputActionResult> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => PointerCapability::mouse_up(session, mouse),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => PointerCapability::mouse_up(session, mouse),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => PointerCapability::mouse_up(session, mouse),
    }
  }
  fn move_mouse_to(&self, mouse: u64, point: Point) -> DriverResult<InputActionResult> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => PointerCapability::move_mouse_to(session, mouse, point),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => PointerCapability::move_mouse_to(session, mouse, point),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => PointerCapability::move_mouse_to(session, mouse, point),
    }
  }
  fn current_position(&self) -> DriverResult<Point> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => PointerCapability::current_position(session),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => PointerCapability::current_position(session),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => PointerCapability::current_position(session),
    }
  }
  fn move_to(&self, point: Point) -> DriverResult<InputActionResult> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => PointerCapability::move_to(session, point),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => PointerCapability::move_to(session, point),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => PointerCapability::move_to(session, point),
    }
  }
  fn click_at(
    &self,
    point: Point,
    button: crate::MouseButton,
    click: Click,
    modifiers: crate::ClickModifiers,
  ) -> DriverResult<InputActionResult> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => PointerCapability::click_at(session, point, button, click, modifiers),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => PointerCapability::click_at(session, point, button, click, modifiers),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => PointerCapability::click_at(session, point, button, click, modifiers),
    }
  }
  fn scroll_at(&self, point: Point, scroll: Scroll, settle: Duration) -> DriverResult<InputActionResult> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => PointerCapability::scroll_at(session, point, scroll, settle),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => PointerCapability::scroll_at(session, point, scroll, settle),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => PointerCapability::scroll_at(session, point, scroll, settle),
    }
  }
}

impl ClipboardCapability for LocalDriverSession {
  fn snapshot_clipboard(&self) -> DriverResult<String> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => ClipboardCapability::snapshot_clipboard(session),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => ClipboardCapability::snapshot_clipboard(session),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => ClipboardCapability::snapshot_clipboard(session),
    }
  }
  fn restore_clipboard(&self, snapshot: &str) -> DriverResult<()> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => ClipboardCapability::restore_clipboard(session, snapshot),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => ClipboardCapability::restore_clipboard(session, snapshot),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => ClipboardCapability::restore_clipboard(session, snapshot),
    }
  }
  fn set_clipboard_text(&self, text: &str) -> DriverResult<()> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => ClipboardCapability::set_clipboard_text(session, text),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => ClipboardCapability::set_clipboard_text(session, text),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => ClipboardCapability::set_clipboard_text(session, text),
    }
  }
}

impl VisionCapability for LocalDriverSession {
  fn recognize_text_in_capture(&self, capture: &Capture, region: RelativeRect) -> DriverResult<TextRecognition> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => VisionCapability::recognize_text_in_capture(session, capture, region),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => VisionCapability::recognize_text_in_capture(session, capture, region),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => VisionCapability::recognize_text_in_capture(session, capture, region),
    }
  }
  fn recognize_text_in_capture_with_options(
    &self,
    capture: &Capture,
    region: RelativeRect,
    options: TextRecognitionOptions,
  ) -> DriverResult<TextRecognition> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => VisionCapability::recognize_text_in_capture_with_options(session, capture, region, options),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => VisionCapability::recognize_text_in_capture_with_options(session, capture, region, options),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => VisionCapability::recognize_text_in_capture_with_options(session, capture, region, options),
    }
  }
  fn find_text_in_capture(&self, capture: &Capture, query: &str, region: RelativeRect) -> DriverResult<OcrMatches> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => VisionCapability::find_text_in_capture(session, capture, query, region),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => VisionCapability::find_text_in_capture(session, capture, query, region),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => VisionCapability::find_text_in_capture(session, capture, query, region),
    }
  }
  fn find_text_in_capture_with_options(
    &self,
    capture: &Capture,
    query: &str,
    region: RelativeRect,
    options: TextRecognitionOptions,
  ) -> DriverResult<OcrMatches> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => VisionCapability::find_text_in_capture_with_options(session, capture, query, region, options),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => VisionCapability::find_text_in_capture_with_options(session, capture, query, region, options),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => VisionCapability::find_text_in_capture_with_options(session, capture, query, region, options),
    }
  }
}

impl ApplicationCapability for LocalDriverSession {
  fn activate_application(&self, application_id: &str, settle: Duration) -> DriverResult<ApplicationActivationResult> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => ApplicationCapability::activate_application(session, application_id, settle),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => ApplicationCapability::activate_application(session, application_id, settle),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => ApplicationCapability::activate_application(session, application_id, settle),
    }
  }
}

impl AccessibilityCapability for LocalDriverSession {
  fn focus_text(&self, options: crate::FocusTextOptions) -> DriverResult<crate::AxFocusResult> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => AccessibilityCapability::focus_text(session, options),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => AccessibilityCapability::focus_text(session, options),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => AccessibilityCapability::focus_text(session, options),
    }
  }
}

impl PermissionCapability for LocalDriverSession {
  fn probe_permissions(&self) -> DriverResult<PermissionProbe> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => PermissionCapability::probe_permissions(session),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => PermissionCapability::probe_permissions(session),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => PermissionCapability::probe_permissions(session),
    }
  }
}

#[cfg(feature = "overlay")]
impl OverlayCapability for LocalDriverSession {
  type Overlay = overlay::Overlay;
  type ShowOptions = overlay::ShowOptions;
  fn show_overlay(&self, overlay: &overlay::Overlay, options: overlay::ShowOptions) -> DriverResult<()> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => OverlayCapability::show_overlay(session, overlay, options),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => OverlayCapability::show_overlay(session, overlay, options),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => OverlayCapability::show_overlay(session, overlay, options),
    }
  }
  fn remove_overlay(&self) -> DriverResult<()> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => OverlayCapability::remove_overlay(session),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => OverlayCapability::remove_overlay(session),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => OverlayCapability::remove_overlay(session),
    }
  }
}

impl MediaCapability for LocalDriverSession {
  fn now_playing(&self) -> DriverResult<media::NowPlayingState> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => session.now_playing(),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => session.now_playing(),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => session.now_playing(),
    }
  }
  fn control_media(&self, command: MediaCommand) -> DriverResult<media::MediaControlOutcome> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => session.control_media(command),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => session.control_media(command),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => session.control_media(command),
    }
  }
}
impl WindowInput for LocalDriverSession {
  fn click(&self, window: &Window, point: WindowPoint, options: ClickOptions) -> DriverResult<InputActionResult> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => WindowInput::click(session, window, point, options),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => WindowInput::click(session, window, point, options),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => WindowInput::click(session, window, point, options),
    }
  }
  fn scroll(&self, window: &Window, point: WindowPoint, scroll: Scroll, options: ScrollOptions) -> DriverResult<InputActionResult> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => WindowInput::scroll(session, window, point, scroll, options),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => WindowInput::scroll(session, window, point, scroll, options),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => WindowInput::scroll(session, window, point, scroll, options),
    }
  }
  fn scroll_quantum(&self) -> f64 {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => WindowInput::scroll_quantum(session),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => WindowInput::scroll_quantum(session),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => WindowInput::scroll_quantum(session),
    }
  }
  fn scroll_motion(
    &self,
    window: &Window,
    point: WindowPoint,
    motion: &crate::ScrollMotion,
    options: ScrollOptions,
    notify: &mut dyn FnMut(crate::ScrollMotionProgress),
  ) -> DriverResult<crate::ScrollMotionResult> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => WindowInput::scroll_motion(session, window, point, motion, options, notify),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => WindowInput::scroll_motion(session, window, point, motion, options, notify),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => WindowInput::scroll_motion(session, window, point, motion, options, notify),
    }
  }
  fn scroll_stream(
    &self,
    window: &Window,
    point: WindowPoint,
    control: &crate::ScrollStreamControl,
    stream: crate::ScrollStreamOptions,
    options: ScrollOptions,
    notify: &mut dyn FnMut(crate::ScrollStreamProgress),
  ) -> DriverResult<crate::ScrollStreamResult> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => WindowInput::scroll_stream(session, window, point, control, stream, options, notify),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => WindowInput::scroll_stream(session, window, point, control, stream, options, notify),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => WindowInput::scroll_stream(session, window, point, control, stream, options, notify),
    }
  }
  fn drag(
    &self,
    window: &Window,
    movement: crate::MoveMouseRequest,
    button: MouseButton,
    policy: InputPolicy,
  ) -> DriverResult<(crate::Point, InputActionResult)> {
    match self {
      #[cfg(target_os = "linux")]
      Self::Linux(session) => WindowInput::drag(session, window, movement, button, policy),
      #[cfg(target_os = "macos")]
      Self::Macos(session) => WindowInput::drag(session, window, movement, button, policy),
      #[cfg(target_os = "windows")]
      Self::Windows(session) => WindowInput::drag(session, window, movement, button, policy),
    }
  }
}

// NOTICE: Native extensions are intentional; see
// docs/ai/references/driver/2026-12-17-driver-capability-facade.md.
impl LocalDriverSession {
  /// Access native-only extensions that have no shared capability contract.
  #[cfg(target_os = "macos")]
  pub fn macos(&self) -> &auv_driver_macos::MacosDriverSession {
    match self {
      Self::Macos(session) => session,
    }
  }
  /// Access native-only extensions that have no shared capability contract.
  #[cfg(target_os = "windows")]
  pub fn windows(&self) -> &auv_driver_windows::WindowsDriverSession {
    match self {
      Self::Windows(session) => session,
    }
  }
  /// Access native-only extensions that have no shared capability contract.
  #[cfg(target_os = "linux")]
  pub fn linux(&self) -> &auv_driver_linux::LinuxDriverSession {
    match self {
      Self::Linux(session) => session,
    }
  }
}
