//! Resident capture streams of one compositor toplevel over
//! `ext-image-copy-capture-v1`, without a portal or a picker.
//!
//! The toplevel is named by its `ext_foreign_toplevel_handle_v1.identifier`;
//! `ext_foreign_toplevel_image_capture_source_manager_v1` turns the handle into
//! a capture source. One worker thread per stream owns its own Wayland
//! connection and runs the copy loop (`any1/wayvnc` `ext-image-copy-capture.c`
//! is the reference client):
//!
//! 1. The session sends buffer constraints (`buffer_size`, `shm_format`, ...,
//!    `done`); the worker allocates one `wl_shm` buffer that matches them.
//! 2. Per frame: `create_frame`, `attach_buffer`, `damage_buffer` (whole
//!    buffer on its first capture only), `capture`. After the first frame the
//!    compositor answers only when the toplevel has new content.
//! 3. On `ready` the content is copied out of the buffer once, as for a
//!    PipeWire SHM frame ([`ShmPixels`]), and pushed to the sink. The next
//!    capture is requested when `max_fps` allows it.
//!
//! The buffer is never written by AUV, so later captures declare no buffer
//! damage and the compositor copies only the region that changed.
//!
//! TODO(linux-toplevel-capture-dmabuf): frames are SHM copies. The session
//! also advertises `dmabuf_device`/`dmabuf_format`; importing GBM buffers
//! through the EGL path of the PipeWire stream is deferred until a consumer
//! (the NVENC encoder) needs window frames without a CPU copy.
//! TODO(linux-toplevel-capture-cursor): the cursor is not painted (options
//! 0), matching the portal display stream's hidden cursor mode.
use std::num::NonZeroU32;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use auv_driver_common::error::DriverResult;
use auv_driver_common::geometry::{PixelSize, Position, Rect};
use auv_driver_common::{
  CaptureStream, DriverError, FrameSink, FrameTime, SourceTimeKind, StreamConfig, StreamFrame, StreamInterruption, host_monotonic_ns,
};
use pipewire::spa::param::video::VideoFormat;
use wayland_client::globals::{GlobalList, GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_buffer::WlBuffer, wl_output::Transform, wl_registry, wl_shm, wl_shm::WlShm, wl_shm_pool::WlShmPool};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum, delegate_noop, event_created_child};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::{
  ext_foreign_toplevel_handle_v1::{self, ExtForeignToplevelHandleV1},
  ext_foreign_toplevel_list_v1::{self, ExtForeignToplevelListV1},
};
use wayland_protocols::ext::image_capture_source::v1::client::{
  ext_foreign_toplevel_image_capture_source_manager_v1::ExtForeignToplevelImageCaptureSourceManagerV1,
  ext_image_capture_source_v1::ExtImageCaptureSourceV1,
};
use wayland_protocols::ext::image_copy_capture::v1::client::{
  ext_image_copy_capture_frame_v1::{self, ExtImageCopyCaptureFrameV1, FailureReason},
  ext_image_copy_capture_manager_v1::{ExtImageCopyCaptureManagerV1, Options},
  ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
};

use super::portal::{FrameLayout, PixelRect, ShmPixels};
use super::shm_buffer::ShmBuffer;
use crate::error::{backend, not_found};

pub(crate) const BACKEND: &str = "linux.ext-image-copy-capture.stream.shm";
/// The backend name of a frame the compositor reported with a non-normal
/// transform (NOTICE(linux-toplevel-capture-transform) in `read_frame`).
const BACKEND_TRANSFORMED: &str = "linux.ext-image-copy-capture.stream.shm+transformed";

const OPEN_TIMEOUT: Duration = Duration::from_secs(5);

/// NOTICE: the same three-strikes policy as a PipeWire node's copy failures
/// (`MAX_CONSECUTIVE_COPY_FAILURES` in `portal/stream.rs`): the first failure
/// suspends the stream, the third in a row loses it.
const MAX_CONSECUTIVE_FAILURES: u32 = 3;

/// The toplevel a stream captures and where its frames sit.
pub(crate) struct ToplevelTarget {
  /// `ext_foreign_toplevel_handle_v1.identifier` of the toplevel.
  pub(crate) identifier: String,
  /// Logical screen bounds of the toplevel content when the stream opened.
  /// Frames take their origin from it and their size from the buffer.
  ///
  /// TODO(linux-window-stream-bounds-follow): a moved window keeps the
  /// opening origin. Following moves needs the compositor's window events
  /// (Sway IPC `SUBSCRIBE ["window"]`); add it when a consumer maps stream
  /// pixels back to screen coordinates.
  pub(crate) content: Rect,
  /// What [`StreamFrame::origin`] reports: the window's own top-left.
  pub(crate) position: Position,
}

