//! First-party local Driver Runner served on a daemon-inherited stream.

use auv::protocol::position::encode as position_to_proto;
use auv_api_proto::auv::api::driver::macos::v1 as macos_proto;
use auv_api_proto::auv::api::driver::macos::v1::media_service_server::{MediaService, MediaServiceServer};
use auv_api_proto::auv::api::driver::macos::v1::permission_service_server::{PermissionService, PermissionServiceServer};
use auv_api_proto::auv::api::driver::v1 as proto;
use auv_api_proto::auv::api::driver::v1::accessibility_service_server::{AccessibilityService, AccessibilityServiceServer};
use auv_api_proto::auv::api::driver::v1::application_service_server::{ApplicationService, ApplicationServiceServer};
use auv_api_proto::auv::api::driver::v1::capture_service_server::{CaptureService, CaptureServiceServer};
use auv_api_proto::auv::api::driver::v1::capture_stream_service_server::CaptureStreamServiceServer;
use auv_api_proto::auv::api::driver::v1::display_service_server::{DisplayService, DisplayServiceServer};
use auv_api_proto::auv::api::driver::v1::frame_buffer_service_server::FrameBufferServiceServer;
use auv_api_proto::auv::api::driver::v1::input_service_server::{InputService, InputServiceServer};
#[cfg(any(target_os = "macos", target_os = "windows"))]
use auv_api_proto::auv::api::driver::v1::overlay_service_server::{OverlayService, OverlayServiceServer};
use auv_api_proto::auv::api::driver::v1::text_service_server::{TextService, TextServiceServer};
use auv_api_proto::auv::api::driver::v1::window_service_server::{WindowService, WindowServiceServer};
use std::pin::Pin;

use futures_core::Stream;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Request, Response, Status};

use super::capture_store::{CaptureStore, CaptureStoreOptions, ImageKey, RecognitionKey, RegionKey};
use super::capture_stream::StreamAnswer;

use auv_driver::{Driver as _, WindowInput as _};

struct LocalDisplayService {
  session: auv_driver::LocalDriverSession,
  captures: CaptureStore,
  streams: super::capture_stream_service::Service,
}

struct LocalWindowService {
  session: auv_driver::LocalDriverSession,
  captures: CaptureStore,
  streams: super::capture_stream_service::Service,
}

struct LocalCaptureService {
  captures: CaptureStore,
}

struct LocalTextService {
  session: auv_driver::LocalDriverSession,
  captures: CaptureStore,
}

struct LocalInputService {
  session: auv_driver::LocalDriverSession,
}

impl Drop for LocalInputService {
  fn drop(&mut self) {
    // NOTICE: key_down transfers the guard with into_id(), so returning from an
    // RPC must not release the keys. This service triggers cleanup on teardown,
    // assuming one input service owns the process-wide cross-call hold.
    // The static controller is never dropped; its Drop cannot do exit cleanup.
    // Errors cannot be returned from Drop. Timeout cleanup can still attempt
    // release if this fails, but only while the process remains alive.
    // TODO: On the next Runner shutdown lifecycle change, move this call beside
    // mouse shutdown in serve_inherited() to report errors; this comment-only
    // clarification leaves that lifecycle change for a separate slice.
    let _ = auv_driver::keyboard_hold_controller().shutdown();
  }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
struct LocalOverlayService {
  session: auv_driver::LocalDriverSession,
  #[cfg(target_os = "macos")]
  owner_thread: std::thread::ThreadId,
}

#[cfg(target_os = "macos")]
impl LocalOverlayService {
  fn ensure_owner_thread(&self) -> Result<(), Status> {
    ensure_overlay_owner_thread(self.owner_thread)
  }
}

#[cfg(target_os = "macos")]
fn ensure_overlay_owner_thread(owner_thread: std::thread::ThreadId) -> Result<(), Status> {
  if std::thread::current().id() != owner_thread {
    return Err(Status::failed_precondition("OverlayService must execute on the local-driver process main thread"));
  }
  Ok(())
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
#[tonic::async_trait]
impl OverlayService for LocalOverlayService {
  /// Triggering workflow: OverlayService.ShowOverlay -> validated layers/options
  /// -> the local session's overlay renderer.
  async fn show_overlay(&self, request: Request<proto::ShowOverlayRequest>) -> Result<Response<proto::ShowOverlayResponse>, Status> {
    #[cfg(target_os = "macos")]
    self.ensure_owner_thread()?;
    let request = request.into_inner();
    let overlay = overlay_from_proto(request.overlay.ok_or_else(|| Status::invalid_argument("overlay is required"))?)?;
    if overlay.layers().is_empty() {
      return Err(Status::invalid_argument("overlay.layers must not be empty"));
    }
    let options = overlay_options_from_proto(request.options)?;
    #[cfg(target_os = "macos")]
    self.session.overlay().show(&overlay, options).map_err(driver_status)?;
    #[cfg(target_os = "windows")]
    {
      // NOTICE: Win32 AutoAfter sleeps inside the overlay renderer. Keep its
      // lifetime off Tokio workers; AppKit's owner-thread rule is macOS-only.
      let session = self.session.clone();
      tokio::task::spawn_blocking(move || session.overlay().show(&overlay, options))
        .await
        .map_err(|error| Status::internal(format!("overlay show task failed: {error}")))?
        .map_err(driver_status)?;
    }
    Ok(Response::new(proto::ShowOverlayResponse {}))
  }

  /// Triggering workflow: OverlayService.RemoveOverlay -> the local session's
  /// overlay removal API, which hides all AUV-owned layers.
  async fn remove_overlay(&self, _request: Request<proto::RemoveOverlayRequest>) -> Result<Response<proto::RemoveOverlayResponse>, Status> {
    #[cfg(target_os = "macos")]
    self.ensure_owner_thread()?;
    // TODO(overlay-handles): RemoveOverlay currently matches the owner API and
    // removes all AUV-owned layers. Per-scene handles/replace semantics remain
    // deferred until the owner exposes stable presentation identity.
    #[cfg(target_os = "macos")]
    self.session.overlay().remove().map_err(driver_status)?;
    #[cfg(target_os = "windows")]
    {
      let session = self.session.clone();
      tokio::task::spawn_blocking(move || session.overlay().remove())
        .await
        .map_err(|error| Status::internal(format!("overlay remove task failed: {error}")))?
        .map_err(driver_status)?;
    }
    Ok(Response::new(proto::RemoveOverlayResponse {}))
  }
}

fn overlay_from_proto(value: proto::Overlay) -> Result<auv_driver::overlay::Overlay, Status> {
  use auv_driver::overlay::layers::{Cursor, CursorImage, Outline, Status as OverlayStatus};
  use proto::overlay_layer::Layer;
  let mut overlay = auv_driver::overlay::Overlay::new();
  for layer in value.layers {
    overlay = match layer.layer.ok_or_else(|| Status::invalid_argument("overlay layer is required"))? {
      Layer::Cursor(value) => {
        let point = screen_point_from_proto(value.point.ok_or_else(|| Status::invalid_argument("cursor.point is required"))?)?;
        let mut cursor = Cursor::new(point).with_style(value.style.map(cursor_style_from_proto).transpose()?.unwrap_or_default());
        if let Some(label) = value.label {
          cursor = cursor.with_label(label);
        }
        if value.label_visible {
          cursor = cursor.with_label_visible();
        }
        if let Some(image) = value.image.and_then(|image| image.image) {
          cursor = cursor.with_image(match image {
            proto::cursor_image::Image::BuiltIn(value) => CursorImage::built_in(match proto::BuiltInCursor::try_from(value) {
              Ok(proto::BuiltInCursor::Auv) => auv_driver::overlay::layers::BuiltInCursor::Auv,
              Ok(proto::BuiltInCursor::AuvClick) => auv_driver::overlay::layers::BuiltInCursor::AuvClick,
              Ok(proto::BuiltInCursor::You) => auv_driver::overlay::layers::BuiltInCursor::You,
              _ => return Err(Status::invalid_argument("cursor.image.built_in is unknown")),
            }),
            proto::cursor_image::Image::Svg(source) if source.len() <= 256 * 1024 => CursorImage::svg(source),
            proto::cursor_image::Image::Svg(_) => return Err(Status::invalid_argument("cursor SVG exceeds 256 KiB")),
          });
        }
        overlay.with_layer(cursor)
      }
      Layer::Outline(value) => {
        let rect = screen_rect_from_proto(value.rect.ok_or_else(|| Status::invalid_argument("outline.rect is required"))?)?;
        let mut outline = Outline::new(rect).with_style(value.style.map(outline_style_from_proto).transpose()?.unwrap_or_default());
        if let Some(label) = value.label {
          outline = outline.with_label(label);
        }
        if value.label_visible {
          outline = outline.with_label_visible();
        }
        overlay.with_layer(outline)
      }
      Layer::Status(value) => {
        if value.text.is_empty() {
          return Err(Status::invalid_argument("status.text is required"));
        }
        let point = screen_point_from_proto(value.point.ok_or_else(|| Status::invalid_argument("status.point is required"))?)?;
        overlay.with_layer(
          OverlayStatus::new(point, value.text).with_style(value.style.map(status_style_from_proto).transpose()?.unwrap_or_default()),
        )
      }
    };
  }
  Ok(overlay)
}

fn overlay_options_from_proto(value: Option<proto::ShowOptions>) -> Result<auv_driver::overlay::ShowOptions, Status> {
  use proto::lifecycle_options::Removal;
  let defaults = auv_driver::overlay::ShowOptions::new();
  let Some(value) = value else {
    return Ok(defaults);
  };
  let duration = if let Some(motion) = value.motion {
    if let Some(easing) = motion.easing
      && !matches!(proto::Easing::try_from(easing), Ok(proto::Easing::EaseInOutExpo))
    {
      return Err(Status::invalid_argument("options.motion.easing is unknown"));
    }
    duration_from_proto(motion.duration, defaults.motion().duration(), "options.motion.duration")?
  } else {
    defaults.motion().duration()
  };
  let lifecycle = match value.lifecycle.and_then(|value| value.removal) {
    None => defaults.lifecycle(),
    Some(Removal::Manual(_)) => auv_driver::overlay::LifecycleOptions::manual(),
    Some(Removal::AutoAfter(value)) => auv_driver::overlay::LifecycleOptions::new().with_auto_removal_after(duration_from_proto(
      Some(value),
      std::time::Duration::ZERO,
      "options.lifecycle.auto_after",
    )?),
  };
  Ok(
    auv_driver::overlay::ShowOptions::new()
      .with_motion_ease(duration, auv_driver::overlay::Easing::EaseInOutExpo)
      .with_lifecycle_options(lifecycle),
  )
}

fn overlay_color(value: Option<proto::Color>, field: &str) -> Result<auv_driver::overlay::style::Color, Status> {
  let value = value.ok_or_else(|| Status::invalid_argument(format!("{field} is required")))?;
  let channels = [value.red, value.green, value.blue, value.alpha];
  if channels.iter().any(|value| !value.is_finite() || !(0.0..=1.0).contains(value)) {
    return Err(Status::invalid_argument(format!("{field} channels must be finite and in [0, 1]")));
  }
  Ok(auv_driver::overlay::style::Color::rgba(value.red, value.green, value.blue, value.alpha))
}

fn overlay_insets(value: Option<proto::Insets>, field: &str) -> Result<auv_driver::overlay::style::Insets, Status> {
  let value = value.ok_or_else(|| Status::invalid_argument(format!("{field} is required")))?;
  let values = [value.top, value.right, value.bottom, value.left];
  if values.iter().any(|value| !value.is_finite() || *value < 0.0) {
    return Err(Status::invalid_argument(format!("{field} must be finite and non-negative")));
  }
  Ok(auv_driver::overlay::style::Insets {
    top: value.top,
    right: value.right,
    bottom: value.bottom,
    left: value.left,
  })
}

fn finite_non_negative(value: f64, field: &str) -> Result<f64, Status> {
  if !value.is_finite() || value < 0.0 {
    return Err(Status::invalid_argument(format!("{field} must be finite and non-negative")));
  }
  Ok(value)
}

fn outline_style_from_proto(value: proto::OutlineStyle) -> Result<auv_driver::overlay::style::OutlineStyle, Status> {
  let stroke = value.stroke.ok_or_else(|| Status::invalid_argument("outline.style.stroke is required"))?;
  Ok(auv_driver::overlay::style::OutlineStyle {
    stroke: auv_driver::overlay::style::Stroke::new(
      overlay_color(stroke.color, "outline.style.stroke.color")?,
      finite_non_negative(stroke.width, "outline.style.stroke.width")?,
    ),
    padding: overlay_insets(value.padding, "outline.style.padding")?,
    corner_radius: finite_non_negative(value.corner_radius, "outline.style.corner_radius")?,
  })
}

fn cursor_style_from_proto(value: proto::CursorStyle) -> Result<auv_driver::overlay::style::CursorStyle, Status> {
  Ok(auv_driver::overlay::style::CursorStyle {
    label_foreground: overlay_color(value.label_foreground, "cursor.style.label_foreground")?,
    label_background: overlay_color(value.label_background, "cursor.style.label_background")?,
    label_padding: overlay_insets(value.label_padding, "cursor.style.label_padding")?,
    label_corner_radius: finite_non_negative(value.label_corner_radius, "cursor.style.label_corner_radius")?,
    sprite_size: finite_non_negative(value.sprite_size, "cursor.style.sprite_size")?,
    label_gap: finite_non_negative(value.label_gap, "cursor.style.label_gap")?,
    shadow: value
      .shadow
      .map(|value| {
        let shadow = auv_driver::overlay::style::Shadow {
          color: overlay_color(value.color, "cursor.style.shadow.color")?,
          blur_radius: value.blur_radius,
          offset_x: value.offset_x,
          offset_y: value.offset_y,
        };
        shadow.validate().map_err(Status::invalid_argument)?;
        Ok::<_, Status>(shadow)
      })
      .transpose()?,
    // NOTICE: the wire has no accent yet; only in-process live overlays tint cursors.
    // See TODO(overlay-motion-event-wire).
    accent: None,
  })
}

fn status_style_from_proto(value: proto::StatusStyle) -> Result<auv_driver::overlay::style::StatusStyle, Status> {
  Ok(auv_driver::overlay::style::StatusStyle {
    foreground: overlay_color(value.foreground, "status.style.foreground")?,
    background: overlay_color(value.background, "status.style.background")?,
    padding: overlay_insets(value.padding, "status.style.padding")?,
    corner_radius: finite_non_negative(value.corner_radius, "status.style.corner_radius")?,
  })
}

struct LocalPermissionService {
  session: auv_driver::LocalDriverSession,
}

struct LocalApplicationService {
  session: auv_driver::LocalDriverSession,
}

struct LocalAccessibilityService {
  session: auv_driver::LocalDriverSession,
}

#[tonic::async_trait]
impl AccessibilityService for LocalAccessibilityService {
  async fn focus_text(&self, request: Request<proto::FocusTextRequest>) -> Result<Response<proto::FocusTextResponse>, Status> {
    let options = focus_text_options_from_proto(request.into_inner()).map_err(|status| {
      auv_api_proto::input_action_failure::status(
        &status,
        proto::InputActionFailure {
          progress: Some(proto::input_action_failure::Progress::NotDelivered(())),
        },
      )
    })?;
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
      #[cfg(target_os = "windows")]
      let result = {
        let session = self.session.clone();
        // UIA remains on one COM-initialized worker. Its input reservation
        // outlives a dropped RPC until the native call returns.
        run_input_blocking(move || session.accessibility().focus_text(options)).await?
      };
      // NOTICE: macOS retains its existing native thread contract. Moving
      // that backend requires a separately validated execution boundary.
      #[cfg(target_os = "macos")]
      let result = self.session.accessibility().focus_text(options).map_err(driver_status)?;
      Ok(Response::new(proto::FocusTextResponse {
        result: Some(ax_focus_result_to_proto(result)?),
      }))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
      let _ = (&self.session, options);
      Err(Status::unimplemented("AccessibilityService has no backend on this local Driver platform"))
    }
  }
}

fn focus_text_options_from_proto(request: proto::FocusTextRequest) -> Result<auv_driver::FocusTextOptions, Status> {
  use proto::focus_text_request::Selector;

  let selector = match request.selector {
    Some(Selector::Query(query)) if !query.trim().is_empty() => auv_driver::AxTextSelector::Query(query),
    Some(Selector::Path(path)) if !path.trim().is_empty() => auv_driver::AxTextSelector::Path(path),
    Some(Selector::Query(_)) => return Err(Status::invalid_argument("query must be non-empty")),
    Some(Selector::Path(_)) => return Err(Status::invalid_argument("path must be non-empty")),
    None => return Err(Status::invalid_argument("selector is required")),
  };
  let options = auv_driver::FocusTextOptions {
    app: request.application,
    selector,
    expected_role: request.expected_role,
  };
  options.validate().map_err(driver_status)?;
  Ok(options)
}

fn ax_focus_result_to_proto(result: auv_driver::AxFocusResult) -> Result<proto::AxFocusResult, Status> {
  Ok(proto::AxFocusResult {
    app: result.app,
    pid: result.pid,
    path: result.path,
    role: result.role,
    title: result.title,
    value: result.value,
    query: result.query,
    action: Some(input_action_to_proto(result.input_action_result)?),
  })
}

#[tonic::async_trait]
impl ApplicationService for LocalApplicationService {
  async fn activate_application(
    &self,
    request: Request<proto::ActivateApplicationRequest>,
  ) -> Result<Response<proto::ActivateApplicationResponse>, Status> {
    let request = request.into_inner();
    let application_id = requested_application_id(&request.application_id)?;
    let settle = duration_from_proto(request.settle, std::time::Duration::from_millis(150), "settle")?;
    // Platforms without activation (Linux today) return a typed Unsupported
    // error, which `driver_status` maps to UNIMPLEMENTED.
    let result = self.session.applications().activate(application_id, settle).map_err(driver_status)?;
    Ok(Response::new(auv::protocol::application::encode(result)))
  }
}

fn requested_application_id(application_id: &str) -> Result<&str, Status> {
  let application_id = application_id.trim();
  if application_id.is_empty() {
    return Err(Status::invalid_argument("application_id is required"));
  }
  Ok(application_id)
}

#[derive(Default)]
struct LocalMediaService;

#[tonic::async_trait]
impl MediaService for LocalMediaService {
  async fn get_now_playing(
    &self,
    _request: Request<macos_proto::GetNowPlayingRequest>,
  ) -> Result<Response<macos_proto::GetNowPlayingResponse>, Status> {
    let state = read_now_playing()?;
    Ok(Response::new(macos_proto::GetNowPlayingResponse {
      state: Some(now_playing_to_proto(state)?),
    }))
  }

