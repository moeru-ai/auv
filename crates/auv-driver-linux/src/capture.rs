#[cfg(target_os = "linux")]
use std::sync::{Arc, Mutex};

#[cfg(target_os = "linux")]
use auv_driver_common::capture::Capture;
use auv_driver_common::capture::{DisplayCapture, RegionCapture};
#[cfg(target_os = "linux")]
use auv_driver_common::display::Display;
use auv_driver_common::display::ObservedDisplays;
use auv_driver_common::error::DriverResult;
#[cfg(target_os = "linux")]
use auv_driver_common::geometry::CoordinateSpace;
use auv_driver_common::geometry::Rect;

#[cfg(target_os = "linux")]
use crate::driver::LinuxDriverSessionState;
#[cfg(any(target_os = "linux", test))]
use crate::error::backend;
#[cfg(any(target_os = "linux", test))]
use crate::error::invalid_input;
#[cfg(target_os = "linux")]
use crate::native::portal::{ScreenCastFrame, ScreenCastSession};
#[cfg(target_os = "linux")]
pub(crate) use display::OutputLayout;
#[cfg(target_os = "linux")]
use display::{list_targets, resolve_for_region, selected_target_or_none};

mod display;
mod window_stream;

#[cfg(target_os = "linux")]
pub(crate) use window_stream::open_window_stream;

#[cfg(target_os = "linux")]
const PORTAL_CAPTURE_BACKEND: &str = "xdg-desktop-portal.screenshot";
#[cfg(target_os = "linux")]
const PORTAL_SCREENCAST_BACKEND: &str = "xdg-desktop-portal.screencast.pipewire";
#[cfg(target_os = "linux")]
const WLR_SCREENCOPY_BACKEND: &str = "wayland.wlr-screencopy";

#[cfg(target_os = "linux")]
pub fn list_displays() -> DriverResult<ObservedDisplays> {
  Ok(ObservedDisplays {
    displays: list_targets()?.into_iter().map(|target| target.display).collect(),
  })
}

#[cfg(not(target_os = "linux"))]
pub fn list_displays() -> DriverResult<ObservedDisplays> {
  Err(auv_driver_common::error::DriverError::unsupported("display.list"))
}

#[cfg(target_os = "linux")]
pub fn capture_display(state: &Arc<Mutex<LinuxDriverSessionState>>, selector: Option<&str>) -> DriverResult<DisplayCapture> {
  let target = selected_target_or_none(selector)?;
  let target_bounds = target.as_ref().map(|target| target.display.frame);
  if capture_backend(state) == crate::CaptureBackend::WaylandScreencopy {
    let display = target.ok_or_else(|| backend("wlr-screencopy capture requires known Wayland display geometry"))?.display;
    let image = crate::native::wlr_screencopy::capture_output(Some(&display.id), Some(display.frame))?;
    let scale_factor = capture_scale_factor(&image, display.frame, display.scale_factor);
    let capture = Capture {
      origin: Some(auv_driver_common::Position::in_screen(auv_driver_common::ScreenPoint::from(display.frame.origin))),
      image,
      bounds: display.frame,
      scale_factor,
      backend: WLR_SCREENCOPY_BACKEND.to_string(),
      fallback_reason: None,
    };
    return Ok(DisplayCapture { display, capture });
  }
  match capture_monitor_frame_for_session(state, target_bounds) {
    Ok(frame) => {
      let display = target.map(|target| target.display).unwrap_or_else(|| display_from_screencast_frame(&frame));
      let scale_factor = capture_scale_factor(&frame.image, display.frame, display.scale_factor);
      let capture = Capture {
        origin: Some(auv_driver_common::Position::in_screen(auv_driver_common::ScreenPoint::from(display.frame.origin))),
        image: frame.image,
        bounds: display.frame,
        scale_factor,
        backend: PORTAL_SCREENCAST_BACKEND.to_string(),
        fallback_reason: None,
      };
      Ok(DisplayCapture { display, capture })
    }
    Err(error) => {
      let captured = capture_fallback(PORTAL_SCREENCAST_BACKEND, &error, || match target.as_ref() {
        Some(target) => capture_area(target.display.frame, target),
        None => Err(backend("Screenshot fallback requires known display geometry")),
      })?;
      capture_display_from_captured(target, with_primary_capture_failure(captured, PORTAL_SCREENCAST_BACKEND, &error.to_string()))
    }
  }
}

