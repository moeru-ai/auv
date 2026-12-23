//! One push-based PipeWire consumer per ScreenCast node.
//!
//! A [`NodeStream`] connects to one portal node and pushes every new frame to
//! its subscribers (capture streams, [`FrameSink`]) and to a latest-frame hub
//! that one-shot display captures read. Every frame is copied out of the
//! mapped SHM buffer right away (one memcpy of the content rows; RGBA
//! conversion only on request), so the buffer goes back to the compositor at
//! once and a frame stays valid for as long as a consumer holds it.
//!
//! The negotiated frame-rate cap follows demand: the highest `max_fps` of the
//! subscribers, or [`IDLE_MAX_FPS`] when only one-shot captures read the node.
//! A new cap is offered on the live stream (`pw_stream_update_params`), not by
//! reconnecting; a wlroots node keeps one fixed cap instead
//! (NOTICE(xdpw-renegotiation-crash) on [`Producer::renegotiates`]). See "Capture Stream" in `docs/TERMS_AND_CONCEPTS.md`.
//!
//! TODO(linux-stream-dmabuf): only SHM buffers are negotiated. DMA-BUF frames
//! imported through EGL (a GPU copy per frame, CPU readback on request) land
//! with their own slice.

use std::cell::RefCell;
use std::os::fd::OwnedFd;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use auv_driver_common::capture::CaptureResolution;
use auv_driver_common::error::DriverResult;
use auv_driver_common::geometry::{PixelSize, Position, Rect, ScreenPoint};
use auv_driver_common::{
  CaptureStream, FramePixels, FrameSink, FrameTime, SourceTimeKind, StreamConfig, StreamFrame, StreamInterruption, host_monotonic_ns,
};
use pipewire as pw;
use pw::properties::properties;
use pw::spa;
use spa::pod::Pod;

use super::format::{meta_param, shm_buffers_param, shm_enum_format};
use super::frame_layout::{FrameLayout, PixelRect};
use crate::error::backend;

const STREAM_OPEN_TIMEOUT: Duration = Duration::from_secs(5);
const FRAME_TIMEOUT: Duration = Duration::from_secs(5);

/// Frame-rate cap while no capture stream subscribes and only one-shot
/// captures read the node.
///
/// NOTICE: GNOME's mutter honors the negotiated `maxFramerate` and re-records a
/// frame skipped by that limit once the interval passes
/// (`maybe_schedule_follow_up_frame` in `src/backends/meta-screen-cast-stream-src.c`).
/// The cap therefore bounds the compositor's copy cost while nothing streams
/// (gnome-shell 13 % CPU at 10 fps vs 29 % at 60 fps with SHM in the
/// 2026-10-22 Linux capture stream probe) without losing the final screen
/// state. A subscriber raises it to its own `max_fps`.
const IDLE_MAX_FPS: u32 = 10;

/// The frame-rate cap a node keeps for its whole life when its producer
/// cannot renegotiate ([`Producer::renegotiates`]). Capture streams above it
/// get at most this rate.
const FIXED_MAX_FPS: u32 = 60;

const SHM_BACKEND: &str = "linux.pipewire.stream.shm";

/// Consecutive buffers that fail to copy before the node is retired.
///
/// NOTICE: an SHM copy fails only when the buffer contradicts the negotiated
/// format (stride, size, mapping), which does not heal by itself. One failure
/// is reported as a suspension right away; the node is retired as lost after a
/// few in a row instead of on the first, so a single torn buffer around a
/// resize does not tear the stream down.
const MAX_CONSECUTIVE_COPY_FAILURES: u32 = 3;

/// How long after the worker offered a new frame-rate cap a pause of the
/// stream is attributed to that renegotiation and not reported.
const RENEGOTIATION_GRACE_NS: i64 = 1_000_000_000;

/// Which compositor produces the node; decides how far its `pts` is trusted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Producer {
  Mutter,
  /// xdg-desktop-portal-wlr over wlroots screencopy (sway).
  Wlroots,
  Unknown,
}

impl Producer {
  /// Whether the node may change its frame-rate cap while it streams.
  ///
  /// NOTICE(xdpw-renegotiation-crash): xdg-desktop-portal-wlr 0.8.1 (wlroots
  /// 0.19, ext-image-copy-capture) dies on any Format renegotiation of a
  /// streaming node: it requests a second capture frame while one is pending
  /// (`ext_image_copy_capture_session_v1: error 1: session already has a frame
  /// object`), and the portal session and every node are gone. It happened
  /// both for `pw_stream_update_params` and for a disconnect plus reconnect
  /// (`runner-wayland` Pod, 2026-12-24). A wlroots node therefore negotiates
  /// [`FIXED_MAX_FPS`] once and subscribers are throttled in software. Remove
  /// the exception once an xdpw release renegotiates without the protocol
  /// error.
  fn renegotiates(self) -> bool {
    self != Self::Wlroots
  }

  /// Reads the producer from `XDG_CURRENT_DESKTOP`, which also selects the
  /// portal backend.
  fn from_desktop(desktop: &str) -> Self {
    let names = desktop.split(':').map(str::trim).map(str::to_ascii_lowercase).collect::<Vec<_>>();
    if names.iter().any(|name| name == "gnome") {
      Self::Mutter
    } else if names.iter().any(|name| name == "sway" || name == "wlroots") {
      Self::Wlroots
    } else {
      Self::Unknown
    }
  }
}

