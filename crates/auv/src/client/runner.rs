//! Hierarchical clients for one routed Driver Runner.
//!
//! Each child keeps the route and any resolved resource reference. The
//! public hierarchy is independent of whether the daemon reaches a local child
//! process or a paired remote Device.

use crate::protocol::position::encode as position_to_proto;
use auv_api_client::protocol::grpc::Client as GrpcClient;
use auv_api_proto::auv::api::driver::macos::v1 as macos_proto;
use auv_api_proto::auv::api::driver::v1 as proto;

use crate::error::ClientError;

mod capture;
mod capture_stream;

use capture::runner_capture_from_proto;
pub use capture::{CaptureImage, CaptureImageEncoding, CaptureImageOptions, CaptureRef, CapturesClient, RecognitionSource, RunnerCapture};
pub use capture_stream::{
  CaptureSource, CaptureStreamOptions, CaptureStreamRef, CaptureStreamTarget, CaptureStreamsClient, OpenedCaptureStream, StreamFallback,
  StreamFallbackCause, StreamLeaseRef, StreamState, StreamStatus,
};

/// Message-size policy for Runner RPCs that carry raw image frames
/// (`GetCaptureImage`, and `RecognizeText` over a caller-owned image).
///
/// Tonic defaults decoded responses to 4 MiB, which is smaller than one
/// ordinary desktop RGBA capture. Runner servers already use this project-wide
/// limit; core and extension-owned generated clients must apply the same value.
pub const IMAGE_RPC_MESSAGE_SIZE_LIMIT: usize = auv_api_proto::GRPC_MESSAGE_SIZE_UNLIMITED;

/// Protocol-neutral failure from a routed Runner capability operation.
#[derive(Debug, thiserror::Error)]
pub enum CapabilityError {
  /// The routed daemon client request failed.
  #[error(transparent)]
  Client(#[from] ClientError),
  /// Keyboard delivery stopped; completed input cannot safely be replayed blindly.
  #[error("{source}")]
  KeyboardInput {
    source: ClientError,
    progress: auv_driver::KeyboardInputProgress,
  },
  /// A failed native action retained its delivery boundary and original cause.
  #[error("{source}")]
  InputAction {
    source: ClientError,
    progress: auv_driver::InputActionProgress,
  },
  /// A domain input cannot be represented by the capability request.
  #[error("Runner request is invalid: {0}")]
  InvalidArgument(String),
  /// The capability response violates its typed domain contract.
  #[error("Runner response is invalid: {0}")]
  InvalidResponse(String),
  /// A referenced resource is not observed by the Runner, e.g. a closed window.
  #[error("{0} was not found")]
  NotFound(String),
}

fn capability_status(status: tonic::Status) -> CapabilityError {
  let progress = auv_api_proto::input_action_failure::failure(&status).and_then(|failure| input_action_progress_from_proto(failure).ok());
  let source = ClientError::from_status("Runner capability RPC", status);
  match progress {
    Some(progress) => CapabilityError::InputAction { source, progress },
    // Missing or invalid evidence is unknown. Keep the original category;
    // never synthesize a zero-delivery receipt for an older Runner.
    None => CapabilityError::Client(source),
  }
}

impl CapabilityError {
  /// Returns the protocol-neutral transport category when the failure came
  /// from the remote capability service.
  pub fn client_kind(&self) -> Option<crate::error::ClientErrorKind> {
    match self {
      Self::Client(error) => Some(error.kind()),
      Self::KeyboardInput { source, .. } => Some(source.kind()),
      Self::InputAction { source, .. } => Some(source.kind()),
      Self::NotFound(_) => Some(crate::error::ClientErrorKind::NotFound),
      Self::InvalidArgument(_) | Self::InvalidResponse(_) => None,
    }
  }
}

/// Part of an image: fractions of its size, or a logical screen rectangle
/// that the Runner clips to the image.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ImageRegion {
  Relative(auv_driver::RelativeRect),
  Screen(auv_driver::Rect),
}

impl From<auv_driver::RelativeRect> for ImageRegion {
  fn from(region: auv_driver::RelativeRect) -> Self {
    Self::Relative(region)
  }
}

impl From<auv_driver::Rect> for ImageRegion {
  fn from(area: auv_driver::Rect) -> Self {
    Self::Screen(area)
  }
}

/// How [`DisplaysClient::capture_with`] captures a display.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DisplayCaptureOptions {
  pub resolution: auv_driver::CaptureResolution,
  /// Oldest stream frame the capture accepts from an open capture stream;
  /// `None` takes the Runner default (two frame intervals, at most 100 ms).
  pub max_stream_frame_age: Option<std::time::Duration>,
}

/// Selects a display by its canonical driver ID or exact name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DisplaySelector {
  /// Select by canonical driver display identity.
  Id(String),
  /// Select by exact display name.
  Name(String),
}

/// Typed result of finding text on a display.
#[derive(Clone, Debug, PartialEq)]
pub struct DisplayTextRecognition {
  /// Display used for recognition.
  pub display: auv_driver::Display,
  /// Query matches.
  pub matches: auv_driver::OcrMatches,
  /// Source capture used as evidence, held by the Runner.
  pub capture: RunnerCapture,
}

/// Typed result of finding text in a resolved window.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowTextRecognition {
  /// Resolved source window.
  pub window: auv_driver::Window,
  /// Query matches.
  pub matches: auv_driver::OcrMatches,
  /// Source capture used as evidence, held by the Runner.
  pub capture: RunnerCapture,
}

/// Typed capture of a resolved window.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowCapture {
  /// Resolved source window.
  pub window: auv_driver::Window,
  /// The capture, held by the Runner; fetch pixels with [`RunnerClient::captures`].
  pub capture: RunnerCapture,
}

/// Typed result of a click delivered through [`InputClient::click`].
#[derive(Clone, Debug, PartialEq)]
pub struct PointClick {
  /// Refreshed target window, for a window position.
  pub window: Option<auv_driver::Window>,
  /// Delivered point in the window's space, for a window position.
  pub window_point: Option<auv_driver::WindowPoint>,
  /// Delivered point in logical screen space.
  pub screen_point: auv_driver::ScreenPoint,
  /// Typed input-delivery evidence.
  pub action: auv_driver::InputActionResult,
}

/// Typed result of a scroll delivered through [`InputClient::scroll`].
#[derive(Clone, Debug, PartialEq)]
pub struct PointScroll {
  /// Delivered point in logical screen space.
  pub screen_point: auv_driver::ScreenPoint,
  /// Typed input-delivery evidence.
  pub action: auv_driver::InputActionResult,
}

#[derive(Clone, Debug, PartialEq)]
pub enum MouseMotionEvent {
  Started {
    resolved_start: auv_driver::Point,
    planned_sample_count: u64,
    duration: std::time::Duration,
  },
  Progress {
    sample_index: u64,
    point: auv_driver::Point,
    scheduled_elapsed: std::time::Duration,
  },
  Completed {
    point: auv_driver::Point,
    action: auv_driver::InputActionResult,
  },
  Accepted {
    next_sequence: u32,
  },
  Cancelled,
}

pub struct MouseMotionStream {
  inner: tonic::Streaming<proto::MoveMouseStreamResponse>,
}

impl MouseMotionStream {
  pub async fn next(&mut self) -> Result<Option<MouseMotionEvent>, CapabilityError> {
    self.inner.message().await.map_err(capability_status)?.map(move_mouse_event_from_proto).transpose()
  }
}

/// One event from a timed window scroll.
#[derive(Clone, Debug, PartialEq)]
pub enum ScrollMotionEvent {
  Started {
    window: auv_driver::Window,
    point: auv_driver::WindowPoint,
    planned_sample_count: u64,
    duration: std::time::Duration,
  },
  /// Latest progress; sample indices can skip coalesced overdue samples.
  Progress {
    sample_index: u64,
    scheduled_elapsed: std::time::Duration,
    /// Logical pixels delivered so far.
    delivered: auv_driver::Scroll,
  },
  Completed {
    /// Logical pixels delivered (the total quantized to native wheel units).
    delivered: auv_driver::Scroll,
    action: auv_driver::InputActionResult,
  },
}

pub struct ScrollMotionStream {
  inner: tonic::Streaming<proto::ScrollWindowWithMotionResponse>,
}

impl ScrollMotionStream {
  pub async fn next(&mut self) -> Result<Option<ScrollMotionEvent>, CapabilityError> {
    self.inner.message().await.map_err(capability_status)?.map(scroll_motion_event_from_proto).transpose()
  }
}

/// One event from a live scroll stream.
#[derive(Clone, Debug, PartialEq)]
pub enum ScrollStreamEvent {
  Started {
    window: auv_driver::Window,
    point: auv_driver::WindowPoint,
  },
  /// Latest progress; intermediate updates can be coalesced.
  Progress {
    elapsed: std::time::Duration,
    delivered: auv_driver::Scroll,
    velocity: auv_driver::ScrollVelocity,
  },
  Completed {
    delivered: auv_driver::Scroll,
    /// Absent when nothing was delivered.
    action: Option<auv_driver::InputActionResult>,
    reason: auv_driver::ScrollStreamStopReason,
    elapsed: std::time::Duration,
  },
}

/// Caller side of a live scroll stream. Every `set_velocity` renews the lease;
/// dropping the session disconnects and stops delivery at the next sample.
pub struct ScrollStreamSession {
  requests: tokio::sync::mpsc::Sender<proto::StreamWindowScrollRequest>,
  responses: tonic::Streaming<proto::StreamWindowScrollResponse>,
}

impl ScrollStreamSession {
  /// Sets the target velocity in logical px/s (positive = down/right).
  pub async fn set_velocity(&self, velocity: auv_driver::ScrollVelocity) -> Result<(), CapabilityError> {
    velocity.validate().map_err(|error| CapabilityError::InvalidArgument(error.to_string()))?;
    self
      .send(proto::stream_window_scroll_request::Event::SetVelocity(proto::StreamScrollSetVelocity {
        velocity: Some(proto::ScrollVelocity {
          delta_x_per_second: velocity.delta_x_per_second,
          delta_y_per_second: velocity.delta_y_per_second,
        }),
      }))
      .await
  }

  /// Ramps to zero, then completes.
  pub async fn stop(&self) -> Result<(), CapabilityError> {
    self.send(proto::stream_window_scroll_request::Event::Stop(proto::StreamScrollStop {})).await
  }

  /// Ends delivery at the next sample without ramping.
  pub async fn cancel(&self) -> Result<(), CapabilityError> {
    self.send(proto::stream_window_scroll_request::Event::Cancel(proto::StreamScrollCancel {})).await
  }

  pub async fn next(&mut self) -> Result<Option<ScrollStreamEvent>, CapabilityError> {
    self.responses.message().await.map_err(capability_status)?.map(scroll_stream_event_from_proto).transpose()
  }

  async fn send(&self, event: proto::stream_window_scroll_request::Event) -> Result<(), CapabilityError> {
    self
      .requests
      .send(proto::StreamWindowScrollRequest { event: Some(event) })
      .await
      .map_err(|_| CapabilityError::InvalidResponse("StreamWindowScroll request stream closed".into()))
  }
}

/// One event from a scroll-until operation.
#[derive(Clone, Debug, PartialEq)]
pub enum ScrollUntilEvent {
  /// One update, in order. When `awaiting_decision` is set, the Runner
  /// waits for [`ScrollUntilSession::decide`] before continuing.
  Update {
    update: auv_scan::ScrollUntilUpdate<RunnerCapture>,
    awaiting_decision: bool,
  },
  Completed(auv_scan::ScrollUntilResult),
}

/// Caller side of a scroll-until operation. Dropping the session disconnects;
/// a Runner waiting for a decision then stops.
pub struct ScrollUntilSession {
  requests: tokio::sync::mpsc::Sender<proto::ScrollWindowUntilRequest>,
  responses: tonic::Streaming<proto::ScrollWindowUntilResponse>,
}

impl ScrollUntilSession {
  pub async fn next(&mut self) -> Result<Option<ScrollUntilEvent>, CapabilityError> {
    self.responses.message().await.map_err(capability_status)?.map(scroll_until_event_from_proto).transpose()
  }

  /// Answers the latest update that is awaiting a decision.
  pub async fn decide(&self, decision: auv_scan::ScrollUntilDecision) -> Result<(), CapabilityError> {
    self
      .requests
      .send(proto::ScrollWindowUntilRequest {
        event: Some(proto::scroll_window_until_request::Event::Decision(proto::ScrollUntilDecision {
          stop: decision == auv_scan::ScrollUntilDecision::Stop,
        })),
      })
      .await
      .map_err(|_| CapabilityError::InvalidResponse("ScrollUntil request stream closed".into()))
  }
}

pub struct MouseMotionSession {
  requests: tokio::sync::mpsc::Sender<proto::StreamMouseMotionRequest>,
  responses: tonic::Streaming<proto::StreamMouseMotionResponse>,
}

impl MouseMotionSession {
  pub async fn append(&self, sequence: u32, segments: Vec<auv_driver::MouseCubicBezierSegment>) -> Result<(), CapabilityError> {
    self
      .requests
      .send(proto::StreamMouseMotionRequest {
        event: Some(proto::stream_mouse_motion_request::Event::Append(proto::StreamMouseMotionAppend {
          sequence,
          segments: segments.into_iter().map(mouse_segment_to_proto).collect(),
        })),
      })
      .await
      .map_err(|_| CapabilityError::InvalidResponse("StreamMouseMotion request stream closed".into()))
  }

  pub async fn finish(&self) -> Result<(), CapabilityError> {
    self.send_terminal(proto::stream_mouse_motion_request::Event::Finish(proto::StreamMouseMotionFinish {})).await
  }

  pub async fn cancel(&self) -> Result<(), CapabilityError> {
    self.send_terminal(proto::stream_mouse_motion_request::Event::Cancel(proto::StreamMouseMotionCancel {})).await
  }

  pub async fn next(&mut self) -> Result<Option<MouseMotionEvent>, CapabilityError> {
    self.responses.message().await.map_err(capability_status)?.map(stream_mouse_motion_event_from_proto).transpose()
  }

  async fn send_terminal(&self, event: proto::stream_mouse_motion_request::Event) -> Result<(), CapabilityError> {
    self
      .requests
      .send(proto::StreamMouseMotionRequest { event: Some(event) })
      .await
      .map_err(|_| CapabilityError::InvalidResponse("StreamMouseMotion request stream closed".into()))
  }
}

/// Where a window-scoped pointer action lands (*provisional* name): a
/// window-local point, or a position in any space that the Runner converts
/// with the window's current frame.
#[derive(Clone, Debug, PartialEq)]
pub enum PointerTarget {
  Local(auv_driver::WindowPoint),
  Position(auv_driver::Position),
}

