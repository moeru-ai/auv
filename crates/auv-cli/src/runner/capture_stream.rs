//! Resident capture streams owned by the local Driver Runner.
//!
//! The registry keeps at most one OS stream per window and resolution. Every
//! consumer holds a [`Lease`]; the stream lingers briefly after its last lease
//! is released and then stops. Frames land in a latest-value slot: consumers
//! always read the newest frame and a slow consumer skips frames instead of
//! stalling the stream or other consumers. See "Capture Stream" in
//! `docs/TERMS_AND_CONCEPTS.md` and
//! `docs/ai/references/driver/2026-10-22-video-stream-first-capture-design.md`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use auv_api_proto::auv::api::driver::v1 as proto;
use auv_driver::{CaptureResolution, CaptureStream, FrameSink, StreamConfig, StreamFrame, StreamInterruption};
use tokio::sync::watch;
use tonic::Status;

/// What a capture stream records.
#[derive(Clone, Debug)]
pub(super) enum StreamTarget {
  Window(auv_driver::Window),
  Display(auv_driver::Display),
}

impl StreamTarget {
  /// The registry identity of the target: one stream per target and
  /// resolution.
  fn key(&self) -> String {
    match self {
      Self::Window(window) => format!("window:{}", window.reference.id),
      Self::Display(display) => format!("display:{}", display.id),
    }
  }
}

/// Opens OS streams and resolves window and display references; the OS
/// boundary.
pub(super) trait StreamOpener: Send + Sync + 'static {
  fn resolve(&self, window: proto::WindowRef) -> Result<auv_driver::Window, Status>;
  /// Resolves a display by id or name; `None` selects the primary display.
  fn resolve_display(&self, selector: Option<String>) -> Result<auv_driver::Display, Status>;
  fn open(&self, target: &StreamTarget, config: StreamConfig, sink: Arc<dyn FrameSink>) -> auv_driver::DriverResult<Box<dyn CaptureStream>>;
}

pub(super) struct DriverStreamOpener {
  pub(super) session: auv_driver::LocalDriverSession,
}

impl StreamOpener for DriverStreamOpener {
  fn resolve(&self, window: proto::WindowRef) -> Result<auv_driver::Window, Status> {
    super::local_driver::resolve_window_ref(&self.session, window)
  }

  fn resolve_display(&self, selector: Option<String>) -> Result<auv_driver::Display, Status> {
    let displays = self.session.display().list().map_err(super::local_driver::driver_status)?.displays;
    match selector {
      Some(selector) => displays.into_iter().find(|display| display.id == selector || display.name.as_deref() == Some(selector.as_str())),
      None => {
        let primary = displays.iter().position(|display| display.is_primary).unwrap_or(0);
        displays.into_iter().nth(primary)
      }
    }
    .ok_or_else(|| Status::not_found("the requested display was not found"))
  }

  fn open(&self, target: &StreamTarget, config: StreamConfig, sink: Arc<dyn FrameSink>) -> auv_driver::DriverResult<Box<dyn CaptureStream>> {
    #[cfg(target_os = "macos")]
    if let StreamTarget::Window(window) = target {
      return self.session.window().open_stream(window, config, sink);
    }
    // TODO(capture-stream-platform-backends): Windows/Linux openers land in
    // their approved platform slices. macOS display and region streams stay
    // deferred pending the target decision in the design (§9).
    let _ = (target, config, sink);
    Err(auv_driver::DriverError::unsupported("capture streams for this target on this platform"))
  }
}

/// Registry limits.
#[derive(Clone, Copy, Debug)]
pub(super) struct StreamOptions {
  pub max_streams: usize,
  /// How long a stream stays open after its last lease is released.
  pub linger: Duration,
}