/// The OS frame time of one buffer, after the pts allow-list.
///
/// The allow-list records which producers put `pts` on the host
/// `CLOCK_MONOTONIC` and what it means there:
///
/// - wlroots (xdg-desktop-portal-wlr): the screencopy `ready` time, 0.23 ms
///   before receipt in the 2026-10-22 probe → [`SourceTimeKind::Capture`].
/// - mutter: same clock, but the probe measured 7.9 ms before receipt with SHM
///   and 3.5–4.1 ms *after* receipt with DMA-BUF. The time is kept for
///   deduplication and video timestamps, as [`SourceTimeKind::Unknown`].
/// - any other producer: not trusted, no source time.
///
/// A trusted pts further than 1 s before or 100 ms after arrival is dropped:
/// that producer is not on the host monotonic clock.
///
/// TODO(linux-pts-meaning): classify mutter's pts (likely the target
/// presentation time on the DMA-BUF path) once it is traced in the mutter 48
/// source; the probe only measured it.
fn source_time(producer: Producer, pts: Option<i64>, arrival_ns: i64) -> (Option<i64>, SourceTimeKind) {
  let kind = match producer {
    Producer::Wlroots => SourceTimeKind::Capture,
    Producer::Mutter => SourceTimeKind::Unknown,
    Producer::Unknown => return (None, SourceTimeKind::Unknown),
  };
  match pts {
    Some(pts) if pts > 0 && pts >= arrival_ns - 1_000_000_000 && pts <= arrival_ns + 100_000_000 => (Some(pts), kind),
    _ => (None, SourceTimeKind::Unknown),
  }
}

/// The part of a buffer that holds content: the `SPA_META_VideoCrop` region
/// when the producer set one, clamped to the buffer, else the whole buffer.
///
/// Window sources fill only part of a monitor-sized buffer and mark the
/// window with this region; monitor sources normally send no region or the
/// full one.
fn content_rect(width: u32, height: u32, crop: Option<(i32, i32, u32, u32)>) -> PixelRect {
  let full = PixelRect {
    x: 0,
    y: 0,
    width,
    height,
  };
  let Some((x, y, crop_width, crop_height)) = crop else {
    return full;
  };
  if x < 0 || y < 0 || crop_width == 0 || crop_height == 0 {
    return full;
  }
  let (x, y) = (x as u32, y as u32);
  if x >= width || y >= height {
    return full;
  }
  PixelRect {
    x,
    y,
    width: crop_width.min(width - x),
    height: crop_height.min(height - y),
  }
}

/// The newest frame of a node, for one-shot captures.
#[derive(Default)]
struct FrameHub {
  state: Mutex<HubState>,
  changed: Condvar,
}

#[derive(Default)]
struct HubState {
  latest: Option<Arc<StreamFrame>>,
  sequence: u64,
  terminal: Option<String>,
}

impl FrameHub {
  fn publish(&self, frame: Arc<StreamFrame>) {
    let mut state = self.state.lock().expect("frame hub poisoned");
    state.latest = Some(frame);
    state.sequence += 1;
    self.changed.notify_all();
  }

  /// The newest buffer could not be read, so no older frame may stand in for
  /// the current screen. Captures wait for the next readable frame.
  fn discard_latest(&self) {
    self.state.lock().expect("frame hub poisoned").latest = None;
  }

  /// Ends every wait with `error`. The first terminal error is kept.
  fn fail(&self, error: String) {
    let mut state = self.state.lock().expect("frame hub poisoned");
    state.terminal.get_or_insert(error);
    self.changed.notify_all();
  }

  /// A frame newer than the call, or the newest frame once `refresh` passed.
  ///
  /// The compositor sends frames only on damage, so a node that delivers
  /// nothing during `refresh` is showing its newest frame. `refresh` must
  /// exceed one capped frame interval so that a follow-up frame for damage
  /// just before the call still lands inside it. Without any frame the call
  /// waits up to `timeout`.
  fn wait_fresh(&self, refresh: Duration, timeout: Duration) -> Result<Arc<StreamFrame>, String> {
    let started = Instant::now();
    let mut state = self.state.lock().expect("frame hub poisoned");
    let start_sequence = state.sequence;
    loop {
      if let Some(error) = &state.terminal {
        return Err(error.clone());
      }
      if state.sequence > start_sequence
        && let Some(frame) = &state.latest
      {
        return Ok(Arc::clone(frame));
      }
      let elapsed = started.elapsed();
      if elapsed >= refresh
        && let Some(frame) = &state.latest
      {
        return Ok(Arc::clone(frame));
      }
      if elapsed >= timeout {
        return Err("timed out waiting for a PipeWire screencast frame".to_string());
      }
      let wait = if state.latest.is_some() {
        refresh
      } else {
        timeout
      };
      state = self.changed.wait_timeout(state, wait.saturating_sub(elapsed)).expect("frame hub poisoned").0;
    }
  }
}

/// A capture stream subscribed to a node.
struct Subscriber {
  id: u64,
  sink: Arc<dyn FrameSink>,
  max_fps: u32,
  resolution: CaptureResolution,
  last_delivered_ns: Option<i64>,
  /// The newest frame this subscriber skipped to stay under its `max_fps`,
  /// delivered once its interval passes (`Worker::deliver_held`). Without
  /// it, a subscriber slower than the node lost the last frame before a
  /// quiet screen and was then told the older frame was unchanged.
  held: Option<Arc<StreamFrame>>,
}

impl Subscriber {
  /// Whether a frame arriving at `arrival_ns` keeps this subscriber at or
  /// below its `max_fps` on a node negotiated at `node_fps`. The slack for
  /// arrival jitter is half a node interval, capped at a quarter of the
  /// subscriber's: it must stay below the node's frame spacing, or a slower
  /// subscriber takes the frame before the one that completes its interval
  /// (a quarter of a 10 fps interval let a 60 fps node deliver about 12 fps).
  fn wants(&self, arrival_ns: i64, node_fps: u32) -> bool {
    let interval = 1_000_000_000 / i64::from(self.max_fps.max(1));
    let slack = (1_000_000_000 / i64::from(node_fps.max(1)) / 2).min(interval / 4);
    self.last_delivered_ns.is_none_or(|last| arrival_ns - last >= interval - slack)
  }
}

