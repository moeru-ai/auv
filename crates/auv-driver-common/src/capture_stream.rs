//! Resident capture streams: a platform source that pushes every new frame of
//! one capture target, stamped on the host monotonic clock.
//!
//! A driver only produces frames. The Runner that opened a stream owns it
//! (registry, leases, linger, fan-out to consumers); see "Capture Stream" in
//! `docs/TERMS_AND_CONCEPTS.md`. Every name here is provisional.

use std::num::NonZeroU32;
use std::sync::Arc;

use image::RgbaImage;

use crate::capture::{Capture, CaptureResolution};
use crate::display::Display;
use crate::geometry::{PixelSize, Position, Rect};
use crate::window::Window;
use crate::{DriverError, DriverResult};

/// Host monotonic time in nanoseconds: the clock every stream frame is
/// stamped with.
///
/// - macOS: `CLOCK_UPTIME_RAW`, the `mach_absolute_time` domain of
///   ScreenCaptureKit presentation times.
/// - Linux: `CLOCK_MONOTONIC`, the domain of PipeWire `spa_meta_header.pts`.
/// - Windows: QueryPerformanceCounter. WGC `SystemRelativeTime` counts the
///   same counter in 100 ns units, so `hns * 100` lands on this clock within
///   100 ns.
pub fn host_monotonic_ns() -> i64 {
  #[cfg(unix)]
  let now = {
    #[cfg(target_os = "macos")]
    let clock = libc::CLOCK_UPTIME_RAW;
    #[cfg(not(target_os = "macos"))]
    let clock = libc::CLOCK_MONOTONIC;
    let mut now = libc::timespec {
      tv_sec: 0,
      tv_nsec: 0,
    };
    // SAFETY: `now` is a valid out pointer for the duration of the call.
    unsafe { libc::clock_gettime(clock, &mut now) };
    // `timespec` field widths differ between targets.
    #[allow(clippy::unnecessary_cast)]
    let ns = now.tv_sec as i64 * 1_000_000_000 + now.tv_nsec as i64;
    ns
  };
  #[cfg(windows)]
  let now = {
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    static FREQUENCY: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    let frequency = *FREQUENCY.get_or_init(|| {
      let mut frequency = 0i64;
      // SAFETY: a valid out pointer. The call cannot fail on Windows XP and
      // later; a zero frequency makes `qpc_to_ns` return 0.
      let _ = unsafe { QueryPerformanceFrequency(&mut frequency) };
      frequency
    });
    let mut counter = 0i64;
    // SAFETY: a valid out pointer; the call cannot fail on Windows XP and later.
    let _ = unsafe { QueryPerformanceCounter(&mut counter) };
    qpc_to_ns(counter, frequency)
  };
  #[cfg(not(any(unix, windows)))]
  let now = {
    static EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    EPOCH.get_or_init(std::time::Instant::now).elapsed().as_nanos() as i64
  };
  now
}

/// Converts a QueryPerformanceCounter reading at `frequency` ticks per second
/// into nanoseconds without overflowing for counters far beyond a year of
/// uptime.
#[cfg_attr(not(windows), allow(dead_code))]
fn qpc_to_ns(counter: i64, frequency: i64) -> i64 {
  if frequency <= 0 {
    return 0;
  }
  (i128::from(counter) * 1_000_000_000 / i128::from(frequency)) as i64
}

/// What the OS frame time of a platform means.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum SourceTimeKind {
  #[default]
  Unknown,
  /// The vblank the frame is meant for (WGC, macOS display streams). Can be
  /// in the future at arrival.
  PresentTarget,
  /// When the compositor composed the frame (macOS window streams).
  Composite,
  /// When the capture was taken (PipeWire buffer pts, wlroots screencopy
  /// `ready`).
  Capture,
}

/// Timestamps of one stream frame, all in host monotonic nanoseconds
/// ([`host_monotonic_ns`]).
///
/// Latency budgets and ordering use `arrival_time_ns`, because the source
/// time can be in the future on some platforms.
///
/// TODO(capture-stream-repeated-frames): a `repeated` flag (an OS re-sending
/// unchanged content under a new time) is not carried. Backends either report
/// unchanged intervals through [`FrameSink::unchanged`] or drop a frame whose
/// source time they already delivered. Add the flag with the first backend
/// that has to forward such frames.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameTime {
  /// The OS frame time converted to host monotonic ns, when the OS gives one.
  pub source_time_ns: Option<i64>,
  pub source_kind: SourceTimeKind,
  /// Host monotonic ns at the top of the native frame callback.
  pub arrival_time_ns: i64,
  /// Stream-local, strictly increasing over delivered frames.
  pub source_sequence: u64,
}

/// Pixels of one stream frame, still in the surface the OS handed out (an
/// `IOSurface`, a D3D11 texture, a PipeWire buffer copy). CPU bytes are
/// produced only on request.
pub trait FramePixels: Send + Sync {
  /// Copies the frame's content into CPU RGBA.
  fn to_rgba(&self) -> DriverResult<RgbaImage>;

  /// The platform type behind the frame, so the same platform's encoder can
  /// take the OS surface without a CPU copy. Consumers outside the producing
  /// driver must not depend on the concrete type.
  fn as_any(&self) -> &dyn std::any::Any;
}