impl From<auv_driver::WindowPoint> for PointerTarget {
  fn from(point: auv_driver::WindowPoint) -> Self {
    Self::Local(point)
  }
}

impl From<auv_driver::Position> for PointerTarget {
  fn from(position: auv_driver::Position) -> Self {
    Self::Position(position)
  }
}

impl From<auv_driver::ScreenPoint> for PointerTarget {
  fn from(point: auv_driver::ScreenPoint) -> Self {
    Self::Position(auv_driver::Position::in_screen(point))
  }
}

/// The center of a logical screen rectangle, such as an area built with the
/// `Rect` helpers.
impl From<auv_driver::Rect> for PointerTarget {
  fn from(rect: auv_driver::Rect) -> Self {
    Self::from(auv_driver::ScreenPoint::from(rect.center()))
  }
}

/// The center of a text match; match bounds are logical screen rectangles.
impl From<&auv_driver::OcrMatch> for PointerTarget {
  fn from(matched: &auv_driver::OcrMatch) -> Self {
    Self::from(matched.bounds)
  }
}

/// Typed result of a delivered window click.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowPointClick {
  /// Resolved target window.
  pub window: auv_driver::Window,
  /// Delivered window-local point.
  pub point: auv_driver::WindowPoint,
  /// Delivered point in logical screen space.
  pub screen_point: auv_driver::ScreenPoint,
  /// Typed input-delivery evidence.
  pub action: auv_driver::InputActionResult,
}

/// Typed wheel-scroll result for one Runner-owned window point.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowPointScroll {
  /// Resolved target window.
  pub window: auv_driver::Window,
  /// Delivered window-local point.
  pub point: auv_driver::WindowPoint,
  /// Delivered scroll in logical pixels, positive toward later content.
  pub scroll: auv_driver::Scroll,
  /// Typed input-delivery evidence. It does not prove the viewport moved.
  pub action: auv_driver::InputActionResult,
}

// Placement is selected by `Client`/`RunClient` before this route-bound
// hierarchy is constructed. `Client::local()` is the explicit local-only
// constraint; ordinary placement may resolve either a local or paired Device.

/// Capability client routed to one RunnerClass within a Run.
#[derive(Clone, Debug)]
pub struct RunnerClient {
  client: GrpcClient,
  route: auv_api_client::RunnerRoute,
}

impl RunnerClient {
  pub(crate) fn new(client: GrpcClient, route: auv_api_client::RunnerRoute) -> Result<Self, CapabilityError> {
    if route.runner_class.trim().is_empty() {
      return Err(CapabilityError::InvalidArgument("Runner route must include runner_class".to_string()));
    }
    Ok(Self { client, route })
  }

  /// Builds the routed transport for an application-owned generated protobuf
  /// client while keeping daemon lifecycle resources out of that application's
  /// messages and metadata.
  pub fn extension_transport(&self) -> Result<auv_api_client::RoutedTransport, CapabilityError> {
    self.client.routed_transport(self.route.clone()).map_err(capability_status)
  }

  pub(super) fn transport(&self) -> Result<auv_api_client::RoutedTransport, CapabilityError> {
    self.extension_transport()
  }

  /// Returns display inspection and capture capabilities.
  pub fn displays(&self) -> DisplaysClient {
    DisplaysClient {
      runner: self.clone(),
    }
  }

  /// Returns window inspection and input capabilities.
  pub fn windows(&self) -> WindowsClient {
    WindowsClient {
      runner: self.clone(),
    }
  }

  /// Returns global input-delivery capabilities.
  pub fn input(&self) -> InputClient {
    InputClient {
      runner: self.clone(),
    }
  }

  /// Returns visual overlay capabilities.
  pub fn overlay(&self) -> OverlayClient {
    OverlayClient {
      runner: self.clone(),
    }
  }

  /// Returns application activation capabilities.
  pub fn applications(&self) -> ApplicationClient {
    ApplicationClient {
      runner: self.clone(),
    }
  }

  /// Returns macOS-specific capabilities.
  pub fn macos(&self) -> MacosClient {
    MacosClient {
      runner: self.clone(),
    }
  }

  /// Returns platform accessibility focus operations.
  pub fn accessibility(&self) -> AccessibilityClient {
    AccessibilityClient {
      runner: self.clone(),
    }
  }

  /// Returns explicit pixel access for captures this Runner holds.
  pub fn captures(&self) -> CapturesClient {
    CapturesClient {
      runner: self.clone(),
    }
  }

  /// Returns leases on the capture streams this Runner owns.
  pub fn capture_streams(&self) -> CaptureStreamsClient {
    CaptureStreamsClient {
      runner: self.clone(),
    }
  }

  /// Runs OCR on a capture this Runner holds (by reference; no pixels travel)
  /// or on a caller-owned image (pixels are sent).
  pub async fn recognize_text(
    &self,
    source: impl Into<RecognitionSource>,
    region: Option<ImageRegion>,
    custom_words: Vec<String>,
    recognition_languages: Vec<String>,
  ) -> Result<auv_driver::TextRecognition, CapabilityError> {
    use proto::recognize_text_request::Source;
    let source = match source.into() {
      RecognitionSource::Capture(reference) => Source::CaptureRef(proto::CaptureRef {
        capture_id: reference.id().to_string(),
      }),
      RecognitionSource::Image(image) => Source::Image(image_frame_to_proto(image)),
    };
    let response = proto::text_service_client::TextServiceClient::new(self.transport()?)
      .max_encoding_message_size(IMAGE_RPC_MESSAGE_SIZE_LIMIT)
      .recognize_text(proto::RecognizeTextRequest {
        source: Some(source),
        region: relative_region(region),
        screen_region: screen_region(region),
        custom_words,
        recognition_languages,
      })
      .await
      .map_err(capability_status)?
      .into_inner();
    text_recognition_from_proto(response)
  }
}

/// Visual overlay operations for one routed Runner.
#[derive(Clone, Debug)]
pub struct OverlayClient {
  runner: RunnerClient,
}

impl OverlayClient {
  /// Shows or replaces the current overlay.
  pub async fn show(
    &self,
    overlay: &auv_driver_overlay_common::Overlay,
    options: auv_driver_overlay_common::ShowOptions,
  ) -> Result<(), CapabilityError> {
    proto::overlay_service_client::OverlayServiceClient::new(self.runner.transport()?)
      .show_overlay(proto::ShowOverlayRequest {
        overlay: Some(overlay_to_proto(overlay)?),
        options: Some(overlay_options_to_proto(options)?),
      })
      .await
      .map_err(capability_status)?;
    Ok(())
  }

  /// Removes the current overlay.
  pub async fn remove(&self) -> Result<(), CapabilityError> {
    proto::overlay_service_client::OverlayServiceClient::new(self.runner.transport()?)
      .remove_overlay(proto::RemoveOverlayRequest {})
      .await
      .map_err(capability_status)?;
    Ok(())
  }
}

fn overlay_to_proto(value: &auv_driver_overlay_common::Overlay) -> Result<proto::Overlay, CapabilityError> {
  use auv_driver_overlay_common::Layer;
  let layers = value
    .layers()
    .iter()
    .map(|layer| {
      let layer = match layer {
        Layer::Cursor(value) => proto::overlay_layer::Layer::Cursor(proto::Cursor {
          point: Some(proto::ScreenPoint {
            x: value.point().point().x,
            y: value.point().point().y,
          }),
          label: value.label().map(ToOwned::to_owned),
          label_visible: value.label_visible(),
          image: Some(cursor_image_to_proto(value.image())?),
          style: Some(cursor_style_to_proto(value.style())),
        }),
        Layer::Outline(value) => proto::overlay_layer::Layer::Outline(proto::Outline {
          rect: Some(proto::ScreenRect {
            x: value.rect().origin.x,
            y: value.rect().origin.y,
            width: value.rect().size.width,
            height: value.rect().size.height,
          }),
          label: value.label().map(ToOwned::to_owned),
          label_visible: value.label_visible(),
          style: Some(outline_style_to_proto(value.style())),
        }),
        Layer::Status(value) => proto::overlay_layer::Layer::Status(proto::Status {
          point: Some(proto::ScreenPoint {
            x: value.point().point().x,
            y: value.point().point().y,
          }),
          text: value.text().to_string(),
          style: Some(status_style_to_proto(value.style())),
        }),
      };
      Ok(proto::OverlayLayer { layer: Some(layer) })
    })
    .collect::<Result<Vec<_>, CapabilityError>>()?;
  Ok(proto::Overlay { layers })
}

fn cursor_image_to_proto(value: &auv_driver_overlay_common::layers::CursorImage) -> Result<proto::CursorImage, CapabilityError> {
  use auv_driver_overlay_common::layers::{BuiltInCursor, CursorImage};
  let image = match value {
    CursorImage::BuiltIn { variant } => proto::cursor_image::Image::BuiltIn(match variant {
      BuiltInCursor::Auv => proto::BuiltInCursor::Auv as i32,
      BuiltInCursor::AuvClick => proto::BuiltInCursor::AuvClick as i32,
      BuiltInCursor::You => proto::BuiltInCursor::You as i32,
    }),
    CursorImage::Svg { source } if source.len() <= 256 * 1024 => proto::cursor_image::Image::Svg(source.clone()),
    CursorImage::Svg { .. } => return Err(CapabilityError::InvalidArgument("cursor SVG exceeds 256 KiB".to_string())),
  };
  Ok(proto::CursorImage { image: Some(image) })
}

fn color_to_proto(value: auv_driver_overlay_common::style::Color) -> proto::Color {
  proto::Color {
    red: value.red,
    green: value.green,
    blue: value.blue,
    alpha: value.alpha,
  }
}

fn insets_to_proto(value: auv_driver_overlay_common::style::Insets) -> proto::Insets {
  proto::Insets {
    top: value.top,
    right: value.right,
    bottom: value.bottom,
    left: value.left,
  }
}

fn outline_style_to_proto(value: auv_driver_overlay_common::style::OutlineStyle) -> proto::OutlineStyle {
  proto::OutlineStyle {
    stroke: Some(proto::Stroke {
      color: Some(color_to_proto(value.stroke.color)),
      width: value.stroke.width,
    }),
    padding: Some(insets_to_proto(value.padding)),
    corner_radius: value.corner_radius,
  }
}

fn cursor_style_to_proto(value: auv_driver_overlay_common::style::CursorStyle) -> proto::CursorStyle {
  // NOTICE: `value.accent` is not sent. Only in-process live overlays tint cursors today;
  // see TODO(overlay-motion-event-wire).
  proto::CursorStyle {
    label_foreground: Some(color_to_proto(value.label_foreground)),
    label_background: Some(color_to_proto(value.label_background)),
    label_padding: Some(insets_to_proto(value.label_padding)),
    label_corner_radius: value.label_corner_radius,
    sprite_size: value.sprite_size,
    label_gap: value.label_gap,
    shadow: value.shadow.map(|shadow| proto::Shadow {
      color: Some(color_to_proto(shadow.color)),
      blur_radius: shadow.blur_radius,
      offset_x: shadow.offset_x,
      offset_y: shadow.offset_y,
    }),
  }
}

fn status_style_to_proto(value: auv_driver_overlay_common::style::StatusStyle) -> proto::StatusStyle {
  proto::StatusStyle {
    foreground: Some(color_to_proto(value.foreground)),
    background: Some(color_to_proto(value.background)),
    padding: Some(insets_to_proto(value.padding)),
    corner_radius: value.corner_radius,
  }
}

fn overlay_options_to_proto(value: auv_driver_overlay_common::ShowOptions) -> Result<proto::ShowOptions, CapabilityError> {
  let duration = |value: std::time::Duration| -> Result<prost_types::Duration, CapabilityError> {
    Ok(prost_types::Duration {
      seconds: i64::try_from(value.as_secs()).map_err(|_| CapabilityError::InvalidArgument("overlay duration is too large".to_string()))?,
      nanos: value.subsec_nanos() as i32,
    })
  };
  let removal = match value.lifecycle().removal() {
    auv_driver_overlay_common::Removal::Manual => proto::lifecycle_options::Removal::Manual(()),
    auv_driver_overlay_common::Removal::AutoAfter(value) => proto::lifecycle_options::Removal::AutoAfter(duration(value)?),
  };
  Ok(proto::ShowOptions {
    motion: Some(proto::MotionOptions {
      duration: Some(duration(value.motion().duration())?),
      easing: Some(proto::Easing::EaseInOutExpo as i32),
    }),
    lifecycle: Some(proto::LifecycleOptions {
      removal: Some(removal),
    }),
  })
}

/// Display inspection and capture operations.
#[derive(Clone, Debug)]
pub struct DisplaysClient {
  runner: RunnerClient,
}

impl DisplaysClient {
  /// Lists observed displays.
  pub async fn list(&self) -> Result<auv_driver::ObservedDisplays, CapabilityError> {
    let displays = proto::display_service_client::DisplayServiceClient::new(self.runner.transport()?)
      .list_displays(proto::ListDisplaysRequest {})
      .await
      .map_err(capability_status)?
      .into_inner()
      .displays;
    Ok(auv_driver::ObservedDisplays {
      displays: displays.into_iter().map(display_from_proto).collect::<Result<_, _>>()?,
    })
  }

  /// Captures one selected or primary display at native resolution.
  pub async fn capture(&self, selector: Option<DisplaySelector>) -> Result<auv_driver::DisplayCapture<RunnerCapture>, CapabilityError> {
    self.capture_with(selector, DisplayCaptureOptions::default()).await
  }

  /// Captures one selected or primary display with explicit options. While
  /// a capture stream of the display at the same resolution is open, the
  /// capture answers from its newest fresh frame.
  pub async fn capture_with(
    &self,
    selector: Option<DisplaySelector>,
    options: DisplayCaptureOptions,
  ) -> Result<auv_driver::DisplayCapture<RunnerCapture>, CapabilityError> {
    let response = proto::display_service_client::DisplayServiceClient::new(self.runner.transport()?)
      .capture_display(proto::CaptureDisplayRequest {
        selector: selector.map(display_selector_to_proto),
        resolution: capture_resolution_to_proto(options.resolution) as i32,
        max_stream_frame_age: options.max_stream_frame_age.map(duration_to_proto).transpose()?,
      })
      .await
      .map_err(capability_status)?
      .into_inner();
    Ok(auv_driver::DisplayCapture {
      display: display_from_proto(required(response.display, "CaptureDisplay response omitted Display")?)?,
      capture: runner_capture_from_proto(required(response.capture, "CaptureDisplay response omitted CapturedFrame")?)?,
    })
  }