#[derive(Default)]
struct Subscribers {
  entries: Vec<Subscriber>,
  next_id: u64,
}

impl Subscribers {
  /// The frame-rate cap the node should negotiate.
  fn demand(&self) -> u32 {
    self.entries.iter().map(|entry| entry.max_fps).max().unwrap_or(IDLE_MAX_FPS)
  }
}

/// State shared between a node's handles and its worker thread.
struct Shared {
  node_id: u32,
  bounds: Rect,
  hub: FrameHub,
  /// Bookkeeping only; never held while a sink runs.
  subscribers: Mutex<Subscribers>,
  /// Held by the worker for each round of sink calls, so an unsubscribe can
  /// wait until no call reaches the removed sink any more.
  delivery: Mutex<()>,
  worker_thread: OnceLock<thread::ThreadId>,
  /// The `maxFramerate` of the format the producer fixated last.
  negotiated_fps: AtomicU32,
  alive: AtomicBool,
}

impl Shared {
  fn new(node_id: u32, bounds: Rect) -> Self {
    Self {
      node_id,
      bounds,
      hub: FrameHub::default(),
      subscribers: Mutex::new(Subscribers::default()),
      delivery: Mutex::new(()),
      worker_thread: OnceLock::new(),
      negotiated_fps: AtomicU32::new(IDLE_MAX_FPS),
      alive: AtomicBool::new(true),
    }
  }

  fn subscribers(&self) -> MutexGuard<'_, Subscribers> {
    self.subscribers.lock().expect("subscribers poisoned")
  }

  fn on_worker_thread(&self) -> bool {
    self.worker_thread.get() == Some(&thread::current().id())
  }
}

enum Command {
  /// A subscriber came or went; the worker re-evaluates the frame-rate cap
  /// and the heartbeat.
  DemandChanged,
  Stop,
}

/// A connected PipeWire consumer of one ScreenCast node.
pub(super) struct NodeStream {
  shared: Arc<Shared>,
  commands: pw::channel::Sender<Command>,
  worker: Mutex<Option<thread::JoinHandle<()>>>,
}

impl std::fmt::Debug for NodeStream {
  fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    formatter.debug_struct("NodeStream").field("node_id", &self.shared.node_id).finish_non_exhaustive()
  }
}

impl NodeStream {
  /// Connects to `node_id` through the portal's PipeWire remote `fd` and
  /// returns once the stream first streams, or fails after
  /// [`STREAM_OPEN_TIMEOUT`]. `bounds` are the logical screen bounds of the
  /// node's monitor.
  pub(super) fn open(fd: OwnedFd, node_id: u32, bounds: Rect) -> DriverResult<Arc<Self>> {
    let shared = Arc::new(Shared::new(node_id, bounds));
    let (commands, command_receiver) = pw::channel::channel();
    let (ready_sender, ready_receiver) = mpsc::sync_channel(1);
    let worker_shared = Arc::clone(&shared);
    let worker = thread::Builder::new()
      .name(format!("auv-pipewire-{node_id}"))
      .spawn(move || {
        let _ = worker_shared.worker_thread.set(thread::current().id());
        if let Err(error) = run_worker(fd, Arc::clone(&worker_shared), command_receiver, &ready_sender) {
          let _ = ready_sender.try_send(Err(error.to_string()));
          worker_shared.hub.fail(error.to_string());
        }
        worker_shared.alive.store(false, Ordering::SeqCst);
      })
      .map_err(|error| backend(format!("failed to start PipeWire capture worker: {error}")))?;
    let stream = Arc::new(Self {
      shared,
      commands,
      worker: Mutex::new(Some(worker)),
    });
    match ready_receiver.recv_timeout(STREAM_OPEN_TIMEOUT) {
      Ok(Ok(())) => Ok(stream),
      Ok(Err(error)) => {
        stream.stop();
        Err(backend(error))
      }
      Err(mpsc::RecvTimeoutError::Timeout) => {
        stream.stop();
        Err(backend("timed out connecting the PipeWire screencast stream"))
      }
      Err(mpsc::RecvTimeoutError::Disconnected) => {
        stream.stop();
        Err(backend("the PipeWire screencast stream stopped during connection"))
      }
    }
  }

  pub(super) fn is_alive(&self) -> bool {
    self.shared.alive.load(Ordering::SeqCst)
  }

  /// The newest frame for a one-shot capture (see [`FrameHub::wait_fresh`]).
  /// The refresh wait is one and a half capped frame intervals.
  pub(super) fn capture_fresh(&self) -> DriverResult<Arc<StreamFrame>> {
    let fps = self.shared.negotiated_fps.load(Ordering::SeqCst).max(1);
    let refresh = Duration::from_secs(1) * 3 / (2 * fps);
    self.shared.hub.wait_fresh(refresh, FRAME_TIMEOUT).map_err(backend)
  }

  /// Pushes this node's frames to `sink` until the returned stream stops.
  pub(super) fn subscribe(self: &Arc<Self>, config: StreamConfig, sink: Arc<dyn FrameSink>) -> DriverResult<Box<dyn CaptureStream>> {
    if !self.is_alive() {
      return Err(backend("the PipeWire screencast stream already stopped"));
    }
    let id = {
      let mut subscribers = self.shared.subscribers();
      let id = subscribers.next_id;
      subscribers.next_id += 1;
      subscribers.entries.push(Subscriber {
        id,
        sink,
        max_fps: config.max_fps.get(),
        resolution: config.resolution,
        last_delivered_ns: None,
        held: None,
      });
      id
    };
    let _ = self.commands.send(Command::DemandChanged);
    Ok(Box::new(Subscription {
      node: Some(Arc::clone(self)),
      id,
    }))
  }