/// One frame a capture stream delivered. Cloning is cheap: the pixels are
/// shared, and the OS surface is released when the last clone drops.
#[derive(Clone)]
pub struct StreamFrame {
  pub time: FrameTime,
  /// Pixel size of the frame content, as [`FramePixels::to_rgba`] returns it.
  pub pixel_size: PixelSize,
  /// Logical screen bounds the content represents.
  pub bounds: Rect,
  pub scale_factor: f64,
  /// Image top-left in its owning space, as for [`Capture::origin`].
  pub origin: Option<Position>,
  /// Fixed per backend, so a static name: a stream frame is delivered up to
  /// 60 times a second, and an owned name would allocate on every one.
  pub backend: &'static str,
  pub pixels: Arc<dyn FramePixels>,
}

impl std::fmt::Debug for StreamFrame {
  fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    formatter
      .debug_struct("StreamFrame")
      .field("time", &self.time)
      .field("pixel_size", &self.pixel_size)
      .field("bounds", &self.bounds)
      .field("scale_factor", &self.scale_factor)
      .field("backend", &self.backend)
      .finish_non_exhaustive()
  }
}

impl StreamFrame {
  /// The frame as an ordinary capture, with CPU pixels.
  pub fn to_capture(&self) -> DriverResult<Capture> {
    let image = self.pixels.to_rgba()?;
    if image.width() != self.pixel_size.width || image.height() != self.pixel_size.height {
      return Err(DriverError::Backend {
        message: format!(
          "stream frame pixels are {}x{}, expected {}x{}",
          image.width(),
          image.height(),
          self.pixel_size.width,
          self.pixel_size.height
        ),
      });
    }
    Ok(Capture {
      origin: self.origin.clone(),
      image,
      bounds: self.bounds,
      scale_factor: self.scale_factor,
      backend: self.backend.to_string(),
      fallback_reason: None,
    })
  }
}

/// Why a stream is not delivering frames right now.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum StreamInterruption {
  /// The target is minimized, hidden or off the active display path. Frames
  /// resume without reopening the stream.
  Suspended { reason: String },
  /// The OS stopped the stream (target closed, permission revoked). The
  /// stream must be reopened.
  Lost { reason: String },
  /// The console display is off (Windows power management). Frames may keep
  /// arriving, paced by the compositor instead of the monitor, so this is
  /// state and not "no new content". It ends with [`FrameSink::resumed`].
  DisplayOff { reason: String },
}

/// Where a capture stream delivers.
///
/// Called on a platform thread. An implementation must return quickly, must
/// not block on consumers, and must not call back into the stream (for
/// example drop or stop it) from inside a callback.
pub trait FrameSink: Send + Sync {
  fn frame(&self, frame: StreamFrame);

  /// The OS reported that the content did not change since the last frame
  /// (ScreenCaptureKit `idle`), at `arrival_time_ns`. The newest frame is
  /// still current.
  fn unchanged(&self, arrival_time_ns: i64);

  fn interrupted(&self, interruption: StreamInterruption);

  /// A [`StreamInterruption::Suspended`] or [`StreamInterruption::DisplayOff`]
  /// ended without a new frame to show it, for example a restored window
  /// whose content did not change. A new frame ends a suspension too.
  fn resumed(&self);
}

/// What a consumer asks the OS stream to deliver.
///
/// Construct with [`StreamConfig::default`] and set fields; new fields get
/// defaults that keep existing callers' behavior.
///
/// TODO(capture-stream-profile): one fixed resolution and BGRA pixel format
/// per stream. Rescaling a live stream (`updateConfiguration`, WGC
/// `Recreate`) and NV12 for encoders arrive with the encoder slice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct StreamConfig {
  pub resolution: CaptureResolution,
  /// Upper bound on delivered frames per second. Zero is not a frame rate,
  /// so the type rejects it instead of each backend clamping it.
  pub max_fps: NonZeroU32,
}

impl Default for StreamConfig {
  fn default() -> Self {
    Self {
      resolution: CaptureResolution::Native,
      max_fps: NonZeroU32::new(60).expect("60 is not zero"),
    }
  }
}

/// An open OS capture stream. Dropping it stops the stream.
pub trait CaptureStream: Send {
  /// Stops the OS stream and waits until it no longer calls the sink.
  fn stop(&mut self) -> DriverResult<()>;
}

/// A driver session that can open resident capture streams.
///
/// Every method defaults to [`DriverError::Unsupported`], so a platform
/// implements only the targets it can stream.
pub trait CaptureStreamCapability {
  /// Opens a stream of one window's content.
  fn open_window_stream(&self, window: &Window, config: StreamConfig, sink: Arc<dyn FrameSink>) -> DriverResult<Box<dyn CaptureStream>> {
    let _ = (window, config, sink);
    Err(DriverError::unsupported("window capture stream"))
  }

  /// Opens a stream of one display's content.
  fn open_display_stream(&self, display: &Display, config: StreamConfig, sink: Arc<dyn FrameSink>) -> DriverResult<Box<dyn CaptureStream>> {
    let _ = (display, config, sink);
    Err(DriverError::unsupported("display capture stream"))
  }
}

#[cfg(test)]
#[path = "capture_stream_test.rs"]
mod tests;