impl Default for StreamOptions {
  fn default() -> Self {
    // NOTICE(capture-stream-defaults): eight live streams match the recent
    // frame buffer cap; a 10 s linger lets back-to-back commands on one window
    // reuse a stream. Both are provisional values from the design (§1.4, open
    // question 1) until stream open time is measured.
    Self {
      max_streams: 8,
      linger: Duration::from_secs(10),
    }
  }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct StreamKey {
  target: String,
  resolution: CaptureResolution,
}

/// The stream's newest frame and state, shared by every consumer.
#[derive(Clone, Debug)]
pub(super) struct Slot {
  pub frame: Option<Arc<StreamFrame>>,
  /// Host monotonic ns of the newest evidence that `frame` is current: its
  /// arrival, or a later "content unchanged" report from the OS.
  pub fresh_at_ns: i64,
  pub state: SlotState,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum SlotState {
  Opening,
  Live,
  Suspended(String),
  /// The console display is off; frames may still arrive (design §1.4).
  DisplayOff(String),
  Lost(String),
}

/// Writes OS stream callbacks into the latest-value slot. Runs on the
/// platform's capture thread, so it only hands frames on and wakes consumers.
struct SlotSink {
  stream_id: String,
  slot: Arc<watch::Sender<Slot>>,
  /// The backend of the previous frame, so a change (for example a DMA-BUF
  /// stream falling back to SHM) is logged once.
  backend: Mutex<String>,
}

impl FrameSink for SlotSink {
  fn frame(&self, frame: StreamFrame) {
    {
      let mut backend = self.backend.lock().expect("stream backend mutex poisoned");
      if *backend != frame.backend {
        tracing::info!(stream = %self.stream_id, backend = %frame.backend, width = frame.pixel_size.width, height = frame.pixel_size.height, "capture stream frame backend");
        backend.clone_from(&frame.backend);
      }
    }
    let frame = Arc::new(frame);
    self.slot.send_modify(|slot| {
      slot.fresh_at_ns = frame.time.arrival_time_ns;
      slot.frame = Some(frame);
      // A display that is off stays off until the OS says otherwise: the
      // compositor keeps pacing frames without it.
      if !matches!(slot.state, SlotState::DisplayOff(_) | SlotState::Lost(_)) {
        slot.state = SlotState::Live;
      }
    });
  }

  fn unchanged(&self, arrival_time_ns: i64) {
    // Freshness only; consumers wait for new content, so they are not woken.
    self.slot.send_if_modified(|slot| {
      slot.fresh_at_ns = arrival_time_ns;
      false
    });
  }

  fn interrupted(&self, interruption: StreamInterruption) {
    self.slot.send_modify(|slot| {
      if matches!(slot.state, SlotState::Lost(_)) {
        return;
      }
      slot.state = match interruption {
        StreamInterruption::Suspended { reason } => SlotState::Suspended(reason),
        StreamInterruption::DisplayOff { reason } => SlotState::DisplayOff(reason),
        StreamInterruption::Lost { reason } => SlotState::Lost(reason),
      };
    });
  }

  fn resumed(&self) {
    self.slot.send_if_modified(|slot| {
      if !matches!(slot.state, SlotState::Suspended(_) | SlotState::DisplayOff(_)) {
        return false;
      }
      slot.state = if slot.frame.is_some() {
        SlotState::Live
      } else {
        SlotState::Opening
      };
      true
    });
  }
}

// TODO(capture-stream-encoding): ordered frame taps and encoder ownership
// land with the approved encoding/recording slice, not the latest-frame core.
pub(super) struct LiveStream {
  pub id: String,
  pub target: StreamTarget,
  pub config: StreamConfig,
  slot: Arc<watch::Sender<Slot>>,
  holders: AtomicUsize,
  /// Counts releases of the last lease; only the newest release's linger may
  /// close the stream.
  releases: AtomicU64,
  source: Mutex<Option<Box<dyn CaptureStream>>>,
}

impl LiveStream {
  pub(super) fn subscribe(&self) -> watch::Receiver<Slot> {
    self.slot.subscribe()
  }

  pub(super) fn slot(&self) -> Slot {
    self.slot.borrow().clone()
  }

  /// Two frame intervals at the stream's frame rate, at most 100 ms (design
  /// §3.1).
  fn default_max_age(&self) -> Duration {
    (Duration::from_secs(2) / self.config.max_fps.max(1)).min(Duration::from_millis(100))
  }

  fn stop(&self) {
    let source = self.source.lock().expect("capture stream source mutex poisoned").take();
    if let Some(mut source) = source
      && let Err(error) = source.stop()
    {
      tracing::warn!(stream = %self.id, %error, "capture stream stop failed");
    }
  }