/// Opens a resident capture stream of `display`: every new frame of the
/// ScreenCast node of the portal monitor that contains the display's bounds is
/// pushed to `sink`. The node is shared with one-shot display captures.
#[cfg(target_os = "linux")]
pub fn open_display_stream(
  state: &Arc<Mutex<LinuxDriverSessionState>>,
  display: &Display,
  config: auv_driver_common::StreamConfig,
  sink: Arc<dyn auv_driver_common::FrameSink>,
) -> DriverResult<Box<dyn auv_driver_common::CaptureStream>> {
  let size = display.frame.size;
  let target_bounds = (size.width > 0.0 && size.height > 0.0).then_some(display.frame);
  // TODO(linux-capture-session-lock): as for one-shot captures, the session
  // mutex stays held while the portal remote opens and the node connects.
  let mut state = state.lock().expect("linux driver session state poisoned");
  if state.screencast_session.is_none() {
    let restore_tokens = state.restore_tokens.clone();
    state.screencast_session = Some(ScreenCastSession::open_monitor(restore_tokens.as_ref(), state.portal_app_id.as_ref())?);
  }
  state.screencast_session.as_mut().expect("screencast session was just initialized").open_monitor_stream(target_bounds, config, sink)
}

#[cfg(not(target_os = "linux"))]
pub fn open_display_stream(
  _state: &std::sync::Arc<std::sync::Mutex<crate::driver::LinuxDriverSessionState>>,
  _display: &auv_driver_common::display::Display,
  _config: auv_driver_common::StreamConfig,
  _sink: std::sync::Arc<dyn auv_driver_common::FrameSink>,
) -> DriverResult<Box<dyn auv_driver_common::CaptureStream>> {
  Err(auv_driver_common::error::DriverError::unsupported("display capture stream"))
}

#[cfg(target_os = "linux")]
fn capture_display_from_captured(target: Option<display::DisplayTarget>, captured: CapturedImage) -> DriverResult<DisplayCapture> {
  // NOTICE: Unbound images and non-native Screenshot pixel layouts cannot prove
  // this display mapping. Accept them only after an owner-approved mapping contract.
  let display = target.ok_or_else(|| backend("Screenshot fallback requires known display geometry"))?.display;
  // Screenshot responses contain only a URI, without the selected area's
  // origin or size. Reject partial images before assigning screen coordinates.
  // https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.Screenshot.html
  if !display.scale_factor.is_finite() || display.scale_factor <= 0.0 {
    return Err(backend("Screenshot fallback requires a positive finite display scale"));
  }
  let width = scaled_positive_capture_dimension("source width", display.frame.size.width, display.scale_factor)?;
  let height = scaled_positive_capture_dimension("source height", display.frame.size.height, display.scale_factor)?;
  if captured.image.dimensions() != (width, height) {
    return Err(backend(format!(
      "Screenshot fallback returned {}x{} pixels, but display {:?} requires {width}x{height}. The screenshot has no proven screen coordinates",
      captured.image.width(),
      captured.image.height(),
      display.id
    )));
  }
  let scale_factor = capture_scale_factor(&captured.image, display.frame, display.scale_factor);
  let capture = Capture {
    origin: Some(auv_driver_common::Position::in_screen(auv_driver_common::ScreenPoint::from(display.frame.origin))),
    image: captured.image,
    bounds: display.frame,
    scale_factor,
    backend: captured.backend,
    fallback_reason: captured.fallback_reason,
  };
  Ok(DisplayCapture { display, capture })
}

#[cfg(not(target_os = "linux"))]
pub fn capture_display(
  _state: &std::sync::Arc<std::sync::Mutex<crate::driver::LinuxDriverSessionState>>,
  _selector: Option<&str>,
) -> DriverResult<DisplayCapture> {
  Err(auv_driver_common::error::DriverError::unsupported("display.capture"))
}

#[cfg(target_os = "linux")]
pub fn capture_region(state: &Arc<Mutex<LinuxDriverSessionState>>, selector: Option<&str>, region: Rect) -> DriverResult<RegionCapture> {
  let targets = list_targets()?;
  let target = resolve_for_region(&targets, selector, region)?;
  let captured = if capture_backend(state) == crate::CaptureBackend::WaylandScreencopy {
    let full = crate::native::wlr_screencopy::capture_output(Some(&target.display.id), Some(target.display.frame))?;
    CapturedImage {
      image: crop_portal_screenshot_to_region(full, target.display.frame, region)?,
      backend: format!("{WLR_SCREENCOPY_BACKEND}.crop"),
      fallback_reason: Some("region pixels were cropped from wlr-screencopy using Wayland xdg-output logical bounds".to_string()),
    }
  } else {
    match capture_monitor_frame_for_session(state, Some(target.display.frame)) {
      Ok(frame) => CapturedImage {
        image: crop_portal_screenshot_to_region(frame.image, target.display.frame, region)?,
        backend: format!("{PORTAL_SCREENCAST_BACKEND}.crop"),
        fallback_reason: Some("region pixels were cropped from PipeWire screencast using Wayland xdg-output logical bounds".to_string()),
      },
      Err(error) => with_primary_capture_failure(
        capture_fallback(PORTAL_SCREENCAST_BACKEND, &error, || capture_area(region, &target))?,
        PORTAL_SCREENCAST_BACKEND,
        &error.to_string(),
      ),
    }
  };
  let scale_factor = capture_scale_factor(&captured.image, region, target.display.scale_factor);
  let capture = Capture {
    origin: Some(auv_driver_common::Position::in_screen(auv_driver_common::ScreenPoint::from(region.origin))),
    image: captured.image,
    bounds: region,
    scale_factor,
    backend: captured.backend,
    fallback_reason: captured.fallback_reason,
  };
  Ok(RegionCapture {
    display: target.display,
    capture,
  })
}