/// Opens a stream of the toplevel `target` names. Returns once the
/// compositor accepted the capture session and sent its first buffer
/// constraints; frames follow on the worker thread.
pub(crate) fn open(target: ToplevelTarget, config: StreamConfig, sink: Arc<dyn FrameSink>) -> DriverResult<Box<dyn CaptureStream>> {
  // SAFETY: plain syscall; the result is checked and owned below.
  let wake = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
  if wake < 0 {
    return Err(backend(format!("create the capture stream wake fd: {}", std::io::Error::last_os_error())));
  }
  let control = Arc::new(Control {
    stop: AtomicBool::new(false),
    // SAFETY: `wake` is a fresh fd owned by nothing else.
    wake: unsafe { OwnedFd::from_raw_fd(wake) },
  });
  let (ready, opened) = mpsc::sync_channel(1);
  let worker_control = Arc::clone(&control);
  let worker = thread::Builder::new()
    .name("auv-toplevel-capture".to_string())
    .spawn(move || {
      let worker = match Worker::open(target, config, sink, worker_control) {
        Ok(worker) => worker,
        Err(error) => {
          let _ = ready.send(Err(error));
          return;
        }
      };
      let _ = ready.send(Ok(()));
      worker.run();
    })
    .map_err(|error| backend(format!("start the toplevel capture worker: {error}")))?;
  let mut stream = ToplevelStream {
    control,
    worker: Some(worker),
  };
  match opened.recv_timeout(OPEN_TIMEOUT + Duration::from_secs(1)) {
    Ok(Ok(())) => Ok(Box::new(stream)),
    Ok(Err(error)) => {
      let _ = stream.stop();
      Err(error)
    }
    Err(_) => {
      let _ = stream.stop();
      Err(backend("timed out opening the toplevel capture session"))
    }
  }
}

/// Stop request shared between a stream handle and its worker.
struct Control {
  stop: AtomicBool,
  /// An eventfd the worker polls next to the Wayland socket.
  wake: OwnedFd,
}

impl Control {
  fn request_stop(&self) {
    self.stop.store(true, Ordering::SeqCst);
    let one = 1u64;
    // SAFETY: writes 8 bytes from a valid u64 to an owned eventfd.
    unsafe { libc::write(self.wake.as_raw_fd(), (&raw const one).cast(), 8) };
  }

  fn stopping(&self) -> bool {
    self.stop.load(Ordering::SeqCst)
  }
}

struct ToplevelStream {
  control: Arc<Control>,
  worker: Option<thread::JoinHandle<()>>,
}

impl CaptureStream for ToplevelStream {
  fn stop(&mut self) -> DriverResult<()> {
    self.control.request_stop();
    // A sink that stops its own stream runs on the worker, which exits after
    // the callback returns; it must not wait for itself.
    if let Some(worker) = self.worker.take()
      && worker.thread().id() != thread::current().id()
    {
      let _ = worker.join();
    }
    Ok(())
  }
}

impl Drop for ToplevelStream {
  fn drop(&mut self) {
    let _ = CaptureStream::stop(self);
  }
}

/// Buffer constraints of the session, as of its last `done`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Constraints {
  size: Option<(u32, u32)>,
  shm_formats: Vec<wl_shm::Format>,
}

/// The raw pixel layout of a `wl_shm` format, for the formats a 32-bit
/// capture buffer can use. `wl_shm` codes name the little-endian 32-bit
/// word, so `ARGB8888` is the byte order B, G, R, A.
fn video_format(format: wl_shm::Format) -> Option<VideoFormat> {
  match format {
    wl_shm::Format::Argb8888 => Some(VideoFormat::BGRA),
    wl_shm::Format::Xrgb8888 => Some(VideoFormat::BGRx),
    wl_shm::Format::Abgr8888 => Some(VideoFormat::RGBA),
    wl_shm::Format::Xbgr8888 => Some(VideoFormat::RGBx),
    _ => None,
  }
}

