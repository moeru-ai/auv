//! `VboxDriver`, `VboxDriverSession`, and capability APIs mirroring the native desktop drivers.

use std::sync::Arc;
use std::thread;
use std::time::Duration;

use auv_driver_common::application::ApplicationActivationResult;
use auv_driver_common::capture::{Activation, Capture, CaptureOptions, DisplayCapture, RegionCapture};
use auv_driver_common::display::ObservedDisplays;
use auv_driver_common::geometry::{Point, Position, Rect, RelativeRect, ScreenPoint, Size, WindowPoint};
use auv_driver_common::input::{
  Click, ClickModifiers, ClickOptions, DisturbanceLevel, InputActionResult, InputAttempt, InputDeliveryPath, InputPolicy, InputTarget,
  KeyPressOptions, KeyboardInput, KeyboardInputError, KeyboardInputProgress, MouseButton, PasteTextOptions, PressKeysOptions, Scroll,
  ScrollOptions, TextSubmit, TypeTextOptions, WaitOptions, WindowInput,
};
use auv_driver_common::mouse_input::{MotionEvent, MouseBackend, mouse_coordinator, reserve_desktop_input};
use auv_driver_common::selector::WindowSelector;
use auv_driver_common::vision::{OcrMatches, TextRecognition, TextRecognitionOptions};
use auv_driver_common::window::{Window, WindowMutationOptions, WindowMutationResult, WindowStateTarget};
use auv_driver_common::{
  AxFocusResult, Driver, DriverDescriptor, DriverError, DriverResult, DriverSession, FocusTextOptions, KeyboardBackend, KeyboardHold,
  KeyboardHoldId, MoveMouseRequest, PlatformKind, keyboard_hold_controller,
};

use crate::backend::{VboxBackend, button_mask, display_for_vm, matches_display_selector, scroll_to_vbox_notches, split_wheel_steps};
use crate::config::VboxConfig;
use crate::scancode::{self, Scancode};

// NOTICE: VirtualBox `usbtablet` HID polling coalesces back-to-back absolute
// pointer reports sent within one poll/60Hz guest frame window, dropping the
// first button-down after a coordinate jump or merging repeated clicks in
// Windows 11 + Chromium guests. Keep move settle, button dwell, and default
// repeated-click spacing wide enough to span distinct USB HID polls.
/// Pause after jumping the absolute pointer before pressing the button down.
const CLICK_MOVE_SETTLE: Duration = Duration::from_millis(50);
/// Dwell between mouse button down and up so guest UI frameworks reliably register clicks.
const CLICK_DWELL: Duration = Duration::from_millis(60);
/// Fallback gap between consecutive presses when repeated/double clicks specify a zero interval.
const DEFAULT_REPEATED_CLICK_INTERVAL: Duration = Duration::from_millis(100);
/// Wait after sending Ctrl+V before restoring the guest clipboard so the guest app reads it.
const PASTE_RESTORE_HOLD: Duration = Duration::from_millis(120);

pub const VBOX_DRIVER_ID: &str = "vbox.out_of_band";

pub fn vbox_driver_descriptor() -> DriverDescriptor {
  DriverDescriptor {
    id: VBOX_DRIVER_ID,
    platform: PlatformKind::Remote,
    description: "Out-of-band VirtualBox VM driver",
  }
}

#[derive(Clone, Debug)]
pub struct VboxDriver {
  config: VboxConfig,
}

impl VboxDriver {
  pub fn new(config: VboxConfig) -> Self {
    Self { config }
  }

  pub fn config(&self) -> &VboxConfig {
    &self.config
  }
}

impl Driver for VboxDriver {
  type Session = VboxDriverSession;

  fn descriptor(&self) -> DriverDescriptor {
    vbox_driver_descriptor()
  }

  fn open_local(&self) -> DriverResult<Self::Session> {
    self.config.validate()?;
    Ok(VboxDriverSession {
      backend: VboxBackend::new(self.config.clone()),
    })
  }
}

#[derive(Clone, Debug)]
pub struct VboxDriverSession {
  backend: Arc<VboxBackend>,
}

impl DriverSession for VboxDriverSession {
  fn descriptor(&self) -> DriverDescriptor {
    vbox_driver_descriptor()
  }
}

impl VboxDriverSession {
  pub fn config(&self) -> &VboxConfig {
    self.backend.config()
  }

