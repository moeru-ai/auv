//! Leases on Runner-owned capture streams (see "Capture Stream" in
//! `docs/TERMS_AND_CONCEPTS.md`).
//!
//! A lease keeps a stream open; while it is open, display and window
//! captures of its target answer from the stream's newest frame and report
//! [`CaptureSource::Stream`]. Pixels never travel through these calls.
//!
//! TODO(capture-stream-client-subscriptions): `SubscribeFrames`,
//! `SubscribeVideo` and stream recordings stay off the typed Rust client until
//! a Rust consumer needs them; the JS SDK covers the live viewer.

use auv_api_proto::auv::api::driver::v1 as proto;

use super::{
  CapabilityError, DisplaySelector, RunnerClient, capability_status, capture_resolution_to_proto, display_selector_to_proto,
  duration_to_proto, required,
};

/// Names one capture stream in the Runner that owns it. Like a
/// [`super::CaptureRef`], it is a Runner resource.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CaptureStreamRef(String);

impl CaptureStreamRef {
  pub fn new(id: impl Into<String>) -> Self {
    Self(id.into())
  }

  pub fn id(&self) -> &str {
    &self.0
  }
}

/// An explicit hold on a capture stream, owned by the caller that opened it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct StreamLeaseRef(String);

impl StreamLeaseRef {
  pub fn new(id: impl Into<String>) -> Self {
    Self(id.into())
  }

  pub fn id(&self) -> &str {
    &self.0
  }
}

/// Where a capture's pixels came from.
#[derive(Clone, Debug, PartialEq)]
pub enum CaptureSource {
  /// A single OS screenshot taken for the request.
  OneShot,
  /// The newest fresh frame of an open capture stream.
  Stream {
    stream: CaptureStreamRef,
    frame_time: auv_driver::FrameTime,
  },
}

/// Why a capture of a target with an open stream was taken one-shot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamFallback {
  pub cause: StreamFallbackCause,
  /// Human-readable detail, such as the age of a stale frame.
  pub detail: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamFallbackCause {
  TargetUnresolved,
  NoFrame,
  StaleFrame,
  Suspended,
  Lost,
  ReadFailed,
}

impl StreamFallbackCause {
  /// The snake_case name used by command results.
  pub fn as_str(self) -> &'static str {
    match self {
      Self::TargetUnresolved => "target_unresolved",
      Self::NoFrame => "no_frame",
      Self::StaleFrame => "stale_frame",
      Self::Suspended => "suspended",
      Self::Lost => "lost",
      Self::ReadFailed => "read_failed",
    }
  }
}

/// The delivery state of a capture stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamState {
  /// Opened; no frame has arrived yet.
  Opening,
  Live,
  /// The target is minimized, hidden or blank; frames resume by themselves.
  Suspended,
  /// The OS stopped the stream; it must be reopened.
  Lost,
  /// Windows only: the console display is off.
  DisplayOff,
}

impl StreamState {
  /// The snake_case name used by command results.
  pub fn as_str(self) -> &'static str {
    match self {
      Self::Opening => "opening",
      Self::Live => "live",
      Self::Suspended => "suspended",
      Self::Lost => "lost",
      Self::DisplayOff => "display_off",
    }
  }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamStatus {
  pub stream: CaptureStreamRef,
  pub state: StreamState,
  /// Why the stream is suspended, lost or display-off; empty otherwise.
  pub reason: String,
  /// Pixel size of the delivered frames; absent before the first frame.
  pub pixel_size: Option<auv_driver::PixelSize>,
}

/// What a capture stream lease holds.
// TODO(capture-stream-client-window-targets): window targets
// (`CaptureTarget.window`) are not exposed yet; add them when a Rust caller
// opens window stream leases. Region targets are not streamable on the wire
// (`TODO(capture-stream-region-targets)`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaptureStreamTarget {
  /// One display; `None` selects the primary display.
  Display(Option<DisplaySelector>),
}

/// How a stream is opened when no stream of the target runs yet, and how
/// long the lease survives without a capture.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CaptureStreamOptions {
  /// Must match the resolution of the captures that should use the stream:
  /// the Runner keeps one stream per target and resolution.
  pub resolution: auv_driver::CaptureResolution,
  /// Upper bound on OS frames per second; `None` takes the Runner default.
  pub max_fps: Option<u32>,
  /// The lease expires after this long without a capture answered from the
  /// stream; `None` takes the Runner default.
  pub idle_timeout: Option<std::time::Duration>,
}

/// A lease the caller holds until [`CaptureStreamsClient::close`] or its idle
/// timeout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenedCaptureStream {
  pub lease: StreamLeaseRef,
  pub stream: CaptureStreamRef,
  pub status: StreamStatus,
}

/// Capture stream leases on one routed Runner.
#[derive(Clone, Debug)]
pub struct CaptureStreamsClient {
  pub(super) runner: RunnerClient,
}