/// The first advertised format the frame path can read, in the compositor's
/// order of preference.
fn pick_format(formats: &[wl_shm::Format]) -> Option<(wl_shm::Format, VideoFormat)> {
  formats.iter().find_map(|&format| video_format(format).map(|video| (format, video)))
}

/// The compositor's frame time as a stream source time, when it is a
/// plausible `CLOCK_MONOTONIC` reading for a frame arriving at `arrival_ns`
/// (the bounds of the PipeWire stream's `source_time`).
///
/// wlroots scene sources (Sway's toplevel sources) stamp `CLOCK_MONOTONIC`
/// when they render the copied frame (`types/ext_image_capture_source_v1/scene.c`
/// `output_commit`), so the time is a capture time.
fn source_time(presented_ns: Option<i64>, arrival_ns: i64) -> (Option<i64>, SourceTimeKind) {
  match presented_ns {
    Some(time) if time > 0 && time >= arrival_ns - 1_000_000_000 && time <= arrival_ns + 100_000_000 => {
      (Some(time), SourceTimeKind::Capture)
    }
    _ => (None, SourceTimeKind::Unknown),
  }
}

/// When the next capture may be requested, after the frame requested at
/// `previous_ns` (none for the first frame) arrived at `arrival_ns`.
///
/// Capture times advance on a fixed `max_fps` grid, so delivery holds the
/// cap on average: a wlroots toplevel source renders on damage, not on the
/// output's vblank, so its frames land about 1 ms after each request, and an
/// arrival-relative wait drifts above the cap (37.4 fps at `max_fps` 30 in
/// the live probe with three quarters of an interval). The grid restarts
/// after a quiet window, but never less than half an interval after the
/// last frame.
fn next_capture_at(previous_ns: Option<i64>, arrival_ns: i64, max_fps: NonZeroU32) -> i64 {
  let interval = frame_interval_ns(max_fps);
  let earliest = arrival_ns + interval / 2;
  previous_ns.map_or(earliest, |previous| (previous + interval).max(earliest))
}

fn frame_interval_ns(max_fps: NonZeroU32) -> i64 {
  1_000_000_000 / i64::from(max_fps.get())
}

#[derive(Debug)]
enum FrameOutcome {
  Ready {
    arrival_ns: i64,
    presented_ns: Option<i64>,
  },
  Failed(WEnum<FailureReason>),
}

/// Events the Wayland dispatch records for the worker loop.
#[derive(Default)]
struct State {
  /// Toplevel handles announced while the worker looks for its target.
  handles: Vec<(ExtForeignToplevelHandleV1, Option<String>)>,
  looking_up: bool,
  /// Constraints of the batch being received, until its `done`.
  pending: Option<Constraints>,
  /// The newest complete batch the worker did not apply yet.
  constraints: Option<Constraints>,
  stopped: bool,
  presented_ns: Option<i64>,
  transform: Option<WEnum<Transform>>,
  outcome: Option<FrameOutcome>,
}

struct Worker {
  connection: Connection,
  queue: EventQueue<State>,
  state: State,
  control: Arc<Control>,
  target: ToplevelTarget,
  config: StreamConfig,
  sink: Arc<dyn FrameSink>,
  shm: WlShm,
  handle: ExtForeignToplevelHandleV1,
  source: ExtImageCaptureSourceV1,
  session: ExtImageCopyCaptureSessionV1,
  frame: Option<ExtImageCopyCaptureFrameV1>,
  buffer: Option<(ShmBuffer, FrameLayout)>,
  /// The buffer has not been captured into yet, so the next capture damages
  /// all of it.
  buffer_fresh: bool,
  next_capture_ns: i64,
  /// The capture grid point `next_capture_ns` was derived from; none before
  /// the first frame.
  capture_grid_ns: Option<i64>,
  last_frame_ns: Option<i64>,
  next_unchanged_ns: i64,
  sequence: u64,
  failures: u32,
}

