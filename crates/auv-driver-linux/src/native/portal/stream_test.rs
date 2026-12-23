use std::sync::atomic::AtomicUsize;

use super::*;

fn shared() -> Arc<Shared> {
  Arc::new(Shared::new(7, Rect::new(0.0, 0.0, 1.0, 1.0)))
}

/// A worker state without a thread or PipeWire stream; commands go nowhere.
fn new_worker(shared: &Arc<Shared>, producer: Producer) -> Worker {
  let (commands, _receiver) = pw::channel::channel();
  Worker::new(Arc::clone(shared), commands, producer)
}

/// A node handle without a worker thread; commands go nowhere.
fn detached_node(shared: &Arc<Shared>) -> Arc<NodeStream> {
  let (commands, _receiver) = pw::channel::channel();
  Arc::new(NodeStream {
    shared: Arc::clone(shared),
    commands,
    worker: Mutex::new(None),
  })
}

struct SolidPixels(PixelSize);

impl FramePixels for SolidPixels {
  fn to_rgba(&self) -> DriverResult<image::RgbaImage> {
    Ok(image::RgbaImage::new(self.0.width, self.0.height))
  }

  fn as_any(&self) -> &dyn std::any::Any {
    self
  }
}

fn frame(arrival_ns: i64, width: u32, height: u32, bounds: Rect) -> StreamFrame {
  StreamFrame {
    time: FrameTime {
      source_time_ns: None,
      source_kind: SourceTimeKind::Unknown,
      arrival_time_ns: arrival_ns,
      source_sequence: 1,
    },
    pixel_size: PixelSize::new(width, height),
    bounds,
    scale_factor: f64::from(width) / bounds.size.width,
    origin: None,
    backend: SHM_BACKEND.to_string(),
    pixels: Arc::new(SolidPixels(PixelSize::new(width, height))),
  }
}

fn unit_frame(arrival_ns: i64) -> StreamFrame {
  frame(arrival_ns, 1, 1, Rect::new(0.0, 0.0, 1.0, 1.0))
}

#[derive(Default)]
struct RecordingSink {
  frames: AtomicUsize,
  unchanged: AtomicUsize,
  interruptions: Mutex<Vec<StreamInterruption>>,
}

impl FrameSink for RecordingSink {
  fn frame(&self, _: StreamFrame) {
    self.frames.fetch_add(1, Ordering::SeqCst);
  }

  fn unchanged(&self, _: i64) {
    self.unchanged.fetch_add(1, Ordering::SeqCst);
  }

  fn interrupted(&self, interruption: StreamInterruption) {
    self.interruptions.lock().unwrap().push(interruption);
  }

  fn resumed(&self) {}
}

fn config(max_fps: u32) -> StreamConfig {
  let mut config = StreamConfig::default();
  config.max_fps = std::num::NonZeroU32::new(max_fps).expect("a positive test frame rate");
  config
}

fn subscriber(id: u64, max_fps: u32) -> Subscriber {
  Subscriber {
    id,
    sink: Arc::new(RecordingSink::default()),
    max_fps,
    resolution: CaptureResolution::Native,
    last_delivered_ns: None,
    held: None,
  }
}

// ROOT CAUSE:
//
// If a terminal error reached only the frame hub, the node stayed alive, so
// the pool kept handing it out and every capture failed forever.
//
// The fix retires the node before readers and subscribers hear about it.
#[test]
fn terminal_failure_marks_the_cached_node_dead() {
  let shared = shared();
  let mut worker = new_worker(&shared, Producer::Unknown);

  worker.fail("disconnected".to_string());

  assert!(!shared.alive.load(Ordering::SeqCst));
  assert!(worker.stopping);
  assert_eq!(shared.hub.wait_fresh(Duration::ZERO, Duration::ZERO).err().as_deref(), Some("disconnected"));
}

// ROOT CAUSE:
//
// If the negotiated Format could not be parsed, the listener reported the
// error to the frame hub only (`hub.fail`). The node stayed alive in the
// pool, every one-shot capture returned that error, and nothing reopened it.
//
// The fix routes a Format the worker cannot read through `Worker::fail`, so
// the pool replaces the node on next use and subscribers see the stream lost.
#[test]
fn an_unreadable_format_retires_the_node() {
  let shared = shared();
  let node = detached_node(&shared);
  let sink = Arc::new(RecordingSink::default());
  let _stream = node.subscribe(config(30), sink.clone()).expect("subscribes");
  let mut worker = new_worker(&shared, Producer::Unknown);
  // An EnumFormat-shaped object of the Buffers type: not a video format.
  let not_a_format = buffers_param(false);

  let accepted = worker.on_format(Pod::from_bytes(&not_a_format).expect("valid pod"));

  assert!(!accepted);
  assert!(!node.is_alive(), "the pool must not reuse the node");
  assert!(matches!(sink.interruptions.lock().unwrap().as_slice(), [StreamInterruption::Lost { .. }]));
  assert!(shared.hub.wait_fresh(Duration::ZERO, Duration::ZERO).is_err());
}

/// A fixated raw video Format, as a producer announces it.
fn fixated_format(max_fps: u32) -> Vec<u8> {
  format_pod(max_fps, None)
}

