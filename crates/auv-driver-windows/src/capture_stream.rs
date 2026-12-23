//! Resident window capture streams behind `auv_driver_common::CaptureStream`, on
//! Windows.Graphics.Capture.
//!
//! The OS work happens in [`crate::wgc::FrameStream`]: it drains the frame pool on arrival, copies
//! the newest frame into a texture of its own pool, keeps it in a latest-frame-wins slot, follows
//! a resize in place where that keeps frames aligned, and wakes this module's stream thread. One
//! thread per stream owns everything a consumer sees:
//!
//! - it takes the newest frame from the slot, drops one whose `SystemRelativeTime` was already
//!   delivered ([`FrameClock`]), paces delivery to the stream's `max_fps` ([`FramePacer`]) and
//!   hands it to the sink. A slow sink or a burst of frames only ever sees the newest one;
//! - it derives the stream's state ([`condition`]): a minimized or cloaked window suspends it
//!   (frames are dropped until it comes back), a closed window or a failed session loses it, and
//!   the console display power state is reported as `DisplayOff`;
//! - it reopens the OS stream when a size change cannot be followed in place, behind the same
//!   `CaptureStream`, so consumers keep one strictly increasing frame sequence.
//!
//! Every `FrameSink` call comes from that one thread, so a sink never sees a frame and a state
//! change at the same time, and none after [`CaptureStream::stop`] returns. The WGC thread-pool
//! callback never calls the sink or queries the window per frame.
//!
//! See "Capture Stream" in `docs/TERMS_AND_CONCEPTS.md`.

// The stream policy below is platform-neutral so it is unit tested everywhere; off Windows only
// the tests use it.
#![cfg_attr(not(target_os = "windows"), allow(dead_code))]

#[cfg(target_os = "windows")]
pub(crate) use native::open_window_stream;

/// Counters of one stream, for diagnostics and measurements.
///
/// TODO(windows-stream-probe): only the live tests read them today. The WGC stream probe example
/// reads them with the stream probe slice; a Runner surface for them needs its own consumer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct StreamCounters {
  /// Frames handed to the sink.
  pub(crate) delivered: u64,
  /// Frames dropped because their `SystemRelativeTime` was already delivered.
  pub(crate) duplicates: u64,
  /// Frames dropped while the stream was suspended.
  pub(crate) suspended_drops: u64,
  /// Frame pools recreated in place after a size change.
  pub(crate) recreates: u64,
  /// OS streams reopened after a size change.
  pub(crate) reopens: u64,
}

/// Numbers delivered frames and recognizes a frame whose OS time was already delivered.
///
/// WGC can deliver one `SystemRelativeTime` twice (42-44 times per 20 s with the display off,
/// measured on the source branch `dev/neko/video-stream-faster`, T-172 §6), and frames arrive in
/// order, so a frame is new only when its time is later than the last delivered one. A frame
/// without a time is always new. The clock outlives a reopened OS stream, so sequences keep
/// increasing across it.
#[derive(Debug, Default)]
pub(crate) struct FrameClock {
  last_source_ns: Option<i64>,
  sequence: u64,
}

impl FrameClock {
  /// Whether a frame with OS time `source_ns` repeats or predates the last delivered one.
  pub(crate) fn is_repeat(&self, source_ns: Option<i64>) -> bool {
    matches!((source_ns, self.last_source_ns), (Some(source), Some(last)) if source <= last)
  }

  /// Records a delivered frame and returns its sequence number, starting at 1.
  pub(crate) fn deliver(&mut self, source_ns: Option<i64>) -> u64 {
    if source_ns.is_some() {
      self.last_source_ns = source_ns;
    }
    self.sequence += 1;
    self.sequence
  }
}