impl Worker {
  fn open(target: ToplevelTarget, config: StreamConfig, sink: Arc<dyn FrameSink>, control: Arc<Control>) -> DriverResult<Self> {
    let connection = Connection::connect_to_env().map_err(|error| backend(format!("connect to the Wayland compositor: {error}")))?;
    let (globals, mut queue) =
      registry_queue_init::<State>(&connection).map_err(|error| backend(format!("initialize the Wayland registry: {error}")))?;
    let qh = queue.handle();
    let capture_manager: ExtImageCopyCaptureManagerV1 = bind_capture_global(&globals, &qh)?;
    let source_manager: ExtForeignToplevelImageCaptureSourceManagerV1 = bind_capture_global(&globals, &qh)?;
    let list: ExtForeignToplevelListV1 = bind_capture_global(&globals, &qh)?;
    let shm: WlShm = globals.bind(&qh, 1..=1, ()).map_err(|error| backend(format!("bind wl_shm: {error}")))?;

    let mut state = State {
      looking_up: true,
      ..State::default()
    };
    // The list announces every toplevel with its identifier right after the
    // bind; the second roundtrip collects the handle events of late ones.
    for _ in 0..2 {
      queue.roundtrip(&mut state).map_err(|error| backend(format!("list the compositor's toplevels: {error}")))?;
    }
    state.looking_up = false;
    let mut handle = None;
    for (candidate, identifier) in state.handles.drain(..) {
      if handle.is_none() && identifier.as_deref() == Some(target.identifier.as_str()) {
        handle = Some(candidate);
      } else {
        candidate.destroy();
      }
    }
    // New toplevels are not needed any more; `finished` destroys the list.
    list.stop();
    let handle = handle.ok_or_else(|| not_found(format!("compositor toplevel {} (the window may have closed)", target.identifier)))?;
    let source = source_manager.create_source(&handle, &qh, ());
    let session = capture_manager.create_session(&source, Options::empty(), &qh, ());
    source_manager.destroy();
    capture_manager.destroy();

    let mut worker = Self {
      connection,
      queue,
      state,
      control,
      target,
      config,
      sink,
      shm,
      handle,
      source,
      session,
      frame: None,
      buffer: None,
      buffer_fresh: true,
      next_capture_ns: 0,
      capture_grid_ns: None,
      last_frame_ns: None,
      next_unchanged_ns: 0,
      sequence: 0,
      failures: 0,
    };
    let opened = worker.await_constraints();
    if opened.is_err() {
      worker.release();
    }
    opened.map(|()| worker)
  }

  /// Waits for the session's first constraints and allocates the buffer.
  fn await_constraints(&mut self) -> DriverResult<()> {
    let deadline = host_monotonic_ns() + OPEN_TIMEOUT.as_nanos() as i64;
    loop {
      self.queue.dispatch_pending(&mut self.state).map_err(|error| backend(format!("dispatch capture session events: {error}")))?;
      if self.state.stopped {
        return Err(backend(format!("the compositor refused to capture toplevel {}", self.target.identifier)));
      }
      if let Some(constraints) = self.state.constraints.take() {
        return self.allocate(&constraints);
      }
      let now = host_monotonic_ns();
      if now >= deadline {
        return Err(backend("timed out waiting for the capture session's buffer constraints"));
      }
      self.connection.flush().map_err(|error| backend(format!("send the capture session request: {error}")))?;
      self.wait(Some(Duration::from_nanos((deadline - now) as u64)))?;
    }
  }

  fn allocate(&mut self, constraints: &Constraints) -> DriverResult<()> {
    let (width, height) = constraints.size.ok_or_else(|| backend("the capture session sent no buffer size"))?;
    let (format, video) = pick_format(&constraints.shm_formats)
      .ok_or_else(|| backend(format!("the capture session offers no 32-bit shm format: {:?}", constraints.shm_formats)))?;
    let stride = width.checked_mul(4).ok_or_else(|| backend("capture buffer row overflows"))?;
    // Drop the old buffer first: its proxies are destroyed in `Drop`.
    self.buffer = None;
    let buffer = ShmBuffer::allocate(&self.shm, format, width, height, stride, &self.queue.handle())?;
    let layout = FrameLayout::from_parts(video, width, height, 0, stride as i32, buffer.bytes().len())?;
    self.buffer = Some((buffer, layout));
    self.buffer_fresh = true;
    Ok(())
  }

  fn run(mut self) {
    if let Err(reason) = self.run_loop() {
      self.sink.interrupted(StreamInterruption::Lost { reason });
    }
    self.release();
  }

