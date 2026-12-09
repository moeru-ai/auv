//! Host-side OCR over captured VirtualBox VM framebuffers (`scale_factor = 1.0`).
//!
//! Delegates directly to the host platform driver's capture-driven vision
//! pipeline (`auv-driver-windows` `Windows.Media.Ocr`, `auv-driver-macos`
//! Vision, or `auv-driver-linux` Tesseract), which handles region cropping and
//! pixel-to-capture coordinate projection.

use auv_driver_common::capture::Capture;
use auv_driver_common::error::DriverResult;
use auv_driver_common::geometry::RelativeRect;
use auv_driver_common::vision::{OcrMatches, TextRecognition, TextRecognitionOptions};

/// Recognizes text inside `region` of `capture`, projecting bounds back to
/// `capture.bounds` (1:1 at `scale_factor = 1.0`).
pub fn recognize_text_in_capture(
  capture: &Capture,
  region: RelativeRect,
  options: &TextRecognitionOptions,
) -> DriverResult<TextRecognition> {
  #[cfg(target_os = "windows")]
  {
    auv_driver_windows::vision::recognize_text_in_capture(capture, region, options)
  }

  #[cfg(target_os = "linux")]
  {
    auv_driver_linux::vision::recognize_text_in_capture(capture, region, options)
  }

  #[cfg(target_os = "macos")]
  {
    use auv_driver_common::Driver as _;
    let session = auv_driver_macos::MacosDriver::new().open_local()?;
    session.vision().recognize_text_in_capture_with_options(capture, region, options.clone())
  }

  #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
  {
    let _ = (capture, region, options);
    Err(auv_driver_common::DriverError::unsupported("vision.recognize_text_in_capture"))
  }
}

/// Finds `query` inside `region`, returning word-span bounded matches in
/// `capture.bounds` coordinates.
pub fn find_text_in_capture(
  capture: &Capture,
  query: &str,
  region: RelativeRect,
  options: &TextRecognitionOptions,
) -> DriverResult<OcrMatches> {
  #[cfg(target_os = "windows")]
  {
    auv_driver_windows::vision::find_text_in_capture(capture, query, region, options)
  }

  #[cfg(target_os = "linux")]
  {
    auv_driver_linux::vision::find_text_in_capture(capture, query, region, options)
  }

  #[cfg(target_os = "macos")]
  {
    use auv_driver_common::Driver as _;
    let session = auv_driver_macos::MacosDriver::new().open_local()?;
    session.vision().find_text_in_capture_with_options(capture, query, region, options.clone())
  }

  #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
  {
    let _ = (capture, query, region, options);
    Err(auv_driver_common::DriverError::unsupported("vision.find_text_in_capture"))
  }
}

#[cfg(test)]
mod tests {
  use auv_driver_common::geometry::{Point, Position, Rect, ScreenPoint};
  use image::RgbaImage;

  use super::*;

  #[test]
  fn empty_crop_preserves_scale_one_capture_recognition_origin() {
    let capture = Capture {
      origin: Some(Position::in_screen(ScreenPoint::new(100.0, 200.0))),
      image: RgbaImage::new(400, 300),
      bounds: Rect::new(100.0, 200.0, 400.0, 300.0),
      scale_factor: 1.0,
      backend: "vbox.com".to_string(),
      fallback_reason: None,
    };

    let recognition =
      recognize_text_in_capture(&capture, RelativeRect::new(0.0, 0.0, 0.0, 0.0), &TextRecognitionOptions::default()).unwrap();
    assert_eq!(recognition.origin, Some(Position::in_screen(ScreenPoint::from(Point::new(0.0, 0.0)))));
    assert!(recognition.regions.is_empty());

    let matches = find_text_in_capture(&capture, "Save", RelativeRect::new(0.0, 0.0, 0.0, 0.0), &TextRecognitionOptions::default()).unwrap();
    assert!(matches.matches.is_empty());
  }
}
