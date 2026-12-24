//! `CaptureStreamService`: resident stream leases, frame, video and
//! recognition subscriptions, stream recordings, and captures answered from a
//! stream.

use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use auv_api_proto::auv::api::driver::v1 as proto;
use auv_api_proto::auv::api::driver::v1::capture_stream_service_server::CaptureStreamService;
use auv_driver::{CaptureResolution, FrameTime, SourceTimeKind, StreamConfig};
use futures_core::Stream;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tokio_util::sync::CancellationToken;
use tonic::{Request, Response, Status};

use super::capture_store::CaptureStore;
use super::capture_stream::{
  ExplicitLeases, Lease, Slot, SlotState, StreamCapture, StreamDriver, StreamOptions, StreamTarget, Streams, stream_fallback,
};
use super::stream_recognition::{self, DetectorLoader, Detectors};
use super::stream_recording::{self, Recordings};
use super::stream_video::{self, Encoders, VideoItem, VideoProfile};

const DEFAULT_MAX_FPS: u32 = 60;
const MAX_FPS: u32 = 120;
const DEFAULT_LEASE_IDLE: Duration = Duration::from_secs(60);
/// NOTICE(stream-video-viewer-queue): ~1.5 s at 60 fps, enough to replay a
/// GOP cache of up to 1 s to a late joiner; a viewer further behind skips to
/// the next key frame.
const VIEWER_QUEUE: usize = 90;

#[derive(Clone)]
pub(super) struct Service {
  streams: Streams,
  leases: ExplicitLeases,
  captures: CaptureStore,
  encoders: Encoders,
  recordings: Recordings,
  detectors: Arc<dyn DetectorLoader>,
  /// Stops the lease expiry task on shutdown.
  expiry: CancellationToken,
}

impl Service {
  /// Must be called inside the Runner's Tokio runtime: it starts the lease
  /// expiry task.
  ///
  /// Stream recordings write their open segments under `recordings_root`,
  /// which must outlive one Runner process so the next Runner's recovery
  /// sweep finds interrupted segments.
  pub(super) fn new(
    driver: Arc<dyn StreamDriver>,
    options: StreamOptions,
    captures: CaptureStore,
    recordings_root: std::path::PathBuf,
    detectors: Arc<dyn DetectorLoader>,
  ) -> Self {
    let service = Self {
      encoders: Encoders::new(Arc::clone(&driver)),
      recordings: Recordings::new(recordings_root),
      streams: Streams::new(driver, options),
      leases: ExplicitLeases::default(),
      captures,
      detectors,
      expiry: CancellationToken::new(),
    };
    let leases = service.leases.clone();
    let cancel = service.expiry.clone();
    tokio::spawn(async move { leases.run_expiry(cancel).await });
    service
  }

  pub(super) async fn shutdown(&self) {
    self.expiry.cancel();
    // Recordings first: they close their last segment from the encoder.
    self.recordings.shutdown().await;
    self.encoders.shutdown().await;
    self.leases.clear();
    self.streams.shutdown().await;
  }

  /// A capture of `window` from its open stream, stored in the capture store,
  /// or why it must be taken one-shot.
  pub(super) async fn capture_window(
    &self,
    window: &auv_driver::Window,
    resolution: CaptureResolution,
    max_age: Option<Duration>,
  ) -> Result<proto::CapturedFrame, proto::StreamFallback> {
    self.capture_target(&StreamTarget::Window(window.clone()), resolution, max_age).await
  }

  /// A capture of a display from its open stream, or why it must be taken
  /// one-shot. The display is resolved only when a display stream is open.
  pub(super) async fn capture_display(
    &self,
    selector: Option<String>,
    resolution: CaptureResolution,
    max_age: Option<Duration>,
  ) -> Result<(auv_driver::Display, proto::CapturedFrame), proto::StreamFallback> {
    if !self.streams.has_display_streams() {
      return Err(stream_fallback(proto::StreamFallbackCause::NoStream, "no capture stream is open for this display"));
    }
    let display = self.streams.driver().resolve_display(selector.as_deref()).map_err(|error| {
      stream_fallback(proto::StreamFallbackCause::TargetUnresolved, format!("the display could not be resolved: {error}"))
    })?;
    let capture = self.capture_target(&StreamTarget::Display(display.clone()), resolution, max_age).await?;
    Ok((display, capture))
  }