  async fn play_media(&self, _request: Request<macos_proto::PlayMediaRequest>) -> Result<Response<macos_proto::PlayMediaResponse>, Status> {
    Ok(Response::new(macos_proto::PlayMediaResponse {
      outcome: Some(media_control_outcome_to_proto(control_media(auv_driver::media::MediaCommand::Play)?)?),
    }))
  }

  async fn pause_media(
    &self,
    _request: Request<macos_proto::PauseMediaRequest>,
  ) -> Result<Response<macos_proto::PauseMediaResponse>, Status> {
    Ok(Response::new(macos_proto::PauseMediaResponse {
      outcome: Some(media_control_outcome_to_proto(control_media(auv_driver::media::MediaCommand::Pause)?)?),
    }))
  }

  async fn toggle_media_playback(
    &self,
    _request: Request<macos_proto::ToggleMediaPlaybackRequest>,
  ) -> Result<Response<macos_proto::ToggleMediaPlaybackResponse>, Status> {
    Ok(Response::new(macos_proto::ToggleMediaPlaybackResponse {
      outcome: Some(media_control_outcome_to_proto(control_media(auv_driver::media::MediaCommand::TogglePlayPause)?)?),
    }))
  }

  async fn skip_to_next_track(
    &self,
    _request: Request<macos_proto::SkipToNextTrackRequest>,
  ) -> Result<Response<macos_proto::SkipToNextTrackResponse>, Status> {
    Ok(Response::new(macos_proto::SkipToNextTrackResponse {
      outcome: Some(media_control_outcome_to_proto(control_media(auv_driver::media::MediaCommand::NextTrack)?)?),
    }))
  }