  pub(super) fn status(&self) -> proto::StreamStatus {
    let slot = self.slot();
    let (state, reason) = match &slot.state {
      SlotState::Opening => (proto::StreamState::Opening, String::new()),
      SlotState::Live => (proto::StreamState::Live, String::new()),
      SlotState::Suspended(reason) => (proto::StreamState::Suspended, reason.clone()),
      SlotState::DisplayOff(reason) => (proto::StreamState::DisplayOff, reason.clone()),
      SlotState::Lost(reason) => (proto::StreamState::Lost, reason.clone()),
    };
    proto::StreamStatus {
      stream: Some(proto::CaptureStreamRef {
        stream_id: self.id.clone(),
      }),
      state: state as i32,
      reason,
      pixel_size: slot.frame.map(|frame| auv_api_proto::auv::api::image::v1::PixelSize {
        width: frame.pixel_size.width,
        height: frame.pixel_size.height,
      }),
    }
  }
}

/// A consumer's hold on a stream. Dropping the last lease starts the linger.
pub(super) struct Lease {
  stream: Arc<LiveStream>,
  registry: Arc<Shared>,
}

impl Lease {
  pub(super) fn stream(&self) -> &Arc<LiveStream> {
    &self.stream
  }
}

impl Drop for Lease {
  fn drop(&mut self) {
    if self.stream.holders.fetch_sub(1, Ordering::SeqCst) != 1 {
      return;
    }
    let release = self.stream.releases.fetch_add(1, Ordering::SeqCst) + 1;
    let registry = Arc::clone(&self.registry);
    let stream = Arc::clone(&self.stream);
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
      // Only a Runner shutdown drops leases outside the runtime; it stops
      // every stream itself.
      return;
    };
    runtime.spawn(async move {
      tokio::time::sleep(registry.options.linger).await;
      registry.close_if_unheld(&stream, release).await;
    });
  }
}

struct Shared {
  opener: Arc<dyn StreamOpener>,
  options: StreamOptions,
  streams: tokio::sync::Mutex<HashMap<StreamKey, Arc<LiveStream>>>,
  next_id: AtomicU64,
}

impl Shared {
  /// Counts a new holder of `stream`. Holders only grow under the registry
  /// lock, so the linger check cannot race a new lease.
  async fn lease_on(registry: &Arc<Shared>, stream: &Arc<LiveStream>) -> Lease {
    let _streams = registry.streams.lock().await;
    stream.holders.fetch_add(1, Ordering::SeqCst);
    Lease {
      stream: Arc::clone(stream),
      registry: Arc::clone(registry),
    }
  }

  async fn close_if_unheld(&self, stream: &Arc<LiveStream>, release: u64) {
    let mut streams = self.streams.lock().await;
    let key = stream_key(&stream.target, stream.config.resolution);
    // Holders only grow under this lock, so an unheld stream stays unheld
    // until it is removed. A later release restarted the linger.
    if stream.holders.load(Ordering::SeqCst) != 0
      || stream.releases.load(Ordering::SeqCst) != release
      || !streams.get(&key).is_some_and(|current| Arc::ptr_eq(current, stream))
    {
      return;
    }
    streams.remove(&key);
    drop(streams);
    let stream = Arc::clone(stream);
    let _ = tokio::task::spawn_blocking(move || stream.stop()).await;
  }
}

fn stream_key(target: &StreamTarget, resolution: CaptureResolution) -> StreamKey {
  StreamKey {
    target: target.key(),
    resolution,
  }
}

/// The stream registry of one Runner.
#[derive(Clone)]
pub(super) struct Streams {
  shared: Arc<Shared>,
}

/// A capture answered from a stream, before its pixels are copied.
pub(super) struct StreamCapture {
  pub stream_id: String,
  pub frame: Arc<StreamFrame>,
}

impl Streams {
  pub(super) fn new(opener: Arc<dyn StreamOpener>, options: StreamOptions) -> Self {
    Self {
      shared: Arc::new(Shared {
        opener,
        options,
        streams: tokio::sync::Mutex::new(HashMap::new()),
        next_id: AtomicU64::new(1),
      }),
    }
  }