  /// Captures a screen-coordinate region on one display at native resolution.
  pub async fn capture_region(
    &self,
    region: auv_driver::Rect,
    selector: Option<DisplaySelector>,
  ) -> Result<auv_driver::RegionCapture<RunnerCapture>, CapabilityError> {
    self.capture_region_with(region, selector, auv_driver::CaptureResolution::Native).await
  }

  /// Captures a screen-coordinate region on one display at `resolution`.
  pub async fn capture_region_with(
    &self,
    region: auv_driver::Rect,
    selector: Option<DisplaySelector>,
    resolution: auv_driver::CaptureResolution,
  ) -> Result<auv_driver::RegionCapture<RunnerCapture>, CapabilityError> {
    let response = proto::display_service_client::DisplayServiceClient::new(self.runner.transport()?)
      .capture_display_region(proto::CaptureDisplayRegionRequest {
        region: Some(rect_to_proto(region)),
        selector: selector.map(display_selector_to_proto),
        resolution: capture_resolution_to_proto(resolution) as i32,
      })
      .await
      .map_err(capability_status)?
      .into_inner();
    Ok(auv_driver::RegionCapture {
      display: display_from_proto(required(response.display, "CaptureDisplayRegion response omitted Display")?)?,
      capture: runner_capture_from_proto(required(response.capture, "CaptureDisplayRegion response omitted CapturedFrame")?)?,
    })
  }

  /// Finds text using default recognition options.
  pub async fn find_text(
    &self,
    selector: Option<DisplaySelector>,
    query: impl Into<String>,
  ) -> Result<DisplayTextRecognition, CapabilityError> {
    self.find_text_with(selector, query, FindTextOptions::default()).await
  }

  /// Finds text using explicit recognition options.
  pub async fn find_text_with(
    &self,
    selector: Option<DisplaySelector>,
    query: impl Into<String>,
    options: FindTextOptions,
  ) -> Result<DisplayTextRecognition, CapabilityError> {
    let response = proto::display_service_client::DisplayServiceClient::new(self.runner.transport()?)
      .find_display_text(proto::FindDisplayTextRequest {
        selector: selector.map(display_selector_to_proto),
        query: query.into(),
        region: relative_region(options.region),
        screen_region: screen_region(options.region),
        custom_words: options.custom_words,
        recognition_languages: options.recognition_languages,
      })
      .await
      .map_err(capability_status)?
      .into_inner();
    Ok(DisplayTextRecognition {
      display: display_from_proto(required(response.display, "FindDisplayText response omitted Display")?)?,
      matches: ocr_matches_from_proto(response.matches)?,
      capture: runner_capture_from_proto(required(response.capture, "FindDisplayText response omitted source capture")?)?,
    })
  }
}

/// Window inventory and resolution operations.
#[derive(Clone, Debug)]
pub struct WindowsClient {
  runner: RunnerClient,
}

impl WindowsClient {
  /// Lists every window a user could switch to (minimized windows and windows
  /// on other desktops included) as clients bound to this route.
  pub async fn list(&self) -> Result<Vec<WindowClient>, CapabilityError> {
    self.list_with(auv_driver::WindowListFilter::default()).await
  }

  /// Lists windows with `filter`'s opt-outs applied by the Runner.
  pub async fn list_with(&self, filter: auv_driver::WindowListFilter) -> Result<Vec<WindowClient>, CapabilityError> {
    let windows = proto::window_service_client::WindowServiceClient::new(self.runner.transport()?)
      .list_windows(proto::ListWindowsRequest {
        exclude_minimized: filter.exclude_minimized,
        exclude_other_desktops: filter.exclude_other_desktops,
      })
      .await
      .map_err(capability_status)?
      .into_inner()
      .windows;
    windows.into_iter().map(|window| self.from(window_from_proto(window)?)).collect()
  }

  /// Returns a fresh read of the window with `id`, bound to this route.
  /// A window ID is a stable Device reference: this replaces re-resolving by
  /// app or title, and fails with `NotFound` once the window is gone.
  pub async fn get(&self, id: &str) -> Result<WindowClient, CapabilityError> {
    let window = proto::window_service_client::WindowServiceClient::new(self.runner.transport()?)
      .get_window(proto::GetWindowRequest {
        window: Some(proto::WindowRef {
          window_id: id.to_string(),
        }),
      })
      .await
      .map_err(capability_status)?
      .into_inner()
      .window;
    self.from(window_from_proto(required(window, "GetWindow response omitted Window")?)?)
  }

  /// Resolves one window and returns a route-bound child client.
  pub async fn resolve(&self, selector: auv_driver::WindowSelector) -> Result<WindowClient, CapabilityError> {
    let window = proto::window_service_client::WindowServiceClient::new(self.runner.transport()?)
      .resolve_window(proto::ResolveWindowRequest {
        selector: Some(window_selector_to_proto(selector)?),
      })
      .await
      .map_err(capability_status)?
      .into_inner()
      .window
      .ok_or_else(|| CapabilityError::InvalidResponse("ResolveWindow response omitted Window".to_string()))?;
    let window_ref = window
      .r#ref
      .clone()
      .filter(|window_ref| !window_ref.window_id.trim().is_empty())
      .ok_or_else(|| CapabilityError::InvalidResponse("ResolveWindow response omitted WindowRef".to_string()))?;
    let resource = window_from_proto(window)?;
    Ok(WindowClient {
      runner: self.runner.clone(),
      window: resource,
      window_ref,
    })
  }

  /// A client for a known window on this route, without a call. Window
  /// references are Device resources, so a client from one Run moves to
  /// another Run's route with `runner.windows().from(client.resource().clone())`.
  pub fn from(&self, window: auv_driver::Window) -> Result<WindowClient, CapabilityError> {
    if window.reference.id.trim().is_empty() {
      return Err(CapabilityError::InvalidResponse("listed Window omitted WindowRef id".to_string()));
    }
    Ok(WindowClient {
      runner: self.runner.clone(),
      window_ref: proto::WindowRef {
        window_id: window.reference.id.clone(),
      },
      window,
    })
  }
}

/// Capability client bound to one resolved WindowRef.
#[derive(Clone, Debug)]
pub struct WindowClient {
  runner: RunnerClient,
  // TODO(window-client-snapshot): This is the resolve-time snapshot,
  // not current grounding. Stop retaining and exposing it once callers obtain
  // window snapshots from the capability result that produced them.
  window: auv_driver::Window,
  window_ref: proto::WindowRef,
}

impl WindowClient {
  /// Returns the resolved typed Window.
  pub fn resource(&self) -> &auv_driver::Window {
    &self.window
  }

  /// Returns the stable WindowRef retained by this child client.
  pub fn reference(&self) -> &auv_driver::WindowRef {
    &self.window.reference
  }

  /// A fresh read of this window: its frame and state now. The retained
  /// snapshot of this client does not change.
  pub async fn refresh(&self) -> Result<auv_driver::Window, CapabilityError> {
    let window = proto::window_service_client::WindowServiceClient::new(self.runner.transport()?)
      .get_window(proto::GetWindowRequest {
        window: Some(self.window_ref.clone()),
      })
      .await
      .map_err(capability_status)?
      .into_inner()
      .window;
    window_from_proto(required(window, "GetWindow response omitted Window")?)
  }

  /// Moves and/or resizes this normal window. `None` keeps that component.
  /// A minimized or maximized window fails with a failed precondition.
  pub async fn set_frame(
    &self,
    origin: Option<auv_driver::Point>,
    size: Option<auv_driver::Size>,
  ) -> Result<auv_driver::WindowMutationResult, CapabilityError> {
    let response = proto::window_service_client::WindowServiceClient::new(self.runner.transport()?)
      .set_window_frame(proto::SetWindowFrameRequest {
        window: Some(self.window_ref.clone()),
        origin: origin.map(|origin| proto::ScreenPoint {
          x: origin.x,
          y: origin.y,
        }),
        size: size.map(|size| proto::LogicalSize {
          width: size.width,
          height: size.height,
        }),
      })
      .await
      .map_err(capability_status)?
      .into_inner();
    window_mutation_result_from_proto(response.result, "SetWindowFrame")
  }

  /// Moves this window to `state`.
  pub async fn set_state(&self, state: auv_driver::WindowStateTarget) -> Result<auv_driver::WindowMutationResult, CapabilityError> {
    let response = proto::window_service_client::WindowServiceClient::new(self.runner.transport()?)
      .set_window_state(proto::SetWindowStateRequest {
        window: Some(self.window_ref.clone()),
        state: crate::protocol::window::encode_state_target(state) as i32,
      })
      .await
      .map_err(capability_status)?
      .into_inner();
    window_mutation_result_from_proto(response.result, "SetWindowState")
  }

  /// Raises this window and gives it keyboard focus, bringing its application
  /// to the front.
  pub async fn focus(&self) -> Result<auv_driver::WindowMutationResult, CapabilityError> {
    let response = proto::window_service_client::WindowServiceClient::new(self.runner.transport()?)
      .focus_window(proto::FocusWindowRequest {
        window: Some(self.window_ref.clone()),
      })
      .await
      .map_err(capability_status)?
      .into_inner();
    window_mutation_result_from_proto(response.result, "FocusWindow")
  }

  /// Captures the resolved window at native resolution.
  pub async fn capture(&self) -> Result<WindowCapture, CapabilityError> {
    self.capture_with(auv_driver::CaptureResolution::Native).await
  }

  /// Captures the resolved window at `resolution`.
  pub async fn capture_with(&self, resolution: auv_driver::CaptureResolution) -> Result<WindowCapture, CapabilityError> {
    let response = proto::window_service_client::WindowServiceClient::new(self.runner.transport()?)
      .capture_window(proto::CaptureWindowRequest {
        window: Some(self.window_ref.clone()),
        resolution: capture_resolution_to_proto(resolution) as i32,
        // TODO(capture-stream-client): window captures do not set a frame age
        // yet, and the typed client opens display stream leases only; the
        // Runner's default applies when a window stream is open.
        max_stream_frame_age: None,
      })
      .await
      .map_err(capability_status)?
      .into_inner();
    Ok(WindowCapture {
      window: window_from_proto(required(response.window, "CaptureWindow response omitted Window")?)?,
      capture: runner_capture_from_proto(required(response.capture, "CaptureWindow response omitted CapturedFrame")?)?,
    })
  }

  /// Finds text using default recognition options.
  pub async fn find_text(&self, query: impl Into<String>) -> Result<WindowTextRecognition, CapabilityError> {
    self.find_text_with(query, FindTextOptions::default()).await
  }

  /// Finds text using explicit recognition options.
  pub async fn find_text_with(&self, query: impl Into<String>, options: FindTextOptions) -> Result<WindowTextRecognition, CapabilityError> {
    let response = proto::window_service_client::WindowServiceClient::new(self.runner.transport()?)
      .find_window_text(proto::FindWindowTextRequest {
        window: Some(self.window_ref.clone()),
        query: query.into(),
        region: relative_region(options.region),
        screen_region: screen_region(options.region),
        custom_words: options.custom_words,
        recognition_languages: options.recognition_languages,
      })
      .await
      .map_err(capability_status)?
      .into_inner();
    Ok(WindowTextRecognition {
      window: window_from_proto(required(response.window, "FindWindowText response omitted Window")?)?,
      matches: ocr_matches_from_proto(response.matches)?,
      capture: runner_capture_from_proto(required(response.capture, "FindWindowText response omitted source capture")?)?,
    })
  }

  /// Delivers a click to this window, at a window-local point or at a
  /// position the Runner converts with the window's current frame.
  pub async fn click(
    &self,
    target: impl Into<PointerTarget>,
    options: auv_driver::ClickOptions,
  ) -> Result<WindowPointClick, CapabilityError> {
    let response = proto::input_service_client::InputServiceClient::new(self.runner.transport()?)
      .click_point(proto::ClickPointRequest {
        position: Some(self.pointer_position(target.into())),
        options: Some(click_options_to_proto(options)?),
        window: Some(self.window_ref.clone()),
      })
      .await
      .map_err(capability_status)?
      .into_inner();
    let point = required(response.window_point, "ClickPoint response omitted WindowPoint")?;
    let screen_point = required(response.screen_point, "ClickPoint response omitted ScreenPoint")?;
    Ok(WindowPointClick {
      window: window_from_proto(required(response.window, "ClickPoint response omitted Window")?)?,
      point: auv_driver::WindowPoint::new(point.x, point.y),
      screen_point: auv_driver::ScreenPoint::new(screen_point.x, screen_point.y),
      action: input_action_result_from_proto(required(response.action, "ClickPoint response omitted InputActionResult")?)?,
    })
  }

  fn pointer_position(&self, target: PointerTarget) -> proto::Position {
    crate::protocol::position::encode(match target {
      PointerTarget::Local(point) => auv_driver::Position {
        point: point.point(),
        coordinate_space: auv_driver::CoordinateSpace::Window(self.window_ref.window_id.clone()),
      },
      PointerTarget::Position(position) => position,
    })
  }

  /// Spreads one wheel scroll over time with a timing function. The stream
  /// yields started, progress, and completed events; dropping it cancels the
  /// remaining samples.
  pub async fn scroll_motion(
    &self,
    point: impl Into<PointerTarget>,
    motion: auv_driver::ScrollMotion,
    options: auv_driver::ScrollOptions,
  ) -> Result<ScrollMotionStream, CapabilityError> {
    let response = proto::window_service_client::WindowServiceClient::new(self.runner.transport()?)
      .scroll_window_with_motion(proto::ScrollWindowWithMotionRequest {
        window: Some(self.window_ref.clone()),
        point: Some(self.pointer_position(point.into())),
        motion: Some(scroll_motion_to_proto(motion)?),
        options: Some(scroll_options_to_proto(options)?),
      })
      .await
      .map_err(capability_status)?
      .into_inner();
    Ok(ScrollMotionStream { inner: response })
  }

  /// Opens a live scroll stream at a window-local point. Delivery starts at
  /// zero velocity; steer it through the returned session.
  pub async fn scroll_stream(
    &self,
    point: impl Into<PointerTarget>,
    stream: auv_driver::ScrollStreamOptions,
    options: auv_driver::ScrollOptions,
  ) -> Result<ScrollStreamSession, CapabilityError> {
    let (requests, receiver) = tokio::sync::mpsc::channel(4);
    requests
      .send(proto::StreamWindowScrollRequest {
        event: Some(proto::stream_window_scroll_request::Event::Begin(proto::StreamScrollBegin {
          window: Some(self.window_ref.clone()),
          point: Some(self.pointer_position(point.into())),
          options: Some(scroll_options_to_proto(options)?),
          sample_rate_hz: stream.sample_rate_hz,
          max_acceleration: stream.max_acceleration,
          lease: Some(duration_to_proto(stream.lease)?),
        })),
      })
      .await
      .map_err(|_| CapabilityError::InvalidResponse("StreamScroll request stream failed to open".into()))?;
    let responses = proto::window_service_client::WindowServiceClient::new(self.runner.transport()?)
      .stream_window_scroll(tokio_stream::wrappers::ReceiverStream::new(receiver))
      .await
      .map_err(capability_status)?
      .into_inner();
    Ok(ScrollStreamSession {
      requests,
      responses,
    })
  }