  async fn skip_to_previous_track(
    &self,
    _request: Request<macos_proto::SkipToPreviousTrackRequest>,
  ) -> Result<Response<macos_proto::SkipToPreviousTrackResponse>, Status> {
    Ok(Response::new(macos_proto::SkipToPreviousTrackResponse {
      outcome: Some(media_control_outcome_to_proto(control_media(auv_driver::media::MediaCommand::PreviousTrack)?)?),
    }))
  }
}

fn read_now_playing() -> Result<auv_driver::media::NowPlayingState, Status> {
  #[cfg(target_os = "macos")]
  {
    auv_media_macos::now_playing().map_err(media_status)
  }
  #[cfg(target_os = "windows")]
  {
    auv_driver_windows::media::now_playing().map_err(windows_media_status)
  }
  #[cfg(not(any(target_os = "macos", target_os = "windows")))]
  {
    Err(Status::unimplemented("MediaService is unsupported on this platform"))
  }
}

fn control_media(command: auv_driver::media::MediaCommand) -> Result<auv_driver::media::MediaControlOutcome, Status> {
  #[cfg(target_os = "macos")]
  {
    auv_media_macos::control(command).map_err(media_control_status)
  }
  #[cfg(target_os = "windows")]
  {
    auv_driver_windows::media::control(command).map_err(windows_media_control_status)
  }
  #[cfg(not(any(target_os = "macos", target_os = "windows")))]
  {
    let _ = command;
    Err(Status::unimplemented("MediaService is unsupported on this platform"))
  }
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn media_status(error: auv_media_macos::MediaError) -> Status {
  match error {
    auv_media_macos::MediaError::Unsupported => Status::unimplemented(error.to_string()),
    auv_media_macos::MediaError::Native { .. } => Status::unavailable(error.to_string()),
  }
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn media_control_status(error: auv_media_macos::MediaError) -> Status {
  match error {
    auv_media_macos::MediaError::Unsupported => Status::unimplemented(error.to_string()),
    auv_media_macos::MediaError::Native { .. } => {
      Status::unknown(format!("media command outcome is uncertain; do not retry automatically: {error}"))
    }
  }
}

#[cfg(target_os = "windows")]
fn windows_media_status(error: auv_driver::DriverError) -> Status {
  driver_status(error)
}

#[cfg(target_os = "windows")]
fn windows_media_control_status(error: auv_driver::DriverError) -> Status {
  match error {
    auv_driver::DriverError::Unsupported { .. } => Status::unimplemented(error.to_string()),
    auv_driver::DriverError::NotFound { .. } => Status::not_found(error.to_string()),
    _ => Status::unknown(format!("media command outcome is uncertain; do not retry automatically: {error}")),
  }
}

fn media_control_outcome_to_proto(outcome: auv_driver::media::MediaControlOutcome) -> Result<macos_proto::MediaControlOutcome, Status> {
  Ok(macos_proto::MediaControlOutcome {
    before: Some(now_playing_output_to_proto(outcome.before)?),
    after: Some(now_playing_output_to_proto(outcome.after)?),
    verified: outcome.verified,
  })
}

fn now_playing_output_to_proto(state: auv_driver::media::NowPlayingOutput) -> Result<macos_proto::NowPlayingState, Status> {
  now_playing_to_proto(auv_driver::media::NowPlayingState {
    present: state.present,
    is_playing: state.is_playing,
    source_bundle_id: state.source_bundle_id,
    title: state.title,
    artist: state.artist,
    album: state.album,
    duration_seconds: state.duration_seconds,
    elapsed_seconds: state.elapsed_seconds,
    playback_rate: state.playback_rate,
    content_item_id: state.content_item_id,
    supports_like: state.supports_like,
    is_liked: state.is_liked,
  })
}

fn now_playing_to_proto(state: auv_driver::media::NowPlayingState) -> Result<macos_proto::NowPlayingState, Status> {
  for (field, value) in [
    ("duration_seconds", state.duration_seconds),
    ("elapsed_seconds", state.elapsed_seconds),
    ("playback_rate", state.playback_rate),
  ] {
    if value.is_some_and(|value| !value.is_finite()) {
      return Err(Status::internal(format!("now-playing backend returned non-finite {field}")));
    }
  }
  Ok(macos_proto::NowPlayingState {
    present: state.present,
    is_playing: state.is_playing,
    source_bundle_id: state.source_bundle_id,
    title: state.title,
    artist: state.artist,
    album: state.album,
    duration_seconds: state.duration_seconds,
    elapsed_seconds: state.elapsed_seconds,
    playback_rate: state.playback_rate,
    content_item_id: state.content_item_id,
    supports_like: state.supports_like,
    is_liked: state.is_liked,
  })
}

#[tonic::async_trait]
impl PermissionService for LocalPermissionService {
  async fn probe_permissions(
    &self,
    _request: Request<macos_proto::ProbePermissionsRequest>,
  ) -> Result<Response<macos_proto::ProbePermissionsResponse>, Status> {
    #[cfg(target_os = "macos")]
    {
      let probe = self.session.permission().probe().map_err(driver_status)?;
      Ok(Response::new(permission_probe_to_proto(probe)))
    }
    #[cfg(not(target_os = "macos"))]
    {
      let _ = &self.session;
      Err(Status::unimplemented("macOS PermissionService is unavailable on this local Driver platform"))
    }
  }
}

fn permission_probe_to_proto(probe: auv_driver::PermissionProbe) -> macos_proto::ProbePermissionsResponse {
  macos_proto::ProbePermissionsResponse {
    screen_recording: permission_status_to_proto(probe.screen_recording) as i32,
    screen_capture_kit: permission_status_to_proto(probe.screen_capture_kit) as i32,
    accessibility: permission_status_to_proto(probe.accessibility) as i32,
    automation_to_system_events: permission_status_to_proto(probe.automation_to_system_events) as i32,
  }
}

fn permission_status_to_proto(status: auv_driver::PermissionStatus) -> macos_proto::PermissionStatus {
  match status {
    auv_driver::PermissionStatus::Granted => macos_proto::PermissionStatus::Granted,
    auv_driver::PermissionStatus::Missing => macos_proto::PermissionStatus::Missing,
    auv_driver::PermissionStatus::Unknown => macos_proto::PermissionStatus::Unknown,
  }
}

#[tonic::async_trait]
impl InputService for LocalInputService {
  async fn get_pointer_position(
    &self,
    _: Request<proto::GetPointerPositionRequest>,
  ) -> Result<Response<proto::GetPointerPositionResponse>, Status> {
    let point = self.session.input().current_position().map_err(driver_status)?;
    Ok(Response::new(proto::GetPointerPositionResponse {
      point: Some(raw_screen_point_to_proto(point)),
    }))
  }

  async fn create_mouse(&self, _: Request<proto::CreateMouseRequest>) -> Result<Response<proto::CreateMouseResponse>, Status> {
    Ok(Response::new(proto::CreateMouseResponse {
      mouse: self.session.input().create_mouse().map_err(driver_status)?,
    }))
  }

  async fn delete_mouse(&self, request: Request<proto::DeleteMouseRequest>) -> Result<Response<proto::DeleteMouseResponse>, Status> {
    let session = self.session.clone();
    let action = run_input_blocking(move || session.input().remove_mouse(request.into_inner().mouse)).await?;
    Ok(Response::new(proto::DeleteMouseResponse {
      action: Some(input_action_to_proto(action)?),
    }))
  }

  async fn mouse_down(&self, request: Request<proto::MouseDownRequest>) -> Result<Response<proto::MouseDownResponse>, Status> {
    let request = request.into_inner();
    let point = screen_point_from_proto(request.point.ok_or_else(|| Status::invalid_argument("point is required"))?)?.point();
    let button = mouse_button_from_proto(request.button)?;
    let timeout = duration_from_proto(request.timeout, std::time::Duration::from_secs(30), "timeout")?;
    let target = request
      .target
      .map(|target| input_target_from_proto(&self.session, Some(target)))
      .transpose()?
      .unwrap_or(auv_driver::InputTarget::Foreground);
    let session = self.session.clone();
    let action = run_input_blocking(move || session.input().mouse_down(&target, request.mouse, point, button, timeout)).await?;
    Ok(Response::new(proto::MouseDownResponse {
      action: Some(input_action_to_proto(action)?),
    }))
  }

  async fn mouse_up(&self, request: Request<proto::MouseUpRequest>) -> Result<Response<proto::MouseUpResponse>, Status> {
    let session = self.session.clone();
    let action = run_input_blocking(move || session.input().mouse_up(request.into_inner().mouse)).await?;
    Ok(Response::new(proto::MouseUpResponse {
      action: Some(input_action_to_proto(action)?),
    }))
  }

  async fn drag_mouse(&self, request: Request<proto::DragMouseRequest>) -> Result<Response<proto::DragMouseResponse>, Status> {
    let request = request.into_inner();
    let movement =
      move_mouse_request_from_proto(&self.session, request.movement.ok_or_else(|| Status::invalid_argument("movement is required"))?)?;
    let button = mouse_button_from_proto(request.button)?;
    let session = self.session.clone();
    let (point, action) = run_input_blocking(move || session.input().drag_mouse(movement, button)).await?;
    Ok(Response::new(proto::DragMouseResponse {
      point: Some(raw_screen_point_to_proto(point)),
      action: Some(input_action_to_proto(action)?),
    }))
  }

  /// InputService::PerformKeyboardInputs -> typed action validation -> InputApi::input_keyboard.
  /// Missing targets fail before delivery; driver failures retain partial progress.
  async fn perform_keyboard_inputs(
    &self,
    request: Request<proto::PerformKeyboardInputsRequest>,
  ) -> Result<Response<proto::PerformKeyboardInputsResponse>, Status> {
    let request = request.into_inner();
    let inputs = request
      .inputs
      .into_iter()
      .enumerate()
      .map(|(index, input)| {
        keyboard_input_from_proto(input).map_err(|status| {
          keyboard_status_with_progress(
            status,
            auv_driver::KeyboardInputProgress {
              action_index: index,
              completed: vec![],
              completed_presses: 0,
            },
          )
        })
      })
      .collect::<Result<Vec<_>, _>>()?;
    let target = input_target_from_proto(&self.session, request.target)?;
    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
    {
      let actions = self.session.input().input_keyboard(&target, inputs, request.dry_run).map_err(keyboard_input_status)?;
      Ok(Response::new(proto::PerformKeyboardInputsResponse {
        actions: actions.unwrap_or_default().into_iter().map(input_action_to_proto).collect::<Result<_, _>>()?,
      }))
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
      let _ = (target, inputs);
      Err(Status::unimplemented("keyboard sequences are unavailable on this platform"))
    }
  }

  /// InputService::PressKeys -> one press action -> InputService::PerformKeyboardInputs.
  async fn press_keys(&self, request: Request<proto::PressKeysRequest>) -> Result<Response<proto::PressKeysResponse>, Status> {
    let request = request.into_inner();
    let mut response = self
      .perform_keyboard_inputs(Request::new(proto::PerformKeyboardInputsRequest {
        target: request.target,
        dry_run: request.dry_run,
        inputs: vec![proto::KeyboardInput {
          action: Some(proto::keyboard_input::Action::Press(proto::KeyboardPress {
            options: request.options,
            policy: request.policy,
          })),
        }],
      }))
      .await?
      .into_inner();
    Ok(Response::new(proto::PressKeysResponse {
      action: response.actions.pop(),
    }))
  }

  async fn key_down(&self, request: Request<proto::KeyDownRequest>) -> Result<Response<proto::KeyDownResponse>, Status> {
    let request = request.into_inner();
    let target = input_target_from_proto(&self.session, request.target)?;
    let policy = held_key_policy_from_proto(request.policy)?;
    let timeout = duration_from_proto(request.timeout, std::time::Duration::ZERO, "timeout")?;
    if timeout.is_zero() || timeout > std::time::Duration::from_secs(30) {
      return Err(Status::invalid_argument("timeout must be in (0, 30s]"));
    }
    let session = self.session.clone();
    let hold = run_input_blocking(move || session.input().key_down(&target, request.keys, policy, timeout)).await?;
    let action = input_action_to_proto(hold.down_result().clone())?;
    Ok(Response::new(proto::KeyDownResponse {
      hold_id: hold.into_id(),
      action: Some(action),
    }))
  }

  async fn key_up(&self, request: Request<proto::KeyUpRequest>) -> Result<Response<proto::KeyUpResponse>, Status> {
    let hold = request.into_inner().hold_id;
    let session = self.session.clone();
    let action = run_input_blocking(move || session.input().key_up(hold)).await?;
    Ok(Response::new(proto::KeyUpResponse {
      action: Some(input_action_to_proto(action)?),
    }))
  }

  async fn hold_keys(&self, request: Request<proto::HoldKeysRequest>) -> Result<Response<proto::HoldKeysResponse>, Status> {
    let request = request.into_inner();
    let target = input_target_from_proto(&self.session, request.target)?;
    let policy = held_key_policy_from_proto(request.policy)?;
    let duration = duration_from_proto(request.duration, std::time::Duration::ZERO, "duration")?;
    if duration.is_zero() || duration > std::time::Duration::from_secs(30) {
      return Err(Status::invalid_argument("duration must be in (0, 30s]"));
    }
    let session = self.session.clone();
    let action = run_input_blocking(move || session.input().hold_keys(&target, request.keys, policy, duration)).await?;
    Ok(Response::new(proto::HoldKeysResponse {
      action: Some(input_action_to_proto(action)?),
    }))
  }

  type MoveMouseStream = Pin<Box<dyn Stream<Item = Result<proto::MoveMouseStreamResponse, Status>> + Send>>;

  type StreamMouseMotionStream = Pin<Box<dyn Stream<Item = Result<proto::StreamMouseMotionResponse, Status>> + Send>>;

  async fn click_point(&self, request: Request<proto::ClickPointRequest>) -> Result<Response<proto::ClickPointResponse>, Status> {
    let request = request.into_inner();
    let position = position_from_proto(request.position.ok_or_else(|| Status::invalid_argument("position is required"))?)?;
    let window_ref = match (request.window, &position.coordinate_space) {
      (Some(window_ref), _) => Some(window_ref),
      (None, auv_driver::CoordinateSpace::Window(id)) => Some(proto::WindowRef {
        window_id: id.clone(),
      }),
      (None, _) => None,
    };
    let Some(window_ref) = window_ref else {
      let options = global_click_options_from_proto(request.options)?;
      let point = screen_point_for_position(&position, |id| display_origin(&self.session, id))?;
      let session = self.session.clone();
      let action =
        run_input_blocking(move || session.input().click_at(point.point(), options.button, options.click, options.modifiers)).await?;
      return Ok(Response::new(proto::ClickPointResponse {
        window: None,
        screen_point: Some(screen_point_to_proto(point)),
        action: Some(input_action_to_proto(action)?),
        window_point: None,
      }));
    };
    let options = click_options_from_proto(request.options)?;
    let window = resolve_window_ref(&self.session, window_ref)?;
    let point = window_point_for_position(&window, &position, |id| display_origin(&self.session, id))?;
    require_point_inside_window(&window, point)?;
    let session = self.session.clone();
    let target = window.clone();
    let action = run_input_blocking(move || session.window().click(&target, point, options)).await?;
    let screen_point = auv_driver::ScreenPoint::new(window.frame.origin.x + point.point().x, window.frame.origin.y + point.point().y);
    Ok(Response::new(proto::ClickPointResponse {
      window: Some(window_to_proto(window)),
      screen_point: Some(screen_point_to_proto(screen_point)),
      action: Some(input_action_to_proto(action)?),
      window_point: Some(window_point_to_proto(point)),
    }))
  }

  /// Triggering workflow: InputService.ScrollPoint -> screen/display position
  /// resolution -> the platform's global scroll API on a blocking input task.
  async fn scroll_point(&self, request: Request<proto::ScrollPointRequest>) -> Result<Response<proto::ScrollPointResponse>, Status> {
    let request = request.into_inner();
    let position = position_from_proto(request.position.ok_or_else(|| Status::invalid_argument("position is required"))?)?;
    if matches!(position.coordinate_space, auv_driver::CoordinateSpace::Window(_)) {
      return Err(Status::invalid_argument("a window position needs its window; use WindowService.ScrollWindow"));
    }
    let scroll = scroll_from_proto(request.scroll)?;
    let settle = duration_from_proto(request.settle, std::time::Duration::ZERO, "settle")?;
    let point = screen_point_for_position(&position, |id| display_origin(&self.session, id))?;
    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
    {
      let session = self.session.clone();
      #[cfg(target_os = "macos")]
      let action = run_input_blocking(move || session.input().scroll_global_hid(point.point(), scroll, settle)).await?;
      #[cfg(any(target_os = "linux", target_os = "windows"))]
      let action = run_input_blocking(move || session.input().scroll_at(point.point(), scroll, settle)).await?;
      Ok(Response::new(proto::ScrollPointResponse {
        screen_point: Some(screen_point_to_proto(point)),
        action: Some(input_action_to_proto(action)?),
      }))
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
      let _ = (point, scroll, settle);
      Err(Status::unimplemented("scrolling without a target window is unavailable on this Runner platform"))
    }
  }

  async fn move_mouse(&self, request: Request<proto::MoveMouseRequest>) -> Result<Response<Self::MoveMouseStream>, Status> {
    let request = move_mouse_request_from_proto(&self.session, request.into_inner())?;
    // One transport handoff slot; progress history lives in no output queue.
    let (sender, receiver) = tokio::sync::mpsc::channel(1);
    let session = self.session.clone();
    tokio::spawn(async move {
      let disconnected = sender.clone();
      let operation = run_mouse_motion(
        move |notify| session.input().move_mouse(request, notify),
        move |event| {
          let sender = sender.clone();
          async move { sender.send(event.map(move_mouse_stream_event)).await.map_err(|_| ()) }
        },
      );
      tokio::select! {
        _ = disconnected.closed() => {},
        _ = operation => {},
      }
    });
    Ok(Response::new(Box::pin(ReceiverStream::new(receiver))))
  }

  async fn stream_mouse_motion(
    &self,
    request: Request<tonic::Streaming<proto::StreamMouseMotionRequest>>,
  ) -> Result<Response<Self::StreamMouseMotionStream>, Status> {
    let mut requests = request.into_inner();
    let (sender, receiver) = tokio::sync::mpsc::channel(1);
    let session = self.session.clone();
    tokio::spawn(async move {
      let disconnected = sender.clone();
      let operation = async move {
        match collect_mouse_motion(&session, &mut requests, &sender).await {
          Ok(Some(request)) => {
            run_mouse_motion(
              move |notify| session.input().move_mouse(request, notify),
              move |event| {
                let sender = sender.clone();
                async move { sender.send(event.map(stream_mouse_motion_event)).await.map_err(|_| ()) }
              },
            )
            .await;
          }
          Ok(None) => {}
          Err(status) => {
            let _ = sender.send(Err(status)).await;
          }
        }
      };
      tokio::select! {
        _ = disconnected.closed() => {},
        _ = operation => {},
      }
    });
    Ok(Response::new(Box::pin(ReceiverStream::new(receiver))))
  }

  async fn type_text(&self, request: Request<proto::TypeTextRequest>) -> Result<Response<proto::TypeTextResponse>, Status> {
    let request = request.into_inner();
    if request.text.is_empty() {
      return Err(Status::invalid_argument("text is required"));
    }
    let options = type_text_options_from_proto(request.options)?;
    let action = self.session.input().type_text(&request.text, options).map_err(driver_status)?;
    Ok(Response::new(proto::TypeTextResponse {
      action: Some(input_action_to_proto(action)?),
    }))
  }

  async fn paste_text(&self, request: Request<proto::PasteTextRequest>) -> Result<Response<proto::PasteTextResponse>, Status> {
    let request = request.into_inner();
    let options = paste_text_options_from_proto(request.text, request.options)?;
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    {
      let action = self.session.input().paste_text(options).map_err(driver_status)?;
      Ok(Response::new(proto::PasteTextResponse {
        action: Some(input_action_to_proto(action)?),
      }))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
      let _ = options;
      Err(Status::unimplemented("PasteText is unavailable on this local Driver platform"))
    }
  }
}

/// Convert the explicit recipient and bind a window to its observed owner.
fn input_target_from_proto(
  session: &auv_driver::LocalDriverSession,
  target: Option<proto::InputTarget>,
) -> Result<auv_driver::InputTarget, Status> {
  use proto::input_target::Recipient;
  match target.and_then(|target| target.recipient).ok_or_else(|| Status::invalid_argument("target is required"))? {
    Recipient::Foreground(true) => Ok(auv_driver::InputTarget::Foreground),
    Recipient::Foreground(false) => Err(Status::invalid_argument("foreground target must be true")),
    Recipient::ApplicationId(id) => Ok(auv_driver::InputTarget::Application { id }),
    Recipient::Window(observed) => {
      let reference = observed.r#ref.ok_or_else(|| Status::invalid_argument("window.ref is required"))?;
      let expected = observed.process_id.filter(|pid| *pid > 0).ok_or_else(|| Status::invalid_argument("window.process_id is required"))?;
      let window = resolve_window_ref(session, reference)?;
      if window.process_id != Some(expected) {
        return Err(Status::failed_precondition("target window owner changed; resolve the target again"));
      }
      Ok(auv_driver::InputTarget::Window(window))
    }
  }
}

fn keyboard_input_from_proto(input: proto::KeyboardInput) -> Result<auv_driver::KeyboardInput, Status> {
  use proto::keyboard_input::Action;
  Ok(match input.action.ok_or_else(|| Status::invalid_argument("keyboard action is required"))? {
    Action::Press(press) => {
      let options = press.options.ok_or_else(|| Status::invalid_argument("press options are required"))?;
      auv_driver::KeyboardInput::PressKeys {
        policy: input_policy_from_proto(press.policy)?,
        options: auv_driver::PressKeysOptions {
          keys: options.keys,
          count: options.count.unwrap_or(1),
          interval: duration_from_proto(options.interval, std::time::Duration::ZERO, "interval")?,
          settle: duration_from_proto(options.settle, std::time::Duration::ZERO, "settle")?,
        },
      }
    }
    Action::TypeText(input) => auv_driver::KeyboardInput::TypeText {
      text: input.text,
      options: type_text_options_from_proto(input.options)?,
    },
    Action::PasteText(input) => auv_driver::KeyboardInput::PasteText {
      policy: input_policy_from_proto(input.policy)?,
      options: paste_text_options_from_proto(input.text, input.options)?,
    },
  })
}

/// Preserve the underlying gRPC category and attach typed delivery progress.
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
fn keyboard_input_status(error: auv_driver::KeyboardInputError) -> Status {
  let message = error.to_string();
  let status = driver_status(error.cause);
  keyboard_status_with_progress(Status::new(status.code(), message), error.progress)
}

fn keyboard_status_with_progress(status: Status, progress: auv_driver::KeyboardInputProgress) -> Status {
  use prost::Message;
  let completed = match progress.completed.into_iter().map(input_action_to_proto).collect::<Result<Vec<_>, _>>() {
    Ok(completed) => completed,
    Err(error) => return error,
  };
  let action_index = match u32::try_from(progress.action_index) {
    Ok(index) => index,
    Err(_) => return Status::internal("keyboard action index exceeds the wire range"),
  };
  let details = proto::KeyboardInputProgress {
    completed,
    action_index: Some(action_index),
    completed_presses: progress.completed_presses,
  };
  Status::with_details(status.code(), status.message(), details.encode_to_vec().into())
}

pub(super) fn resolve_window_ref(
  session: &auv_driver::LocalDriverSession,
  window_ref: proto::WindowRef,
) -> Result<auv_driver::Window, Status> {
  if window_ref.window_id.trim().is_empty() {
    return Err(Status::invalid_argument("window.window_id is required"));
  }
  // NOTICE: every platform's `get` is a full listing plus a lookup today, so
  // this costs what the former list-and-find did. `TODO(window-list-cache)`:
  // the watch model becomes the cache; no other cache is added before it.
  session.window().get(&window_ref.window_id).map_err(driver_status)
}

/// Window-point input is accepted only inside the freshly resolved Window, so a
/// stale caller geometry cannot deliver input to whatever lies outside it.
fn require_point_inside_window(window: &auv_driver::Window, point: auv_driver::WindowPoint) -> Result<(), Status> {
  let size = window.frame.size;
  let raw = point.point();
  if raw.x < 0.0 || raw.y < 0.0 || raw.x > size.width || raw.y > size.height {
    return Err(Status::invalid_argument("point must be inside the current Window bounds"));
  }
  Ok(())
}

/// The current frame origin of a display, in logical screen space.
fn display_origin(session: &auv_driver::LocalDriverSession, id: &str) -> Result<auv_driver::Point, Status> {
  session
    .display()
    .list()
    .map_err(driver_status)?
    .displays
    .into_iter()
    .find(|display| display.id == id)
    .map(|display| display.frame.origin)
    .ok_or_else(|| Status::not_found(format!("unknown Display: {id}")))
}

/// Converts a screen or display position into logical screen space. A display
/// position is relative to that display's frame origin, which `display_origin`
/// observes.
fn screen_point_for_position(
  position: &auv_driver::Position,
  display_origin: impl FnOnce(&str) -> Result<auv_driver::Point, Status>,
) -> Result<auv_driver::ScreenPoint, Status> {
  let point = position.point;
  match &position.coordinate_space {
    auv_driver::CoordinateSpace::Screen => Ok(auv_driver::ScreenPoint::new(point.x, point.y)),
    auv_driver::CoordinateSpace::Display(id) => {
      let origin = display_origin(id)?;
      Ok(auv_driver::ScreenPoint::new(origin.x + point.x, origin.y + point.y))
    }
    auv_driver::CoordinateSpace::Window(_) => Err(Status::invalid_argument("a window position has no screen point without its window")),
  }
}

/// Converts a pointer position into `window`'s space with its current frame,
/// so callers need not convert by hand. A window position must name `window`.
fn window_point_for_position(
  window: &auv_driver::Window,
  position: &auv_driver::Position,
  display_origin: impl FnOnce(&str) -> Result<auv_driver::Point, Status>,
) -> Result<auv_driver::WindowPoint, Status> {
  if let auv_driver::CoordinateSpace::Window(id) = &position.coordinate_space {
    if *id != window.reference.id {
      return Err(Status::invalid_argument(format!("position is in Window {id}, but the target is Window {}", window.reference.id)));
    }
    return Ok(auv_driver::WindowPoint::from(position.point));
  }
  let screen = screen_point_for_position(position, display_origin)?.point();
  Ok(auv_driver::WindowPoint::new(screen.x - window.frame.origin.x, screen.y - window.frame.origin.y))
}

fn screen_point_from_proto(point: proto::ScreenPoint) -> Result<auv_driver::ScreenPoint, Status> {
  if !point.x.is_finite() || !point.y.is_finite() {
    return Err(Status::invalid_argument("point coordinates must be finite"));
  }
  Ok(auv_driver::ScreenPoint::new(point.x, point.y))
}

enum MouseMotionEvent {
  Started(proto::MouseMotionStarted),
  Progress(proto::MouseMotionProgress),
  Completed(proto::MouseMotionCompleted),
}

/// Native delivery never waits for feedback consumption. Started/completed are
/// retained; intermediate progress is a latest-value mailbox and may coalesce.
async fn run_mouse_motion<F, Fut>(
  operation: impl FnOnce(
    Box<dyn FnMut(auv_driver::mouse_input::MotionEvent) -> bool + Send>,
  ) -> auv_driver::DriverResult<(auv_driver::Point, auv_driver::InputActionResult)>
  + Send
  + 'static,
  mut send: F,
) where
  F: FnMut(Result<MouseMotionEvent, Status>) -> Fut + Send + 'static,
  Fut: std::future::Future<Output = Result<(), ()>> + Send,
{
  let (started_tx, started_rx) = tokio::sync::oneshot::channel();
  let (progress_tx, mut progress_rx) = tokio::sync::watch::channel(None);
  // Dropping the relay aborts the async owner, whose cancellation guard wakes
  // queued or active native work and lets it release held input.
  let mut tasks = tokio::task::JoinSet::new();
  tasks.spawn(run_input_blocking(move || {
    let mut started_tx = Some(started_tx);
    operation(Box::new(move |event| {
      match event {
        auv_driver::mouse_input::MotionEvent::Started {
          point,
          samples,
          duration,
        } => {
          if let Some(sender) = started_tx.take() {
            return sender
              .send(proto::MouseMotionStarted {
                resolved_start: Some(raw_screen_point_to_proto(point)),
                planned_sample_count: samples,
                duration: Some(duration_to_proto(duration)),
              })
              .is_ok();
          }
        }
        auv_driver::mouse_input::MotionEvent::Progress { index, sample } => {
          if progress_tx.is_closed() {
            return false;
          }
          progress_tx.send_replace(Some(proto::MouseMotionProgress {
            sample_index: index,
            point: Some(raw_screen_point_to_proto(sample.point)),
            scheduled_elapsed: Some(duration_to_proto(sample.elapsed)),
          }));
        }
      }
      true
    }))
  }));
  if let Ok(started) = started_rx.await {
    if send(Ok(MouseMotionEvent::Started(started))).await.is_err() {
      return;
    }
  }
  let mut progress_open = true;
  loop {
    tokio::select! {
      biased;
      result = tasks.join_next() => {
        let event = result.expect("one native motion task")
          .map_err(|error| Status::internal(format!("input task failed: {error}")))
          .and_then(|result| result)
          .and_then(|(point, action)| Ok(MouseMotionEvent::Completed(proto::MouseMotionCompleted {
            point: Some(raw_screen_point_to_proto(point)),
            action: Some(input_action_to_proto(action)?),
          })));
        let _ = send(event).await;
        return;
      }
      changed = progress_rx.changed(), if progress_open => {
        if changed.is_err() { progress_open = false; continue; }
        let progress = progress_rx.borrow_and_update().clone();
        if let Some(progress) = progress {
          if send(Ok(MouseMotionEvent::Progress(progress))).await.is_err() { return; }
        }
      }
    }
  }
}

/// Streams one timed scroll. Progress is a latest-value mailbox; started and
/// completed are always delivered. Dropping this future (client disconnect)
/// aborts the native task, whose cancellation guard stops the next sample.
async fn relay_scroll_motion(
  session: auv_driver::LocalDriverSession,
  window: auv_driver::Window,
  point: auv_driver::WindowPoint,
  motion: auv_driver::ScrollMotion,
  options: auv_driver::ScrollOptions,
  started: proto::ScrollMotionStarted,
  sender: tokio::sync::mpsc::Sender<Result<proto::ScrollWindowWithMotionResponse, Status>>,
) {
  use proto::scroll_window_with_motion_response::Event;
  let response = |event| proto::ScrollWindowWithMotionResponse { event: Some(event) };
  if sender.send(Ok(response(Event::Started(started)))).await.is_err() {
    return;
  }
  let (progress_tx, mut progress_rx) = tokio::sync::watch::channel(None);
  let mut tasks = tokio::task::JoinSet::new();
  tasks.spawn(run_input_blocking(move || {
    session.window().scroll_motion(&window, point, &motion, options, &mut |progress| {
      progress_tx.send_replace(Some(progress));
    })
  }));
  let mut progress_open = true;
  loop {
    tokio::select! {
      biased;
      result = tasks.join_next() => {
        let event = result.expect("one native scroll motion task")
          .map_err(|error| Status::internal(format!("input task failed: {error}")))
          .and_then(|result| result)
          .and_then(|result| Ok(response(Event::Completed(proto::ScrollMotionCompleted {
            delivered: Some(proto::Scroll { delta_x: result.delivered.delta_x, delta_y: result.delivered.delta_y }),
            action: Some(input_action_to_proto(result.action)?),
          }))));
        let _ = sender.send(event).await;
        return;
      }
      changed = progress_rx.changed(), if progress_open => {
        if changed.is_err() { progress_open = false; continue; }
        let progress = *progress_rx.borrow_and_update();
        if let Some(progress) = progress {
          let event = response(Event::Progress(proto::ScrollMotionProgress {
            sample_index: progress.sample_index,
            scheduled_elapsed: Some(duration_to_proto(progress.scheduled_elapsed)),
            delivered: Some(proto::Scroll { delta_x: progress.delivered.delta_x, delta_y: progress.delivered.delta_y }),
          }));
          if sender.send(Ok(event)).await.is_err() { return; }
        }
      }
    }
  }
}

/// Runs one live scroll stream. Caller requests steer the shared control;
/// a half-closed request stream stops (ramping down), an invalid or failed
/// request cancels. Dropping this future (client disconnect) aborts the native
/// task, whose cancellation guard stops the next sample.
async fn relay_scroll_stream(
  session: auv_driver::LocalDriverSession,
  window: auv_driver::Window,
  point: auv_driver::WindowPoint,
  stream: auv_driver::ScrollStreamOptions,
  options: auv_driver::ScrollOptions,
  mut requests: tonic::Streaming<proto::StreamWindowScrollRequest>,
  sender: tokio::sync::mpsc::Sender<Result<proto::StreamWindowScrollResponse, Status>>,
) {
  use proto::stream_window_scroll_request::Event as Request;
  use proto::stream_window_scroll_response::Event;
  let response = |event| proto::StreamWindowScrollResponse { event: Some(event) };
  let started = response(Event::Started(proto::StreamScrollStarted {
    window: Some(window_to_proto(window.clone())),
    point: Some(window_point_to_proto(point)),
  }));
  if sender.send(Ok(started)).await.is_err() {
    return;
  }
  let control = auv_driver::ScrollStreamControl::new();
  let native_control = control.clone();
  let (progress_tx, mut progress_rx) = tokio::sync::watch::channel(None);
  let mut tasks = tokio::task::JoinSet::new();
  tasks.spawn(run_input_blocking(move || {
    session.window().scroll_stream(&window, point, &native_control, stream, options, &mut |progress| {
      progress_tx.send_replace(Some(progress));
    })
  }));
  let (mut progress_open, mut requests_open) = (true, true);
  loop {
    tokio::select! {
      biased;
      result = tasks.join_next() => {
        let event = result.expect("one native scroll stream task")
          .map_err(|error| Status::internal(format!("input task failed: {error}")))
          .and_then(|result| result)
          .and_then(|result| Ok(response(Event::Completed(proto::StreamScrollCompleted {
            delivered: Some(proto::Scroll { delta_x: result.delivered.delta_x, delta_y: result.delivered.delta_y }),
            action: result.action.map(input_action_to_proto).transpose()?,
            reason: scroll_stream_stop_reason_to_proto(result.reason) as i32,
            elapsed: Some(duration_to_proto(result.elapsed)),
          }))));
        let _ = sender.send(event).await;
        return;
      }
      request = requests.next(), if requests_open => {
        match request.transpose() {
          Ok(Some(proto::StreamWindowScrollRequest { event: Some(Request::SetVelocity(update)) })) => {
            let velocity = update.velocity.unwrap_or_default();
            if let Err(error) = control.set_velocity(auv_driver::ScrollVelocity::new(velocity.delta_x_per_second, velocity.delta_y_per_second)) {
              control.cancel();
              let _ = sender.send(Err(driver_status(error))).await;
              return;
            }
          }
          Ok(Some(proto::StreamWindowScrollRequest { event: Some(Request::Stop(_)) })) => control.stop(),
          Ok(Some(proto::StreamWindowScrollRequest { event: Some(Request::Cancel(_)) })) => control.cancel(),
          Ok(Some(_)) => {
            control.cancel();
            let _ = sender.send(Err(Status::invalid_argument("StreamWindowScroll accepts begin once, then set_velocity, stop, or cancel"))).await;
            return;
          }
          // Half-close without an explicit stop: finish gracefully.
          Ok(None) => { control.stop(); requests_open = false; }
          Err(_) => { control.cancel(); requests_open = false; }
        }
      }
      changed = progress_rx.changed(), if progress_open => {
        if changed.is_err() { progress_open = false; continue; }
        let progress = *progress_rx.borrow_and_update();
        if let Some(progress) = progress {
          let event = response(Event::Progress(proto::StreamScrollProgress {
            elapsed: Some(duration_to_proto(progress.elapsed)),
            delivered: Some(proto::Scroll { delta_x: progress.delivered.delta_x, delta_y: progress.delivered.delta_y }),
            velocity: Some(proto::ScrollVelocity {
              delta_x_per_second: progress.velocity.delta_x_per_second,
              delta_y_per_second: progress.velocity.delta_y_per_second,
            }),
          }));
          if sender.send(Ok(event)).await.is_err() { return; }
        }
      }
    }
  }
}

fn scroll_stream_stop_reason_to_proto(reason: auv_driver::ScrollStreamStopReason) -> proto::ScrollStreamStopReason {
  match reason {
    auv_driver::ScrollStreamStopReason::Stopped => proto::ScrollStreamStopReason::Stopped,
    auv_driver::ScrollStreamStopReason::Cancelled => proto::ScrollStreamStopReason::Cancelled,
    auv_driver::ScrollStreamStopReason::LeaseExpired => proto::ScrollStreamStopReason::LeaseExpired,
  }
}

/// Runs one scroll-until on the blocking pool and streams per-step progress
/// (latest value) and the completion. Dropping this future (client
/// disconnect) aborts the native task, whose cancellation guard stops the
/// next wait.
/// Runs the update loop on the blocking input pool. Every update is
/// sent with backpressure (captures are large and each one matters to a
/// predicate). With `await_decisions`, the loop blocks on the client's decision;
/// a half-closed request stream or a dropped relay counts as a stop.
#[allow(clippy::too_many_arguments)]
async fn relay_scroll_until(
  session: auv_driver::LocalDriverSession,
  window: auv_driver::Window,
  point: auv_driver::WindowPoint,
  options: auv_driver::ScrollOptions,
  until: auv_scan::ScrollUntilRequest,
  await_decisions: bool,
  captures: CaptureStore,
  mut requests: tonic::Streaming<proto::ScrollWindowUntilRequest>,
  sender: tokio::sync::mpsc::Sender<Result<proto::ScrollWindowUntilResponse, Status>>,
) {
  use proto::scroll_window_until_response::Event;
  let response = |event| proto::ScrollWindowUntilResponse { event: Some(event) };
  let (decision_tx, decision_rx) = std::sync::mpsc::channel::<Result<bool, String>>();
  let forward = async move {
    // Owning the sender here drops it when forwarding ends, which wakes a
    // blocked decision wait.
    let decision_tx = decision_tx;
    loop {
      let decision = match requests.next().await {
        Some(Ok(proto::ScrollWindowUntilRequest {
          event: Some(proto::scroll_window_until_request::Event::Decision(decision)),
        })) => Ok(decision.stop),
        Some(Ok(_)) => Err("only decision events may follow begin".to_string()),
        Some(Err(status)) => Err(status.message().to_string()),
        None => return,
      };
      let failed = decision.is_err();
      if decision_tx.send(decision).is_err() || failed {
        return;
      }
    }
  };
  let updates = sender.clone();
  let task = run_input_blocking(move || {
    let mut surface = auv_scan::WindowScrollUntilSurface::new(&session, window, point, options);
    auv_scan::scroll_until(&mut surface, &until, &mut |update| {
      let awaiting_decision = await_decisions && update.stop.is_none();
      let event = response(Event::Update(scroll_until_update_to_proto(update, awaiting_decision, &captures)));
      if updates.blocking_send(Ok(event)).is_err() {
        return Err(auv_driver::DriverError::Backend {
          message: "scroll-until client disconnected".to_string(),
        });
      }
      if !awaiting_decision {
        return Ok(auv_scan::ScrollUntilDecision::Continue);
      }
      match decision_rx.recv() {
        Ok(Ok(true)) | Err(_) => Ok(auv_scan::ScrollUntilDecision::Stop),
        Ok(Ok(false)) => Ok(auv_scan::ScrollUntilDecision::Continue),
        Ok(Err(message)) => Err(auv_driver::DriverError::InvalidInput { message }),
      }
    })
  });
  tokio::pin!(task);
  tokio::pin!(forward);
  let mut forwarding = true;
  let result = loop {
    tokio::select! {
      result = &mut task => break result,
      () = &mut forward, if forwarding => forwarding = false,
    }
  };
  let event = result.and_then(|result| {
    Ok(response(Event::Completed(proto::ScrollUntilCompleted {
      reason: scroll_until_stop_reason_to_proto(result.reason) as i32,
      steps: result.steps,
      delivered: Some(proto::Scroll {
        delta_x: result.delivered.delta_x,
        delta_y: result.delivered.delta_y,
      }),
      action: result.action.map(input_action_to_proto).transpose()?,
      text_match: result.text_match.map(|matched| proto::ScrollUntilTextMatch {
        text: matched.text,
        bounds: Some(rect_to_proto(matched.bounds)),
      }),
      last_motion: result.last_motion.map(viewport_pixel_motion_to_proto),
    })))
  });
  let _ = sender.send(event).await;
}

fn scroll_until_update_to_proto(
  update: auv_scan::ScrollUntilUpdate,
  awaiting_decision: bool,
  captures: &CaptureStore,
) -> proto::ScrollUntilUpdate {
  proto::ScrollUntilUpdate {
    steps: update.steps,
    delivered: Some(proto::Scroll {
      delta_x: update.delivered.delta_x,
      delta_y: update.delivered.delta_y,
    }),
    motion: update.motion.map(viewport_pixel_motion_to_proto),
    no_motion_streak: update.no_motion_streak,
    capture: Some(stored_capture_to_proto(captures, update.capture)),
    text: update.text.map(recognition_to_proto),
    stop: update.stop.map_or(proto::ScrollUntilStopReason::Unspecified, scroll_until_stop_reason_to_proto) as i32,
    awaiting_decision,
  }
}

fn scroll_until_stop_reason_to_proto(reason: auv_scan::ScrollUntilStopReason) -> proto::ScrollUntilStopReason {
  match reason {
    auv_scan::ScrollUntilStopReason::EndByNoVisualProgress => proto::ScrollUntilStopReason::EndByNoVisualProgress,
    auv_scan::ScrollUntilStopReason::NoVisualProgressFromStart => proto::ScrollUntilStopReason::NoVisualProgressFromStart,
    auv_scan::ScrollUntilStopReason::TextVisible => proto::ScrollUntilStopReason::TextVisible,
    auv_scan::ScrollUntilStopReason::BudgetExhausted => proto::ScrollUntilStopReason::BudgetExhausted,
    auv_scan::ScrollUntilStopReason::PredicateSatisfied => proto::ScrollUntilStopReason::PredicateSatisfied,
  }
}

fn viewport_pixel_motion_to_proto(motion: auv_scan::ViewportPixelMotion) -> proto::ViewportPixelMotion {
  proto::ViewportPixelMotion {
    estimated_shift: motion.estimated_shift,
    normalized_diff: motion.normalized_diff,
    no_motion: motion.no_motion,
  }
}

fn move_mouse_stream_event(event: MouseMotionEvent) -> proto::MoveMouseStreamResponse {
  use proto::move_mouse_stream_response::Event;
  proto::MoveMouseStreamResponse {
    event: Some(match event {
      MouseMotionEvent::Started(value) => Event::Started(value),
      MouseMotionEvent::Progress(value) => Event::Progress(value),
      MouseMotionEvent::Completed(value) => Event::Completed(value),
    }),
  }
}

fn stream_mouse_motion_event(event: MouseMotionEvent) -> proto::StreamMouseMotionResponse {
  use proto::stream_mouse_motion_response::Event;
  proto::StreamMouseMotionResponse {
    event: Some(match event {
      MouseMotionEvent::Started(value) => Event::Started(value),
      MouseMotionEvent::Progress(value) => Event::Progress(value),
      MouseMotionEvent::Completed(value) => Event::Completed(value),
    }),
  }
}

async fn collect_mouse_motion<S>(
  session: &auv_driver::LocalDriverSession,
  requests: &mut S,
  sender: &tokio::sync::mpsc::Sender<Result<proto::StreamMouseMotionResponse, Status>>,
) -> Result<Option<auv_driver::MoveMouseRequest>, Status>
where
  S: Stream<Item = Result<proto::StreamMouseMotionRequest, Status>> + Unpin,
{
  // TODO(mouse-motion-live-batches): V1 buffers until finish because duration
  // applies to the complete curve. Execute batches before finish only after a
  // per-batch or absolute timing contract receives owner approval.
  let mut begin = None;
  let mut segments = Vec::new();
  let mut next_sequence = 0;
  while let Some(request) = requests.next().await.transpose()? {
    use proto::stream_mouse_motion_request::Event;
    match request.event.ok_or_else(|| Status::invalid_argument("moveMouse event is required"))? {
      Event::Begin(value) if begin.is_none() => {
        begin = Some(value);
        sender
          .send(Ok(proto::StreamMouseMotionResponse {
            event: Some(proto::stream_mouse_motion_response::Event::Accepted(proto::StreamMouseMotionAccepted { next_sequence })),
          }))
          .await
          .map_err(|_| Status::cancelled("moveMouse client disconnected"))?;
      }
      Event::Append(value) if begin.is_some() => {
        if value.sequence != next_sequence {
          return Err(Status::invalid_argument(format!("moveMouse append sequence must be {next_sequence}")));
        }
        segments.try_reserve(value.segments.len()).map_err(|_| Status::resource_exhausted("cannot allocate mouse curve segments"))?;
        for segment in value.segments {
          segments.push(mouse_segment_from_proto(segment)?);
        }
        next_sequence = next_sequence.checked_add(1).ok_or_else(|| Status::invalid_argument("mouse append sequence exhausted"))?;
        sender
          .send(Ok(proto::StreamMouseMotionResponse {
            event: Some(proto::stream_mouse_motion_response::Event::Accepted(proto::StreamMouseMotionAccepted { next_sequence })),
          }))
          .await
          .map_err(|_| Status::cancelled("moveMouse client disconnected"))?;
      }
      Event::Finish(_) if begin.is_some() => {
        let begin = begin.take().expect("guarded begin");
        return Ok(Some(move_mouse_request_from_parts(session, begin, segments)?));
      }
      Event::Cancel(_) if begin.is_some() => {
        let _ = sender
          .send(Ok(proto::StreamMouseMotionResponse {
            event: Some(proto::stream_mouse_motion_response::Event::Cancelled(proto::MouseMotionCancelled {})),
          }))
          .await;
        return Ok(None);
      }
      Event::Begin(_) => return Err(Status::invalid_argument("moveMouse begin must be the first and only begin event")),
      Event::Append(_) => return Err(Status::invalid_argument("moveMouse append requires begin")),
      Event::Finish(_) => return Err(Status::invalid_argument("moveMouse finish requires begin")),
      Event::Cancel(_) => return Err(Status::invalid_argument("moveMouse cancel requires begin")),
    }
  }
  Err(Status::invalid_argument("moveMouse stream ended before finish or cancel"))
}

fn move_mouse_request_from_proto(
  session: &auv_driver::LocalDriverSession,
  value: proto::MoveMouseRequest,
) -> Result<auv_driver::MoveMouseRequest, Status> {
  let curve = value.curve.ok_or_else(|| Status::invalid_argument("curve is required"))?;
  Ok(auv_driver::MoveMouseRequest {
    mouse: value.mouse,
    target: value.target.map(|target| input_target_from_proto(session, Some(target))).transpose()?,
    start: mouse_start_from_proto(value.start.ok_or_else(|| Status::invalid_argument("start is required"))?)?,
    curve: auv_driver::MouseCurve {
      start: mouse_curve_point_from_proto(curve.start.ok_or_else(|| Status::invalid_argument("curve.start is required"))?),
      segments: curve.segments.into_iter().map(mouse_segment_from_proto).collect::<Result<_, _>>()?,
    },
    mapping: mouse_mapping_from_proto(value.mapping.ok_or_else(|| Status::invalid_argument("mapping is required"))?),
    options: mouse_options_from_proto(value.options.ok_or_else(|| Status::invalid_argument("options is required"))?)?,
  })
}

fn move_mouse_request_from_parts(
  session: &auv_driver::LocalDriverSession,
  value: proto::StreamMouseMotionBegin,
  segments: Vec<auv_driver::MouseCubicBezierSegment>,
) -> Result<auv_driver::MoveMouseRequest, Status> {
  Ok(auv_driver::MoveMouseRequest {
    mouse: value.mouse,
    target: value.target.map(|target| input_target_from_proto(session, Some(target))).transpose()?,
    start: mouse_start_from_proto(value.start.ok_or_else(|| Status::invalid_argument("begin.start is required"))?)?,
    curve: auv_driver::MouseCurve {
      start: mouse_curve_point_from_proto(value.curve_start.ok_or_else(|| Status::invalid_argument("begin.curve_start is required"))?),
      segments,
    },
    mapping: mouse_mapping_from_proto(value.mapping.ok_or_else(|| Status::invalid_argument("begin.mapping is required"))?),
    options: mouse_options_from_proto(value.options.ok_or_else(|| Status::invalid_argument("begin.options is required"))?)?,
  })
}

fn mouse_start_from_proto(value: proto::MouseStart) -> Result<auv_driver::MouseStart, Status> {
  match value.source.ok_or_else(|| Status::invalid_argument("mouse start source is required"))? {
    proto::mouse_start::Source::Point(point) => Ok(auv_driver::MouseStart::Screen(screen_point_from_proto(point)?.point())),
    proto::mouse_start::Source::Current(_) => Ok(auv_driver::MouseStart::Current),
  }
}

fn mouse_curve_point_from_proto(value: proto::MouseCurvePoint) -> auv_driver::Point {
  auv_driver::Point::new(value.x, value.y)
}

fn mouse_segment_from_proto(value: proto::MouseCubicBezierSegment) -> Result<auv_driver::MouseCubicBezierSegment, Status> {
  Ok(auv_driver::MouseCubicBezierSegment {
    control_1: mouse_curve_point_from_proto(value.control_1.ok_or_else(|| Status::invalid_argument("segment.control_1 is required"))?),
    control_2: mouse_curve_point_from_proto(value.control_2.ok_or_else(|| Status::invalid_argument("segment.control_2 is required"))?),
    end: mouse_curve_point_from_proto(value.end.ok_or_else(|| Status::invalid_argument("segment.end is required"))?),
  })
}

fn mouse_mapping_from_proto(value: proto::MouseCurveMapping) -> auv_driver::MouseCurveMapping {
  auv_driver::MouseCurveMapping {
    width: value.width,
    height: value.height,
  }
}

fn mouse_options_from_proto(value: proto::MouseMotionOptions) -> Result<auv_driver::MouseMotionOptions, Status> {
  Ok(auv_driver::MouseMotionOptions {
    duration: duration_from_proto(value.duration, std::time::Duration::ZERO, "mouse options.duration")?,
    sample_rate_hz: value.sample_rate_hz,
    curve_tolerance: value.curve_tolerance,
  })
}

fn raw_screen_point_to_proto(point: auv_driver::Point) -> proto::ScreenPoint {
  proto::ScreenPoint {
    x: point.x,
    y: point.y,
  }
}

fn duration_to_proto(value: std::time::Duration) -> prost_types::Duration {
  prost_types::Duration {
    seconds: value.as_secs() as i64,
    nanos: value.subsec_nanos() as i32,
  }
}

fn screen_rect_from_proto(rect: proto::ScreenRect) -> Result<auv_driver::Rect, Status> {
  if !rect.x.is_finite()
    || !rect.y.is_finite()
    || !rect.width.is_finite()
    || !rect.height.is_finite()
    || rect.width <= 0.0
    || rect.height <= 0.0
  {
    return Err(Status::invalid_argument("overlay rect must have finite coordinates and positive finite dimensions"));
  }
  Ok(auv_driver::Rect::new(rect.x, rect.y, rect.width, rect.height))
}

fn screen_point_to_proto(point: auv_driver::ScreenPoint) -> proto::ScreenPoint {
  let point = point.point();
  proto::ScreenPoint {
    x: point.x,
    y: point.y,
  }
}

fn window_point_to_proto(point: auv_driver::WindowPoint) -> proto::WindowPoint {
  let point = point.point();
  proto::WindowPoint {
    x: point.x,
    y: point.y,
  }
}

fn click_options_from_proto(options: Option<proto::ClickOptions>) -> Result<auv_driver::ClickOptions, Status> {
  let Some(options) = options else {
    return Ok(auv_driver::ClickOptions::default());
  };
  let click = click_from_proto(options.click)?;
  Ok(auv_driver::ClickOptions {
    button: mouse_button_from_proto(options.button)?,
    policy: input_policy_from_proto(options.policy)?,
    click,
    modifiers: click_modifiers_from_proto(options.modifiers),
    window_strategy: match proto::WindowClickStrategy::try_from(options.window_strategy) {
      Ok(proto::WindowClickStrategy::Unspecified | proto::WindowClickStrategy::ChromiumCompatible) => {
        auv_driver::WindowClickStrategy::ChromiumCompatible
      }
      Ok(proto::WindowClickStrategy::PidTargeted) => auv_driver::WindowClickStrategy::PidTargeted,
      Err(_) => return Err(Status::invalid_argument("options.window_strategy is unknown")),
    },
  })
}

fn scroll_from_proto(scroll: Option<proto::Scroll>) -> Result<auv_driver::Scroll, Status> {
  let scroll = scroll.ok_or_else(|| Status::invalid_argument("scroll is required"))?;
  if !scroll.delta_x.is_finite() || !scroll.delta_y.is_finite() {
    return Err(Status::invalid_argument("scroll deltas must be finite"));
  }
  if scroll.delta_x == 0.0 && scroll.delta_y == 0.0 {
    return Err(Status::invalid_argument("scroll requires a non-zero delta_x or delta_y"));
  }
  Ok(auv_driver::Scroll::new(scroll.delta_x, scroll.delta_y))
}

fn scroll_motion_from_proto(motion: Option<proto::ScrollMotion>) -> Result<auv_driver::ScrollMotion, Status> {
  let motion = motion.ok_or_else(|| Status::invalid_argument("motion is required"))?;
  let total = scroll_from_proto(motion.total)?;
  let timing = match motion.timing {
    Some(proto::scroll_motion::Timing::FixedDuration(timing)) => auv_driver::MotionTiming::FixedDuration {
      duration: duration_from_proto(timing.duration, std::time::Duration::ZERO, "motion.fixed_duration.duration")?,
      function: motion_timing_function_from_proto(timing.function)?,
    },
    None => return Err(Status::invalid_argument("motion.timing is required")),
  };
  Ok(auv_driver::ScrollMotion {
    total,
    timing,
    sample_rate_hz: motion.sample_rate_hz,
  })
}

fn motion_timing_function_from_proto(function: Option<proto::MotionTimingFunction>) -> Result<auv_driver::TimingFunction, Status> {
  use proto::motion_timing_function::Function;
  let Some(function) = function.and_then(|function| function.function) else {
    return Ok(auv_driver::TimingFunction::Linear);
  };
  let function = match function {
    Function::Standard(value) => match proto::StandardMotionTimingFunction::try_from(value) {
      Ok(proto::StandardMotionTimingFunction::Linear) => auv_driver::TimingFunction::Linear,
      Ok(proto::StandardMotionTimingFunction::EaseInCubic) => auv_driver::TimingFunction::EaseInCubic,
      Ok(proto::StandardMotionTimingFunction::EaseOutCubic) => auv_driver::TimingFunction::EaseOutCubic,
      Ok(proto::StandardMotionTimingFunction::EaseInOutCubic) => auv_driver::TimingFunction::EaseInOutCubic,
      Ok(proto::StandardMotionTimingFunction::Unspecified) | Err(_) => {
        return Err(Status::invalid_argument("motion timing function is unknown"));
      }
    },
    Function::CubicBezier(value) => auv_driver::TimingFunction::CubicBezier {
      x1: value.x1,
      y1: value.y1,
      x2: value.x2,
      y2: value.y2,
    },
  };
  function.validate().map_err(driver_status)?;
  Ok(function)
}

fn scroll_until_request_from_proto(request: proto::ScrollUntilBegin) -> Result<auv_scan::ScrollUntilRequest, Status> {
  let step = match request.step {
    Some(proto::scroll_until_begin::Step::Instant(delta)) => auv_scan::ScrollUntilStep::Instant {
      delta: scroll_from_proto(Some(delta))?,
    },
    Some(proto::scroll_until_begin::Step::Motion(motion)) => auv_scan::ScrollUntilStep::Motion {
      motion: scroll_motion_from_proto(Some(motion))?,
    },
    None => return Err(Status::invalid_argument("step is required")),
  };
  let condition = match request.condition {
    Some(proto::scroll_until_begin::Condition::End(_)) => auv_scan::ScrollUntilCondition::End,
    Some(proto::scroll_until_begin::Condition::TextVisible(text)) => auv_scan::ScrollUntilCondition::TextVisible { query: text.query },
    None => return Err(Status::invalid_argument("condition is required")),
  };
  let motion_region = request.motion_region.map(|region| relative_rect_from_proto(Some(region))).transpose()?;
  // Zero and absence select the shared defaults; explicit values, including a
  // zero settle, are kept and validated by the loop.
  Ok(auv_scan::ScrollUntilRequest {
    step,
    condition,
    max_steps: match request.max_steps {
      0 => auv_scan::ScrollUntilRequest::DEFAULT_MAX_STEPS,
      steps => steps,
    },
    settle: duration_from_proto(request.settle, auv_scan::ScrollUntilRequest::DEFAULT_SETTLE, "settle")?,
    no_motion_confirmations: match request.no_motion_confirmations {
      0 => auv_scan::ScrollUntilRequest::DEFAULT_NO_MOTION_CONFIRMATIONS,
      confirmations => confirmations,
    },
    motion_region,
    output: auv_scan::ScrollUntilOutputOptions {
      text: !request.output.is_some_and(|output| output.omit_text),
    },
  })
}

fn scroll_options_from_proto(options: Option<proto::ScrollOptions>) -> Result<auv_driver::ScrollOptions, Status> {
  let Some(options) = options else {
    return Ok(auv_driver::ScrollOptions::default());
  };
  let mut delivery_strategy = auv_driver::ScrollDeliveryStrategy::default();
  if !options.delivery_candidates.is_empty() {
    let mut candidates = Vec::with_capacity(options.delivery_candidates.len());
    for value in options.delivery_candidates {
      let candidate = match proto::ScrollDeliveryCandidate::try_from(value) {
        Ok(proto::ScrollDeliveryCandidate::AxScroll) => auv_driver::ScrollDeliveryCandidate::AxScroll,
        Ok(proto::ScrollDeliveryCandidate::WindowTargetedWheel) => auv_driver::ScrollDeliveryCandidate::WindowTargetedWheel,
        Ok(proto::ScrollDeliveryCandidate::WindowTargetedKeyboardScroll) => {
          auv_driver::ScrollDeliveryCandidate::WindowTargetedKeyboardScroll
        }
        Ok(proto::ScrollDeliveryCandidate::ForegroundHid) => auv_driver::ScrollDeliveryCandidate::ForegroundHid,
        Ok(proto::ScrollDeliveryCandidate::Unspecified) | Err(_) => {
          return Err(Status::invalid_argument("options.delivery_candidates contains an unknown candidate"));
        }
      };
      if candidates.contains(&candidate) {
        return Err(Status::invalid_argument("options.delivery_candidates must not repeat a candidate"));
      }
      candidates.push(candidate);
    }
    delivery_strategy = auv_driver::ScrollDeliveryStrategy { candidates };
  }
  Ok(auv_driver::ScrollOptions {
    policy: input_policy_from_proto(options.policy)?,
    delivery_strategy,
    settle: duration_from_proto(options.settle, std::time::Duration::ZERO, "options.settle")?,
  })
}

/// A global click has no target window, so it must not carry window delivery
/// options the driver would silently ignore.
fn global_click_options_from_proto(options: Option<proto::ClickOptions>) -> Result<auv_driver::ClickOptions, Status> {
  let options = options.unwrap_or_default();
  if options.policy != proto::InputPolicy::Unspecified as i32 {
    return Err(Status::invalid_argument("options.policy requires a target window; omit it for a screen or display position"));
  }
  if options.window_strategy != proto::WindowClickStrategy::Unspecified as i32 {
    return Err(Status::invalid_argument("options.window_strategy requires a target window; omit it for a screen or display position"));
  }
  click_options_from_proto(Some(options))
}

fn mouse_button_from_proto(value: i32) -> Result<auv_driver::MouseButton, Status> {
  match proto::MouseButton::try_from(value) {
    Ok(proto::MouseButton::Unspecified | proto::MouseButton::Left) => Ok(auv_driver::MouseButton::Left),
    Ok(proto::MouseButton::Right) => Ok(auv_driver::MouseButton::Right),
    Ok(proto::MouseButton::Middle) => Ok(auv_driver::MouseButton::Middle),
    Err(_) => Err(Status::invalid_argument("options.button is unknown")),
  }
}

fn click_modifiers_from_proto(value: Option<proto::ClickModifiers>) -> auv_driver::ClickModifiers {
  let value = value.unwrap_or_default();
  auv_driver::ClickModifiers {
    shift: value.shift,
    control: value.control,
    alt: value.alt,
    meta: value.meta,
  }
}

fn click_from_proto(click: Option<proto::Click>) -> Result<auv_driver::Click, Status> {
  Ok(match click {
    None => auv_driver::Click::Single,
    Some(click) => {
      if click.count == 0 || click.count > u32::from(u8::MAX) {
        return Err(Status::invalid_argument("options.click.count must be in [1, 255]"));
      }
      match click.count {
        1 => {
          let interval = duration_from_proto(click.interval, std::time::Duration::ZERO, "options.click.interval")?;
          if !interval.is_zero() {
            return Err(Status::invalid_argument("options.click.interval must be absent or zero for a single click"));
          }
          auv_driver::Click::Single
        }
        2 => {
          let interval = repeated_click_interval(click.interval)?;
          auv_driver::Click::Double { interval }
        }
        count => {
          let interval = repeated_click_interval(click.interval)?;
          auv_driver::Click::Repeated {
            count: u8::try_from(count).expect("validated click count fits u8"),
            interval,
          }
        }
      }
    }
  })
}

fn type_text_options_from_proto(options: Option<proto::TypeTextOptions>) -> Result<auv_driver::TypeTextOptions, Status> {
  let Some(options) = options else {
    return Ok(auv_driver::TypeTextOptions::default());
  };
  Ok(auv_driver::TypeTextOptions {
    policy: input_policy_from_proto(options.policy)?,
    replace_existing: options.replace_existing,
    submit: match proto::TextSubmit::try_from(options.submit) {
      Ok(proto::TextSubmit::Unspecified | proto::TextSubmit::None) => auv_driver::TextSubmit::No,
      Ok(proto::TextSubmit::Return) => auv_driver::TextSubmit::Return,
      Ok(proto::TextSubmit::Search) => auv_driver::TextSubmit::Search,
      Ok(proto::TextSubmit::Done) => auv_driver::TextSubmit::Done,
      Ok(proto::TextSubmit::Go) => auv_driver::TextSubmit::Go,
      Err(_) => return Err(Status::invalid_argument("options.submit is unknown")),
    },
    inter_char_delay: duration_from_proto(
      options.inter_char_delay,
      auv_driver::TypeTextOptions::default().inter_char_delay,
      "options.inter_char_delay",
    )?,
    allow_clipboard_fallback: options.allow_clipboard_fallback,
    settle: duration_from_proto(options.settle, std::time::Duration::ZERO, "options.settle")?,
  })
}

fn paste_text_options_from_proto(text: String, options: Option<proto::PasteTextOptions>) -> Result<auv_driver::PasteTextOptions, Status> {
  if text.is_empty() {
    return Err(Status::invalid_argument("text is required"));
  }
  let options = options.ok_or_else(|| Status::invalid_argument("options are required"))?;
  let submit = match proto::TextSubmit::try_from(options.submit) {
    Ok(proto::TextSubmit::Unspecified | proto::TextSubmit::None) => auv_driver::TextSubmit::No,
    Ok(proto::TextSubmit::Return) => auv_driver::TextSubmit::Return,
    Ok(proto::TextSubmit::Search) => auv_driver::TextSubmit::Search,
    Ok(proto::TextSubmit::Done) => auv_driver::TextSubmit::Done,
    Ok(proto::TextSubmit::Go) => auv_driver::TextSubmit::Go,
    Err(_) => return Err(Status::invalid_argument("options.submit is unknown")),
  };
  Ok(auv_driver::PasteTextOptions {
    text,
    replace_existing: options.replace_existing,
    submit,
    settle: duration_from_proto(options.settle, std::time::Duration::ZERO, "options.settle")?,
  })
}

fn input_policy_from_proto(policy: i32) -> Result<auv_driver::InputPolicy, Status> {
  match proto::InputPolicy::try_from(policy) {
    Ok(proto::InputPolicy::Unspecified | proto::InputPolicy::BackgroundPreferred) => Ok(auv_driver::InputPolicy::BackgroundPreferred),
    Ok(proto::InputPolicy::BackgroundOnly) => Ok(auv_driver::InputPolicy::BackgroundOnly),
    Ok(proto::InputPolicy::ForegroundPreferred) => Ok(auv_driver::InputPolicy::ForegroundPreferred),
    Err(_) => Err(Status::invalid_argument("options.policy is unknown")),
  }
}

// Held keys default to foreground because an absent target/policy must never
// silently select a background route or imply a target that was not supplied.
fn held_key_policy_from_proto(policy: i32) -> Result<auv_driver::InputPolicy, Status> {
  if policy == proto::InputPolicy::Unspecified as i32 {
    Ok(auv_driver::InputPolicy::ForegroundPreferred)
  } else {
    input_policy_from_proto(policy)
  }
}

/// Absence uses `Click::DEFAULT_INTERVAL`; an explicit interval must be positive.
fn repeated_click_interval(value: Option<prost_types::Duration>) -> Result<std::time::Duration, Status> {
  let Some(value) = value else {
    return Ok(auv_driver::Click::DEFAULT_INTERVAL);
  };
  let duration = duration_from_proto(Some(value), std::time::Duration::ZERO, "options.click.interval")?;
  if duration.is_zero() {
    return Err(Status::invalid_argument("options.click.interval must be positive"));
  }
  Ok(duration)
}

fn duration_from_proto(
  value: Option<prost_types::Duration>,
  default: std::time::Duration,
  field: &'static str,
) -> Result<std::time::Duration, Status> {
  let Some(value) = value else {
    return Ok(default);
  };
  if value.seconds < 0 || value.nanos < 0 || value.nanos >= 1_000_000_000 {
    return Err(Status::invalid_argument(format!("{field} must be a non-negative protobuf Duration")));
  }
  Ok(std::time::Duration::new(
    u64::try_from(value.seconds).expect("validated seconds are non-negative"),
    u32::try_from(value.nanos).expect("validated nanos fit u32"),
  ))
}

fn input_action_to_proto(action: auv_driver::InputActionResult) -> Result<proto::InputActionResult, Status> {
  auv::client::runner::input_action_result_to_proto(action)
    .map_err(|error| Status::internal(format!("driver returned invalid InputActionResult: {error}")))
}

#[tonic::async_trait]
impl TextService for LocalTextService {
  async fn recognize_text(&self, request: Request<proto::RecognizeTextRequest>) -> Result<Response<proto::RecognizeTextResponse>, Status> {
    let request = request.into_inner();
    // Results for a held capture are cached on its pixels: OCR is the costly
    // step, and agents often read the same capture again with the same region.
    // TODO(capture-store-find-text-seed): FindWindowText/FindDisplayText run a
    // full recognition on the capture they store but do not seed this cache;
    // the drivers expose only find-text there. Seed it once a shared
    // recognition -> matches helper replaces the per-platform copies.
    let cache_key = RecognitionKey::new(
      RegionKey::new(request.region.as_ref(), request.screen_region.as_ref()),
      &request.custom_words,
      &request.recognition_languages,
    );
    let (capture, cached_as) = match request.source {
      Some(proto::recognize_text_request::Source::CaptureRef(reference)) => {
        if let Some(cached) = self.captures.recognition(&reference.capture_id, &cache_key) {
          return Ok(Response::new(recognition_to_proto(auv_driver::TextRecognition::clone(&cached))));
        }
        let id = reference.capture_id.clone();
        (stored_capture(&self.captures, reference)?, Some(id))
      }
      Some(proto::recognize_text_request::Source::Image(frame)) => (std::sync::Arc::new(image_frame_from_proto(frame)?), None),
      None => return Err(Status::invalid_argument("capture_ref or image is required")),
    };
    let region = image_region_from_proto(request.region, request.screen_region, capture.bounds)?;
    let recognition = self
      .session
      .vision()
      .recognize_text_in_capture_with_options(&capture, region, recognition_options(request.custom_words, request.recognition_languages))
      .map_err(driver_status)?;
    if let Some(id) = cached_as {
      self.captures.remember_recognition(&id, cache_key, recognition.clone());
    }
    Ok(Response::new(recognition_to_proto(recognition)))
  }
}

fn recognition_options(custom_words: Vec<String>, recognition_languages: Vec<String>) -> auv_driver::TextRecognitionOptions {
  auv_driver::TextRecognitionOptions {
    custom_words,
    recognition_languages: (!recognition_languages.is_empty()).then_some(recognition_languages),
  }
}

fn recognition_to_proto(recognition: auv_driver::TextRecognition) -> proto::RecognizeTextResponse {
  proto::RecognizeTextResponse {
    origin: recognition.origin.map(position_to_proto),
    text: recognition.text,
    regions: recognition
      .regions
      .into_iter()
      .map(|region| proto::RecognizedText {
        text: region.text,
        bounds: Some(rect_to_proto(region.bounds)),
        confidence: region.confidence,
      })
      .collect(),
  }
}

/// The stored capture a reference names, or NOT_FOUND once it left the store.
fn stored_capture(captures: &CaptureStore, reference: proto::CaptureRef) -> Result<std::sync::Arc<auv_driver::Capture>, Status> {
  if reference.capture_id.trim().is_empty() {
    return Err(Status::invalid_argument("capture_id is required"));
  }
  captures.get(&reference.capture_id).ok_or_else(|| {
    Status::not_found(format!(
      "capture {} was not found: it was evicted, expired, or produced by another Runner; capture again",
      reference.capture_id
    ))
  })
}

// NOTICE(capture-jpeg-quality): quality 85 keeps UI text legible. On
// macOS captures (2026-10-07) it was 0.2–0.8x the PNG size for UI and
// ~0.16x for photo-heavy screens; lossless WebP matched it on UI. A
// request field can follow if callers need another quality.
const CAPTURE_JPEG_QUALITY: u8 = 85;

/// Crops, bounds and encodes a stored capture's pixels for `GetCaptureImage`.
fn capture_image_to_proto(
  capture: &auv_driver::Capture,
  region: auv_driver::RelativeRect,
  max_size: Option<auv_api_proto::auv::api::image::v1::PixelSize>,
  encoding: auv_api_proto::auv::api::image::v1::ImageEncoding,
) -> Result<proto::GetCaptureImageResponse, Status> {
  use auv_api_proto::auv::api::image::v1 as image_proto;
  use image::ImageEncoder as _;
  use std::borrow::Cow;
  let (width, height) = capture.image.dimensions();
  // Region edges round outward so a crop never loses a partly covered pixel.
  let left = ((region.x * f64::from(width)).floor() as u32).min(width.saturating_sub(1));
  let top = ((region.y * f64::from(height)).floor() as u32).min(height.saturating_sub(1));
  let right = (((region.x + region.width) * f64::from(width)).ceil() as u32).clamp(left + 1, width);
  let bottom = (((region.y + region.height) * f64::from(height)).ceil() as u32).clamp(top + 1, height);
  // A full frame can feed the encoders directly. ImageBuffer permits unused
  // trailing bytes, so only borrow storage that exactly spans the pixels.
  let full = (left, top, right, bottom) == (0, 0, width, height);
  let mut pixels = if full && capture.image.as_raw().len() == width as usize * height as usize * 4 {
    Cow::Borrowed(&capture.image)
  } else {
    Cow::Owned(image::imageops::crop_imm(&capture.image, left, top, right - left, bottom - top).to_image())
  };
  if let Some(max) = max_size.filter(|max| max.width > 0 && max.height > 0) {
    let scale = (f64::from(max.width) / f64::from(pixels.width())).min(f64::from(max.height) / f64::from(pixels.height()));
    if scale < 1.0 {
      let fitted_width = ((f64::from(pixels.width()) * scale).round() as u32).max(1);
      let fitted_height = ((f64::from(pixels.height()) * scale).round() as u32).max(1);
      pixels = Cow::Owned(image::imageops::resize(pixels.as_ref(), fitted_width, fitted_height, image::imageops::FilterType::Triangle));
    }
  }
  let (width, height) = pixels.dimensions();
  let encoded = |encoding: image_proto::ImageEncoding, data: Vec<u8>| proto::GetCaptureImageResponse {
    image: Some(image_proto::EncodedImage {
      encoding: encoding as i32,
      width,
      height,
      data,
    }),
  };
  match encoding {
    image_proto::ImageEncoding::Unspecified | image_proto::ImageEncoding::Rgba => {
      Ok(encoded(image_proto::ImageEncoding::Rgba, pixels.into_owned().into_raw()))
    }
    image_proto::ImageEncoding::Png => {
      let mut data = Vec::new();
      image::codecs::png::PngEncoder::new(&mut data)
        .write_image(pixels.as_raw(), width, height, image::ExtendedColorType::Rgba8)
        .map_err(|error| Status::internal(format!("PNG encoding failed: {error}")))?;
      Ok(encoded(image_proto::ImageEncoding::Png, data))
    }
    image_proto::ImageEncoding::Webp => {
      let mut data = Vec::new();
      image::codecs::webp::WebPEncoder::new_lossless(&mut data)
        .write_image(pixels.as_raw(), width, height, image::ExtendedColorType::Rgba8)
        .map_err(|error| Status::internal(format!("WebP encoding failed: {error}")))?;
      Ok(encoded(image_proto::ImageEncoding::Webp, data))
    }
    image_proto::ImageEncoding::Jpeg => {
      #[cfg(feature = "turbojpeg")]
      {
        // Borrow the packed RGBA directly. Keep 4:4:4 for colored text and
        // copy only the compressed bytes into the protobuf-owned buffer.
        let input = turbojpeg::Image {
          pixels: pixels.as_raw().as_slice(),
          width: width as usize,
          height: height as usize,
          pitch: width as usize * 4,
          format: turbojpeg::PixelFormat::RGBA,
        };
        match turbojpeg::compress(input, i32::from(CAPTURE_JPEG_QUALITY), turbojpeg::Subsamp::None) {
          Ok(jpeg) => return Ok(encoded(image_proto::ImageEncoding::Jpeg, jpeg.to_vec())),
          Err(error) => tracing::warn!(%error, "TurboJPEG failed, retrying with the Rust JPEG encoder"),
        }
      }
      // encode_image discards alpha per block, avoiding a frame-sized RGB copy.
      let mut data = Vec::new();
      image::codecs::jpeg::JpegEncoder::new_with_quality(&mut data, CAPTURE_JPEG_QUALITY)
        .encode_image(pixels.as_ref())
        .map_err(|error| Status::internal(format!("JPEG encoding failed: {error}")))?;
      Ok(encoded(image_proto::ImageEncoding::Jpeg, data))
    }
  }
}

/// A caller-owned image with its pixels, validated.
fn image_frame_from_proto(frame: proto::ImageFrame) -> Result<auv_driver::Capture, Status> {
  let image = frame.image.ok_or_else(|| Status::invalid_argument("image.image is required"))?;
  let expected = usize::try_from(image.width)
    .ok()
    .and_then(|width| usize::try_from(image.height).ok().and_then(|height| width.checked_mul(height)))
    .and_then(|pixels| pixels.checked_mul(4))
    .ok_or_else(|| Status::invalid_argument("image.image dimensions overflow"))?;
  if image.data.len() != expected {
    return Err(Status::invalid_argument(format!(
      "image.image.data has {} bytes; expected {expected} for {}x{} RGBA8",
      image.data.len(),
      image.width,
      image.height
    )));
  }
  let image = image::RgbaImage::from_raw(image.width, image.height, image.data)
    .ok_or_else(|| Status::invalid_argument("image.image is not valid RGBA8"))?;
  let bounds = rect_from_proto(frame.bounds.ok_or_else(|| Status::invalid_argument("image.bounds is required"))?, "image.bounds")?;
  if !frame.scale_factor.is_finite() || frame.scale_factor <= 0.0 {
    return Err(Status::invalid_argument("image.scale_factor must be finite and positive"));
  }
  Ok(auv_driver::Capture {
    origin: frame.origin.map(position_from_proto).transpose()?,
    image,
    bounds,
    scale_factor: frame.scale_factor,
    backend: frame.backend,
    fallback_reason: frame.fallback_reason,
  })
}

/// The part of an image a request names: `region` as fractions of the image,
/// or `screen_region` in logical screen coordinates, clipped to the image's
/// screen `bounds`. Neither means the whole image.
fn image_region_from_proto(
  region: Option<auv_api_proto::auv::api::image::v1::RelativeRect>,
  screen_region: Option<proto::ScreenRect>,
  bounds: auv_driver::Rect,
) -> Result<auv_driver::RelativeRect, Status> {
  let Some(screen_region) = screen_region else {
    return relative_rect_from_proto(region);
  };
  if region.is_some() {
    return Err(Status::invalid_argument("region and screen_region are exclusive"));
  }
  let area = rect_from_proto(screen_region, "screen_region")?;
  if bounds.size.width <= 0.0 || bounds.size.height <= 0.0 {
    return Err(Status::invalid_argument("screen_region needs an image with screen bounds"));
  }
  let left = area.origin.x.max(bounds.origin.x);
  let top = area.origin.y.max(bounds.origin.y);
  let right = (area.origin.x + area.size.width).min(bounds.origin.x + bounds.size.width);
  let bottom = (area.origin.y + area.size.height).min(bounds.origin.y + bounds.size.height);
  if right <= left || bottom <= top {
    return Err(Status::invalid_argument("screen_region does not overlap the image"));
  }
  Ok(auv_driver::RelativeRect::new(
    (left - bounds.origin.x) / bounds.size.width,
    (top - bounds.origin.y) / bounds.size.height,
    (right - left) / bounds.size.width,
    (bottom - top) / bounds.size.height,
  ))
}

fn relative_rect_from_proto(region: Option<auv_api_proto::auv::api::image::v1::RelativeRect>) -> Result<auv_driver::RelativeRect, Status> {
  let Some(region) = region else {
    return Ok(auv_driver::RelativeRect::new(0.0, 0.0, 1.0, 1.0));
  };
  let region = auv_driver::RelativeRect::new(region.x, region.y, region.width, region.height);
  if !region.is_normalized() {
    return Err(Status::invalid_argument("region must be a finite, positive rectangle inside normalized image bounds"));
  }
  Ok(region)
}

pub(super) fn rect_from_proto(rect: proto::ScreenRect, field: &'static str) -> Result<auv_driver::Rect, Status> {
  let values = [rect.x, rect.y, rect.width, rect.height];
  if values.iter().any(|value| !value.is_finite()) || rect.width <= 0.0 || rect.height <= 0.0 {
    return Err(Status::invalid_argument(format!("{field} must be finite with positive width and height")));
  }
  Ok(auv_driver::Rect::new(rect.x, rect.y, rect.width, rect.height))
}

fn rect_to_proto(rect: auv_driver::Rect) -> proto::ScreenRect {
  proto::ScreenRect {
    x: rect.origin.x,
    y: rect.origin.y,
    width: rect.size.width,
    height: rect.size.height,
  }
}

#[tonic::async_trait]
impl CaptureService for LocalCaptureService {
  async fn get_capture_image(
    &self,
    request: Request<proto::GetCaptureImageRequest>,
  ) -> Result<Response<proto::GetCaptureImageResponse>, Status> {
    use auv_api_proto::auv::api::image::v1::ImageEncoding;
    let request = request.into_inner();
    let reference = request.capture.ok_or_else(|| Status::invalid_argument("capture is required"))?;
    let encoding =
      ImageEncoding::try_from(request.encoding).map_err(|_| Status::invalid_argument("encoding is not a known ImageEncoding"))?;
    // Encoded and resized images are cached on the capture's pixels, keyed by
    // the region as requested. Raw RGBA is not: unresized it would duplicate
    // the pixels themselves.
    let max_size = request.max_size.filter(|size| size.width > 0 && size.height > 0);
    let cacheable = !matches!(encoding, ImageEncoding::Unspecified | ImageEncoding::Rgba) || max_size.is_some();
    let cache_key = ImageKey::new(
      RegionKey::new(request.region.as_ref(), request.screen_region.as_ref()),
      max_size.map(|size| (size.width, size.height)),
      encoding as i32,
    );
    if cacheable && let Some(cached) = self.captures.image(&reference.capture_id, &cache_key) {
      return Ok(Response::new(proto::GetCaptureImageResponse {
        image: Some(auv_api_proto::auv::api::image::v1::EncodedImage::clone(&cached)),
      }));
    }
    let id = reference.capture_id.clone();
    let capture = stored_capture(&self.captures, reference)?;
    let region = image_region_from_proto(request.region, request.screen_region, capture.bounds)?;
    // Encoding a Retina capture takes long enough to stall the current-thread
    // Runner runtime, so it runs on the blocking pool.
    let response = tokio::task::spawn_blocking(move || capture_image_to_proto(&capture, region, max_size, encoding))
      .await
      .map_err(|error| Status::internal(format!("capture image task failed: {error}")))??;
    if cacheable && let Some(image) = &response.image {
      self.captures.remember_image(&id, cache_key, image.clone());
    }
    Ok(Response::new(response))
  }
}

pub(super) fn capture_resolution_from_proto(value: i32) -> Result<auv_driver::CaptureResolution, Status> {
  match proto::CaptureResolution::try_from(value) {
    Ok(proto::CaptureResolution::Unspecified | proto::CaptureResolution::Native) => Ok(auv_driver::CaptureResolution::Native),
    Ok(proto::CaptureResolution::Logical) => Ok(auv_driver::CaptureResolution::Logical),
    Err(_) => Err(Status::invalid_argument("resolution is not a known CaptureResolution")),
  }
}

/// The caller's bound on the age of a stream frame a capture may answer
/// with; see "Capture on stream" in `docs/TERMS_AND_CONCEPTS.md`.
fn max_stream_frame_age_from_proto(age: Option<prost_types::Duration>) -> Result<Option<std::time::Duration>, Status> {
  age
    .map(|age| std::time::Duration::try_from(age).map_err(|_| Status::invalid_argument("max_stream_frame_age must be non-negative")))
    .transpose()
}

pub(super) fn display_selector_from_proto(selector: Option<proto::DisplaySelector>) -> Result<Option<String>, Status> {
  match selector.and_then(|selector| selector.selector) {
    None => Ok(None),
    Some(proto::display_selector::Selector::Display(display)) if !display.display_id.trim().is_empty() => Ok(Some(display.display_id)),
    Some(proto::display_selector::Selector::Name(name)) if !name.trim().is_empty() => Ok(Some(name)),
    _ => Err(Status::invalid_argument("display selector must contain a non-empty display id or name")),
  }
}

#[tonic::async_trait]
impl WindowService for LocalWindowService {
  async fn list_windows(&self, request: Request<proto::ListWindowsRequest>) -> Result<Response<proto::ListWindowsResponse>, Status> {
    let request = request.into_inner();
    let filter = auv_driver::WindowListFilter {
      exclude_minimized: request.exclude_minimized,
      exclude_other_desktops: request.exclude_other_desktops,
    };
    let windows =
      self.session.window().list().map_err(driver_status)?.into_iter().filter(|window| filter.keeps(window)).map(window_to_proto).collect();
    Ok(Response::new(proto::ListWindowsResponse { windows }))
  }

  async fn get_window(&self, request: Request<proto::GetWindowRequest>) -> Result<Response<proto::GetWindowResponse>, Status> {
    let window =
      resolve_window_ref(&self.session, request.into_inner().window.ok_or_else(|| Status::invalid_argument("window is required"))?)?;
    Ok(Response::new(proto::GetWindowResponse {
      window: Some(window_to_proto(window)),
    }))
  }

  async fn set_window_frame(
    &self,
    request: Request<proto::SetWindowFrameRequest>,
  ) -> Result<Response<proto::SetWindowFrameResponse>, Status> {
    let request = request.into_inner();
    let origin = request.origin.map(|origin| auv_driver::Point::new(origin.x, origin.y));
    let size = request.size.map(|size| auv_driver::Size::new(size.width, size.height));
    if origin.is_none() && size.is_none() {
      return Err(Status::invalid_argument("SetWindowFrame needs an origin, a size, or both"));
    }
    let window = resolve_window_ref(&self.session, request.window.ok_or_else(|| Status::invalid_argument("window is required"))?)?;
    let session = self.session.clone();
    let result = run_input_blocking(move || session.window().set_frame(&window, origin, size, Default::default())).await?;
    Ok(Response::new(proto::SetWindowFrameResponse {
      result: Some(auv::protocol::window::encode_mutation_result(result)),
    }))
  }

  async fn set_window_state(
    &self,
    request: Request<proto::SetWindowStateRequest>,
  ) -> Result<Response<proto::SetWindowStateResponse>, Status> {
    let request = request.into_inner();
    let state = auv::protocol::window::decode_state_target(request.state)
      .ok_or_else(|| Status::invalid_argument("state must be NORMAL, MINIMIZED or MAXIMIZED"))?;
    let window = resolve_window_ref(&self.session, request.window.ok_or_else(|| Status::invalid_argument("window is required"))?)?;
    let session = self.session.clone();
    let result = run_input_blocking(move || session.window().set_state(&window, state, Default::default())).await?;
    Ok(Response::new(proto::SetWindowStateResponse {
      result: Some(auv::protocol::window::encode_mutation_result(result)),
    }))
  }

  async fn focus_window(&self, request: Request<proto::FocusWindowRequest>) -> Result<Response<proto::FocusWindowResponse>, Status> {
    let window =
      resolve_window_ref(&self.session, request.into_inner().window.ok_or_else(|| Status::invalid_argument("window is required"))?)?;
    let session = self.session.clone();
    let result = run_input_blocking(move || session.window().focus(&window, Default::default())).await?;
    Ok(Response::new(proto::FocusWindowResponse {
      result: Some(auv::protocol::window::encode_mutation_result(result)),
    }))
  }

  async fn resolve_window(&self, request: Request<proto::ResolveWindowRequest>) -> Result<Response<proto::ResolveWindowResponse>, Status> {
    let selector = selector_from_proto(request.into_inner().selector.ok_or_else(|| Status::invalid_argument("selector is required"))?)?;
    let window = self.session.window().resolve(selector).map_err(driver_status)?;
    Ok(Response::new(proto::ResolveWindowResponse {
      window: Some(window_to_proto(window)),
    }))
  }

  async fn capture_window(&self, request: Request<proto::CaptureWindowRequest>) -> Result<Response<proto::CaptureWindowResponse>, Status> {
    let request = request.into_inner();
    let window = resolve_window_ref(&self.session, request.window.ok_or_else(|| Status::invalid_argument("window is required"))?)?;
    let resolution = capture_resolution_from_proto(request.resolution)?;
    let max_stream_frame_age = max_stream_frame_age_from_proto(request.max_stream_frame_age)?;
    // A capture stream of this window answers first; see "Capture on stream"
    // in docs/TERMS_AND_CONCEPTS.md.
    let capture = match self.streams.capture_window(&window, resolution, max_stream_frame_age).await {
      StreamAnswer::Frame(capture) => capture,
      // No open stream is not a fallback; see `Streams::capture`.
      unanswered => {
        let options = auv_driver::CaptureOptions {
          resolution,
          ..Default::default()
        };
        let capture = self.session.window().capture_with(&window, options).map_err(driver_status)?;
        let mut capture = stored_capture_to_proto(&self.captures, capture);
        capture.stream_fallback = unanswered.into_fallback();
        capture
      }
    };
    record_stored_capture(&self.captures, &capture, "auv.driver.window_capture");
    Ok(Response::new(proto::CaptureWindowResponse {
      window: Some(window_to_proto(window)),
      capture: Some(capture),
    }))
  }

  async fn find_window_text(
    &self,
    request: Request<proto::FindWindowTextRequest>,
  ) -> Result<Response<proto::FindWindowTextResponse>, Status> {
    let request = request.into_inner();
    if request.query.trim().is_empty() {
      return Err(Status::invalid_argument("query is required"));
    }
    let window = resolve_window_ref(&self.session, request.window.ok_or_else(|| Status::invalid_argument("window is required"))?)?;
    let capture = self.session.window().capture(&window).map_err(driver_status)?;
    let region = image_region_from_proto(request.region, request.screen_region, capture.bounds)?;
    let matches = self
      .session
      .vision()
      .find_text_in_capture_with_options(
        &capture,
        &request.query,
        region,
        recognition_options(request.custom_words, request.recognition_languages),
      )
      .map_err(driver_status)?;
    Ok(Response::new(proto::FindWindowTextResponse {
      window: Some(window_to_proto(window)),
      matches: matches
        .matches
        .into_iter()
        .map(|matched| proto::TextMatch {
          text: matched.text,
          bounds: Some(rect_to_proto(matched.bounds)),
          confidence: matched.confidence,
        })
        .collect(),
      capture: Some(stored_capture_to_proto(&self.captures, capture)),
    }))
  }

  type ScrollWindowWithMotionStream = Pin<Box<dyn Stream<Item = Result<proto::ScrollWindowWithMotionResponse, Status>> + Send>>;

  type StreamWindowScrollStream = Pin<Box<dyn Stream<Item = Result<proto::StreamWindowScrollResponse, Status>> + Send>>;

  type ScrollWindowUntilStream = Pin<Box<dyn Stream<Item = Result<proto::ScrollWindowUntilResponse, Status>> + Send>>;

  async fn scroll_window(&self, request: Request<proto::ScrollWindowRequest>) -> Result<Response<proto::ScrollWindowResponse>, Status> {
    let request = request.into_inner();
    let window_ref = request.window.ok_or_else(|| Status::invalid_argument("window is required"))?;
    let position = position_from_proto(request.point.ok_or_else(|| Status::invalid_argument("point is required"))?)?;
    let scroll = scroll_from_proto(request.scroll)?;
    let options = scroll_options_from_proto(request.options)?;
    let window = resolve_window_ref(&self.session, window_ref)?;
    let point = window_point_for_position(&window, &position, |id| display_origin(&self.session, id))?;
    require_point_inside_window(&window, point)?;
    let session = self.session.clone();
    let target = window.clone();
    let action = run_input_blocking(move || session.window().scroll(&target, point, scroll, options)).await?;
    Ok(Response::new(proto::ScrollWindowResponse {
      window: Some(window_to_proto(window)),
      point: Some(window_point_to_proto(point)),
      scroll: Some(proto::Scroll {
        delta_x: scroll.delta_x,
        delta_y: scroll.delta_y,
      }),
      action: Some(input_action_to_proto(action)?),
    }))
  }

  async fn scroll_window_with_motion(
    &self,
    request: Request<proto::ScrollWindowWithMotionRequest>,
  ) -> Result<Response<Self::ScrollWindowWithMotionStream>, Status> {
    let request = request.into_inner();
    let window_ref = request.window.ok_or_else(|| Status::invalid_argument("window is required"))?;
    let position = position_from_proto(request.point.ok_or_else(|| Status::invalid_argument("point is required"))?)?;
    let motion = scroll_motion_from_proto(request.motion)?;
    let options = scroll_options_from_proto(request.options)?;
    let schedule = motion.schedule().map_err(driver_status)?;
    let window = resolve_window_ref(&self.session, window_ref)?;
    let point = window_point_for_position(&window, &position, |id| display_origin(&self.session, id))?;
    require_point_inside_window(&window, point)?;
    let started = proto::ScrollMotionStarted {
      window: Some(window_to_proto(window.clone())),
      point: Some(window_point_to_proto(point)),
      planned_sample_count: schedule.len(),
      duration: Some(duration_to_proto(schedule.duration())),
    };
    let (sender, receiver) = tokio::sync::mpsc::channel(1);
    let session = self.session.clone();
    tokio::spawn(async move {
      let disconnected = sender.clone();
      let operation = relay_scroll_motion(session, window, point, motion, options, started, sender);
      tokio::select! {
        _ = disconnected.closed() => {},
        _ = operation => {},
      }
    });
    Ok(Response::new(Box::pin(ReceiverStream::new(receiver))))
  }

  async fn stream_window_scroll(
    &self,
    request: Request<tonic::Streaming<proto::StreamWindowScrollRequest>>,
  ) -> Result<Response<Self::StreamWindowScrollStream>, Status> {
    use proto::stream_window_scroll_request::Event;
    let mut requests = request.into_inner();
    let begin = match requests.next().await.transpose()?.and_then(|request| request.event) {
      Some(Event::Begin(begin)) => begin,
      _ => return Err(Status::invalid_argument("begin must be the first StreamWindowScroll event")),
    };
    let window_ref = begin.window.ok_or_else(|| Status::invalid_argument("begin.window is required"))?;
    let position = position_from_proto(begin.point.ok_or_else(|| Status::invalid_argument("begin.point is required"))?)?;
    let options = scroll_options_from_proto(begin.options)?;
    let stream_options = auv_driver::ScrollStreamOptions {
      sample_rate_hz: begin.sample_rate_hz,
      max_acceleration: begin.max_acceleration,
      lease: duration_from_proto(
        Some(begin.lease.ok_or_else(|| Status::invalid_argument("begin.lease is required"))?),
        std::time::Duration::ZERO,
        "begin.lease",
      )?,
    };
    stream_options.validate().map_err(driver_status)?;
    let window = resolve_window_ref(&self.session, window_ref)?;
    let point = window_point_for_position(&window, &position, |id| display_origin(&self.session, id))?;
    require_point_inside_window(&window, point)?;
    let (sender, receiver) = tokio::sync::mpsc::channel(1);
    let session = self.session.clone();
    tokio::spawn(async move {
      let disconnected = sender.clone();
      let operation = relay_scroll_stream(session, window, point, stream_options, options, requests, sender);
      tokio::select! {
        _ = disconnected.closed() => {},
        _ = operation => {},
      }
    });
    Ok(Response::new(Box::pin(ReceiverStream::new(receiver))))
  }

  async fn scroll_window_until(
    &self,
    request: Request<tonic::Streaming<proto::ScrollWindowUntilRequest>>,
  ) -> Result<Response<Self::ScrollWindowUntilStream>, Status> {
    use proto::scroll_window_until_request::Event;
    let mut requests = request.into_inner();
    let begin = match requests.next().await.transpose()?.and_then(|request| request.event) {
      Some(Event::Begin(begin)) => begin,
      _ => return Err(Status::invalid_argument("begin must be the first ScrollUntil event")),
    };
    let window_ref = begin.window.clone().ok_or_else(|| Status::invalid_argument("begin.window is required"))?;
    let position = position_from_proto(begin.point.clone().ok_or_else(|| Status::invalid_argument("begin.point is required"))?)?;
    let options = scroll_options_from_proto(begin.options.clone())?;
    let await_decisions = begin.await_decisions;
    let until = scroll_until_request_from_proto(begin)?;
    until.validate().map_err(driver_status)?;
    let window = resolve_window_ref(&self.session, window_ref)?;
    let point = window_point_for_position(&window, &position, |id| display_origin(&self.session, id))?;
    require_point_inside_window(&window, point)?;
    let (sender, receiver) = tokio::sync::mpsc::channel(1);
    let session = self.session.clone();
    let captures = self.captures.clone();
    tokio::spawn(async move {
      let disconnected = sender.clone();
      let operation = relay_scroll_until(session, window, point, options, until, await_decisions, captures, requests, sender);
      tokio::select! {
        _ = disconnected.closed() => {},
        _ = operation => {},
      }
    });
    Ok(Response::new(Box::pin(ReceiverStream::new(receiver))))
  }
}

fn selector_from_proto(selector: proto::WindowSelector) -> Result<auv_driver::WindowSelector, Status> {
  let app = match selector.application {
    Some(proto::window_selector::Application::ApplicationId(value)) if !value.trim().is_empty() => auv_driver::AppSelector {
      id: Some(auv_driver::TextMatcher::Exact(value)),
      ..Default::default()
    },
    Some(proto::window_selector::Application::ApplicationName(value)) if !value.trim().is_empty() => auv_driver::AppSelector {
      name: Some(auv_driver::TextMatcher::Exact(value)),
      ..Default::default()
    },
    Some(proto::window_selector::Application::ProcessId(value)) if value > 0 => auv_driver::AppSelector {
      process_id: Some(value),
      ..Default::default()
    },
    Some(proto::window_selector::Application::FrontmostApplication(true)) => auv_driver::AppSelector {
      frontmost: true,
      ..Default::default()
    },
    _ => return Err(Status::invalid_argument("selector.application must identify an application")),
  };
  let mut result = auv_driver::WindowSelector {
    app: Some(app),
    ..Default::default()
  };
  match selector.window {
    Some(proto::window_selector::Window::TitleExact(value)) if !value.trim().is_empty() => {
      result.title = Some(auv_driver::TextMatcher::Exact(value));
    }
    Some(proto::window_selector::Window::TitleContains(value)) if !value.trim().is_empty() => {
      result.title = Some(auv_driver::TextMatcher::Contains(value));
    }
    Some(proto::window_selector::Window::MainVisible(true)) => result.main_visible = true,
    _ => return Err(Status::invalid_argument("selector.window must identify a window")),
  }
  Ok(result)
}

fn window_to_proto(window: auv_driver::Window) -> proto::Window {
  auv::protocol::window::encode(window)
}

fn display_to_proto(display: auv_driver::Display) -> proto::Display {
  proto::Display {
    display_id: display.id,
    name: display.name,
    frame: Some(proto::ScreenRect {
      x: display.frame.origin.x,
      y: display.frame.origin.y,
      width: display.frame.size.width,
      height: display.frame.size.height,
    }),
    scale_factor: display.scale_factor,
    primary: display.is_primary,
    builtin: display.is_builtin,
  }
}

/// A capture with its pixels, where pixels must travel (frame buffers).
pub(super) fn image_frame_to_proto(capture: auv_driver::Capture) -> proto::ImageFrame {
  proto::ImageFrame {
    origin: capture.origin.map(position_to_proto),
    bounds: Some(proto::ScreenRect {
      x: capture.bounds.origin.x,
      y: capture.bounds.origin.y,
      width: capture.bounds.size.width,
      height: capture.bounds.size.height,
    }),
    scale_factor: capture.scale_factor,
    backend: capture.backend,
    fallback_reason: capture.fallback_reason,
    image: Some(auv_api_proto::auv::api::image::v1::RgbaFrame {
      width: capture.image.width(),
      height: capture.image.height(),
      data: capture.image.into_raw(),
    }),
  }
}

/// Stores a capture and returns its reference and metadata, without pixels
/// (see "Image Payloads" in AGENTS.md).
/// Records a capture this Runner just stored as evidence of the current call.
// TODO(runner-capture-evidence-coverage): captures taken inside text search,
// scroll-until, and recent-frame streams are not recorded yet; their RPCs
// still record the returned references. Add them when a reader needs those
// frames, with a rate bound for streams.
fn record_stored_capture(captures: &CaptureStore, frame: &proto::CapturedFrame, purpose: &'static str) {
  if let Some(reference) = &frame.r#ref {
    super::recording::record_capture(captures, &reference.capture_id, purpose);
  }
}

pub(super) fn stored_capture_to_proto(captures: &CaptureStore, capture: auv_driver::Capture) -> proto::CapturedFrame {
  let mut frame = capture_metadata_to_proto(&capture);
  let stored = captures.insert(capture);
  frame.thumbhash = stored.thumbhash;
  frame.r#ref = Some(proto::CaptureRef {
    capture_id: stored.id,
  });
  frame
}