  /// The copy loop. Returns `Err` with a reason when the stream is lost, and
  /// `Ok` when it was stopped.
  fn run_loop(&mut self) -> Result<(), String> {
    loop {
      if self.control.stopping() {
        return Ok(());
      }
      self.queue.dispatch_pending(&mut self.state).map_err(|error| format!("Wayland dispatch failed: {error}"))?;
      if self.state.stopped {
        return Err("the window closed or the compositor stopped capturing it".to_string());
      }
      if let Some(outcome) = self.state.outcome.take() {
        self.finish_frame(outcome)?;
        // A sink may have stopped the stream from its callback.
        continue;
      }
      // New constraints apply between frames, never under a capture.
      if self.frame.is_none()
        && let Some(constraints) = self.state.constraints.take()
      {
        self.allocate(&constraints).map_err(|error| error.to_string())?;
      }
      let now = host_monotonic_ns();
      if self.frame.is_none() && now >= self.next_capture_ns {
        self.request_capture();
      }
      self.heartbeat(now);
      self.connection.flush().map_err(|error| format!("Wayland flush failed: {error}"))?;
      let timeout = self.next_deadline().map(|deadline| Duration::from_nanos((deadline - host_monotonic_ns()).max(0) as u64));
      self.wait(timeout).map_err(|error| error.to_string())?;
    }
  }

  fn request_capture(&mut self) {
    let Some((buffer, _)) = self.buffer.as_ref() else {
      return;
    };
    let qh = self.queue.handle();
    let frame = self.session.create_frame(&qh, ());
    frame.attach_buffer(buffer.wl_buffer());
    if self.buffer_fresh {
      frame.damage_buffer(0, 0, buffer.width() as i32, buffer.height() as i32);
    }
    frame.capture();
    self.state.presented_ns = None;
    self.state.transform = None;
    self.frame = Some(frame);
  }

  fn finish_frame(&mut self, outcome: FrameOutcome) -> Result<(), String> {
    if let Some(frame) = self.frame.take() {
      frame.destroy();
    }
    match outcome {
      FrameOutcome::Ready {
        arrival_ns,
        presented_ns,
      } => {
        self.buffer_fresh = false;
        self.next_capture_ns = next_capture_at(self.capture_grid_ns, arrival_ns, self.config.max_fps);
        self.capture_grid_ns = Some(self.next_capture_ns);
        match self.read_frame(arrival_ns, presented_ns) {
          Ok(frame) => {
            self.failures = 0;
            self.last_frame_ns = Some(arrival_ns);
            self.sink.frame(frame);
          }
          Err(reason) => self.failed(reason)?,
        }
      }
      FrameOutcome::Failed(reason) => {
        // The compositor may have written part of the buffer.
        self.buffer_fresh = true;
        match reason {
          WEnum::Value(FailureReason::Stopped) => return Err("the window closed or the compositor stopped capturing it".to_string()),
          // A resized window: the new constraints arrive before the failure,
          // and the next capture runs on a buffer that matches them. This
          // is not an interruption.
          WEnum::Value(FailureReason::BufferConstraints) if self.state.constraints.is_some() => {}
          WEnum::Value(FailureReason::BufferConstraints) => {
            self.failed("the capture buffer does not match the session constraints".to_string())?
          }
          other => self.failed(format!("the compositor failed a capture ({other:?})"))?,
        }
      }
    }
    Ok(())
  }

  /// One failed frame: the first suspends the stream, the
  /// [`MAX_CONSECUTIVE_FAILURES`]th in a row loses it.
  fn failed(&mut self, reason: String) -> Result<(), String> {
    self.failures += 1;
    if self.failures >= MAX_CONSECUTIVE_FAILURES {
      return Err(format!("{} captures in a row failed: {reason}", self.failures));
    }
    if self.failures == 1 {
      self.sink.interrupted(StreamInterruption::Suspended { reason });
    }
    Ok(())
  }