  fn unsubscribe(&self, id: u64) {
    self.shared.subscribers().entries.retain(|entry| entry.id != id);
    // Wait out a round of sink calls already in flight, so no call reaches
    // the sink after its stream stopped. A sink that stops its own stream
    // from a callback runs on the worker and must not wait for itself.
    if !self.shared.on_worker_thread() {
      drop(self.shared.delivery.lock().unwrap_or_else(|poisoned| poisoned.into_inner()));
    }
    let _ = self.commands.send(Command::DemandChanged);
  }

  /// Stops the worker; subscribers see the stream as lost.
  fn stop(&self) {
    let _ = self.commands.send(Command::Stop);
    let worker = self.worker.lock().expect("worker handle poisoned").take();
    if let Some(worker) = worker
      && worker.thread().id() != thread::current().id()
    {
      let _ = worker.join();
    }
  }
}

impl Drop for NodeStream {
  fn drop(&mut self) {
    self.stop();
  }
}

/// A capture stream: one subscription on a node.
struct Subscription {
  node: Option<Arc<NodeStream>>,
  id: u64,
}

impl CaptureStream for Subscription {
  fn stop(&mut self) -> DriverResult<()> {
    if let Some(node) = self.node.take() {
      node.unsubscribe(self.id);
    }
    Ok(())
  }
}

impl Drop for Subscription {
  fn drop(&mut self) {
    let _ = CaptureStream::stop(self);
  }
}

/// CPU pixels of an SHM frame: packed rows of the content rectangle.
struct ShmPixels {
  bytes: Vec<u8>,
  layout: FrameLayout,
}

impl FramePixels for ShmPixels {
  fn to_rgba(&self) -> DriverResult<image::RgbaImage> {
    self.layout.convert(&self.bytes)
  }

  fn as_any(&self) -> &dyn std::any::Any {
    self
  }
}

/// A frame resized to logical pixels on read, for `CaptureResolution::Logical`
/// subscribers of a scaled monitor.
///
/// TODO(linux-stream-cpu-resize): `image::imageops::resize` is the only CPU
/// resize path here. The encoder slice measured it too slow for per-frame
/// scaling of a 2560x1440 stream (10.2 fps into 1920x1080); switch this one
/// path to a SIMD resizer when a per-frame consumer (an encoder) needs it.
struct LogicalPixels {
  inner: Arc<dyn FramePixels>,
  size: PixelSize,
}

impl FramePixels for LogicalPixels {
  fn to_rgba(&self) -> DriverResult<image::RgbaImage> {
    let image = self.inner.to_rgba()?;
    Ok(image::imageops::resize(&image, self.size.width, self.size.height, image::imageops::FilterType::Triangle))
  }

  fn as_any(&self) -> &dyn std::any::Any {
    self
  }
}

/// Whether the node streams, and whether a pause of it was reported to the
/// subscribers as a suspension.
#[derive(Debug, Default)]
struct Liveness {
  streaming: bool,
  suspended: bool,
}

impl Liveness {
  /// The node streams (again). True when this ends a reported suspension:
  /// wlroots and mutter send frames only on damage, so a static output sends
  /// no frame that would end it.
  fn streaming(&mut self) -> bool {
    self.streaming = true;
    std::mem::replace(&mut self.suspended, false)
  }

  /// The node paused. True when the pause is reported as a suspension: the
  /// node was streaming and the worker did not cause the pause itself
  /// (`expected`, while it renegotiates or stops).
  fn paused(&mut self, expected: bool) -> bool {
    let report = std::mem::replace(&mut self.streaming, false) && !expected;
    self.suspended |= report;
    report
  }

  fn stopped(&mut self) {
    self.streaming = false;
  }
}

enum BufferContent {
  Frame(StreamFrame),
  /// The producer sent a buffer without new content.
  Unchanged,
  /// A buffer the producer marked corrupted, or a frame already delivered.
  Skipped,
  /// The buffer contradicts the negotiated format and could not be copied.
  Failed(String),
}

/// The worker thread's state; lives on that thread only.
struct Worker {
  shared: Arc<Shared>,
  producer: Producer,
  format: spa::param::video::VideoInfoRaw,
  liveness: Liveness,
  /// The cap of the EnumFormat the worker offers.
  offered_fps: u32,
  /// Host ns when the worker offered a new cap on the live stream.
  renegotiated_ns: Option<i64>,
  demand_changed: bool,
  /// Set when the worker stops or fails; the loop exits after the current
  /// iteration, and the state changes it causes are not reported.
  stopping: bool,
  /// Answers [`NodeStream::open`] once: Ok when the stream first streams, the
  /// reason when the node fails first.
  ready: Option<mpsc::SyncSender<Result<(), String>>>,
  copy_failures: u32,
  last_frame_ns: Option<i64>,
  last_source_time: Option<i64>,
  sequence: u64,
}

impl Worker {
  fn new(shared: Arc<Shared>, producer: Producer) -> Self {
    let offered_fps = if producer.renegotiates() {
      IDLE_MAX_FPS
    } else {
      FIXED_MAX_FPS
    };
    shared.negotiated_fps.store(offered_fps, Ordering::SeqCst);
    Self {
      shared,
      producer,
      format: Default::default(),
      liveness: Liveness::default(),
      offered_fps,
      renegotiated_ns: None,
      demand_changed: false,
      stopping: false,
      ready: None,
      copy_failures: 0,
      last_frame_ns: None,
      last_source_time: None,
      sequence: 0,
    }
  }

