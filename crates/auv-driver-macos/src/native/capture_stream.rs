//! ScreenCaptureKit window and display streams behind
//! `auv_driver_common::CaptureStream`.
//!
//! Swift owns the `SCStream` and calls back into Rust from its sample queue
//! with frame metadata and a handle to the retained `CVPixelBuffer`
//! (`native_capture_stream_*` in `binding.rs`). This module routes those
//! callbacks to the stream's `FrameSink` and turns handles into
//! `FramePixels` that release the buffer when dropped.
//!
//! Opening is two steps: [`prepare_stream`] resolves the [`StreamSource`] and
//! builds the native stream without delivering anything, and
//! [`PreparedStream::start`] registers the sink before activating it. Window
//! and display streams share everything after the content filter.
//!
//! The VideoToolbox encoder (`native::video_encoder`) takes the retained
//! `CVPixelBuffer` by handle ([`retained_handle`]), without a CPU copy.

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};

use auv_driver_common::geometry::{PixelSize, Position, Rect};
use auv_driver_common::{
  CaptureStream, DriverError, DriverResult, FramePixels, FrameSink, FrameTime, SourceTimeKind, StreamFrame, StreamInterruption,
};
use image::RgbaImage;

use super::binding::ffi;
use super::types::AuvResult;

/// `SCStreamConfiguration.queueDepth` of every stream.
///
/// NOTICE(capture-stream-queue-depth): WindowServer renders only into pool
/// surfaces nobody holds, and every `StreamFrame` clone alive pins one (Sunshine
/// `src/platform/macos/sc_capture.mm`: "WindowServer only delivers while it has
/// a free surface"). The planned holders are the Runner's newest-frame slot, a
/// capture copying out of it, one in-flight encoder frame and one recognition
/// borrow: four. Six leaves two surfaces for SCK to render ahead into; OBS and
/// Sunshine use eight with fewer holders. Raise it with a new holder.
///
/// NOTICE(capture-stream-display-pool): a display stream at native
/// resolution holds the same six surfaces at the display's pixel size, for
/// example 6 x 81 MB of BGRA for a 6016x3384 display. Lower it per source only
/// with a measured memory need.
const STREAM_QUEUE_DEPTH: u32 = 6;

/// What a stream captures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StreamSource {
  /// A `CGWindowID`, through a desktop-independent window filter.
  Window(u32),
  /// A `CGDirectDisplayID`, through a display filter that excludes no
  /// windows.
  Display(u32),
}

impl StreamSource {
  /// What the source time of this source's frames means. Window frames carry
  /// the composition time of the window; display frames carry the vblank they
  /// are meant for.
  fn source_kind(self) -> SourceTimeKind {
    match self {
      Self::Window(_) => SourceTimeKind::Composite,
      Self::Display(_) => SourceTimeKind::PresentTarget,
    }
  }
}

/// What a frame callback needs besides the native metadata.
struct StreamContext {
  sink: Arc<dyn FrameSink>,
  /// Target frame in global points when the stream opened.
  opened_frame: Rect,
  /// Output pixels per target point at open: the backing scale, or 1 for
  /// logical streams.
  opened_scale: f64,
  /// Backing pixels per target point at open, also for logical streams. SCK
  /// reports `content_scale` against it.
  backing_scale: f64,
  origin: Option<Position>,
  source_kind: SourceTimeKind,
  /// Whether the sink was last told [`StreamInterruption::Suspended`]. SCK
  /// has no "resumed" status: a suspension ends with a complete frame, which
  /// ends it for the sink too, or with `idle` when the content did not
  /// change, which must send [`FrameSink::resumed`] first.
  suspended: AtomicBool,
}

static STREAMS: LazyLock<Mutex<HashMap<u64, Arc<StreamContext>>>> = LazyLock::new(Default::default);
static NEXT_STREAM_ID: AtomicU64 = AtomicU64::new(1);

fn streams() -> MutexGuard<'static, HashMap<u64, Arc<StreamContext>>> {
  // The map stays consistent across a panic: every critical section is one
  // insert, get or remove.
  STREAMS.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A native stream that is resolved and configured but not delivering yet.
/// Dropping it releases the native stream.
pub(crate) struct PreparedStream {
  stream: NativeCaptureStream,
  source: StreamSource,
  pixel_size: PixelSize,
  /// Target frame in global points, as ScreenCaptureKit saw it at open.
  frame: Rect,
  /// `SCShareableContentInfo.pointPixelScale` of the target at open.
  backing_scale: f64,
}

