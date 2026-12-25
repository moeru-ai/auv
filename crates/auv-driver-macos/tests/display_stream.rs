//! Live ScreenCaptureKit display stream check. A display stream captures the
//! user's desktop, so the test keeps no pixels: it checks geometry, timing and
//! that the pixels are not blank. A test-owned animated window
//! (`tests/fixtures/capture_stream_window.swift`) keeps the primary display
//! changing, because SCK delivers display frames only when content changes.
//!
//! Run it explicitly from a terminal that has Screen Recording permission:
//!
//! ```text
//! cargo test -p auv-driver-macos --release --test display_stream -- --ignored --nocapture --test-threads 1
//! ```
//!
//! It prints first-frame latency, delivered fps, frame age (arrival minus
//! source time) and frame intervals, the numbers recorded as evidence for the
//! display stream backend.
#![cfg(target_os = "macos")]
mod support;

use std::collections::HashSet;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::{Duration, Instant};

use auv_driver_common::{
  CaptureResolution, CaptureStreamCapability, Display, Driver, Position, ScreenPoint, SourceTimeKind, StreamConfig, StreamInterruption,
  host_monotonic_ns,
};
use auv_driver_macos::{MacosDriver, MacosDriverSession};
use support::{Fixture, RecordingSink, summary};

fn displays(session: &MacosDriverSession) -> Vec<Display> {
  let displays = session.display().list().expect("list displays").displays;
  assert!(!displays.is_empty(), "no displays listed; is Screen Recording granted?");
  displays
}

fn primary(session: &MacosDriverSession) -> Display {
  let displays = displays(session);
  displays.iter().find(|display| display.is_primary).cloned().unwrap_or_else(|| displays[0].clone())
}

/// Distinct colors among a grid of sampled pixels; a blank or black frame has
/// one.
fn sampled_colors(image: &image::RgbaImage) -> usize {
  let mut colors = HashSet::new();
  for y in (0..image.height()).step_by((image.height() as usize / 64).max(1)) {
    for x in (0..image.width()).step_by((image.width() as usize / 64).max(1)) {
      colors.insert(image.get_pixel(x, y).0);
    }
  }
  colors.len()
}

/// Streams `display` for 5 s at `max_fps` and checks timing, geometry and
/// pixels of the delivered frames.
fn stream_display_for_five_seconds(session: &MacosDriverSession, display: &Display, max_fps: u32) {
  let sink = Arc::new(RecordingSink::default());
  let mut config = StreamConfig::default();
  config.max_fps = NonZeroU32::new(max_fps).unwrap();
  let opened = Instant::now();
  let mut stream = session.open_display_stream(display, config, sink.clone()).expect("open the display stream");
  let open_ms = opened.elapsed().as_secs_f64() * 1e3;
  sink.wait_until(Duration::from_secs(5), "the first frame", |state| !state.frames.is_empty());
  eprintln!(
    "max_fps {max_fps}: open returned after {open_ms:.1} ms, first frame {:.1} ms after open started",
    opened.elapsed().as_secs_f64() * 1e3
  );

  let start = host_monotonic_ns();
  let end = start + 5_000_000_000;
  sink.wait_until(Duration::from_secs(8), "5 s of frames", |state| state.frames.last().is_some_and(|frame| frame.0 >= end));

  let newest = sink.state.lock().unwrap().newest.clone().unwrap();
  let materialized = Instant::now();
  let capture = newest.to_capture().expect("materialize the newest frame");
  let to_capture_ms = materialized.elapsed().as_secs_f64() * 1e3;
  stream.stop().expect("stop the stream");
  let stopped_at = {
    let mut state = sink.state.lock().unwrap();
    state.stopped = true;
    state.frames.len()
  };
  // NOTICE: an absence check needs some elapsed time to observe; stop() has
  // already drained the sample queue, so this only catches a broken drain.
  std::thread::sleep(Duration::from_millis(250));

  let state = sink.state.lock().unwrap();
  assert!(
    !state.interruptions.iter().any(|interruption| matches!(interruption, StreamInterruption::Lost { .. })),
    "stream was lost: {:?}",
    state.interruptions
  );
  assert_eq!(state.after_stop, 0, "no frames after stop");
  assert_eq!(state.frames.len(), stopped_at);

  let measured: Vec<_> = state.frames.iter().filter(|frame| frame.0 >= start && frame.0 < end).collect();
  let fps = measured.len() as f64 / 5.0;
  let mut ages: Vec<f64> = measured.iter().map(|frame| (frame.0 - frame.1.expect("display frames carry a PTS")) as f64 / 1e6).collect();
  let mut intervals: Vec<f64> = measured.windows(2).map(|pair| (pair[1].0 - pair[0].0) as f64 / 1e6).collect();
  let ahead = ages.iter().filter(|age| **age < 0.0).count();
  eprintln!(
    "max_fps {max_fps}: delivered {} frames in 5 s: {fps:.1} fps ({} unchanged callbacks, {} suspended callbacks)",
    measured.len(),
    state.unchanged,
    state.interruptions.len()
  );
  eprintln!(
    "  frame age (arrival - source): {}, min {:.2} ms, {ahead} frames arrived before their source time",
    summary(&mut ages),
    ages[0]
  );
  eprintln!("  arrival interval: {}", summary(&mut intervals));
  eprintln!(
    "  frame {}x{} px, bounds {:?}, scale {}, origin {:?}, to_capture {to_capture_ms:.1} ms, {} sampled colors",
    newest.pixel_size.width,
    newest.pixel_size.height,
    newest.bounds,
    newest.scale_factor,
    newest.origin,
    sampled_colors(&capture.image)
  );

  let cap = f64::from(max_fps) * 1.1;
  assert!(fps <= cap, "max_fps {max_fps} should cap delivery, got {fps:.1}");
  assert!(fps >= f64::from(max_fps.min(60)) * 0.5, "an animated display should stream near max_fps {max_fps}, got {fps:.1}");
  for pair in state.frames.windows(2) {
    assert!(pair[1].0 >= pair[0].0, "arrival times are monotonic");
  }
  assert!(ages.iter().all(|age| (-50.0..250.0).contains(age)), "source times are on the host clock");
  assert_eq!(newest.time.source_kind, SourceTimeKind::PresentTarget);
  assert_display_geometry(&newest, display, display.scale_factor);
  assert_eq!((capture.image.width(), capture.image.height()), (newest.pixel_size.width, newest.pixel_size.height));
  assert_eq!(capture.backend, "macos.screencapturekit.stream");
  assert!(sampled_colors(&capture.image) > 16, "the display frame is not blank");
}