/// Stores a capture stream frame (see `CaptureStore::insert_stream_frame`)
/// and returns its metadata, reference and preview. The stream fields
/// (`source`, `frame_time`, `stream`) are the caller's.
pub(super) fn stored_stream_frame_to_proto(
  captures: &CaptureStore,
  stream_id: &str,
  frame: &auv_driver::StreamFrame,
) -> auv_driver::DriverResult<proto::CapturedFrame> {
  let stored = captures.insert_stream_frame(stream_id, frame)?;
  let mut captured = capture_metadata_to_proto(&stored.capture);
  captured.thumbhash = stored.stored.thumbhash;
  captured.r#ref = Some(proto::CaptureRef {
    capture_id: stored.stored.id,
  });
  Ok(captured)
}

fn capture_metadata_to_proto(capture: &auv_driver::Capture) -> proto::CapturedFrame {
  proto::CapturedFrame {
    origin: capture.origin.clone().map(position_to_proto),
    bounds: Some(proto::ScreenRect {
      x: capture.bounds.origin.x,
      y: capture.bounds.origin.y,
      width: capture.bounds.size.width,
      height: capture.bounds.size.height,
    }),
    scale_factor: capture.scale_factor,
    backend: capture.backend.clone(),
    fallback_reason: capture.fallback_reason.clone(),
    r#ref: None,
    pixel_size: Some(auv_api_proto::auv::api::image::v1::PixelSize {
      width: capture.image.width(),
      height: capture.image.height(),
    }),
    thumbhash: Vec::new(),
    // Stream captures override these (`capture_stream_service`).
    source: proto::CaptureSource::OneShot as i32,
    frame_time: None,
    stream: None,
    stream_fallback: None,
  }
}

