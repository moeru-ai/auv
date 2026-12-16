use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use auv_api_proto::auv::api::driver::v1 as proto;
use auv_api_proto::auv::api::driver::v1::capture_stream_service_server::CaptureStreamService as _;
use auv_driver::{CaptureStream, FramePixels, FrameSink, FrameTime, SourceTimeKind, StreamConfig, StreamFrame, StreamInterruption};
use tokio_stream::StreamExt as _;
use tonic::{Code, Request, Status};

use super::super::capture_store::{CaptureStore, CaptureStoreOptions};
use super::super::capture_stream::{StreamOpener, StreamOptions, StreamTarget};
use super::*;

const WINDOW_ID: &str = "4242";

/// The OS boundary: records opens and stops and hands tests the sinks.
#[derive(Default)]
struct FakeOpener {
  opened: AtomicUsize,
  stopped: Arc<AtomicUsize>,
  sinks: Mutex<Vec<Arc<dyn FrameSink>>>,
  /// Makes display streams fail, as a platform without them would.
  no_display_streams: bool,
  /// Display resolutions, so tests can prove a capture skipped it.
  display_resolutions: AtomicUsize,
  /// What each open was for (`window:<id>` / `display:<id>`).
  targets: Mutex<Vec<String>>,
}

impl FakeOpener {
  fn sink(&self) -> Arc<dyn FrameSink> {
    Arc::clone(self.sinks.lock().unwrap().last().expect("a stream was opened"))
  }

  /// Delivers frame `sequence` that arrived `age` ago.
  fn deliver(&self, sequence: u64, age: Duration) {
    self.sink().frame(frame(sequence, auv_driver::host_monotonic_ns() - age.as_nanos() as i64));
  }
}

impl StreamOpener for FakeOpener {
  fn resolve(&self, window: proto::WindowRef) -> Result<auv_driver::Window, Status> {
    Ok(auv_driver::Window {
      reference: auv_driver::WindowRef {
        id: window.window_id,
      },
      title: Some("fake".to_string()),
      app_name: None,
      application_id: None,
      process_id: None,
      frame: auv_driver::Rect::new(10.0, 20.0, 4.0, 2.0),
      coordinate_space: auv_driver::CoordinateSpace::Screen,
      is_main: true,
      is_visible: true,
      state: Default::default(),
    })
  }

  fn resolve_display(&self, selector: Option<String>) -> Result<auv_driver::Display, Status> {
    self.display_resolutions.fetch_add(1, Ordering::SeqCst);
    Ok(auv_driver::Display {
      id: selector.unwrap_or_else(|| "primary".to_string()),
      name: None,
      frame: auv_driver::Rect::new(0.0, 0.0, 8.0, 4.0),
      coordinate_space: auv_driver::CoordinateSpace::Screen,
      scale_factor: 1.0,
      is_primary: true,
      is_builtin: None,
    })
  }

  fn open(&self, target: &StreamTarget, _: StreamConfig, sink: Arc<dyn FrameSink>) -> auv_driver::DriverResult<Box<dyn CaptureStream>> {
    let key = match target {
      StreamTarget::Window(window) => format!("window:{}", window.reference.id),
      StreamTarget::Display(display) => {
        if self.no_display_streams {
          return Err(auv_driver::DriverError::unsupported("display capture streams on this platform"));
        }
        format!("display:{}", display.id)
      }
    };
    self.targets.lock().unwrap().push(key);
    self.opened.fetch_add(1, Ordering::SeqCst);
    self.sinks.lock().unwrap().push(sink);
    Ok(Box::new(FakeStream {
      stopped: Arc::clone(&self.stopped),
    }))
  }
}

struct FakeStream {
  stopped: Arc<AtomicUsize>,
}

impl CaptureStream for FakeStream {
  fn stop(&mut self) -> auv_driver::DriverResult<()> {
    self.stopped.fetch_add(1, Ordering::SeqCst);
    Ok(())
  }
}