/// Resolves `source` and builds its ScreenCaptureKit stream.
pub(crate) fn prepare_stream(source: StreamSource, logical: bool, max_fps: u32) -> AuvResult<PreparedStream> {
  let stream_id = NEXT_STREAM_ID.fetch_add(1, Ordering::Relaxed);
  let (target, target_id) = match source {
    StreamSource::Window(window_id) => (ffi::NativeStreamTarget::Window, i64::from(window_id)),
    StreamSource::Display(display_id) => (ffi::NativeStreamTarget::Display, i64::from(display_id)),
  };
  let response = ffi::prepare_capture_stream(ffi::NativeStreamOpenRequest {
    stream_id,
    target,
    target_id,
    logical,
    max_fps: max_fps.max(1),
    queue_depth: STREAM_QUEUE_DEPTH,
  });
  if response.error_message.is_some() {
    return super::error::native_result("prepare_capture_stream", None, response.error_message, response.recovery_hint);
  }
  // Own cleanup before validating, so invalid geometry still stops the
  // native stream.
  let stream = NativeCaptureStream {
    id: Some(stream_id),
  };
  let pixel_size = PixelSize::new(
    u32::try_from(response.pixel_width).map_err(|error| format!("invalid stream width: {error}"))?,
    u32::try_from(response.pixel_height).map_err(|error| format!("invalid stream height: {error}"))?,
  );
  Ok(PreparedStream {
    stream,
    source,
    pixel_size,
    frame: Rect::new(response.frame_x, response.frame_y, response.frame_width, response.frame_height),
    backing_scale: response.point_pixel_scale,
  })
}

impl PreparedStream {
  /// Registers `sink` and activates the stream. Frames carry `origin` as
  /// their image origin.
  pub(crate) fn start(self, sink: Arc<dyn FrameSink>, origin: Option<Position>) -> AuvResult<NativeCaptureStream> {
    let opened_scale = if self.frame.size.width > 0.0 {
      f64::from(self.pixel_size.width) / self.frame.size.width
    } else {
      1.0
    };
    start_stream(
      self.stream,
      StreamContext {
        sink,
        opened_frame: self.frame,
        opened_scale,
        backing_scale: if self.backing_scale.is_finite() && self.backing_scale > 0.0 {
          self.backing_scale
        } else {
          opened_scale
        },
        origin,
        source_kind: self.source.source_kind(),
        suspended: AtomicBool::new(false),
      },
      ffi::start_capture_stream,
    )
  }
}

/// Installs the callback context before crossing the native activation
/// boundary. The handle drains callbacks and removes the context if
/// activation fails.
fn start_stream(
  stream: NativeCaptureStream,
  context: StreamContext,
  start: impl FnOnce(u64) -> ffi::NativeActionResponse,
) -> AuvResult<NativeCaptureStream> {
  let stream_id = stream.id.expect("a prepared stream has an id");
  streams().insert(stream_id, Arc::new(context));
  let response = start(stream_id);
  if !response.ok {
    return super::error::native_result("start_capture_stream", None, response.error_message, response.recovery_hint);
  }
  Ok(stream)
}

/// An open native stream. Dropping it stops the stream.
pub(crate) struct NativeCaptureStream {
  id: Option<u64>,
}

impl CaptureStream for NativeCaptureStream {
  fn stop(&mut self) -> DriverResult<()> {
    let Some(id) = self.id.take() else {
      return Ok(());
    };
    // The native stop drains the sample queue, so no callback for `id` runs
    // after it returns; the context is removed afterwards. On a failed stop
    // the context goes too, so late callbacks find nothing to call.
    let response = ffi::stop_capture_stream(id);
    streams().remove(&id);
    if response.ok {
      Ok(())
    } else {
      Err(DriverError::Backend {
        message: response.error_message.unwrap_or_else(|| "capture stream stop failed".to_string()),
      })
    }
  }
}

impl Drop for NativeCaptureStream {
  fn drop(&mut self) {
    let _ = self.stop();
  }
}

fn context(stream_id: u64) -> Option<Arc<StreamContext>> {
  streams().get(&stream_id).cloned()
}

/// Runs a sink callback on a native queue (the SCK sample queue, the
/// VideoToolbox output thread). A panic must not unwind into Swift (that
/// aborts the process), so it is caught, reported on stderr and the callback
/// is dropped.
pub(super) fn call_sink(callback: impl FnOnce()) {
  let Err(payload) = catch_unwind(AssertUnwindSafe(callback)) else {
    return;
  };
  let message = payload
    .downcast_ref::<&str>()
    .copied()
    .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
    .unwrap_or("non-string panic payload");
  // NOTICE: this crate has no logging dependency; stderr matches the Linux
  // stream backend (`native/portal/stream.rs`). The default panic hook has
  // already printed the panic and its location unless a host replaced it.
  eprintln!("auv-driver-macos: a capture stream sink callback panicked and was dropped: {message}");
}

pub(super) fn deliver_frame(native: ffi::NativeStreamFrame) {
  // Owning the handle first means every early return releases the buffer.
  let pixels = RetainedFrame {
    handle: native.frame_handle,
    pixel_size: PixelSize::new(native.width, native.height),
  };
  let Some(context) = context(native.stream_id) else {
    return;
  };
  // A new frame ends a suspension for the sink without `resumed`.
  context.suspended.store(false, Ordering::Relaxed);
  let (bounds, scale_factor) = frame_geometry(&context, pixels.pixel_size, native.content_scale);
  let frame = StreamFrame {
    time: FrameTime {
      source_time_ns: (native.source_ns >= 0).then_some(native.source_ns),
      source_kind: context.source_kind,
      arrival_time_ns: native.arrival_ns,
      source_sequence: native.sequence,
    },
    pixel_size: pixels.pixel_size,
    bounds,
    scale_factor,
    origin: context.origin.clone(),
    backend: "macos.screencapturekit.stream",
    pixels: Arc::new(pixels),
  };
  call_sink(|| context.sink.frame(frame));
}