  pub(super) fn resolve(&self, window: proto::WindowRef) -> Result<auv_driver::Window, Status> {
    self.shared.opener.resolve(window)
  }

  pub(super) fn resolve_display(&self, selector: Option<String>) -> Result<auv_driver::Display, Status> {
    self.shared.opener.resolve_display(selector)
  }

  /// Whether any display stream is open, so display captures can skip
  /// resolving the display when no stream could answer them.
  pub(super) async fn has_display_streams(&self) -> bool {
    self.shared.streams.lock().await.keys().any(|key| key.target.starts_with("display:"))
  }

  /// Leases the stream of `target` at `config.resolution`, opening it when
  /// none runs. A running stream keeps the frame rate it was opened with.
  ///
  /// TODO(capture-stream-profile): a consumer asking for a higher frame rate
  /// than the running stream does not reconfigure it yet.
  pub(super) async fn acquire(&self, target: StreamTarget, config: StreamConfig) -> Result<Lease, Status> {
    let key = stream_key(&target, config.resolution);
    let mut streams = self.shared.streams.lock().await;
    if let Some(stream) = streams.get(&key) {
      if !matches!(stream.slot().state, SlotState::Lost(_)) {
        stream.holders.fetch_add(1, Ordering::SeqCst);
        return Ok(self.lease(Arc::clone(stream)));
      }
      // A lost stream never recovers; replace it.
      if let Some(lost) = streams.remove(&key) {
        tokio::task::spawn_blocking(move || lost.stop());
      }
    }
    // TODO(capture-stream-eviction): lingering streams count toward the cap;
    // evicting the oldest unheld stream instead of refusing is deferred.
    if streams.len() >= self.shared.options.max_streams {
      return Err(Status::resource_exhausted(format!("this Runner already holds {} capture streams", self.shared.options.max_streams)));
    }
    let id = format!("stream-{}-{}", std::process::id(), self.shared.next_id.fetch_add(1, Ordering::Relaxed));
    let (slot, _) = watch::channel(Slot {
      frame: None,
      fresh_at_ns: 0,
      state: SlotState::Opening,
    });
    let slot = Arc::new(slot);
    let sink: Arc<dyn FrameSink> = Arc::new(SlotSink {
      stream_id: id.clone(),
      slot: Arc::clone(&slot),
      backend: Mutex::new(String::new()),
    });
    let opener = Arc::clone(&self.shared.opener);
    let open_target = target.clone();
    // Opening blocks on ScreenCaptureKit or the ScreenCast portal for hundreds
    // of milliseconds (WGC for tens); keep it off the current-thread Runner
    // runtime.
    let source = tokio::task::spawn_blocking(move || opener.open(&open_target, config, sink))
      .await
      .map_err(|error| Status::internal(format!("capture stream open task failed: {error}")))?
      .map_err(super::local_driver::driver_status)?;
    let stream = Arc::new(LiveStream {
      id,
      target,
      config,
      slot,
      holders: AtomicUsize::new(1),
      releases: AtomicU64::new(0),
      source: Mutex::new(Some(source)),
    });
    tracing::info!(stream = %stream.id, target = %stream.target.key(), "capture stream opened");
    streams.insert(key, Arc::clone(&stream));
    Ok(self.lease(stream))
  }

  fn lease(&self, stream: Arc<LiveStream>) -> Lease {
    Lease {
      stream,
      registry: Arc::clone(&self.shared),
    }
  }