#[cfg(not(target_os = "linux"))]
pub fn capture_region(
  _state: &std::sync::Arc<std::sync::Mutex<crate::driver::LinuxDriverSessionState>>,
  _selector: Option<&str>,
  _region: Rect,
) -> DriverResult<RegionCapture> {
  Err(auv_driver_common::error::DriverError::unsupported("display.capture_region"))
}

struct CapturedImage {
  image: image::RgbaImage,
  backend: String,
  fallback_reason: Option<String>,
}

#[cfg(any(target_os = "linux", test))]
fn capture_fallback<T>(
  primary_backend: &str,
  primary_error: &auv_driver_common::error::DriverError,
  fallback: impl FnOnce() -> DriverResult<T>,
) -> DriverResult<T> {
  fallback()
    .map_err(|fallback_error| backend(format!("{primary_backend} failed: {primary_error}; fallback capture also failed: {fallback_error}")))
}

#[cfg(target_os = "linux")]
fn capture_backend(state: &Arc<Mutex<LinuxDriverSessionState>>) -> crate::CaptureBackend {
  state.lock().expect("linux driver session state poisoned").capture_backend
}

#[cfg(target_os = "linux")]
fn capture_monitor_frame_for_session(
  state: &Arc<Mutex<LinuxDriverSessionState>>,
  target_bounds: Option<Rect>,
) -> DriverResult<ScreenCastFrame> {
  // TODO(linux-capture-session-lock): the outer session mutex remains held
  // during the bounded frame wait because ScreenCastSession is currently
  // stored directly in this shared state. Move capture ownership behind its
  // own synchronization only when a concurrent driver-session slice defines
  // how capture, input, and session invalidation coordinate.
  let mut state = state.lock().expect("linux driver session state poisoned");
  if state.screencast_session.is_none() {
    let restore_tokens = state.restore_tokens.clone();
    state.screencast_session = Some(ScreenCastSession::open_monitor(restore_tokens.as_ref(), state.portal_app_id.as_ref())?);
  }
  state.screencast_session.as_mut().expect("screencast session was just initialized").capture_monitor_frame(target_bounds)
}

#[cfg(target_os = "linux")]
fn capture_area(region: Rect, target: &display::DisplayTarget) -> DriverResult<CapturedImage> {
  let targets = list_targets()?;
  let source = screenshot_source(&targets, target)?;
  let image = portal_screenshot()?;
  // Consent can outlast an output change. Do not bind the image to stale bounds.
  screenshot_source(&list_targets()?, source)?;
  let full = capture_display_from_captured(
    Some(source.clone()),
    CapturedImage {
      image,
      backend: PORTAL_CAPTURE_BACKEND.to_string(),
      fallback_reason: None,
    },
  )?;
  Ok(CapturedImage {
    image: crop_portal_screenshot_to_region(full.capture.image, source.display.frame, region)?,
    backend: format!("{PORTAL_CAPTURE_BACKEND}.crop"),
    fallback_reason: Some("region pixels were cropped from a dimension-validated single-display portal screenshot".to_string()),
  })
}

#[cfg(target_os = "linux")]
fn screenshot_source<'a>(
  targets: &'a [display::DisplayTarget],
  target: &display::DisplayTarget,
) -> DriverResult<&'a display::DisplayTarget> {
  // TODO(linux-screenshot-desktop-layout): multi-output Screenshot cropping is
  // deferred because the URI has no composite layout or per-output pixel map.
  // Re-open this fallback only with an owner-approved desktop mapping contract.
  let [source] = targets else {
    return Err(backend(format!("Screenshot fallback requires exactly one known display, found {}", targets.len())));
  };
  if source.display.id != target.display.id
    || source.display.frame != target.display.frame
    || source.display.scale_factor != target.display.scale_factor
  {
    return Err(backend("display geometry changed during Screenshot fallback"));
  }
  Ok(source)
}