  async fn capture_target(
    &self,
    target: &StreamTarget,
    resolution: CaptureResolution,
    max_age: Option<Duration>,
  ) -> Result<proto::CapturedFrame, proto::StreamFallback> {
    let capture = self.streams.capture(target, resolution, max_age)?;
    self.leases.touch_stream(&capture.stream_id);
    store_stream_capture(&self.captures, capture).await.map_err(|error| {
      stream_fallback(proto::StreamFallbackCause::ReadFailed, format!("the stream frame could not be read: {}", error.message()))
    })
  }

  async fn lease_for(&self, selector: Option<proto::StreamSelector>, profile: Option<proto::StreamProfile>) -> Result<Lease, Status> {
    match selector.and_then(|selector| selector.selector) {
      Some(proto::stream_selector::Selector::Lease(lease)) => self.leases.share(&lease.lease_id),
      Some(proto::stream_selector::Selector::Target(target)) => self.open(target, profile).await,
      None => Err(Status::invalid_argument("stream is required")),
    }
  }

  async fn open(&self, target: proto::CaptureTarget, profile: Option<proto::StreamProfile>) -> Result<Lease, Status> {
    let driver = self.streams.driver();
    let target = match target.target {
      Some(proto::capture_target::Target::Window(window)) => {
        if window.window_id.trim().is_empty() {
          return Err(Status::invalid_argument("window.window_id is required"));
        }
        StreamTarget::Window(driver.resolve_window(&window.window_id).map_err(super::local_driver::driver_status)?)
      }
      // Platforms without a display stream backend answer UNIMPLEMENTED
      // through the `CaptureStreamCapability` default.
      Some(proto::capture_target::Target::Display(display)) => {
        let selector = super::local_driver::display_selector_from_proto(display.selector)?;
        StreamTarget::Display(driver.resolve_display(selector.as_deref()).map_err(super::local_driver::driver_status)?)
      }
      Some(proto::capture_target::Target::Region(_)) => {
        // TODO(capture-stream-region-targets): a region target reads a crop
        // of its display's stream; not part of this slice.
        return Err(Status::unimplemented("capture streams support window and display targets"));
      }
      None => return Err(Status::invalid_argument("target is required")),
    };
    self.streams.acquire(target, stream_config(profile)?).await
  }
}

fn stream_config(profile: Option<proto::StreamProfile>) -> Result<StreamConfig, Status> {
  let profile = profile.unwrap_or_default();
  let max_fps = match profile.max_fps {
    None => DEFAULT_MAX_FPS,
    Some(0) => return Err(Status::invalid_argument("profile.max_fps must be positive")),
    Some(fps) if fps > MAX_FPS => return Err(Status::invalid_argument(format!("profile.max_fps must be at most {MAX_FPS}"))),
    Some(fps) => fps,
  };
  let mut config = StreamConfig::default();
  config.resolution = super::local_driver::capture_resolution_from_proto(profile.resolution)?;
  config.max_fps = max_fps;
  Ok(config)
}

fn decimation(max_fps: u32) -> Result<Option<Duration>, Status> {
  match max_fps {
    0 => Ok(None),
    fps if fps > MAX_FPS => Err(Status::invalid_argument(format!("max_fps must be at most {MAX_FPS}"))),
    fps => Ok(Some(Duration::from_secs(1) / fps)),
  }
}

fn frame_time_to_proto(time: FrameTime) -> proto::FrameTime {
  proto::FrameTime {
    source_time_ns: time.source_time_ns,
    source_kind: match time.source_kind {
      SourceTimeKind::Unknown => proto::SourceTimeKind::Unspecified,
      SourceTimeKind::PresentTarget => proto::SourceTimeKind::PresentTarget,
      SourceTimeKind::Composite => proto::SourceTimeKind::Composite,
      SourceTimeKind::Capture => proto::SourceTimeKind::Capture,
    } as i32,
    arrival_time_ns: time.arrival_time_ns,
    source_sequence: time.source_sequence,
  }
}