  /// Retires the node: the pool stops handing it out before readers and
  /// subscribers hear about the failure.
  fn fail(&mut self, reason: String) {
    if let Some(ready) = self.ready.take() {
      let _ = ready.try_send(Err(reason.clone()));
    }
    if !self.shared.alive.swap(false, Ordering::SeqCst) {
      return;
    }
    self.stopping = true;
    self.liveness.stopped();
    self.shared.hub.fail(reason.clone());
    self.notify(|sink| {
      sink.interrupted(StreamInterruption::Lost {
        reason: reason.clone(),
      })
    });
  }

  /// Takes the Format the producer fixated. A Format the worker cannot read
  /// retires the node: no frame of it could be copied.
  fn on_format(&mut self, param: &Pod) -> bool {
    match self.read_format(param) {
      Ok(()) => true,
      Err(reason) => {
        self.fail(reason);
        false
      }
    }
  }

  fn read_format(&mut self, param: &Pod) -> Result<(), String> {
    use spa::param::format::{MediaSubtype, MediaType};
    let (media_type, media_subtype) =
      spa::param::format_utils::parse_format(param).map_err(|error| format!("failed to parse the PipeWire stream format: {error}"))?;
    if media_type != MediaType::Video || media_subtype != MediaSubtype::Raw {
      return Err(format!("unsupported PipeWire stream media type {media_type:?}/{media_subtype:?}"));
    }
    let mut format = spa::param::video::VideoInfoRaw::default();
    format.parse(param).map_err(|error| format!("failed to parse PipeWire raw video format: {error}"))?;
    self.format = format;
    let max = format.max_framerate();
    let fps = if max.num > 0 && max.denom > 0 {
      max.num.div_ceil(max.denom)
    } else {
      self.offered_fps
    };
    self.shared.negotiated_fps.store(fps, Ordering::SeqCst);
    self.log_format();
    Ok(())
  }

  /// The EnumFormat for the current demand, when it differs from the one
  /// offered.
  fn demand_update(&mut self) -> Option<(u32, Vec<u8>)> {
    if !self.producer.renegotiates() {
      return None;
    }
    let fps = self.shared.subscribers().demand();
    if fps == self.offered_fps {
      return None;
    }
    self.offered_fps = fps;
    self.renegotiated_ns = Some(host_monotonic_ns());
    Some((fps, shm_enum_format(fps)))
  }

  fn renegotiating(&self, now_ns: i64) -> bool {
    self.renegotiated_ns.is_some_and(|started| now_ns - started < RENEGOTIATION_GRACE_NS)
  }

  /// Reports the negotiated format on stderr when `AUV_PIPEWIRE_LOG=1`.
  ///
  /// NOTICE(linux-stream-diagnostics): the driver has no log sink; the
  /// negotiated format and frame-rate cap are otherwise visible only through
  /// frame sizes and arrival times.
  fn log_format(&self) {
    if !std::env::var("AUV_PIPEWIRE_LOG").is_ok_and(|value| value == "1") {
      return;
    }
    let size = self.format.size();
    let max = self.format.max_framerate();
    eprintln!(
      "auv-driver-linux: PipeWire node {} negotiated {:?} {}x{} max_framerate={}/{} offered_fps={} producer={:?}",
      self.shared.node_id,
      self.format.format(),
      size.width,
      size.height,
      max.num,
      max.denom,
      self.offered_fps,
      self.producer,
    );
  }

  /// Hands one frame to every subscriber that wants it, then to the hub.
  fn publish(&mut self, frame: StreamFrame) {
    let frame = Arc::new(frame);
    let arrival = frame.time.arrival_time_ns;
    let node_fps = self.shared.negotiated_fps.load(Ordering::SeqCst);
    {
      let _delivery = self.shared.delivery.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
      let mut deliveries = Vec::new();
      for subscriber in &mut self.shared.subscribers().entries {
        if subscriber.wants(arrival, node_fps) {
          subscriber.last_delivered_ns = Some(arrival);
          subscriber.held = None;
          deliveries.push((Arc::clone(&subscriber.sink), frame_for(&frame, subscriber.resolution)));
        } else {
          subscriber.held = Some(Arc::clone(&frame));
        }
      }
      for (sink, frame) in deliveries {
        sink.frame(frame);
      }
    }
    self.shared.hub.publish(frame);
  }

  /// Delivers each held frame whose subscriber's interval has passed, with
  /// the frame's own time, once the node went quiet. Driven by the heartbeat
  /// timer.
  ///
  /// While frames keep arriving, the next published frame serves a slower
  /// subscriber at its own pace; delivering held frames then as well would
  /// add deliveries between them (a 30 fps subscriber on a 60 fps node got
  /// about 34.5 fps live). "Quiet" is the heartbeat's own rule: no frame for
  /// one and a half capped intervals.
  fn deliver_held(&self) {
    if self.stopping {
      return;
    }
    let now = host_monotonic_ns();
    let node_fps = self.shared.negotiated_fps.load(Ordering::SeqCst);
    let interval = 1_000_000_000 / i64::from(node_fps.max(1));
    if self.last_frame_ns.is_some_and(|last| now - last < interval * 3 / 2) {
      return;
    }
    let _delivery = self.shared.delivery.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut deliveries = Vec::new();
    for subscriber in &mut self.shared.subscribers().entries {
      if subscriber.held.is_some() && subscriber.wants(now, node_fps) {
        let held = subscriber.held.take().expect("checked above");
        subscriber.last_delivered_ns = Some(now);
        deliveries.push((Arc::clone(&subscriber.sink), frame_for(&held, subscriber.resolution)));
      }
    }
    for (sink, frame) in deliveries {
      sink.frame(frame);
    }
  }