  pub fn display(&self) -> VboxDisplayApi<'_> {
    VboxDisplayApi { session: self }
  }

  pub fn window(&self) -> VboxWindowApi<'_> {
    VboxWindowApi { _session: self }
  }

  pub fn vision(&self) -> VboxVisionApi<'_> {
    VboxVisionApi { _session: self }
  }

  pub fn input(&self) -> VboxInputApi<'_> {
    VboxInputApi { session: self }
  }

  pub fn clipboard(&self) -> VboxClipboardApi<'_> {
    VboxClipboardApi { session: self }
  }

  pub fn accessibility(&self) -> VboxAccessibilityApi<'_> {
    VboxAccessibilityApi { _session: self }
  }

  pub fn applications(&self) -> VboxApplicationApi<'_> {
    VboxApplicationApi { _session: self }
  }
}

#[derive(Clone, Copy, Debug)]
pub struct VboxDisplayApi<'a> {
  session: &'a VboxDriverSession,
}

#[derive(Clone, Copy, Debug)]
pub struct VboxWindowApi<'a> {
  _session: &'a VboxDriverSession,
}

#[derive(Clone, Copy, Debug)]
pub struct VboxVisionApi<'a> {
  _session: &'a VboxDriverSession,
}

#[derive(Clone, Copy, Debug)]
pub struct VboxInputApi<'a> {
  session: &'a VboxDriverSession,
}

#[derive(Clone, Copy, Debug)]
pub struct VboxClipboardApi<'a> {
  session: &'a VboxDriverSession,
}

#[derive(Clone, Copy, Debug)]
pub struct VboxAccessibilityApi<'a> {
  _session: &'a VboxDriverSession,
}

#[derive(Clone, Copy, Debug)]
pub struct VboxApplicationApi<'a> {
  _session: &'a VboxDriverSession,
}

impl VboxDisplayApi<'_> {
  pub fn list(&self) -> DriverResult<ObservedDisplays> {
    let display = self.session.backend.display()?;
    Ok(ObservedDisplays {
      displays: vec![display],
    })
  }

  pub fn capture(&self, options: CaptureOptions) -> DriverResult<DisplayCapture> {
    if options.window.is_some() || options.region.is_some() {
      return Err(invalid("display.capture does not accept window or region capture options"));
    }
    if let Activation::ActivateFirst { .. } = options.activation {
      return Err(invalid("display.capture cannot activate an application without an application target"));
    }
    let (image, backend_name, fallback_reason) = self.session.backend.capture_framebuffer()?;
    let display = display_for_vm(self.session.backend.vm_name(), image.width(), image.height());
    if !matches_display_selector(&display, self.session.backend.vm_name(), options.display.as_deref()) {
      return Err(DriverError::NotFound {
        target: format!("VirtualBox display {:?}", options.display.unwrap_or_default()),
      });
    }
    let capture = Capture {
      origin: Some(Position::in_screen(ScreenPoint::new(0.0, 0.0))),
      image,
      bounds: display.frame,
      scale_factor: 1.0,
      backend: backend_name.to_string(),
      fallback_reason,
    }
    .at_resolution(options.resolution);
    Ok(DisplayCapture { display, capture })
  }

  pub fn capture_region(&self, options: CaptureOptions) -> DriverResult<RegionCapture> {
    if options.window.is_some() {
      return Err(invalid("display.capture_region does not accept nested window capture options"));
    }
    if let Activation::ActivateFirst { .. } = options.activation {
      return Err(invalid("display.capture_region cannot activate an application without an application target"));
    }
    let requested = options.region.ok_or_else(|| invalid("display.capture_region requires CaptureOptions.region"))?;
    let (image, backend_name, fallback_reason) = self.session.backend.capture_framebuffer()?;
    let display = display_for_vm(self.session.backend.vm_name(), image.width(), image.height());
    if !matches_display_selector(&display, self.session.backend.vm_name(), options.display.as_deref()) {
      return Err(DriverError::NotFound {
        target: format!("VirtualBox display {:?}", options.display.unwrap_or_default()),
      });
    }
    let region = requested.round_out().intersect(display.frame).ok_or_else(|| DriverError::NotFound {
      target: "VirtualBox display region outside display bounds".to_string(),
    })?;
    let crop_x = region.origin.x.round().max(0.0) as u32;
    let crop_y = region.origin.y.round().max(0.0) as u32;
    let crop_w = (region.size.width.round() as u32).min(image.width().saturating_sub(crop_x));
    let crop_h = (region.size.height.round() as u32).min(image.height().saturating_sub(crop_y));
    if crop_w == 0 || crop_h == 0 {
      return Err(invalid("display.capture_region produced an empty pixel crop"));
    }
    let cropped = image::imageops::crop_imm(&image, crop_x, crop_y, crop_w, crop_h).to_image();
    let bounds = Rect::new(f64::from(crop_x), f64::from(crop_y), f64::from(crop_w), f64::from(crop_h));
    let capture = Capture {
      origin: Some(Position::in_screen(ScreenPoint::from(bounds.origin))),
      image: cropped,
      bounds,
      scale_factor: 1.0,
      backend: backend_name.to_string(),
      fallback_reason,
    }
    .at_resolution(options.resolution);
    Ok(RegionCapture { display, capture })
  }
}

