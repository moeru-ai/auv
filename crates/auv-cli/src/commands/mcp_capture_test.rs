use super::*;

fn device(id: &str) -> RootSelection {
  RootSelection {
    device_id: Some(id.to_string()),
    ..Default::default()
  }
}

#[test]
fn one_lease_per_device_and_a_concurrent_open_cannot_pass_the_check() {
  let leases = Arc::new(CaptureStreamLeases::default());
  let first = leases.reserve(&device("a")).expect("the first open takes the Device slot");
  let racing = leases.reserve(&device("a")).err().expect("a concurrent open of the same Device is refused");
  assert_eq!(racing.code, FailureCode::FailedPrecondition);
  leases.reserve(&device("b")).expect("another Device has its own slot");

  first.commit("lease-a", "stream-a");
  let second = leases.reserve(&device("a")).err().expect("an open lease holds the Device slot");
  assert_eq!(second.code, FailureCode::FailedPrecondition);
  assert!(second.message.contains("lease-a"), "the refusal names the held lease: {second}");
  assert_eq!(leases.get("lease-a").map(|lease| lease.stream_id), Some("stream-a".to_string()));
}

#[test]
fn a_failed_open_frees_the_device_slot_and_drain_takes_every_lease() {
  let leases = Arc::new(CaptureStreamLeases::default());
  drop(leases.reserve(&device("a")).expect("reserve"));
  leases.reserve(&device("a")).expect("dropping an uncommitted reservation frees the slot").commit("lease-a", "stream-a");
  leases.reserve(&device("b")).expect("reserve").commit("lease-b", "stream-b");

  let drained = leases.drain().into_iter().map(|(lease_id, lease)| (lease_id, lease.selection.device_id)).collect::<Vec<_>>();
  assert_eq!(
    drained,
    [
      ("lease-a".to_string(), Some("a".to_string())),
      ("lease-b".to_string(), Some("b".to_string()))
    ]
  );
  assert!(leases.get("lease-a").is_none());
  leases.reserve(&device("a")).expect("a drained lease no longer holds its Device");
}

#[test]
fn capture_tool_arguments_are_bounded_before_any_route() {
  let image = |max_width, max_height| CaptureReadImageRequest {
    capture_id: "cap-1".to_string(),
    format: CaptureImageFormat::Png,
    max_width,
    max_height,
    device_name: None,
    device_id: None,
  };
  let options = image(1280, 800).image_options().expect("bounded fetch");
  assert_eq!(options.max_size, Some(auv_driver::PixelSize::new(1280, 800)));
  assert_eq!(options.encoding, CaptureImageEncoding::Png);
  assert!(image(0, 800).image_options().is_err());
  assert!(image(1280, 4097).image_options().is_err());

  let open = |idle_timeout_ms, max_fps| CaptureStreamOpenRequest {
    idle_timeout_ms,
    max_fps,
    device_name: None,
    device_id: None,
  };
  let options = open(Some(1500), Some(30)).stream_options().expect("bounded lease");
  assert_eq!(options.resolution, auv_driver::CaptureResolution::Native, "leases match display.capture's resolution");
  assert_eq!(options.idle_timeout, Some(Duration::from_millis(1500)));
  assert!(open(Some(0), None).stream_options().is_err());
  assert!(open(Some(MAX_LEASE_IDLE_MS + 1), None).stream_options().is_err());
  assert!(open(None, Some(121)).stream_options().is_err());
}
