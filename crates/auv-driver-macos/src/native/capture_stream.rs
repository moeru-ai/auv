//! ScreenCaptureKit window streams behind `auv_driver_common::CaptureStream`.
//!
//! Swift owns the `SCStream` and calls back into Rust from its sample queue
//! with frame metadata and a handle to the retained `CVPixelBuffer`
//! (`native_capture_stream_*` in `binding.rs`). This module routes those
//! callbacks to the stream's `FrameSink` and turns handles into
//! `FramePixels` that release the buffer when dropped.
//! TODO(capture-stream-encoding): VideoToolbox and encoder bindings land in
//! the approved encoding/recording slice, separate from frame delivery.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use auv_driver_common::capture_stream::{CaptureStream, FramePixels, FrameSink, FrameTime, SourceTimeKind, StreamFrame, StreamInterruption};
use auv_driver_common::geometry::{PixelSize, Position, Rect};
use auv_driver_common::{DriverError, DriverResult};
use image::RgbaImage;

use super::binding::ffi;
use super::types::AuvResult;

/// What a frame callback needs besides the native metadata.
struct StreamContext {
  sink: Arc<dyn FrameSink>,
  bounds: Rect,
  scale_factor: f64,
  origin: Option<Position>,
}

static STREAMS: LazyLock<Mutex<HashMap<u64, Arc<StreamContext>>>> = LazyLock::new(Default::default);
static NEXT_STREAM_ID: AtomicU64 = AtomicU64::new(1);

/// Geometry of a window stream when it opened.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct OpenedWindowStream {
  pub pixel_size: PixelSize,
  /// Window frame in points, as ScreenCaptureKit saw it at open.
  pub window_frame: Rect,
}

/// Opens a ScreenCaptureKit stream of one window. `context` builds the
/// geometry frames carry from what the stream opened with.
pub(crate) fn open_window_stream(
  window_id: i64,
  logical: bool,
  max_fps: u32,
  sink: Arc<dyn FrameSink>,
  context: impl FnOnce(OpenedWindowStream) -> (Rect, f64, Option<Position>),
) -> AuvResult<(NativeWindowStream, OpenedWindowStream)> {
  let stream_id = NEXT_STREAM_ID.fetch_add(1, Ordering::Relaxed);
  // The context needs the geometry the stream opened with, so it is
  // registered after `startCapture` returns. A frame delivered before that
  // finds no context and is released unseen.
  let response = ffi::open_window_stream(ffi::NativeStreamOpenRequest {
    stream_id,
    window_id,
    logical,
    max_fps,
    queue_depth: 6,
  });
  if response.error_message.is_some() {
    return super::error::native_result("open_window_stream", None, response.error_message, response.recovery_hint);
  }
  let opened = OpenedWindowStream {
    pixel_size: PixelSize::new(
      u32::try_from(response.pixel_width).map_err(|error| format!("invalid stream width: {error}"))?,
      u32::try_from(response.pixel_height).map_err(|error| format!("invalid stream height: {error}"))?,
    ),
    window_frame: Rect::new(response.window_x, response.window_y, response.window_width, response.window_height),
  };
  let (bounds, scale_factor, origin) = context(opened);
  STREAMS.lock().expect("capture stream registry poisoned").insert(
    stream_id,
    Arc::new(StreamContext {
      sink,
      bounds,
      scale_factor,
      origin,
    }),
  );
  Ok((
    NativeWindowStream {
      id: Some(stream_id),
    },
    opened,
  ))
}

/// An open native window stream. Dropping it stops the stream.
pub(crate) struct NativeWindowStream {
  id: Option<u64>,
}

impl CaptureStream for NativeWindowStream {
  fn stop(&mut self) -> DriverResult<()> {
    let Some(id) = self.id.take() else {
      return Ok(());
    };
    // The native stop drains the sample queue, so no callback for `id` runs
    // after it returns; the context is removed afterwards.
    let response = ffi::stop_capture_stream(id);
    STREAMS.lock().expect("capture stream registry poisoned").remove(&id);
    if response.ok {
      Ok(())
    } else {
      Err(DriverError::Backend {
        message: response.error_message.unwrap_or_else(|| "capture stream stop failed".to_string()),
      })
    }
  }
}

impl Drop for NativeWindowStream {
  fn drop(&mut self) {
    let _ = self.stop();
  }
}

fn context(stream_id: u64) -> Option<Arc<StreamContext>> {
  STREAMS.lock().expect("capture stream registry poisoned").get(&stream_id).cloned()
}

pub(super) fn deliver_frame(stream_id: u64, frame_handle: u64, arrival_ns: i64, source_ns: i64, sequence: u64, width: u32, height: u32) {
  // Owning the handle first means every early return releases the buffer.
  let pixels = RetainedFrame {
    handle: frame_handle,
    pixel_size: PixelSize::new(width, height),
  };
  let Some(context) = context(stream_id) else {
    return;
  };
  context.sink.frame(StreamFrame {
    time: FrameTime {
      source_time_ns: (source_ns >= 0).then_some(source_ns),
      // Window streams carry the composition time (macOS probe §2).
      source_kind: SourceTimeKind::Composite,
      arrival_time_ns: arrival_ns,
      source_sequence: sequence,
    },
    pixel_size: pixels.pixel_size,
    bounds: context.bounds,
    scale_factor: context.scale_factor,
    origin: context.origin.clone(),
    backend: "macos.screencapturekit.stream".to_string(),
    pixels: Arc::new(pixels),
  });
}

pub(super) fn deliver_unchanged(stream_id: u64, arrival_ns: i64) {
  if let Some(context) = context(stream_id) {
    context.sink.unchanged(arrival_ns);
  }
}

pub(super) fn deliver_interruption(stream_id: u64, lost: bool, reason: String) {
  if let Some(context) = context(stream_id) {
    context.sink.interrupted(if lost {
      StreamInterruption::Lost { reason }
    } else {
      StreamInterruption::Suspended { reason }
    });
  }
}

/// A `CVPixelBuffer` Swift retains for Rust; released on drop.
pub(crate) struct RetainedFrame {
  pub(crate) handle: u64,
  pixel_size: PixelSize,
}

impl FramePixels for RetainedFrame {
  fn to_rgba(&self) -> DriverResult<RgbaImage> {
    let PixelSize { width, height } = self.pixel_size;
    let mut bytes = vec![0u8; width as usize * height as usize * 4];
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