  /// Scrolls in steps at a window-local point, observing after each step on
  /// the Runner, until the end, visible text, the caller's decision, or the
  /// step budget. With `await_decisions`, answer each update that awaits
  /// a decision through [`ScrollUntilSession::decide`].
  pub async fn scroll_until(
    &self,
    point: impl Into<PointerTarget>,
    request: auv_scan::ScrollUntilRequest,
    options: auv_driver::ScrollOptions,
    await_decisions: bool,
  ) -> Result<ScrollUntilSession, CapabilityError> {
    let (requests, receiver) = tokio::sync::mpsc::channel(4);
    requests
      .send(proto::ScrollWindowUntilRequest {
        event: Some(proto::scroll_window_until_request::Event::Begin(scroll_until_begin_to_proto(
          self.window_ref.clone(),
          self.pointer_position(point.into()),
          request,
          options,
          await_decisions,
        )?)),
      })
      .await
      .map_err(|_| CapabilityError::InvalidResponse("ScrollUntil request stream failed to open".into()))?;
    let responses = proto::window_service_client::WindowServiceClient::new(self.runner.transport()?)
      .scroll_window_until(tokio_stream::wrappers::ReceiverStream::new(receiver))
      .await
      .map_err(capability_status)?
      .into_inner();
    Ok(ScrollUntilSession {
      requests,
      responses,
    })
  }

  /// Runs [`Self::scroll_until`] with a client-side predicate: returning
  /// `true` for an update stops the loop as `predicate_satisfied`.
  /// Updates the Runner already ends are not passed to `predicate`.
  pub async fn scroll_until_with(
    &self,
    point: impl Into<PointerTarget>,
    request: auv_scan::ScrollUntilRequest,
    options: auv_driver::ScrollOptions,
    mut predicate: impl FnMut(&auv_scan::ScrollUntilUpdate<RunnerCapture>) -> bool,
  ) -> Result<auv_scan::ScrollUntilResult, CapabilityError> {
    let mut session = self.scroll_until(point, request, options, true).await?;
    while let Some(event) = session.next().await? {
      match event {
        ScrollUntilEvent::Update {
          update,
          awaiting_decision: true,
        } => {
          let decision = if predicate(&update) {
            auv_scan::ScrollUntilDecision::Stop
          } else {
            auv_scan::ScrollUntilDecision::Continue
          };
          session.decide(decision).await?;
        }
        ScrollUntilEvent::Update { .. } => {}
        ScrollUntilEvent::Completed(result) => return Ok(result),
      }
    }
    Err(CapabilityError::InvalidResponse("ScrollUntil ended without a completed event".into()))
  }

  /// Delivers a wheel scroll at a window-local point.
  ///
  /// `scroll` is in logical pixels, positive toward later content (down/right).
  pub async fn scroll(
    &self,
    point: impl Into<PointerTarget>,
    scroll: auv_driver::Scroll,
    options: auv_driver::ScrollOptions,
  ) -> Result<WindowPointScroll, CapabilityError> {
    let response = proto::window_service_client::WindowServiceClient::new(self.runner.transport()?)
      .scroll_window(proto::ScrollWindowRequest {
        window: Some(self.window_ref.clone()),
        point: Some(self.pointer_position(point.into())),
        scroll: Some(proto::Scroll {
          delta_x: scroll.delta_x,
          delta_y: scroll.delta_y,
        }),
        options: Some(scroll_options_to_proto(options)?),
      })
      .await
      .map_err(capability_status)?
      .into_inner();
    let point = required(response.point, "ScrollWindow response omitted WindowPoint")?;
    let scroll = required(response.scroll, "ScrollWindow response omitted Scroll")?;
    Ok(WindowPointScroll {
      window: window_from_proto(required(response.window, "ScrollWindow response omitted Window")?)?,
      point: auv_driver::WindowPoint::new(point.x, point.y),
      scroll: auv_driver::Scroll::new(scroll.delta_x, scroll.delta_y),
      action: input_action_result_from_proto(required(response.action, "ScrollWindow response omitted InputActionResult")?)?,
    })
  }

  /// Types text into this window. The policy defaults to
  /// `ForegroundPreferred`: the window is brought to the front and focused
  /// first, so the text cannot land in another app. Background policies post
  /// to the window's process, so the control must already have keyboard focus.
  pub async fn type_text(&self, text: impl Into<String>) -> Result<auv_driver::InputActionResult, CapabilityError> {
    self
      .type_text_with(
        text,
        auv_driver::TypeTextOptions {
          policy: auv_driver::InputPolicy::ForegroundPreferred,
          ..Default::default()
        },
      )
      .await
  }

  /// Types text into this window with explicit options, including the policy.
  pub async fn type_text_with(
    &self,
    text: impl Into<String>,
    options: auv_driver::TypeTextOptions,
  ) -> Result<auv_driver::InputActionResult, CapabilityError> {
    self
      .keyboard(auv_driver::KeyboardInput::TypeText {
        text: text.into(),
        options,
      })
      .await
  }

  /// Presses one key combination in this window, e.g. `"cmd+a"` or
  /// `"return"` (see `auv_driver::split_key_combination`). Same policy
  /// default and focus rules as [`Self::type_text`].
  pub async fn press_keys(&self, combination: &str) -> Result<auv_driver::InputActionResult, CapabilityError> {
    self
      .press_keys_with(
        auv_driver::PressKeysOptions {
          keys: auv_driver::split_key_combination(combination),
          ..Default::default()
        },
        auv_driver::InputPolicy::ForegroundPreferred,
      )
      .await
  }

  /// Presses keys in this window with explicit options and policy, e.g. to
  /// repeat a combination.
  pub async fn press_keys_with(
    &self,
    options: auv_driver::PressKeysOptions,
    policy: auv_driver::InputPolicy,
  ) -> Result<auv_driver::InputActionResult, CapabilityError> {
    self.keyboard(auv_driver::KeyboardInput::PressKeys { options, policy }).await
  }

  /// Delivers one keyboard action with this window as the recipient. The
  /// Runner checks the recipient's identity before delivery.
  async fn keyboard(&self, input: auv_driver::KeyboardInput) -> Result<auv_driver::InputActionResult, CapabilityError> {
    let target = auv_driver::InputTarget::Window(self.window.clone());
    let actions = self.runner.input().input_keyboard(&target, vec![input], false).await?;
    actions
      .and_then(|mut actions| (!actions.is_empty()).then(|| actions.remove(0)))
      .ok_or_else(|| CapabilityError::InvalidResponse("PerformKeyboardInputs returned no action result".into()))
  }
}

/// Global input-delivery operations.
#[derive(Clone, Debug)]
pub struct InputClient {
  runner: RunnerClient,
}

/// macOS-specific capability groups.
#[derive(Clone, Debug)]
pub struct MacosClient {
  runner: RunnerClient,
}

impl MacosClient {
  /// Returns permission inspection operations.
  pub fn permissions(&self) -> PermissionClient {
    PermissionClient {
      runner: self.runner.clone(),
    }
  }

  /// Returns system-wide media-control operations.
  pub fn media(&self) -> MediaControlClient {
    MediaControlClient {
      runner: self.runner.clone(),
    }
  }
}

/// macOS permission inspection operations.
#[derive(Clone, Debug)]
pub struct PermissionClient {
  runner: RunnerClient,
}

/// macOS system-wide media-control operations.
#[derive(Clone, Debug)]
pub struct MediaControlClient {
  runner: RunnerClient,
}

/// Application activation operations, addressed by the application id that
/// `windows().list()` reports on the Runner's platform.
#[derive(Clone, Debug)]
pub struct ApplicationClient {
  runner: RunnerClient,
}

/// Platform accessibility focus operations.
#[derive(Clone, Debug)]
pub struct AccessibilityClient {
  runner: RunnerClient,
}

impl AccessibilityClient {
  /// Focuses a text element using typed accessibility selection.
  pub async fn focus_text(&self, options: auv_driver::FocusTextOptions) -> Result<auv_driver::AxFocusResult, CapabilityError> {
    let selector = match options.selector {
      auv_driver::AxTextSelector::Query(query) => proto::focus_text_request::Selector::Query(query),
      auv_driver::AxTextSelector::Path(path) => proto::focus_text_request::Selector::Path(path),
    };
    let response = proto::accessibility_service_client::AccessibilityServiceClient::new(self.runner.transport()?)
      .focus_text(proto::FocusTextRequest {
        application: options.app,
        selector: Some(selector),
        expected_role: options.expected_role,
      })
      .await
      .map_err(capability_status)?
      .into_inner();
    ax_focus_result_from_proto(response)
  }
}

fn ax_focus_result_from_proto(response: proto::FocusTextResponse) -> Result<auv_driver::AxFocusResult, CapabilityError> {
  let result = required(response.result, "FocusText response omitted AxFocusResult")?;
  if result.app.trim().is_empty() || result.path.trim().is_empty() || result.role.trim().is_empty() {
    return Err(CapabilityError::InvalidResponse("FocusText response omitted resolved AX identity".to_string()));
  }
  Ok(auv_driver::AxFocusResult {
    app: result.app,
    pid: result.pid,
    path: result.path,
    role: result.role,
    title: result.title,
    value: result.value,
    query: result.query,
    input_action_result: input_action_result_from_proto(required(result.action, "FocusText response omitted InputActionResult")?)?,
  })
}

/// Reads one failed native action and validates its delivery progress.
fn input_action_progress_from_proto(failure: proto::InputActionFailure) -> Result<auv_driver::InputActionProgress, CapabilityError> {
  use auv_driver::InputActionProgress;
  use proto::input_action_failure::Progress;
  let progress = match required(failure.progress, "InputActionFailure omitted progress")? {
    Progress::NotDelivered(()) => InputActionProgress::NotDelivered,
    Progress::DeliveryUncertain(action) => InputActionProgress::DeliveryUncertain {
      action: input_action_result_from_proto(action)?,
    },
    Progress::Submitted(action) => InputActionProgress::Submitted {
      action: input_action_result_from_proto(action)?,
    },
  };
  progress.validate().map_err(CapabilityError::InvalidResponse)?;
  Ok(progress)
}

/// Projects known failed-action progress for the Runner's rich-error envelope.
pub fn input_action_progress_to_proto(progress: auv_driver::InputActionProgress) -> Result<proto::InputActionFailure, String> {
  use auv_driver::InputActionProgress;
  use proto::input_action_failure::Progress;
  progress.validate()?;
  let progress = match progress {
    InputActionProgress::NotDelivered => Progress::NotDelivered(()),
    InputActionProgress::DeliveryUncertain { action } => Progress::DeliveryUncertain(input_action_result_to_proto(action)?),
    InputActionProgress::Submitted { action } => Progress::Submitted(input_action_result_to_proto(action)?),
  };
  Ok(proto::InputActionFailure {
    progress: Some(progress),
  })
}

/// Converts a Driver wire result into the shared input-delivery contract.
pub fn input_action_result_from_proto(action: proto::InputActionResult) -> Result<auv_driver::InputActionResult, CapabilityError> {
  fn path(value: i32) -> Result<auv_driver::InputDeliveryPath, CapabilityError> {
    use proto::InputDeliveryPath as Wire;
    Ok(match Wire::try_from(value).map_err(|_| CapabilityError::InvalidResponse("unknown InputDeliveryPath".to_string()))? {
      Wire::Unspecified => return Err(CapabilityError::InvalidResponse("InputDeliveryPath was unspecified".to_string())),
      Wire::Noop => auv_driver::InputDeliveryPath::Noop,
      Wire::AxPress => auv_driver::InputDeliveryPath::AxPress,
      Wire::AxFocus => auv_driver::InputDeliveryPath::AxFocus,
      Wire::AxSetValue => auv_driver::InputDeliveryPath::AxSetValue,
      Wire::AxScroll => auv_driver::InputDeliveryPath::AxScroll,
      Wire::AxSelectedText => auv_driver::InputDeliveryPath::AxSelectedText,
      Wire::WindowTargetedMouse => auv_driver::InputDeliveryPath::WindowTargetedMouse,
      Wire::WindowTargetedWheel => auv_driver::InputDeliveryPath::WindowTargetedWheel,
      Wire::WindowTargetedKeyboard => auv_driver::InputDeliveryPath::WindowTargetedKeyboard,
      Wire::WindowTargetedKeyboardScroll => auv_driver::InputDeliveryPath::WindowTargetedKeyboardScroll,
      Wire::ClipboardPaste => auv_driver::InputDeliveryPath::ClipboardPaste,
      Wire::ForegroundSystemEvents => auv_driver::InputDeliveryPath::ForegroundSystemEvents,
      Wire::Unsupported => auv_driver::InputDeliveryPath::Unsupported,
    })
  }
  fn disturbance(value: i32) -> Result<auv_driver::DisturbanceLevel, CapabilityError> {
    use proto::DisturbanceLevel as Wire;
    Ok(match Wire::try_from(value).map_err(|_| CapabilityError::InvalidResponse("unknown DisturbanceLevel".to_string()))? {
      Wire::Unspecified => return Err(CapabilityError::InvalidResponse("DisturbanceLevel was unspecified".to_string())),
      Wire::None => auv_driver::DisturbanceLevel::None,
      Wire::Temporary => auv_driver::DisturbanceLevel::Temporary,
      Wire::Foreground => auv_driver::DisturbanceLevel::Foreground,
      Wire::Unknown => auv_driver::DisturbanceLevel::Unknown,
    })
  }

  let action = auv_driver::InputActionResult {
    selected_path: path(action.selected_path)?,
    attempts: action
      .attempts
      .into_iter()
      .map(|attempt| {
        Ok(auv_driver::InputAttempt {
          path: path(attempt.path)?,
          succeeded: attempt.succeeded,
          message: attempt.message,
        })
      })
      .collect::<Result<Vec<_>, CapabilityError>>()?,
    verified: action.verified,
    mouse_disturbance: disturbance(action.mouse_disturbance)?,
    focus_disturbance: disturbance(action.focus_disturbance)?,
    clipboard_disturbance: disturbance(action.clipboard_disturbance)?,
    applied_timing: action.applied_timing.map(applied_input_timing_from_proto).transpose()?,
  };
  action.validate().map_err(CapabilityError::InvalidResponse)?;
  Ok(action)
}