impl VboxVisionApi<'_> {
  pub fn recognize_text_in_capture(&self, capture: &Capture, region: RelativeRect) -> DriverResult<TextRecognition> {
    self.recognize_text_in_capture_with_options(capture, region, TextRecognitionOptions::default())
  }

  pub fn recognize_text_in_capture_with_options(
    &self,
    capture: &Capture,
    region: RelativeRect,
    options: TextRecognitionOptions,
  ) -> DriverResult<TextRecognition> {
    crate::vision::recognize_text_in_capture(capture, region, &options)
  }

  pub fn find_text_in_capture(&self, capture: &Capture, query: &str, region: RelativeRect) -> DriverResult<OcrMatches> {
    self.find_text_in_capture_with_options(capture, query, region, TextRecognitionOptions::default())
  }

  pub fn find_text_in_capture_with_options(
    &self,
    capture: &Capture,
    query: &str,
    region: RelativeRect,
    options: TextRecognitionOptions,
  ) -> DriverResult<OcrMatches> {
    crate::vision::find_text_in_capture(capture, query, region, &options)
  }
}

struct VboxMouseBackend {
  backend: Arc<VboxBackend>,
}

impl MouseBackend for VboxMouseBackend {
  fn current_position(&self) -> DriverResult<Point> {
    self.backend.current_position()
  }

  fn move_to(&self, point: Point, held: Option<MouseButton>) -> DriverResult<InputActionResult> {
    let mask = held.map(button_mask).unwrap_or(0);
    self.backend.put_mouse_event_absolute(point, 0, 0, mask)?;
    Ok(foreground_result(DisturbanceLevel::Temporary, DisturbanceLevel::None, DisturbanceLevel::None))
  }

  fn button(&self, point: Point, button: MouseButton, down: bool) -> DriverResult<InputActionResult> {
    let mask = if down { button_mask(button) } else { 0 };
    self.backend.put_mouse_event_absolute(point, 0, 0, mask)?;
    Ok(foreground_result(DisturbanceLevel::Temporary, DisturbanceLevel::Unknown, DisturbanceLevel::None))
  }
}

struct VboxKeyboardBackend {
  backend: Arc<VboxBackend>,
  keys: Vec<Scancode>,
}

impl KeyboardBackend for VboxKeyboardBackend {
  fn key_count(&self) -> usize {
    self.keys.len()
  }

  fn key(&self, index: usize, down: bool) -> DriverResult<()> {
    let bytes = if down {
      self.keys[index].make_bytes()
    } else {
      self.keys[index].break_bytes()
    };
    self.backend.put_scancodes(&bytes)
  }

  fn result(&self) -> InputActionResult {
    foreground_result(DisturbanceLevel::None, DisturbanceLevel::Unknown, DisturbanceLevel::None)
  }
}