fn assert_display_geometry(frame: &auv_driver_common::StreamFrame, display: &Display, scale: f64) {
  assert_eq!(frame.bounds, display.frame, "frame bounds are the listed display frame");
  assert_eq!(frame.scale_factor, scale);
  let expected = ((display.frame.size.width * scale).round() as u32, (display.frame.size.height * scale).round() as u32);
  assert_eq!((frame.pixel_size.width, frame.pixel_size.height), expected);
  assert_eq!(frame.origin, Some(Position::in_screen(ScreenPoint::from(display.frame.origin))));
  assert_eq!(frame.backend, "macos.screencapturekit.stream");
}

#[test]
#[ignore = "streams the user's primary display; requires Screen Recording permission"]
fn display_stream_delivers_timestamped_frames_at_the_requested_rate() {
  let mut fixture = Fixture::spawn();
  fixture.window_id = fixture.expect("ready", Duration::from_secs(60));
  let session = MacosDriver.open_local().unwrap();
  let display = primary(&session);
  eprintln!("primary display {} {:?} at scale {}", display.id, display.frame, display.scale_factor);
  stream_display_for_five_seconds(&session, &display, 30);
  stream_display_for_five_seconds(&session, &display, 60);
}

#[test]
#[ignore = "streams every display of the user; requires Screen Recording permission"]
fn display_streams_report_each_display_geometry() {
  let session = MacosDriver.open_local().unwrap();
  for display in displays(&session) {
    let sink = Arc::new(RecordingSink::default());
    let opened = Instant::now();
    let mut stream = session.open_display_stream(&display, StreamConfig::default(), sink.clone()).expect("open the display stream");
    // SCK delivers a first complete frame of static content too.
    sink.wait_until(Duration::from_secs(5), "the first frame", |state| !state.frames.is_empty());
    let first_ms = opened.elapsed().as_secs_f64() * 1e3;
    let frame = sink.state.lock().unwrap().newest.clone().unwrap();
    stream.stop().expect("stop the stream");
    eprintln!(
      "display {} {:?}: first frame {first_ms:.1} ms, {}x{} px, origin {:?}",
      display.id, display.frame, frame.pixel_size.width, frame.pixel_size.height, frame.origin
    );
    assert_display_geometry(&frame, &display, display.scale_factor);
  }

  // A logical stream has one pixel per point.
  let display = primary(&session);
  let sink = Arc::new(RecordingSink::default());
  let mut config = StreamConfig::default();
  config.resolution = CaptureResolution::Logical;
  let mut stream = session.open_display_stream(&display, config, sink.clone()).expect("open the logical display stream");
  sink.wait_until(Duration::from_secs(5), "the first frame", |state| !state.frames.is_empty());
  let frame = sink.state.lock().unwrap().newest.clone().unwrap();
  stream.stop().expect("stop the stream");
  eprintln!("logical primary display stream: {}x{} px, scale {}", frame.pixel_size.width, frame.pixel_size.height, frame.scale_factor);
  assert_display_geometry(&frame, &display, 1.0);
}