  /// Reports "content unchanged" as of `at_ns` to every subscriber that
  /// already has the node's newest frame. One still holding a newer frame
  /// would read it as "the frame you have is current", which it is not.
  fn notify_unchanged(&self, at_ns: i64) {
    let _delivery = self.shared.delivery.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let sinks =
      self.shared.subscribers().entries.iter().filter(|entry| entry.held.is_none()).map(|entry| Arc::clone(&entry.sink)).collect::<Vec<_>>();
    for sink in &sinks {
      sink.unchanged(at_ns);
    }
  }

  /// Calls every subscriber's sink outside the subscriber lock.
  fn notify(&self, call: impl Fn(&dyn FrameSink)) {
    let _delivery = self.shared.delivery.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let sinks = self.shared.subscribers().entries.iter().map(|entry| Arc::clone(&entry.sink)).collect::<Vec<_>>();
    for sink in &sinks {
      call(sink.as_ref());
    }
  }

  /// A buffer could not be copied. The first failure in a row suspends the
  /// subscribers; [`MAX_CONSECUTIVE_COPY_FAILURES`] in a row retire the node.
  /// Either way the screen is no longer reported as unchanged.
  fn copy_failed(&mut self, reason: String) {
    self.copy_failures += 1;
    self.shared.hub.discard_latest();
    if self.copy_failures >= MAX_CONSECUTIVE_COPY_FAILURES {
      self.fail(format!("{} PipeWire frames in a row could not be copied: {reason}", self.copy_failures));
    } else if self.copy_failures == 1 {
      self.notify(|sink| {
        sink.interrupted(StreamInterruption::Suspended {
          reason: format!("a PipeWire frame could not be copied: {reason}"),
        })
      });
    }
  }

  /// Reports "content unchanged" to subscribers while the node is streaming,
  /// quiet, and its newest frame is readable.
  ///
  /// NOTICE(linux-stream-unchanged): mutter and wlroots send frames only on
  /// damage and re-record a frame a `maxFramerate` cap skipped once the
  /// interval passes. A node that delivered nothing for one capped interval
  /// therefore shows its newest frame as of one interval ago, which is the
  /// time reported here once one and a half intervals passed (the macOS backend gets the same report from
  /// ScreenCaptureKit's `idle` status). The compositor's own pipeline delay
  /// (draw → consumer 16–25 ms p50 on GNOME in the probe) is not subtracted.
  fn heartbeat(&self) {
    if !self.liveness.streaming || self.stopping || self.copy_failures > 0 {
      return;
    }
    let Some(last) = self.last_frame_ns else {
      return;
    };
    let interval = 1_000_000_000 / i64::from(self.shared.negotiated_fps.load(Ordering::SeqCst).max(1));
    let now = host_monotonic_ns();
    // Half an interval of slack: frames paced at the cap arrive with jitter
    // around one interval and must not read as a static screen.
    if now - last < interval * 3 / 2 {
      return;
    }
    self.notify_unchanged(now - interval);
  }

  /// The heartbeat timer period: half a capped interval while a capture
  /// stream subscribes, off otherwise (one-shot captures do not need it).
  fn heartbeat_period(&self) -> Option<Duration> {
    if self.stopping || self.shared.subscribers().entries.is_empty() {
      return None;
    }
    let fps = self.shared.negotiated_fps.load(Ordering::SeqCst).max(1);
    Some(Duration::from_secs(1) / (2 * fps))
  }