  fn read_frame(&mut self, arrival_ns: i64, presented_ns: Option<i64>) -> Result<StreamFrame, String> {
    let Some((buffer, layout)) = self.buffer.as_ref() else {
      return Err("a capture finished without a buffer".to_string());
    };
    // NOTICE(linux-toplevel-capture-transform): wlroots scene sources render
    // the toplevel into an untransformed offscreen output, so `transform` is
    // normal; another value is flagged in the frame's backend, not undone.
    // TODO(linux-toplevel-capture-transform-value): the backend name is
    // `&'static str` (no per-frame allocation), so it says only that a
    // transform was reported, not which one. Record the value if a consumer
    // needs it, through a typed frame field rather than the name.
    let transform = self.state.transform.take();
    let (width, height) = (buffer.width(), buffer.height());
    let region = PixelRect {
      x: 0,
      y: 0,
      width,
      height,
    };
    let pixels = ShmPixels::copy(layout, buffer.bytes(), region).map_err(|error| error.to_string())?;
    let (source_time_ns, source_kind) = source_time(presented_ns, arrival_ns);
    self.sequence += 1;
    // NOTICE(wlroots-toplevel-capture-scale): the wlroots scene source renders
    // the toplevel on an offscreen output at scale 1
    // (`types/ext_image_capture_source_v1/scene.c` `source_render` sets only
    // a custom mode), so one buffer pixel is one logical pixel whatever the
    // scale of the output the window is on.
    let scale_factor = 1.0;
    let bounds = Rect::new(
      self.target.content.origin.x,
      self.target.content.origin.y,
      f64::from(width) / scale_factor,
      f64::from(height) / scale_factor,
    );
    let backend = match transform {
      None | Some(WEnum::Value(Transform::Normal)) => BACKEND,
      Some(_) => BACKEND_TRANSFORMED,
    };
    Ok(StreamFrame {
      time: FrameTime {
        source_time_ns,
        source_kind,
        arrival_time_ns: arrival_ns,
        source_sequence: self.sequence,
      },
      pixel_size: PixelSize::new(width, height),
      bounds,
      scale_factor,
      origin: Some(self.target.position.clone()),
      backend,
      pixels: Arc::new(pixels),
    })
  }

  /// Reports "content unchanged" while a capture waits for new content, once
  /// one and a half capped intervals passed without a frame, then every half
  /// interval (NOTICE(linux-stream-unchanged) in `portal/stream.rs`).
  fn heartbeat(&mut self, now: i64) {
    let Some(deadline) = self.unchanged_deadline() else {
      return;
    };
    if now < deadline {
      return;
    }
    let interval = frame_interval_ns(self.config.max_fps);
    self.next_unchanged_ns = now + interval / 2;
    self.sink.unchanged(now - interval);
  }

  fn unchanged_deadline(&self) -> Option<i64> {
    if self.frame.is_none() || self.failures > 0 {
      return None;
    }
    let last = self.last_frame_ns?;
    let interval = frame_interval_ns(self.config.max_fps);
    Some((last + interval * 3 / 2).max(self.next_unchanged_ns))
  }

  /// The next time the loop must wake without a Wayland event.
  fn next_deadline(&self) -> Option<i64> {
    let capture = (self.frame.is_none() && self.buffer.is_some()).then_some(self.next_capture_ns);
    match (capture, self.unchanged_deadline()) {
      (Some(left), Some(right)) => Some(left.min(right)),
      (left, right) => left.or(right),
    }
  }

  /// Blocks until a Wayland event, a stop request, or `timeout`.
  fn wait(&mut self, timeout: Option<Duration>) -> DriverResult<()> {
    let Some(guard) = self.queue.prepare_read() else {
      // Events are already queued; dispatch them first.
      return Ok(());
    };
    let mut fds = [
      libc::pollfd {
        fd: guard.connection_fd().as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
      },
      libc::pollfd {
        fd: self.control.wake.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
      },
    ];
    let timeout_ms = timeout.map_or(-1, |timeout| timeout.as_millis().min(i32::MAX as u128) as i32);
    // SAFETY: `fds` is a valid array of two pollfd entries.
    let polled = unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout_ms) };
    if polled < 0 {
      let error = std::io::Error::last_os_error();
      return if error.kind() == std::io::ErrorKind::Interrupted {
        Ok(())
      } else {
        Err(backend(format!("poll the Wayland connection: {error}")))
      };
    }
    if fds[0].revents & (libc::POLLIN | libc::POLLERR | libc::POLLHUP) != 0 {
      guard.read().map_err(|error| backend(format!("read Wayland events: {error}")))?;
    }
    Ok(())
  }

  /// Destroys the protocol objects; the connection closes when `self` drops.
  fn release(&mut self) {
    if let Some(frame) = self.frame.take() {
      frame.destroy();
    }
    self.session.destroy();
    self.source.destroy();
    self.handle.destroy();
    self.buffer = None;
    let _ = self.connection.flush();
  }
}