#[test]
#[ignore = "asks ScreenCaptureKit for a display that does not exist; requires Screen Recording permission"]
fn opening_a_stream_of_an_unknown_display_fails_without_a_stream() {
  let session = MacosDriver.open_local().unwrap();
  let mut display = primary(&session);
  // CGDirectDisplayIDs are small; this one is not attached.
  display.id = u32::MAX.to_string();
  let error = session
    .open_display_stream(&display, StreamConfig::default(), Arc::new(RecordingSink::default()))
    .err()
    .expect("an unknown display is refused");
  eprintln!("unknown display: {error}");
  assert!(error.to_string().contains("not found"), "{error}");
}

/// Hands frames to the test thread without waiting; a full queue skips.
struct Forward(std::sync::Mutex<Option<std::sync::mpsc::SyncSender<auv_driver_common::StreamFrame>>>);

impl auv_driver_common::FrameSink for Forward {
  fn frame(&self, frame: auv_driver_common::StreamFrame) {
    if let Some(queue) = self.0.lock().unwrap().as_ref() {
      let _ = queue.try_send(frame);
    }
  }
  fn unchanged(&self, _: i64) {}
  fn interrupted(&self, _: StreamInterruption) {}
  fn resumed(&self) {}
}

#[derive(Default)]
struct Chunks(std::sync::Mutex<(Vec<auv_driver_common::EncodedChunk>, Vec<String>)>);

impl auv_driver_common::EncodedSink for Chunks {
  fn chunk(&self, chunk: auv_driver_common::EncodedChunk) {
    self.0.lock().unwrap().0.push(chunk);
  }
  fn failed(&self, error: auv_driver_common::DriverError) {
    self.0.lock().unwrap().1.push(error.to_string());
  }
}

// The VideoToolbox encoder reads a stream frame's IOSurface by handle, so it
// takes display frames as it takes window frames. A native display frame is
// larger than H.264 hardware encoders accept here (6016x3384), so the encoder
// scales it to a 1920x1080 coded size, as a Runner video profile caps it.
#[test]
#[ignore = "streams the user's primary display and encodes it; requires Screen Recording permission"]
fn display_stream_frames_encode_with_videotoolbox() {
  use auv_driver_common::{KeyFrame, PixelSize, VideoCodec, VideoEncoderCapability, VideoEncoderConfig};

  let mut fixture = Fixture::spawn();
  fixture.window_id = fixture.expect("ready", Duration::from_secs(60));
  let session = MacosDriver.open_local().unwrap();
  let display = primary(&session);
  let (queue, frames) = std::sync::mpsc::sync_channel(2);
  let forward = Arc::new(Forward(std::sync::Mutex::new(Some(queue))));
  let mut stream = session.open_display_stream(&display, StreamConfig::default(), forward.clone()).expect("open the display stream");
  let chunks = Arc::new(Chunks::default());
  let config = VideoEncoderConfig {
    codec: VideoCodec::H264,
    size: PixelSize::new(1920, 1080),
    target_bitrate_kbps: 8_000,
    frame_rate: NonZeroU32::new(60).unwrap(),
    keyframe_interval_ms: 2_000,
  };
  let mut encoder = session.open_video_encoder(config, chunks.clone()).expect("open the VideoToolbox encoder");
  let mut submitted = 0;
  while submitted < 60 {
    let frame = frames.recv_timeout(Duration::from_secs(5)).expect("a display frame");
    encoder.encode(&frame, KeyFrame::Auto).expect("encode a display frame");
    submitted += 1;
  }
  stream.stop().expect("stop the stream");
  forward.0.lock().unwrap().take();
  encoder.finish().expect("finish the encoder");
  let (chunks, failures) = std::mem::take(&mut *chunks.0.lock().unwrap());
  let bytes: usize = chunks.iter().map(|chunk| chunk.data.len()).sum();
  eprintln!(
    "encoder {} (hardware: {}): {} chunks from {submitted} display frames, {bytes} bytes",
    encoder.info().name,
    encoder.info().hardware,
    chunks.len()
  );
  assert!(failures.is_empty(), "encoder failures: {failures:?}");
  assert_eq!(chunks.len(), submitted, "one chunk per submitted frame");
  assert!(chunks[0].key, "the first chunk is an IDR");
}