  /// Reads one dequeued buffer into an owned frame.
  ///
  /// # Safety
  /// `buffer` must be a buffer dequeued from the worker's stream and not yet
  /// queued back.
  unsafe fn read_buffer(&mut self, buffer: *mut pw::sys::pw_buffer, arrival: i64) -> BufferContent {
    // SAFETY: the caller guarantees a live dequeued buffer.
    let spa_buffer = unsafe { &*(*buffer).buffer };
    let mut pts = None;
    let mut crop = None;
    for index in 0..spa_buffer.n_metas as usize {
      // SAFETY: `metas` holds `n_metas` entries.
      let meta = unsafe { &*spa_buffer.metas.add(index) };
      if meta.data.is_null() {
        continue;
      }
      if meta.type_ == spa::sys::SPA_META_Header && meta.size as usize >= std::mem::size_of::<spa::sys::spa_meta_header>() {
        // SAFETY: the meta is a header of at least its size.
        let header = unsafe { &*(meta.data as *const spa::sys::spa_meta_header) };
        if header.flags & spa::sys::SPA_META_HEADER_FLAG_CORRUPTED != 0 {
          return BufferContent::Skipped;
        }
        pts = Some(header.pts);
      } else if meta.type_ == spa::sys::SPA_META_VideoCrop && meta.size as usize >= std::mem::size_of::<spa::sys::spa_meta_region>() {
        // SAFETY: the meta is a region of at least its size.
        let region = unsafe { &*(meta.data as *const spa::sys::spa_meta_region) }.region;
        crop = Some((region.position.x, region.position.y, region.size.width, region.size.height));
      }
    }
    if spa_buffer.n_datas == 0 {
      return BufferContent::Failed("the buffer has no data planes".to_string());
    }
    // SAFETY: `datas` holds `n_datas` entries with valid chunks.
    let data = unsafe { &*spa_buffer.datas };
    let chunk = unsafe { &*data.chunk };
    if chunk.flags & spa::sys::SPA_CHUNK_FLAG_CORRUPTED as i32 != 0 {
      return BufferContent::Skipped;
    }
    // NOTICE: every content buffer in the 2026-10-22 probe runs (GNOME and
    // wlroots) had a non-zero chunk size; mutter sends size 0 for SHM buffers
    // that only carry metadata.
    if chunk.size == 0 {
      return BufferContent::Unchanged;
    }
    if data.type_ != spa::sys::SPA_DATA_MemFd && data.type_ != spa::sys::SPA_DATA_MemPtr {
      // TODO(linux-stream-dmabuf): only SHM is offered, so another memory
      // type is a producer that ignored the Buffers param.
      return BufferContent::Failed(format!("unexpected PipeWire buffer data type {}", data.type_));
    }
    if data.data.is_null() {
      return BufferContent::Failed("the SHM buffer is not memory-mapped".to_string());
    }
    let (source_time_ns, source_kind) = source_time(self.producer, pts, arrival);
    // A source time already delivered is the same frame.
    if source_time_ns.is_some() && source_time_ns == self.last_source_time {
      return BufferContent::Skipped;
    }
    let size = self.format.size();
    let content = content_rect(size.width, size.height, crop);
    // SAFETY: MAP_BUFFERS mapped `maxsize` bytes at `data.data`.
    let source = unsafe { std::slice::from_raw_parts(data.data as *const u8, data.maxsize as usize) };
    let (bytes, layout) =
      match FrameLayout::new(self.format, chunk.offset, chunk.stride, source.len()).and_then(|layout| layout.copy_region(source, content)) {
        Ok(copy) => copy,
        Err(error) => return BufferContent::Failed(error.to_string()),
      };
    self.last_source_time = source_time_ns.or(self.last_source_time);
    self.sequence += 1;
    let full = self.shared.bounds;
    let scale_factor = if full.size.width > 0.0 {
      f64::from(size.width) / full.size.width
    } else {
      1.0
    };
    let bounds = Rect::new(
      full.origin.x + f64::from(content.x) / scale_factor,
      full.origin.y + f64::from(content.y) / scale_factor,
      f64::from(content.width) / scale_factor,
      f64::from(content.height) / scale_factor,
    );
    BufferContent::Frame(StreamFrame {
      time: FrameTime {
        source_time_ns,
        source_kind,
        arrival_time_ns: arrival,
        source_sequence: self.sequence,
      },
      pixel_size: PixelSize::new(content.width, content.height),
      bounds,
      scale_factor,
      origin: Some(Position::in_screen(ScreenPoint::from(bounds.origin))),
      backend: SHM_BACKEND.to_string(),
      pixels: Arc::new(ShmPixels { bytes, layout }),
    })
  }
}

/// The frame as one subscriber receives it.
fn frame_for(frame: &Arc<StreamFrame>, resolution: CaptureResolution) -> StreamFrame {
  let mut frame = StreamFrame::clone(frame);
  if resolution == CaptureResolution::Logical && frame.scale_factor > 1.0 {
    let size = PixelSize::new((frame.bounds.size.width.round() as u32).max(1), (frame.bounds.size.height.round() as u32).max(1));
    frame.pixels = Arc::new(LogicalPixels {
      inner: frame.pixels,
      size,
    });
    frame.pixel_size = size;
    frame.scale_factor = 1.0;
  }
  frame
}