/// A raw video Format with a modifier property (DMA-BUF).
fn format_pod(max_fps: u32, modifier: Option<spa::pod::Value>) -> Vec<u8> {
  use spa::param::format::{FormatProperties, MediaSubtype, MediaType};
  use spa::pod::{Object, Property, PropertyFlags, Value};
  use spa::utils::{Fraction, Id, Rectangle, SpaTypes};
  let property = |key: FormatProperties, value| Property {
    key: key.as_raw(),
    flags: PropertyFlags::empty(),
    value,
  };
  let object = Object {
    type_: SpaTypes::ObjectParamFormat.as_raw(),
    id: spa::param::ParamType::Format.as_raw(),
    properties: [
      property(FormatProperties::MediaType, Value::Id(Id(MediaType::Video.as_raw()))),
      property(FormatProperties::MediaSubtype, Value::Id(Id(MediaSubtype::Raw.as_raw()))),
      property(FormatProperties::VideoFormat, Value::Id(Id(spa::param::video::VideoFormat::BGRx.as_raw()))),
      property(
        FormatProperties::VideoSize,
        Value::Rectangle(Rectangle {
          width: 1280,
          height: 720,
        }),
      ),
      property(FormatProperties::VideoFramerate, Value::Fraction(Fraction { num: 0, denom: 1 })),
      property(
        FormatProperties::VideoMaxFramerate,
        Value::Fraction(Fraction {
          num: max_fps,
          denom: 1,
        }),
      ),
    ]
    .into_iter()
    .chain(modifier.map(|value| Property {
      key: spa::sys::SPA_FORMAT_VIDEO_modifier,
      flags: PropertyFlags::MANDATORY,
      value,
    }))
    .collect(),
  };
  spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &Value::Object(object)).unwrap().0.into_inner()
}

#[test]
fn a_raw_video_format_records_its_frame_rate_cap() {
  let shared = shared();
  let mut worker = new_worker(&shared, Producer::Unknown);
  let format = fixated_format(60);

  assert!(worker.on_format(Pod::from_bytes(&format).expect("valid pod")));

  assert!(node_alive(&shared));
  assert_eq!(shared.negotiated_fps.load(Ordering::SeqCst), 60);
  assert_eq!(worker.format.size().width, 1280);
}

fn node_alive(shared: &Shared) -> bool {
  shared.alive.load(Ordering::SeqCst)
}

// ROOT CAUSE:
//
// If buffers kept failing to copy, they were dropped silently as skipped,
// while the heartbeat kept reporting "unchanged". A broken stream looked
// like a static screen, and one-shot captures returned the last good frame.
//
// The fix suspends subscribers on the first failure, stops the unchanged
// heartbeat, discards the stale frame, and retires the node as lost after a
// few failures in a row.
#[test]
fn persistent_copy_failures_surface_as_an_interruption_not_unchanged() {
  let shared = shared();
  let node = detached_node(&shared);
  let sink = Arc::new(RecordingSink::default());
  let _stream = node.subscribe(config(60), sink.clone()).expect("subscribes");
  let mut worker = new_worker(&shared, Producer::Unknown);
  worker.liveness.streaming();
  worker.publish(unit_frame(1));
  worker.last_frame_ns = Some(1);

  worker.copy_failed("stride smaller than a row".to_string());

  assert!(matches!(sink.interruptions.lock().unwrap().as_slice(), [StreamInterruption::Suspended { .. }]));
  worker.heartbeat();
  assert_eq!(sink.unchanged.load(Ordering::SeqCst), 0, "a failing stream is not static");
  assert!(
    shared.hub.wait_fresh(Duration::ZERO, Duration::from_millis(1)).is_err(),
    "the frame before the failure no longer stands for the screen"
  );
  assert!(node.is_alive(), "one failure does not retire the node");

  for _ in 1..MAX_CONSECUTIVE_COPY_FAILURES {
    worker.copy_failed("stride smaller than a row".to_string());
  }

  assert!(!node.is_alive());
  let interruptions = sink.interruptions.lock().unwrap();
  assert_eq!(interruptions.len(), 2, "one suspension, then the loss: {interruptions:?}");
  assert!(matches!(&interruptions[1], StreamInterruption::Lost { reason } if reason.contains("stride")));
}

#[test]
fn a_quiet_streaming_node_reports_unchanged_only_after_its_first_frame() {
  let shared = shared();
  let node = detached_node(&shared);
  let sink = Arc::new(RecordingSink::default());
  let _stream = node.subscribe(config(10), sink.clone()).expect("subscribes");
  let mut worker = new_worker(&shared, Producer::Unknown);
  worker.liveness.streaming();

  worker.heartbeat();
  assert_eq!(sink.unchanged.load(Ordering::SeqCst), 0, "no frame yet, so nothing is current");

  worker.last_frame_ns = Some(host_monotonic_ns() - 1_000_000_000);
  worker.heartbeat();
  assert_eq!(sink.unchanged.load(Ordering::SeqCst), 1);
}

// ROOT CAUSE:
//
// If a subscriber's `max_fps` was below the node's rate, a frame arriving
// too soon for it was dropped, not kept. When the screen then went quiet,
// the heartbeat told that subscriber "unchanged", so it kept an older frame
// as current and never received the real last frame.
//
// The fix holds the newest skipped frame per subscriber, delivers it once
// the subscriber's interval passes, and reports "unchanged" only to
// subscribers that already have the node's newest frame.
#[test]
fn a_slower_subscriber_still_gets_the_newest_frame_before_unchanged() {
  let shared = shared();
  let node = detached_node(&shared);
  let sink = Arc::new(RecordingSink::default());
  let _stream = node.subscribe(config(10), sink.clone()).expect("subscribes");
  let mut worker = new_worker(&shared, Producer::Unknown);
  worker.liveness.streaming();
  let start = host_monotonic_ns() - 1_000_000_000;

  worker.publish(unit_frame(start));
  // 30 ms later: too soon for a 10 fps subscriber.
  worker.publish(unit_frame(start + 30_000_000));
  worker.last_frame_ns = Some(start + 30_000_000);
  assert_eq!(sink.frames.load(Ordering::SeqCst), 1);

  worker.heartbeat();
  assert_eq!(sink.unchanged.load(Ordering::SeqCst), 0, "a subscriber holding a newer frame is not told unchanged");

  worker.deliver_held();
  assert_eq!(sink.frames.load(Ordering::SeqCst), 2, "the held frame arrives once the interval passed");

  worker.heartbeat();
  assert_eq!(sink.unchanged.load(Ordering::SeqCst), 1);
}

