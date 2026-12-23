use super::*;

fn layout(format: VideoFormat, width: u32, height: u32, offset: u32, stride: i32, available: usize) -> DriverResult<FrameLayout> {
  let mut info = spa::param::video::VideoInfoRaw::new();
  info.set_format(format);
  info.set_size(spa::utils::Rectangle { width, height });
  FrameLayout::new(info, offset, stride, available)
}

#[test]
fn converts_all_negotiated_formats_with_offset_padding_and_no_final_padding() {
  for (format, pixel) in [
    (VideoFormat::RGB, &[1, 2, 3][..]),
    (VideoFormat::BGR, &[3, 2, 1]),
    (VideoFormat::RGBA, &[1, 2, 3, 4]),
    (VideoFormat::BGRA, &[3, 2, 1, 4]),
    (VideoFormat::BGRx, &[3, 2, 1, 0]),
    (VideoFormat::RGBx, &[1, 2, 3, 0]),
    (VideoFormat::xRGB, &[0, 1, 2, 3]),
  ] {
    // One offset byte, a first row with two padding bytes, and a final row
    // without padding.
    let mut bytes = vec![99];
    bytes.extend_from_slice(pixel);
    bytes.extend_from_slice(&[88, 77]);
    bytes.extend_from_slice(pixel);
    let layout = layout(format, 1, 2, 1, pixel.len() as i32 + 2, bytes.len()).unwrap();
    let alpha = if format == VideoFormat::RGBA || format == VideoFormat::BGRA {
      4
    } else {
      255
    };
    assert_eq!(layout.convert(&bytes).unwrap().as_raw(), &[1, 2, 3, alpha, 1, 2, 3, alpha], "{format:?}");
    assert!(layout.convert(&bytes[..bytes.len() - 1]).is_err());
  }
}

// ROOT CAUSE:
//
// If a producer reported a stride shorter than one pixel row, the per-pixel
// loop read overlapping rows without complaint.
//
// The row conversion splits the buffer by stride, so it would mix pixels of
// two rows. The layout rejects such a stride up front.
#[test]
fn frame_layout_rejects_overlapping_rows_even_when_the_buffer_is_large_enough() {
  let error = layout(VideoFormat::BGRx, 2, 2, 0, 7, 16).expect_err("each row needs 8 bytes");
  assert!(error.to_string().contains("stride"), "{error}");
}

#[test]
fn frame_layout_rejects_a_buffer_shorter_than_the_last_row() {
  let error = layout(VideoFormat::BGRx, 2, 2, 0, 8, 15).expect_err("last row needs 16 bytes");
  assert!(error.to_string().contains("need 16 bytes, have 15"), "{error}");
}

#[test]
fn copy_region_keeps_only_the_frame_rows_without_offset_or_padding() {
  // Two 1x2 BGRx rows with an 8-byte offset and 8-byte stride padding.
  let mut buffer = vec![9_u8; 8];
  buffer.extend_from_slice(&[1, 2, 3, 0, 9, 9, 9, 9]);
  buffer.extend_from_slice(&[4, 5, 6, 0]);
  let layout = layout(VideoFormat::BGRx, 1, 2, 8, 8, buffer.len()).expect("valid layout");

  let (bytes, packed) = layout
    .copy_region(
      &buffer,
      PixelRect {
        x: 0,
        y: 0,
        width: 1,
        height: 2,
      },
    )
    .expect("copy succeeds");

  assert_eq!(bytes, [1, 2, 3, 0, 4, 5, 6, 0]);
  let image = packed.convert(&bytes).expect("frame converts");
  assert_eq!(image.get_pixel(0, 0).0, [3, 2, 1, 255]);
  assert_eq!(image.get_pixel(0, 1).0, [6, 5, 4, 255]);
}

#[test]
fn copy_region_of_a_video_crop_reads_only_the_cropped_pixels() {
  // A 3x2 RGBx buffer; the producer marks the 1x1 pixel at (2, 1) as content.
  let buffer = [
    1, 1, 1, 0, 2, 2, 2, 0, 3, 3, 3, 0, //
    4, 4, 4, 0, 5, 5, 5, 0, 6, 6, 6, 0,
  ];
  let layout = layout(VideoFormat::RGBx, 3, 2, 0, 12, buffer.len()).expect("valid layout");

  let (bytes, packed) = layout
    .copy_region(
      &buffer,
      PixelRect {
        x: 2,
        y: 1,
        width: 1,
        height: 1,
      },
    )
    .expect("copy succeeds");

  assert_eq!(packed.convert(&bytes).expect("converts").get_pixel(0, 0).0, [6, 6, 6, 255]);
}

#[test]
fn copy_region_rejects_a_region_outside_the_frame() {
  let layout = layout(VideoFormat::RGBx, 3, 2, 0, 12, 24).expect("valid layout");

  let error = layout
    .copy_region(
      &[0; 24],
      PixelRect {
        x: 2,
        y: 0,
        width: 2,
        height: 1,
      },
    )
    .expect_err("the region ends past the frame");

  assert!(error.to_string().contains("outside"), "{error}");
}