impl VboxInputApi<'_> {
  fn mouse_backend(&self, target: Option<&InputTarget>) -> DriverResult<Arc<dyn MouseBackend>> {
    match target {
      None | Some(InputTarget::Foreground) => Ok(Arc::new(VboxMouseBackend {
        backend: Arc::clone(&self.session.backend),
      })),
      Some(InputTarget::Window(_)) | Some(InputTarget::Application { .. }) => {
        Err(DriverError::unsupported("window-targeted mouse input in VirtualBox mode"))
      }
    }
  }

  pub fn current_position(&self) -> DriverResult<Point> {
    self.session.backend.current_position()
  }

  pub fn create_mouse(&self) -> DriverResult<u64> {
    mouse_coordinator().create_mouse()
  }

  pub fn remove_mouse(&self, mouse: u64) -> DriverResult<InputActionResult> {
    mouse_coordinator().remove_mouse(mouse)
  }

  pub fn mouse_down(
    &self,
    target: &InputTarget,
    mouse: u64,
    point: Point,
    button: MouseButton,
    timeout: Duration,
  ) -> DriverResult<InputActionResult> {
    mouse_coordinator().down(mouse, point, button, timeout, self.mouse_backend(Some(target))?)
  }

  pub fn mouse_up(&self, mouse: u64) -> DriverResult<InputActionResult> {
    mouse_coordinator().up(mouse)
  }

  pub fn hold_mouse(
    &self,
    target: &InputTarget,
    mouse: u64,
    point: Point,
    button: MouseButton,
    duration: Duration,
  ) -> DriverResult<InputActionResult> {
    mouse_coordinator().hold(mouse, point, button, duration, self.mouse_backend(Some(target))?)
  }

  pub fn move_mouse_to(&self, mouse: u64, point: Point) -> DriverResult<InputActionResult> {
    mouse_coordinator().move_to(mouse, point, self.mouse_backend(None)?)
  }

  pub fn move_to(&self, point: Point) -> DriverResult<InputActionResult> {
    self.move_mouse_to(0, point)
  }

  pub fn move_mouse(&self, request: MoveMouseRequest, notify: impl FnMut(MotionEvent) -> bool) -> DriverResult<(Point, InputActionResult)> {
    let backend = self.mouse_backend(request.target.as_ref())?;
    mouse_coordinator().motion(request, None, backend, notify)
  }

  pub fn drag_mouse(&self, request: MoveMouseRequest, button: MouseButton) -> DriverResult<(Point, InputActionResult)> {
    let backend = self.mouse_backend(request.target.as_ref())?;
    mouse_coordinator().motion(request, Some(button), backend, |_| true)
  }

  pub fn click_at(&self, point: Point, button: MouseButton, click: Click, modifiers: ClickModifiers) -> DriverResult<InputActionResult> {
    let count = click.count();
    if count == 0 {
      return Err(invalid("repeated click count must be greater than zero"));
    }
    let interval = effective_click_interval(click);
    let _desktop = reserve_desktop_input()?;

    let mod_codes = scancode::click_modifier_scancodes(modifiers);
    if !mod_codes.is_empty() {
      let mut make = Vec::with_capacity(mod_codes.len() * 2);
      for code in &mod_codes {
        code.push_make(&mut make);
      }
      self.session.backend.put_scancodes(&make)?;
    }

    let mask = button_mask(button);
    let click_result = (|| -> DriverResult<()> {
      self.session.backend.put_mouse_event_absolute(point, 0, 0, 0)?;
      thread::sleep(CLICK_MOVE_SETTLE);
      for i in 0..count {
        if i > 0 {
          thread::sleep(interval);
        }
        self.session.backend.put_mouse_event_absolute(point, 0, 0, mask)?;
        thread::sleep(CLICK_DWELL);
        self.session.backend.put_mouse_event_absolute(point, 0, 0, 0)?;
      }
      Ok(())
    })();

    let release_result = if !mod_codes.is_empty() {
      let mut brk = Vec::with_capacity(mod_codes.len() * 2);
      for code in mod_codes.iter().rev() {
        code.push_break(&mut brk);
      }
      self.session.backend.put_scancodes(&brk)
    } else {
      Ok(())
    };

    match (click_result, release_result) {
      (Ok(()), Ok(())) => Ok(foreground_result(DisturbanceLevel::Temporary, DisturbanceLevel::Unknown, DisturbanceLevel::None)),
      (Err(err), Ok(())) => Err(err),
      (Ok(()), Err(rel)) => Err(rel),
      (Err(err), Err(rel)) => Err(DriverError::Backend {
        message: format!("{err}; additionally failed to release click modifiers: {rel}"),
      }),
    }
  }

  pub fn scroll_at(&self, point: Point, scroll: Scroll, settle: Duration) -> DriverResult<InputActionResult> {
    let (dz, dw) = scroll_to_vbox_notches(scroll)?;
    let _desktop = reserve_desktop_input()?;

    // Ensure the pointer rests at the scroll target first.
    self.session.backend.put_mouse_event_absolute(point, 0, 0, 0)?;
    for step_z in split_wheel_steps(dz) {
      self.session.backend.put_mouse_event_absolute(point, step_z, 0, 0)?;
    }
    for step_w in split_wheel_steps(dw) {
      self.session.backend.put_mouse_event_absolute(point, 0, step_w, 0)?;
    }
    if !settle.is_zero() {
      thread::sleep(settle);
    }
    Ok(foreground_result(DisturbanceLevel::Temporary, DisturbanceLevel::Unknown, DisturbanceLevel::None))
  }

  pub fn press_key(&self, options: KeyPressOptions) -> DriverResult<InputActionResult> {
    let chord = scancode::parse_key_chord(&options.key)?;
    let bytes = scancode::encode_chord(&chord);
    self.session.backend.put_scancodes(&bytes)?;
    if !options.settle.is_zero() {
      thread::sleep(options.settle);
    }
    Ok(foreground_result(DisturbanceLevel::None, DisturbanceLevel::Unknown, DisturbanceLevel::None))
  }

  pub fn key_down(&self, target: &InputTarget, keys: Vec<String>, policy: InputPolicy, timeout: Duration) -> DriverResult<KeyboardHold> {
    if !matches!(target, InputTarget::Foreground) || policy != InputPolicy::ForegroundPreferred {
      return Err(DriverError::unsupported("VirtualBox targeted keyboard input"));
    }
    let codes = scancode::resolve_key_combination(&PressKeysOptions {
      keys,
      ..Default::default()
    })?;
    keyboard_hold_controller().clone().down(
      Arc::new(VboxKeyboardBackend {
        backend: Arc::clone(&self.session.backend),
        keys: codes,
      }),
      timeout,
    )
  }

  pub fn key_up(&self, hold: KeyboardHoldId) -> DriverResult<InputActionResult> {
    keyboard_hold_controller().up(hold)
  }

  pub fn hold_keys(
    &self,
    target: &InputTarget,
    keys: Vec<String>,
    policy: InputPolicy,
    duration: Duration,
  ) -> DriverResult<InputActionResult> {
    let mut hold = self.key_down(target, keys, policy, duration.saturating_add(Duration::from_secs(1)))?;
    hold.wait_and_release(duration)
  }

  pub fn input_keyboard(
    &self,
    target: &InputTarget,
    inputs: Vec<KeyboardInput>,
    dry_run: bool,
  ) -> Result<Option<Vec<InputActionResult>>, KeyboardInputError> {
    if inputs.is_empty() {
      return Err(keyboard_failure(invalid("keyboard input requires at least one action"), 0, vec![], 0));
    }
    if !matches!(target, InputTarget::Foreground) {
      return Err(keyboard_failure(DriverError::unsupported("VirtualBox targeted keyboard input"), 0, vec![], 0));
    }

    let plans = inputs
      .iter()
      .enumerate()
      .map(|(index, input)| {
        if input.policy() != InputPolicy::ForegroundPreferred {
          return Err(keyboard_failure(invalid("VirtualBox keyboard input requires foreground-preferred policy"), index, vec![], 0));
        }
        let plan = match input {
          KeyboardInput::PressKeys { options, .. } => scancode::resolve_key_combination(options).map(Some),
          KeyboardInput::TypeText { options, .. } => validate_submit(options.submit).map(|_| None),
          KeyboardInput::PasteText { options, .. } => validate_submit(options.submit).map(|_| None),
        };
        plan.map_err(|cause| keyboard_failure(cause, index, vec![], 0))
      })
      .collect::<Result<Vec<_>, _>>()?;

    if dry_run {
      return Ok(None);
    }

    let mut completed = Vec::with_capacity(inputs.len());
    for (index, (input, plan)) in inputs.into_iter().zip(plans).enumerate() {
      let action = match input {
        KeyboardInput::PressKeys { options, .. } => {
          let codes = plan.expect("validated press combination");
          let bytes = scancode::encode_chord(&codes);
          let mut combined: Option<InputActionResult> = None;
          for repetition in 0..options.count {
            if repetition > 0 {
              thread::sleep(options.interval);
            }
            self.session.backend.put_scancodes(&bytes).map_err(|cause| keyboard_failure(cause, index, completed.clone(), repetition))?;
            let step = foreground_result(DisturbanceLevel::None, DisturbanceLevel::Unknown, DisturbanceLevel::None);
            if let Some(combined) = &mut combined {
              combined.attempts.extend(step.attempts);
            } else {
              combined = Some(step);
            }
          }
          if !options.settle.is_zero() {
            thread::sleep(options.settle);
          }
          combined.expect("validated positive press count")
        }
        KeyboardInput::TypeText { text, options } => {
          self.type_text(&text, options).map_err(|cause| keyboard_failure(cause, index, completed.clone(), 0))?
        }
        KeyboardInput::PasteText { options, .. } => {
          self.paste_text(options).map_err(|cause| keyboard_failure(cause, index, completed.clone(), 0))?
        }
      };
      completed.push(action);
    }
    Ok(Some(completed))
  }

  pub fn type_text(&self, text: &str, options: TypeTextOptions) -> DriverResult<InputActionResult> {
    if matches!(options.policy, InputPolicy::BackgroundOnly) {
      return Err(invalid("VirtualBox type_text cannot use background_only input policy"));
    }
    let submit = validate_submit(options.submit)?;

    if scancode::encode_ascii_text(text).is_none() {
      // Non-ASCII / Unicode text cannot be encoded directly as PS/2 scancodes;
      // route through VirtualBox Guest Additions clipboard + hardware Ctrl+V.
      return self.paste_text(PasteTextOptions {
        text: text.to_string(),
        replace_existing: options.replace_existing,
        submit: options.submit,
        settle: options.settle,
      });
    }

    if options.replace_existing {
      self.select_all_and_delete()?;
    }

    if !text.is_empty() {
      if options.inter_char_delay.is_zero() {
        self.session.backend.put_ascii_text(text)?;
      } else {
        for (idx, ch) in text.chars().enumerate() {
          if ch == '\r' {
            continue;
          }
          if idx > 0 {
            thread::sleep(options.inter_char_delay);
          }
          let bytes = scancode::encode_ascii_text(&ch.to_string()).expect("already verified ASCII");
          self.session.backend.put_scancodes(&bytes)?;
        }
      }
    }

    if let Some(code) = submit {
      self.session.backend.put_scancodes(&scancode::encode_chord(&[code]))?;
    }
    if !options.settle.is_zero() {
      thread::sleep(options.settle);
    }
    Ok(foreground_result(DisturbanceLevel::None, DisturbanceLevel::Unknown, DisturbanceLevel::None))
  }

  pub fn paste_text(&self, options: PasteTextOptions) -> DriverResult<InputActionResult> {
    let submit = validate_submit(options.submit)?;
    let previous = self.session.clipboard().snapshot()?;

    let paste_attempt = (|| -> DriverResult<()> {
      self.session.clipboard().set_text(&options.text)?;
      if options.replace_existing {
        self.select_all_and_delete()?;
      }
      self.paste()?;
      thread::sleep(PASTE_RESTORE_HOLD);
      Ok(())
    })();

    let restore_attempt = self.session.clipboard().restore(&previous);
    match (paste_attempt, restore_attempt) {
      (Ok(()), Ok(())) => {}
      (Err(error), Ok(())) => return Err(error),
      (Ok(()), Err(restore)) => {
        return Err(DriverError::Backend {
          message: format!("pasted text in VirtualBox guest but failed to restore clipboard: {restore}"),
        });
      }
      (Err(error), Err(restore)) => {
        return Err(DriverError::Backend {
          message: format!("{error}; additionally failed to restore VirtualBox guest clipboard: {restore}"),
        });
      }
    }

    if let Some(code) = submit {
      self.session.backend.put_scancodes(&scancode::encode_chord(&[code]))?;
    }
    if !options.settle.is_zero() {
      thread::sleep(options.settle);
    }

    Ok(InputActionResult {
      selected_path: InputDeliveryPath::ClipboardPaste,
      attempts: vec![InputAttempt {
        path: InputDeliveryPath::ClipboardPaste,
        succeeded: true,
        message: Some("delivered text via VirtualBox Guest Additions clipboard and hardware Ctrl+V".to_string()),
      }],
      verified: false,
      mouse_disturbance: DisturbanceLevel::None,
      focus_disturbance: DisturbanceLevel::Unknown,
      clipboard_disturbance: DisturbanceLevel::Temporary,
    })
  }

  pub fn copy(&self) -> DriverResult<()> {
    let bytes = scancode::encode_chord(&[scancode::LCTRL, scancode::KEY_C]);
    self.session.backend.put_scancodes(&bytes)
  }

  pub fn paste(&self) -> DriverResult<()> {
    let bytes = scancode::encode_chord(&[scancode::LCTRL, scancode::KEY_V]);
    self.session.backend.put_scancodes(&bytes)
  }

  fn select_all_and_delete(&self) -> DriverResult<()> {
    let ctrl_a = scancode::encode_chord(&[scancode::LCTRL, scancode::KEY_A]);
    let backspace = scancode::encode_chord(&[scancode::BACKSPACE]);
    self.session.backend.put_scancodes(&ctrl_a)?;
    self.session.backend.put_scancodes(&backspace)
  }
}