// ROOT CAUSE:
//
// If a subscriber was slower than its node, the heartbeat (every half node
// interval) delivered its held frame as soon as the subscriber's interval
// passed, even while the node kept streaming.
//
// Before the fix, those extra deliveries came between the frames the
// subscriber took from `publish`: a 30 fps subscriber on a 60 fps node got
// about 34.5 fps live on headless Sway.
// The fix delivers held frames only once the node went quiet.
#[test]
fn a_held_frame_waits_while_the_node_keeps_streaming() {
  let shared = shared();
  shared.negotiated_fps.store(60, Ordering::SeqCst);
  let node = detached_node(&shared);
  let sink = Arc::new(RecordingSink::default());
  let _stream = node.subscribe(config(30), sink.clone()).expect("subscribes");
  let mut worker = new_worker(&shared, Producer::Unknown);
  worker.liveness.streaming();
  let now = host_monotonic_ns();

  worker.publish(unit_frame(now - 30_000_000));
  // 20 ms later: too soon for a 30 fps subscriber, so it is held.
  worker.publish(unit_frame(now - 10_000_000));
  worker.last_frame_ns = Some(now - 10_000_000);
  assert_eq!(sink.frames.load(Ordering::SeqCst), 1);

  worker.deliver_held();
  assert_eq!(sink.frames.load(Ordering::SeqCst), 1, "a streaming node's next frame serves the subscriber");
}

// ROOT CAUSE:
//
// If sinks were called while the subscriber lock was held, a sink that
// stopped its own stream from a callback (dropping its subscription) locked
// the same mutex on the same thread and deadlocked the worker.
//
// The fix calls sinks outside the subscriber lock and skips the
// delivery wait when the unsubscribe runs on the worker itself.
#[test]
fn a_sink_that_stops_its_own_stream_inside_a_callback_does_not_deadlock() {
  struct SelfStoppingSink {
    stream: Mutex<Option<Box<dyn CaptureStream>>>,
    frames: AtomicUsize,
  }

  impl FrameSink for SelfStoppingSink {
    fn frame(&self, _: StreamFrame) {
      self.frames.fetch_add(1, Ordering::SeqCst);
      drop(self.stream.lock().unwrap().take());
    }

    fn unchanged(&self, _: i64) {}

    fn interrupted(&self, _: StreamInterruption) {}

    fn resumed(&self) {}
  }

  let shared = shared();
  shared.worker_thread.set(thread::current().id()).expect("first set");
  let node = detached_node(&shared);
  let sink = Arc::new(SelfStoppingSink {
    stream: Mutex::new(None),
    frames: AtomicUsize::new(0),
  });
  *sink.stream.lock().unwrap() = Some(node.subscribe(config(60), sink.clone()).expect("subscribes"));
  let mut worker = new_worker(&shared, Producer::Unknown);

  worker.publish(unit_frame(1));
  worker.publish(unit_frame(1_000_000_000));

  assert_eq!(sink.frames.load(Ordering::SeqCst), 1, "the stopped sink gets no second frame");
  assert!(shared.subscribers().entries.is_empty());
}

#[test]
fn stopping_a_stream_from_another_thread_waits_for_a_callback_in_flight() {
  struct SlowSink {
    entered: mpsc::SyncSender<()>,
    release: Mutex<mpsc::Receiver<()>>,
    finished: AtomicBool,
  }

  impl FrameSink for SlowSink {
    fn frame(&self, _: StreamFrame) {
      self.entered.send(()).unwrap();
      self.release.lock().unwrap().recv().unwrap();
      self.finished.store(true, Ordering::SeqCst);
    }

    fn unchanged(&self, _: i64) {}

    fn interrupted(&self, _: StreamInterruption) {}

    fn resumed(&self) {}
  }

  let shared = shared();
  let node = detached_node(&shared);
  let (entered, entered_receiver) = mpsc::sync_channel(1);
  let (release, release_receiver) = mpsc::sync_channel(1);
  let sink = Arc::new(SlowSink {
    entered,
    release: Mutex::new(release_receiver),
    finished: AtomicBool::new(false),
  });
  let mut stream = node.subscribe(config(60), sink.clone()).expect("subscribes");
  let worker_shared = Arc::clone(&shared);
  let worker = thread::spawn(move || {
    let _ = worker_shared.worker_thread.set(thread::current().id());
    new_worker(&worker_shared, Producer::Unknown).publish(unit_frame(1));
  });
  entered_receiver.recv().expect("the callback started");

  let stopper = {
    let sink = Arc::clone(&sink);
    thread::spawn(move || {
      stream.stop().expect("stops");
      sink.finished.load(Ordering::SeqCst)
    })
  };
  release.send(()).expect("callback released");

  assert!(stopper.join().expect("stopper finished"), "stop returned only after the callback ended");
  worker.join().expect("worker finished");
}

