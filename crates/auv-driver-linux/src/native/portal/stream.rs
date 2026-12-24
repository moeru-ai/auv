//! One push-based PipeWire consumer per ScreenCast node.
//!
//! A [`NodeStream`] connects to one portal node and pushes every new frame to
//! its subscribers (capture streams, [`FrameSink`]) and to a latest-frame hub
//! that one-shot display captures read. Every frame is copied out of the
//! PipeWire buffer right away, so the buffer goes back to the compositor at
//! once and a frame stays valid for as long as a consumer holds it:
//!
//! - DMA-BUF, negotiated with the modifiers EGL can import (`egl.rs`): a GPU
//!   copy into an owned RGBA8 texture; CPU pixels are read back on request.
//! - SHM, the fallback when EGL or every modifier is unavailable: one memcpy
//!   of the content rows; RGBA conversion on request.
//!
//! The negotiated frame-rate cap follows demand: the highest `max_fps` of the
//! subscribers, or [`IDLE_MAX_FPS`] when only one-shot captures read the node.
//! A new cap is offered on the live stream (`pw_stream_update_params`), not by
//! reconnecting; a wlroots node keeps one fixed cap instead
//! (NOTICE(xdpw-renegotiation-crash) on [`Producer::renegotiates`]). See "Capture Stream" in `docs/TERMS_AND_CONCEPTS.md`.

use std::cell::RefCell;
use std::collections::HashSet;
use std::os::fd::OwnedFd;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, Weak, mpsc};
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
use spa::param::video::VideoFormat;
use spa::pod::Pod;

use super::egl::{DmabufLayout, DmabufPlane, GpuCopier};
use super::format::{DMABUF_FORMATS, FormatModifier, buffers_param, dmabuf_enum_format, format_modifier, meta_param, shm_enum_format};
use super::frame_layout::{FrameLayout, PixelRect};
use crate::error::backend;

const STREAM_OPEN_TIMEOUT: Duration = Duration::from_secs(5);
const FRAME_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a read-back of a GPU frame waits for the worker. The worker
/// answers between two dispatches, so this only bounds a wedged worker.
const GPU_READ_TIMEOUT: Duration = Duration::from_secs(5);

/// Owned GPU frame textures a node may hand out at once. While consumers hold
/// this many, a new frame is not handed out (and the subscribers are
/// suspended) instead of growing GPU memory: one 2560x1440 RGBA8 texture is
/// 14.7 MB. The newest such frame is kept in one more texture until the node
/// goes quiet ([`Worker::deliver_pending`]).
const MAX_GPU_FRAMES: usize = 12;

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
const DMABUF_BACKEND: &str = "linux.pipewire.stream.dmabuf";

/// Consecutive buffers that fail to copy before the worker gives up on the
/// negotiated memory.
///
/// NOTICE: an SHM copy fails only when the buffer contradicts the negotiated
/// format (stride, size, mapping), and a DMA-BUF copy when EGL rejects the
/// import or the blit; neither heals by itself. One failure is reported as a
/// suspension right away; the worker acts after a few in a row instead of on
/// the first, so a single torn buffer around a resize does not tear the
/// stream down. SHM then retires the node as lost; DMA-BUF drops the
/// modifier ([`Worker::reject_dmabuf`]).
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

/// How the negotiated Format hands frames over.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Memory {
  #[default]
  Shm,
  DmaBuf,
}

/// DMA-BUF `(fourcc, modifier)` pairs whose frames could not be imported in
/// this process. They are not offered again, so a reopened node (and every
/// later one on the same GPU) negotiates another modifier or SHM.
fn rejected_modifiers() -> MutexGuard<'static, HashSet<(u32, u64)>> {
  static REJECTED: OnceLock<Mutex<HashSet<(u32, u64)>>> = OnceLock::new();
  REJECTED.get_or_init(Default::default).lock().unwrap_or_else(|poisoned| poisoned.into_inner())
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
  /// Work GPU frames hand to the worker, which owns the GL context.
  gpu: Mutex<GpuRequests>,
}

/// GPU frame work queued for the worker thread.
#[derive(Default)]
struct GpuRequests {
  /// Set when the worker exits: its textures are gone, and a read must fail
  /// at once instead of waiting for an answer.
  closed: bool,
  reads: Vec<GpuRead>,
  released: Vec<u32>,
}