/// 8x4 pixels whose red channel is the frame's sequence.
struct SequencePixels(u8);

impl FramePixels for SequencePixels {
  fn to_rgba(&self) -> auv_driver::DriverResult<image::RgbaImage> {
    Ok(image::RgbaImage::from_pixel(8, 4, image::Rgba([self.0, 2, 3, 255])))
  }

  fn as_any(&self) -> &dyn std::any::Any {
    self
  }
}

fn frame(sequence: u64, arrival_time_ns: i64) -> StreamFrame {
  StreamFrame {
    time: FrameTime {
      source_time_ns: Some(arrival_time_ns - 1_000_000),
      source_kind: SourceTimeKind::Composite,
      arrival_time_ns,
      source_sequence: sequence,
    },
    pixel_size: auv_driver::PixelSize::new(8, 4),
    bounds: auv_driver::Rect::new(10.0, 20.0, 4.0, 2.0),
    scale_factor: 2.0,
    origin: None,
    backend: "fake.stream".to_string(),
    pixels: Arc::new(SequencePixels(sequence as u8)),
  }
}

fn service_with(opener: &Arc<FakeOpener>, options: StreamOptions) -> (Service, CaptureStore) {
  let captures = CaptureStore::new(CaptureStoreOptions::default());
  let service = Service::new(Arc::clone(opener) as Arc<dyn StreamOpener>, options, captures.clone());
  (service, captures)
}

fn quick_linger() -> StreamOptions {
  StreamOptions {
    linger: Duration::from_millis(20),
    ..StreamOptions::default()
  }
}

fn window_target() -> proto::StreamSelector {
  proto::StreamSelector {
    selector: Some(proto::stream_selector::Selector::Target(proto::CaptureTarget {
      target: Some(proto::capture_target::Target::Window(proto::WindowRef {
        window_id: WINDOW_ID.to_string(),
      })),
    })),
  }
}

fn fake_window(opener: &FakeOpener) -> auv_driver::Window {
  opener
    .resolve(proto::WindowRef {
      window_id: WINDOW_ID.to_string(),
    })
    .unwrap()
}

async fn subscribe(service: &Service) -> FrameEvents {
  service
    .subscribe_frames(Request::new(proto::SubscribeFramesRequest {
      stream: Some(window_target()),
      ..Default::default()
    }))
    .await
    .unwrap()
    .into_inner()
}

async fn next_frame(events: &mut FrameEvents) -> proto::StreamFrame {
  loop {
    let event = tokio::time::timeout(Duration::from_secs(2), events.next()).await.expect("a frame event").expect("stream open").unwrap();
    if let Some(proto::subscribe_frames_response::Event::Frame(frame)) = event.event {
      return frame;
    }
  }
}

async fn wait_until(mut condition: impl FnMut() -> bool) {
  for _ in 0..200 {
    if condition() {
      return;
    }
    tokio::time::sleep(Duration::from_millis(5)).await;
  }
  panic!("condition not reached within 1 s");
}

#[tokio::test]
async fn two_subscriptions_on_one_window_share_one_os_stream() {
  let opener = Arc::new(FakeOpener::default());
  let (service, _) = service_with(&opener, quick_linger());

  let mut first = subscribe(&service).await;
  let mut second = subscribe(&service).await;
  opener.deliver(1, Duration::ZERO);

  assert_eq!(opener.opened.load(Ordering::SeqCst), 1);
  let (a, b) = (next_frame(&mut first).await, next_frame(&mut second).await);
  assert_eq!(a.time.unwrap().source_sequence, 1);
  assert_eq!(b.time.unwrap().source_sequence, 1);
  assert_eq!(a.stream, b.stream);
  assert!(a.capture.is_none(), "references are opt-in");
}