#[test]
fn shm_content_without_a_crop_is_the_whole_buffer_and_a_crop_is_clamped() {
  assert_eq!(
    content_rect(100, 50, None),
    PixelRect {
      x: 0,
      y: 0,
      width: 100,
      height: 50
    }
  );
  assert_eq!(
    content_rect(100, 50, Some((10, 5, 400, 20))),
    PixelRect {
      x: 10,
      y: 5,
      width: 90,
      height: 20
    }
  );
  for ignored in [(0, 0, 0, 0), (-1, 0, 10, 10), (100, 0, 10, 10)] {
    assert_eq!(
      content_rect(100, 50, Some(ignored)),
      PixelRect {
        x: 0,
        y: 0,
        width: 100,
        height: 50
      },
      "{ignored:?}"
    );
  }
}

#[test]
fn pts_allow_list_trusts_wlroots_as_capture_time_and_keeps_mutter_time_unclassified() {
  let arrival = 10_000_000_000;

  assert_eq!(source_time(Producer::Wlroots, Some(arrival - 230_000), arrival), (Some(arrival - 230_000), SourceTimeKind::Capture));
  // mutter's pts can sit after receipt: kept for deduplication, but not
  // given a meaning.
  assert_eq!(source_time(Producer::Mutter, Some(arrival + 3_500_000), arrival), (Some(arrival + 3_500_000), SourceTimeKind::Unknown));
  assert_eq!(source_time(Producer::Unknown, Some(arrival - 1_000), arrival), (None, SourceTimeKind::Unknown));
}

#[test]
fn pts_off_the_host_monotonic_clock_is_dropped() {
  let arrival = 10_000_000_000;

  assert_eq!(source_time(Producer::Wlroots, Some(arrival - 2_000_000_000), arrival), (None, SourceTimeKind::Unknown));
  assert_eq!(source_time(Producer::Wlroots, Some(arrival + 500_000_000), arrival), (None, SourceTimeKind::Unknown));
  assert_eq!(source_time(Producer::Mutter, Some(0), arrival), (None, SourceTimeKind::Unknown));
  assert_eq!(source_time(Producer::Mutter, None, arrival), (None, SourceTimeKind::Unknown));
}

#[test]
fn producer_follows_the_current_desktop() {
  assert_eq!(Producer::from_desktop("GNOME"), Producer::Mutter);
  assert_eq!(Producer::from_desktop("ubuntu:GNOME"), Producer::Mutter);
  assert_eq!(Producer::from_desktop("sway"), Producer::Wlroots);
  assert_eq!(Producer::from_desktop("KDE"), Producer::Unknown);
  assert_eq!(Producer::from_desktop(""), Producer::Unknown);
}

// ROOT CAUSE:
//
// If a capture stream asked for 60 fps, the old EnumFormat still capped the
// producer at `maxFramerate` 10 for every consumer, so streams delivered at
// most 9.9 fps.
//
// The fix negotiates the subscribers' highest `max_fps` and keeps 10 only
// while no stream subscribes.
#[test]
fn the_frame_rate_cap_follows_subscriber_demand() {
  let shared = shared();
  let mut worker = new_worker(&shared, Producer::Unknown);
  assert!(worker.demand_update().is_none(), "the idle cap is already offered");

  shared.subscribers().entries.extend([subscriber(1, 30), subscriber(2, 60)]);
  let (fps, _) = worker.demand_update().expect("a new cap is offered");
  assert_eq!(fps, 60);
  assert!(worker.renegotiating(host_monotonic_ns()));
  assert!(worker.demand_update().is_none(), "the same demand is not offered twice");

  shared.subscribers().entries.retain(|subscriber| subscriber.id != 2);
  assert_eq!(worker.demand_update().map(|(fps, _)| fps), Some(30));
  shared.subscribers().entries.clear();
  assert_eq!(worker.demand_update().map(|(fps, _)| fps), Some(IDLE_MAX_FPS));
}

// ROOT CAUSE:
//
// If a wlroots node renegotiated its cap while streaming (a capture stream
// joined a node that one-shot captures had opened), xdg-desktop-portal-wlr
// 0.8.1 hit an ext-image-copy-capture protocol error and exited, which ended
// the portal session (NOTICE(xdpw-renegotiation-crash)).
//
// The fix negotiates one fixed cap for wlroots and never renegotiates it.
#[test]
fn a_wlroots_node_keeps_one_fixed_cap_whatever_the_demand() {
  let shared = shared();
  let mut worker = new_worker(&shared, Producer::Wlroots);
  assert_eq!(worker.offered_fps, FIXED_MAX_FPS);
  assert_eq!(shared.negotiated_fps.load(Ordering::SeqCst), FIXED_MAX_FPS);

  shared.subscribers().entries.push(subscriber(1, 30));

  assert!(worker.demand_update().is_none(), "no renegotiation on wlroots");
}

#[test]
fn the_heartbeat_runs_only_while_a_capture_stream_subscribes() {
  let shared = shared();
  let worker = new_worker(&shared, Producer::Unknown);
  assert_eq!(worker.heartbeat_period(), None);

  shared.subscribers().entries.push(subscriber(1, 60));
  shared.negotiated_fps.store(60, Ordering::SeqCst);

  assert_eq!(worker.heartbeat_period(), Some(Duration::from_secs(1) / 120));
}

#[test]
fn a_subscriber_below_the_negotiated_rate_gets_every_second_frame() {
  let mut subscriber = subscriber(1, 30);
  let interval_60 = 16_666_667;
  let mut delivered = 0;
  for frame in 0..60 {
    let arrival = frame * interval_60;
    if subscriber.wants(arrival, 60) {
      subscriber.last_delivered_ns = Some(arrival);
      delivered += 1;
    }
  }
  assert_eq!(delivered, 30);
}