#[cfg(target_os = "linux")]
fn display_from_screencast_frame(frame: &ScreenCastFrame) -> Display {
  let bounds =
    frame.stream.logical_rect().unwrap_or_else(|| Rect::new(0.0, 0.0, f64::from(frame.image.width()), f64::from(frame.image.height())));
  Display {
    id: frame.stream.mapping_id.clone().unwrap_or_else(|| format!("pipewire-stream-{}", frame.stream.id)),
    name: frame.stream.mapping_id.clone(),
    frame: bounds,
    coordinate_space: CoordinateSpace::Screen,
    scale_factor: capture_scale_factor(&frame.image, bounds, 1.0),
    is_primary: true,
    is_builtin: None,
  }
}

#[cfg(target_os = "linux")]
fn with_primary_capture_failure(mut captured: CapturedImage, primary_backend: &str, primary_error: &str) -> CapturedImage {
  let fallback = captured.fallback_reason.take().unwrap_or_else(|| format!("used {PORTAL_CAPTURE_BACKEND} fallback"));
  captured.fallback_reason = Some(format!("{primary_backend} failed ({primary_error}); {fallback}"));
  captured
}

#[cfg(any(target_os = "linux", test))]
fn crop_portal_screenshot_to_region(image: image::RgbaImage, source_bounds: Rect, region: Rect) -> DriverResult<image::RgbaImage> {
  if source_bounds.size.width <= 0.0 || source_bounds.size.height <= 0.0 {
    return Err(invalid_input("source bounds must be positive"));
  }
  let scale_x = f64::from(image.width()) / source_bounds.size.width;
  let scale_y = f64::from(image.height()) / source_bounds.size.height;
  let x = scaled_capture_dimension("x", region.origin.x - source_bounds.origin.x, scale_x)?;
  let y = scaled_capture_dimension("y", region.origin.y - source_bounds.origin.y, scale_y)?;
  let width = scaled_positive_capture_dimension("width", region.size.width, scale_x)?;
  let height = scaled_positive_capture_dimension("height", region.size.height, scale_y)?;
  if x + width > image.width() || y + height > image.height() {
    return Err(invalid_input(format!("region {:?} exceeds portal screenshot bounds {}x{}", region, image.width(), image.height())));
  }
  Ok(image::imageops::crop_imm(&image, x, y, width, height).to_image())
}

#[cfg(target_os = "linux")]
fn capture_scale_factor(image: &image::RgbaImage, bounds: Rect, default: f64) -> f64 {
  if bounds.size.width <= 0.0 {
    return default;
  }
  f64::from(image.width()) / bounds.size.width
}

#[cfg(any(target_os = "linux", test))]
fn scaled_capture_dimension(name: &str, value: f64, scale: f64) -> DriverResult<u32> {
  let value = (value * scale).round();
  if !(0.0..=f64::from(u32::MAX)).contains(&value) {
    return Err(invalid_input(format!("region {name} must be within u32 capture bounds")));
  }
  Ok(value as u32)
}

#[cfg(any(target_os = "linux", test))]
fn scaled_positive_capture_dimension(name: &str, value: f64, scale: f64) -> DriverResult<u32> {
  let value = scaled_capture_dimension(name, value, scale)?;
  if value == 0 {
    return Err(invalid_input(format!("region {name} must be positive")));
  }
  Ok(value)
}

#[cfg(target_os = "linux")]
fn portal_screenshot() -> DriverResult<image::RgbaImage> {
  use crate::native::portal::run_with_consent;
  use ashpd::desktop::screenshot::{AvailableTargets, ScreenshotOptions, ScreenshotProxy};

  // NOTICE: this legacy Screenshot fallback can still request user consent;
  // it does not consume the persistent ScreenCast grant. See
  // `docs/ai/references/driver/2026-09-12-linux-portal-authorization-and-runner-reuse.md`.
  // NOTICE(linux-portal-screenshot): GNOME Wayland does not expose a stable
  // non-portal screenshot API for ordinary clients. The compositor/user owns
  // screenshot consent; persistent capture uses ScreenCast/PipeWire above.
  // Disable area/window customization: its result has no coordinate metadata.
  // Version 3 also exposes an explicit Screen target. Version 2 remains bounded
  // by the single-output and exact pixel-dimension checks in `capture_area`.
  let response = run_with_consent("take portal screenshot", async {
    let proxy = ScreenshotProxy::new().await?;
    let mut options = ScreenshotOptions::default().set_interactive(false).set_modal(true);
    if proxy.version() >= 3 {
      options = options.set_target(AvailableTargets::Screen);
    }
    proxy.screenshot(None, options).await?.response()
  })?;
  let path = url::Url::parse(response.uri().as_str())
    .map_err(|error| backend(format!("invalid screenshot URI: {error}")))?
    .to_file_path()
    .map_err(|_| backend("portal screenshot URI is not a local file"))?;
  let image = image::open(&path).map_err(|error| backend(format!("failed to open portal screenshot {path:?}: {error}")))?.to_rgba8();
  let _ = std::fs::remove_file(path);
  Ok(image)
}

#[cfg(test)]
#[path = "capture_test.rs"]
mod tests;
