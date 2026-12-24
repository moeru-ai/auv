use super::*;

#[test]
fn wl_shm_formats_map_to_their_little_endian_byte_order() {
  // One pixel stored as the 32-bit word 0xAARRGGBB / 0xAABBGGRR in memory
  // order (little endian): B, G, R, A for ARGB8888.
  let pixel = [0x10, 0x20, 0x30, 0x40];
  let rgba = |format| {
    let layout = FrameLayout::from_parts(video_format(format).unwrap(), 1, 1, 0, 4, 4).unwrap();
    layout.convert(&pixel).unwrap().get_pixel(0, 0).0
  };

  assert_eq!(rgba(wl_shm::Format::Argb8888), [0x30, 0x20, 0x10, 0x40]);
  assert_eq!(rgba(wl_shm::Format::Xrgb8888), [0x30, 0x20, 0x10, 0xff]);
  assert_eq!(rgba(wl_shm::Format::Abgr8888), [0x10, 0x20, 0x30, 0x40]);
  assert_eq!(rgba(wl_shm::Format::Xbgr8888), [0x10, 0x20, 0x30, 0xff]);
}

#[test]
fn the_first_readable_advertised_format_wins() {
  let formats = [
    wl_shm::Format::Rgb565,
    wl_shm::Format::Xbgr8888,
    wl_shm::Format::Xrgb8888,
  ];

  assert_eq!(pick_format(&formats), Some((wl_shm::Format::Xbgr8888, VideoFormat::RGBx)));
  assert_eq!(pick_format(&[wl_shm::Format::Rgb565]), None);
}

#[test]
fn a_presentation_time_off_the_host_clock_is_dropped() {
  let arrival = 50_000_000_000;

  assert_eq!(source_time(Some(arrival - 2_000_000), arrival), (Some(arrival - 2_000_000), SourceTimeKind::Capture));
  assert_eq!(source_time(Some(arrival - 2_000_000_000), arrival), (None, SourceTimeKind::Unknown));
  assert_eq!(source_time(Some(arrival + 200_000_000), arrival), (None, SourceTimeKind::Unknown));
  assert_eq!(source_time(None, arrival), (None, SourceTimeKind::Unknown));
}

#[test]
fn captures_follow_a_fixed_grid_at_the_frame_rate_cap() {
  let fps = NonZeroU32::new(30).unwrap();
  let interval = 33_333_333;

  // The first frame starts the grid half an interval out.
  let first = next_capture_at(None, 1_000_000_000, fps);
  assert_eq!(first, 1_000_000_000 + interval / 2);
  // A frame 1 ms after its request moves the grid by exactly one interval,
  // not by one interval after the arrival.
  assert_eq!(next_capture_at(Some(first), first + 1_000_000, fps), first + interval);
  // After a quiet second the grid restarts half an interval after arrival.
  assert_eq!(next_capture_at(Some(first), first + 1_000_000_000, fps), first + 1_000_000_000 + interval / 2);
}