/// Converts the shared input-delivery contract into its Driver wire result.
pub fn input_action_result_to_proto(action: auv_driver::InputActionResult) -> Result<proto::InputActionResult, String> {
  fn path(value: auv_driver::InputDeliveryPath) -> proto::InputDeliveryPath {
    match value {
      auv_driver::InputDeliveryPath::Noop => proto::InputDeliveryPath::Noop,
      auv_driver::InputDeliveryPath::AxPress => proto::InputDeliveryPath::AxPress,
      auv_driver::InputDeliveryPath::AxFocus => proto::InputDeliveryPath::AxFocus,
      auv_driver::InputDeliveryPath::AxSetValue => proto::InputDeliveryPath::AxSetValue,
      auv_driver::InputDeliveryPath::AxScroll => proto::InputDeliveryPath::AxScroll,
      auv_driver::InputDeliveryPath::AxSelectedText => proto::InputDeliveryPath::AxSelectedText,
      auv_driver::InputDeliveryPath::WindowTargetedMouse => proto::InputDeliveryPath::WindowTargetedMouse,
      auv_driver::InputDeliveryPath::WindowTargetedWheel => proto::InputDeliveryPath::WindowTargetedWheel,
      auv_driver::InputDeliveryPath::WindowTargetedKeyboard => proto::InputDeliveryPath::WindowTargetedKeyboard,
      auv_driver::InputDeliveryPath::WindowTargetedKeyboardScroll => proto::InputDeliveryPath::WindowTargetedKeyboardScroll,
      auv_driver::InputDeliveryPath::ClipboardPaste => proto::InputDeliveryPath::ClipboardPaste,
      auv_driver::InputDeliveryPath::ForegroundSystemEvents => proto::InputDeliveryPath::ForegroundSystemEvents,
      auv_driver::InputDeliveryPath::Unsupported => proto::InputDeliveryPath::Unsupported,
    }
  }
  fn disturbance(value: auv_driver::DisturbanceLevel) -> proto::DisturbanceLevel {
    match value {
      auv_driver::DisturbanceLevel::None => proto::DisturbanceLevel::None,
      auv_driver::DisturbanceLevel::Temporary => proto::DisturbanceLevel::Temporary,
      auv_driver::DisturbanceLevel::Foreground => proto::DisturbanceLevel::Foreground,
      auv_driver::DisturbanceLevel::Unknown => proto::DisturbanceLevel::Unknown,
    }
  }

  action.validate()?;
  Ok(proto::InputActionResult {
    selected_path: path(action.selected_path) as i32,
    attempts: action
      .attempts
      .into_iter()
      .map(|attempt| proto::InputAttempt {
        path: path(attempt.path) as i32,
        succeeded: attempt.succeeded,
        message: attempt.message,
      })
      .collect(),
    mouse_disturbance: disturbance(action.mouse_disturbance) as i32,
    focus_disturbance: disturbance(action.focus_disturbance) as i32,
    clipboard_disturbance: disturbance(action.clipboard_disturbance) as i32,
    verified: action.verified,
    applied_timing: action.applied_timing.map(applied_input_timing_to_proto),
  })
}

fn applied_input_timing_from_proto(timing: proto::AppliedInputTiming) -> Result<auv_driver::AppliedInputTiming, CapabilityError> {
  // The record keeps whole milliseconds, the unit the drivers produce.
  let millis = |wait: Option<prost_types::Duration>, field: &'static str| -> Result<u64, CapabilityError> {
    let wait = duration_from_proto(required(wait, "AppliedInputTiming omitted a wait")?, field)?;
    Ok(u64::try_from(wait.as_millis()).unwrap_or(u64::MAX))
  };
  Ok(auv_driver::AppliedInputTiming {
    pointer_settle_ms: millis(timing.pointer_settle, "AppliedInputTiming.pointer_settle")?,
    button_hold_ms: millis(timing.button_hold, "AppliedInputTiming.button_hold")?,
    modifier_settle_ms: millis(timing.modifier_settle, "AppliedInputTiming.modifier_settle")?,
  })
}

fn applied_input_timing_to_proto(timing: auv_driver::AppliedInputTiming) -> proto::AppliedInputTiming {
  let wait = |millis: u64| {
    let wait = std::time::Duration::from_millis(millis);
    prost_types::Duration {
      // `u64::MAX` milliseconds is about 1.8e16 seconds, inside `i64`.
      seconds: wait.as_secs() as i64,
      nanos: wait.subsec_nanos() as i32,
    }
  };
  proto::AppliedInputTiming {
    pointer_settle: Some(wait(timing.pointer_settle_ms)),
    button_hold: Some(wait(timing.button_hold_ms)),
    modifier_settle: Some(wait(timing.modifier_settle_ms)),
  }
}

impl ApplicationClient {
  /// Activates one application by the application id that `windows().list()`
  /// reports on this Runner's platform, and returns explicit foreground
  /// verification. Platforms without activation fail with UNIMPLEMENTED.
  pub async fn activate(
    &self,
    application_id: impl Into<String>,
    settle: std::time::Duration,
  ) -> Result<auv_driver::ApplicationActivationResult, CapabilityError> {
    let application_id = application_id.into();
    let response = proto::application_service_client::ApplicationServiceClient::new(self.runner.transport()?)
      .activate_application(proto::ActivateApplicationRequest {
        application_id: application_id.clone(),
        settle: Some(duration_to_proto(settle)?),
      })
      .await
      .map_err(capability_status)?
      .into_inner();
    activation_result_from_proto(&application_id, response)
  }
}

fn activation_result_from_proto(
  requested_application_id: &str,
  response: proto::ActivateApplicationResponse,
) -> Result<auv_driver::ApplicationActivationResult, CapabilityError> {
  let result = crate::protocol::application::decode(response).map_err(|error| CapabilityError::InvalidResponse(error.to_string()))?;
  if result.requested_application_id != requested_application_id.trim() {
    return Err(CapabilityError::InvalidResponse("ActivateApplication response changed the requested application id".to_string()));
  }
  Ok(result)
}

impl MediaControlClient {
  /// Reads the current system-wide now-playing state.
  pub async fn now_playing(&self) -> Result<auv_media_macos::NowPlayingState, CapabilityError> {
    let response = macos_proto::media_service_client::MediaServiceClient::new(self.runner.transport()?)
      .get_now_playing(macos_proto::GetNowPlayingRequest {})
      .await
      .map_err(capability_status)?
      .into_inner();
    now_playing_from_proto(response)
  }

  /// Requests playback and returns before/after evidence.
  pub async fn play(&self) -> Result<auv_media_macos::output::MediaControlOutcome, CapabilityError> {
    let response = macos_proto::media_service_client::MediaServiceClient::new(self.runner.transport()?)
      .play_media(macos_proto::PlayMediaRequest {})
      .await
      .map_err(capability_status)?
      .into_inner();
    media_control_outcome_from_proto(response.outcome, "play")
  }

  /// Requests pause and returns before/after evidence.
  pub async fn pause(&self) -> Result<auv_media_macos::output::MediaControlOutcome, CapabilityError> {
    let response = macos_proto::media_service_client::MediaServiceClient::new(self.runner.transport()?)
      .pause_media(macos_proto::PauseMediaRequest {})
      .await
      .map_err(capability_status)?
      .into_inner();
    media_control_outcome_from_proto(response.outcome, "pause")
  }

  /// Toggles playback and returns before/after evidence.
  pub async fn toggle_play_pause(&self) -> Result<auv_media_macos::output::MediaControlOutcome, CapabilityError> {
    let response = macos_proto::media_service_client::MediaServiceClient::new(self.runner.transport()?)
      .toggle_media_playback(macos_proto::ToggleMediaPlaybackRequest {})
      .await
      .map_err(capability_status)?
      .into_inner();
    media_control_outcome_from_proto(response.outcome, "toggle")
  }

  /// Advances to the next track and returns before/after evidence.
  pub async fn next_track(&self) -> Result<auv_media_macos::output::MediaControlOutcome, CapabilityError> {
    let response = macos_proto::media_service_client::MediaServiceClient::new(self.runner.transport()?)
      .skip_to_next_track(macos_proto::SkipToNextTrackRequest {})
      .await
      .map_err(capability_status)?
      .into_inner();
    media_control_outcome_from_proto(response.outcome, "next")
  }

  /// Returns to the previous track and returns before/after evidence.
  pub async fn previous_track(&self) -> Result<auv_media_macos::output::MediaControlOutcome, CapabilityError> {
    let response = macos_proto::media_service_client::MediaServiceClient::new(self.runner.transport()?)
      .skip_to_previous_track(macos_proto::SkipToPreviousTrackRequest {})
      .await
      .map_err(capability_status)?
      .into_inner();
    media_control_outcome_from_proto(response.outcome, "previous")
  }
}

fn now_playing_from_proto(response: macos_proto::GetNowPlayingResponse) -> Result<auv_media_macos::NowPlayingState, CapabilityError> {
  let state = required(response.state, "GetNowPlaying response omitted state")?;
  now_playing_state_from_proto(state)
}