/// Stores a stream frame as an ordinary capture. The first read of a frame
/// copies it to CPU pixels; a repeated read of the same frame returns the
/// same `CaptureRef` without copying again.
///
/// TODO(capture-stream-pinned-frames): the design keeps the frame's surface
/// pinned and copies pixels only on first use. This slice copies on the first
/// read of each frame (BGRA to RGBA), so `GetCaptureImage` stays unchanged.
async fn store_stream_capture(captures: &CaptureStore, capture: StreamCapture) -> Result<proto::CapturedFrame, Status> {
  let StreamCapture { stream_id, frame } = capture;
  let time = frame.time;
  let captures = captures.clone();
  tokio::task::spawn_blocking(move || {
    let mut stored =
      super::local_driver::stored_stream_frame_to_proto(&captures, &stream_id, &frame).map_err(super::local_driver::driver_status)?;
    stored.source = proto::CaptureSource::Stream as i32;
    stored.frame_time = Some(frame_time_to_proto(time));
    stored.stream = Some(proto::CaptureStreamRef { stream_id });
    Ok(stored)
  })
  .await
  .map_err(|error| Status::internal(format!("stream capture task failed: {error}")))?
}

type FrameEvents = Pin<Box<dyn Stream<Item = Result<proto::SubscribeFramesResponse, Status>> + Send>>;
type VideoEvents = Pin<Box<dyn Stream<Item = Result<proto::SubscribeVideoResponse, Status>> + Send>>;
type RecognitionEvents = Pin<Box<dyn Stream<Item = Result<proto::SubscribeRecognitionResponse, Status>> + Send>>;

/// What a subscription loop does with each new frame.
enum Next {
  Frame(Arc<auv_driver::StreamFrame>, u64),
  Status(proto::StreamStatus),
  End,
}

/// Waits for the next new frame or state change of a leased stream. Frames
/// the slot replaced while the consumer was busy are counted, never queued.
struct SlotReader {
  receiver: tokio::sync::watch::Receiver<Slot>,
  last_sequence: Option<u64>,
  last_state: SlotState,
}

impl SlotReader {
  fn new(lease: &Lease) -> Self {
    let mut receiver = lease.stream().subscribe();
    // The current frame counts as new: a subscriber joining a running stream
    // gets the newest frame at once.
    receiver.mark_changed();
    Self {
      receiver,
      last_sequence: None,
      last_state: SlotState::Opening,
    }
  }

  async fn next(&mut self, lease: &Lease) -> Next {
    loop {
      if self.receiver.changed().await.is_err() {
        return Next::End;
      }
      let slot = self.receiver.borrow_and_update().clone();
      // Every state change is reported except the first frame of an opening
      // stream, which the frame itself announces.
      let first_frame = self.last_state == SlotState::Opening && slot.state == SlotState::Live;
      if slot.state != self.last_state && !first_frame {
        self.last_state = slot.state.clone();
        return Next::Status(lease.stream().status());
      }
      self.last_state = slot.state.clone();
      let Some(frame) = slot.frame else {
        continue;
      };
      let sequence = frame.time.source_sequence;
      if self.last_sequence.is_some_and(|last| sequence <= last) {
        continue;
      }
      let skipped = self.last_sequence.map_or(0, |last| sequence - last - 1);
      self.last_sequence = Some(sequence);
      return Next::Frame(frame, skipped);
    }
  }
}

#[tonic::async_trait]
impl CaptureStreamService for Service {
  type SubscribeFramesStream = FrameEvents;
  type SubscribeVideoStream = VideoEvents;
  type SubscribeRecognitionStream = RecognitionEvents;

  async fn open_capture_stream(
    &self,
    request: Request<proto::OpenCaptureStreamRequest>,
  ) -> Result<Response<proto::OpenCaptureStreamResponse>, Status> {
    let request = request.into_inner();
    let target = request.target.ok_or_else(|| Status::invalid_argument("target is required"))?;
    let idle_timeout = match request.idle_timeout {
      None => DEFAULT_LEASE_IDLE,
      Some(duration) => Duration::try_from(duration).map_err(|_| Status::invalid_argument("idle_timeout must be non-negative"))?,
    };
    if idle_timeout.is_zero() {
      return Err(Status::invalid_argument("idle_timeout must be positive"));
    }
    let lease = self.open(target, request.profile).await?;
    let stream = lease.stream().id().to_string();
    let status = lease.stream().status();
    let lease_id = self.leases.insert(lease, idle_timeout);
    Ok(Response::new(proto::OpenCaptureStreamResponse {
      stream: Some(proto::CaptureStreamRef { stream_id: stream }),
      lease: Some(proto::StreamLeaseRef { lease_id }),
      status: Some(status),
    }))
  }