pub(super) fn driver_status(error: auv_driver::DriverError) -> Status {
  let message = error.to_string();
  match error {
    auv_driver::DriverError::InputAction { cause, progress } => {
      let cause = driver_status(*cause);
      let cause = Status::new(cause.code(), message);
      match auv::client::runner::input_action_progress_to_proto(progress) {
        Ok(failure) => auv_api_proto::input_action_failure::status(&cause, failure),
        Err(_) => cause,
      }
    }
    auv_driver::DriverError::Unsupported { .. } => Status::unimplemented(message),
    auv_driver::DriverError::NotFound { .. } => Status::not_found(message),
    auv_driver::DriverError::PermissionDenied { .. } => Status::permission_denied(message),
    auv_driver::DriverError::InvalidInput { .. } => Status::invalid_argument(message),
    auv_driver::DriverError::StaleUiReference { .. }
    | auv_driver::DriverError::RoleMismatch { .. }
    | auv_driver::DriverError::FailedPrecondition { .. } => Status::failed_precondition(message),
    auv_driver::DriverError::Backend { .. } => Status::unavailable(message),
  }
}

#[tonic::async_trait]
impl DisplayService for LocalDisplayService {
  async fn list_displays(&self, _request: Request<proto::ListDisplaysRequest>) -> Result<Response<proto::ListDisplaysResponse>, Status> {
    let observed = self.session.display().list().map_err(driver_status)?;
    let displays = observed.displays.into_iter().map(display_to_proto).collect();
    Ok(Response::new(proto::ListDisplaysResponse { displays }))
  }

