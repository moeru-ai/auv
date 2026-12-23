use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use auv_api_proto::auv::api::driver::v1 as proto;
use auv_driver::{
  CaptureStream, CaptureStreamCapability, FramePixels, FrameSink, FrameTime, SourceTimeKind, StreamConfig, StreamFrame, StreamInterruption,
};
use tokio::sync::watch;
use tokio_stream::StreamExt as _;
use tonic::{Code, Request, Status};

use super::super::capture_store::{CaptureStore, CaptureStoreOptions};
use super::super::capture_stream::{StreamAnswer, StreamDriver, StreamOptions};
use super::*;

const WINDOW_ID: &str = "4242";

/// The OS boundary: a fake driver session that records opens and stops and
/// hands tests the sinks.
struct FakeDriver {
  opened: AtomicUsize,
  /// Stops so far; tests wait on it instead of polling.
  stopped: Arc<watch::Sender<usize>>,
  sinks: Mutex<Vec<Arc<dyn FrameSink>>>,
  /// Makes display streams fail, as a platform without them would.
  no_display_streams: bool,
  /// Display resolutions, so tests can prove a capture skipped it.
  display_resolutions: AtomicUsize,
  /// What each open was for (`window:<id>` / `display:<id>`).
  targets: Mutex<Vec<String>>,
  /// When set, an open blocks until the test sends on the gate, or fails
  /// when the test sends `Err`.
  gate: Option<Mutex<std::sync::mpsc::Receiver<Result<(), String>>>>,
  /// Opens that have entered the driver, including ones held at the gate.
  entered: watch::Sender<usize>,
}

impl Default for FakeDriver {
  fn default() -> Self {
    Self {
      opened: AtomicUsize::new(0),
      stopped: Arc::new(watch::channel(0).0),
      sinks: Mutex::new(Vec::new()),
      no_display_streams: false,
      display_resolutions: AtomicUsize::new(0),
      targets: Mutex::new(Vec::new()),
      gate: None,
      entered: watch::channel(0).0,
    }
  }
}

impl FakeDriver {
  /// A driver whose opens wait at a gate the returned sender opens.
  fn gated() -> (Self, std::sync::mpsc::Sender<Result<(), String>>) {
    let (release, gate) = std::sync::mpsc::channel();
    (
      Self {
        gate: Some(Mutex::new(gate)),
        ..Self::default()
      },
      release,
    )
  }

  fn sink(&self) -> Arc<dyn FrameSink> {
    Arc::clone(self.sinks.lock().unwrap().last().expect("a stream was opened"))
  }

  /// Delivers frame `sequence` that arrived `age` ago.
  fn deliver(&self, sequence: u64, age: Duration) {
    self.sink().frame(frame(sequence, auv_driver::host_monotonic_ns() - age.as_nanos() as i64));
  }

  fn stops(&self) -> usize {
    *self.stopped.borrow()
  }

  async fn wait_for_stops(&self, count: usize) {
    self.stopped.subscribe().wait_for(|stops| *stops >= count).await.unwrap();
  }

  async fn wait_for_entered(&self, count: usize) {
    self.entered.subscribe().wait_for(|entered| *entered >= count).await.unwrap();
  }

  fn open(&self, key: String, sink: Arc<dyn FrameSink>) -> auv_driver::DriverResult<Box<dyn CaptureStream>> {
    self.entered.send_modify(|entered| *entered += 1);
    if let Some(gate) = &self.gate {
      let released = gate.lock().unwrap().recv().expect("the test releases the gate");
      released.map_err(|message| auv_driver::DriverError::Backend { message })?;
    }
    self.targets.lock().unwrap().push(key);
    self.opened.fetch_add(1, Ordering::SeqCst);
    self.sinks.lock().unwrap().push(sink);
    Ok(Box::new(FakeStream {
      stopped: Arc::clone(&self.stopped),
    }))
  }
}

impl CaptureStreamCapability for FakeDriver {
  fn open_window_stream(
    &self,
    window: &auv_driver::Window,
    _: StreamConfig,
    sink: Arc<dyn FrameSink>,
  ) -> auv_driver::DriverResult<Box<dyn CaptureStream>> {
    self.open(format!("window:{}", window.reference.id), sink)
  }