impl VboxClipboardApi<'_> {
  pub fn snapshot(&self) -> DriverResult<String> {
    self.session.backend.guest_clipboard_get()
  }

  pub fn restore(&self, snapshot: &str) -> DriverResult<()> {
    self.session.backend.guest_clipboard_set(snapshot)
  }

  pub fn set_text(&self, text: &str) -> DriverResult<()> {
    self.session.backend.guest_clipboard_set(text)
  }
}

// Capabilities that do not apply to out-of-band hypervisor control explicitly return
// `DriverError::unsupported(...)` rather than falling back to the host OS desktop.

impl VboxWindowApi<'_> {
  pub fn list(&self) -> DriverResult<Vec<Window>> {
    Err(DriverError::unsupported("window.list"))
  }

  pub fn get(&self, _window_id: &str) -> DriverResult<Window> {
    Err(DriverError::unsupported("window.get"))
  }

  pub fn resolve(&self, _selector: WindowSelector) -> DriverResult<Window> {
    Err(DriverError::unsupported("window.resolve"))
  }

  pub fn activate(&self, _window: &Window) -> DriverResult<()> {
    Err(DriverError::unsupported("window.activate"))
  }

  pub fn capture(&self, _window: &Window) -> DriverResult<Capture> {
    Err(DriverError::unsupported("window.capture"))
  }

  pub fn capture_with(&self, _window: &Window, _options: CaptureOptions) -> DriverResult<Capture> {
    Err(DriverError::unsupported("window.capture_with"))
  }

  pub fn to_screen_point(&self, _window: &Window, _point: WindowPoint) -> DriverResult<ScreenPoint> {
    Err(DriverError::unsupported("window.to_screen_point"))
  }

  pub fn to_window_point(&self, _window: &Window, _point: ScreenPoint) -> DriverResult<WindowPoint> {
    Err(DriverError::unsupported("window.to_window_point"))
  }

  pub fn find_text(&self, _window: &Window, _query: &str, _region: RelativeRect, _wait: WaitOptions) -> DriverResult<OcrMatches> {
    Err(DriverError::unsupported("window.find_text"))
  }

  pub fn wait_text(&self, _window: &Window, _query: &str, _region: RelativeRect, _wait: WaitOptions) -> DriverResult<OcrMatches> {
    Err(DriverError::unsupported("window.wait_text"))
  }

  pub fn set_frame(
    &self,
    _window: &Window,
    _origin: Option<Point>,
    _size: Option<Size>,
    _options: WindowMutationOptions,
  ) -> DriverResult<WindowMutationResult> {
    Err(DriverError::unsupported("window.set_frame"))
  }

  pub fn set_state(
    &self,
    _window: &Window,
    _state: WindowStateTarget,
    _options: WindowMutationOptions,
  ) -> DriverResult<WindowMutationResult> {
    Err(DriverError::unsupported("window.set_state"))
  }

  pub fn focus(&self, _window: &Window, _options: WindowMutationOptions) -> DriverResult<WindowMutationResult> {
    Err(DriverError::unsupported("window.focus"))
  }
}

