use super::*;

fn response(width: i64, height: i64, bytes: Vec<u8>) -> NativeImageCaptureResponse {
  NativeImageCaptureResponse {
    image_width: width,
    image_height: height,
    window_x: 10.,
    window_y: 20.,
    window_width: 30.,
    window_height: 40.,
    rgba_bytes: bytes,
    error_message: None,
    recovery_hint: None,
  }
}

#[test]
fn shared_image_envelope_preserves_exact_pixels_and_rejects_invalid_dimensions() {
  let image = decode_capture_response(response(1, 1, vec![10, 20, 30, 255])).unwrap();
  assert_eq!(image.rgba_bytes, [10, 20, 30, 255]);
  assert_eq!(image.window_frame, auv_driver_common::Rect::new(10., 20., 30., 40.));
  for (width, height) in [(0, 1), (-1, -1), (i64::MAX, 5)] {
    assert!(decode_capture_response(response(width, height, vec![])).is_err());
  }
  assert!(decode_capture_response(response(1, 1, vec![1, 2, 3])).is_err());
}

#[test]
fn native_capture_errors_preserve_recovery_and_do_not_become_empty_images() {
  let mut value = response(0, 0, vec![]);
  value.error_message = Some("capture exclusion failed".into());
  value.recovery_hint = Some("grant Screen Recording".into());
  let error = decode_capture_response(value).unwrap_err();
  assert!(error.contains("capture exclusion failed"));
  assert!(error.contains("grant Screen Recording"));
}

// ROOT CAUSE:
//
// If `capture_window_image` received a `window_id` above `u32::MAX`, Swift's
// `UInt32(max(request.window_id, 0))` trapped and aborted the process; a
// negative `window_id` was silently clamped to `0` and sent to
// `SCShareableContent` instead of being rejected.
//
// Before the fix, out-of-range window ids crashed on overflow or probed
// ScreenCaptureKit with window 0.
// The fix rejects any `window_id` outside `0..=u32::MAX` before calling
// ScreenCaptureKit, matching `prepare_capture_stream`.
#[test]
fn capture_window_rgba_rejects_out_of_range_window_ids_without_trapping() {
  for window_id in [i64::from(u32::MAX) + 1, i64::MAX, -1, i64::MIN] {
    let error = capture_window_rgba(window_id, false).expect_err("out-of-range window id must fail");
    assert!(error.contains("CGWindowID"), "unexpected error for {window_id}: {error}");
  }
}
