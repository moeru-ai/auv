//! VirtualBox transport coordinator combining Windows COM (`IDispatch`) and `VBoxManage` CLI.

use std::process::Command;
use std::sync::{Arc, Mutex};

use auv_driver_common::display::Display;
use auv_driver_common::{CoordinateSpace, DriverError, DriverResult, MouseButton, Point, Rect, Scroll};
use image::RgbaImage;

use crate::config::{GuestOs, VboxConfig};
use crate::guest::{self, VmInfo};
use crate::scancode;

// NOTICE(vbox-scroll-pixels-per-notch): AUV models scroll deltas in logical
// pixels (positive delta_y scrolls down, positive delta_x scrolls right), with
// 100 logical pixels per wheel notch matching `auv-driver-windows`. VirtualBox
// `IMouse::PutMouseEventAbsolute` takes integer wheel notches where `dz > 0`
// scrolls down and `dw > 0` scrolls right (matching PS/2 IntelliMouse / VBoxSDL).
const SCROLL_PIXELS_PER_NOTCH: f64 = 100.0;
const MAX_WHEEL_STEP: i32 = 120;

#[derive(Default)]
struct VboxState {
  last_pointer: Option<Point>,
  cached_resolution: Option<(u32, u32)>,
  detected_guest_os: Option<GuestOs>,
}

pub struct VboxBackend {
  config: VboxConfig,
  state: Mutex<VboxState>,
  #[cfg(target_os = "windows")]
  com: Mutex<Option<crate::com_windows::ComWorker>>,
}

impl std::fmt::Debug for VboxBackend {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.debug_struct("VboxBackend").field("vm", &self.config.vm).finish()
  }
}

impl VboxBackend {
  pub fn new(config: VboxConfig) -> Arc<Self> {
    Arc::new(Self {
      config,
      state: Mutex::new(VboxState::default()),
      #[cfg(target_os = "windows")]
      com: Mutex::new(None),
    })
  }

  pub fn config(&self) -> &VboxConfig {
    &self.config
  }

  pub fn vm_name(&self) -> &str {
    &self.config.vm
  }

  pub fn display(&self) -> DriverResult<Display> {
    let (width, height) = self.get_resolution()?;
    Ok(display_for_vm(&self.config.vm, width, height))
  }

  pub fn get_resolution(&self) -> DriverResult<(u32, u32)> {
    #[cfg(target_os = "windows")]
    if let Ok((w, h)) = self.with_com(|worker| worker.get_resolution()) {
      self.remember_resolution(w, h);
      return Ok((w, h));
    }

    if let Ok(info) = self.showvminfo()
      && let Some((w, h)) = info.video_mode
    {
      self.remember_resolution(w, h);
      return Ok((w, h));
    }

    let (image, _, _) = self.capture_framebuffer()?;
    let dims = (image.width(), image.height());
    self.remember_resolution(dims.0, dims.1);
    Ok(dims)
  }

  pub fn capture_framebuffer(&self) -> DriverResult<(RgbaImage, &'static str, Option<String>)> {
    #[cfg(target_os = "windows")]
    {
      match self.with_com(|worker| worker.capture_rgba()) {
        Ok((width, height, bytes)) => {
          let image = RgbaImage::from_raw(width, height, bytes)
            .ok_or_else(|| backend("VirtualBox COM screenshot buffer dimensions did not match RGBA8"))?;
          self.remember_resolution(width, height);
          return Ok((image, "vbox.com", None));
        }
        Err(com_error) => {
          let image = self.capture_screenshot_cli()?;
          self.remember_resolution(image.width(), image.height());
          return Ok((image, "vbox.cli", Some(format!("COM capture failed: {com_error}"))));
        }
      }
    }

    #[cfg(not(target_os = "windows"))]
    {
      let image = self.capture_screenshot_cli()?;
      self.remember_resolution(image.width(), image.height());
      Ok((image, "vbox.cli", None))
    }
  }

  pub fn current_position(&self) -> DriverResult<Point> {
    if let Some(point) = self.state.lock().unwrap().last_pointer {
      return Ok(point);
    }
    let (width, height) = self.resolution_cached_or_live()?;
    let center = Point::new(f64::from(width) / 2.0, f64::from(height) / 2.0);
    self.state.lock().unwrap().last_pointer = Some(center);
    Ok(center)
  }

