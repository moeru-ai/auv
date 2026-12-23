use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use auv_driver_common::geometry::Rect;
#[cfg(target_os = "macos")]
use auv_driver_common::{
  CaptureResolution, CaptureStream, EncodedSink, FrameSink, Position, StreamConfig, VideoEncoder, VideoEncoderConfig, Window, WindowPoint,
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

/// macOS streams windows through ScreenCaptureKit (macOS 14+).
///
/// TODO(macos-display-streams): display streams keep the Unsupported default;
/// no Runner consumer needs them yet. Add them with the first one.
impl CaptureStreamCapability for MacosDriverSession {
  #[cfg(target_os = "macos")]
  fn open_window_stream(&self, window: &Window, config: StreamConfig, sink: Arc<dyn FrameSink>) -> DriverResult<Box<dyn CaptureStream>> {
    let window_id = crate::session::window_number(window)?;
    let logical = config.resolution == CaptureResolution::Logical;
    let prepared =
      crate::native::capture_stream::prepare_window_stream(window_id, logical, config.max_fps.get()).map_err(crate::session::backend)?;
    let origin = Position::in_window(&window.reference, WindowPoint::new(0.0, 0.0));
    let stream = prepared.start(sink, Some(origin)).map_err(crate::session::backend)?;
    Ok(Box::new(stream))
  }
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