  async fn close_capture_stream(
    &self,
    request: Request<proto::CloseCaptureStreamRequest>,
  ) -> Result<Response<proto::CloseCaptureStreamResponse>, Status> {
    let lease = request.into_inner().lease.ok_or_else(|| Status::invalid_argument("lease is required"))?;
    if !self.leases.remove(&lease.lease_id) {
      return Err(Status::not_found(format!("capture stream lease {} was not found", lease.lease_id)));
    }
    Ok(Response::new(proto::CloseCaptureStreamResponse {}))
  }

  async fn subscribe_frames(
    &self,
    request: Request<proto::SubscribeFramesRequest>,
  ) -> Result<Response<Self::SubscribeFramesStream>, Status> {
    let request = request.into_inner();
    let interval = decimation(request.max_fps)?;
    let lease = self.lease_for(request.stream, request.profile).await?;
    let include_capture_ref = request.include_capture_ref;
    let captures = self.captures.clone();
    // One transport handoff slot: the latest-value slot is the only buffer.
    let (sender, receiver) = mpsc::channel(1);
    tokio::spawn(async move {
      let mut reader = SlotReader::new(&lease);
      let status = proto::SubscribeFramesResponse {
        event: Some(proto::subscribe_frames_response::Event::Status(lease.stream().status())),
      };
      if sender.send(Ok(status)).await.is_err() {
        return;
      }
      loop {
        let next = tokio::select! {
          _ = sender.closed() => break,
          next = reader.next(&lease) => next,
        };
        let event = match next {
          Next::End => break,
          Next::Status(status) => {
            let lost = status.state == proto::StreamState::Lost as i32;
            if sender
              .send(Ok(proto::SubscribeFramesResponse {
                event: Some(proto::subscribe_frames_response::Event::Status(status)),
              }))
              .await
              .is_err()
              || lost
            {
              break;
            }
            continue;
          }
          Next::Frame(frame, skipped) => {
            let capture = if include_capture_ref {
              let stored = store_stream_capture(
                &captures,
                StreamCapture {
                  stream_id: lease.stream().id().to_string(),
                  frame: Arc::clone(&frame),
                },
              )
              .await;
              match stored {
                Ok(stored) => Some(stored),
                Err(status) => {
                  let _ = sender.send(Err(status)).await;
                  break;
                }
              }
            } else {
              None
            };
            proto::subscribe_frames_response::Event::Frame(proto::StreamFrame {
              stream: Some(proto::CaptureStreamRef {
                stream_id: lease.stream().id().to_string(),
              }),
              time: Some(frame_time_to_proto(frame.time)),
              pixel_size: Some(auv_api_proto::auv::api::image::v1::PixelSize {
                width: frame.pixel_size.width,
                height: frame.pixel_size.height,
              }),
              capture,
              skipped_since_last: skipped,
              sent_time_ns: auv_driver::host_monotonic_ns(),
            })
          }
        };
        let started = tokio::time::Instant::now();
        if sender.send(Ok(proto::SubscribeFramesResponse { event: Some(event) })).await.is_err() {
          break;
        }
        if let Some(interval) = interval {
          tokio::time::sleep(interval.saturating_sub(started.elapsed())).await;
        }
      }
      drop(lease);
    });
    Ok(Response::new(Box::pin(ReceiverStream::new(receiver))))
  }