/// Paces delivery to at most `max_fps` frames per second over time, without losing the last
/// frame of a burst.
///
/// WGC is asked for updates at up to twice the frame rate
/// (`crate::wgc::stream_policy::min_update_interval_hns`), so pacing is the stream's job. A frame
/// that comes too early is not dropped but held: the stream delivers whatever is newest once the
/// pacer allows it. WGC sends a frame only when the content changes, so dropping the early frame
/// of a burst would leave the window's final state undelivered.
///
/// A frame may go out up to a quarter interval early, so compositor jitter around the frame
/// interval does not halve the rate; the due time still advances by whole intervals, so the
/// long-run rate stays at or below `max_fps`.
#[derive(Debug)]
pub(crate) struct FramePacer {
  interval_ns: i64,
  next_due_ns: Option<i64>,
}

impl FramePacer {
  /// A pacer for `max_fps` (0 counts as 1, as for the update interval).
  pub(crate) fn new(max_fps: u32) -> Self {
    Self {
      interval_ns: 1_000_000_000 / i64::from(max_fps.max(1)),
      next_due_ns: None,
    }
  }

  /// How long a frame must wait at `now_ns` before it may be delivered; `None` when it may go
  /// now.
  pub(crate) fn wait_ns(&self, now_ns: i64) -> Option<i64> {
    let ready = self.next_due_ns? - self.interval_ns / 4;
    (now_ns < ready).then(|| ready - now_ns)
  }

  /// Records a delivery at `now_ns`. A delivery more than an interval behind its due time starts
  /// a new schedule, so a quiet period does not bank deliveries for a later burst.
  pub(crate) fn delivered(&mut self, now_ns: i64) {
    let base = match self.next_due_ns {
      Some(due) if now_ns - due < self.interval_ns => due,
      _ => now_ns,
    };
    self.next_due_ns = Some(base + self.interval_ns);
  }
}

/// Console display power, from `GUID_CONSOLE_DISPLAY_STATE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DisplayPower {
  Unknown,
  On,
  Off,
  /// Dimmed by the power plan before turning off; still showing content.
  Dimmed,
}

impl DisplayPower {
  /// Maps the setting's DWORD: 0 off, 1 on, 2 dimmed.
  pub(crate) fn from_console_display_state(value: u32) -> Self {
    match value {
      0 => Self::Off,
      1 => Self::On,
      2 => Self::Dimmed,
      _ => Self::Unknown,
    }
  }
}

/// The state a stream reports, from the window and the display.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Condition {
  Live,
  Suspended(&'static str),
  DisplayOff,
  Lost(String),
}

/// What the stream thread saw on one look at the window.
#[derive(Clone, Debug, Default)]
pub(crate) struct Sighting {
  pub(crate) exists: bool,
  pub(crate) minimized: bool,
  pub(crate) cloaked: bool,
  /// WGC raised `GraphicsCaptureItem.Closed`.
  pub(crate) item_closed: bool,
  pub(crate) failure: Option<String>,
  pub(crate) display_off: bool,
}

/// Derives the stream state. Loss wins over a suspension, and a suspension over the display:
/// a minimized window sends nothing whether the display is on or not.
pub(crate) fn condition(sighting: &Sighting) -> Condition {
  if !sighting.exists || sighting.item_closed {
    return Condition::Lost("the window was closed".to_string());
  }
  if let Some(failure) = &sighting.failure {
    return Condition::Lost(format!("the capture session failed: {failure}"));
  }
  if sighting.minimized {
    return Condition::Suspended("the window is minimized");
  }
  if sighting.cloaked {
    return Condition::Suspended("the window is cloaked (another virtual desktop or hidden by DWM)");
  }
  if sighting.display_off {
    return Condition::DisplayOff;
  }
  Condition::Live
}

#[cfg(target_os = "windows")]
mod native {
  use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
  use std::sync::{Arc, Mutex, OnceLock};
  use std::thread::JoinHandle;
  use std::time::{Duration, Instant};

