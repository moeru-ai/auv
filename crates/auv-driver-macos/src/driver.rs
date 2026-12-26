use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use auv_driver_common::geometry::Rect;
#[cfg(target_os = "macos")]
use auv_driver_common::{
  CaptureResolution, CaptureStream, Display, EncodedSink, FrameSink, Position, ScreenPoint, StreamConfig, VideoEncoder, VideoEncoderConfig,
  Window, WindowPoint,
};
use auv_driver_common::{CaptureStreamCapability, Driver, DriverDescriptor, DriverResult, DriverSession, VideoEncoderCapability};

use crate::descriptor::{MacosDriverDescriptor, macos_driver_descriptor};

#[derive(Clone, Copy, Debug, Default)]
pub struct MacosDriver;

impl MacosDriver {
  pub fn new() -> Self {
    Self
  }

  pub fn macos_descriptor(&self) -> MacosDriverDescriptor {
    macos_driver_descriptor()
  }
}

/// Clones share one session state, so every frontend of one Runner sees the
/// same recorded frames.
#[derive(Clone, Debug)]
pub struct MacosDriverSession {
  /// The frames of each window `set_state(Maximized)` resized, keyed by
  /// window id.
  ///
  /// NOTICE(macos-maximize-restore-frame): macOS keeps no restore frame for a
  /// frame AUV wrote, so the driver keeps it in memory. It is not persisted:
  /// after a Runner restart (each `auv invoke` without `--run` gets its own
  /// Runner), or for a window maximized by hand, `set_state(Normal)` leaves the
  /// frame as it is. Persist only with an owner-approved need.
  pub(crate) maximized_windows: Arc<Mutex<HashMap<String, MaximizedFrames>>>,
}

/// The frames of one window that `set_state(Maximized)` resized.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct MaximizedFrames {
  /// The frame before maximizing, which `set_state(Normal)` restores.
  pub(crate) normal: Rect,
  /// The frame the window settled at. It differs from the display's visible
  /// frame when the application constrained the frame (`adjusted_by_app`).
  pub(crate) maximized: Rect,
}

impl MacosDriverSession {
  pub(crate) fn new() -> Self {
    Self {
      maximized_windows: Arc::default(),
    }
  }

  pub fn macos_descriptor(&self) -> MacosDriverDescriptor {
    macos_driver_descriptor()
  }
}

impl Driver for MacosDriver {
  type Session = MacosDriverSession;

  fn descriptor(&self) -> DriverDescriptor {
    self.macos_descriptor().as_driver_descriptor()
  }

  fn open_local(&self) -> DriverResult<Self::Session> {
    Ok(MacosDriverSession::new())
  }
}

/// macOS streams windows and displays through ScreenCaptureKit (macOS 14+).
/// Both share one native stream path (`native::capture_stream`); only the
/// content filter differs.
impl CaptureStreamCapability for MacosDriverSession {
  #[cfg(target_os = "macos")]
  fn open_window_stream(&self, window: &Window, config: StreamConfig, sink: Arc<dyn FrameSink>) -> DriverResult<Box<dyn CaptureStream>> {
    use crate::native::capture_stream::StreamSource;
    let window_id = crate::session::window_number(window)?;
    let window_id = u32::try_from(window_id).map_err(|error| auv_driver_common::DriverError::InvalidInput {
      message: format!("window id {} is not a native macOS window id: {error}", window.reference.id),
    })?;
    let origin = Position::in_window(&window.reference, WindowPoint::new(0.0, 0.0));
    open_stream(StreamSource::Window(window_id), config, sink, origin)
  }

  /// Streams the whole display `display.id` (a `CGDirectDisplayID`, as
  /// `display().list()` reports it). Frames carry the display's screen
  /// origin, as one-shot display captures do.
  ///
  /// TODO(macos-display-stream-exclude-self): the filter excludes no
  /// windows, so AUV's own overlay windows appear in the frames, as they do
  /// in one-shot `display.capture`. `capture_excluding_self` filters them; a
  /// stream would need its exclusion list refreshed as overlay windows come
  /// and go. Add it with a stream consumer that must not see the overlay.
  ///
  /// NOTICE(capture-stream-cursor): frames never show the pointer
  /// (`showsCursor = false`), matching one-shot captures.
  #[cfg(target_os = "macos")]
  fn open_display_stream(&self, display: &Display, config: StreamConfig, sink: Arc<dyn FrameSink>) -> DriverResult<Box<dyn CaptureStream>> {
    use crate::native::capture_stream::StreamSource;
    let display_id = display.id.parse::<u32>().map_err(|error| auv_driver_common::DriverError::InvalidInput {
      message: format!("display id {} is not a native macOS display id: {error}", display.id),
    })?;
    let origin = Position::in_screen(ScreenPoint::from(display.frame.origin));
    open_stream(StreamSource::Display(display_id), config, sink, origin)
  }
}

#[cfg(target_os = "macos")]
fn open_stream(
  source: crate::native::capture_stream::StreamSource,
  config: StreamConfig,
  sink: Arc<dyn FrameSink>,
  origin: Position,
) -> DriverResult<Box<dyn CaptureStream>> {
  let logical = config.resolution == CaptureResolution::Logical;
  let prepared = crate::native::capture_stream::prepare_stream(source, logical, config.max_fps.get()).map_err(crate::session::backend)?;
  let stream = prepared.start(sink, Some(origin)).map_err(crate::session::backend)?;
  Ok(Box::new(stream))
}

/// macOS encodes H.264 with VideoToolbox, reading the IOSurface of this
/// driver's stream frames directly.
///
/// TODO(macos-stream-420v): streams deliver BGRA, which VideoToolbox converts
/// to 4:2:0 on the GPU. Streaming `420v` would skip that conversion, but
/// one-shot captures, recognition and JPEG previews read the same frames as
/// BGRA; add a 420v stream profile when an encode-only stream exists.
impl VideoEncoderCapability for MacosDriverSession {
  #[cfg(target_os = "macos")]
  fn open_video_encoder(&self, config: VideoEncoderConfig, sink: Arc<dyn EncodedSink>) -> DriverResult<Box<dyn VideoEncoder>> {
    Ok(Box::new(crate::native::video_encoder::open(config, sink)?))
  }
}

impl DriverSession for MacosDriverSession {
  fn descriptor(&self) -> DriverDescriptor {
    self.macos_descriptor().as_driver_descriptor()
  }
}

#[cfg(test)]
#[path = "driver_test.rs"]
mod tests;