  async fn subscribe_video(&self, request: Request<proto::SubscribeVideoRequest>) -> Result<Response<Self::SubscribeVideoStream>, Status> {
    use proto::subscribe_video_response::Event;

    let request = request.into_inner();
    let profile = VideoProfile::from_proto(request.video)?;
    let lease = self.lease_for(request.stream, request.profile).await?;
    let encoder = self.encoders.get_or_start(lease.stream(), profile)?;
    let mut subscription = encoder.subscribe(VIEWER_QUEUE);
    drop(encoder);
    // A few messages of transport buffer; the subscription queue absorbs the
    // rest and skips to the next key frame when the viewer falls behind.
    let (sender, receiver) = mpsc::channel(4);
    tokio::spawn(async move {
      let mut slot = lease.stream().subscribe();
      let mut last_state = slot.borrow_and_update().state.clone();
      let status = proto::SubscribeVideoResponse {
        event: Some(Event::Status(lease.stream().status())),
      };
      if sender.send(Ok(status)).await.is_err() {
        return;
      }
      // Chunk timestamps start at 0 for each subscription.
      let mut base_ns = None;
      loop {
        let event = tokio::select! {
          _ = sender.closed() => break,
          changed = slot.changed() => {
            if changed.is_err() {
              break;
            }
            let state = slot.borrow_and_update().state.clone();
            // The first frame of an opening stream is announced by the
            // video itself.
            let first_frame = last_state == SlotState::Opening && state == SlotState::Live;
            let changed = state != last_state && !first_frame;
            last_state = state;
            if !changed {
              continue;
            }
            let status = lease.stream().status();
            let lost = status.state == proto::StreamState::Lost as i32;
            if sender.send(Ok(proto::SubscribeVideoResponse { event: Some(Event::Status(status)) })).await.is_err() || lost {
              break;
            }
            continue;
          }
          item = subscription.items.recv() => match item {
            None => break,
            Some(VideoItem::Format(format)) => Event::Config(stream_video::format_to_proto(&format)),
            Some(VideoItem::Gap { dropped, cause, detail }) => Event::Gap(stream_video::gap_to_proto(dropped, cause, detail)),
            Some(VideoItem::Chunk(chunk)) => {
              let time = chunk.time.source_time_ns.unwrap_or(chunk.time.arrival_time_ns);
              let base = *base_ns.get_or_insert(time);
              Event::Chunk(proto::VideoChunk {
                key: chunk.key,
                timestamp_us: (time - base) / 1000,
                data: chunk.data.clone(),
                time: Some(frame_time_to_proto(chunk.time)),
                encoded_time_ns: chunk.encoded_time_ns,
                sent_time_ns: auv_driver::host_monotonic_ns(),
              })
            }
            Some(VideoItem::Failed(status)) => {
              let _ = sender.send(Err(status)).await;
              break;
            }
          },
        };
        if sender.send(Ok(proto::SubscribeVideoResponse { event: Some(event) })).await.is_err() {
          break;
        }
      }
      drop(subscription);
      drop(lease);
    });
    Ok(Response::new(Box::pin(ReceiverStream::new(receiver))))
  }

  async fn start_stream_recording(
    &self,
    request: Request<proto::StartStreamRecordingRequest>,
  ) -> Result<Response<proto::StartStreamRecordingResponse>, Status> {
    let request = request.into_inner();
    let profile = VideoProfile::from_proto(request.video)?;
    let segment_duration = match request.segment_duration {
      None => stream_recording::DEFAULT_SEGMENT,
      Some(duration) => {
        let duration = Duration::try_from(duration).map_err(|_| Status::invalid_argument("segment_duration must be non-negative"))?;
        if duration < Duration::from_secs(1) {
          return Err(Status::invalid_argument("segment_duration must be at least 1 s"));
        }
        duration
      }
    };
    let lease = self.lease_for(request.stream, request.profile).await?;
    let encoder = self.encoders.get_or_start(lease.stream(), profile)?;
    let subscription = encoder.subscribe(stream_recording::QUEUE);
    drop(encoder);
    Ok(Response::new(self.recordings.start(lease, subscription, segment_duration).await?))
  }

  async fn stop_stream_recording(
    &self,
    request: Request<proto::StopStreamRecordingRequest>,
  ) -> Result<Response<proto::StopStreamRecordingResponse>, Status> {
    let recording = self.recordings.stop(&request.into_inner().stream_recording_id).await?;
    Ok(Response::new(proto::StopStreamRecordingResponse {
      recording: Some(recording),
    }))
  }

  async fn get_stream_recording(
    &self,
    request: Request<proto::GetStreamRecordingRequest>,
  ) -> Result<Response<proto::GetStreamRecordingResponse>, Status> {
    let recording = self.recordings.get(&request.into_inner().stream_recording_id)?;
    Ok(Response::new(proto::GetStreamRecordingResponse {
      recording: Some(recording),
    }))
  }