struct GpuRead {
  texture: u32,
  size: Option<PixelSize>,
  reply: mpsc::SyncSender<DriverResult<image::RgbaImage>>,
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
      gpu: Mutex::new(GpuRequests::default()),
    }
  }

  fn subscribers(&self) -> MutexGuard<'_, Subscribers> {
    self.subscribers.lock().expect("subscribers poisoned")
  }

  fn gpu_requests(&self) -> MutexGuard<'_, GpuRequests> {
    self.gpu.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
  }

  /// Fails every pending GPU read (their reply channels close) and every
  /// later one. Runs once the worker, and with it the GL context, is gone.
  fn close_gpu(&self) {
    let mut requests = self.gpu_requests();
    requests.closed = true;
    requests.reads.clear();
    requests.released.clear();
  }

  fn on_worker_thread(&self) -> bool {
    self.worker_thread.get() == Some(&thread::current().id())
  }
}

enum Command {
  /// A subscriber came or went; the worker re-evaluates the frame-rate cap
  /// and the heartbeat.
  DemandChanged,
  /// A GPU frame queued work in [`Shared::gpu`]; wakes the worker.
  Gpu,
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
    let worker_commands = commands.clone();
    let worker = thread::Builder::new()
      .name(format!("auv-pipewire-{node_id}"))
      .spawn(move || {
        let _ = worker_shared.worker_thread.set(thread::current().id());
        if let Err(error) = run_worker(fd, Arc::clone(&worker_shared), worker_commands, command_receiver, &ready_sender) {
          let _ = ready_sender.try_send(Err(error.to_string()));
          worker_shared.hub.fail(error.to_string());
        }
        worker_shared.alive.store(false, Ordering::SeqCst);
        worker_shared.close_gpu();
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

/// A GPU frame read back to CPU RGBA by the worker: a held-back frame
/// delivered while consumers still hold every GPU frame
/// ([`Worker::deliver_pending`]).
struct CpuPixels(image::RgbaImage);

impl FramePixels for CpuPixels {
  fn to_rgba(&self) -> DriverResult<image::RgbaImage> {
    Ok(self.0.clone())
  }

  fn as_any(&self) -> &dyn std::any::Any {
    self
  }
}

/// A DMA-BUF frame copied into an owned GPU texture of the node's worker.
/// Dropping the last clone returns the texture to the worker's pool.
struct GpuPixels {
  texture: u32,
  // The hub owns its latest frame, so a frame must not keep the hub alive.
  shared: Weak<Shared>,
  commands: pw::channel::Sender<Command>,
  worker: thread::ThreadId,
}

impl GpuPixels {
  /// Reads the frame back to CPU RGBA, scaled on the GPU to `size` when it
  /// is given. The worker thread owns the GL context and does the read.
  fn read(&self, size: Option<PixelSize>) -> DriverResult<image::RgbaImage> {
    if thread::current().id() == self.worker {
      // `FrameSink` callbacks run on the worker; a read there would wait on itself.
      return Err(backend("GPU stream frames cannot be read on the PipeWire capture thread"));
    }
    let gone = || backend("the PipeWire screencast stream stopped; its GPU frames are gone");
    let shared = self.shared.upgrade().ok_or_else(gone)?;
    let (reply, response) = mpsc::sync_channel(1);
    {
      let mut requests = shared.gpu_requests();
      if requests.closed {
        return Err(gone());
      }
      requests.reads.push(GpuRead {
        texture: self.texture,
        size,
        reply,
      });
    }
    let _ = self.commands.send(Command::Gpu);
    match response.recv_timeout(GPU_READ_TIMEOUT) {
      Ok(image) => image,
      Err(mpsc::RecvTimeoutError::Disconnected) => Err(gone()),
      Err(mpsc::RecvTimeoutError::Timeout) => Err(backend("timed out reading a GPU stream frame")),
    }
  }
}

impl FramePixels for GpuPixels {
  fn to_rgba(&self) -> DriverResult<image::RgbaImage> {
    self.read(None)
  }

  fn as_any(&self) -> &dyn std::any::Any {
    self
  }
}

impl Drop for GpuPixels {
  fn drop(&mut self) {
    // Queued, not sent: a frame may drop inside a channel dispatch, and the
    // worker drains the queue before it copies the next frame.
    if let Some(shared) = self.shared.upgrade() {
      let mut requests = shared.gpu_requests();
      if !requests.closed {
        requests.released.push(self.texture);
      }
    }
  }
}

/// A stream frame's pixels as CPU RGBA of exactly `size`: a GPU frame is
/// scaled by the blit that reads it back, other frames on the CPU.
///
/// TODO(linux-stream-cpu-resize): `image::imageops::resize` is the only CPU
/// resize path here. The encoder slice measured it too slow for per-frame
/// scaling of a 2560x1440 stream (10.2 fps into 1920x1080); switch this one
/// path to a SIMD resizer when a per-frame consumer of SHM frames needs it
/// (the NVENC encoder scales SHM frames of another size here).
pub(crate) fn rgba_at(pixels: &dyn FramePixels, size: PixelSize) -> DriverResult<image::RgbaImage> {
  if let Some(gpu) = pixels.as_any().downcast_ref::<GpuPixels>() {
    return gpu.read(Some(size));
  }
  // A logical frame is the native one resized on read; resizing its result
  // again would resample twice.
  if let Some(logical) = pixels.as_any().downcast_ref::<LogicalPixels>() {
    return rgba_at(logical.inner.as_ref(), size);
  }
  let image = pixels.to_rgba()?;
  if image.dimensions() == (size.width, size.height) {
    return Ok(image);
  }
  Ok(image::imageops::resize(&image, size.width, size.height, image::imageops::FilterType::Triangle))
}

/// A frame resized to logical pixels on read, for `CaptureResolution::Logical`
/// subscribers of a scaled monitor.
struct LogicalPixels {
  inner: Arc<dyn FramePixels>,
  size: PixelSize,
}

impl FramePixels for LogicalPixels {
  fn to_rgba(&self) -> DriverResult<image::RgbaImage> {
    rgba_at(self.inner.as_ref(), self.size)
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
  /// Consumers hold [`MAX_GPU_FRAMES`] GPU frames, so this one was copied
  /// into one more texture and is not handed out yet ([`Worker::pending`]).
  HeldBack(StreamFrame),
  /// The buffer contradicts the negotiated format, or EGL could not import
  /// or copy it.
  Failed(String),
}

/// The worker thread's state; lives on that thread only.
struct Worker {
  shared: Arc<Shared>,
  /// Handed to GPU frames, which wake the worker for read-backs.
  commands: pw::channel::Sender<Command>,
  producer: Producer,
  /// The EGL importer, when DMA-BUF is available on this host.
  gpu: Option<GpuCopier>,
  /// Why DMA-BUF is not offered, when it is not.
  dmabuf_unavailable: Option<String>,
  /// The DMA-BUF formats offered, with the modifiers EGL imports for each,
  /// in [`DMABUF_FORMATS`] order. Empty offers SHM only.
  dmabuf_offer: Vec<(VideoFormat, u32, Vec<u64>)>,
  format: spa::param::video::VideoInfoRaw,
  memory: Memory,
  liveness: Liveness,
  /// The cap of the EnumFormat the worker offers.
  offered_fps: u32,
  /// Host ns when the worker offered a new cap on the live stream.
  renegotiated_ns: Option<i64>,
  demand_changed: bool,
  /// The DMA-BUF offer shrank; the loop offers the new EnumFormats.
  offer_changed: bool,
  /// Set when the worker stops or fails; the loop exits after the current
  /// iteration, and the state changes it causes are not reported.
  stopping: bool,
  /// Answers [`NodeStream::open`] once: Ok when the stream first streams, the
  /// reason when the node fails first.
  ready: Option<mpsc::SyncSender<Result<(), String>>>,
  copy_failures: u32,
  /// Frames are held back because consumers hold every GPU frame.
  held_back: bool,
  /// The newest held-back frame, in the one texture beyond
  /// [`MAX_GPU_FRAMES`]. A newer buffer replaces it; it is delivered once the
  /// node goes quiet ([`Self::deliver_pending`]). Without it, the last frame
  /// before a static screen was lost, and one-shot captures timed out and
  /// subscribers stayed suspended until the screen changed again.
  pending: Option<StreamFrame>,
  last_frame_ns: Option<i64>,
  last_source_time: Option<i64>,
  sequence: u64,
}

impl Worker {
  fn new(shared: Arc<Shared>, commands: pw::channel::Sender<Command>, producer: Producer) -> Self {
    let offered_fps = if producer.renegotiates() {
      IDLE_MAX_FPS
    } else {
      FIXED_MAX_FPS
    };
    shared.negotiated_fps.store(offered_fps, Ordering::SeqCst);
    Self {
      shared,
      commands,
      producer,
      gpu: None,
      dmabuf_unavailable: Some("not opened".to_string()),
      dmabuf_offer: Vec::new(),
      format: Default::default(),
      memory: Memory::Shm,
      liveness: Liveness::default(),
      offered_fps,
      renegotiated_ns: None,
      demand_changed: false,
      offer_changed: false,
      stopping: false,
      ready: None,
      copy_failures: 0,
      held_back: false,
      pending: None,
      last_frame_ns: None,
      last_source_time: None,
      sequence: 0,
    }
  }

  /// Opens the EGL importer and offers DMA-BUF with the modifiers it imports
  /// (minus those this process already failed to import).
  ///
  /// NOTICE(linux-dmabuf-opt-out): `AUV_PIPEWIRE_DMABUF=0` offers SHM only.
  /// It is the escape hatch for a driver whose DMA-BUF import misbehaves and
  /// the switch SHM measurements use; DMA-BUF stays the default.
  fn open_gpu(&mut self) {
    if std::env::var("AUV_PIPEWIRE_DMABUF").is_ok_and(|value| value == "0") {
      self.dmabuf_unavailable = Some("disabled by AUV_PIPEWIRE_DMABUF=0".to_string());
      return;
    }
    match GpuCopier::open() {
      Ok(gpu) => {
        self.dmabuf_offer = DMABUF_FORMATS.iter().map(|&(format, fourcc)| (format, fourcc, gpu.modifiers(fourcc))).collect();
        self.dmabuf_unavailable = None;
        self.gpu = Some(gpu);
        self.drop_rejected_modifiers();
        if self.dmabuf_offer.is_empty() {
          self.dmabuf_unavailable = Some("EGL imports no modifier of the offered formats".to_string());
        }
      }
      Err(error) => self.dmabuf_unavailable = Some(error.to_string()),
    }
  }

  fn drop_rejected_modifiers(&mut self) {
    let rejected = rejected_modifiers();
    for (_, fourcc, modifiers) in &mut self.dmabuf_offer {
      modifiers.retain(|modifier| !rejected.contains(&(*fourcc, *modifier)));
    }
    self.dmabuf_offer.retain(|(_, _, modifiers)| !modifiers.is_empty());
  }

  /// The EnumFormat params for a `max_fps` cap: every DMA-BUF format with
  /// its importable modifiers first, then SHM.
  fn enum_formats(&self, max_fps: u32) -> Vec<Vec<u8>> {
    self
      .dmabuf_offer
      .iter()
      .map(|(format, _, modifiers)| dmabuf_enum_format(*format, modifiers, max_fps))
      .chain([shm_enum_format(max_fps)])
      .collect()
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

  /// Takes the Format the producer fixated; true when the consumer answers it
  /// with [`Self::buffer_params`]. A Format the worker cannot read retires
  /// the node: no frame of it could be copied.
  fn on_format(&mut self, param: &Pod) -> bool {
    match self.read_format(param) {
      Ok(fixated) => fixated,
      Err(reason) => {
        self.fail(reason);
        false
      }
    }
  }

  /// The params the consumer answers a fixated Format with: Buffers for its
  /// memory type and the metas it reads.
  fn buffer_params(&self) -> [Vec<u8>; 3] {
    [
      buffers_param(self.memory == Memory::DmaBuf),
      meta_param(spa::sys::SPA_META_Header, std::mem::size_of::<spa::sys::spa_meta_header>()),
      meta_param(spa::sys::SPA_META_VideoCrop, std::mem::size_of::<spa::sys::spa_meta_region>()),
    ]
  }

  /// Ok(false) for a Format whose modifier the producer has not fixated yet.
  fn read_format(&mut self, param: &Pod) -> Result<bool, String> {
    use spa::param::format::{MediaSubtype, MediaType};
    let (media_type, media_subtype) =
      spa::param::format_utils::parse_format(param).map_err(|error| format!("failed to parse the PipeWire stream format: {error}"))?;
    if media_type != MediaType::Video || media_subtype != MediaSubtype::Raw {
      return Err(format!("unsupported PipeWire stream media type {media_type:?}/{media_subtype:?}"));
    }
    let mut format = spa::param::video::VideoInfoRaw::default();
    format.parse(param).map_err(|error| format!("failed to parse PipeWire raw video format: {error}"))?;
    self.memory = match format_modifier(param) {
      FormatModifier::None => Memory::Shm,
      FormatModifier::Fixated(_) => Memory::DmaBuf,
      // NOTICE(linux-dmabuf-fixation): DONT_FIXATE makes the producer
      // allocate, fixate and re-announce the Format; consumers only parse
      // the result (https://docs.pipewire.org/devel/page_dma_buf.html), as
      // mutter and xdg-desktop-portal-wlr do (`xdpw
      // pipewire_screencast.c:439-499`). A Format that still lists modifiers
      // is that first step: wait for the fixated one. The original branch
      // fixated on the consumer side instead, which is a renegotiation (see
      // NOTICE(xdpw-renegotiation-crash)).
      FormatModifier::Open(modifiers) => {
        self.log(&format!("the producer left {} DMA-BUF modifiers open; waiting for its fixated Format", modifiers.len()));
        return Ok(false);
      }
    };
    if self.memory == Memory::DmaBuf && self.gpu.is_none() {
      return Err("the producer fixated a DMA-BUF format that was not offered".to_string());
    }
    if let Some(gpu) = self.gpu.as_mut() {
      gpu.forget_all();
    }
    self.format = format;
    let max = format.max_framerate();
    let fps = if max.num > 0 && max.denom > 0 {
      max.num.div_ceil(max.denom)
    } else {
      self.offered_fps
    };
    self.shared.negotiated_fps.store(fps, Ordering::SeqCst);
    self.log_format();
    Ok(true)
  }

  /// The EnumFormats for the current demand, when it differs from the cap
  /// offered.
  fn demand_update(&mut self) -> Option<(u32, Vec<Vec<u8>>)> {
    if !self.producer.renegotiates() {
      return None;
    }
    let fps = self.shared.subscribers().demand();
    if fps == self.offered_fps {
      return None;
    }
    self.offered_fps = fps;
    self.renegotiated_ns = Some(host_monotonic_ns());
    Some((fps, self.enum_formats(fps)))
  }

  fn renegotiating(&self, now_ns: i64) -> bool {
    self.renegotiated_ns.is_some_and(|started| now_ns - started < RENEGOTIATION_GRACE_NS)
  }

  fn log(&self, message: &str) {
    if std::env::var("AUV_PIPEWIRE_LOG").is_ok_and(|value| value == "1") {
      eprintln!("auv-driver-linux: PipeWire node {}: {message}", self.shared.node_id);
    }
  }

  /// Reports the negotiated format on stderr when `AUV_PIPEWIRE_LOG=1`.
  ///
  /// NOTICE(linux-stream-diagnostics): the driver has no log sink; the
  /// negotiation outcome (DMA-BUF or SHM, the modifier, why DMA-BUF was not
  /// offered) is otherwise visible only per frame as the `backend` name.
  fn log_format(&self) {
    if !std::env::var("AUV_PIPEWIRE_LOG").is_ok_and(|value| value == "1") {
      return;
    }
    let size = self.format.size();
    let max = self.format.max_framerate();
    eprintln!(
      "auv-driver-linux: PipeWire node {} negotiated {:?} {}x{} memory={:?} modifier=0x{:x} max_framerate={}/{} offered_fps={} producer={:?} egl={} dmabuf_unavailable={:?}",
      self.shared.node_id,
      self.format.format(),
      size.width,
      size.height,
      self.memory,
      self.format.modifier(),
      max.num,
      max.denom,
      self.offered_fps,
      self.producer,
      self.gpu.as_ref().map_or("none", GpuCopier::platform),
      self.dmabuf_unavailable,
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
  /// subscribers; [`MAX_CONSECUTIVE_COPY_FAILURES`] in a row retire an SHM
  /// node, or drop the DMA-BUF modifier ([`Self::reject_dmabuf`]). Either
  /// way the screen is no longer reported as unchanged.
  fn copy_failed(&mut self, reason: String) {
    self.copy_failures += 1;
    self.pending = None;
    self.shared.hub.discard_latest();
    if self.copy_failures == 1 {
      self.notify(|sink| {
        sink.interrupted(StreamInterruption::Suspended {
          reason: format!("a PipeWire frame could not be copied: {reason}"),
        })
      });
    }
    if self.copy_failures < MAX_CONSECUTIVE_COPY_FAILURES {
      return;
    }
    let reason = format!("{} PipeWire frames in a row could not be copied: {reason}", self.copy_failures);
    match self.memory {
      Memory::Shm => self.fail(reason),
      Memory::DmaBuf => self.reject_dmabuf(reason),
    }
  }

  /// Gives up on the negotiated DMA-BUF modifier after persistent import or
  /// copy failures. It is not offered again in this process.
  ///
  /// A producer that renegotiates gets the smaller offer on the live stream
  /// (OBS does the same, `obs pipewire.c:520-562`): another modifier, or SHM
  /// once none is left. Subscribers stay suspended until a frame arrives.
  /// A wlroots node cannot renegotiate (NOTICE(xdpw-renegotiation-crash)),
  /// so it is retired as lost; the node the pool opens next offers the
  /// smaller set.
  fn reject_dmabuf(&mut self, reason: String) {
    let fourcc = DMABUF_FORMATS.iter().find(|(format, _)| *format == self.format.format()).map(|&(_, fourcc)| fourcc);
    if let Some(fourcc) = fourcc {
      rejected_modifiers().insert((fourcc, self.format.modifier()));
    }
    self.drop_rejected_modifiers();
    if fourcc.is_none() || !self.producer.renegotiates() {
      self.fail(reason);
      return;
    }
    self.copy_failures = 0;
    self.offer_changed = true;
    self.renegotiated_ns = Some(host_monotonic_ns());
  }

  /// Consumers hold every GPU frame, so a new frame is kept as the pending
  /// frame instead of handed out. The first one suspends the subscribers and
  /// discards the hub's stale frame (which may free a texture); the next
  /// delivered frame ends the suspension.
  fn held_back(&mut self, frame: StreamFrame) {
    self.pending = Some(frame);
    if std::mem::replace(&mut self.held_back, true) {
      return;
    }
    self.shared.hub.discard_latest();
    self.notify(|sink| {
      sink.interrupted(StreamInterruption::Suspended {
        reason: format!("consumers hold all {MAX_GPU_FRAMES} GPU frames of the PipeWire stream"),
      })
    });
  }

  /// Publishes the pending held-back frame once the node went quiet (the
  /// heartbeat's rule, as in [`Self::deliver_held`]). Driven by the
  /// heartbeat timer.
  ///
  /// While frames keep arriving, each one replaces the pending frame and the
  /// node stays suspended: that is backpressure, and delivering every
  /// held-back frame would let a consumer that hoards frames grow memory at
  /// the node's rate. A quiet node sends no frame that would end it, so the
  /// pending frame is delivered then. When consumers still hold every GPU
  /// frame, it is read back to CPU pixels and its texture returns to the
  /// pool, so GPU memory stays at [`MAX_GPU_FRAMES`] handed-out textures.
  ///
  /// TODO(linux-held-back-streaming): one-shot captures on a node that keeps
  /// streaming while consumers hold every GPU frame still wait for a texture
  /// to come back (up to [`FRAME_TIMEOUT`]). Serving them would need a read
  /// for the hub only, bounded in rate; add it if a consumer is seen to hold
  /// frames that long while the screen keeps changing.
  fn deliver_pending(&mut self) {
    if self.stopping || self.pending.is_none() {
      return;
    }
    let interval = 1_000_000_000 / i64::from(self.shared.negotiated_fps.load(Ordering::SeqCst).max(1));
    if self.last_frame_ns.is_some_and(|last| host_monotonic_ns() - last < interval * 3 / 2) {
      return;
    }
    let mut frame = self.pending.take().expect("checked above");
    self.serve_gpu_releases();
    let texture = frame.pixels.as_any().downcast_ref::<GpuPixels>().map(|pixels| pixels.texture);
    if let (Some(gpu), Some(texture)) = (self.gpu.as_mut(), texture)
      && gpu.textures_in_use() > MAX_GPU_FRAMES
    {
      match gpu.read_rgba(texture, None) {
        // Dropping the GPU pixels queues the texture for release.
        Ok(image) => frame.pixels = Arc::new(CpuPixels(image)),
        Err(error) => {
          self.copy_failed(format!("a held-back GPU frame could not be read back: {error}"));
          return;
        }
      }
      self.log("delivered a held-back frame as CPU pixels; consumers hold every GPU frame");
    }
    self.copy_failures = 0;
    self.held_back = false;
    self.publish(frame);
  }

  /// Answers the read-backs GPU frames queued. Releases go first, so the
  /// pool count is current.
  fn serve_gpu(&mut self) {
    self.serve_gpu_releases();
    let reads = std::mem::take(&mut self.shared.gpu_requests().reads);
    for read in reads {
      let result = match self.gpu.as_mut() {
        Some(gpu) => gpu.read_rgba(read.texture, read.size),
        None => Err(backend("the PipeWire stream has no GPU context")),
      };
      let _ = read.reply.send(result);
    }
  }

  /// Returns the textures of dropped GPU frames to the pool.
  fn serve_gpu_releases(&mut self) {
    let released = std::mem::take(&mut self.shared.gpu_requests().released);
    if let Some(gpu) = self.gpu.as_mut() {
      for texture in released {
        gpu.release(texture);
      }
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
    if !self.liveness.streaming || self.stopping || self.copy_failures > 0 || self.held_back {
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
  /// stream subscribes or a held-back frame waits for delivery, off
  /// otherwise (one-shot captures do not need it).
  fn heartbeat_period(&self) -> Option<Duration> {
    if self.stopping || (self.pending.is_none() && self.shared.subscribers().entries.is_empty()) {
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
    let datas = unsafe { std::slice::from_raw_parts(spa_buffer.datas, spa_buffer.n_datas as usize) };
    // SAFETY: every data plane has a valid chunk.
    if datas.iter().any(|data| unsafe { &*data.chunk }.flags & spa::sys::SPA_CHUNK_FLAG_CORRUPTED as i32 != 0) {
      return BufferContent::Skipped;
    }
    let data = &datas[0];
    // SAFETY: as above.
    let chunk = unsafe { &*data.chunk };
    // NOTICE: every content buffer in the 2026-10-22 probe runs (GNOME and
    // wlroots, SHM and DMA-BUF) had a non-zero chunk size; mutter sends size
    // 0 for buffers that only carry metadata. DMA-BUF producers that do not
    // track the size write a fake non-zero one (xdpw 9, niri 1), so only 0
    // is read.
    if chunk.size == 0 {
      return BufferContent::Unchanged;
    }
    let (source_time_ns, source_kind) = source_time(self.producer, pts, arrival);
    // A source time already delivered is the same frame.
    if source_time_ns.is_some() && source_time_ns == self.last_source_time {
      return BufferContent::Skipped;
    }
    let size = self.format.size();
    let content = content_rect(size.width, size.height, crop);
    let mut held_back = false;
    let (pixels, backend_name): (Arc<dyn FramePixels>, _) = match data.type_ {
      spa::sys::SPA_DATA_DmaBuf => {
        // This buffer supersedes the pending frame, whose texture goes back
        // to the pool before the pool is counted. A held-back frame gets the
        // same GPU copy as any frame, so PipeWire waits no longer for this
        // buffer than for a delivered one; the copy takes at most one
        // texture beyond the cap.
        self.pending = None;
        self.serve_gpu_releases();
        held_back = self.gpu.as_ref().is_some_and(|gpu| gpu.textures_in_use() >= MAX_GPU_FRAMES);
        match self.copy_dmabuf(datas, content) {
          Ok(pixels) => (pixels, DMABUF_BACKEND),
          Err(reason) => return BufferContent::Failed(reason),
        }
      }
      spa::sys::SPA_DATA_MemFd | spa::sys::SPA_DATA_MemPtr => {
        if data.data.is_null() {
          return BufferContent::Failed("the SHM buffer is not memory-mapped".to_string());
        }
        // SAFETY: MAP_BUFFERS mapped `maxsize` bytes at `data.data`.
        let source = unsafe { std::slice::from_raw_parts(data.data as *const u8, data.maxsize as usize) };
        match FrameLayout::new(self.format, chunk.offset, chunk.stride, source.len()).and_then(|layout| layout.copy_region(source, content))
        {
          Ok((bytes, layout)) => (Arc::new(ShmPixels { bytes, layout }), SHM_BACKEND),
          Err(error) => return BufferContent::Failed(error.to_string()),
        }
      }
      other => return BufferContent::Failed(format!("unexpected PipeWire buffer data type {other}")),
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
    let frame = StreamFrame {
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
      backend: backend_name.to_string(),
      pixels,
    };
    if held_back {
      BufferContent::HeldBack(frame)
    } else {
      BufferContent::Frame(frame)
    }
  }

  /// Copies the `content` of a DMA-BUF buffer into an owned GPU texture.
  fn copy_dmabuf(&mut self, datas: &[spa::sys::spa_data], content: PixelRect) -> Result<Arc<dyn FramePixels>, String> {
    let fourcc = DMABUF_FORMATS.iter().find(|(format, _)| *format == self.format.format()).map(|&(_, fourcc)| fourcc);
    let (Some(gpu), Some(fourcc)) = (self.gpu.as_mut(), fourcc) else {
      return Err(format!("a DMA-BUF buffer of {:?} that was not offered", self.format.format()));
    };
    let planes = datas
      .iter()
      .map(|data| {
        // SAFETY: every data plane has a valid chunk.
        let chunk = unsafe { &*data.chunk };
        DmabufPlane {
          fd: data.fd,
          offset: chunk.offset,
          stride: chunk.stride.max(0) as u32,
        }
      })
      .collect::<Vec<_>>();
    let size = self.format.size();
    let layout = DmabufLayout {
      width: size.width,
      height: size.height,
      fourcc,
      // A DMA-BUF Format always carries the fixated modifier (0 is LINEAR).
      modifier: self.format.modifier(),
    };
    match gpu.copy(&planes, layout, content) {
      Ok(texture) => Ok(Arc::new(GpuPixels {
        texture,
        shared: Arc::downgrade(&self.shared),
        commands: self.commands.clone(),
        worker: thread::current().id(),
      })),
      Err(error) => Err(error.to_string()),
    }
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
  command_sender: pw::channel::Sender<Command>,
  commands: pw::channel::Receiver<Command>,
  ready: &mpsc::SyncSender<Result<(), String>>,
) -> DriverResult<()> {
  let worker = Rc::new(RefCell::new(Worker::new(
    Arc::clone(&shared),
    command_sender,
    Producer::from_desktop(&std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default()),
  )));
  // The GL context becomes current on this thread, which owns it from here on.
  worker.borrow_mut().open_gpu();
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
            worker.pending = None;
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
      let params = worker.borrow().buffer_params();
      let mut params = params.iter().filter_map(|pod| Pod::from_bytes(pod)).collect::<Vec<_>>();
      let _ = stream.update_params(&mut params);
    })
    .remove_buffer(|_, worker, buffer| {
      // SAFETY: PipeWire passes a valid pw_buffer it is about to free.
      let fd = unsafe {
        let spa_buffer = &*(*buffer).buffer;
        (spa_buffer.n_datas > 0 && (*spa_buffer.datas).type_ == spa::sys::SPA_DATA_DmaBuf).then(|| (*spa_buffer.datas).fd)
      };
      if let Some(fd) = fd
        && let Some(gpu) = worker.borrow_mut().gpu.as_mut()
      {
        gpu.forget(fd);
      }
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
          worker.held_back = false;
          worker.pending = None;
          worker.last_frame_ns = Some(arrival);
          worker.publish(frame);
        }
        BufferContent::Unchanged => {
          if worker.copy_failures == 0 && !worker.held_back {
            worker.notify_unchanged(arrival);
          }
        }
        BufferContent::Skipped => {}
        BufferContent::HeldBack(frame) => {
          // A held-back frame is a frame of the node: the quiet rule counts
          // from it.
          worker.last_frame_ns = Some(arrival);
          worker.held_back(frame);
        }
        BufferContent::Failed(reason) => worker.copy_failed(reason),
      }
    })
    .register()
    .map_err(|error| backend(format!("failed to register PipeWire stream listener: {error}")))?;

  // TODO(pipewire-serial-target): ScreenCast v6 deprecates reusable numeric
  // node IDs in favor of `pipewire-serial` plus PW_KEY_TARGET_OBJECT. Keep the
  // current node ID until the minimum portal/PipeWire compatibility boundary
  // is explicitly raised and tested.
  let enum_formats = {
    let worker = worker.borrow();
    worker.enum_formats(worker.offered_fps)
  };
  let mut params = enum_formats
    .iter()
    .map(|pod| Pod::from_bytes(pod).ok_or_else(|| backend("failed to build PipeWire raw video format param")))
    .collect::<DriverResult<Vec<_>>>()?;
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
      let mut worker = worker.borrow_mut();
      worker.deliver_pending();
      worker.deliver_held();
      worker.heartbeat();
    }
  });
  let _commands = commands.attach(mainloop.loop_(), {
    let worker = Rc::clone(&worker);
    move |command| match command {
      Command::DemandChanged => worker.borrow_mut().demand_changed = true,
      // The loop body serves GPU work after every dispatch.
      Command::Gpu => {}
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
      worker.serve_gpu();
      let demand = std::mem::take(&mut worker.demand_changed) && !worker.stopping;
      let offer = std::mem::take(&mut worker.offer_changed) && !worker.stopping;
      match demand.then(|| worker.demand_update()).flatten() {
        Some(update) => Some(update),
        None if offer => Some((worker.offered_fps, worker.enum_formats(worker.offered_fps))),
        None => None,
      }
    };
    if let Some((fps, pods)) = update {
      let result = pods
        .iter()
        .map(|pod| Pod::from_bytes(pod).ok_or_else(|| "invalid EnumFormat pod".to_string()))
        .collect::<Result<Vec<_>, _>>()
        .and_then(|mut params| stream.update_params(&mut params).map_err(|error| error.to_string()));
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