  async fn capture_display(
    &self,
    request: Request<proto::CaptureDisplayRequest>,
  ) -> Result<Response<proto::CaptureDisplayResponse>, Status> {
    let request = request.into_inner();
    let display = display_selector_from_proto(request.selector)?;
    let resolution = capture_resolution_from_proto(request.resolution)?;
    let max_stream_frame_age = max_stream_frame_age_from_proto(request.max_stream_frame_age)?;
    // A capture stream of this display answers first; see "Capture on stream"
    // in docs/TERMS_AND_CONCEPTS.md.
    let (display, capture) = match self.streams.capture_display(display.clone(), resolution, max_stream_frame_age).await {
      StreamAnswer::Frame(streamed) => streamed,
      unanswered => {
        let captured = self
          .session
          .display()
          .capture(auv_driver::CaptureOptions {
            display,
            resolution,
            ..Default::default()
          })
          .map_err(driver_status)?;
        let mut capture = stored_capture_to_proto(&self.captures, captured.capture);
        capture.stream_fallback = unanswered.into_fallback();
        (captured.display, capture)
      }
    };
    record_stored_capture(&self.captures, &capture, "auv.driver.display_capture");
    Ok(Response::new(proto::CaptureDisplayResponse {
      display: Some(display_to_proto(display)),
      capture: Some(capture),
    }))
  }