  /// One recognition worker per subscription reads the stream's latest-value
  /// slot. The stream's sink never waits on it: frames that arrive while the
  /// detectors run replace each other in the slot and are counted as
  /// skipped.
  ///
  /// TODO(stream-recognition-shared-worker): two subscriptions with the same
  /// detectors on one stream each run them; sharing one worker and fanning
  /// out its results waits for a consumer that subscribes twice.
  async fn subscribe_recognition(
    &self,
    request: Request<proto::SubscribeRecognitionRequest>,
  ) -> Result<Response<Self::SubscribeRecognitionStream>, Status> {
    use proto::subscribe_recognition_response::Event;

    let request = request.into_inner();
    let interval = decimation(request.max_fps)?;
    let detectors = stream_recognition::load_detectors(&self.detectors, request.detectors).await?;
    let lease = self.lease_for(request.stream, request.profile).await?;
    let include_capture_ref = request.include_capture_ref;
    let captures = self.captures.clone();
    let (sender, receiver) = mpsc::channel(1);
    tokio::spawn(async move {
      let mut reader = SlotReader::new(&lease);
      let status = proto::SubscribeRecognitionResponse {
        event: Some(Event::Status(lease.stream().status())),
      };
      if sender.send(Ok(status)).await.is_err() {
        return;
      }
      loop {
        let next = tokio::select! {
          _ = sender.closed() => break,
          next = reader.next(&lease) => next,
        };
        let (frame, skipped) = match next {
          Next::End => break,
          Next::Status(status) => {
            let lost = status.state == proto::StreamState::Lost as i32;
            let event = proto::SubscribeRecognitionResponse {
              event: Some(Event::Status(status)),
            };
            if sender.send(Ok(event)).await.is_err() || lost {
              break;
            }
            continue;
          }
          Next::Frame(frame, skipped) => (frame, skipped),
        };
        let started = tokio::time::Instant::now();
        let event = recognize_frame(lease.stream().id(), &detectors, frame, skipped, include_capture_ref, &captures).await.map(|result| {
          proto::SubscribeRecognitionResponse {
            event: Some(Event::Result(result)),
          }
        });
        let failed = event.is_err();
        if sender.send(event).await.is_err() || failed {
          break;
        }
        if let Some(interval) = interval {
          tokio::time::sleep(interval.saturating_sub(started.elapsed())).await;
        }
      }
      drop(lease);
    });
    Ok(Response::new(Box::pin(ReceiverStream::new(receiver))))
  }
}

/// Runs the subscription's detectors on one stream frame off the Runner
/// runtime, and pins the frame into the capture store when asked.
async fn recognize_frame(
  stream_id: &str,
  detectors: &Arc<Detectors>,
  frame: Arc<auv_driver::StreamFrame>,
  skipped: u64,
  include_capture_ref: bool,
  captures: &CaptureStore,
) -> Result<proto::RecognitionResult, Status> {
  let (worker_frame, worker_detectors) = (Arc::clone(&frame), Arc::clone(detectors));
  // Inference blocks for milliseconds per frame; keep it off the Runner
  // runtime.
  let (results, timing) = tokio::task::spawn_blocking(move || stream_recognition::recognize(&worker_frame, &worker_detectors))
    .await
    .map_err(|error| Status::internal(format!("recognition task failed: {error}")))??;
  let capture = if include_capture_ref {
    let capture = StreamCapture {
      stream_id: stream_id.to_string(),
      frame: Arc::clone(&frame),
    };
    Some(store_stream_capture(captures, capture).await?)
  } else {
    None
  };
  Ok(proto::RecognitionResult {
    stream: Some(proto::CaptureStreamRef {
      stream_id: stream_id.to_string(),
    }),
    time: Some(frame_time_to_proto(frame.time)),
    pixel_size: Some(auv_api_proto::auv::api::image::v1::PixelSize {
      width: frame.pixel_size.width,
      height: frame.pixel_size.height,
    }),
    detectors: results,
    capture,
    skipped_since_last: skipped,
    timing: Some(timing),
  })
}

#[cfg(test)]
#[path = "capture_stream_test.rs"]
mod tests;