impl WindowInput for VboxWindowApi<'_> {
  fn click(&self, _window: &Window, _point: WindowPoint, _options: ClickOptions) -> DriverResult<InputActionResult> {
    Err(DriverError::unsupported("window.click"))
  }

  fn scroll(&self, _window: &Window, _point: WindowPoint, _scroll: Scroll, _options: ScrollOptions) -> DriverResult<InputActionResult> {
    Err(DriverError::unsupported("window.scroll"))
  }

  fn scroll_quantum(&self) -> f64 {
    100.0
  }

  fn drag(
    &self,
    _window: &Window,
    _movement: MoveMouseRequest,
    _button: MouseButton,
    _policy: InputPolicy,
  ) -> DriverResult<(Point, InputActionResult)> {
    Err(DriverError::unsupported("window.drag"))
  }
}

impl VboxAccessibilityApi<'_> {
  pub fn focus_text(&self, _options: FocusTextOptions) -> DriverResult<AxFocusResult> {
    Err(DriverError::unsupported("accessibility.focus_text"))
  }
}

impl VboxApplicationApi<'_> {
  pub fn activate(&self, _application_id: &str, _settle: Duration) -> DriverResult<ApplicationActivationResult> {
    Err(DriverError::unsupported("application.activate"))
  }
}