  async fn capture_display_region(
    &self,
    request: Request<proto::CaptureDisplayRegionRequest>,
  ) -> Result<Response<proto::CaptureDisplayRegionResponse>, Status> {
    let request = request.into_inner();
    let display = display_selector_from_proto(request.selector)?;
    let region = rect_from_proto(request.region.ok_or_else(|| Status::invalid_argument("region is required"))?, "region")?;
    let captured = self
      .session
      .display()
      .capture_region(auv_driver::CaptureOptions {
        display,
        region: Some(region),
        resolution: capture_resolution_from_proto(request.resolution)?,
        ..Default::default()
      })
      .map_err(driver_status)?;
    let capture = stored_capture_to_proto(&self.captures, captured.capture);
    record_stored_capture(&self.captures, &capture, "auv.driver.screen_region_capture");
    Ok(Response::new(proto::CaptureDisplayRegionResponse {
      display: Some(display_to_proto(captured.display)),
      capture: Some(capture),
    }))
  }

  async fn find_display_text(
    &self,
    request: Request<proto::FindDisplayTextRequest>,
  ) -> Result<Response<proto::FindDisplayTextResponse>, Status> {
    let request = request.into_inner();
    if request.query.trim().is_empty() {
      return Err(Status::invalid_argument("query is required"));
    }
    let display = display_selector_from_proto(request.selector)?;
    let captured = self
      .session
      .display()
      .capture(auv_driver::CaptureOptions {
        display,
        ..Default::default()
      })
      .map_err(driver_status)?;
    let region = image_region_from_proto(request.region, request.screen_region, captured.capture.bounds)?;
    let matches = self
      .session
      .vision()
      .find_text_in_capture_with_options(
        &captured.capture,
        &request.query,
        region,
        recognition_options(request.custom_words, request.recognition_languages),
      )
      .map_err(driver_status)?;
    Ok(Response::new(proto::FindDisplayTextResponse {
      display: Some(display_to_proto(captured.display)),
      matches: matches
        .matches
        .into_iter()
        .map(|matched| proto::TextMatch {
          text: matched.text,
          bounds: Some(rect_to_proto(matched.bounds)),
          confidence: matched.confidence,
        })
        .collect(),
      capture: Some(stored_capture_to_proto(&self.captures, captured.capture)),
    }))
  }
}