// ROOT CAUSE:
//
// If a subscriber's rate did not divide the node's, a quarter of the
// subscriber's interval of slack was more than the node's frame spacing, so
// the frame before the one completing its interval got through.
//
// Before the fix, a 10 fps subscriber on a 60 fps node took every fifth
// frame (about 12 fps live on headless Sway).
// The fix bounds the slack by half a node interval.
#[test]
fn a_ten_fps_subscriber_on_a_sixty_fps_node_gets_every_sixth_frame() {
  let mut subscriber = subscriber(1, 10);
  let interval_60 = 16_666_667;
  let mut delivered = 0;
  for frame in 0..60 {
    let arrival = frame * interval_60;
    if subscriber.wants(arrival, 60) {
      subscriber.last_delivered_ns = Some(arrival);
      delivered += 1;
    }
  }
  assert_eq!(delivered, 10);
}

#[test]
fn a_subscriber_at_the_negotiated_rate_keeps_jittered_frames() {
  let mut subscriber = subscriber(1, 60);
  // 16.2 ms and 17.1 ms intervals around a 60 Hz cadence.
  let arrivals = [0, 16_200_000, 33_300_000, 49_500_000, 66_600_000];
  let delivered = arrivals
    .iter()
    .filter(|arrival| {
      let wanted = subscriber.wants(**arrival, 60);
      if wanted {
        subscriber.last_delivered_ns = Some(**arrival);
      }
      wanted
    })
    .count();
  assert_eq!(delivered, arrivals.len());
}

#[test]
fn logical_subscribers_of_a_scaled_monitor_get_logical_pixels() {
  let native = Arc::new(frame(1, 200, 100, Rect::new(0.0, 0.0, 100.0, 50.0)));

  let logical = frame_for(&native, CaptureResolution::Logical);
  let unchanged = frame_for(&native, CaptureResolution::Native);

  assert_eq!(logical.pixel_size, PixelSize::new(100, 50));
  assert_eq!(logical.to_capture().expect("logical pixels").image.dimensions(), (100, 50));
  assert_eq!(unchanged.pixel_size, PixelSize::new(200, 100));
}

#[test]
fn one_shot_capture_returns_a_frame_that_arrives_during_the_wait() {
  let hub = Arc::new(FrameHub::default());
  hub.publish(Arc::new(unit_frame(1)));
  let done = Arc::new(AtomicBool::new(false));
  // Keeps publishing until the reader returns, so a frame lands after the
  // call whatever the scheduling; no sleep needed.
  let publisher = {
    let (hub, done) = (Arc::clone(&hub), Arc::clone(&done));
    thread::spawn(move || {
      while !done.load(Ordering::SeqCst) {
        hub.publish(Arc::new(unit_frame(2)));
        thread::yield_now();
      }
    })
  };
  let started = Instant::now();

  let fresh = hub.wait_fresh(Duration::from_secs(30), Duration::from_secs(60)).expect("new frame");
  done.store(true, Ordering::SeqCst);
  publisher.join().expect("publisher finished");

  assert_eq!(fresh.time.arrival_time_ns, 2);
  assert!(started.elapsed() < Duration::from_secs(10), "returned on the new frame, not after the refresh wait");
}

#[test]
fn static_screen_returns_the_latest_frame_after_the_refresh_wait() {
  // ROOT CAUSE:
  //
  // If a Wayland surface had no new damage, PipeWire could legitimately stop
  // delivering buffers. AUV treated the absence of a newer buffer as capture
  // failure even though the connected stream's latest frame was still valid.
  //
  // Before the fix, the second capture waited five seconds and entered the
  // interactive Screenshot fallback. The fix returns the cached frame after a
  // short refresh opportunity.
  let hub = FrameHub::default();
  hub.publish(Arc::new(frame(1, 2, 3, Rect::new(0.0, 0.0, 2.0, 3.0))));
  let started = Instant::now();

  let latest = hub.wait_fresh(Duration::from_millis(30), Duration::from_secs(5)).expect("latest frame");

  assert_eq!(latest.pixel_size, PixelSize::new(2, 3));
  assert!(started.elapsed() < Duration::from_secs(1), "returned after the refresh wait, not the timeout");
}

// https://github.com/moeru-ai/auv/issues/244
#[test]
fn frames_that_arrive_while_no_capture_waits_still_replace_the_latest_issue_244() {
  // ROOT CAUSE:
  //
  // If frames arrived while no capture was waiting, the receiver released them
  // without updating its cached frame. GNOME sends frames only on damage, so
  // once the screen went static the refresh wait returned the frame of the
  // first capture.
  //
  // Before the fix, every capture after the first in one driver session
  // returned the same image while the page scrolled between captures. The
  // fix publishes every frame to the hub, waited for or not.
  let hub = FrameHub::default();
  hub.publish(Arc::new(unit_frame(1)));
  hub.publish(Arc::new(unit_frame(2)));

  let latest = hub.wait_fresh(Duration::ZERO, Duration::from_secs(5)).expect("latest frame");

  assert_eq!(latest.time.arrival_time_ns, 2);
}

#[test]
fn one_shot_capture_without_any_frame_times_out_instead_of_returning_nothing() {
  let hub = FrameHub::default();

  let error = hub.wait_fresh(Duration::from_millis(5), Duration::from_millis(40)).expect_err("no frame");

  assert!(error.contains("timed out"), "{error}");
}

