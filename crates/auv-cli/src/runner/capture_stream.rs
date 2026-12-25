//! Resident capture streams owned by the local Driver Runner.
//!
//! The registry keeps at most one OS stream per target and resolution. Every
//! consumer holds a [`Lease`]; the stream lingers briefly after its last lease
//! is released and then stops. Frames land in a latest-value slot: consumers
//! always read the newest frame and a slow consumer skips frames instead of
//! stalling the stream or other consumers. See "Capture Stream" in
//! `docs/TERMS_AND_CONCEPTS.md`.
//!
//! An OS open takes hundreds of milliseconds on ScreenCaptureKit or the
//! ScreenCast portal. The registry lock is never held across it: an opening
//! stream is an [`Entry::Opening`] that later acquirers wait on, so captures
//! and acquires of other targets keep answering meanwhile.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use auv_api_proto::auv::api::driver::v1 as proto;
use auv_driver::{
  CaptureResolution, CaptureStream, CaptureStreamCapability, FrameSink, StreamConfig, StreamFrame, StreamInterruption,
  VideoEncoderCapability,
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tonic::Status;

/// What a capture stream records.
#[derive(Clone, Debug)]
pub(super) enum StreamTarget {
  Window(auv_driver::Window),
  Display(auv_driver::Display),
}

impl StreamTarget {
  fn key(&self) -> TargetKey {
    match self {
      Self::Window(window) => TargetKey::Window(window.reference.id.clone()),
      Self::Display(display) => TargetKey::Display(display.id.clone()),
    }
  }

  fn noun(&self) -> &'static str {
    match self {
      Self::Window(_) => "window",
      Self::Display(_) => "display",
    }
  }
}

/// The registry identity of a target.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum TargetKey {
  Window(String),
  Display(String),
}

impl std::fmt::Display for TargetKey {
  fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    match self {
      Self::Window(id) => write!(formatter, "window:{id}"),
      Self::Display(id) => write!(formatter, "display:{id}"),
    }
  }
}

/// The OS boundary of the registry: a driver session that resolves capture
/// targets, opens their streams through [`CaptureStreamCapability`] and opens
/// native encoders for their frames through [`VideoEncoderCapability`].
pub(super) trait StreamDriver: CaptureStreamCapability + VideoEncoderCapability + Send + Sync + 'static {
  fn resolve_window(&self, window_id: &str) -> auv_driver::DriverResult<auv_driver::Window>;

  /// Resolves a display by id or name; `None` selects the primary display.
  fn resolve_display(&self, selector: Option<&str>) -> auv_driver::DriverResult<auv_driver::Display>;
}

impl StreamDriver for auv_driver::LocalDriverSession {
  fn resolve_window(&self, window_id: &str) -> auv_driver::DriverResult<auv_driver::Window> {
    self.window().get(window_id)
  }