fn validate_submit(submit: TextSubmit) -> DriverResult<Option<Scancode>> {
  match submit {
    TextSubmit::No => Ok(None),
    TextSubmit::Return => Ok(Some(scancode::RETURN)),
    TextSubmit::Search | TextSubmit::Done | TextSubmit::Go => {
      Err(invalid(format!("text submit {submit:?} is not supported by the VirtualBox driver")))
    }
  }
}

fn foreground_result(
  mouse_disturbance: DisturbanceLevel,
  focus_disturbance: DisturbanceLevel,
  clipboard_disturbance: DisturbanceLevel,
) -> InputActionResult {
  InputActionResult {
    selected_path: InputDeliveryPath::ForegroundSystemEvents,
    attempts: vec![InputAttempt::success(
      InputDeliveryPath::ForegroundSystemEvents,
    )],
    verified: false,
    mouse_disturbance,
    focus_disturbance,
    clipboard_disturbance,
  }
}

fn keyboard_failure(
  cause: DriverError,
  action_index: usize,
  completed: Vec<InputActionResult>,
  completed_presses: u32,
) -> KeyboardInputError {
  KeyboardInputError {
    cause,
    progress: KeyboardInputProgress {
      action_index,
      completed,
      completed_presses,
    },
  }
}

fn effective_click_interval(click: Click) -> Duration {
  match click.interval() {
    Some(interval) if !interval.is_zero() => interval,
    _ => DEFAULT_REPEATED_CLICK_INTERVAL,
  }
}