fn now_playing_state_from_proto(state: macos_proto::NowPlayingState) -> Result<auv_media_macos::NowPlayingState, CapabilityError> {
  for (field, value) in [
    ("duration_seconds", state.duration_seconds),
    ("elapsed_seconds", state.elapsed_seconds),
    ("playback_rate", state.playback_rate),
  ] {
    if value.is_some_and(|value| !value.is_finite()) {
      return Err(CapabilityError::InvalidResponse(format!("GetNowPlaying returned non-finite {field}")));
    }
  }
  Ok(auv_media_macos::NowPlayingState {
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

fn media_control_outcome_from_proto(
  outcome: Option<macos_proto::MediaControlOutcome>,
  command: &'static str,
) -> Result<auv_media_macos::output::MediaControlOutcome, CapabilityError> {
  let outcome = required(outcome, "media control response omitted outcome")?;
  let before = now_playing_state_from_proto(required(outcome.before, "media control outcome omitted before state")?)?;
  let after = now_playing_state_from_proto(required(outcome.after, "media control outcome omitted after state")?)?;
  Ok(auv_media_macos::output::MediaControlOutcome {
    command,
    before: auv_media_macos::output::build_now_playing_output(&before),
    after: auv_media_macos::output::build_now_playing_output(&after),
    verified: outcome.verified,
  })
}

impl PermissionClient {
  /// Probes the macOS permissions required by local driver capabilities.
  pub async fn probe(&self) -> Result<auv_driver::PermissionProbe, CapabilityError> {
    let response = macos_proto::permission_service_client::PermissionServiceClient::new(self.runner.transport()?)
      .probe_permissions(macos_proto::ProbePermissionsRequest {})
      .await
      .map_err(capability_status)?
      .into_inner();
    permission_probe_from_proto(response)
  }
}

fn permission_probe_from_proto(response: macos_proto::ProbePermissionsResponse) -> Result<auv_driver::PermissionProbe, CapabilityError> {
  Ok(auv_driver::PermissionProbe {
    screen_recording: permission_status_from_proto(response.screen_recording, "screen_recording")?,
    screen_capture_kit: permission_status_from_proto(response.screen_capture_kit, "screen_capture_kit")?,
    accessibility: permission_status_from_proto(response.accessibility, "accessibility")?,
    automation_to_system_events: permission_status_from_proto(response.automation_to_system_events, "automation_to_system_events")?,
  })
}

fn permission_status_from_proto(value: i32, field: &'static str) -> Result<auv_driver::PermissionStatus, CapabilityError> {
  match macos_proto::PermissionStatus::try_from(value) {
    Ok(macos_proto::PermissionStatus::Granted) => Ok(auv_driver::PermissionStatus::Granted),
    Ok(macos_proto::PermissionStatus::Missing) => Ok(auv_driver::PermissionStatus::Missing),
    Ok(macos_proto::PermissionStatus::Unknown) => Ok(auv_driver::PermissionStatus::Unknown),
    Ok(macos_proto::PermissionStatus::Unspecified) | Err(_) => {
      Err(CapabilityError::InvalidResponse(format!("ProbePermissions returned invalid {field} status")))
    }
  }
}

impl InputClient {
  /// Reads the OS pointer in logical screen coordinates without delivering
  /// input. This is not a logical mouse's last delivered position.
  pub async fn pointer_position(&self) -> Result<auv_driver::ScreenPoint, CapabilityError> {
    let response = proto::input_service_client::InputServiceClient::new(self.runner.transport()?)
      .get_pointer_position(proto::GetPointerPositionRequest {})
      .await
      .map_err(capability_status)?
      .into_inner();
    let point = required(response.point, "GetPointerPosition omitted point")?;
    if !point.x.is_finite() || !point.y.is_finite() {
      return Err(CapabilityError::InvalidResponse("GetPointerPosition returned non-finite coordinates".into()));
    }
    Ok(auv_driver::ScreenPoint::new(point.x, point.y))
  }

  /// Allocates logical mouse state on this Runner; zero remains the shared mouse.
  pub async fn create_mouse(&self) -> Result<u64, CapabilityError> {
    Ok(
      proto::input_service_client::InputServiceClient::new(self.runner.transport()?)
        .create_mouse(proto::CreateMouseRequest {})
        .await
        .map_err(capability_status)?
        .into_inner()
        .mouse,
    )
  }

  pub async fn remove_mouse(&self, mouse: u64) -> Result<auv_driver::InputActionResult, CapabilityError> {
    let response = proto::input_service_client::InputServiceClient::new(self.runner.transport()?)
      .delete_mouse(proto::DeleteMouseRequest { mouse })
      .await
      .map_err(capability_status)?
      .into_inner();
    input_action_result_from_proto(required(response.action, "RemoveMouse response omitted InputActionResult")?)
  }

  pub async fn mouse_down(
    &self,
    target: &auv_driver::InputTarget,
    mouse: u64,
    point: auv_driver::Point,
    button: auv_driver::MouseButton,
    timeout: std::time::Duration,
  ) -> Result<auv_driver::InputActionResult, CapabilityError> {
    let response = proto::input_service_client::InputServiceClient::new(self.runner.transport()?)
      .mouse_down(proto::MouseDownRequest {
        target: Some(input_target_to_proto(target)),
        mouse,
        point: Some(proto::ScreenPoint {
          x: point.x,
          y: point.y,
        }),
        button: mouse_button_to_proto(button) as i32,
        timeout: Some(duration_to_proto(timeout)?),
      })
      .await
      .map_err(capability_status)?
      .into_inner();
    input_action_result_from_proto(required(response.action, "MouseDown omitted action")?)
  }

  pub async fn mouse_up(&self, mouse: u64) -> Result<auv_driver::InputActionResult, CapabilityError> {
    let response = proto::input_service_client::InputServiceClient::new(self.runner.transport()?)
      .mouse_up(proto::MouseUpRequest { mouse })
      .await
      .map_err(capability_status)?
      .into_inner();
    input_action_result_from_proto(required(response.action, "MouseUp omitted action")?)
  }

  pub async fn drag_mouse(
    &self,
    movement: auv_driver::MoveMouseRequest,
    button: auv_driver::MouseButton,
  ) -> Result<(auv_driver::Point, auv_driver::InputActionResult), CapabilityError> {
    let response = proto::input_service_client::InputServiceClient::new(self.runner.transport()?)
      .drag_mouse(proto::DragMouseRequest {
        movement: Some(move_mouse_request_to_proto(movement)?),
        button: mouse_button_to_proto(button) as i32,
      })
      .await
      .map_err(capability_status)?
      .into_inner();
    let point = required(response.point, "DragMouse omitted point")?;
    let action = input_action_result_from_proto(required(response.action, "DragMouse omitted action")?)?;
    Ok((auv_driver::Point::new(point.x, point.y), action))
  }

  /// Executes one complete mouse motion request and returns its progress stream.
  pub async fn move_mouse(&self, request: auv_driver::MoveMouseRequest) -> Result<MouseMotionStream, CapabilityError> {
    let response = proto::input_service_client::InputServiceClient::new(self.runner.transport()?)
      .move_mouse(move_mouse_request_to_proto(request)?)
      .await
      .map_err(capability_status)?
      .into_inner();
    Ok(MouseMotionStream { inner: response })
  }

  /// Opens a bidirectional mouse motion stream. The server validates and
  /// executes the complete curve after `finish`.
  pub async fn stream_mouse_motion(&self, request: &auv_driver::MoveMouseRequest) -> Result<MouseMotionSession, CapabilityError> {
    let (requests, receiver) = tokio::sync::mpsc::channel(1);
    requests
      .send(proto::StreamMouseMotionRequest {
        event: Some(proto::stream_mouse_motion_request::Event::Begin(proto::StreamMouseMotionBegin {
          mouse: request.mouse,
          target: request.target.as_ref().map(input_target_to_proto),
          start: Some(mouse_start_to_proto(request.start)),
          curve_start: Some(mouse_curve_point_to_proto(request.curve.start)),
          mapping: Some(mouse_mapping_to_proto(request.mapping)),
          options: Some(mouse_options_to_proto(request.options)?),
        })),
      })
      .await
      .map_err(|_| CapabilityError::InvalidResponse("StreamMouseMotion request stream failed to open".into()))?;
    let responses = proto::input_service_client::InputServiceClient::new(self.runner.transport()?)
      .stream_mouse_motion(tokio_stream::wrappers::ReceiverStream::new(receiver))
      .await
      .map_err(capability_status)?
      .into_inner();
    Ok(MouseMotionSession {
      requests,
      responses,
    })
  }

  /// Clicks at a position. A window position is delivered to that window
  /// under `options.policy` and `window_strategy`; a screen or display
  /// position is a global click, which the Runner rejects when either differs
  /// from its default.
  pub async fn click(&self, target: &impl auv_driver::Positional, options: auv_driver::ClickOptions) -> Result<PointClick, CapabilityError> {
    let position = target.position().map_err(|error| CapabilityError::InvalidArgument(error.to_string()))?;
    let global = !matches!(position.coordinate_space, auv_driver::CoordinateSpace::Window(_));
    // Default window options mean "not requested" for a global click; the
    // Runner rejects anything else rather than ignore it.
    let defaults = auv_driver::ClickOptions::default();
    let default_policy = options.policy == defaults.policy;
    let default_strategy = options.window_strategy == defaults.window_strategy;
    let mut wire_options = click_options_to_proto(options)?;
    if global && default_policy {
      wire_options.policy = proto::InputPolicy::Unspecified as i32;
    }
    if global && default_strategy {
      wire_options.window_strategy = proto::WindowClickStrategy::Unspecified as i32;
    }
    let response = proto::input_service_client::InputServiceClient::new(self.runner.transport()?)
      .click_point(proto::ClickPointRequest {
        position: Some(crate::protocol::position::encode(position)),
        options: Some(wire_options),
        window: None,
      })
      .await
      .map_err(capability_status)?
      .into_inner();
    let screen_point = required(response.screen_point, "ClickPoint response omitted ScreenPoint")?;
    Ok(PointClick {
      window: response.window.map(window_from_proto).transpose()?,
      window_point: response.window_point.map(|point| auv_driver::WindowPoint::new(point.x, point.y)),
      screen_point: auv_driver::ScreenPoint::new(screen_point.x, screen_point.y),
      action: input_action_result_from_proto(required(response.action, "ClickPoint response omitted InputActionResult")?)?,
    })
  }

  /// Scrolls at a screen or display position in the foreground, with no
  /// target window. A window position is rejected; scroll in a window through
  /// [`WindowClient::scroll`] instead.
  pub async fn scroll(
    &self,
    target: &impl auv_driver::Positional,
    scroll: auv_driver::Scroll,
    settle: std::time::Duration,
  ) -> Result<PointScroll, CapabilityError> {
    let position = target.position().map_err(|error| CapabilityError::InvalidArgument(error.to_string()))?;
    if matches!(position.coordinate_space, auv_driver::CoordinateSpace::Window(_)) {
      return Err(CapabilityError::InvalidArgument("a window position needs its window; use WindowClient::scroll".into()));
    }
    let response = proto::input_service_client::InputServiceClient::new(self.runner.transport()?)
      .scroll_point(proto::ScrollPointRequest {
        position: Some(crate::protocol::position::encode(position)),
        scroll: Some(proto::Scroll {
          delta_x: scroll.delta_x,
          delta_y: scroll.delta_y,
        }),
        settle: Some(duration_to_proto(settle)?),
      })
      .await
      .map_err(capability_status)?
      .into_inner();
    let screen_point = required(response.screen_point, "ScrollPoint response omitted ScreenPoint")?;
    Ok(PointScroll {
      screen_point: auv_driver::ScreenPoint::new(screen_point.x, screen_point.y),
      action: input_action_result_from_proto(required(response.action, "ScrollPoint response omitted InputActionResult")?)?,
    })
  }

  /// Execute ordered keyboard actions on an explicit recipient. Older Runners
  /// return UNIMPLEMENTED; never retry through a global foreground RPC.
  pub async fn input_keyboard(
    &self,
    target: &auv_driver::InputTarget,
    inputs: Vec<auv_driver::KeyboardInput>,
    dry_run: bool,
  ) -> Result<Option<Vec<auv_driver::InputActionResult>>, CapabilityError> {
    let expected_count = inputs.len();
    let request = proto::PerformKeyboardInputsRequest {
      target: Some(input_target_to_proto(target)),
      inputs: inputs.into_iter().map(keyboard_input_to_proto).collect::<Result<_, _>>()?,
      dry_run,
    };
    let response = proto::input_service_client::InputServiceClient::new(self.runner.transport()?)
      .perform_keyboard_inputs(request)
      .await
      .map_err(keyboard_capability_status)?
      .into_inner();
    if dry_run {
      if !response.actions.is_empty() {
        return Err(CapabilityError::InvalidResponse("PerformKeyboardInputs dry-run returned delivery evidence".into()));
      }
      return Ok(None);
    }
    if response.actions.len() != expected_count {
      return Err(CapabilityError::InvalidResponse("PerformKeyboardInputs omitted action results".into()));
    }
    response.actions.into_iter().map(input_action_result_from_proto).collect::<Result<_, _>>().map(Some)
  }

  /// Submit one key combination, with repetition and target semantics from PerformKeyboardInputs.
  pub async fn press_keys(
    &self,
    target: &auv_driver::InputTarget,
    options: auv_driver::PressKeysOptions,
    policy: auv_driver::InputPolicy,
    dry_run: bool,
  ) -> Result<Option<auv_driver::InputActionResult>, CapabilityError> {
    self
      .input_keyboard(target, vec![auv_driver::KeyboardInput::PressKeys { options, policy }], dry_run)
      .await
      .map(|actions| actions.map(|mut actions| actions.remove(0)))
  }

  /// Presses a bounded key combination until `key_up` or the Runner's release
  /// deadline. The returned ID belongs to this Runner and must be released on
  /// the same route; dropping it does not send a release request.
  pub async fn key_down(
    &self,
    target: &auv_driver::InputTarget,
    keys: Vec<String>,
    policy: auv_driver::InputPolicy,
    timeout: std::time::Duration,
  ) -> Result<(auv_driver::KeyboardHoldId, auv_driver::InputActionResult), CapabilityError> {
    if timeout.is_zero() || timeout > std::time::Duration::from_secs(30) {
      return Err(CapabilityError::InvalidArgument("keyboard hold timeout must be in (0, 30s]".into()));
    }

    let response = proto::input_service_client::InputServiceClient::new(self.runner.transport()?)
      .key_down(proto::KeyDownRequest {
        target: Some(input_target_to_proto(target)),
        keys,
        policy: input_policy_to_proto(policy) as i32,
        timeout: Some(duration_to_proto(timeout)?),
      })
      .await
      .map_err(capability_status)?
      .into_inner();
    if response.hold_id == 0 {
      return Err(CapabilityError::InvalidResponse("KeyDown returned zero hold ID".into()));
    }
    let action = input_action_result_from_proto(required(response.action, "KeyDown response omitted InputActionResult")?)?;
    Ok((response.hold_id, action))
  }

  /// Releases one key hold on this Runner. A timed-out, already released hold
  /// may return a no-op action from the Runner.
  pub async fn key_up(&self, hold_id: auv_driver::KeyboardHoldId) -> Result<auv_driver::InputActionResult, CapabilityError> {
    if hold_id == 0 {
      return Err(CapabilityError::InvalidArgument("keyboard hold ID must be nonzero".into()));
    }
    let response = proto::input_service_client::InputServiceClient::new(self.runner.transport()?)
      .key_up(proto::KeyUpRequest { hold_id })
      .await
      .map_err(capability_status)?
      .into_inner();
    input_action_result_from_proto(required(response.action, "KeyUp response omitted InputActionResult")?)
  }

  /// Hold one key combination for a bounded duration and report its release.
  pub async fn hold_keys(
    &self,
    target: &auv_driver::InputTarget,
    keys: Vec<String>,
    policy: auv_driver::InputPolicy,
    duration: std::time::Duration,
  ) -> Result<auv_driver::InputActionResult, CapabilityError> {
    if duration.is_zero() || duration > std::time::Duration::from_secs(30) {
      return Err(CapabilityError::InvalidArgument("keyboard hold duration must be in (0, 30s]".into()));
    }

    let response = proto::input_service_client::InputServiceClient::new(self.runner.transport()?)
      .hold_keys(proto::HoldKeysRequest {
        target: Some(input_target_to_proto(target)),
        keys,
        policy: input_policy_to_proto(policy) as i32,
        duration: Some(duration_to_proto(duration)?),
      })
      .await
      .map_err(keyboard_capability_status)?
      .into_inner();

    input_action_result_from_proto(required(response.action, "HoldKeys response omitted InputActionResult")?)
  }

  /// Types text using the supplied delivery policy.
  pub async fn type_text(
    &self,
    text: impl Into<String>,
    options: auv_driver::TypeTextOptions,
  ) -> Result<auv_driver::InputActionResult, CapabilityError> {
    let response = proto::input_service_client::InputServiceClient::new(self.runner.transport()?)
      .type_text(proto::TypeTextRequest {
        text: text.into(),
        options: Some(type_text_options_to_proto(options)?),
      })
      .await
      .map_err(capability_status)?
      .into_inner();
    input_action_result_from_proto(required(response.action, "TypeText response omitted InputActionResult")?)
  }

  /// Pastes text using the supplied clipboard policy.
  pub async fn paste_text(&self, options: auv_driver::PasteTextOptions) -> Result<auv_driver::InputActionResult, CapabilityError> {
    let text = options.text.clone();
    let response = proto::input_service_client::InputServiceClient::new(self.runner.transport()?)
      .paste_text(proto::PasteTextRequest {
        text,
        options: Some(paste_text_options_to_proto(options)?),
      })
      .await
      .map_err(capability_status)?
      .into_inner();
    input_action_result_from_proto(required(response.action, "PasteText response omitted InputActionResult")?)
  }
}

/// Optional OCR configuration shared by display and window searches.
#[derive(Clone, Debug, Default)]
pub struct FindTextOptions {
  /// Search only this part of the capture.
  pub region: Option<ImageRegion>,
  /// Extra recognition vocabulary.
  pub custom_words: Vec<String>,
  /// Ordered recognition language identifiers.
  pub recognition_languages: Vec<String>,
}

fn required<T>(value: Option<T>, message: &'static str) -> Result<T, CapabilityError> {
  value.ok_or_else(|| CapabilityError::InvalidResponse(message.to_string()))
}

fn duration_to_proto(value: std::time::Duration) -> Result<prost_types::Duration, CapabilityError> {
  Ok(prost_types::Duration {
    seconds: i64::try_from(value.as_secs())
      .map_err(|_| CapabilityError::InvalidArgument("duration exceeds the protocol range".to_string()))?,
    nanos: i32::try_from(value.subsec_nanos()).expect("subsecond nanoseconds fit i32"),
  })
}

fn duration_from_proto(value: prost_types::Duration, field: &'static str) -> Result<std::time::Duration, CapabilityError> {
  value.try_into().map_err(|_| CapabilityError::InvalidResponse(format!("{field} returned an invalid duration")))
}

fn move_mouse_request_to_proto(request: auv_driver::MoveMouseRequest) -> Result<proto::MoveMouseRequest, CapabilityError> {
  Ok(proto::MoveMouseRequest {
    mouse: request.mouse,
    target: request.target.as_ref().map(input_target_to_proto),
    start: Some(mouse_start_to_proto(request.start)),
    curve: Some(proto::MouseCurve {
      start: Some(mouse_curve_point_to_proto(request.curve.start)),
      segments: request.curve.segments.into_iter().map(mouse_segment_to_proto).collect(),
    }),
    mapping: Some(mouse_mapping_to_proto(request.mapping)),
    options: Some(mouse_options_to_proto(request.options)?),
  })
}

fn mouse_start_to_proto(value: auv_driver::MouseStart) -> proto::MouseStart {
  let source = match value {
    auv_driver::MouseStart::Current => proto::mouse_start::Source::Current(proto::MouseCurrentPosition {}),
    auv_driver::MouseStart::Screen(point) => proto::mouse_start::Source::Point(proto::ScreenPoint {
      x: point.x,
      y: point.y,
    }),
  };
  proto::MouseStart {
    source: Some(source),
  }
}

fn mouse_curve_point_to_proto(point: auv_driver::Point) -> proto::MouseCurvePoint {
  proto::MouseCurvePoint {
    x: point.x,
    y: point.y,
  }
}

fn mouse_segment_to_proto(value: auv_driver::MouseCubicBezierSegment) -> proto::MouseCubicBezierSegment {
  proto::MouseCubicBezierSegment {
    control_1: Some(mouse_curve_point_to_proto(value.control_1)),
    control_2: Some(mouse_curve_point_to_proto(value.control_2)),
    end: Some(mouse_curve_point_to_proto(value.end)),
  }
}

fn mouse_mapping_to_proto(value: auv_driver::MouseCurveMapping) -> proto::MouseCurveMapping {
  proto::MouseCurveMapping {
    width: value.width,
    height: value.height,
  }
}

fn mouse_options_to_proto(value: auv_driver::MouseMotionOptions) -> Result<proto::MouseMotionOptions, CapabilityError> {
  Ok(proto::MouseMotionOptions {
    duration: Some(duration_to_proto(value.duration)?),
    sample_rate_hz: value.sample_rate_hz,
    curve_tolerance: value.curve_tolerance,
  })
}

fn move_mouse_event_from_proto(value: proto::MoveMouseStreamResponse) -> Result<MouseMotionEvent, CapabilityError> {
  match required(value.event, "MoveMouse response omitted event")? {
    proto::move_mouse_stream_response::Event::Started(value) => mouse_started_from_proto(value),
    proto::move_mouse_stream_response::Event::Progress(value) => mouse_progress_from_proto(value),
    proto::move_mouse_stream_response::Event::Completed(value) => mouse_completed_from_proto(value),
  }
}

fn stream_mouse_motion_event_from_proto(value: proto::StreamMouseMotionResponse) -> Result<MouseMotionEvent, CapabilityError> {
  match required(value.event, "StreamMouseMotion response omitted event")? {
    proto::stream_mouse_motion_response::Event::Accepted(value) => Ok(MouseMotionEvent::Accepted {
      next_sequence: value.next_sequence,
    }),
    proto::stream_mouse_motion_response::Event::Started(value) => mouse_started_from_proto(value),
    proto::stream_mouse_motion_response::Event::Progress(value) => mouse_progress_from_proto(value),
    proto::stream_mouse_motion_response::Event::Completed(value) => mouse_completed_from_proto(value),
    proto::stream_mouse_motion_response::Event::Cancelled(_) => Ok(MouseMotionEvent::Cancelled),
  }
}

fn mouse_started_from_proto(value: proto::MouseMotionStarted) -> Result<MouseMotionEvent, CapabilityError> {
  let start = required(value.resolved_start, "mouse started event omitted resolved_start")?;
  Ok(MouseMotionEvent::Started {
    resolved_start: auv_driver::Point::new(start.x, start.y),
    planned_sample_count: value.planned_sample_count,
    duration: duration_from_proto(required(value.duration, "mouse started event omitted duration")?, "mouse duration")?,
  })
}

fn mouse_progress_from_proto(value: proto::MouseMotionProgress) -> Result<MouseMotionEvent, CapabilityError> {
  let point = required(value.point, "mouse progress event omitted point")?;
  Ok(MouseMotionEvent::Progress {
    sample_index: value.sample_index,
    point: auv_driver::Point::new(point.x, point.y),
    scheduled_elapsed: duration_from_proto(
      required(value.scheduled_elapsed, "mouse progress event omitted scheduled_elapsed")?,
      "mouse scheduled_elapsed",
    )?,
  })
}

fn mouse_completed_from_proto(value: proto::MouseMotionCompleted) -> Result<MouseMotionEvent, CapabilityError> {
  let point = required(value.point, "mouse completed event omitted point")?;
  Ok(MouseMotionEvent::Completed {
    point: auv_driver::Point::new(point.x, point.y),
    action: input_action_result_from_proto(required(value.action, "mouse completed event omitted InputActionResult")?)?,
  })
}

fn click_to_proto(value: auv_driver::Click) -> Result<proto::Click, CapabilityError> {
  let (count, interval) = match value {
    auv_driver::Click::Single => (1, None),
    auv_driver::Click::Double { interval } => (2, Some(duration_to_proto(interval)?)),
    auv_driver::Click::Repeated { count, interval } => (u32::from(count), Some(duration_to_proto(interval)?)),
  };
  if count > 1 && interval.as_ref().is_none_or(|value| value.seconds == 0 && value.nanos == 0) {
    return Err(CapabilityError::InvalidArgument("repeated click interval must be positive".to_string()));
  }
  Ok(proto::Click { count, interval })
}

fn input_target_to_proto(target: &auv_driver::InputTarget) -> proto::InputTarget {
  use proto::input_target::Recipient;
  proto::InputTarget {
    recipient: Some(match target {
      auv_driver::InputTarget::Foreground => Recipient::Foreground(true),
      auv_driver::InputTarget::Application { id } => Recipient::ApplicationId(id.clone()),
      auv_driver::InputTarget::Window(window) => Recipient::Window(proto::Window {
        r#ref: Some(proto::WindowRef {
          window_id: window.reference.id.clone(),
        }),
        process_id: window.process_id,
        ..Default::default()
      }),
    }),
  }
}

fn keyboard_input_to_proto(input: auv_driver::KeyboardInput) -> Result<proto::KeyboardInput, CapabilityError> {
  use proto::keyboard_input::Action;
  Ok(proto::KeyboardInput {
    action: Some(match input {
      auv_driver::KeyboardInput::PressKeys { options, policy } => Action::Press(proto::KeyboardPress {
        policy: input_policy_to_proto(policy) as i32,
        options: Some(proto::PressKeysOptions {
          keys: options.keys,
          count: Some(options.count),
          interval: Some(duration_to_proto(options.interval)?),
          settle: Some(duration_to_proto(options.settle)?),
        }),
      }),
      auv_driver::KeyboardInput::TypeText { text, options } => Action::TypeText(proto::TypeTextRequest {
        text,
        options: Some(type_text_options_to_proto(options)?),
      }),
      auv_driver::KeyboardInput::PasteText { options, policy } => Action::PasteText(proto::KeyboardPaste {
        text: options.text.clone(),
        options: Some(paste_text_options_to_proto(options)?),
        policy: input_policy_to_proto(policy) as i32,
      }),
    }),
  })
}

fn keyboard_capability_status(status: tonic::Status) -> CapabilityError {
  use prost::Message;
  if status.details().is_empty() {
    return capability_status(status);
  }
  let progress = match proto::KeyboardInputProgress::decode(status.details()) {
    Ok(progress) => progress,
    Err(error) => return CapabilityError::InvalidResponse(format!("invalid KeyboardInputProgress: {error}")),
  };
  let Some(index) = progress.action_index else {
    return CapabilityError::InvalidResponse("KeyboardInputProgress omitted action_index".into());
  };
  let completed = match progress.completed.into_iter().map(input_action_result_from_proto).collect::<Result<_, _>>() {
    Ok(completed) => completed,
    Err(error) => return error,
  };
  CapabilityError::KeyboardInput {
    source: ClientError::from_status("PerformKeyboardInputs", status),
    progress: auv_driver::KeyboardInputProgress {
      action_index: index as usize,
      completed,
      completed_presses: progress.completed_presses,
    },
  }
}

fn input_policy_to_proto(value: auv_driver::InputPolicy) -> proto::InputPolicy {
  match value {
    auv_driver::InputPolicy::BackgroundOnly => proto::InputPolicy::BackgroundOnly,
    auv_driver::InputPolicy::BackgroundPreferred => proto::InputPolicy::BackgroundPreferred,
    auv_driver::InputPolicy::ForegroundPreferred => proto::InputPolicy::ForegroundPreferred,
  }
}

fn text_submit_to_proto(value: auv_driver::TextSubmit) -> proto::TextSubmit {
  match value {
    auv_driver::TextSubmit::No => proto::TextSubmit::None,
    auv_driver::TextSubmit::Return => proto::TextSubmit::Return,
    auv_driver::TextSubmit::Search => proto::TextSubmit::Search,
    auv_driver::TextSubmit::Done => proto::TextSubmit::Done,
    auv_driver::TextSubmit::Go => proto::TextSubmit::Go,
  }
}

fn click_modifiers_to_proto(value: auv_driver::ClickModifiers) -> proto::ClickModifiers {
  // TODO(click-modifier-capabilities): mixed-version Runner negotiation awaits
  // an approved capability slice. Nonempty modifiers require both endpoints
  // to implement `2026-09-11-click-modifiers-contract.md`; old peers ignore them.
  proto::ClickModifiers {
    shift: value.shift,
    control: value.control,
    alt: value.alt,
    meta: value.meta,
  }
}

fn mouse_button_to_proto(button: auv_driver::MouseButton) -> proto::MouseButton {
  match button {
    auv_driver::MouseButton::Left => proto::MouseButton::Left,
    auv_driver::MouseButton::Right => proto::MouseButton::Right,
    auv_driver::MouseButton::Middle => proto::MouseButton::Middle,
  }
}

fn click_options_to_proto(value: auv_driver::ClickOptions) -> Result<proto::ClickOptions, CapabilityError> {
  Ok(proto::ClickOptions {
    button: mouse_button_to_proto(value.button) as i32,
    policy: input_policy_to_proto(value.policy) as i32,
    click: Some(click_to_proto(value.click)?),
    modifiers: Some(click_modifiers_to_proto(value.modifiers)),
    window_strategy: match value.window_strategy {
      auv_driver::WindowClickStrategy::ChromiumCompatible => proto::WindowClickStrategy::ChromiumCompatible,
      auv_driver::WindowClickStrategy::PidTargeted => proto::WindowClickStrategy::PidTargeted,
    } as i32,
  })
}

fn scroll_motion_to_proto(value: auv_driver::ScrollMotion) -> Result<proto::ScrollMotion, CapabilityError> {
  let auv_driver::MotionTiming::FixedDuration { duration, function } = value.timing;
  let function = match function {
    auv_driver::TimingFunction::Linear => {
      proto::motion_timing_function::Function::Standard(proto::StandardMotionTimingFunction::Linear as i32)
    }
    auv_driver::TimingFunction::EaseInCubic => {
      proto::motion_timing_function::Function::Standard(proto::StandardMotionTimingFunction::EaseInCubic as i32)
    }
    auv_driver::TimingFunction::EaseOutCubic => {
      proto::motion_timing_function::Function::Standard(proto::StandardMotionTimingFunction::EaseOutCubic as i32)
    }
    auv_driver::TimingFunction::EaseInOutCubic => {
      proto::motion_timing_function::Function::Standard(proto::StandardMotionTimingFunction::EaseInOutCubic as i32)
    }
    auv_driver::TimingFunction::CubicBezier { x1, y1, x2, y2 } => {
      proto::motion_timing_function::Function::CubicBezier(proto::CubicBezierMotionTimingFunction { x1, y1, x2, y2 })
    }
  };
  Ok(proto::ScrollMotion {
    total: Some(proto::Scroll {
      delta_x: value.total.delta_x,
      delta_y: value.total.delta_y,
    }),
    timing: Some(proto::scroll_motion::Timing::FixedDuration(proto::FixedDurationMotionTiming {
      duration: Some(duration_to_proto(duration)?),
      function: Some(proto::MotionTimingFunction {
        function: Some(function),
      }),
    })),
    sample_rate_hz: value.sample_rate_hz,
  })
}

fn scroll_motion_event_from_proto(value: proto::ScrollWindowWithMotionResponse) -> Result<ScrollMotionEvent, CapabilityError> {
  use proto::scroll_window_with_motion_response::Event;
  let scroll = |value: Option<proto::Scroll>, message: &'static str| {
    required(value, message).map(|scroll| auv_driver::Scroll::new(scroll.delta_x, scroll.delta_y))
  };
  match required(value.event, "ScrollWindowWithMotion response omitted event")? {
    Event::Started(value) => {
      let point = required(value.point, "scroll motion started event omitted point")?;
      Ok(ScrollMotionEvent::Started {
        window: window_from_proto(required(value.window, "scroll motion started event omitted window")?)?,
        point: auv_driver::WindowPoint::new(point.x, point.y),
        planned_sample_count: value.planned_sample_count,
        duration: duration_from_proto(required(value.duration, "scroll motion started event omitted duration")?, "scroll motion duration")?,
      })
    }
    Event::Progress(value) => Ok(ScrollMotionEvent::Progress {
      sample_index: value.sample_index,
      scheduled_elapsed: duration_from_proto(
        required(value.scheduled_elapsed, "scroll motion progress omitted scheduled_elapsed")?,
        "scroll motion scheduled_elapsed",
      )?,
      delivered: scroll(value.delivered, "scroll motion progress omitted delivered")?,
    }),
    Event::Completed(value) => Ok(ScrollMotionEvent::Completed {
      delivered: scroll(value.delivered, "scroll motion completed event omitted delivered")?,
      action: input_action_result_from_proto(required(value.action, "scroll motion completed event omitted action")?)?,
    }),
  }
}

