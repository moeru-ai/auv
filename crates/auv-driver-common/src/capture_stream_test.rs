use std::sync::Arc;

use image::{Rgba, RgbaImage};

use super::*;
use crate::geometry::WindowPoint;
use crate::window::WindowRef;

struct SolidPixels(RgbaImage);

impl FramePixels for SolidPixels {
  fn to_rgba(&self) -> DriverResult<RgbaImage> {
    Ok(self.0.clone())
  }

  fn as_any(&self) -> &dyn std::any::Any {
    self
  }
}

fn frame_with(pixels: RgbaImage, pixel_size: PixelSize) -> StreamFrame {
  StreamFrame {
    time: FrameTime {
      source_time_ns: Some(10),
      source_kind: SourceTimeKind::Composite,
      arrival_time_ns: 12,
      source_sequence: 1,
    },
    pixel_size,
    bounds: Rect::new(100.0, 50.0, 2.0, 1.0),
    scale_factor: 2.0,
    origin: Some(Position::in_window(
      &WindowRef {
        id: "w-1".to_string(),
      },
      WindowPoint::new(0.0, 0.0),
    )),
    backend: "test.stream".to_string(),
    pixels: Arc::new(SolidPixels(pixels)),
  }
}

#[test]
fn host_monotonic_ns_does_not_go_backwards() {
  let first = host_monotonic_ns();
  let second = host_monotonic_ns();
  assert!(first > 0);
  assert!(second >= first);
}

#[test]
fn qpc_to_ns_matches_wgc_hundred_nanosecond_units() {
  // A 10 MHz counter (the measured Windows test machine) ticks in 100 ns,
  // the unit of WGC `SystemRelativeTime`.
  assert_eq!(qpc_to_ns(123_456_789, 10_000_000), 12_345_678_900);
  // Other frequencies round down to whole nanoseconds.
  assert_eq!(qpc_to_ns(3, 3_000_000_000), 1);
  assert_eq!(qpc_to_ns(24_000_000, 24_000_000), 1_000_000_000);
}

#[test]
fn qpc_to_ns_does_not_overflow_on_long_uptimes() {
  // 200 days at 10 MHz: `counter * 10^9` overflows i64, the result does not.
  let counter = 200 * 86_400 * 10_000_000i64;
  assert_eq!(qpc_to_ns(counter, 10_000_000), 200 * 86_400 * 1_000_000_000);
}

#[test]
fn qpc_to_ns_rejects_a_missing_frequency() {
  assert_eq!(qpc_to_ns(5, 0), 0);
}

#[test]
fn stream_frame_to_capture_keeps_geometry_and_pixels() {
  let image = RgbaImage::from_pixel(4, 2, Rgba([1, 2, 3, 255]));
  let capture = frame_with(image.clone(), PixelSize::new(4, 2)).to_capture().unwrap();

  assert_eq!(capture.image, image);
  assert_eq!(capture.bounds, Rect::new(100.0, 50.0, 2.0, 1.0));
  assert_eq!(capture.scale_factor, 2.0);
  assert_eq!(capture.backend, "test.stream");
  assert_eq!(capture.fallback_reason, None);
  assert_eq!(
    capture.origin,
    Some(Position::in_window(
      &WindowRef {
        id: "w-1".to_string()
      },
      WindowPoint::new(0.0, 0.0)
    ))
  );
}

#[test]
fn stream_frame_to_capture_rejects_pixels_of_another_size() {
  let error = frame_with(RgbaImage::new(3, 2), PixelSize::new(4, 2)).to_capture().unwrap_err();

  assert!(error.to_string().contains("3x2, expected 4x2"), "{error}");
}

struct NoStreams;

impl CaptureStreamCapability for NoStreams {}

struct NullSink;

impl FrameSink for NullSink {
  fn frame(&self, _: StreamFrame) {}
  fn unchanged(&self, _: i64) {}
  fn interrupted(&self, _: StreamInterruption) {}
  fn resumed(&self) {}
}

#[test]
fn capability_defaults_report_unsupported_targets() {
  let window = crate::Window {
    reference: WindowRef {
      id: "w-1".to_string(),
    },
    title: None,
    app_name: None,
    application_id: None,
    process_id: None,
    frame: Rect::new(0.0, 0.0, 10.0, 10.0),
    coordinate_space: crate::CoordinateSpace::Screen,
    is_main: true,
    is_visible: true,
    state: Default::default(),
  };
  let error = NoStreams.open_window_stream(&window, StreamConfig::default(), Arc::new(NullSink)).err().unwrap();
  assert!(
    matches!(
      error,
      DriverError::Unsupported {
        operation: "window capture stream",
        ..
      }
    ),
    "{error}"
  );

  let display = crate::Display {
    id: "d-1".to_string(),
    name: None,
    frame: Rect::new(0.0, 0.0, 10.0, 10.0),
    coordinate_space: crate::CoordinateSpace::Screen,
    scale_factor: 1.0,
    is_primary: true,
    is_builtin: None,
  };
  let error = NoStreams.open_display_stream(&display, StreamConfig::default(), Arc::new(NullSink)).err().unwrap();
  assert!(
    matches!(
      error,
      DriverError::Unsupported {
        operation: "display capture stream",
        ..
      }
    ),
    "{error}"
  );
}