/// Serves the first-party local driver over daemon-owned private IPC.
///
#[cfg(any(unix, windows))]
pub(super) async fn serve_inherited() -> Result<(), String> {
  let (incoming, shutdown) = auv_api_server::runner_transport::inherited_transport()?.into_parts();
  super::recording::install()?;
  let rpc_layer = super::recording::RpcLayer::new()?;

  // Portal restore tokens live in the user's state directory for the direct
  // path and every Runner, so switching between `--no-daemon` and the daemon
  // never asks for portal consent again. `AUV_RUNNER_STATE_ROOT` is not used
  // for them.
  let driver = auv::local::driver(None).map_err(|error| error.to_string())?;
  let session = driver.open_local().map_err(|error| format!("failed to open local driver: {error}"))?;
  let captures = CaptureStore::new(CaptureStoreOptions::from_env());
  // Expiry also runs on inserts and reads; the sweep frees an idle Runner.
  let sweeper = captures.clone();
  tokio::spawn(async move {
    let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
    loop {
      interval.tick().await;
      sweeper.sweep();
    }
  });
  let capture_stream_service = super::capture_stream_service::Service::new(
    std::sync::Arc::new(session.clone()),
    super::capture_stream::StreamOptions::default(),
    captures.clone(),
    // Open stream recording segments live in the Runner state root, which
    // outlives one Runner process, so the next Runner's recovery sweep finds
    // them. A Runner started by hand (no daemon state root) uses the temp
    // directory.
    std::env::var_os(super::STATE_ROOT_ENV).map(std::path::PathBuf::from).unwrap_or_else(|| std::env::temp_dir().join("auv-runner-state")),
  );
  let display = DisplayServiceServer::new(LocalDisplayService {
    session: session.clone(),
    captures: captures.clone(),
    streams: capture_stream_service.clone(),
  });
  let window = WindowServiceServer::new(LocalWindowService {
    session: session.clone(),
    captures: captures.clone(),
    streams: capture_stream_service.clone(),
  });
  let text_recognition = TextServiceServer::new(LocalTextService {
    session: session.clone(),
    captures: captures.clone(),
  })
  .max_decoding_message_size(auv_api_proto::GRPC_MESSAGE_SIZE_UNLIMITED)
  .max_encoding_message_size(auv_api_proto::GRPC_MESSAGE_SIZE_UNLIMITED);
  let input = InputServiceServer::new(LocalInputService {
    session: session.clone(),
  });
  let permission = PermissionServiceServer::new(LocalPermissionService {
    session: session.clone(),
  });
  let application = ApplicationServiceServer::new(LocalApplicationService {
    session: session.clone(),
  });
  let accessibility = AccessibilityServiceServer::new(LocalAccessibilityService {
    session: session.clone(),
  });
  let media_control = MediaServiceServer::new(LocalMediaService);
  #[cfg(any(target_os = "macos", target_os = "windows"))]
  let overlay = OverlayServiceServer::new(LocalOverlayService {
    session: session.clone(),
    #[cfg(target_os = "macos")]
    owner_thread: std::thread::current().id(),
  });
  let recent_frames_service = super::recent_frames::Service::new(session.clone());
  // GetCaptureImage can return full-resolution RGBA on explicit request.
  let capture =
    CaptureServiceServer::new(LocalCaptureService { captures }).max_encoding_message_size(auv_api_proto::GRPC_MESSAGE_SIZE_UNLIMITED);
  let recent_frames = FrameBufferServiceServer::new(recent_frames_service.clone())
    .max_decoding_message_size(auv_api_proto::GRPC_MESSAGE_SIZE_UNLIMITED)
    .max_encoding_message_size(auv_api_proto::GRPC_MESSAGE_SIZE_UNLIMITED);
  let (health_reporter, health) = tonic_health::server::health_reporter();
  health_reporter.set_serving::<DisplayServiceServer<LocalDisplayService>>().await;
  health_reporter
    .set_serving::<auv_api_proto::auv::api::annotations::v1::method_docs_service_server::MethodDocsServiceServer<auv_api_server::method_docs::Service>>()
    .await;
  health_reporter.set_serving::<WindowServiceServer<LocalWindowService>>().await;
  health_reporter.set_serving::<CaptureServiceServer<LocalCaptureService>>().await;
  health_reporter.set_serving::<CaptureStreamServiceServer<super::capture_stream_service::Service>>().await;
  health_reporter.set_serving::<FrameBufferServiceServer<super::recent_frames::Service>>().await;
  health_reporter.set_serving::<TextServiceServer<LocalTextService>>().await;
  health_reporter.set_serving::<InputServiceServer<LocalInputService>>().await;
  // Served on every platform: Linux answers with a typed UNIMPLEMENTED until
  // its activation backends land, instead of an absent service.
  health_reporter.set_serving::<ApplicationServiceServer<LocalApplicationService>>().await;
  #[cfg(target_os = "macos")]
  health_reporter.set_serving::<PermissionServiceServer<LocalPermissionService>>().await;
  health_reporter.set_serving::<AccessibilityServiceServer<LocalAccessibilityService>>().await;
  #[cfg(any(target_os = "macos", target_os = "windows"))]
  health_reporter.set_serving::<MediaServiceServer<LocalMediaService>>().await;
  #[cfg(any(target_os = "macos", target_os = "windows"))]
  health_reporter.set_serving::<OverlayServiceServer<LocalOverlayService>>().await;
  let mut served_services = vec![
    "auv.api.driver.v1.DisplayService",
    "auv.api.driver.v1.WindowService",
    "auv.api.driver.v1.CaptureService",
    "auv.api.driver.v1.CaptureStreamService",
    "auv.api.driver.v1.FrameBufferService",
    "auv.api.driver.v1.TextService",
    "auv.api.driver.v1.InputService",
    "auv.api.driver.v1.ApplicationService",
    "auv.api.driver.v1.AccessibilityService",
  ];
  #[cfg(target_os = "macos")]
  served_services.push("auv.api.driver.macos.v1.PermissionService");
  #[cfg(any(target_os = "macos", target_os = "windows"))]
  served_services.push("auv.api.driver.macos.v1.MediaService");
  #[cfg(any(target_os = "macos", target_os = "windows"))]
  served_services.push("auv.api.driver.v1.OverlayService");
  // Long-form docs for the methods above; the docs service itself is served
  // and reflected too, so clients can discover it.
  let method_docs = auv_api_server::method_docs::service(
    &auv_api_proto::descriptor_set_for_services(&served_services)?,
    &served_services,
    auv_api_proto::METHOD_DOCS,
  )?;
  served_services.push("auv.api.annotations.v1.MethodDocsService");
  let descriptor_set = auv_api_proto::descriptor_set_for_services(&served_services)?;
  let reflection =
    auv_api_server::reflection::service(&descriptor_set).map_err(|error| format!("failed to build local Runner reflection: {error}"))?;

  let server = tonic::transport::Server::builder()
    .layer(rpc_layer)
    .add_service(health)
    .add_service(reflection)
    .add_service(method_docs)
    .add_service(display)
    .add_service(window)
    .add_service(capture)
    .add_service(recent_frames)
    .add_service(CaptureStreamServiceServer::new(capture_stream_service.clone()))
    .add_service(text_recognition)
    .add_service(input)
    .add_service(permission)
    .add_service(application)
    .add_service(accessibility)
    .add_service(media_control);
  #[cfg(any(target_os = "macos", target_os = "windows"))]
  let server = server.add_service(overlay);
  let serve_result =
    server.serve_with_incoming_shutdown(incoming, shutdown).await.map_err(|error| format!("Runner transport failed: {error}"));
  let shutdown_result = recent_frames_service.shutdown().await.map_err(|error| format!("recent-frame shutdown failed: {error}"));
  capture_stream_service.shutdown().await;
  super::recording::finish().await;
  let input_shutdown = tokio::task::spawn_blocking(|| auv_driver::mouse_input::mouse_coordinator().shutdown())
    .await
    .map_err(|error| format!("input shutdown task failed: {error}"))
    .and_then(|result| result.map_err(|error| format!("input release at shutdown failed: {error}")));
  let errors = [
    serve_result.err(),
    shutdown_result.err(),
    input_shutdown.err(),
  ]
  .into_iter()
  .flatten()
  .collect::<Vec<_>>();
  if errors.is_empty() {
    Ok(())
  } else {
    Err(errors.join("; "))
  }
}

#[cfg(not(any(unix, windows)))]
pub async fn serve_inherited() -> Result<(), String> {
  Err("the first local driver Runner is not supported on this platform".to_string())
}

fn position_from_proto(position: proto::Position) -> Result<auv_driver::Position, Status> {
  auv::protocol::position::decode(position).map_err(|error| Status::invalid_argument(error.to_string()))
}

#[cfg(test)]
#[path = "local_driver_test.rs"]
mod tests;

/// A dropped RPC cancels queued/native input work. A successful primitive
/// down disarms this guard and remains held until up or its bounded deadline.
async fn run_input_blocking<T: Send + 'static>(
  operation: impl FnOnce() -> auv_driver::DriverResult<T> + Send + 'static,
) -> Result<T, Status> {
  struct CancelOnDrop(Option<std::sync::Arc<auv_driver::input_cancellation::InputCancellation>>);
  impl Drop for CancelOnDrop {
    fn drop(&mut self) {
      if let Some(flag) = &self.0 {
        flag.cancel();
      }
    }
  }
  let flag = std::sync::Arc::new(auv_driver::input_cancellation::InputCancellation::default());
  let mut guard = CancelOnDrop(Some(flag.clone()));
  let result = tokio::task::spawn_blocking(move || auv_driver::input_cancellation::with_input_cancellation(flag, operation))
    .await
    .map_err(|error| Status::internal(format!("input task failed: {error}")))?;
  guard.0 = None;
  result.map_err(driver_status)
}