fn scroll_stream_event_from_proto(value: proto::StreamWindowScrollResponse) -> Result<ScrollStreamEvent, CapabilityError> {
  use proto::stream_window_scroll_response::Event;
  let scroll = |value: Option<proto::Scroll>, message: &'static str| {
    required(value, message).map(|scroll| auv_driver::Scroll::new(scroll.delta_x, scroll.delta_y))
  };
  match required(value.event, "StreamScroll response omitted event")? {
    Event::Started(value) => {
      let point = required(value.point, "scroll stream started event omitted point")?;
      Ok(ScrollStreamEvent::Started {
        window: window_from_proto(required(value.window, "scroll stream started event omitted window")?)?,
        point: auv_driver::WindowPoint::new(point.x, point.y),
      })
    }
    Event::Progress(value) => {
      let velocity = required(value.velocity, "scroll stream progress omitted velocity")?;
      Ok(ScrollStreamEvent::Progress {
        elapsed: duration_from_proto(required(value.elapsed, "scroll stream progress omitted elapsed")?, "scroll stream elapsed")?,
        delivered: scroll(value.delivered, "scroll stream progress omitted delivered")?,
        velocity: auv_driver::ScrollVelocity::new(velocity.delta_x_per_second, velocity.delta_y_per_second),
      })
    }
    Event::Completed(value) => Ok(ScrollStreamEvent::Completed {
      delivered: scroll(value.delivered, "scroll stream completed event omitted delivered")?,
      action: value.action.map(input_action_result_from_proto).transpose()?,
      reason: match proto::ScrollStreamStopReason::try_from(value.reason) {
        Ok(proto::ScrollStreamStopReason::Stopped) => auv_driver::ScrollStreamStopReason::Stopped,
        Ok(proto::ScrollStreamStopReason::Cancelled) => auv_driver::ScrollStreamStopReason::Cancelled,
        Ok(proto::ScrollStreamStopReason::LeaseExpired) => auv_driver::ScrollStreamStopReason::LeaseExpired,
        Ok(proto::ScrollStreamStopReason::Unspecified) | Err(_) => {
          return Err(CapabilityError::InvalidResponse("scroll stream completed with an unknown stop reason".into()));
        }
      },
      elapsed: duration_from_proto(required(value.elapsed, "scroll stream completed event omitted elapsed")?, "scroll stream elapsed")?,
    }),
  }
}