/// The logical bounds and pixels-per-point scale of one frame.
///
/// NOTICE(capture-stream-window-geometry): the origin stays the window
/// position at open; a desktop-independent window filter follows moves, but
/// screen bounds go stale. The size follows the content: until the native
/// side resizes the output to a grown window (`followWindowSize` in
/// `CaptureStream.swift`), SCK shrinks it by `content_scale`, so the frame's
/// scale drops with it and its bounds keep the real window size. A move to a
/// display with another backing scale is not followed (`backing_scale` is
/// fixed).
///
/// TODO(macos-display-stream-mode-change): display streams do not follow a
/// display mode change (`followWindowSize` is off for them), so a display
/// whose size in points changes while streamed keeps the opened output size
/// and SCK scales the new content into it; the bounds then follow
/// `content_scale` from the opened origin. Follow it with a live mode-change
/// check and a consumer that needs full resolution after one.
fn frame_geometry(context: &StreamContext, pixel_size: PixelSize, content_scale: f64) -> (Rect, f64) {
  // `content_scale` is output pixels per backing pixel (measured on macOS
  // 27.2, 2026-12-25: a logical stream on a 2x display reports 0.5 at its
  // opened size), so the frame's pixels per point are the backing scale
  // times it. An invalid value keeps the opened scale.
  let scale = if content_scale.is_finite() && content_scale > 0.0 {
    context.backing_scale * content_scale
  } else {
    context.opened_scale
  };
  if !scale.is_finite() || scale <= 0.0 {
    return (context.opened_frame, 1.0);
  }
  let origin = context.opened_frame.origin;
  let bounds = Rect::new(origin.x, origin.y, f64::from(pixel_size.width) / scale, f64::from(pixel_size.height) / scale);
  // Content at the opened size and scale keeps the target frame exactly, as
  // a one-shot capture reports it.
  if (scale - context.opened_scale).abs() < 1e-6
    && (bounds.size.width - context.opened_frame.size.width).abs() < 1.0
    && (bounds.size.height - context.opened_frame.size.height).abs() < 1.0
  {
    return (context.opened_frame, context.opened_scale);
  }
  (bounds, scale)
}

pub(super) fn deliver_unchanged(stream_id: u64, arrival_ns: i64) {
  if let Some(context) = context(stream_id) {
    // Content that did not change while the target was suspended ends the
    // suspension without a frame.
    if context.suspended.swap(false, Ordering::Relaxed) {
      call_sink(|| context.sink.resumed());
    }
    call_sink(|| context.sink.unchanged(arrival_ns));
  }
}

pub(super) fn deliver_interruption(stream_id: u64, lost: bool, reason: String) {
  if let Some(context) = context(stream_id) {
    // A lost stream does not resume, so it clears the suspension too.
    context.suspended.store(!lost, Ordering::Relaxed);
    let interruption = if lost {
      StreamInterruption::Lost { reason }
    } else {
      StreamInterruption::Suspended { reason }
    };
    call_sink(|| context.sink.interrupted(interruption));
  }
}

/// The Swift `RetainedFrames` handle behind `frame`, or `None` when the frame
/// did not come from a stream of this module. The handle stays valid while
/// `frame` (or a clone) is alive.
pub(super) fn retained_handle(frame: &StreamFrame) -> Option<u64> {
  frame.pixels.as_any().downcast_ref::<RetainedFrame>().map(|retained| retained.handle)
}

/// A `CVPixelBuffer` Swift retains for Rust; released on drop.
struct RetainedFrame {
  handle: u64,
  pixel_size: PixelSize,
}

impl FramePixels for RetainedFrame {
  fn to_rgba(&self) -> DriverResult<RgbaImage> {
    let PixelSize { width, height } = self.pixel_size;
    let mut bytes = vec![0u8; width as usize * height as usize * 4];
    // `copy_stream_frame_rgba` writes at most `capacity` bytes into
    // `destination`, which is the live, exclusively borrowed `bytes` buffer
    // for the whole synchronous call; Swift keeps no pointer afterwards.
    if !ffi::copy_stream_frame_rgba(self.handle, bytes.as_mut_ptr(), bytes.len()) {
      return Err(DriverError::Backend {
        message: format!("capture stream frame {} could not be read", self.handle),
      });
    }
    RgbaImage::from_raw(width, height, bytes).ok_or_else(|| DriverError::Backend {
      message: "capture stream frame size does not match its pixels".to_string(),
    })
  }

  fn as_any(&self) -> &dyn std::any::Any {
    self
  }
}

impl Drop for RetainedFrame {
  fn drop(&mut self) {
    ffi::release_stream_frame(self.handle);
  }
}

#[cfg(test)]
#[path = "capture_stream_test.rs"]
mod tests;