/// Binds a global the toplevel capture path needs, or reports the
/// compositor as unable to capture toplevels.
fn bind_capture_global<I>(globals: &GlobalList, qh: &QueueHandle<State>) -> DriverResult<I>
where
  I: wayland_client::Proxy + 'static,
  State: Dispatch<I, ()>,
{
  globals.bind(qh, 1..=1, ()).map_err(|_| {
    DriverError::unsupported_with_recovery(
      "window capture stream on this Wayland compositor",
      "it needs ext-image-copy-capture-v1 with foreign toplevel capture sources (Sway 1.12 or newer); stream the window's display instead",
    )
  })
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
  fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {
  }
}
delegate_noop!(State: ignore WlShm);
delegate_noop!(State: ignore WlShmPool);
delegate_noop!(State: ignore WlBuffer);
delegate_noop!(State: ExtImageCopyCaptureManagerV1);
delegate_noop!(State: ExtForeignToplevelImageCaptureSourceManagerV1);
delegate_noop!(State: ExtImageCaptureSourceV1);

impl Dispatch<ExtForeignToplevelListV1, ()> for State {
  fn event(
    state: &mut Self,
    list: &ExtForeignToplevelListV1,
    event: ext_foreign_toplevel_list_v1::Event,
    _: &(),
    _: &Connection,
    _: &QueueHandle<Self>,
  ) {
    match event {
      ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } if state.looking_up => state.handles.push((toplevel, None)),
      ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } => toplevel.destroy(),
      ext_foreign_toplevel_list_v1::Event::Finished => list.destroy(),
      _ => {}
    }
  }

  event_created_child!(State, ExtForeignToplevelListV1, [
    ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
  ]);
}

impl Dispatch<ExtForeignToplevelHandleV1, ()> for State {
  fn event(
    state: &mut Self,
    handle: &ExtForeignToplevelHandleV1,
    event: ext_foreign_toplevel_handle_v1::Event,
    _: &(),
    _: &Connection,
    _: &QueueHandle<Self>,
  ) {
    if let ext_foreign_toplevel_handle_v1::Event::Identifier { identifier } = event
      && let Some(entry) = state.handles.iter_mut().find(|(candidate, _)| candidate == handle)
    {
      entry.1 = Some(identifier);
    }
  }
}

impl Dispatch<ExtImageCopyCaptureSessionV1, ()> for State {
  fn event(
    state: &mut Self,
    _: &ExtImageCopyCaptureSessionV1,
    event: ext_image_copy_capture_session_v1::Event,
    _: &(),
    _: &Connection,
    _: &QueueHandle<Self>,
  ) {
    match event {
      ext_image_copy_capture_session_v1::Event::BufferSize { width, height } => {
        state.pending.get_or_insert_default().size = Some((width, height));
      }
      ext_image_copy_capture_session_v1::Event::ShmFormat {
        format: WEnum::Value(format),
      } => {
        state.pending.get_or_insert_default().shm_formats.push(format);
      }
      ext_image_copy_capture_session_v1::Event::Done => {
        // A batch replaces the previous constraints whole (wayvnc clears
        // them on the first event of a new batch).
        state.constraints = Some(state.pending.take().unwrap_or_default());
      }
      ext_image_copy_capture_session_v1::Event::Stopped => state.stopped = true,
      _ => {}
    }
  }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, ()> for State {
  fn event(
    state: &mut Self,
    _: &ExtImageCopyCaptureFrameV1,
    event: ext_image_copy_capture_frame_v1::Event,
    _: &(),
    _: &Connection,
    _: &QueueHandle<Self>,
  ) {
    match event {
      ext_image_copy_capture_frame_v1::Event::Ready => {
        state.outcome = Some(FrameOutcome::Ready {
          arrival_ns: host_monotonic_ns(),
          presented_ns: state.presented_ns.take(),
        });
      }
      ext_image_copy_capture_frame_v1::Event::Failed { reason } => state.outcome = Some(FrameOutcome::Failed(reason)),
      ext_image_copy_capture_frame_v1::Event::PresentationTime {
        tv_sec_hi,
        tv_sec_lo,
        tv_nsec,
      } => {
        let seconds = (u64::from(tv_sec_hi) << 32) | u64::from(tv_sec_lo);
        state.presented_ns =
          i64::try_from(seconds).ok().and_then(|seconds| seconds.checked_mul(1_000_000_000)).map(|ns| ns + i64::from(tv_nsec));
      }
      ext_image_copy_capture_frame_v1::Event::Transform { transform } => state.transform = Some(transform),
      // TODO(linux-toplevel-capture-damage): frame damage is not forwarded;
      // `StreamFrame` carries no damage region yet.
      _ => {}
    }
  }
}

#[cfg(test)]
#[path = "toplevel_capture_test.rs"]
mod tests;