  use auv_driver_common::error::{DriverError, DriverResult};
  use auv_driver_common::geometry::{PixelSize, Position, Rect, WindowPoint};
  use auv_driver_common::window::{Window, WindowRef};
  use auv_driver_common::{
    CaptureResolution, CaptureStream, FrameSink, FrameTime, SourceTimeKind, StreamConfig, StreamFrame, StreamInterruption, host_monotonic_ns,
  };
  use windows::Win32::Foundation::{HANDLE, HWND};
  use windows::Win32::System::Power::{DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS, POWERBROADCAST_SETTING, PowerSettingRegisterNotification};
  use windows::Win32::System::SystemServices::GUID_CONSOLE_DISPLAY_STATE;
  use windows::Win32::UI::WindowsAndMessaging::{DEVICE_NOTIFY_CALLBACK, PBT_POWERSETTINGCHANGE};

  use super::{Condition, DisplayPower, FrameClock, FramePacer, Sighting, StreamCounters, condition};
  use crate::error::backend;
  use crate::wgc::{FrameStream, NewestFrame, StreamError, Wake, is_device_lost_error_msg, reset_d3d_context_if_lost};
  use crate::window::{frame_of, probe_window, window_handle};

  const STREAM_BACKEND: &str = "wgc.windows.stream";
  /// How often the stream thread looks at the window when nothing woke it.
  const TICK: Duration = Duration::from_millis(100);
  /// Reopen attempts in a row before a stream that keeps failing to reopen is lost.
  const REOPEN_ATTEMPTS: u32 = 5;
  /// How long a recreated pool may wait for a frame at its new size before the session reopens
  /// (see `FrameStream::unanswered_recreate`). NOTICE: a moving or animating window answers within
  /// a frame or two; a still one never does, so the wait only bounds how long a still window's
  /// stream shows its old size.
  const RECREATE_GRACE: Duration = Duration::from_millis(250);

  /// The last `GUID_CONSOLE_DISPLAY_STATE` value, or `u32::MAX` before the first callback.
  static DISPLAY_STATE: AtomicU32 = AtomicU32::new(u32::MAX);
  static DISPLAY_POWER_REGISTERED: OnceLock<Result<(), String>> = OnceLock::new();

  fn display_power() -> DisplayPower {
    DisplayPower::from_console_display_state(DISPLAY_STATE.load(Ordering::Acquire))
  }

  unsafe extern "system" fn on_power_setting(_: *const core::ffi::c_void, kind: u32, setting: *const core::ffi::c_void) -> u32 {
    if kind != PBT_POWERSETTINGCHANGE || setting.is_null() {
      return 0;
    }
    // SAFETY: for PBT_POWERSETTINGCHANGE the system passes a POWERBROADCAST_SETTING whose `Data`
    // holds `DataLength` bytes; GUID_CONSOLE_DISPLAY_STATE carries one DWORD.
    let setting = unsafe { &*(setting as *const POWERBROADCAST_SETTING) };
    if setting.PowerSetting != GUID_CONSOLE_DISPLAY_STATE || setting.DataLength < 4 {
      return 0;
    }
    // SAFETY: `DataLength` was checked to hold the DWORD; `Data` need not be aligned for it.
    let value = unsafe { std::ptr::read_unaligned(setting.Data.as_ptr() as *const u32) };
    DISPLAY_STATE.store(value, Ordering::Release);
    0
  }