impl CaptureStreamsClient {
  /// Opens (or joins) the target's stream and holds it with a new lease.
  /// A Runner without a stream backend for the target fails as unsupported.
  pub async fn open(&self, target: CaptureStreamTarget, options: CaptureStreamOptions) -> Result<OpenedCaptureStream, CapabilityError> {
    let target = match target {
      CaptureStreamTarget::Display(selector) => proto::capture_target::Target::Display(proto::DisplayCaptureTarget {
        selector: selector.map(display_selector_to_proto),
      }),
    };
    let response = proto::capture_stream_service_client::CaptureStreamServiceClient::new(self.runner.transport()?)
      .open_capture_stream(proto::OpenCaptureStreamRequest {
        target: Some(proto::CaptureTarget {
          target: Some(target),
        }),
        profile: Some(proto::StreamProfile {
          resolution: capture_resolution_to_proto(options.resolution) as i32,
          max_fps: options.max_fps,
        }),
        idle_timeout: options.idle_timeout.map(duration_to_proto).transpose()?,
      })
      .await
      .map_err(capability_status)?
      .into_inner();
    let lease = required(response.lease, "OpenCaptureStream response omitted its lease")?;
    let stream = required(response.stream, "OpenCaptureStream response omitted its stream")?;
    if lease.lease_id.trim().is_empty() || stream.stream_id.trim().is_empty() {
      return Err(CapabilityError::InvalidResponse("OpenCaptureStream returned an empty lease or stream ID".into()));
    }
    Ok(OpenedCaptureStream {
      lease: StreamLeaseRef::new(lease.lease_id),
      stream: CaptureStreamRef::new(stream.stream_id),
      status: stream_status_from_proto(required(response.status, "OpenCaptureStream response omitted its status")?)?,
    })
  }

  /// Releases a lease. The stream stops shortly after its last lease ends.
  /// A lease that already expired fails as not found.
  pub async fn close(&self, lease: &StreamLeaseRef) -> Result<(), CapabilityError> {
    proto::capture_stream_service_client::CaptureStreamServiceClient::new(self.runner.transport()?)
      .close_capture_stream(proto::CloseCaptureStreamRequest {
        lease: Some(proto::StreamLeaseRef {
          lease_id: lease.id().to_string(),
        }),
      })
      .await
      .map_err(capability_status)?;
    Ok(())
  }
}

fn stream_status_from_proto(status: proto::StreamStatus) -> Result<StreamStatus, CapabilityError> {
  let stream = required(status.stream, "StreamStatus omitted its stream")?;
  let state = match proto::StreamState::try_from(status.state) {
    Ok(proto::StreamState::Opening) => StreamState::Opening,
    Ok(proto::StreamState::Live) => StreamState::Live,
    Ok(proto::StreamState::Suspended) => StreamState::Suspended,
    Ok(proto::StreamState::Lost) => StreamState::Lost,
    Ok(proto::StreamState::DisplayOff) => StreamState::DisplayOff,
    _ => return Err(CapabilityError::InvalidResponse("StreamStatus has an unspecified or unknown state".into())),
  };
  Ok(StreamStatus {
    stream: CaptureStreamRef::new(stream.stream_id),
    state,
    reason: status.reason,
    pixel_size: status.pixel_size.map(|size| auv_driver::PixelSize::new(size.width, size.height)),
  })
}

/// Reads the stream provenance of a `CapturedFrame`. `UNSPECIFIED` comes
/// from Runners that predate capture streams and reads as one-shot.
pub(super) fn capture_source_from_proto(capture: &proto::CapturedFrame) -> Result<CaptureSource, CapabilityError> {
  match proto::CaptureSource::try_from(capture.source) {
    Ok(proto::CaptureSource::Unspecified | proto::CaptureSource::OneShot) => Ok(CaptureSource::OneShot),
    Ok(proto::CaptureSource::Stream) => {
      let stream = capture.stream.as_ref().ok_or_else(|| CapabilityError::InvalidResponse("stream capture omitted its stream".into()))?;
      let time =
        capture.frame_time.as_ref().ok_or_else(|| CapabilityError::InvalidResponse("stream capture omitted its frame time".into()))?;
      Ok(CaptureSource::Stream {
        stream: CaptureStreamRef::new(stream.stream_id.clone()),
        frame_time: auv_driver::FrameTime {
          source_time_ns: time.source_time_ns,
          source_kind: match proto::SourceTimeKind::try_from(time.source_kind) {
            Ok(proto::SourceTimeKind::PresentTarget) => auv_driver::SourceTimeKind::PresentTarget,
            Ok(proto::SourceTimeKind::Composite) => auv_driver::SourceTimeKind::Composite,
            Ok(proto::SourceTimeKind::Capture) => auv_driver::SourceTimeKind::Capture,
            _ => auv_driver::SourceTimeKind::Unknown,
          },
          arrival_time_ns: time.arrival_time_ns,
          source_sequence: time.source_sequence,
        },
      })
    }
    Err(_) => Err(CapabilityError::InvalidResponse("CapturedFrame has an unknown source".into())),
  }
}

pub(super) fn stream_fallback_from_proto(fallback: Option<proto::StreamFallback>) -> Result<Option<StreamFallback>, CapabilityError> {
  let Some(fallback) = fallback else {
    return Ok(None);
  };
  let cause = match proto::StreamFallbackCause::try_from(fallback.cause) {
    Ok(proto::StreamFallbackCause::TargetUnresolved) => StreamFallbackCause::TargetUnresolved,
    Ok(proto::StreamFallbackCause::NoFrame) => StreamFallbackCause::NoFrame,
    Ok(proto::StreamFallbackCause::StaleFrame) => StreamFallbackCause::StaleFrame,
    Ok(proto::StreamFallbackCause::Suspended) => StreamFallbackCause::Suspended,
    Ok(proto::StreamFallbackCause::Lost) => StreamFallbackCause::Lost,
    Ok(proto::StreamFallbackCause::ReadFailed) => StreamFallbackCause::ReadFailed,
    _ => return Err(CapabilityError::InvalidResponse("StreamFallback has an unspecified or unknown cause".into())),
  };
  Ok(Some(StreamFallback {
    cause,
    detail: fallback.detail,
  }))
}