  fn resolve_display(&self, selector: Option<&str>) -> auv_driver::DriverResult<auv_driver::Display> {
    let displays = self.display().list()?.displays;
    match selector {
      Some(selector) => displays.into_iter().find(|display| display.id == selector || display.name.as_deref() == Some(selector)),
      None => {
        let primary = displays.iter().position(|display| display.is_primary).unwrap_or(0);
        displays.into_iter().nth(primary)
      }
    }
    .ok_or_else(|| auv_driver::DriverError::NotFound {
      target: "the requested display".to_string(),
    })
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
    // frame buffer cap; a 10 s linger lets back-to-back commands on one target
    // reuse a stream. Both are provisional until stream open time is
    // measured on every platform.
    Self {
      max_streams: 8,
      linger: Duration::from_secs(10),
    }
  }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct StreamKey {
  target: TargetKey,
  resolution: CaptureResolution,
}

impl StreamKey {
  fn new(target: &StreamTarget, resolution: CaptureResolution) -> Self {
    Self {
      target: target.key(),
      resolution,
    }
  }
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
  /// The console display is off; frames may still arrive, paced by the
  /// compositor instead of the monitor.
  DisplayOff(String),
  Lost(String),
}

/// A consumer that sees every frame in order, on the capture thread, before
/// the slot replaces it. It must return at once: it hands the frame to its
/// own bounded queue and never takes a lock a consumer holds while it fans
/// out (the stream encoder is the only tap).
pub(super) type FrameTap = Box<dyn FnMut(&Arc<StreamFrame>) + Send>;

#[derive(Default)]
struct FrameTaps {
  taps: Mutex<Vec<(u64, FrameTap)>>,
  next_id: AtomicU64,
}

/// Writes OS stream callbacks into the latest-value slot and the frame taps.
/// Runs on the platform's capture thread, so it only hands frames on and
/// wakes consumers.
struct SlotSink {
  stream_id: String,
  slot: Arc<watch::Sender<Slot>>,
  taps: Arc<FrameTaps>,
  /// The backend of the previous frame, so a change (for example a DMA-BUF
  /// stream falling back to SHM) is logged once.
  backend: Mutex<&'static str>,
}

impl FrameSink for SlotSink {
  fn frame(&self, frame: StreamFrame) {
    {
      let mut backend = self.backend.lock().expect("stream backend mutex poisoned");
      if *backend != frame.backend {
        tracing::info!(stream = %self.stream_id, backend = %frame.backend, width = frame.pixel_size.width, height = frame.pixel_size.height, "capture stream frame backend");
        *backend = frame.backend;
      }
    }
    let frame = Arc::new(frame);
    // A new tap is seeded from the slot under this same lock. Hold it until
    // the slot is updated so a new tap can neither miss an in-flight frame
    // nor see it twice out of order (taps also drop repeated sequences).
    let mut taps = self.taps.taps.lock().expect("frame taps mutex poisoned");
    for (_, tap) in taps.iter_mut() {
      tap(&frame);
    }
    self.slot.send_modify(|slot| {
      slot.fresh_at_ns = frame.time.arrival_time_ns;
      slot.frame = Some(frame);
      // A display that is off stays off until the OS says otherwise: the
      // compositor keeps pacing frames without it.
      if !matches!(slot.state, SlotState::DisplayOff(_) | SlotState::Lost(_)) {
        slot.state = SlotState::Live;
      }
    });
    drop(taps);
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
        // An interruption added to the contract is held as a recoverable
        // suspension: `resumed` clears it, and the stream is not torn down
        // for a state this Runner does not know.
        other => SlotState::Suspended(format!("{other:?}")),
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

pub(super) struct LiveStream {
  id: String,
  target: StreamTarget,
  config: StreamConfig,
  slot: Arc<watch::Sender<Slot>>,
  taps: Arc<FrameTaps>,
  holders: AtomicUsize,
  /// Counts releases of the last lease; only the newest release's linger may
  /// close the stream.
  releases: AtomicU64,
  source: Mutex<Option<Box<dyn CaptureStream>>>,
}

impl LiveStream {
  pub(super) fn id(&self) -> &str {
    &self.id
  }

  pub(super) fn subscribe(&self) -> watch::Receiver<Slot> {
    self.slot.subscribe()
  }

  pub(super) fn slot(&self) -> Slot {
    self.slot.borrow().clone()
  }

  /// The frame rate the stream was opened with.
  pub(super) fn max_fps(&self) -> std::num::NonZeroU32 {
    self.config.max_fps
  }

  /// Adds a frame tap and seeds it with the slot's newest frame atomically
  /// with capture delivery, so a consumer joining a static stream still gets
  /// a frame. Returns the id [`Self::remove_tap`] takes.
  pub(super) fn add_tap(&self, mut tap: FrameTap) -> u64 {
    let id = self.taps.next_id.fetch_add(1, Ordering::Relaxed);
    let mut taps = self.taps.taps.lock().expect("frame taps mutex poisoned");
    if let Some(frame) = self.slot().frame {
      tap(&frame);
    }
    taps.push((id, tap));
    id
  }

  pub(super) fn remove_tap(&self, id: u64) {
    // The tap drops after the lock is released.
    let removed = {
      let mut taps = self.taps.taps.lock().expect("frame taps mutex poisoned");
      taps.iter().position(|(tap, _)| *tap == id).map(|index| taps.remove(index))
    };
    drop(removed);
  }

  fn is_lost(&self) -> bool {
    matches!(self.slot.borrow().state, SlotState::Lost(_))
  }

  /// Two frame intervals at the stream's frame rate, at most 100 ms.
  fn default_max_age(&self) -> Duration {
    (Duration::from_secs(2) / self.config.max_fps.get()).min(Duration::from_millis(100))
  }

  /// Stops the OS stream; blocks until the platform no longer calls the sink.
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

  /// A second lease on the same stream. This lease keeps the holder count
  /// above zero while the new holder is counted, so no linger can close the
  /// stream in between.
  pub(super) fn share(&self) -> Lease {
    self.stream.holders.fetch_add(1, Ordering::SeqCst);
    Lease {
      stream: Arc::clone(&self.stream),
      registry: Arc::clone(&self.registry),
    }
  }
}

impl Drop for Lease {
  fn drop(&mut self) {
    if self.stream.holders.fetch_sub(1, Ordering::SeqCst) == 1 {
      Shared::start_linger(&self.registry, &self.stream);
    }
  }
}

/// One registry slot: a stream being opened, or an open stream.
enum Entry {
  /// The OS open is in flight. The value turns `Some` when it finished; on
  /// success the entry has already become [`Entry::Open`].
  Opening(watch::Receiver<Option<Result<(), Status>>>),
  Open(Arc<LiveStream>),
}

#[derive(Default)]
struct Registry {
  entries: HashMap<StreamKey, Entry>,
  /// Set by Runner shutdown; an open finishing afterwards stops its stream.
  closed: bool,
}

struct Shared {
  driver: Arc<dyn StreamDriver>,
  options: StreamOptions,
  registry: Mutex<Registry>,
  next_id: AtomicU64,
}

impl Shared {
  /// The registry lock. It guards map bookkeeping only and is never held
  /// across an await or an OS call.
  fn lock(&self) -> MutexGuard<'_, Registry> {
    self.registry.lock().expect("capture stream registry mutex poisoned")
  }

  /// Counts a new holder of a registered stream. Holders grow from zero only
  /// under the registry lock, so the linger check cannot race a new lease.
  fn lease_locked(shared: &Arc<Shared>, _registry: &MutexGuard<'_, Registry>, stream: &Arc<LiveStream>) -> Lease {
    stream.holders.fetch_add(1, Ordering::SeqCst);
    Lease {
      stream: Arc::clone(stream),
      registry: Arc::clone(shared),
    }
  }

  /// Closes `stream` after the linger unless it is leased again meanwhile.
  fn start_linger(shared: &Arc<Shared>, stream: &Arc<LiveStream>) {
    let release = stream.releases.fetch_add(1, Ordering::SeqCst) + 1;
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
      // Only a Runner shutdown drops leases outside the runtime; it stops
      // every stream itself.
      return;
    };
    let shared = Arc::clone(shared);
    let stream = Arc::clone(stream);
    runtime.spawn(async move {
      tokio::time::sleep(shared.options.linger).await;
      shared.close_if_unheld(&stream, release).await;
    });
  }