#[test]
fn a_failed_stream_ends_waiting_captures_with_its_first_error() {
  let hub = FrameHub::default();
  hub.fail("PipeWire stream error: node removed".to_string());
  hub.fail("the PipeWire screencast stream stopped".to_string());

  let error = hub.wait_fresh(Duration::from_millis(5), Duration::from_secs(5)).expect_err("stream failed");

  assert!(error.contains("node removed"), "{error}");
}

// Regression: a reported pause stayed a suspension until the next frame, and
// wlroots and mutter send none for a static output, so captures on the stream
// kept failing after the compositor resumed it.
#[test]
fn streaming_after_a_reported_pause_ends_the_suspension_once() {
  let mut liveness = Liveness::default();
  assert!(!liveness.streaming(), "the first Streaming state ends no suspension");

  assert!(liveness.paused(false), "a pause while streaming is reported");
  assert!(liveness.streaming(), "streaming again ends the reported suspension");
  assert!(!liveness.streaming(), "a repeated Streaming state ends nothing more");
}

#[test]
fn a_pause_the_worker_causes_is_neither_reported_nor_resumed() {
  let mut liveness = Liveness::default();
  liveness.streaming();

  assert!(!liveness.paused(true), "a renegotiation or stop pauses the node quietly");
  assert!(!liveness.streaming(), "so streaming again resumes nothing");
}

#[test]
fn a_pause_before_streaming_is_not_reported() {
  let mut liveness = Liveness::default();

  assert!(!liveness.paused(false));
  assert!(!liveness.streaming());
}

/// A worker that offers BGRx DMA-BUF with `modifiers` (no EGL behind it).
fn dmabuf_worker(shared: &Arc<Shared>, producer: Producer, modifiers: Vec<u64>) -> Worker {
  let mut worker = new_worker(shared, producer);
  worker.dmabuf_offer = vec![(spa::param::video::VideoFormat::BGRx, DMABUF_FORMATS[0].1, modifiers)];
  worker.dmabuf_unavailable = None;
  worker
}

fn offered_modifiers(pod: &[u8]) -> Option<spa::pod::Value> {
  match spa::pod::deserialize::PodDeserializer::deserialize_any_from(pod) {
    Ok((_, spa::pod::Value::Object(object))) => {
      object.properties.into_iter().find(|property| property.key == spa::sys::SPA_FORMAT_VIDEO_modifier).map(|property| property.value)
    }
    other => panic!("expected an EnumFormat object, got {other:?}"),
  }
}

#[test]
fn dmabuf_is_offered_before_the_shm_fallback() {
  let shared = shared();
  let worker = dmabuf_worker(&shared, Producer::Unknown, vec![0x0300_0000_0060_6014]);

  let formats = worker.enum_formats(30);

  assert_eq!(formats.len(), 2);
  assert_eq!(offered_modifiers(&formats[0]), Some(spa::pod::Value::Long(0x0300_0000_0060_6014)));
  assert_eq!(offered_modifiers(&formats[1]), None, "SHM stays the last offer");
}

#[test]
fn without_an_egl_importer_only_shm_is_offered() {
  let shared = shared();
  let worker = new_worker(&shared, Producer::Unknown);

  let formats = worker.enum_formats(30);

  assert_eq!(formats.len(), 1);
  assert_eq!(offered_modifiers(&formats[0]), None);
}

#[test]
fn a_format_that_leaves_the_modifier_open_waits_for_the_producer_to_fixate_it() {
  let shared = shared();
  let mut worker = dmabuf_worker(&shared, Producer::Unknown, vec![7, 9]);
  let open = format_pod(
    60,
    Some(spa::pod::Value::Choice(spa::pod::ChoiceValue::Long(spa::utils::Choice(
      spa::utils::ChoiceFlags::empty(),
      spa::utils::ChoiceEnum::Enum {
        default: 7,
        alternatives: vec![7, 9],
      },
    )))),
  );

  assert!(!worker.on_format(Pod::from_bytes(&open).expect("valid pod")), "no Buffers answer before fixation");
  assert!(node_alive(&shared), "an unfixated Format is a negotiation step, not a failure");
}

#[test]
fn a_dmabuf_format_that_was_not_offered_retires_the_node() {
  let shared = shared();
  let mut worker = new_worker(&shared, Producer::Unknown);
  let dmabuf = format_pod(60, Some(spa::pod::Value::Long(0)));

  assert!(!worker.on_format(Pod::from_bytes(&dmabuf).expect("valid pod")));
  assert!(!node_alive(&shared));
}

/// Feeds `MAX_CONSECUTIVE_COPY_FAILURES` DMA-BUF copy failures of a BGRx
/// buffer with `modifier` to a streaming worker.
fn fail_dmabuf_copies(worker: &mut Worker, modifier: u64) {
  worker.memory = Memory::DmaBuf;
  worker.format.set_format(spa::param::video::VideoFormat::BGRx);
  worker.format.set_modifier(modifier);
  worker.liveness.streaming();
  for _ in 0..MAX_CONSECUTIVE_COPY_FAILURES {
    worker.copy_failed("eglCreateImageKHR could not import DMA-BUF".to_string());
  }
}