  pub fn put_mouse_event_absolute(&self, point: Point, dz: i32, dw: i32, button_mask: i32) -> DriverResult<()> {
    let (width, height) = self.resolution_cached_or_live()?;
    let (x, y) = to_vbox_absolute_coords(point, width, height)?;

    #[cfg(target_os = "windows")]
    {
      self.with_com(|worker| worker.put_mouse_event_absolute(x, y, dz, dw, button_mask))?;
      self.state.lock().unwrap().last_pointer = Some(Point::new(f64::from(x - 1), f64::from(y - 1)));
      Ok(())
    }

    #[cfg(not(target_os = "windows"))]
    {
      // TODO(vbox-xpcom-pointer): VBoxManage CLI has no mouse injection subcommand;
      // non-Windows hosts need an XPCOM or vboxwebsrv transport in a follow-up slice.
      let _ = (x, y, dz, dw, button_mask);
      Err(DriverError::unsupported_with_recovery(
        "vbox.pointer",
        "VirtualBox pointer injection currently requires a Windows host with VirtualBox COM",
      ))
    }
  }

  pub fn put_scancodes(&self, scancodes: &[u8]) -> DriverResult<()> {
    if scancodes.is_empty() {
      return Ok(());
    }

    #[cfg(target_os = "windows")]
    if self.with_com(|worker| worker.put_scancodes(scancodes.to_vec())).is_ok() {
      return Ok(());
    }

    let mut args = vec![
      "controlvm".to_string(),
      self.config.vm.clone(),
      "keyboardputscancode".to_string(),
    ];
    args.extend(scancode::format_hex(scancodes));
    self.run_vboxmanage(&args)?;
    Ok(())
  }

  pub fn put_ascii_text(&self, text: &str) -> DriverResult<()> {
    if text.is_empty() {
      return Ok(());
    }

    #[cfg(target_os = "windows")]
    if let Some(bytes) = scancode::encode_ascii_text(text)
      && self.with_com(|worker| worker.put_scancodes(bytes)).is_ok()
    {
      return Ok(());
    }

    if scancode::is_pure_printable_ascii(text) {
      let args = vec![
        "controlvm".to_string(),
        self.config.vm.clone(),
        "keyboardputstring".to_string(),
        text.to_string(),
      ];
      self.run_vboxmanage(&args)?;
      return Ok(());
    }

    let bytes =
      scancode::encode_ascii_text(text).ok_or_else(|| backend("attempted to deliver non-ASCII text through ASCII scancode path"))?;
    self.put_scancodes(&bytes)
  }

  pub fn resolve_guest_os(&self) -> DriverResult<GuestOs> {
    if let Some(configured) = self.config.guest_os {
      return Ok(configured);
    }
    if let Some(cached) = self.state.lock().unwrap().detected_guest_os {
      return Ok(cached);
    }
    let info = self.showvminfo()?;
    let detected = info
      .ostype
      .as_deref()
      .map(GuestOs::from_ostype)
      .ok_or_else(|| backend(format!("VBoxManage showvminfo did not report ostype for VM {:?}", self.config.vm)))?;
    self.state.lock().unwrap().detected_guest_os = Some(detected);
    Ok(detected)
  }

  pub fn guest_clipboard_get(&self) -> DriverResult<String> {
    let (user, password) = self.config.guest_credentials()?;
    let guest_os = self.resolve_guest_os()?;
    let args = guest::build_get_clipboard_args(&self.config.vm, user, password, guest_os);
    let stdout = self.run_vboxmanage(&args)?;
    guest::decode_clipboard_stdout(&stdout)
  }

  pub fn guest_clipboard_set(&self, text: &str) -> DriverResult<()> {
    let (user, password) = self.config.guest_credentials()?;
    let guest_os = self.resolve_guest_os()?;
    let args = guest::build_set_clipboard_args(&self.config.vm, user, password, guest_os, text);
    self.run_vboxmanage(&args)?;
    Ok(())
  }

  fn resolution_cached_or_live(&self) -> DriverResult<(u32, u32)> {
    if let Some(res) = self.state.lock().unwrap().cached_resolution {
      return Ok(res);
    }
    self.get_resolution()
  }