  async fn close_if_unheld(&self, stream: &Arc<LiveStream>, release: u64) {
    {
      let mut registry = self.lock();
      let key = StreamKey::new(&stream.target, stream.config.resolution);
      // Holders only grow from zero under this lock, so an unheld stream
      // stays unheld until it is removed. A later release restarted the
      // linger.
      if stream.holders.load(Ordering::SeqCst) != 0
        || stream.releases.load(Ordering::SeqCst) != release
        || !matches!(registry.entries.get(&key), Some(Entry::Open(current)) if Arc::ptr_eq(current, stream))
      {
        return;
      }
      registry.entries.remove(&key);
    }
    let stream = Arc::clone(stream);
    let _ = tokio::task::spawn_blocking(move || stream.stop()).await;
  }

  /// Registers an [`Entry::Opening`] for `key` and opens the OS stream on a
  /// task of its own, so a cancelled acquirer does not abandon the entry.
  fn start_open(
    shared: &Arc<Shared>,
    registry: &mut Registry,
    key: StreamKey,
    target: StreamTarget,
    config: StreamConfig,
  ) -> Result<watch::Receiver<Option<Result<(), Status>>>, Status> {
    if registry.closed {
      return Err(Status::unavailable("the Runner is shutting down"));
    }
    // TODO(capture-stream-eviction): lingering streams count toward the cap;
    // evicting the oldest unheld stream instead of refusing is deferred.
    if registry.entries.len() >= shared.options.max_streams {
      return Err(Status::resource_exhausted(format!("this Runner already holds {} capture streams", shared.options.max_streams)));
    }
    let (outcome, waiter) = watch::channel(None);
    registry.entries.insert(key.clone(), Entry::Opening(waiter.clone()));
    let shared = Arc::clone(shared);
    tokio::spawn(async move {
      let opened = shared.open(target, config).await;
      let result = {
        let mut registry = shared.lock();
        match opened {
          Ok(stream) if !registry.closed => {
            registry.entries.insert(key, Entry::Open(Arc::clone(&stream)));
            // The stream starts unheld: every waiter, the first acquirer
            // included, leases it like an open stream. If they were all
            // cancelled, the linger closes it.
            Shared::start_linger(&shared, &stream);
            Ok(None)
          }
          Ok(stream) => Ok(Some(stream)),
          Err(status) => {
            registry.entries.remove(&key);
            Err(status)
          }
        }
      };
      let result = match result {
        Ok(None) => Ok(()),
        Ok(Some(late)) => {
          let _ = tokio::task::spawn_blocking(move || late.stop()).await;
          Err(Status::unavailable("the Runner is shutting down"))
        }
        Err(status) => Err(status),
      };
      outcome.send_replace(Some(result));
    });
    Ok(waiter)
  }