// ROOT CAUSE:
//
// If DMA-BUF frames kept failing to import, the original branch dropped them
// as skipped while the heartbeat reported "unchanged", so a broken GPU path
// looked like a static screen and the stream never recovered.
//
// The fix suspends subscribers on the first failure and, after a few in a
// row, drops the modifier and offers the rest (SHM last) on the live stream.
#[test]
fn persistent_dmabuf_import_failures_fall_back_to_the_remaining_offer() {
  // A modifier no other test uses: the rejection is process-wide.
  const BROKEN: u64 = 0x00ab_0000_0000_0001;
  let shared = shared();
  let node = detached_node(&shared);
  let sink = Arc::new(RecordingSink::default());
  let _stream = node.subscribe(config(60), sink.clone()).expect("subscribes");
  let mut worker = dmabuf_worker(&shared, Producer::Unknown, vec![BROKEN]);

  fail_dmabuf_copies(&mut worker, BROKEN);

  assert!(node.is_alive(), "a renegotiating producer keeps the node");
  assert!(worker.offer_changed, "the smaller offer goes out on the live stream");
  assert!(worker.dmabuf_offer.is_empty());
  let formats = worker.enum_formats(60);
  assert_eq!(formats.len(), 1);
  assert_eq!(offered_modifiers(&formats[0]), None, "only SHM is left");
  assert!(matches!(sink.interruptions.lock().unwrap().as_slice(), [StreamInterruption::Suspended { .. }]));
  worker.heartbeat();
  assert_eq!(sink.unchanged.load(Ordering::SeqCst), 0);
  assert!(rejected_modifiers().contains(&(DMABUF_FORMATS[0].1, BROKEN)));
  let mut reopened = dmabuf_worker(&shared, Producer::Unknown, vec![BROKEN, 0]);
  reopened.drop_rejected_modifiers();
  assert_eq!(reopened.dmabuf_offer[0].2, vec![0], "a later node does not offer the rejected modifier");
}

#[test]
fn persistent_dmabuf_import_failures_retire_a_wlroots_node_that_cannot_renegotiate() {
  const BROKEN: u64 = 0x00ab_0000_0000_0002;
  let shared = shared();
  let node = detached_node(&shared);
  let sink = Arc::new(RecordingSink::default());
  let _stream = node.subscribe(config(60), sink.clone()).expect("subscribes");
  let mut worker = dmabuf_worker(&shared, Producer::Wlroots, vec![BROKEN]);

  fail_dmabuf_copies(&mut worker, BROKEN);

  assert!(!node.is_alive());
  assert!(!worker.offer_changed, "NOTICE(xdpw-renegotiation-crash): no renegotiation on wlroots");
  let interruptions = sink.interruptions.lock().unwrap();
  assert!(matches!(&interruptions[1], StreamInterruption::Lost { reason } if reason.contains("eglCreateImageKHR")));
  assert!(rejected_modifiers().contains(&(DMABUF_FORMATS[0].1, BROKEN)), "the reopened node offers SHM");
}

#[test]
fn a_full_gpu_frame_pool_suspends_once_and_is_not_reported_as_unchanged() {
  let shared = shared();
  let node = detached_node(&shared);
  let sink = Arc::new(RecordingSink::default());
  let _stream = node.subscribe(config(60), sink.clone()).expect("subscribes");
  let mut worker = new_worker(&shared, Producer::Unknown);
  worker.liveness.streaming();
  worker.publish(unit_frame(1));
  worker.last_frame_ns = Some(host_monotonic_ns() - 1_000_000_000);

  worker.held_back(unit_frame(2));
  worker.held_back(unit_frame(3));
  worker.heartbeat();

  assert_eq!(sink.interruptions.lock().unwrap().len(), 1);
  assert_eq!(sink.unchanged.load(Ordering::SeqCst), 0);
  assert!(shared.hub.wait_fresh(Duration::ZERO, Duration::from_millis(1)).is_err(), "the stale frame is discarded");
  assert!(node.is_alive(), "consumers holding frames is not a stream failure");
}

// ROOT CAUSE:
//
// If consumers held every GPU frame, a new DMA-BUF frame was dropped, the
// hub's frame discarded, and the heartbeat stopped until the next copied
// frame. A static screen sends no next frame.
//
// Before the fix, the subscribers stayed suspended and every one-shot capture
// timed out after 5 s until the screen changed (headless Sway, a sink holding
// 12 frames: 5 of 5 captures failed after 5.0 s).
// The fix keeps the newest held-back frame and delivers it to the hub and the
// subscribers once the node goes quiet, which ends the suspension and lets the
// heartbeat report "unchanged" again.
#[test]
fn a_frame_held_back_by_a_full_gpu_pool_is_delivered_once_the_screen_is_static() {
  let shared = shared();
  let node = detached_node(&shared);
  let sink = Arc::new(RecordingSink::default());
  let _stream = node.subscribe(config(60), sink.clone()).expect("subscribes");
  let mut worker = new_worker(&shared, Producer::Unknown);
  worker.liveness.streaming();
  let held_at = host_monotonic_ns() - 1_000_000_000;
  worker.publish(unit_frame(held_at - 100_000_000));
  worker.held_back(unit_frame(held_at));
  worker.last_frame_ns = Some(held_at);

  // One heartbeat tick of the node that went quiet after the held-back frame.
  worker.deliver_pending();
  worker.deliver_held();
  worker.heartbeat();

  let latest = shared.hub.wait_fresh(Duration::ZERO, Duration::from_millis(1)).expect("a one-shot capture gets the held-back frame");
  assert_eq!(latest.time.arrival_time_ns, held_at);
  assert_eq!(sink.frames.load(Ordering::SeqCst), 2, "the subscriber gets the held-back frame, which ends its suspension");
  assert_eq!(sink.unchanged.load(Ordering::SeqCst), 1, "the heartbeat reports the static screen again");
  assert_eq!(sink.interruptions.lock().unwrap().len(), 1, "only the one suspension of the full pool");
}

