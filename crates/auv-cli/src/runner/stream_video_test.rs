use std::pin::Pin;

use auv_api_proto::auv::api::driver::v1::capture_stream_service_server::CaptureStreamService as _;
use futures_core::Stream;
use tokio_stream::StreamExt as _;
use tonic::{Code, Request};

use super::super::capture_store::{CaptureStore, CaptureStoreOptions};
use super::super::capture_stream::{StreamOptions, StreamTarget, Streams};
use super::super::capture_stream_fake::{FakeDriver, frame, unused_recordings_root};
use super::super::capture_stream_service::Service;
use super::*;

type VideoEvents = Pin<Box<dyn Stream<Item = Result<proto::SubscribeVideoResponse, Status>> + Send>>;
type Event = proto::subscribe_video_response::Event;

const WINDOW_ID: &str = "4242";

fn service_with(driver: &Arc<FakeDriver>) -> Service {
  Service::new(
    Arc::clone(driver) as Arc<dyn StreamDriver>,
    StreamOptions::default(),
    CaptureStore::new(CaptureStoreOptions::default()),
    unused_recordings_root(),
  )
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

async fn subscribe_with(service: &Service, video: Option<proto::VideoProfile>) -> VideoEvents {
  service
    .subscribe_video(Request::new(proto::SubscribeVideoRequest {
      stream: Some(window_target()),
      video,
      ..Default::default()
    }))
    .await
    .unwrap()
    .into_inner()
}

async fn subscribe_video(service: &Service) -> VideoEvents {
  subscribe_with(service, None).await
}

/// The next event that is not a stream status.
async fn next_video(events: &mut VideoEvents) -> Event {
  loop {
    let event = tokio::time::timeout(Duration::from_secs(5), events.next()).await.expect("a video event").expect("stream open").unwrap();
    match event.event.unwrap() {
      Event::Status(_) => continue,
      event => return event,
    }
  }
}

async fn next_chunk(events: &mut VideoEvents) -> proto::VideoChunk {
  loop {
    if let Event::Chunk(chunk) = next_video(events).await {
      return chunk;
    }
  }
}

fn sequence(chunk: &proto::VideoChunk) -> u64 {
  chunk.time.unwrap().source_sequence
}

/// Delivers frame `sequence` and waits until `probe` received its chunk, so
/// the encoder has published it to every subscriber.
async fn deliver_encoded(driver: &FakeDriver, probe: &mut VideoEvents, sequence_number: u64) {
  driver.deliver(sequence_number, Duration::ZERO);
  assert_eq!(sequence(&next_chunk(probe).await), sequence_number);
}

#[tokio::test]
async fn video_starts_with_a_config_then_a_key_chunk_and_viewers_share_one_encoder() {
  let driver = Arc::new(FakeDriver::default());
  let service = service_with(&driver);
  let mut first = subscribe_video(&service).await;
  let mut second = subscribe_video(&service).await;
  let start = auv_driver::host_monotonic_ns();
  driver.sink().frame(frame(1, start));
  driver.sink().frame(frame(2, start + 16_000_000));

  for events in [&mut first, &mut second] {
    let Event::Config(config) = next_video(events).await else {
      panic!("a config precedes the first chunk");
    };
    assert_eq!(config.codec_string, "avc1.64002a");
    assert_eq!((config.coded_width, config.coded_height), (8, 4));
    assert_eq!(config.encoder, "fake.h264");
    assert!(config.hardware);
    assert!(config.clock.unwrap().unix_time_ns > 0);
    let chunk = next_chunk(events).await;
    assert!(chunk.key);
    assert_eq!(chunk.timestamp_us, 0);
    assert!(chunk.encoded_time_ns >= chunk.time.unwrap().arrival_time_ns);
    assert!(chunk.sent_time_ns >= chunk.encoded_time_ns);
    let following = next_chunk(events).await;
    assert!(!following.key);
    assert_eq!(following.timestamp_us, 16_000, "timestamps follow the source frame times");
  }
  assert_eq!(driver.encoders.lock().unwrap().len(), 1, "one encoder per stream and profile");
}

#[tokio::test]
async fn a_different_video_profile_gets_its_own_encoder() {
  let driver = Arc::new(FakeDriver::default());
  let service = service_with(&driver);
  let mut viewer = subscribe_video(&service).await;
  let mut small = subscribe_with(
    &service,
    Some(proto::VideoProfile {
      target_bitrate_kbps: Some(2000),
      ..Default::default()
    }),
  )
  .await;
  driver.deliver(1, Duration::ZERO);
  next_chunk(&mut viewer).await;
  next_chunk(&mut small).await;

  let mut bitrates = driver.encoders.lock().unwrap().iter().map(|config| config.target_bitrate_kbps).collect::<Vec<_>>();
  bitrates.sort_unstable();
  assert_eq!(bitrates, [2000, 8000]);
}

// A late joiner replays the chunks since the last key frame (at most 1 s), so
// it shows a picture without forcing every viewer onto a new IDR.
#[tokio::test]
async fn a_late_viewer_replays_the_gop_cache() {
  let driver = Arc::new(FakeDriver::default());
  let service = service_with(&driver);
  let mut first = subscribe_video(&service).await;
  for sequence_number in 1..=4 {
    deliver_encoded(&driver, &mut first, sequence_number).await;
  }

  let mut late = subscribe_video(&service).await;
  let replayed = [next_chunk(&mut late).await, next_chunk(&mut late).await];

  assert!(replayed[0].key);
  assert_eq!(replayed.iter().map(sequence).collect::<Vec<_>>(), [1, 2]);
  assert_eq!(replayed[0].data.last(), Some(&1));
}

// A late joiner whose GOP cache cannot be replayed (here: the cached GOP
// spans more than 1 s) asks the encoder for a key frame instead of waiting
// for the natural one.
#[tokio::test]
async fn a_late_viewer_without_a_replayable_gop_forces_a_key_frame() {
  let driver = Arc::new(FakeDriver {
    key_every: 0,
    ..FakeDriver::default()
  });
  let service = service_with(&driver);
  let mut first = subscribe_video(&service).await;
  let start = auv_driver::host_monotonic_ns();
  driver.sink().frame(frame(1, start));
  driver.sink().frame(frame(2, start + 2_000_000_000));
  assert_eq!(sequence(&next_chunk(&mut first).await), 1);
  assert_eq!(sequence(&next_chunk(&mut first).await), 2);

  let mut late = subscribe_video(&service).await;
  driver.sink().frame(frame(3, start + 2_016_000_000));

  let Event::Config(_) = next_video(&mut late).await else {
    panic!("the late viewer starts with a config");
  };
  let chunk = next_chunk(&mut late).await;
  assert!(chunk.key, "the late viewer's first chunk is a forced key chunk");
  // The key frame is frame 3 when it reached the encoder first, otherwise
  // the repeated frame 2 (see the static stream test below).
  assert!([2, 3].contains(&sequence(&chunk)), "{}", sequence(&chunk));
  let shared = next_chunk(&mut first).await;
  assert!(shared.key, "the existing viewer sees the same key chunk");
  assert_eq!(sequence(&shared), sequence(&chunk));
}

// ROOT CAUSE (per-viewer queues and lagging viewers):
//
// If a viewer stops reading, a shared queue would stall the encoder and every
// other consumer. Each viewer has its own bounded queue; an overflowing viewer
// is told how many chunks it missed and resumes at the next key frame.
//
// Before, a lagging viewer waited for the encoder's natural key frame (2 s by
// default, up to 60 s). It now asks for one as soon as it has room again.
#[tokio::test]
async fn a_viewer_that_falls_behind_resumes_at_a_forced_key_frame_after_a_gap() {
  let driver = Arc::new(FakeDriver {
    key_every: 0,
    ..FakeDriver::default()
  });
  let service = service_with(&driver);
  let mut probe = subscribe_video(&service).await;
  let mut lagging = subscribe_video(&service).await;
  // The lagging viewer's queue (90) and transport buffer (4) overflow.
  for sequence_number in 1..=120 {
    deliver_encoded(&driver, &mut probe, sequence_number).await;
  }

  // Drain the lagging viewer while the stream goes on, until it resumes.
  let reader = tokio::spawn(async move {
    let mut received = Vec::new();
    loop {
      let event = next_video(&mut lagging).await;
      let resumed = matches!(event, Event::Chunk(_)) && received.iter().any(|event| matches!(event, Event::Gap(_)));
      received.push(event);
      if resumed {
        return received;
      }
    }
  });
  let mut next = 121;
  while !reader.is_finished() {
    assert!(next < 400, "the lagging viewer never resumed");
    deliver_encoded(&driver, &mut probe, next).await;
    next += 1;
  }
  let received = reader.await.unwrap();

  let gap = received.iter().position(|event| matches!(event, Event::Gap(_))).unwrap();
  let Event::Gap(found) = &received[gap] else {
    unreachable!()
  };
  assert!(found.dropped_chunks > 0);
  assert_eq!(found.cause, proto::VideoGapCause::SubscriberBehind as i32);
  let Some(Event::Chunk(resumed)) = received.last() else {
    unreachable!()
  };
  assert!(resumed.key, "the chunk after a gap is a key chunk");
  assert!(sequence(resumed) > 120);
  assert!(
    received[gap + 1..received.len() - 1].iter().all(|event| matches!(event, Event::Config(_))),
    "only a config may sit between the gap and the key chunk: {received:?}"
  );
}

// An encoder error used to be logged only. The chunks after a failed frame
// may not decode, so every viewer is now told and resumes at a forced key.
#[tokio::test]
async fn an_encoder_error_sends_every_viewer_to_a_forced_key_frame_with_a_gap() {
  let driver = Arc::new(FakeDriver {
    key_every: 0,
    failing_sequences: Mutex::new(vec![3]),
    ..FakeDriver::default()
  });
  let service = service_with(&driver);
  let mut events = subscribe_video(&service).await;
  for sequence_number in 1..=2 {
    deliver_encoded(&driver, &mut events, sequence_number).await;
  }

  driver.deliver(3, Duration::ZERO);
  driver.deliver(4, Duration::ZERO);

  let Event::Gap(gap) = next_video(&mut events).await else {
    panic!("a gap follows the failed frame");
  };
  assert_eq!(gap.cause, proto::VideoGapCause::EncoderError as i32);
  assert_eq!(gap.dropped_chunks, 1);
  assert!(gap.detail.contains("fake failure at frame 3"), "{}", gap.detail);
  let resumed = next_chunk(&mut events).await;
  assert!(resumed.key);
  assert_eq!(sequence(&resumed), 4);
}

#[tokio::test]
async fn video_is_unimplemented_without_a_native_encoder() {
  let driver = Arc::new(FakeDriver {
    no_encoder: true,
    ..FakeDriver::default()
  });
  let service = service_with(&driver);
  let mut events = subscribe_video(&service).await;
  driver.deliver(1, Duration::ZERO);

  let error = loop {
    match tokio::time::timeout(Duration::from_secs(5), events.next()).await.unwrap().unwrap() {
      Ok(_) => continue,
      Err(error) => break error,
    }
  };
  assert_eq!(error.code(), Code::Unimplemented);
  assert!(error.message().contains("could not open"), "{}", error.message());

  // The failed encoder answers a later viewer at once.
  let mut later = subscribe_video(&service).await;
  let error = loop {
    match tokio::time::timeout(Duration::from_secs(5), later.next()).await.unwrap().unwrap() {
      Ok(_) => continue,
      Err(error) => break error,
    }
  };
  assert_eq!(error.code(), Code::Unimplemented);
}

#[tokio::test]
async fn video_profile_scales_the_coded_size_to_fit() {
  let driver = Arc::new(FakeDriver::default());
  let service = service_with(&driver);
  let mut events = subscribe_with(
    &service,
    Some(proto::VideoProfile {
      max_size: Some(auv_api_proto::auv::api::image::v1::PixelSize {
        width: 16,
        height: 16,
      }),
      target_bitrate_kbps: Some(2000),
      ..Default::default()
    }),
  )
  .await;
  driver.deliver(1, Duration::ZERO);
  next_chunk(&mut events).await;

  let config = driver.encoders.lock().unwrap()[0];
  // 8x4 already fits 16x16; frames are never enlarged.
  assert_eq!((config.size.width, config.size.height), (8, 4));
  assert_eq!(config.target_bitrate_kbps, 2000);
  assert_eq!(config.keyframe_interval_ms, 2000);
  assert_eq!(config.frame_rate.get(), 60, "the stream's frame rate");
}

// ROOT CAUSE:
//
// If a viewer joined a stream whose content did not change, an encoder tap
// only saw future frames, so the viewer got no video.
//
// The tap is now seeded with the slot's newest frame atomically with capture
// delivery, and repeated sequences are encoded once.
#[tokio::test]
async fn video_joining_a_static_stream_encodes_the_cached_frame_once() {
  let driver = Arc::new(FakeDriver::default());
  let service = service_with(&driver);
  let _frames = service
    .subscribe_frames(Request::new(proto::SubscribeFramesRequest {
      stream: Some(window_target()),
      ..Default::default()
    }))
    .await
    .unwrap();
  driver.deliver(9, Duration::ZERO);

  let mut video = subscribe_video(&service).await;
  assert_eq!(sequence(&next_chunk(&mut video).await), 9);
  driver.deliver(9, Duration::ZERO);
  driver.deliver(10, Duration::ZERO);
  assert_eq!(sequence(&next_chunk(&mut video).await), 10);
}

// ROOT CAUSE:
//
// If a viewer joined an encoder whose cached GOP could not be replayed while
// the window did not change, it waited for a forced key frame that never
// came, because the encoder only read the key request at its next frame and
// a static window delivers none.
//
// Before the fix, the late viewer got no chunk at all.
// The fix wakes the encoder thread, which re-encodes the last frame as a key
// frame with that frame's own times.
#[tokio::test]
async fn a_late_viewer_of_a_static_stream_gets_the_last_frame_as_a_key_frame() {
  let driver = Arc::new(FakeDriver {
    key_every: 0,
    ..FakeDriver::default()
  });
  let service = service_with(&driver);
  let mut first = subscribe_video(&service).await;
  let start = auv_driver::host_monotonic_ns() - 3_000_000_000;
  driver.sink().frame(frame(1, start));
  driver.sink().frame(frame(2, start + 2_000_000_000));
  assert_eq!(sequence(&next_chunk(&mut first).await), 1);
  let last = next_chunk(&mut first).await;
  assert_eq!(sequence(&last), 2);

  // No frame follows: the window does not change.
  let mut late = subscribe_video(&service).await;

  let Event::Config(_) = next_video(&mut late).await else {
    panic!("the late viewer starts with a config");
  };
  let chunk = next_chunk(&mut late).await;
  assert!(chunk.key, "the late viewer starts at a key chunk");
  assert_eq!(sequence(&chunk), 2, "the key chunk is the last frame");
  assert_eq!(chunk.time, last.time, "a repeated frame keeps its own times, so its age stays true");
  assert_eq!(chunk.data.last(), Some(&2));
  let repeated = next_chunk(&mut first).await;
  assert!(repeated.key, "the existing viewer shares the repeated key chunk");
  assert_eq!(sequence(&repeated), 2);
  assert_eq!(repeated.timestamp_us, last.timestamp_us, "its timestamp does not move forward");
}

/// Frame `sequence` of a stream whose window is now `size` pixels.
fn sized_frame(sequence_number: u64, size: PixelSize) -> StreamFrame {
  StreamFrame {
    pixel_size: size,
    ..frame(sequence_number, auv_driver::host_monotonic_ns())
  }
}

// ROOT CAUSE:
//
// If the stream's window was resized, the shared encoder kept the coded size
// of the first frame, because it was opened once and never reopened.
//
// Before the fix, every subscriber got the new frames scaled into the old
// coded size, with no new config.
// The fix reopens the encoder at the new coded size, so a new config and a
// key chunk follow.
#[tokio::test]
async fn a_resized_stream_reopens_the_encoder_with_a_new_config_and_key_chunk() {
  let driver = Arc::new(FakeDriver::default());
  let service = service_with(&driver);
  let mut events = subscribe_video(&service).await;
  let mut received = Vec::new();
  for sequence_number in 1..=5 {
    let size = if sequence_number <= 3 {
      PixelSize::new(8, 4)
    } else {
      PixelSize::new(17, 9)
    };
    // One frame at a time, so the latest-wins frame queue drops none.
    driver.sink().frame(sized_frame(sequence_number, size));
    loop {
      match next_video(&mut events).await {
        Event::Config(config) => received.push(format!("config {}x{}", config.coded_width, config.coded_height)),
        Event::Chunk(chunk) => {
          received.push(format!("{} {}", if chunk.key { "key" } else { "delta" }, sequence(&chunk)));
          break;
        }
        other => panic!("unexpected event {other:?}"),
      }
    }
  }

  assert_eq!(
    received,
    [
      "config 8x4",
      "key 1",
      "delta 2",
      "delta 3",
      "config 16x8",
      "key 4",
      "delta 5"
    ]
  );
  let sizes = driver.encoders.lock().unwrap().iter().map(|config| config.size).collect::<Vec<_>>();
  assert_eq!(sizes, [PixelSize::new(8, 4), PixelSize::new(16, 8)], "the new coded size keeps even sides");
  driver.wait_for_encoders_finished(1).await;
}

// A frame whose size changes but whose coded size does not (the profile
// scales both into the same size) keeps the open encoder.
#[tokio::test]
async fn a_resize_within_the_same_coded_size_keeps_the_encoder() {
  let driver = Arc::new(FakeDriver::default());
  let service = service_with(&driver);
  let mut events = subscribe_video(&service).await;
  driver.sink().frame(sized_frame(1, PixelSize::new(8, 4)));
  assert_eq!(sequence(&next_chunk(&mut events).await), 1);
  driver.sink().frame(sized_frame(2, PixelSize::new(9, 5)));

  let following = next_chunk(&mut events).await;
  assert_eq!(sequence(&following), 2);
  assert!(!following.key);
  assert_eq!(driver.encoders.lock().unwrap().len(), 1);
}

// ROOT CAUSE (c0da20dd):
//
// If the encoder's subscriber state was locked (GOP replay to a late joiner,
// fan-out to viewers), the capture thread waited for it, because the frame
// tap took the same lock to dedupe sequences and count drops.
//
// The tap now keeps its own sequence tracking and hands frames to a queue
// with its own lock, so frame delivery never waits on subscriber state.
#[tokio::test]
async fn frame_delivery_does_not_wait_while_the_encoder_state_is_locked() {
  let driver = Arc::new(FakeDriver::default());
  let streams = Streams::new(Arc::clone(&driver) as Arc<dyn StreamDriver>, StreamOptions::default());
  let window = driver.resolve_window(WINDOW_ID).unwrap();
  let lease = streams.acquire(StreamTarget::Window(window), auv_driver::StreamConfig::default()).await.unwrap();
  let encoders = Encoders::new(Arc::clone(&driver) as Arc<dyn StreamDriver>);
  let encoder = encoders.get_or_start(lease.stream(), VideoProfile::VIEWER).unwrap();
  let _subscription = encoder.subscribe(8);

  let held = lock(&encoder.state);
  let (delivered, done) = std::sync::mpsc::channel();
  let capture_driver = Arc::clone(&driver);
  std::thread::spawn(move || {
    capture_driver.deliver(1, Duration::ZERO);
    let _ = delivered.send(());
  });
  let returned = done.recv_timeout(Duration::from_secs(5));
  drop(held);

  assert!(returned.is_ok(), "frame delivery waited on the encoder state lock");
  assert_eq!(lease.stream().slot().frame.unwrap().time.source_sequence, 1);
  drop(encoder);
  encoders.shutdown().await;
  streams.shutdown().await;
}

// A stalled encoder must not make a live viewer watch the past: the frame
// queue keeps the newest frames and drops the oldest unencoded ones.
#[tokio::test]
async fn a_stalled_encoder_encodes_the_newest_frames_next() {
  let gate = Arc::new(std::sync::Barrier::new(2));
  let driver = Arc::new(FakeDriver {
    encode_gate: Some(Arc::clone(&gate)),
    ..FakeDriver::default()
  });
  let service = service_with(&driver);
  let mut events = subscribe_video(&service).await;
  driver.deliver(1, Duration::ZERO);
  let entered = Arc::clone(&gate);
  tokio::task::spawn_blocking(move || entered.wait()).await.unwrap();
  for sequence_number in 2..=10 {
    driver.deliver(sequence_number, Duration::ZERO);
  }
  tokio::task::spawn_blocking(move || gate.wait()).await.unwrap();

  let mut sequences = Vec::new();
  for _ in 0..5 {
    sequences.push(sequence(&next_chunk(&mut events).await));
  }
  assert_eq!(sequences, [1, 7, 8, 9, 10]);
}

#[tokio::test]
async fn the_last_viewer_leaving_finishes_the_encoder() {
  let driver = Arc::new(FakeDriver::default());
  let service = service_with(&driver);
  let mut events = subscribe_video(&service).await;
  driver.deliver(1, Duration::ZERO);
  next_chunk(&mut events).await;

  drop(events);

  driver.wait_for_encoders_finished(1).await;
}

#[tokio::test]
async fn shutdown_finishes_and_joins_every_encoder() {
  let driver = Arc::new(FakeDriver::default());
  let service = service_with(&driver);
  let mut events = subscribe_video(&service).await;
  driver.deliver(1, Duration::ZERO);
  next_chunk(&mut events).await;

  service.shutdown().await;

  assert_eq!(*driver.encoder_finished.borrow(), 1, "shutdown returns after the encoder finished");
  let error = loop {
    match tokio::time::timeout(Duration::from_secs(5), events.next()).await.unwrap() {
      Some(Ok(_)) => continue,
      Some(Err(error)) => break error,
      None => panic!("the subscription ends with an error"),
    }
  };
  assert_eq!(error.code(), Code::Unavailable);
  let refused = service
    .subscribe_video(Request::new(proto::SubscribeVideoRequest {
      stream: Some(window_target()),
      ..Default::default()
    }))
    .await;
  assert!(refused.is_err(), "no encoder starts after shutdown");
}

#[test]
fn coded_size_fits_the_profile_keeps_the_aspect_and_even_sides() {
  let viewer = VideoProfile::VIEWER.max_size;
  assert_eq!(coded_size(PixelSize::new(1920, 948), viewer), PixelSize::new(1920, 948));
  assert_eq!(coded_size(PixelSize::new(3840, 1896), viewer), PixelSize::new(1920, 948));
  assert_eq!(coded_size(PixelSize::new(3024, 1964), viewer), PixelSize::new(1662, 1080));
  // Odd sources round down to even; small sources are never enlarged.
  assert_eq!(coded_size(PixelSize::new(641, 361), viewer), PixelSize::new(640, 360));
}

#[test]
fn absent_video_profile_is_the_viewer_profile() {
  assert_eq!(VideoProfile::from_proto(None).unwrap(), VideoProfile::VIEWER);
  assert_eq!(VideoProfile::from_proto(Some(proto::VideoProfile::default())).unwrap(), VideoProfile::VIEWER);
}

#[test]
fn video_profile_rejects_out_of_range_values() {
  let too_big = proto::VideoProfile {
    max_size: Some(auv_api_proto::auv::api::image::v1::PixelSize {
      width: 6016,
      height: 3384,
    }),
    ..Default::default()
  };
  assert_eq!(VideoProfile::from_proto(Some(too_big)).unwrap_err().code(), Code::InvalidArgument);
  let short_gop = proto::VideoProfile {
    keyframe_interval: Some(prost_types::Duration {
      seconds: 0,
      nanos: 1_000_000,
    }),
    ..Default::default()
  };
  assert_eq!(VideoProfile::from_proto(Some(short_gop)).unwrap_err().code(), Code::InvalidArgument);
  let zero_bitrate = proto::VideoProfile {
    target_bitrate_kbps: Some(0),
    ..Default::default()
  };
  assert_eq!(VideoProfile::from_proto(Some(zero_bitrate)).unwrap_err().code(), Code::InvalidArgument);
}