fn invalid(message: impl Into<String>) -> DriverError {
  DriverError::InvalidInput {
    message: message.into(),
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use auv_driver_common::AxTextSelector;

  #[test]
  fn open_local_validates_non_empty_vm_name() {
    let err = VboxDriver::new(VboxConfig::new("   ")).open_local().unwrap_err();
    assert!(matches!(err, DriverError::InvalidInput { .. }));

    let session = VboxDriver::new(VboxConfig::new("win11-test")).open_local().unwrap();
    assert_eq!(session.descriptor().id, VBOX_DRIVER_ID);
    assert_eq!(session.descriptor().platform, PlatformKind::Remote);
  }

  #[test]
  fn unsupported_out_of_band_capabilities_return_driver_error_unsupported() {
    let session = VboxDriver::new(VboxConfig::new("win11-test")).open_local().unwrap();

    assert!(matches!(
      session.window().list(),
      Err(DriverError::Unsupported {
        operation: "window.list",
        ..
      })
    ));
    assert!(matches!(
      session.window().get("1"),
      Err(DriverError::Unsupported {
        operation: "window.get",
        ..
      })
    ));
    assert!(matches!(
      session.applications().activate("notepad.exe", Duration::ZERO),
      Err(DriverError::Unsupported {
        operation: "application.activate",
        ..
      })
    ));
    assert!(matches!(
      session.accessibility().focus_text(FocusTextOptions {
        app: "notepad".into(),
        selector: AxTextSelector::Query("Editor".into()),
        expected_role: None,
      }),
      Err(DriverError::Unsupported {
        operation: "accessibility.focus_text",
        ..
      })
    ));
  }

  #[test]
  fn clipboard_and_unicode_paste_report_missing_guest_credentials() {
    let session = VboxDriver::new(VboxConfig::new("win11-test")).open_local().unwrap();
    let err = session.clipboard().snapshot().unwrap_err();
    assert!(matches!(err, DriverError::FailedPrecondition { .. }));

    let err = session.input().type_text("你好", TypeTextOptions::default()).unwrap_err();
    assert!(matches!(err, DriverError::FailedPrecondition { .. }));
  }

  // ROOT CAUSE:
  //
  // If `click_at` sends move, button-down, button-up, or repeated presses with
  // 0ms or sub-frame (`15ms`) gaps, VirtualBox `usbtablet` HID report coalescing
  // drops the first click after a pointer jump or merges consecutive presses.
  //
  // Before the fix, `click_at` pressed immediately after moving (`0ms`), held for
  // `15ms`, and skipped sleeping between repeated presses when `interval` was zero.
  // The fix enforces a `50ms` move settle, `60ms` button dwell, and `100ms`
  // fallback spacing for repeated/double clicks with a zero interval.
  #[test]
  fn click_timing_guards_against_usbtablet_hid_coalescing() {
    assert_eq!(CLICK_MOVE_SETTLE, Duration::from_millis(50));
    assert_eq!(CLICK_DWELL, Duration::from_millis(60));
    assert_eq!(effective_click_interval(Click::Single), Duration::from_millis(100));
    assert_eq!(
      effective_click_interval(Click::Double {
        interval: Duration::ZERO
      }),
      Duration::from_millis(100)
    );
    assert_eq!(
      effective_click_interval(Click::Repeated {
        count: 3,
        interval: Duration::ZERO,
      }),
      Duration::from_millis(100)
    );
    assert_eq!(
      effective_click_interval(Click::Double {
        interval: Duration::from_millis(150),
      }),
      Duration::from_millis(150)
    );
  }
}