#[test]
fn a_held_back_frame_waits_while_the_node_streams_and_keeps_the_heartbeat_running_alone() {
  let shared = shared();
  shared.negotiated_fps.store(10, Ordering::SeqCst);
  let mut worker = new_worker(&shared, Producer::Unknown);
  worker.liveness.streaming();
  assert_eq!(worker.heartbeat_period(), None, "no capture stream subscribes");
  let now = host_monotonic_ns();

  worker.held_back(unit_frame(now));
  worker.last_frame_ns = Some(now);

  assert_eq!(worker.heartbeat_period(), Some(Duration::from_secs(1) / 20), "the pending frame needs the timer");
  worker.deliver_pending();
  assert!(shared.hub.wait_fresh(Duration::ZERO, Duration::from_millis(1)).is_err(), "a streaming node's next frame may replace it");

  worker.last_frame_ns = Some(now - 1_000_000_000);
  worker.deliver_pending();
  assert_eq!(shared.hub.wait_fresh(Duration::ZERO, Duration::from_millis(1)).expect("delivered").time.arrival_time_ns, now);
  assert_eq!(worker.heartbeat_period(), None, "nothing is pending any more");
}

fn gpu_pixels(shared: &Arc<Shared>) -> GpuPixels {
  let (commands, _receiver) = pw::channel::channel();
  GpuPixels {
    texture: 3,
    shared: Arc::downgrade(shared),
    commands,
    worker: thread::current().id(),
  }
}

#[test]
fn dropping_a_gpu_frame_queues_its_texture_for_release() {
  let shared = shared();

  drop(gpu_pixels(&shared));

  assert_eq!(shared.gpu_requests().released, vec![3]);
}

// ROOT CAUSE:
//
// If the worker exited while a GPU read-back was queued, the read waited the
// full 5 s timeout: the queued command kept its reply channel open.
//
// The fix keeps reads in a queue the exiting worker closes, which drops the
// reply channels and fails every pending and later read at once.
#[test]
fn a_gpu_read_fails_at_once_when_the_worker_exits() {
  let shared = shared();
  let mut pixels = gpu_pixels(&shared);
  // Not the worker thread, so the read is queued.
  pixels.worker = thread::spawn(|| thread::current().id()).join().unwrap();
  let reader = {
    let started = Instant::now();
    thread::spawn(move || (pixels.read(None).map(|_| ()), started))
  };
  while shared.gpu_requests().reads.is_empty() {
    thread::yield_now();
  }

  shared.close_gpu();

  let (result, started) = reader.join().unwrap();
  assert!(result.is_err());
  assert!(started.elapsed() < GPU_READ_TIMEOUT, "the read did not wait for the timeout");
  let later = gpu_pixels(&shared);
  assert!(thread::spawn(move || later.read(None).is_err()).join().unwrap());
}

#[test]
fn a_gpu_frame_cannot_be_read_on_the_worker_thread() {
  let shared = shared();

  let error = gpu_pixels(&shared).read(None).expect_err("reading on the worker would wait on itself");

  assert!(error.to_string().contains("capture thread"));
  assert!(shared.gpu_requests().reads.is_empty());
}

// ROOT CAUSE:
//
// If the PipeWire remote never answers, `NodeStream::open` returned a live
// node at once because the worker signalled readiness right after its local
// setup (context, stream, connect), none of which waits for the server.
//
// Before the fix, STREAM_OPEN_TIMEOUT could not fire for a silent remote: the
// node stayed in the pool, its subscribers got no frame and no interruption,
// and every one-shot capture timed out on its own.
// The fix signals readiness once the stream first reaches Streaming (or fails),
// so a remote that never streams fails the open after the timeout.
#[test]
fn opening_a_node_on_a_remote_that_never_answers_times_out() {
  let (_server, client) = std::os::unix::net::UnixStream::pair().expect("socket pair");

  let started = Instant::now();
  let error = NodeStream::open(OwnedFd::from(client), 7, Rect::new(0.0, 0.0, 1.0, 1.0)).expect_err("no stream is connected");

  assert!(error.to_string().contains("timed out"), "{error}");
  assert!(started.elapsed() >= STREAM_OPEN_TIMEOUT);
}

/// A non-uniform image, so a second resample changes its pixels.
struct GradientPixels(PixelSize);

impl FramePixels for GradientPixels {
  fn to_rgba(&self) -> DriverResult<image::RgbaImage> {
    Ok(image::RgbaImage::from_fn(self.0.width, self.0.height, |x, y| {
      image::Rgba([(x * 30) as u8, (y * 40) as u8, ((x + y) * 20) as u8, 255])
    }))
  }

  fn as_any(&self) -> &dyn std::any::Any {
    self
  }
}

// ROOT CAUSE:
//
// If a consumer (the video encoder) read a Logical frame at another size,
// `rgba_at` resized the logical pixels, which `LogicalPixels` had already
// resized from the native frame.
//
// Before the fix, such a frame was resampled twice (a GPU blit to the logical
// size, then the slow CPU resize to the coded size).
// The fix reads the native pixels once at the requested size.
#[test]
fn reading_a_logical_frame_at_another_size_scales_the_native_pixels_once() {
  let native = Arc::new(GradientPixels(PixelSize::new(8, 6)));
  let logical = LogicalPixels {
    inner: native.clone(),
    size: PixelSize::new(4, 3),
  };

  let read = rgba_at(&logical, PixelSize::new(6, 4)).expect("reads");

  assert_eq!(read, rgba_at(native.as_ref(), PixelSize::new(6, 4)).expect("reads"));
}