#[tokio::test]
async fn subscription_starts_with_the_stream_status() {
  let opener = Arc::new(FakeOpener::default());
  let (service, _) = service_with(&opener, quick_linger());

  let mut events = subscribe(&service).await;
  let first = events.next().await.unwrap().unwrap();

  let Some(proto::subscribe_frames_response::Event::Status(status)) = first.event else {
    panic!("expected a status first, got {first:?}");
  };
  assert_eq!(status.state, proto::StreamState::Opening as i32);
  assert!(status.stream.is_some());
}

// ROOT CAUSE (design §1.3, latest-value slot):
//
// If a consumer is slower than the stream, a queue would deliver stale frames
// in order and grow without bound. The slot hands the consumer the newest
// frame and reports how many it skipped.
#[tokio::test]
async fn slow_subscriber_receives_the_newest_frame_and_the_skip_count() {
  let opener = Arc::new(FakeOpener::default());
  let (service, _) = service_with(&opener, quick_linger());
  let mut events = subscribe(&service).await;
  opener.deliver(1, Duration::ZERO);
  assert_eq!(next_frame(&mut events).await.time.unwrap().source_sequence, 1);

  for sequence in 2..=5 {
    opener.deliver(sequence, Duration::ZERO);
  }
  let frame = next_frame(&mut events).await;

  assert_eq!(frame.time.unwrap().source_sequence, 5);
  assert_eq!(frame.skipped_since_last, 3);
}

