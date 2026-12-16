//! Resident capture streams: a platform source that pushes every new frame of
//! one capture target, stamped on the host monotonic clock.
//!
//! A driver only produces frames. The Runner that opened the stream owns it
//! (registry, leases, linger, fan-out to consumers); see "Capture Stream" in
//! `docs/TERMS_AND_CONCEPTS.md` and
//! `docs/ai/references/driver/2026-10-22-video-stream-first-capture-design.md`.
//! Every name here is provisional.

use std::sync::Arc;

use image::RgbaImage;

use crate::capture::{Capture, CaptureResolution};
use crate::geometry::{PixelSize, Position, Rect};
use crate::{DriverError, DriverResult};

/// Host monotonic time in nanoseconds, on the clock stream frames are stamped
/// with: `CLOCK_UPTIME_RAW` on macOS (the `mach_absolute_time` domain that
/// ScreenCaptureKit PTS uses), `CLOCK_MONOTONIC` on Linux and the
/// QueryPerformanceCounter on Windows (the domain of WGC
/// `SystemRelativeTime`, see [`qpc_to_ns`]).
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
    use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    static FREQUENCY: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    let frequency = *FREQUENCY.get_or_init(|| {
      let mut frequency = 0i64;
      // SAFETY: a valid out pointer; the call cannot fail on Windows XP and later.
      unsafe { QueryPerformanceFrequency(&mut frequency) };
      frequency
    });
    let mut counter = 0i64;
    // SAFETY: a valid out pointer; the call cannot fail on Windows XP and later.
    unsafe { QueryPerformanceCounter(&mut counter) };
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
/// into nanoseconds, without overflowing for counters far beyond a year of
/// uptime.
///
/// Windows reports frame times such as WGC `SystemRelativeTime` in 100 ns
/// units of the same counter (`counter * 10^7 / frequency`), so `hns * 100`
/// lands on the clock [`host_monotonic_ns`] reads, within 100 ns.
pub fn qpc_to_ns(counter: i64, frequency: i64) -> i64 {
  if frequency <= 0 {
    return 0;
  }
  (i128::from(counter) * 1_000_000_000 / i128::from(frequency)) as i64
}

/// What the OS frame time of a platform means.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SourceTimeKind {
  #[default]
  Unknown,
  /// The vblank the frame is meant for (WGC, macOS display streams). Can sit
  /// in the future at arrival.
  PresentTarget,
  /// When the compositor composed the frame (macOS window streams).
  Composite,
  /// When the capture was taken (wlroots screencopy `ready`).
  Capture,
}

/// Timestamps of one stream frame, all in host monotonic nanoseconds
/// ([`host_monotonic_ns`]).
///
/// Latency budgets and ordering use `arrival_time_ns`: the source time can be
/// in the future on some platforms.
///
/// TODO(capture-stream-repeated-frames): the design's `repeated` flag (an OS
/// re-sending unchanged content with a new time) is not carried. The macOS
/// backend delivers only frames ScreenCaptureKit marks complete and reports
/// unchanged intervals as [`FrameSink::unchanged`]; the Windows backend drops
/// a frame whose `SystemRelativeTime` it already delivered (WGC re-sends one
/// with the display off). Add the flag with the first backend that re-sends
/// unchanged content under a new time.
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

/// Pixels of one stream frame, still in the platform surface the OS handed
/// out (an `IOSurface` on macOS). CPU bytes are produced only on request.
pub trait FramePixels: Send + Sync {
  /// Copies the frame's content into CPU RGBA.
  fn to_rgba(&self) -> DriverResult<RgbaImage>;
  /// The platform type behind the frame, so the same platform's encoder can
  /// take the OS surface without a CPU copy.
  fn as_any(&self) -> &dyn std::any::Any;
}

/// One frame a capture stream delivered.
#[derive(Clone)]
pub struct StreamFrame {
  pub time: FrameTime,
  /// Pixel size of the frame content, which [`FramePixels::to_rgba`] returns.
  pub pixel_size: PixelSize,
  /// Logical screen bounds the content represents.
  pub bounds: Rect,
  pub scale_factor: f64,
  /// Image top-left in its owning space, as for [`Capture::origin`].
  pub origin: Option<Position>,
  pub backend: String,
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
      backend: self.backend.clone(),
      fallback_reason: None,
    })
  }
}

/// Why a stream is not delivering frames right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StreamInterruption {
  /// The target is minimized, hidden or off the active display path. Frames
  /// resume without reopening the stream.
  Suspended { reason: String },
  /// The OS stopped the stream (target closed, permission revoked). The
  /// stream must be reopened.
  Lost { reason: String },
  /// The console display is off (Windows power management). Frames may keep
  /// arriving, paced by the compositor instead of the monitor, so this is
  /// reported as state and not as "no new content" (design §1.4). It ends
  /// with [`FrameSink::resumed`].
  DisplayOff { reason: String },
}

/// Where a capture stream delivers. Called on a platform thread; an
/// implementation must return quickly and never block on consumers.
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
/// TODO(capture-stream-profile): the design sets the stream profile to the
/// largest size any consumer needs and rescales in place
/// (`updateConfiguration`). This slice opens one fixed resolution and pixel
/// format (BGRA) per stream; add sizes and NV12 with the encoder slice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct StreamConfig {
  pub resolution: CaptureResolution,
  /// Upper bound on delivered frames per second.
  pub max_fps: u32,
}

impl Default for StreamConfig {
  fn default() -> Self {
    Self {
      resolution: CaptureResolution::Native,
      max_fps: 60,
    }
  }
}

/// An open OS capture stream. Dropping it stops the stream.
pub trait CaptureStream: Send {
  /// Stops the OS stream and waits until it no longer calls the sink.
  fn stop(&mut self) -> DriverResult<()>;
}

#[cfg(test)]
#[path = "capture_stream_test.rs"]
mod tests;