fn scroll_until_begin_to_proto(
  window: proto::WindowRef,
  point: proto::Position,
  request: auv_scan::ScrollUntilRequest,
  options: auv_driver::ScrollOptions,
  await_decisions: bool,
) -> Result<proto::ScrollUntilBegin, CapabilityError> {
  let step = match request.step {
    auv_scan::ScrollUntilStep::Instant { delta } => proto::scroll_until_begin::Step::Instant(proto::Scroll {
      delta_x: delta.delta_x,
      delta_y: delta.delta_y,
    }),
    auv_scan::ScrollUntilStep::Motion { motion } => proto::scroll_until_begin::Step::Motion(scroll_motion_to_proto(motion)?),
  };
  let condition = match request.condition {
    auv_scan::ScrollUntilCondition::End => proto::scroll_until_begin::Condition::End(proto::ScrollUntilEnd {}),
    auv_scan::ScrollUntilCondition::TextVisible { query } => {
      proto::scroll_until_begin::Condition::TextVisible(proto::ScrollUntilTextVisible { query })
    }
  };
  Ok(proto::ScrollUntilBegin {
    window: Some(window),
    point: Some(point),
    step: Some(step),
    condition: Some(condition),
    max_steps: request.max_steps,
    settle: Some(duration_to_proto(request.settle)?),
    no_motion_confirmations: request.no_motion_confirmations,
    motion_region: request.motion_region.map(|region| auv_api_proto::auv::api::image::v1::RelativeRect {
      x: region.x,
      y: region.y,
      width: region.width,
      height: region.height,
    }),
    options: Some(scroll_options_to_proto(options)?),
    output: Some(proto::ScrollUntilOutputOptions {
      omit_text: !request.output.text,
    }),
    await_decisions,
  })
}

fn scroll_until_stop_reason_from_proto(value: i32) -> Result<Option<auv_scan::ScrollUntilStopReason>, CapabilityError> {
  Ok(match proto::ScrollUntilStopReason::try_from(value) {
    Ok(proto::ScrollUntilStopReason::Unspecified) => None,
    Ok(proto::ScrollUntilStopReason::EndByNoVisualProgress) => Some(auv_scan::ScrollUntilStopReason::EndByNoVisualProgress),
    Ok(proto::ScrollUntilStopReason::NoVisualProgressFromStart) => Some(auv_scan::ScrollUntilStopReason::NoVisualProgressFromStart),
    Ok(proto::ScrollUntilStopReason::TextVisible) => Some(auv_scan::ScrollUntilStopReason::TextVisible),
    Ok(proto::ScrollUntilStopReason::BudgetExhausted) => Some(auv_scan::ScrollUntilStopReason::BudgetExhausted),
    Ok(proto::ScrollUntilStopReason::PredicateSatisfied) => Some(auv_scan::ScrollUntilStopReason::PredicateSatisfied),
    Err(_) => return Err(CapabilityError::InvalidResponse("scroll-until reported an unknown stop reason".into())),
  })
}

fn scroll_until_event_from_proto(value: proto::ScrollWindowUntilResponse) -> Result<ScrollUntilEvent, CapabilityError> {
  use proto::scroll_window_until_response::Event;
  let scroll = |value: Option<proto::Scroll>, message: &'static str| {
    required(value, message).map(|scroll| auv_driver::Scroll::new(scroll.delta_x, scroll.delta_y))
  };
  let motion = |value: proto::ViewportPixelMotion| auv_scan::ViewportPixelMotion {
    estimated_shift: value.estimated_shift,
    normalized_diff: value.normalized_diff,
    no_motion: value.no_motion,
  };
  match required(value.event, "ScrollUntil response omitted event")? {
    Event::Update(value) => Ok(ScrollUntilEvent::Update {
      update: auv_scan::ScrollUntilUpdate {
        steps: value.steps,
        delivered: scroll(value.delivered, "scroll-until update omitted delivered")?,
        motion: value.motion.map(motion),
        no_motion_streak: value.no_motion_streak,
        capture: runner_capture_from_proto(required(value.capture, "scroll-until update omitted its capture")?)?,
        text: value.text.map(text_recognition_from_proto).transpose()?,
        stop: scroll_until_stop_reason_from_proto(value.stop)?,
      },
      awaiting_decision: value.awaiting_decision,
    }),
    Event::Completed(value) => Ok(ScrollUntilEvent::Completed(auv_scan::ScrollUntilResult {
      reason: scroll_until_stop_reason_from_proto(value.reason)?
        .ok_or_else(|| CapabilityError::InvalidResponse("scroll-until completed without a stop reason".into()))?,
      steps: value.steps,
      delivered: scroll(value.delivered, "scroll-until completion omitted delivered")?,
      action: value.action.map(input_action_result_from_proto).transpose()?,
      text_match: value
        .text_match
        .map(|matched| {
          let bounds = required(matched.bounds, "scroll-until text match omitted bounds")?;
          Ok::<_, CapabilityError>(auv_scan::ScrollUntilTextMatch {
            text: matched.text,
            bounds: auv_driver::Rect::new(bounds.x, bounds.y, bounds.width, bounds.height),
          })
        })
        .transpose()?,
      last_motion: value.last_motion.map(motion),
    })),
  }
}

fn scroll_options_to_proto(value: auv_driver::ScrollOptions) -> Result<proto::ScrollOptions, CapabilityError> {
  Ok(proto::ScrollOptions {
    policy: input_policy_to_proto(value.policy) as i32,
    delivery_candidates: value
      .delivery_strategy
      .candidates
      .into_iter()
      .map(|candidate| {
        let candidate = match candidate {
          auv_driver::ScrollDeliveryCandidate::AxScroll => proto::ScrollDeliveryCandidate::AxScroll,
          auv_driver::ScrollDeliveryCandidate::WindowTargetedWheel => proto::ScrollDeliveryCandidate::WindowTargetedWheel,
          auv_driver::ScrollDeliveryCandidate::WindowTargetedKeyboardScroll => proto::ScrollDeliveryCandidate::WindowTargetedKeyboardScroll,
          auv_driver::ScrollDeliveryCandidate::ForegroundHid => proto::ScrollDeliveryCandidate::ForegroundHid,
        };
        candidate as i32
      })
      .collect(),
    settle: Some(duration_to_proto(value.settle)?),
  })
}

fn type_text_options_to_proto(value: auv_driver::TypeTextOptions) -> Result<proto::TypeTextOptions, CapabilityError> {
  Ok(proto::TypeTextOptions {
    policy: input_policy_to_proto(value.policy) as i32,
    replace_existing: value.replace_existing,
    submit: text_submit_to_proto(value.submit) as i32,
    inter_char_delay: Some(duration_to_proto(value.inter_char_delay)?),
    allow_clipboard_fallback: value.allow_clipboard_fallback,
    settle: Some(duration_to_proto(value.settle)?),
  })
}

fn paste_text_options_to_proto(value: auv_driver::PasteTextOptions) -> Result<proto::PasteTextOptions, CapabilityError> {
  Ok(proto::PasteTextOptions {
    replace_existing: value.replace_existing,
    submit: text_submit_to_proto(value.submit) as i32,
    settle: Some(duration_to_proto(value.settle)?),
  })
}

fn rect_to_proto(value: auv_driver::Rect) -> proto::ScreenRect {
  proto::ScreenRect {
    x: value.origin.x,
    y: value.origin.y,
    width: value.size.width,
    height: value.size.height,
  }
}

/// The `region` field for an image region given as fractions.
fn relative_region(region: Option<ImageRegion>) -> Option<auv_api_proto::auv::api::image::v1::RelativeRect> {
  match region? {
    ImageRegion::Relative(value) => Some(auv_api_proto::auv::api::image::v1::RelativeRect {
      x: value.x,
      y: value.y,
      width: value.width,
      height: value.height,
    }),
    ImageRegion::Screen(_) => None,
  }
}

/// The `screen_region` field for an image region given in screen coordinates.
fn screen_region(region: Option<ImageRegion>) -> Option<proto::ScreenRect> {
  match region? {
    ImageRegion::Screen(area) => Some(rect_to_proto(area)),
    ImageRegion::Relative(_) => None,
  }
}

fn display_selector_to_proto(value: DisplaySelector) -> proto::DisplaySelector {
  let selector = match value {
    DisplaySelector::Id(display_id) => proto::display_selector::Selector::Display(proto::DisplayRef { display_id }),
    DisplaySelector::Name(name) => proto::display_selector::Selector::Name(name),
  };
  proto::DisplaySelector {
    selector: Some(selector),
  }
}

fn window_selector_to_proto(value: auv_driver::WindowSelector) -> Result<proto::WindowSelector, CapabilityError> {
  use auv_driver::TextMatcher;
  use proto::window_selector::{Application, Window};

  let app = value.app.ok_or_else(|| CapabilityError::InvalidArgument("Window selector must identify an application".to_string()))?;
  let application = match (app.id, app.name, app.process_id, app.frontmost) {
    (Some(TextMatcher::Exact(value)), None, None, false) => Application::ApplicationId(value),
    (None, Some(TextMatcher::Exact(value)), None, false) => Application::ApplicationName(value),
    (None, None, Some(value), false) if value > 0 => Application::ProcessId(value),
    (None, None, None, true) => Application::FrontmostApplication(true),
    _ => {
      return Err(CapabilityError::InvalidArgument(
        "Window application selector must contain exactly one supported exact match".to_string(),
      ));
    }
  };
  let window = match (value.title, value.main_visible) {
    (Some(TextMatcher::Exact(value)), false) => Window::TitleExact(value),
    (Some(TextMatcher::Contains(value)), false) => Window::TitleContains(value),
    (None, true) => Window::MainVisible(true),
    _ => return Err(CapabilityError::InvalidArgument("Window selector must identify exactly one window".to_string())),
  };
  Ok(proto::WindowSelector {
    application: Some(application),
    window: Some(window),
  })
}

fn display_from_proto(display: proto::Display) -> Result<auv_driver::Display, CapabilityError> {
  let frame = required(display.frame, "Display omitted its screen frame")?;
  Ok(auv_driver::Display {
    id: display.display_id,
    name: display.name,
    frame: auv_driver::Rect::new(frame.x, frame.y, frame.width, frame.height),
    coordinate_space: auv_driver::CoordinateSpace::Screen,
    scale_factor: display.scale_factor,
    is_primary: display.primary,
    is_builtin: display.builtin,
  })
}

fn window_from_proto(window: proto::Window) -> Result<auv_driver::Window, CapabilityError> {
  crate::protocol::window::decode(window).map_err(|error| CapabilityError::InvalidResponse(error.to_string()))
}

fn window_mutation_result_from_proto(
  result: Option<proto::WindowMutationResult>,
  rpc: &'static str,
) -> Result<auv_driver::WindowMutationResult, CapabilityError> {
  let result = result.ok_or_else(|| CapabilityError::InvalidResponse(format!("{rpc} response omitted WindowMutationResult")))?;
  crate::protocol::window::decode_mutation_result(result).map_err(|error| CapabilityError::InvalidResponse(error.to_string()))
}

/// A caller-owned image for `RecognizeText`, with its pixels.
fn image_frame_to_proto(capture: auv_driver::Capture) -> proto::ImageFrame {
  let (width, height) = capture.image.dimensions();
  proto::ImageFrame {
    origin: capture.origin.map(position_to_proto),
    image: Some(auv_api_proto::auv::api::image::v1::RgbaFrame {
      width,
      height,
      data: capture.image.into_raw(),
    }),
    bounds: Some(rect_to_proto(capture.bounds)),
    scale_factor: capture.scale_factor,
    backend: capture.backend,
    fallback_reason: capture.fallback_reason,
  }
}

fn ocr_matches_from_proto(matches: Vec<proto::TextMatch>) -> Result<auv_driver::OcrMatches, CapabilityError> {
  Ok(auv_driver::OcrMatches {
    matches: matches
      .into_iter()
      .map(|matched| {
        let bounds = required(matched.bounds, "text match omitted its screen bounds")?;
        Ok(auv_driver::OcrMatch {
          text: matched.text,
          confidence: matched.confidence,
          bounds: auv_driver::Rect::new(bounds.x, bounds.y, bounds.width, bounds.height),
        })
      })
      .collect::<Result<_, CapabilityError>>()?,
  })
}

fn text_recognition_from_proto(response: proto::RecognizeTextResponse) -> Result<auv_driver::TextRecognition, CapabilityError> {
  Ok(auv_driver::TextRecognition {
    origin: response.origin.map(position_from_proto).transpose()?,
    text: response.text,
    regions: response
      .regions
      .into_iter()
      .map(|region| {
        let bounds = required(region.bounds, "recognized text omitted its bounds")?;
        Ok(auv_driver::RecognizedText {
          text: region.text,
          bounds: auv_driver::Rect::new(bounds.x, bounds.y, bounds.width, bounds.height),
          confidence: region.confidence,
        })
      })
      .collect::<Result<_, CapabilityError>>()?,
  })
}

fn capture_resolution_to_proto(resolution: auv_driver::CaptureResolution) -> proto::CaptureResolution {
  match resolution {
    auv_driver::CaptureResolution::Native => proto::CaptureResolution::Native,
    auv_driver::CaptureResolution::Logical => proto::CaptureResolution::Logical,
  }
}

fn position_from_proto(position: proto::Position) -> Result<auv_driver::Position, CapabilityError> {
  crate::protocol::position::decode(position).map_err(|error| CapabilityError::InvalidResponse(error.to_string()))
}

#[cfg(test)]
#[path = "runner_test.rs"]
mod tests;