  fn remember_resolution(&self, width: u32, height: u32) {
    if width > 0 && height > 0 {
      self.state.lock().unwrap().cached_resolution = Some((width, height));
    }
  }

  fn showvminfo(&self) -> DriverResult<VmInfo> {
    let args = vec![
      "showvminfo".to_string(),
      self.config.vm.clone(),
      "--machinereadable".to_string(),
    ];
    let stdout = self.run_vboxmanage(&args)?;
    Ok(guest::parse_showvminfo(&stdout))
  }

  fn capture_screenshot_cli(&self) -> DriverResult<RgbaImage> {
    let temp = tempfile::Builder::new()
      .prefix("auv-vbox-screen-")
      .suffix(".png")
      .tempfile()
      .map_err(|error| backend(format!("failed to create temporary screenshot file: {error}")))?;
    let path = temp.into_temp_path();
    let path_str = path.to_str().ok_or_else(|| backend("temporary screenshot path is not valid UTF-8"))?;

    let args = vec![
      "controlvm".to_string(),
      self.config.vm.clone(),
      "screenshotpng".to_string(),
      path_str.to_string(),
    ];
    self.run_vboxmanage(&args)?;

    let bytes = std::fs::read(&path).map_err(|error| backend(format!("failed to read VirtualBox screenshot PNG: {error}")))?;
    let decoded = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)
      .map_err(|error| backend(format!("failed to decode VirtualBox screenshot PNG: {error}")))?;
    Ok(decoded.to_rgba8())
  }

  fn run_vboxmanage(&self, args: &[String]) -> DriverResult<String> {
    let exe = self.config.resolve_vboxmanage()?;
    let output = Command::new(&exe).args(args).output().map_err(|error| backend(format!("failed to execute {}: {error}", exe.display())))?;
    if !output.status.success() {
      let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
      let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
      let detail = if !stderr.is_empty() { stderr } else { stdout };
      return Err(backend(format!(
        "VBoxManage {} failed (exit {:?}): {detail}",
        args.first().map(String::as_str).unwrap_or_default(),
        output.status.code()
      )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
  }

  #[cfg(target_os = "windows")]
  fn with_com<T>(&self, op: impl FnOnce(&crate::com_windows::ComWorker) -> DriverResult<T>) -> DriverResult<T> {
    let mut guard = self.com.lock().unwrap();
    if guard.is_none() {
      *guard = Some(crate::com_windows::ComWorker::spawn(self.config.vm.clone())?);
    }
    op(guard.as_ref().expect("COM worker initialized"))
  }
}

pub fn display_for_vm(vm: &str, width: u32, height: u32) -> Display {
  Display {
    id: format!("vbox:{vm}"),
    name: Some(format!("VirtualBox ({vm})")),
    frame: Rect::new(0.0, 0.0, f64::from(width), f64::from(height)),
    coordinate_space: CoordinateSpace::Screen,
    scale_factor: 1.0,
    is_primary: true,
    is_builtin: Some(false),
  }
}

pub fn matches_display_selector(display: &Display, vm: &str, selector: Option<&str>) -> bool {
  let Some(selector) = selector.map(str::trim).filter(|value| !value.is_empty()) else {
    return true;
  };
  selector == display.id
    || selector == vm
    || selector == "0"
    || selector.eq_ignore_ascii_case("primary")
    || display.name.as_deref().is_some_and(|name| name.eq_ignore_ascii_case(selector))
}

/// Converts 0-based logical VM coordinates (`scale_factor = 1.0`) to 1-based
/// VirtualBox `PutMouseEventAbsolute` coordinates clamped to `[1, width] x [1, height]`.
pub fn to_vbox_absolute_coords(point: Point, width: u32, height: u32) -> DriverResult<(i32, i32)> {
  if !point.x.is_finite() || !point.y.is_finite() {
    return Err(DriverError::InvalidInput {
      message: "pointer coordinates must be finite".to_string(),
    });
  }
  if width == 0 || height == 0 {
    return Err(backend("cannot map pointer coordinates onto a 0x0 VirtualBox display"));
  }
  let max_x = i64::from(width);
  let max_y = i64::from(height);
  let x = (point.x.round() as i64 + 1).clamp(1, max_x) as i32;
  let y = (point.y.round() as i64 + 1).clamp(1, max_y) as i32;
  Ok((x, y))
}

pub fn button_mask(button: MouseButton) -> i32 {
  match button {
    MouseButton::Left => 0x01,
    MouseButton::Right => 0x02,
    MouseButton::Middle => 0x04,
  }
}

/// Converts AUV logical-pixel scroll deltas into VirtualBox `(dz, dw)` integer wheel notches.
pub fn scroll_to_vbox_notches(scroll: Scroll) -> DriverResult<(i32, i32)> {
  if !scroll.delta_x.is_finite() || !scroll.delta_y.is_finite() {
    return Err(DriverError::InvalidInput {
      message: "scroll deltas must be finite".to_string(),
    });
  }
  Ok((pixels_to_notches(scroll.delta_y), pixels_to_notches(scroll.delta_x)))
}

/// Splits a large notch delta into bounded `<= MAX_WHEEL_STEP` chunks to avoid 8-bit HID overflow.
pub fn split_wheel_steps(total: i32) -> Vec<i32> {
  if total == 0 {
    return Vec::new();
  }
  let mut remaining = total;
  let mut steps = Vec::new();
  while remaining != 0 {
    let step = remaining.clamp(-MAX_WHEEL_STEP, MAX_WHEEL_STEP);
    steps.push(step);
    remaining -= step;
  }
  steps
}

fn pixels_to_notches(pixels: f64) -> i32 {
  if pixels == 0.0 {
    return 0;
  }
  let raw = (pixels / SCROLL_PIXELS_PER_NOTCH).round();
  if raw == 0.0 {
    if pixels > 0.0 { 1 } else { -1 }
  } else {
    raw.clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i32
  }
}

fn backend(message: impl Into<String>) -> DriverError {
  DriverError::Backend {
    message: message.into(),
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn maps_and_clamps_logical_coordinates_to_one_based_vbox_pixels() {
    assert_eq!(to_vbox_absolute_coords(Point::new(0.0, 0.0), 1920, 1080).unwrap(), (1, 1));
    assert_eq!(to_vbox_absolute_coords(Point::new(1919.0, 1079.0), 1920, 1080).unwrap(), (1920, 1080));
    assert_eq!(to_vbox_absolute_coords(Point::new(100.6, 200.4), 1920, 1080).unwrap(), (102, 201));
    assert_eq!(to_vbox_absolute_coords(Point::new(-50.0, -10.0), 1920, 1080).unwrap(), (1, 1));
    assert_eq!(to_vbox_absolute_coords(Point::new(5000.0, 9000.0), 1920, 1080).unwrap(), (1920, 1080));
    assert!(to_vbox_absolute_coords(Point::new(f64::NAN, 10.0), 1920, 1080).is_err());
    assert!(to_vbox_absolute_coords(Point::new(10.0, 10.0), 0, 1080).is_err());
  }

  #[test]
  fn button_masks_match_virtualbox_imouse_bits() {
    assert_eq!(button_mask(MouseButton::Left), 0x01);
    assert_eq!(button_mask(MouseButton::Right), 0x02);
    assert_eq!(button_mask(MouseButton::Middle), 0x04);
  }

  #[test]
  fn scroll_conversion_preserves_nonzero_direction_and_chunks_large_deltas() {
    assert_eq!(scroll_to_vbox_notches(Scroll::new(0.0, 300.0)).unwrap(), (3, 0));
    assert_eq!(scroll_to_vbox_notches(Scroll::new(-200.0, -30.0)).unwrap(), (-1, -2));
    assert_eq!(split_wheel_steps(250), vec![120, 120, 10]);
    assert_eq!(split_wheel_steps(-130), vec![-120, -10]);
  }

  #[test]
  fn display_geometry_uses_scale_factor_one_and_pixel_dimensions() {
    let display = display_for_vm("win11", 1920, 1080);
    assert_eq!(display.id, "vbox:win11");
    assert_eq!(display.scale_factor, 1.0);
    assert_eq!(display.frame, Rect::new(0.0, 0.0, 1920.0, 1080.0));
    assert!(display.is_primary);
    assert!(matches_display_selector(&display, "win11", None));
    assert!(matches_display_selector(&display, "win11", Some("vbox:win11")));
    assert!(matches_display_selector(&display, "win11", Some("primary")));
    assert!(!matches_display_selector(&display, "win11", Some("other-display")));
  }
}