  async fn open(&self, target: StreamTarget, config: StreamConfig) -> Result<Arc<LiveStream>, Status> {
    let id = format!("stream-{}-{}", std::process::id(), self.next_id.fetch_add(1, Ordering::Relaxed));
    let (slot, _) = watch::channel(Slot {
      frame: None,
      fresh_at_ns: 0,
      state: SlotState::Opening,
    });
    let slot = Arc::new(slot);
    let taps = Arc::new(FrameTaps::default());
    let sink: Arc<dyn FrameSink> = Arc::new(SlotSink {
      stream_id: id.clone(),
      slot: Arc::clone(&slot),
      taps: Arc::clone(&taps),
      backend: Mutex::new(""),
    });
    let driver = Arc::clone(&self.driver);
    let open_target = target.clone();
    // Opening blocks on ScreenCaptureKit or the ScreenCast portal for hundreds
    // of milliseconds (WGC for tens); keep it off the current-thread Runner
    // runtime.
    let source = tokio::task::spawn_blocking(move || match &open_target {
      StreamTarget::Window(window) => driver.open_window_stream(window, config, sink),
      StreamTarget::Display(display) => driver.open_display_stream(display, config, sink),
    })
    .await
    .map_err(|error| Status::internal(format!("capture stream open task failed: {error}")))?
    .map_err(super::local_driver::driver_status)?;
    tracing::info!(stream = %id, target = %target.key(), "capture stream opened");
    Ok(Arc::new(LiveStream {
      id,
      target,
      config,
      slot,
      taps,
      holders: AtomicUsize::new(0),
      releases: AtomicU64::new(0),
      source: Mutex::new(Some(source)),
    }))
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

/// What a window or display capture got from the target's resident stream.
#[derive(Debug, PartialEq)]
pub(super) enum StreamAnswer<T> {
  /// The newest fresh frame.
  Frame(T),
  /// No stream of the target is open: the ordinary one-shot case, which is
  /// not reported as a fallback.
  NoStream,
  /// A stream is open but could not answer, so the capture is one-shot.
  Fallback(proto::StreamFallback),
}

impl<T> StreamAnswer<T> {
  pub(super) fn map<U>(self, f: impl FnOnce(T) -> U) -> StreamAnswer<U> {
    match self {
      Self::Frame(frame) => StreamAnswer::Frame(f(frame)),
      Self::NoStream => StreamAnswer::NoStream,
      Self::Fallback(fallback) => StreamAnswer::Fallback(fallback),
    }
  }

  /// The fallback a one-shot capture reports: set only for an open stream
  /// that could not answer.
  pub(super) fn into_fallback(self) -> Option<proto::StreamFallback> {
    match self {
      Self::Fallback(fallback) => Some(fallback),
      Self::Frame(_) | Self::NoStream => None,
    }
  }
}

/// Why a capture is one-shot instead of answered from a stream.
pub(super) fn stream_fallback(cause: proto::StreamFallbackCause, detail: impl Into<String>) -> proto::StreamFallback {
  proto::StreamFallback {
    cause: cause as i32,
    detail: detail.into(),
  }
}

impl Streams {
  pub(super) fn new(driver: Arc<dyn StreamDriver>, options: StreamOptions) -> Self {
    Self {
      shared: Arc::new(Shared {
        driver,
        options,
        registry: Mutex::new(Registry::default()),
        next_id: AtomicU64::new(1),
      }),
    }
  }

  pub(super) fn driver(&self) -> &dyn StreamDriver {
    &*self.shared.driver
  }

  /// Whether any display stream is open or opening, so display captures can
  /// skip resolving the display when no stream could answer them.
  pub(super) fn has_display_streams(&self) -> bool {
    self.shared.lock().entries.keys().any(|key| matches!(key.target, TargetKey::Display(_)))
  }

  /// Leases the stream of `target` at `config.resolution`, opening it when
  /// none runs. A running stream keeps the frame rate it was opened with.
  /// Concurrent acquirers of one target share a single OS open.
  ///
  /// TODO(capture-stream-profile): a consumer asking for a higher frame rate
  /// than the running stream does not reconfigure it yet.
  pub(super) async fn acquire(&self, target: StreamTarget, config: StreamConfig) -> Result<Lease, Status> {
    let key = StreamKey::new(&target, config.resolution);
    // After an open this call waited for, a stream that is already lost is
    // still leased, so the caller sees the loss instead of reopening forever.
    let mut waited = false;
    loop {
      let mut outcome = {
        let mut registry = self.shared.lock();
        match registry.entries.get(&key) {
          Some(Entry::Open(stream)) if waited || !stream.is_lost() => {
            return Ok(Shared::lease_locked(&self.shared, &registry, stream));
          }
          Some(Entry::Open(_)) => {
            // A lost stream never recovers; replace it. Its stop can block,
            // and nothing waits for it.
            if let Some(Entry::Open(lost)) = registry.entries.remove(&key) {
              tokio::task::spawn_blocking(move || lost.stop());
            }
            Shared::start_open(&self.shared, &mut registry, key.clone(), target.clone(), config)?
          }
          Some(Entry::Opening(outcome)) => outcome.clone(),
          None => Shared::start_open(&self.shared, &mut registry, key.clone(), target.clone(), config)?,
        }
      };
      let result = outcome
        .wait_for(Option::is_some)
        .await
        .map_err(|_| Status::internal("capture stream open task ended without a result"))?
        .clone()
        .expect("waited for an open result");
      result?;
      waited = true;
    }
  }

  /// The newest frame of the target's stream when one is open and fresh
  /// enough, `None` when no stream of the target is open, or why an open
  /// stream could not answer.
  ///
  /// NOTICE: no open stream is the ordinary case for a one-shot capture, so
  /// it is not reported as a fallback; a fallback names only a stream that
  /// existed and could not be used.
  ///
  /// TODO(capture-stream-promotion): a capture never opens a stream itself;
  /// promoting repeated one-shot captures into a lingering stream is
  /// deferred.
  pub(super) fn capture(
    &self,
    target: &StreamTarget,
    resolution: CaptureResolution,
    max_age: Option<Duration>,
  ) -> StreamAnswer<StreamCapture> {
    use proto::StreamFallbackCause as Cause;

    let noun = target.noun();
    let stream = match self.shared.lock().entries.get(&StreamKey::new(target, resolution)) {
      Some(Entry::Open(stream)) => Arc::clone(stream),
      Some(Entry::Opening(_)) => {
        return StreamAnswer::Fallback(stream_fallback(Cause::NoFrame, format!("the {noun}'s capture stream is still opening")));
      }
      None => return StreamAnswer::NoStream,
    };
    let slot = stream.slot();
    match slot.state {
      // A display that is off is state, not a reason to capture one-shot: a
      // one-shot capture would not get better pixels. Freshness still
      // applies.
      SlotState::Opening | SlotState::Live | SlotState::DisplayOff(_) => {}
      SlotState::Suspended(reason) => {
        return StreamAnswer::Fallback(stream_fallback(Cause::Suspended, format!("the {noun}'s capture stream is suspended: {reason}")));
      }
      SlotState::Lost(reason) => {
        return StreamAnswer::Fallback(stream_fallback(Cause::Lost, format!("the {noun}'s capture stream was lost: {reason}")));
      }
    }
    let Some(frame) = slot.frame else {
      return StreamAnswer::Fallback(stream_fallback(Cause::NoFrame, format!("the {noun}'s capture stream has no frame yet")));
    };
    let max_age = max_age.unwrap_or_else(|| stream.default_max_age());
    let age = Duration::from_nanos(u64::try_from(auv_driver::host_monotonic_ns() - slot.fresh_at_ns).unwrap_or(0));
    if age > max_age {
      return StreamAnswer::Fallback(stream_fallback(
        Cause::StaleFrame,
        format!("the newest stream frame is {} ms old (at most {} ms allowed)", age.as_millis(), max_age.as_millis()),
      ));
    }
    StreamAnswer::Frame(StreamCapture {
      stream_id: stream.id.clone(),
      frame,
    })
  }

  /// Stops every stream and refuses new opens; for Runner shutdown. An open
  /// still in flight stops its stream when it finishes.
  pub(super) async fn shutdown(&self) {
    let streams = {
      let mut registry = self.shared.lock();
      registry.closed = true;
      registry
        .entries
        .drain()
        .filter_map(|(_, entry)| match entry {
          Entry::Open(stream) => Some(stream),
          Entry::Opening(_) => None,
        })
        .collect::<Vec<_>>()
    };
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
  /// Wakes the expiry task when a lease that may expire earlier is added.
  added: Arc<tokio::sync::Notify>,
}

struct ExplicitLease {
  lease: Lease,
  idle_timeout: Duration,
  last_used: tokio::time::Instant,
  /// Cancelled when the lease ends (closed, expired or cleared), so a
  /// consumer that lives under it, such as a stream recording, stops too.
  ended: CancellationToken,
}

impl Drop for ExplicitLease {
  fn drop(&mut self) {
    self.ended.cancel();
  }
}

impl ExplicitLease {
  /// Runs under the leases lock, so it must not panic.
  ///
  /// NOTICE: `CaptureStreamService` rejects idle timeouts above its maximum,
  /// so the checked add cannot overflow for a lease a client opened. A
  /// timeout that would overflow `Instant` expires the lease at once rather
  /// than holding its stream forever.
  fn deadline(&self) -> tokio::time::Instant {
    self.last_used.checked_add(self.idle_timeout).unwrap_or(self.last_used)
  }
}

impl ExplicitLeases {
  fn lock(&self) -> MutexGuard<'_, HashMap<String, ExplicitLease>> {
    self.leases.lock().expect("stream leases mutex poisoned")
  }

  pub(super) fn insert(&self, lease: Lease, idle_timeout: Duration) -> String {
    let id = uuid::Uuid::now_v7().to_string();
    self.lock().insert(
      id.clone(),
      ExplicitLease {
        lease,
        idle_timeout,
        last_used: tokio::time::Instant::now(),
        ended: CancellationToken::new(),
      },
    );
    self.added.notify_one();
    id
  }

  pub(super) fn remove(&self, id: &str) -> bool {
    // The lease drops after the lock is released.
    let removed = self.lock().remove(id);
    removed.is_some()
  }

  /// A new lease on the stream `id` holds, renewing it.
  pub(super) fn share(&self, id: &str) -> Result<Lease, Status> {
    self.share_until_ended(id).map(|(lease, _)| lease)
  }

  /// A new lease on the stream `id` holds, renewing it, and a token that is
  /// cancelled when the explicit lease ends.
  pub(super) fn share_until_ended(&self, id: &str) -> Result<(Lease, CancellationToken), Status> {
    let mut leases = self.lock();
    let lease = leases.get_mut(id).ok_or_else(|| Status::not_found(format!("capture stream lease {id} was not found")))?;
    lease.last_used = tokio::time::Instant::now();
    Ok((lease.lease.share(), lease.ended.clone()))
  }

  /// Renews the explicit lease `id`, if it still exists.
  pub(super) fn renew(&self, id: &str) {
    if let Some(lease) = self.lock().get_mut(id) {
      lease.last_used = tokio::time::Instant::now();
    }
  }

  /// Renews every explicit lease on `stream_id`; a capture from the stream
  /// counts as use.
  pub(super) fn touch_stream(&self, stream_id: &str) {
    let now = tokio::time::Instant::now();
    for lease in self.lock().values_mut() {
      if lease.lease.stream.id == stream_id {
        lease.last_used = now;
      }
    }
  }

  /// Drops expired leases and returns the next deadline, if any lease is
  /// left.
  fn expire(&self, now: tokio::time::Instant) -> Option<tokio::time::Instant> {
    let (expired, next) = {
      let mut leases = self.lock();
      let ids = leases.iter().filter(|(_, lease)| lease.deadline() <= now).map(|(id, _)| id.clone()).collect::<Vec<_>>();
      let expired = ids.into_iter().filter_map(|id| leases.remove(&id)).collect::<Vec<_>>();
      (expired, leases.values().map(ExplicitLease::deadline).min())
    };
    drop(expired);
    next
  }

  /// Expires leases at their deadlines until `cancel` fires.
  pub(super) async fn run_expiry(&self, cancel: CancellationToken) {
    loop {
      let next = self.expire(tokio::time::Instant::now());
      let sleep = async {
        match next {
          Some(deadline) => tokio::time::sleep_until(deadline).await,
          None => std::future::pending().await,
        }
      };
      tokio::select! {
        () = cancel.cancelled() => return,
        () = self.added.notified() => {}
        () = sleep => {}
      }
    }
  }

  pub(super) fn clear(&self) {
    let leases = std::mem::take(&mut *self.lock());
    drop(leases);
  }
}