fn run_worker(
  fd: OwnedFd,
  shared: Arc<Shared>,
  commands: pw::channel::Receiver<Command>,
  ready: &mpsc::SyncSender<Result<(), String>>,
) -> DriverResult<()> {
  let worker = Rc::new(RefCell::new(Worker::new(
    Arc::clone(&shared),
    Producer::from_desktop(&std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default()),
  )));
  let mainloop = pw::main_loop::MainLoopBox::new(None).map_err(|error| backend(format!("failed to create PipeWire mainloop: {error}")))?;
  let context =
    pw::context::ContextBox::new(mainloop.loop_(), None).map_err(|error| backend(format!("failed to create PipeWire context: {error}")))?;
  let core = context.connect_fd(fd, None).map_err(|error| backend(format!("failed to connect to portal PipeWire remote: {error}")))?;
  let stream = pw::stream::StreamBox::new(
    &core,
    "auv-screen-capture",
    properties! {
      *pw::keys::MEDIA_TYPE => "Video",
      *pw::keys::MEDIA_CATEGORY => "Capture",
      *pw::keys::MEDIA_ROLE => "Screen",
    },
  )
  .map_err(|error| backend(format!("failed to create PipeWire stream: {error}")))?;
  // Callbacks run inside `iterate` below, never while the loop body holds a
  // borrow of the worker. Callbacks that may reach a sink (frames, state
  // changes, the heartbeat) are stream and timer callbacks; the command
  // channel callback only sets flags, because a sink that stops its stream
  // sends a command, and the channel holds its lock while it dispatches.
  let _listener = stream
    .add_local_listener_with_user_data(Rc::clone(&worker))
    .state_changed(|_, worker, _, new| {
      let mut worker = worker.borrow_mut();
      match new {
        pw::stream::StreamState::Streaming => {
          if let Some(ready) = worker.ready.take() {
            let _ = ready.try_send(Ok(()));
          }
          worker.renegotiated_ns = None;
          if worker.liveness.streaming() {
            worker.notify(|sink| sink.resumed());
          }
        }
        pw::stream::StreamState::Error(error) => worker.fail(format!("PipeWire stream error: {error}")),
        pw::stream::StreamState::Paused => {
          let expected = worker.stopping || worker.renegotiating(host_monotonic_ns());
          if worker.liveness.paused(expected) {
            // A paused producer sends nothing, so its last frame must not
            // pass for the current screen after the refresh wait. A producer
            // that died (xdg-desktop-portal-wlr exiting) leaves the node
            // paused, not disconnected.
            worker.shared.hub.discard_latest();
            worker.notify(|sink| {
              sink.interrupted(StreamInterruption::Suspended {
                reason: "the compositor paused the screencast".to_string(),
              })
            });
          }
        }
        pw::stream::StreamState::Unconnected => {
          worker.liveness.stopped();
          if !worker.stopping {
            worker.fail("the PipeWire screencast stream disconnected".to_string());
          }
        }
        pw::stream::StreamState::Connecting => {}
      }
    })
    .param_changed(|stream, worker, id, param| {
      let Some(param) = param else {
        return;
      };
      if id != spa::param::ParamType::Format.as_raw() || !worker.borrow_mut().on_format(param) {
        return;
      }
      let params = [
        shm_buffers_param(),
        meta_param(spa::sys::SPA_META_Header, std::mem::size_of::<spa::sys::spa_meta_header>()),
        meta_param(spa::sys::SPA_META_VideoCrop, std::mem::size_of::<spa::sys::spa_meta_region>()),
      ];
      let mut params = params.iter().filter_map(|pod| Pod::from_bytes(pod)).collect::<Vec<_>>();
      let _ = stream.update_params(&mut params);
    })
    .process(|stream, worker| {
      let arrival = host_monotonic_ns();
      // Only the newest queued buffer is read; older ones go straight back.
      let mut newest: *mut pw::sys::pw_buffer = std::ptr::null_mut();
      loop {
        // SAFETY: every dequeued buffer is queued back below.
        let buffer = unsafe { stream.dequeue_raw_buffer() };
        if buffer.is_null() {
          break;
        }
        if !newest.is_null() {
          // SAFETY: `newest` was dequeued from this stream and not queued yet.
          unsafe { stream.queue_raw_buffer(newest) };
        }
        newest = buffer;
      }
      if newest.is_null() {
        return;
      }
      let mut worker = worker.borrow_mut();
      // SAFETY: `newest` is a dequeued buffer of this stream; it is queued
      // back right after and no pointer into it outlives the call.
      let content = unsafe { worker.read_buffer(newest, arrival) };
      // SAFETY: as above.
      unsafe { stream.queue_raw_buffer(newest) };
      match content {
        BufferContent::Frame(frame) => {
          worker.copy_failures = 0;
          worker.last_frame_ns = Some(arrival);
          worker.publish(frame);
        }
        BufferContent::Unchanged => {
          if worker.copy_failures == 0 {
            worker.notify_unchanged(arrival);
          }
        }
        BufferContent::Skipped => {}
        BufferContent::Failed(reason) => worker.copy_failed(reason),
      }
    })
    .register()
    .map_err(|error| backend(format!("failed to register PipeWire stream listener: {error}")))?;

  // TODO(pipewire-serial-target): ScreenCast v6 deprecates reusable numeric
  // node IDs in favor of `pipewire-serial` plus PW_KEY_TARGET_OBJECT. Keep the
  // current node ID until the minimum portal/PipeWire compatibility boundary
  // is explicitly raised and tested.
  let enum_format = shm_enum_format(worker.borrow().offered_fps);
  let mut params = [Pod::from_bytes(&enum_format).ok_or_else(|| backend("failed to build PipeWire raw video format param"))?];
  stream
    .connect(
      spa::utils::Direction::Input,
      Some(shared.node_id),
      pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
      &mut params,
    )
    .map_err(|error| backend(format!("failed to connect PipeWire stream {}: {error}", shared.node_id)))?;

  let heartbeat = mainloop.loop_().add_timer({
    let worker = Rc::clone(&worker);
    move |_| {
      let worker = worker.borrow();
      worker.deliver_held();
      worker.heartbeat();
    }
  });
  let _commands = commands.attach(mainloop.loop_(), {
    let worker = Rc::clone(&worker);
    move |command| match command {
      Command::DemandChanged => worker.borrow_mut().demand_changed = true,
      Command::Stop => worker.borrow_mut().stopping = true,
    }
  });

  // A synchronous connect failure callback may already have stopped the node.
  if !shared.alive.load(Ordering::SeqCst) {
    return Err(backend("the PipeWire screencast stream stopped during connection"));
  }
  // The opener waits until the stream first streams: nothing above waits for
  // the PipeWire server, so readiness here would let a remote that never
  // answers pass the open timeout.
  worker.borrow_mut().ready = Some(ready.clone());

  // The loop body runs between dispatches, outside every callback, so it may
  // touch the stream and the heartbeat timer (both borrow the loop and cannot
  // move into a callback).
  let mut heartbeat_period = None;
  while !worker.borrow().stopping {
    mainloop.loop_().iterate(pw::loop_::Timeout::Infinite);
    let update = {
      let mut worker = worker.borrow_mut();
      if std::mem::take(&mut worker.demand_changed) && !worker.stopping {
        worker.demand_update()
      } else {
        None
      }
    };
    if let Some((fps, pod)) = update {
      let result = match Pod::from_bytes(&pod) {
        Some(pod) => stream.update_params(&mut [pod]).map_err(|error| error.to_string()),
        None => Err("invalid EnumFormat pod".to_string()),
      };
      if let Err(error) = result {
        worker.borrow_mut().fail(format!("failed to offer a {fps} fps cap on the PipeWire stream: {error}"));
      }
    }
    let period = worker.borrow().heartbeat_period();
    if period != heartbeat_period {
      let _ = heartbeat.update_timer(period, period);
      heartbeat_period = period;
    }
  }
  let _ = stream.disconnect();
  shared.alive.store(false, Ordering::SeqCst);
  shared.hub.fail("the PipeWire screencast stream stopped".to_string());
  Ok(())
}

#[cfg(test)]
#[path = "stream_test.rs"]
mod tests;