  fn open_display_stream(
    &self,
    display: &auv_driver::Display,
    _: StreamConfig,
    sink: Arc<dyn FrameSink>,
  ) -> auv_driver::DriverResult<Box<dyn CaptureStream>> {
    if self.no_display_streams {
      return Err(auv_driver::DriverError::unsupported("display capture stream"));
    }
    self.open(format!("display:{}", display.id), sink)
  }
}

impl StreamDriver for FakeDriver {
  fn resolve_window(&self, window_id: &str) -> auv_driver::DriverResult<auv_driver::Window> {
    Ok(auv_driver::Window {
      reference: auv_driver::WindowRef {
        id: window_id.to_string(),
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

  fn resolve_display(&self, selector: Option<&str>) -> auv_driver::DriverResult<auv_driver::Display> {
    self.display_resolutions.fetch_add(1, Ordering::SeqCst);
    Ok(auv_driver::Display {
      id: selector.unwrap_or("primary").to_string(),
      name: None,
      frame: auv_driver::Rect::new(0.0, 0.0, 8.0, 4.0),
      coordinate_space: auv_driver::CoordinateSpace::Screen,
      scale_factor: 1.0,
      is_primary: true,
      is_builtin: None,
    })
  }
}

struct FakeStream {
  stopped: Arc<watch::Sender<usize>>,
}

impl CaptureStream for FakeStream {
  fn stop(&mut self) -> auv_driver::DriverResult<()> {
    self.stopped.send_modify(|stops| *stops += 1);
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

fn service_with(driver: &Arc<FakeDriver>, options: StreamOptions) -> (Service, CaptureStore) {
  let captures = CaptureStore::new(CaptureStoreOptions::default());
  let service = Service::new(Arc::clone(driver) as Arc<dyn StreamDriver>, options, captures.clone());
  (service, captures)
}

fn quick_linger() -> StreamOptions {
  StreamOptions {
    linger: Duration::from_millis(20),
    ..StreamOptions::default()
  }
}

fn window_capture_target() -> proto::CaptureTarget {
  proto::CaptureTarget {
    target: Some(proto::capture_target::Target::Window(proto::WindowRef {
      window_id: WINDOW_ID.to_string(),
    })),
  }
}

fn window_target() -> proto::StreamSelector {
  proto::StreamSelector {
    selector: Some(proto::stream_selector::Selector::Target(window_capture_target())),
  }
}

fn fake_window(driver: &FakeDriver) -> auv_driver::Window {
  driver.resolve_window(WINDOW_ID).unwrap()
}

async fn capture_window(service: &Service, driver: &FakeDriver, max_age: Option<Duration>) -> StreamAnswer<proto::CapturedFrame> {
  service.capture_window(&fake_window(driver), auv_driver::CaptureResolution::Native, max_age).await
}

/// The frame of a capture the test expects the stream to answer.
fn streamed<T: std::fmt::Debug>(answer: StreamAnswer<T>) -> T {
  match answer {
    StreamAnswer::Frame(frame) => frame,
    other => panic!("expected a stream frame, got {other:?}"),
  }
}

/// The fallback of a capture the test expects an open stream to refuse.
fn refused<T: std::fmt::Debug>(answer: StreamAnswer<T>) -> proto::StreamFallback {
  match answer {
    StreamAnswer::Fallback(fallback) => fallback,
    other => panic!("expected a stream fallback, got {other:?}"),
  }
}

fn cause(fallback: &proto::StreamFallback) -> proto::StreamFallbackCause {
  proto::StreamFallbackCause::try_from(fallback.cause).unwrap()
}

async fn subscribe(service: &Service) -> FrameEvents {
  subscribe_to(service, window_target()).await.unwrap()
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

async fn open_lease(service: &Service, idle_timeout: Option<Duration>) -> proto::OpenCaptureStreamResponse {
  service
    .open_capture_stream(Request::new(proto::OpenCaptureStreamRequest {
      target: Some(window_capture_target()),
      idle_timeout: idle_timeout.map(|timeout| timeout.try_into().unwrap()),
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

async fn next_status(events: &mut FrameEvents) -> proto::StreamStatus {
  loop {
    let event = tokio::time::timeout(Duration::from_secs(2), events.next()).await.expect("a status event").expect("stream open").unwrap();
    if let Some(proto::subscribe_frames_response::Event::Status(status)) = event.event {
      return status;
    }
  }
}

#[tokio::test]
async fn two_subscriptions_on_one_window_share_one_os_stream() {
  let driver = Arc::new(FakeDriver::default());
  let (service, _) = service_with(&driver, quick_linger());

  let mut first = subscribe(&service).await;
  let mut second = subscribe(&service).await;
  driver.deliver(1, Duration::ZERO);

  assert_eq!(driver.opened.load(Ordering::SeqCst), 1);
  let (a, b) = (next_frame(&mut first).await, next_frame(&mut second).await);
  assert_eq!(a.time.unwrap().source_sequence, 1);
  assert_eq!(b.time.unwrap().source_sequence, 1);
  assert_eq!(a.stream, b.stream);
  assert!(a.capture.is_none(), "references are opt-in");
}

#[tokio::test]
async fn subscription_starts_with_the_stream_status() {
  let driver = Arc::new(FakeDriver::default());
  let (service, _) = service_with(&driver, quick_linger());

  let mut events = subscribe(&service).await;
  let first = events.next().await.unwrap().unwrap();

  let Some(proto::subscribe_frames_response::Event::Status(status)) = first.event else {
    panic!("expected a status first, got {first:?}");
  };
  assert_eq!(status.state, proto::StreamState::Opening as i32);
  assert!(status.stream.is_some());
}

// ROOT CAUSE (latest-value slot):
//
// If a consumer is slower than the stream, a queue would deliver stale frames
// in order and grow without bound. The slot hands the consumer the newest
// frame and reports how many it skipped.
#[tokio::test]
async fn slow_subscriber_receives_the_newest_frame_and_the_skip_count() {
  let driver = Arc::new(FakeDriver::default());
  let (service, _) = service_with(&driver, quick_linger());
  let mut events = subscribe(&service).await;
  driver.deliver(1, Duration::ZERO);
  assert_eq!(next_frame(&mut events).await.time.unwrap().source_sequence, 1);

  for sequence in 2..=5 {
    driver.deliver(sequence, Duration::ZERO);
  }
  let frame = next_frame(&mut events).await;

  assert_eq!(frame.time.unwrap().source_sequence, 5);
  assert_eq!(frame.skipped_since_last, 3);
}

#[tokio::test]
async fn stream_frames_can_carry_capture_references_into_the_store() {
  let driver = Arc::new(FakeDriver::default());
  let (service, captures) = service_with(&driver, quick_linger());
  let mut events = service
    .subscribe_frames(Request::new(proto::SubscribeFramesRequest {
      stream: Some(window_target()),
      include_capture_ref: true,
      ..Default::default()
    }))
    .await
    .unwrap()
    .into_inner();
  driver.deliver(7, Duration::ZERO);

  let frame = next_frame(&mut events).await;
  let capture = frame.capture.expect("a capture reference");
  assert_eq!(capture.source, proto::CaptureSource::Stream as i32);
  assert_eq!(capture.frame_time.unwrap().source_sequence, 7);
  let stored = captures.get(&capture.r#ref.unwrap().capture_id).expect("the frame is in the capture store");
  assert_eq!(stored.image.get_pixel(0, 0)[0], 7);
}

#[tokio::test(start_paused = true)]
async fn stream_stops_after_its_last_subscriber_leaves_and_the_linger_expires() {
  let driver = Arc::new(FakeDriver::default());
  let (service, _) = service_with(&driver, quick_linger());
  let events = subscribe(&service).await;

  drop(events);

  driver.wait_for_stops(1).await;
  assert_eq!(capture_window(&service, &driver, None).await, StreamAnswer::NoStream);
}

#[tokio::test(start_paused = true)]
async fn a_new_lease_during_the_linger_keeps_the_stream() {
  let driver = Arc::new(FakeDriver::default());
  let (service, _) = service_with(
    &driver,
    StreamOptions {
      linger: Duration::from_millis(100),
      ..StreamOptions::default()
    },
  );
  drop(subscribe(&service).await);
  let _second = subscribe(&service).await;

  tokio::time::sleep(Duration::from_millis(200)).await;

  assert_eq!(driver.opened.load(Ordering::SeqCst), 1);
  assert_eq!(driver.stops(), 0);
}

// ROOT CAUSE:
//
// If a stream was released, leased again and released again within one
// linger, the first release's timer closed it early, before the second
// release's linger ran out.
#[tokio::test(start_paused = true)]
async fn each_release_restarts_the_linger() {
  let driver = Arc::new(FakeDriver::default());
  let (service, _) = service_with(
    &driver,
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
  assert_eq!(driver.stops(), 0);
  driver.wait_for_stops(1).await;
  assert_eq!(driver.opened.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn capture_window_returns_the_newest_fresh_stream_frame() {
  let driver = Arc::new(FakeDriver::default());
  let (service, captures) = service_with(&driver, quick_linger());
  let _events = subscribe(&service).await;
  driver.deliver(3, Duration::from_millis(5));

  let capture = streamed(capture_window(&service, &driver, None).await);

  assert_eq!(capture.source, proto::CaptureSource::Stream as i32);
  assert_eq!(capture.frame_time.unwrap().source_sequence, 3);
  assert!(capture.stream.is_some());
  assert!(capture.stream_fallback.is_none());
  assert_eq!(capture.pixel_size.unwrap().width, 8);
  assert!(!capture.thumbhash.is_empty());
  let stored = captures.get(&capture.r#ref.unwrap().capture_id).unwrap();
  assert_eq!(stored.backend, "fake.stream");
}

#[tokio::test]
async fn capture_window_without_a_stream_reports_no_fallback() {
  let driver = Arc::new(FakeDriver::default());
  let (service, _) = service_with(&driver, quick_linger());

  // No open stream is the ordinary one-shot case, not a fallback.
  assert_eq!(capture_window(&service, &driver, None).await, StreamAnswer::NoStream);
}

#[tokio::test]
async fn capture_window_rejects_a_stale_stream_frame() {
  let driver = Arc::new(FakeDriver::default());
  let (service, _) = service_with(&driver, quick_linger());
  let _events = subscribe(&service).await;
  driver.deliver(1, Duration::from_millis(500));

  let fallback = refused(capture_window(&service, &driver, None).await);

  assert_eq!(cause(&fallback), proto::StreamFallbackCause::StaleFrame);
  assert!(fallback.detail.starts_with("the newest stream frame is 5"), "{}", fallback.detail);
  // A caller can accept older frames explicitly.
  let capture = streamed(capture_window(&service, &driver, Some(Duration::from_secs(1))).await);
  assert_eq!(capture.source, proto::CaptureSource::Stream as i32);
}

// ROOT CAUSE:
//
// ScreenCaptureKit sends no new frame while a window's content is unchanged,
// only `idle` status samples. If freshness only came from frames, a static
// window would always fall back to a one-shot capture.
#[tokio::test]
async fn an_unchanged_report_keeps_the_newest_frame_fresh() {
  let driver = Arc::new(FakeDriver::default());
  let (service, _) = service_with(&driver, quick_linger());
  let _events = subscribe(&service).await;
  driver.deliver(1, Duration::from_millis(500));

  driver.sink().unchanged(auv_driver::host_monotonic_ns());

  let capture = streamed(capture_window(&service, &driver, None).await);
  assert_eq!(capture.frame_time.unwrap().source_sequence, 1);
}

#[tokio::test]
async fn capture_window_uses_only_a_stream_of_the_requested_resolution() {
  let driver = Arc::new(FakeDriver::default());
  let (service, _) = service_with(&driver, quick_linger());
  let _events = subscribe(&service).await;
  driver.deliver(1, Duration::ZERO);

  let capture = service.capture_window(&fake_window(&driver), auv_driver::CaptureResolution::Logical, None).await;

  assert_eq!(capture, StreamAnswer::NoStream);
}

#[tokio::test]
async fn a_lost_stream_ends_its_subscriptions_with_a_lost_status() {
  let driver = Arc::new(FakeDriver::default());
  let (service, _) = service_with(&driver, quick_linger());
  let mut events = subscribe(&service).await;
  driver.deliver(1, Duration::ZERO);
  next_frame(&mut events).await;

  driver.sink().interrupted(StreamInterruption::Lost {
    reason: "window closed".to_string(),
  });

  let event = events.next().await.unwrap().unwrap();
  let Some(proto::subscribe_frames_response::Event::Status(status)) = event.event else {
    panic!("expected a status, got {event:?}");
  };
  assert_eq!(status.state, proto::StreamState::Lost as i32);
  assert_eq!(status.reason, "window closed");
  assert!(events.next().await.is_none(), "the subscription ends");
  let fallback = refused(capture_window(&service, &driver, None).await);
  assert_eq!(cause(&fallback), proto::StreamFallbackCause::Lost);
  assert!(fallback.detail.contains("was lost"), "{}", fallback.detail);
}

#[tokio::test]
async fn a_lost_stream_is_replaced_by_the_next_acquire() {
  let driver = Arc::new(FakeDriver::default());
  let (service, _) = service_with(&driver, quick_linger());
  let _events = subscribe(&service).await;
  driver.sink().interrupted(StreamInterruption::Lost {
    reason: "window closed".to_string(),
  });

  let mut events = subscribe(&service).await;
  driver.deliver(1, Duration::ZERO);

  assert_eq!(driver.opened.load(Ordering::SeqCst), 2);
  assert_eq!(next_frame(&mut events).await.time.unwrap().source_sequence, 1);
  driver.wait_for_stops(1).await;
}

// ROOT CAUSE:
//
// With the console display off, WGC keeps delivering frames paced by the DWM
// composition timer. If a frame reset the state to live, the stream would
// never report that its display is off.
#[tokio::test]
async fn a_display_off_stream_stays_display_off_while_frames_arrive() {
  let driver = Arc::new(FakeDriver::default());
  let (service, _) = service_with(&driver, quick_linger());
  let mut events = subscribe(&service).await;
  driver.deliver(1, Duration::ZERO);
  next_frame(&mut events).await;

  driver.sink().interrupted(StreamInterruption::DisplayOff {
    reason: "the console display is off".to_string(),
  });
  let status = next_status(&mut events).await;
  assert_eq!(status.state, proto::StreamState::DisplayOff as i32);
  assert_eq!(status.reason, "the console display is off");

  driver.deliver(2, Duration::ZERO);
  assert_eq!(next_frame(&mut events).await.time.unwrap().source_sequence, 2);

  // The frame did not end the display-off state: the next status is the
  // resume, not a change back to live caused by the frame.
  driver.sink().resumed();
  assert_eq!(next_status(&mut events).await.state, proto::StreamState::Live as i32);
}

#[tokio::test]
async fn a_capture_on_a_display_off_stream_answers_from_the_stream() {
  let driver = Arc::new(FakeDriver::default());
  let (service, _) = service_with(&driver, quick_linger());
  let _events = subscribe(&service).await;
  driver.deliver(4, Duration::ZERO);
  driver.sink().interrupted(StreamInterruption::DisplayOff {
    reason: "the console display is off".to_string(),
  });

  let capture = streamed(capture_window(&service, &driver, None).await);

  assert_eq!(capture.source, proto::CaptureSource::Stream as i32);
  assert_eq!(capture.frame_time.unwrap().source_sequence, 4);
}

#[tokio::test]
async fn a_resumed_suspension_without_a_frame_goes_back_to_live() {
  let driver = Arc::new(FakeDriver::default());
  let (service, _) = service_with(&driver, quick_linger());
  let mut events = subscribe(&service).await;
  driver.deliver(1, Duration::ZERO);
  next_frame(&mut events).await;
  driver.sink().interrupted(StreamInterruption::Suspended {
    reason: "the window is minimized".to_string(),
  });
  assert_eq!(next_status(&mut events).await.state, proto::StreamState::Suspended as i32);
  let fallback = refused(capture_window(&service, &driver, Some(Duration::from_secs(5))).await);
  assert_eq!(cause(&fallback), proto::StreamFallbackCause::Suspended);

  driver.sink().resumed();

  assert_eq!(next_status(&mut events).await.state, proto::StreamState::Live as i32);
  let capture = streamed(capture_window(&service, &driver, Some(Duration::from_secs(5))).await);
  assert_eq!(capture.frame_time.unwrap().source_sequence, 1);
}

#[tokio::test]
async fn a_lost_stream_is_not_revived_by_a_late_interruption_or_resume() {
  let driver = Arc::new(FakeDriver::default());
  let (service, _) = service_with(&driver, quick_linger());
  let _events = subscribe(&service).await;
  driver.deliver(1, Duration::ZERO);
  driver.sink().interrupted(StreamInterruption::Lost {
    reason: "window closed".to_string(),
  });

  driver.sink().interrupted(StreamInterruption::DisplayOff {
    reason: "the console display is off".to_string(),
  });
  driver.sink().resumed();
  driver.deliver(2, Duration::ZERO);

  let fallback = refused(capture_window(&service, &driver, None).await);
  assert!(fallback.detail.contains("was lost: window closed"), "{}", fallback.detail);
}

#[tokio::test(start_paused = true)]
async fn explicit_lease_holds_the_stream_until_closed() {
  let driver = Arc::new(FakeDriver::default());
  let (service, _) = service_with(&driver, quick_linger());
  let opened = open_lease(&service, None).await;
  // Longer than the linger: only the explicit lease keeps the stream open.
  tokio::time::sleep(Duration::from_millis(60)).await;
  driver.deliver(1, Duration::ZERO);
  assert_eq!(driver.stops(), 0);
  assert!(matches!(capture_window(&service, &driver, None).await, StreamAnswer::Frame(_)));

  // A subscription can join the explicit lease's stream.
  let mut events = subscribe_to(
    &service,
    proto::StreamSelector {
      selector: Some(proto::stream_selector::Selector::Lease(opened.lease.clone().unwrap())),
    },
  )
  .await
  .unwrap();
  assert_eq!(next_frame(&mut events).await.time.unwrap().source_sequence, 1);
  drop(events);

  service
    .close_capture_stream(Request::new(proto::CloseCaptureStreamRequest {
      lease: opened.lease.clone(),
    }))
    .await
    .unwrap();

  driver.wait_for_stops(1).await;
  let closed_again = service
    .close_capture_stream(Request::new(proto::CloseCaptureStreamRequest {
      lease: opened.lease,
    }))
    .await
    .unwrap_err();
  assert_eq!(closed_again.code(), Code::NotFound);
}

#[tokio::test(start_paused = true)]
async fn an_idle_explicit_lease_expires_and_releases_the_stream() {
  let driver = Arc::new(FakeDriver::default());
  let (service, _) = service_with(&driver, quick_linger());
  let opened = open_lease(&service, Some(Duration::from_secs(5))).await;

  tokio::time::sleep(Duration::from_secs(4)).await;
  assert_eq!(driver.stops(), 0, "the lease has not expired yet");
  driver.wait_for_stops(1).await;

  let expired = subscribe_to(
    &service,
    proto::StreamSelector {
      selector: Some(proto::stream_selector::Selector::Lease(opened.lease.unwrap())),
    },
  )
  .await
  .err()
  .expect("the expired lease is gone");
  assert_eq!(expired.code(), Code::NotFound);
}

// ROOT CAUSE:
//
// If a client sent a huge `idle_timeout`, the expiry task computed the
// lease deadline as `last_used + idle_timeout`, which overflowed `Instant`
// and panicked while it held the leases mutex.
//
// Before the fix, the panic poisoned the mutex, so every later lease or
// stream capture on that Runner panicked too. The fix rejects a timeout
// above the documented maximum at the request boundary and computes
// deadlines with checked arithmetic, so no lease value can panic under the
// lock.
#[tokio::test(start_paused = true)]
async fn a_huge_idle_timeout_neither_panics_nor_poisons_the_leases() {
  let driver = Arc::new(FakeDriver::default());
  let (service, _) = service_with(&driver, quick_linger());
  let huge = prost_types::Duration {
    seconds: i64::MAX,
    nanos: 0,
  };
  let refused = service
    .open_capture_stream(Request::new(proto::OpenCaptureStreamRequest {
      target: Some(window_capture_target()),
      idle_timeout: Some(huge),
      ..Default::default()
    }))
    .await
    .unwrap_err();
  assert_eq!(refused.code(), Code::InvalidArgument);
  assert!(refused.message().contains("at most"), "{}", refused.message());

  // A lease that bypasses the boundary still cannot panic the expiry task.
  let lease = service.open(window_capture_target(), None).await.unwrap();
  service.leases.insert(lease, Duration::MAX);
  tokio::task::yield_now().await;

  let opened = open_lease(&service, Some(Duration::from_secs(5))).await;
  driver.deliver(1, Duration::ZERO);
  assert!(matches!(capture_window(&service, &driver, None).await, StreamAnswer::Frame(_)));
  service
    .close_capture_stream(Request::new(proto::CloseCaptureStreamRequest {
      lease: opened.lease,
    }))
    .await
    .unwrap();
}

#[tokio::test]
async fn open_rejects_more_streams_than_the_runner_cap() {
  let driver = Arc::new(FakeDriver::default());
  let (service, _) = service_with(
    &driver,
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
        max_fps: None,
      }),
      ..Default::default()
    }))
    .await
    .err()
    .expect("a second stream is refused");

  assert_eq!(error.code(), Code::ResourceExhausted);
}

#[tokio::test]
async fn open_rejects_a_zero_profile_frame_rate() {
  let driver = Arc::new(FakeDriver::default());
  let (service, _) = service_with(&driver, quick_linger());

  let error = service
    .subscribe_frames(Request::new(proto::SubscribeFramesRequest {
      stream: Some(window_target()),
      profile: Some(proto::StreamProfile {
        max_fps: Some(0),
        ..Default::default()
      }),
      ..Default::default()
    }))
    .await
    .err()
    .expect("a zero frame rate is refused");

  assert_eq!(error.code(), Code::InvalidArgument);
  assert_eq!(driver.opened.load(Ordering::SeqCst), 0);
}

// ROOT CAUSE:
//
// If the registry lock was held across the OS open, which takes hundreds of
// milliseconds on ScreenCaptureKit or the ScreenCast portal, every window and
// display capture on the Runner waited for that open, because captures look
// up the registry first.
//
// Before the fix, `acquire` awaited the open while holding the registry lock.
// The fix keeps an `Opening` entry in the registry and releases the lock, so
// a capture during the open answers at once with a fallback.
#[tokio::test]
async fn a_capture_is_not_blocked_by_a_slow_stream_open() {
  let (driver, release) = FakeDriver::gated();
  let driver = Arc::new(driver);
  let (service, _) = service_with(&driver, quick_linger());
  let opening = tokio::spawn({
    let service = service.clone();
    async move { subscribe(&service).await }
  });
  driver.wait_for_entered(1).await;

  let fallback = refused(
    tokio::time::timeout(Duration::from_secs(5), capture_window(&service, &driver, None))
      .await
      .expect("the capture does not wait for the open"),
  );
  let display = tokio::time::timeout(Duration::from_secs(5), service.capture_display(None, auv_driver::CaptureResolution::Native, None))
    .await
    .expect("display captures do not wait either");

  assert_eq!(cause(&fallback), proto::StreamFallbackCause::NoFrame);
  assert_eq!(fallback.detail, "the window's capture stream is still opening");
  assert_eq!(display, StreamAnswer::NoStream);
  release.send(Ok(())).unwrap();
  let mut events = opening.await.unwrap();
  driver.deliver(1, Duration::ZERO);
  assert_eq!(next_frame(&mut events).await.time.unwrap().source_sequence, 1);
}

#[tokio::test]
async fn concurrent_acquirers_share_one_slow_open() {
  let (driver, release) = FakeDriver::gated();
  let driver = Arc::new(driver);
  let (service, _) = service_with(&driver, quick_linger());
  // The current-thread runtime polls the spawned acquirers in order before
  // the first open reaches the driver, so the second joins the opening entry.
  let first = tokio::spawn({
    let service = service.clone();
    async move { subscribe(&service).await }
  });
  let second = tokio::spawn({
    let service = service.clone();
    async move { subscribe(&service).await }
  });
  // An open of another target is not serialized behind the first.
  let other = tokio::spawn({
    let service = service.clone();
    async move { subscribe_to(&service, display_target()).await }
  });
  driver.wait_for_entered(2).await;

  release.send(Ok(())).unwrap();
  release.send(Ok(())).unwrap();
  let (mut first, mut second) = (first.await.unwrap(), second.await.unwrap());
  let _other = other.await.unwrap().expect("the display stream opens");

  assert_eq!(*driver.entered.borrow(), 2, "one open per target");
  let window_sink = {
    let targets = driver.targets.lock().unwrap();
    let index = targets.iter().position(|target| target == &format!("window:{WINDOW_ID}")).unwrap();
    Arc::clone(&driver.sinks.lock().unwrap()[index])
  };
  window_sink.frame(frame(1, auv_driver::host_monotonic_ns()));
  assert_eq!(next_frame(&mut first).await.stream, next_frame(&mut second).await.stream);
}

#[tokio::test]
async fn a_failed_open_reaches_every_waiter_and_the_next_acquire_retries() {
  let (driver, release) = FakeDriver::gated();
  let driver = Arc::new(driver);
  let (service, _) = service_with(&driver, quick_linger());
  // Both acquirers are polled before the open reaches the driver, so the
  // second waits on the first one's opening entry.
  let first = tokio::spawn({
    let service = service.clone();
    async move { subscribe_to(&service, window_target()).await.err() }
  });
  let second = tokio::spawn({
    let service = service.clone();
    async move { subscribe_to(&service, window_target()).await.err() }
  });
  driver.wait_for_entered(1).await;

  release.send(Err("the portal refused".to_string())).unwrap();
  for waiter in [first, second] {
    let error = waiter.await.unwrap().expect("the open failed");
    assert_eq!(error.code(), Code::Unavailable);
    assert!(error.message().contains("the portal refused"), "{}", error.message());
  }
  assert_eq!(capture_window(&service, &driver, None).await, StreamAnswer::NoStream);

  release.send(Ok(())).unwrap();
  let _events = subscribe(&service).await;
  assert_eq!(driver.opened.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn shutdown_during_an_open_stops_the_late_stream() {
  let (driver, release) = FakeDriver::gated();
  let driver = Arc::new(driver);
  let (service, _) = service_with(&driver, quick_linger());
  let opening = tokio::spawn({
    let service = service.clone();
    async move { subscribe_to(&service, window_target()).await.err() }
  });
  driver.wait_for_entered(1).await;

  service.shutdown().await;
  release.send(Ok(())).unwrap();

  let error = opening.await.unwrap().expect("the open is refused");
  assert_eq!(error.code(), Code::Unavailable);
  driver.wait_for_stops(1).await;
}

fn display_target() -> proto::StreamSelector {
  proto::StreamSelector {
    selector: Some(proto::stream_selector::Selector::Target(proto::CaptureTarget {
      target: Some(proto::capture_target::Target::Display(proto::DisplayCaptureTarget::default())),
    })),
  }
}

#[tokio::test]
async fn display_targets_open_one_shared_display_stream() {
  let driver = Arc::new(FakeDriver::default());
  let (service, _) = service_with(&driver, quick_linger());

  let mut first = subscribe_to(&service, display_target()).await.expect("display stream opens");
  let _second = subscribe_to(&service, display_target()).await.expect("display stream is shared");
  driver.deliver(1, Duration::ZERO);

  assert_eq!(next_frame(&mut first).await.time.unwrap().source_sequence, 1);
  assert_eq!(driver.opened.load(Ordering::SeqCst), 1);
  assert_eq!(*driver.targets.lock().unwrap(), ["display:primary"]);
}

#[tokio::test]
async fn window_and_display_streams_are_separate_streams() {
  let driver = Arc::new(FakeDriver::default());
  let (service, _) = service_with(&driver, quick_linger());

  let _window = subscribe_to(&service, window_target()).await.expect("window stream opens");
  let _display = subscribe_to(&service, display_target()).await.expect("display stream opens");

  assert_eq!(*driver.targets.lock().unwrap(), [format!("window:{WINDOW_ID}"), "display:primary".to_string()]);
}

#[tokio::test]
async fn display_streams_are_unimplemented_where_the_platform_has_none() {
  let driver = Arc::new(FakeDriver {
    no_display_streams: true,
    ..FakeDriver::default()
  });
  let (service, _) = service_with(&driver, quick_linger());

  let error = subscribe_to(&service, display_target()).await.err().expect("display streams are refused");

  assert_eq!(error.code(), Code::Unimplemented);
  assert_eq!(driver.opened.load(Ordering::SeqCst), 0);
  // The failed open leaves no entry behind.
  assert_eq!(service.capture_display(None, auv_driver::CaptureResolution::Native, None).await, StreamAnswer::NoStream);
}

#[tokio::test]
async fn region_targets_are_not_streamed() {
  let driver = Arc::new(FakeDriver::default());
  let (service, _) = service_with(&driver, quick_linger());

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
  assert_eq!(driver.opened.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn capture_display_returns_the_newest_fresh_display_stream_frame() {
  let driver = Arc::new(FakeDriver::default());
  let (service, _) = service_with(&driver, quick_linger());
  let _events = subscribe_to(&service, display_target()).await.expect("display stream opens");
  driver.deliver(5, Duration::from_millis(5));

  let (display, capture) = streamed(service.capture_display(None, auv_driver::CaptureResolution::Native, None).await);

  assert_eq!(display.id, "primary");
  assert_eq!(capture.source, proto::CaptureSource::Stream as i32);
  assert_eq!(capture.frame_time.unwrap().source_sequence, 5);
}

#[tokio::test]
async fn capture_display_without_a_display_stream_skips_resolving_the_display() {
  let driver = Arc::new(FakeDriver::default());
  let (service, _) = service_with(&driver, quick_linger());
  // A window stream does not answer display captures.
  let _events = subscribe(&service).await;
  driver.deliver(1, Duration::ZERO);

  assert_eq!(service.capture_display(None, auv_driver::CaptureResolution::Native, None).await, StreamAnswer::NoStream);
  assert_eq!(driver.display_resolutions.load(Ordering::SeqCst), 0);
}
