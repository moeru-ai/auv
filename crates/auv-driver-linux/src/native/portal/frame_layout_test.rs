use super::*;

#[test]
fn bgrx_pixel_converts_to_rgba() {
  let mut dest = [0, 0, 0, 0];

  write_rgba_pixel(spa::param::video::VideoFormat::BGRx, &[3, 2, 1, 0], &mut dest).expect("BGRx converts");

  assert_eq!(dest, [1, 2, 3, 255]);
}

#[test]
fn xrgb_pixel_converts_to_rgba() {
  let mut dest = [0, 0, 0, 0];

  write_rgba_pixel(spa::param::video::VideoFormat::xRGB, &[0, 1, 2, 3], &mut dest).expect("xRGB converts");

  assert_eq!(dest, [1, 2, 3, 255]);
}

fn bgrx_layout(width: u32, height: u32, offset: u32, stride: i32, available: usize) -> DriverResult<FrameLayout> {
  let mut format = spa::param::video::VideoInfoRaw::new();
  format.set_format(spa::param::video::VideoFormat::BGRx);
  format.set_size(spa::utils::Rectangle { width, height });
  FrameLayout::new(format, offset, stride, available)
}

#[test]
fn frame_layout_rejects_a_buffer_shorter_than_the_last_row() {
  let error = bgrx_layout(2, 2, 0, 8, 15).expect_err("last row needs 16 bytes");
  assert!(error.to_string().contains("need 16 bytes, have 15"), "{error}");
}