#[tokio::test]
async fn stream_frames_can_carry_capture_references_into_the_store() {
  let opener = Arc::new(FakeOpener::default());
  let (service, captures) = service_with(&opener, quick_linger());
  let mut events = service
    .subscribe_frames(Request::new(proto::SubscribeFramesRequest {
      stream: Some(window_target()),
      include_capture_ref: true,
      ..Default::default()
    }))
    .await
    .unwrap()
    .into_inner();
  opener.deliver(7, Duration::ZERO);

  let frame = next_frame(&mut events).await;
  let capture = frame.capture.expect("a capture reference");
  assert_eq!(capture.source, proto::CaptureSource::Stream as i32);
  assert_eq!(capture.frame_time.unwrap().source_sequence, 7);
  let stored = captures.get(&capture.r#ref.unwrap().capture_id).expect("the frame is in the capture store");
  assert_eq!(stored.image.get_pixel(0, 0)[0], 7);
}

#[tokio::test]
async fn stream_stops_after_its_last_subscriber_leaves_and_the_linger_expires() {
  let opener = Arc::new(FakeOpener::default());
  let (service, _) = service_with(&opener, quick_linger());
  let events = subscribe(&service).await;

  drop(events);

  let stopped = Arc::clone(&opener.stopped);
  wait_until(|| stopped.load(Ordering::SeqCst) == 1).await;
  assert!(service.capture_window(&fake_window(&opener), auv_driver::CaptureResolution::Native, None).await.is_err());
}

#[tokio::test]
async fn a_new_lease_during_the_linger_keeps_the_stream() {
  let opener = Arc::new(FakeOpener::default());
  let (service, _) = service_with(
    &opener,
    StreamOptions {
      linger: Duration::from_millis(100),
      ..StreamOptions::default()
    },
  );
  drop(subscribe(&service).await);
  let _second = subscribe(&service).await;

  tokio::time::sleep(Duration::from_millis(200)).await;

  assert_eq!(opener.opened.load(Ordering::SeqCst), 1);
  assert_eq!(opener.stopped.load(Ordering::SeqCst), 0);
}

// ROOT CAUSE:
//
// If a stream was released, leased again and released again within one
// linger, the first release's timer closed it early, before the second
// release's linger ran out.
#[tokio::test]
async fn each_release_restarts_the_linger() {
  let opener = Arc::new(FakeOpener::default());
  let (service, _) = service_with(
    &opener,
    StreamOptions {
      linger: Duration::from_millis(150),
      ..StreamOptions::default()
    },
  );
  drop(subscribe(&service).await);
  tokio::time::sleep(Duration::from_millis(100)).await;
  drop(subscribe(&service).await);

  // Past the first release's linger, inside the second's.
  tokio::time::sleep(Duration::from_millis(100)).await;
  assert_eq!(opener.stopped.load(Ordering::SeqCst), 0);
  let stopped = Arc::clone(&opener.stopped);
  wait_until(|| stopped.load(Ordering::SeqCst) == 1).await;
  assert_eq!(opener.opened.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn capture_window_returns_the_newest_fresh_stream_frame() {
  let opener = Arc::new(FakeOpener::default());
  let (service, captures) = service_with(&opener, quick_linger());
  let _events = subscribe(&service).await;
  opener.deliver(3, Duration::from_millis(5));

  let capture = service.capture_window(&fake_window(&opener), auv_driver::CaptureResolution::Native, None).await.unwrap();

  assert_eq!(capture.source, proto::CaptureSource::Stream as i32);
  assert_eq!(capture.frame_time.unwrap().source_sequence, 3);
  assert!(capture.stream.is_some());
  assert_eq!(capture.pixel_size.unwrap().width, 8);
  assert!(!capture.thumbhash.is_empty());
  let stored = captures.get(&capture.r#ref.unwrap().capture_id).unwrap();
  assert_eq!(stored.backend, "fake.stream");
}

#[tokio::test]
async fn capture_window_without_a_stream_names_why_it_is_one_shot() {
  let opener = Arc::new(FakeOpener::default());
  let (service, _) = service_with(&opener, quick_linger());

  let reason = service.capture_window(&fake_window(&opener), auv_driver::CaptureResolution::Native, None).await.unwrap_err();

  assert_eq!(reason, "no capture stream is open for this window");
}

#[tokio::test]
async fn capture_window_rejects_a_stale_stream_frame() {
  let opener = Arc::new(FakeOpener::default());
  let (service, _) = service_with(&opener, quick_linger());
  let _events = subscribe(&service).await;
  opener.deliver(1, Duration::from_millis(500));

  let reason = service.capture_window(&fake_window(&opener), auv_driver::CaptureResolution::Native, None).await.unwrap_err();

  assert!(reason.starts_with("the newest stream frame is 5"), "{reason}");
  // A caller can accept older frames explicitly.
  let capture =
    service.capture_window(&fake_window(&opener), auv_driver::CaptureResolution::Native, Some(Duration::from_secs(1))).await.unwrap();
  assert_eq!(capture.source, proto::CaptureSource::Stream as i32);
}

// ROOT CAUSE:
//
// ScreenCaptureKit sends no new frame while a window's content is unchanged,
// only `idle` status samples. If freshness only came from frames, a static
// window would always fall back to a one-shot capture.
#[tokio::test]
async fn an_unchanged_report_keeps_the_newest_frame_fresh() {
  let opener = Arc::new(FakeOpener::default());
  let (service, _) = service_with(&opener, quick_linger());
  let _events = subscribe(&service).await;
  opener.deliver(1, Duration::from_millis(500));

  opener.sink().unchanged(auv_driver::host_monotonic_ns());

  let capture = service.capture_window(&fake_window(&opener), auv_driver::CaptureResolution::Native, None).await.unwrap();
  assert_eq!(capture.frame_time.unwrap().source_sequence, 1);
}

#[tokio::test]
async fn capture_window_uses_only_a_stream_of_the_requested_resolution() {
  let opener = Arc::new(FakeOpener::default());
  let (service, _) = service_with(&opener, quick_linger());
  let _events = subscribe(&service).await;
  opener.deliver(1, Duration::ZERO);

  let reason = service.capture_window(&fake_window(&opener), auv_driver::CaptureResolution::Logical, None).await.unwrap_err();

  assert_eq!(reason, "no capture stream is open for this window");
}

#[tokio::test]
async fn a_lost_stream_ends_its_subscriptions_with_a_lost_status() {
  let opener = Arc::new(FakeOpener::default());
  let (service, _) = service_with(&opener, quick_linger());
  let mut events = subscribe(&service).await;
  opener.deliver(1, Duration::ZERO);
  next_frame(&mut events).await;

  opener.sink().interrupted(StreamInterruption::Lost {
    reason: "window closed".to_string(),
  });

  let event = events.next().await.unwrap().unwrap();
  let Some(proto::subscribe_frames_response::Event::Status(status)) = event.event else {
    panic!("expected a status, got {event:?}");
  };
  assert_eq!(status.state, proto::StreamState::Lost as i32);
  assert_eq!(status.reason, "window closed");
  assert!(events.next().await.is_none(), "the subscription ends");
  let reason = service.capture_window(&fake_window(&opener), auv_driver::CaptureResolution::Native, None).await.unwrap_err();
  assert!(reason.contains("was lost"), "{reason}");
}

async fn next_status(events: &mut FrameEvents) -> proto::StreamStatus {
  loop {
    let event = tokio::time::timeout(Duration::from_secs(2), events.next()).await.expect("a status event").expect("stream open").unwrap();
    if let Some(proto::subscribe_frames_response::Event::Status(status)) = event.event {
      return status;
    }
  }
}

// ROOT CAUSE:
//
// With the console display off, WGC keeps delivering frames paced by the DWM
// composition timer (T-172 §6). If a frame reset the state to live, the
// stream would never report that its display is off.
#[tokio::test]
async fn a_display_off_stream_stays_display_off_while_frames_arrive() {
  let opener = Arc::new(FakeOpener::default());
  let (service, _) = service_with(&opener, quick_linger());
  let mut events = subscribe(&service).await;
  opener.deliver(1, Duration::ZERO);
  next_frame(&mut events).await;

  opener.sink().interrupted(StreamInterruption::DisplayOff {
    reason: "the console display is off".to_string(),
  });
  let status = next_status(&mut events).await;
  assert_eq!(status.state, proto::StreamState::DisplayOff as i32);
  assert_eq!(status.reason, "the console display is off");

  opener.deliver(2, Duration::ZERO);
  assert_eq!(next_frame(&mut events).await.time.unwrap().source_sequence, 2);

  // The frame did not end the display-off state: the next status is the
  // resume, not a change back to live caused by the frame.
  opener.sink().resumed();
  assert_eq!(next_status(&mut events).await.state, proto::StreamState::Live as i32);
}

#[tokio::test]
async fn a_capture_on_a_display_off_stream_answers_from_the_stream() {
  let opener = Arc::new(FakeOpener::default());
  let (service, _) = service_with(&opener, quick_linger());
  let _events = subscribe(&service).await;
  opener.deliver(4, Duration::ZERO);
  opener.sink().interrupted(StreamInterruption::DisplayOff {
    reason: "the console display is off".to_string(),
  });

  let capture = service.capture_window(&fake_window(&opener), auv_driver::CaptureResolution::Native, None).await.unwrap();

  assert_eq!(capture.source, proto::CaptureSource::Stream as i32);
  assert_eq!(capture.frame_time.unwrap().source_sequence, 4);
}

#[tokio::test]
async fn a_resumed_suspension_without_a_frame_goes_back_to_live() {
  let opener = Arc::new(FakeOpener::default());
  let (service, _) = service_with(&opener, quick_linger());
  let mut events = subscribe(&service).await;
  opener.deliver(1, Duration::ZERO);
  next_frame(&mut events).await;
  opener.sink().interrupted(StreamInterruption::Suspended {
    reason: "the window is minimized".to_string(),
  });
  assert_eq!(next_status(&mut events).await.state, proto::StreamState::Suspended as i32);
  let reason =
    service.capture_window(&fake_window(&opener), auv_driver::CaptureResolution::Native, Some(Duration::from_secs(5))).await.unwrap_err();
  assert!(reason.contains("suspended"), "{reason}");

  opener.sink().resumed();

  assert_eq!(next_status(&mut events).await.state, proto::StreamState::Live as i32);
  let capture =
    service.capture_window(&fake_window(&opener), auv_driver::CaptureResolution::Native, Some(Duration::from_secs(5))).await.unwrap();
  assert_eq!(capture.frame_time.unwrap().source_sequence, 1);
}

#[tokio::test]
async fn a_lost_stream_is_not_revived_by_a_late_interruption_or_resume() {
  let opener = Arc::new(FakeOpener::default());
  let (service, _) = service_with(&opener, quick_linger());
  let _events = subscribe(&service).await;
  opener.deliver(1, Duration::ZERO);
  opener.sink().interrupted(StreamInterruption::Lost {
    reason: "window closed".to_string(),
  });

  opener.sink().interrupted(StreamInterruption::DisplayOff {
    reason: "the console display is off".to_string(),
  });
  opener.sink().resumed();
  opener.deliver(2, Duration::ZERO);

  let reason = service.capture_window(&fake_window(&opener), auv_driver::CaptureResolution::Native, None).await.unwrap_err();
  assert!(reason.contains("was lost: window closed"), "{reason}");
}

#[tokio::test]
async fn explicit_lease_holds_the_stream_until_closed() {
  let opener = Arc::new(FakeOpener::default());
  let (service, _) = service_with(&opener, quick_linger());
  let opened = service
    .open_capture_stream(Request::new(proto::OpenCaptureStreamRequest {
      target: window_target().selector.and_then(|selector| match selector {
        proto::stream_selector::Selector::Target(target) => Some(target),
        proto::stream_selector::Selector::Lease(_) => None,
      }),
      ..Default::default()
    }))
    .await
    .unwrap()
    .into_inner();
  // Longer than the linger: only the explicit lease keeps the stream open.
  tokio::time::sleep(Duration::from_millis(60)).await;
  opener.deliver(1, Duration::ZERO);
  assert_eq!(opener.stopped.load(Ordering::SeqCst), 0);
  assert!(service.capture_window(&fake_window(&opener), auv_driver::CaptureResolution::Native, None).await.is_ok());

  // A subscription can join the explicit lease's stream.
  let mut events = service
    .subscribe_frames(Request::new(proto::SubscribeFramesRequest {
      stream: Some(proto::StreamSelector {
        selector: Some(proto::stream_selector::Selector::Lease(opened.lease.clone().unwrap())),
      }),
      ..Default::default()
    }))
    .await
    .unwrap()
    .into_inner();
  assert_eq!(next_frame(&mut events).await.time.unwrap().source_sequence, 1);
  drop(events);

  service
    .close_capture_stream(Request::new(proto::CloseCaptureStreamRequest {
      lease: opened.lease.clone(),
    }))
    .await
    .unwrap();

  let stopped = Arc::clone(&opener.stopped);
  wait_until(|| stopped.load(Ordering::SeqCst) == 1).await;
  let closed_again = service
    .close_capture_stream(Request::new(proto::CloseCaptureStreamRequest {
      lease: opened.lease,
    }))
    .await
    .unwrap_err();
  assert_eq!(closed_again.code(), Code::NotFound);
}

#[tokio::test]
async fn open_rejects_more_streams_than_the_runner_cap() {
  let opener = Arc::new(FakeOpener::default());
  let (service, _) = service_with(
    &opener,
    StreamOptions {
      max_streams: 1,
      ..quick_linger()
    },
  );
  let _first = subscribe(&service).await;

  let error = service
    .subscribe_frames(Request::new(proto::SubscribeFramesRequest {
      stream: Some(window_target()),
      profile: Some(proto::StreamProfile {
        resolution: proto::CaptureResolution::Logical as i32,
        max_fps: 0,
      }),
      ..Default::default()
    }))
    .await
    .err()
    .expect("a second stream is refused");

  assert_eq!(error.code(), Code::ResourceExhausted);
}

fn display_target() -> proto::StreamSelector {
  proto::StreamSelector {
    selector: Some(proto::stream_selector::Selector::Target(proto::CaptureTarget {
      target: Some(proto::capture_target::Target::Display(proto::DisplayCaptureTarget::default())),
    })),
  }
}

async fn subscribe_to(service: &Service, stream: proto::StreamSelector) -> Result<FrameEvents, Status> {
  service
    .subscribe_frames(Request::new(proto::SubscribeFramesRequest {
      stream: Some(stream),
      ..Default::default()
    }))
    .await
    .map(|response| response.into_inner())
}

#[tokio::test]
async fn display_targets_open_one_shared_display_stream() {
  let opener = Arc::new(FakeOpener::default());
  let (service, _) = service_with(&opener, quick_linger());

  let mut first = subscribe_to(&service, display_target()).await.expect("display stream opens");
  let _second = subscribe_to(&service, display_target()).await.expect("display stream is shared");
  opener.deliver(1, Duration::ZERO);

  assert_eq!(next_frame(&mut first).await.time.unwrap().source_sequence, 1);
  assert_eq!(opener.opened.load(Ordering::SeqCst), 1);
  assert_eq!(*opener.targets.lock().unwrap(), ["display:primary"]);
}

#[tokio::test]
async fn window_and_display_streams_are_separate_streams() {
  let opener = Arc::new(FakeOpener::default());
  let (service, _) = service_with(&opener, quick_linger());

  let _window = subscribe_to(&service, window_target()).await.expect("window stream opens");
  let _display = subscribe_to(&service, display_target()).await.expect("display stream opens");

  assert_eq!(*opener.targets.lock().unwrap(), [format!("window:{WINDOW_ID}"), "display:primary".to_string()]);
}

#[tokio::test]
async fn display_streams_are_unimplemented_where_the_platform_has_none() {
  let opener = Arc::new(FakeOpener {
    no_display_streams: true,
    ..FakeOpener::default()
  });
  let (service, _) = service_with(&opener, quick_linger());

  let error = subscribe_to(&service, display_target()).await.err().expect("display streams are refused");

  assert_eq!(error.code(), Code::Unimplemented);
  assert_eq!(opener.opened.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn region_targets_are_not_streamed() {
  let opener = Arc::new(FakeOpener::default());
  let (service, _) = service_with(&opener, quick_linger());

  let error = subscribe_to(
    &service,
    proto::StreamSelector {
      selector: Some(proto::stream_selector::Selector::Target(proto::CaptureTarget {
        target: Some(proto::capture_target::Target::Region(proto::RegionCaptureTarget::default())),
      })),
    },
  )
  .await
  .err()
  .expect("region streams are refused");

  assert_eq!(error.code(), Code::Unimplemented);
  assert_eq!(opener.opened.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn capture_display_returns_the_newest_fresh_display_stream_frame() {
  let opener = Arc::new(FakeOpener::default());
  let (service, _) = service_with(&opener, quick_linger());
  let _events = subscribe_to(&service, display_target()).await.expect("display stream opens");
  opener.deliver(5, Duration::from_millis(5));

  let (display, capture) = service.capture_display(None, auv_driver::CaptureResolution::Native, None).await.expect("stream capture");

  assert_eq!(display.id, "primary");
  assert_eq!(capture.source, proto::CaptureSource::Stream as i32);
  assert_eq!(capture.frame_time.unwrap().source_sequence, 5);
}

#[tokio::test]
async fn capture_display_without_a_display_stream_skips_resolving_the_display() {
  let opener = Arc::new(FakeOpener::default());
  let (service, _) = service_with(&opener, quick_linger());
  // A window stream does not answer display captures.
  let _events = subscribe(&service).await;
  opener.deliver(1, Duration::ZERO);

  let reason = service.capture_display(None, auv_driver::CaptureResolution::Native, None).await.unwrap_err();

  assert_eq!(reason, "no capture stream is open for this display");
  assert_eq!(opener.display_resolutions.load(Ordering::SeqCst), 0);
}