  /// The newest frame of the target's stream when one is open and fresh
  /// enough, or why the capture must be one-shot.
  ///
  /// TODO(capture-stream-promotion): a capture never opens a stream itself;
  /// promoting repeated one-shot captures into a lingering stream (design
  /// §7) is deferred.
  pub(super) async fn capture(
    &self,
    target: &StreamTarget,
    resolution: CaptureResolution,
    max_age: Option<Duration>,
  ) -> Result<StreamCapture, String> {
    let noun = match target {
      StreamTarget::Window(_) => "window",
      StreamTarget::Display(_) => "display",
    };
    let stream = self.shared.streams.lock().await.get(&stream_key(target, resolution)).cloned();
    let Some(stream) = stream else {
      return Err(format!("no capture stream is open for this {noun}"));
    };
    let slot = stream.slot();
    match slot.state {
      // A display that is off is state, not a reason to capture one-shot: a
      // one-shot capture would not get better pixels (design §7). Freshness
      // still applies.
      SlotState::Opening | SlotState::Live | SlotState::DisplayOff(_) => {}
      SlotState::Suspended(reason) => return Err(format!("the {noun}'s capture stream is suspended: {reason}")),
      SlotState::Lost(reason) => return Err(format!("the {noun}'s capture stream was lost: {reason}")),
    }
    let Some(frame) = slot.frame else {
      return Err(format!("the {noun}'s capture stream has no frame yet"));
    };
    let max_age = max_age.unwrap_or_else(|| stream.default_max_age());
    let age = Duration::from_nanos(u64::try_from(auv_driver::host_monotonic_ns() - slot.fresh_at_ns).unwrap_or(0));
    if age > max_age {
      return Err(format!("the newest stream frame is {} ms old (at most {} ms allowed)", age.as_millis(), max_age.as_millis()));
    }
    Ok(StreamCapture {
      stream_id: stream.id.clone(),
      frame,
    })
  }

  /// Stops every stream; for Runner shutdown.
  pub(super) async fn shutdown(&self) {
    let streams = self.shared.streams.lock().await.drain().map(|(_, stream)| stream).collect::<Vec<_>>();
    let _ = tokio::task::spawn_blocking(move || {
      for stream in streams {
        stream.stop();
      }
    })
    .await;
  }
}

/// Explicit leases from `OpenCaptureStream`, expired after their idle timeout.
#[derive(Clone, Default)]
pub(super) struct ExplicitLeases {
  leases: Arc<Mutex<HashMap<String, ExplicitLease>>>,
}

struct ExplicitLease {
  lease: Lease,
  idle_timeout: Duration,
  last_used: Instant,
}

impl ExplicitLeases {
  pub(super) fn insert(&self, lease: Lease, idle_timeout: Duration) -> String {
    let id = uuid::Uuid::now_v7().to_string();
    self.leases.lock().expect("stream leases mutex poisoned").insert(
      id.clone(),
      ExplicitLease {
        lease,
        idle_timeout,
        last_used: Instant::now(),
      },
    );
    id
  }

  pub(super) fn remove(&self, id: &str) -> bool {
    // The lease drops after the lock is released.
    let removed = self.leases.lock().expect("stream leases mutex poisoned").remove(id);
    removed.is_some()
  }

  /// A new lease on the stream `id` holds, renewing it.
  pub(super) async fn share(&self, id: &str) -> Result<Lease, Status> {
    let (registry, stream) = {
      let mut leases = self.leases.lock().expect("stream leases mutex poisoned");
      let lease = leases.get_mut(id).ok_or_else(|| Status::not_found(format!("capture stream lease {id} was not found")))?;
      lease.last_used = Instant::now();
      (Arc::clone(&lease.lease.registry), Arc::clone(&lease.lease.stream))
    };
    // The explicit lease may expire meanwhile; the new lease keeps the
    // stream either way, since its holder is counted before the linger check.
    Ok(Shared::lease_on(&registry, &stream).await)
  }

  /// Renews every explicit lease on `stream_id`; a capture from the stream
  /// counts as use.
  pub(super) fn touch_stream(&self, stream_id: &str) {
    let now = Instant::now();
    for lease in self.leases.lock().expect("stream leases mutex poisoned").values_mut() {
      if lease.lease.stream.id == stream_id {
        lease.last_used = now;
      }
    }
  }

  pub(super) fn expire(&self, now: Instant) {
    let expired = {
      let mut leases = self.leases.lock().expect("stream leases mutex poisoned");
      let ids = leases
        .iter()
        .filter(|(_, lease)| now.duration_since(lease.last_used) >= lease.idle_timeout)
        .map(|(id, _)| id.clone())
        .collect::<Vec<_>>();
      ids.into_iter().filter_map(|id| leases.remove(&id)).collect::<Vec<_>>()
    };
    drop(expired);
  }

  pub(super) fn clear(&self) {
    let leases = std::mem::take(&mut *self.leases.lock().expect("stream leases mutex poisoned"));
    drop(leases);
  }
}