  /// Subscribes the process to console display power changes, once. The system calls back with
  /// the current state right after registering.
  ///
  /// NOTICE: the registration and its parameters are never released: one process-wide
  /// subscription serves every stream, and unregistering while a callback may run would need its
  /// own synchronization for no gain.
  fn watch_display_power() -> Result<(), String> {
    DISPLAY_POWER_REGISTERED
      .get_or_init(|| {
        let parameters: &'static mut DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS = Box::leak(Box::new(DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS {
          Callback: Some(on_power_setting),
          Context: std::ptr::null_mut(),
        }));
        let mut registration = std::ptr::null_mut();
        // SAFETY: the parameters live for the rest of the process; the out pointer is valid.
        let status = unsafe {
          PowerSettingRegisterNotification(
            &GUID_CONSOLE_DISPLAY_STATE,
            DEVICE_NOTIFY_CALLBACK,
            HANDLE(parameters as *mut DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS as *mut core::ffi::c_void),
            &mut registration,
          )
        };
        if status.is_err() {
          return Err(format!("PowerSettingRegisterNotification failed: {status:?}"));
        }
        Ok(())
      })
      .clone()
  }

  /// What the stream handle and its thread share.
  struct Control {
    stopping: AtomicBool,
    wake: Arc<Wake>,
    counters: Mutex<StreamCounters>,
    /// A session failure a test asked for; the stream thread applies it to its OS stream on its
    /// next look.
    #[cfg(test)]
    fault: Mutex<Option<String>>,
  }

  impl Control {
    fn count(&self, update: impl FnOnce(&mut StreamCounters)) {
      update(&mut self.counters.lock().unwrap_or_else(|poisoned| poisoned.into_inner()));
    }
  }

  /// A resident WGC stream of one window. Dropping it stops the stream.
  pub(crate) struct WindowCaptureStream {
    control: Arc<Control>,
    thread: Option<JoinHandle<()>>,
  }

  /// Opens a stream of `window` that pushes every new frame into `sink`. The first OS stream is
  /// opened before this returns, so a window WGC cannot capture fails here.
  pub(crate) fn open_window_stream(window: &Window, config: StreamConfig, sink: Arc<dyn FrameSink>) -> DriverResult<WindowCaptureStream> {
    // TODO(capture-stream-windows-scale): WGC delivers native pixels. A logical-size stream needs
    // a GPU scale. The stream encoder's D3D11 video processor (`crate::wgc::video_encoder`)
    // already scales on its NV12 blit; a BGRA scale for frames needs a Runner consumer first.
    // Until then a logical capture stays one-shot.
    if config.resolution == CaptureResolution::Logical {
      return Err(DriverError::unsupported("logical-resolution capture streams on Windows"));
    }
    let hwnd = window_handle(window)?;
    // NOTICE: without the subscription the stream still runs; it just never reports
    // `DisplayOff`. Registration only fails when powrprof refuses a callback subscription.
    let _ = watch_display_power();
    let control = Arc::new(Control {
      stopping: AtomicBool::new(false),
      wake: Arc::new(Wake::default()),
      counters: Mutex::new(StreamCounters::default()),
      #[cfg(test)]
      fault: Mutex::new(None),
    });
    let stream = FrameStream::open_resident(hwnd, config.max_fps.get(), Arc::clone(&control.wake))?;
    let host = Host {
      hwnd: hwnd.0 as isize,
      reference: window.reference.clone(),
      bounds: window.frame,
      max_fps: config.max_fps.get(),
      sink,
      control: Arc::clone(&control),
      stream: Some(stream),
      seen: 0,
      recreates_before: 0,
      clock: FrameClock::default(),
      pacer: FramePacer::new(config.max_fps.get()),
      reported: Condition::Live,
      reopen_failures: 0,
    };
    let thread = std::thread::Builder::new()
      .name("auv-wgc-stream".to_string())
      .spawn(move || host.run())
      .map_err(|error| backend(format!("failed to start the capture stream thread: {error}")))?;
    Ok(WindowCaptureStream {
      control,
      thread: Some(thread),
    })
  }

  /// The stream thread's state. It owns the OS stream, so nothing else can replace it.
  struct Host {
    hwnd: isize,
    reference: WindowRef,
    /// The window's frame as last read, reported when a new read fails.
    bounds: Rect,
    max_fps: u32,
    sink: Arc<dyn FrameSink>,
    control: Arc<Control>,
    stream: Option<FrameStream>,
    /// The current OS stream's last frame number that was delivered or dropped.
    seen: u64,
    /// Recreates of OS streams that were replaced.
    recreates_before: u64,
    clock: FrameClock,
    pacer: FramePacer,
    reported: Condition,
    reopen_failures: u32,
  }

  impl Host {
    fn run(mut self) {
      let mut next_look = Instant::now() + TICK;
      loop {
        if self.control.stopping.load(Ordering::Acquire) {
          return;
        }
        // Look at the window every tick, and at once when the OS stream ended or failed.
        let ended = self.stream.as_ref().is_none_or(|stream| stream.state().is_err());
        if ended || Instant::now() >= next_look {
          if !self.look() {
            return;
          }
          next_look = Instant::now() + TICK;
        }
        let hold = self.deliver();
        let until_look = next_look.saturating_duration_since(Instant::now());
        self.control.wake.wait(hold.map_or(until_look, |hold| hold.min(until_look)));
      }
    }

    /// Hands the newest frame to the sink if there is one and the pacer allows it. Returns how
    /// long the newest frame must still be held.
    fn deliver(&mut self) -> Option<Duration> {
      let newest = self.stream.as_ref()?.newest_after(self.seen)?;
      if matches!(self.reported, Condition::Suspended(_)) {
        self.seen = newest.number;
        self.control.count(|counters| counters.suspended_drops += 1);
        return None;
      }
      if self.clock.is_repeat(newest.source_time_ns) {
        self.seen = newest.number;
        self.control.count(|counters| counters.duplicates += 1);
        return None;
      }
      let now = host_monotonic_ns();
      if let Some(wait) = self.pacer.wait_ns(now) {
        return Some(Duration::from_nanos(wait.max(0) as u64));
      }
      self.pacer.delivered(now);
      self.seen = newest.number;
      let frame = self.frame(newest);
      self.sink.frame(frame);
      self.control.count(|counters| counters.delivered += 1);
      None
    }

    fn frame(&mut self, newest: NewestFrame) -> StreamFrame {
      let NewestFrame {
        pixel_size: (width, height),
        source_time_ns,
        arrival_time_ns,
        pixels,
        ..
      } = newest;
      // The window's frame now, so a moved or resized window reports where its pixels are.
      if let Some(bounds) = frame_of(self.hwnd) {
        self.bounds = bounds;
      }
      let scale_factor = if self.bounds.size.width > 0.0 {
        f64::from(width) / self.bounds.size.width
      } else {
        1.0
      };
      StreamFrame {
        time: FrameTime {
          source_time_ns,
          // WGC `SystemRelativeTime` is the vblank the frame targets.
          source_kind: if source_time_ns.is_some() {
            SourceTimeKind::PresentTarget
          } else {
            SourceTimeKind::Unknown
          },
          arrival_time_ns,
          source_sequence: self.clock.deliver(source_time_ns),
        },
        pixel_size: PixelSize::new(width, height),
        bounds: self.bounds,
        scale_factor,
        origin: Some(Position::in_window(&self.reference, WindowPoint::new(0.0, 0.0))),
        backend: STREAM_BACKEND.to_string(),
        pixels,
      }
    }

    /// Looks at the window and the OS stream, reopens the stream when a resize needs it and
    /// reports a changed state. Returns `false` once the stream is lost.
    fn look(&mut self) -> bool {
      #[cfg(test)]
      if let Some(message) = self.control.fault.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take()
        && let Some(stream) = &self.stream
      {
        stream.inject_failure(message);
      }
      let probe = probe_window(self.hwnd);
      let mut sighting = Sighting {
        exists: probe.exists,
        minimized: probe.minimized,
        cloaked: probe.cloaked,
        display_off: display_power() == DisplayPower::Off,
        ..Sighting::default()
      };
      let mut needs_reopen = self.stream.is_none();
      let mut device_lost = false;
      match self.stream.as_ref().map(FrameStream::state) {
        Some(Err(StreamError::Closed)) => sighting.item_closed = true,
        // NOTICE(wgc-stream-device-loss): after a GPU reset (TDR) the cached D3D11 device is
        // dead, and reopening on it fails the same way every time. The reopen below resets it
        // first, so it creates a new device; other failures still lose the stream.
        Some(Err(StreamError::Failed(message))) if is_device_lost_error_msg(&message) => {
          device_lost = true;
          needs_reopen = true;
        }
        Some(Err(StreamError::Failed(message))) => sighting.failure = Some(message),
        Some(Err(StreamError::Resized)) => needs_reopen = true,
        Some(Err(StreamError::NoFrame) | Ok(())) | None => {}
      }
      if let Some(recreated_at) = self.stream.as_ref().and_then(FrameStream::unanswered_recreate)
        && recreated_at.elapsed() >= RECREATE_GRACE
      {
        needs_reopen = true;
      }
      let condition = condition(&sighting);
      // A minimized window has no size to reopen at; wait until it comes back. Its failed stream
      // stays in place and fails every look until then, so the device is reset here, right
      // before a reopen, and never while the stream waits.
      if needs_reopen && matches!(condition, Condition::Live | Condition::DisplayOff) {
        // The message alone does not prove the shared device is lost: another stream or capture
        // may already have replaced it, and that fresh device must survive.
        if device_lost {
          reset_d3d_context_if_lost();
        }
        match self.reopen() {
          Ok(()) => self.reopen_failures = 0,
          Err(message) => {
            if is_device_lost_error_msg(&message) {
              reset_d3d_context_if_lost();
            }
            self.reopen_failures += 1;
            if self.reopen_failures >= REOPEN_ATTEMPTS {
              self.report(Condition::Lost(format!("the stream could not be reopened after a resize: {message}")));
              return false;
            }
          }
        }
      }
      let recreates = self.recreates_before + self.stream.as_ref().map_or(0, FrameStream::recreates);
      self.control.count(|counters| counters.recreates = recreates);
      let lost = matches!(condition, Condition::Lost(_));
      self.report(condition);
      !lost
    }

    fn report(&mut self, condition: Condition) {
      if self.reported == condition {
        return;
      }
      match &condition {
        Condition::Live => self.sink.resumed(),
        Condition::Suspended(reason) => self.sink.interrupted(StreamInterruption::Suspended {
          reason: (*reason).to_string(),
        }),
        Condition::DisplayOff => self.sink.interrupted(StreamInterruption::DisplayOff {
          reason: "the console display is off".to_string(),
        }),
        Condition::Lost(reason) => self.sink.interrupted(StreamInterruption::Lost {
          reason: reason.clone(),
        }),
      }
      self.reported = condition;
    }

    /// Replaces the OS stream with a new one on the same window. The frame clock and the pacer
    /// carry over, so the delivered sequence continues.
    fn reopen(&mut self) -> Result<(), String> {
      if let Some(old) = self.stream.take() {
        self.recreates_before += old.recreates();
      }
      let hwnd = HWND(self.hwnd as *mut core::ffi::c_void);
      let stream = FrameStream::open_resident(hwnd, self.max_fps, Arc::clone(&self.control.wake)).map_err(|error| error.to_string())?;
      self.stream = Some(stream);
      // A new OS stream numbers its frames from 1 again.
      self.seen = 0;
      self.control.count(|counters| counters.reopens += 1);
      Ok(())
    }
  }

  impl WindowCaptureStream {
    /// The stream's counters so far.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn counters(&self) -> StreamCounters {
      *self.control.counters.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Fails the current OS stream with `message` on the stream thread's next look.
    #[cfg(test)]
    pub(crate) fn fail_session(&self, message: &str) {
      *self.control.fault.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(message.to_string());
      self.control.wake.notify();
    }
  }

  impl CaptureStream for WindowCaptureStream {
    fn stop(&mut self) -> DriverResult<()> {
      self.control.stopping.store(true, Ordering::Release);
      self.control.wake.notify();
      if let Some(thread) = self.thread.take() {
        // A sink that stops its stream from inside a callback breaks the `FrameSink` contract;
        // joining here would deadlock, so the thread is left to exit on its own.
        if thread.thread().id() != std::thread::current().id() {
          let _ = thread.join();
        }
      }
      Ok(())
    }
  }

  impl Drop for WindowCaptureStream {
    fn drop(&mut self) {
      let _ = self.stop();
    }
  }
}

#[cfg(test)]
#[path = "capture_stream_test.rs"]
mod tests;
