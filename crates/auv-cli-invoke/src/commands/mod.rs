pub mod app;
pub mod display;
pub mod input;
pub mod media_control;
mod ocr;
pub mod overlay;
pub mod scan;
pub mod screen;
pub mod window;

#[derive(serde::Serialize)]
pub struct CaptureResult<'a> {
  bounds: &'a auv_driver::Rect,
  pixel_dimensions: auv_driver::PixelSize,
  scale_factor: f64,
  backend: &'a str,
  fallback_reason: Option<&'a str>,
  /// `CaptureRef` of a Runner-held capture, for `GetCaptureImage` (MCP
  /// `capture_read_image`). In-process captures have no capture store.
  #[serde(skip_serializing_if = "Option::is_none")]
  capture_id: Option<&'a str>,
  /// Base64 ThumbHash of a Runner-held capture.
  #[serde(skip_serializing_if = "Option::is_none")]
  thumbhash: Option<String>,
  /// `one_shot` or `stream` (see "Capture on stream" in
  /// `docs/TERMS_AND_CONCEPTS.md`).
  source: &'static str,
  #[serde(skip_serializing_if = "Option::is_none")]
  stream: Option<StreamFrameResult<'a>>,
  #[serde(skip_serializing_if = "Option::is_none")]
  stream_fallback: Option<StreamFallbackResult<'a>>,
}

/// The stream frame a capture was answered from.
#[derive(serde::Serialize)]
struct StreamFrameResult<'a> {
  stream_id: &'a str,
  frame_time: FrameTimeResult,
}

/// NOTICE(capture-result-int64-strings): host monotonic nanoseconds and the
/// stream sequence are JSON strings, as the proto JSON mapping writes 64-bit
/// integers, so JavaScript clients never round them (owner decision Q6 in
/// docs/ai/references/invoke-cli/2026-12-25-mcp-capture-streams-design.md).
#[derive(serde::Serialize)]
struct FrameTimeResult {
  arrival_time_ns: String,
  #[serde(skip_serializing_if = "Option::is_none")]
  source_time_ns: Option<String>,
  source_kind: &'static str,
  source_sequence: String,
}

#[derive(serde::Serialize)]
struct StreamFallbackResult<'a> {
  cause: &'static str,
  detail: &'a str,
}

impl CaptureResult<'_> {
  /// `WIDTHxHEIGHT` for human reports.
  fn pixel_size_report(&self) -> String {
    format!("{}x{}", self.pixel_dimensions.width, self.pixel_dimensions.height)
  }

  /// `stream <id>` or `one-shot`, plus a fallback cause, for human reports.
  fn source_report(&self) -> String {
    match (&self.stream, &self.stream_fallback) {
      (Some(stream), _) => format!("stream {}", stream.stream_id),
      (None, Some(fallback)) => format!("one-shot (stream fallback: {}, {})", fallback.cause, fallback.detail),
      (None, None) => "one-shot".to_string(),
    }
  }
}

/// Facts of a Runner-held capture; the same JSON as an in-process capture,
/// plus its reference and stream provenance.
pub fn runner_capture_result(capture: &auv::client::runner::RunnerCapture) -> CaptureResult<'_> {
  use auv::client::runner::CaptureSource;
  use base64::Engine as _;

  let stream = match &capture.source {
    CaptureSource::OneShot => None,
    CaptureSource::Stream { stream, frame_time } => Some(StreamFrameResult {
      stream_id: stream.id(),
      frame_time: FrameTimeResult {
        arrival_time_ns: frame_time.arrival_time_ns.to_string(),
        source_time_ns: frame_time.source_time_ns.map(|time| time.to_string()),
        source_kind: match frame_time.source_kind {
          auv_driver::SourceTimeKind::PresentTarget => "present_target",
          auv_driver::SourceTimeKind::Composite => "composite",
          auv_driver::SourceTimeKind::Capture => "capture",
          _ => "unknown",
        },
        source_sequence: frame_time.source_sequence.to_string(),
      },
    }),
  };
  CaptureResult {
    bounds: &capture.bounds,
    pixel_dimensions: capture.pixel_size,
    scale_factor: capture.scale_factor,
    backend: &capture.backend,
    fallback_reason: capture.fallback_reason.as_deref(),
    capture_id: Some(capture.reference.id()),
    thumbhash: (!capture.thumbhash.is_empty()).then(|| base64::engine::general_purpose::STANDARD.encode(&capture.thumbhash)),
    source: if stream.is_some() {
      "stream"
    } else {
      "one_shot"
    },
    stream,
    stream_fallback: capture.stream_fallback.as_ref().map(|fallback| StreamFallbackResult {
      cause: fallback.cause.as_str(),
      detail: &fallback.detail,
    }),
  }
}

pub fn capture_result(capture: &auv_driver::Capture) -> CaptureResult<'_> {
  CaptureResult {
    bounds: &capture.bounds,
    pixel_dimensions: auv_driver::PixelSize::new(capture.image.width(), capture.image.height()),
    scale_factor: capture.scale_factor,
    backend: &capture.backend,
    fallback_reason: capture.fallback_reason.as_deref(),
    capture_id: None,
    thumbhash: None,
    // The in-process driver path opens no capture streams.
    source: "one_shot",
    stream: None,
    stream_fallback: None,
  }
}

#[derive(serde::Serialize)]
pub struct DisplayCaptureResult<'a> {
  display: &'a auv_driver::Display,
  capture: CaptureResult<'a>,
}

pub fn display_capture_result<'a>(display: &'a auv_driver::Display, capture: CaptureResult<'a>) -> DisplayCaptureResult<'a> {
  DisplayCaptureResult { display, capture }
}
