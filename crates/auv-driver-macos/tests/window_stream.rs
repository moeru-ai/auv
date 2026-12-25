//! Live ScreenCaptureKit window stream check against a window the test owns
//! (`tests/fixtures/capture_stream_window.swift`), never the user's desktop.
//!
//! Run it explicitly from a terminal that has Screen Recording permission:
//!
//! ```text
//! cargo test -p auv-driver-macos --test window_stream -- --ignored --nocapture
//! ```
//!
//! It prints delivered fps, frame age (arrival minus source time) and frame
//! intervals, the numbers recorded as evidence for the stream backend.
#![cfg(target_os = "macos")]
mod support;

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use auv_driver_common::Driver;
use auv_driver_common::{CaptureStreamCapability, FrameSink, StreamConfig, StreamFrame, StreamInterruption, host_monotonic_ns};
use auv_driver_macos::MacosDriver;
use support::{Fixture, fixture_window, summary};

/// Frame facts the sink records; at most the newest `StreamFrame` is kept
/// alive, as the Runner's newest-frame slot does.
#[derive(Default)]
struct Recorded {
  /// (arrival ns, source ns, pixel width, pixel height, bounds w, bounds h)
  frames: Vec<(i64, Option<i64>, u32, u32, f64, f64)>,
  newest: Option<StreamFrame>,
  unchanged: usize,
  interruptions: Vec<StreamInterruption>,
  after_stop: usize,
  stopped: bool,
}

#[derive(Default)]
struct RecordingSink {
  state: Mutex<Recorded>,
  changed: Condvar,
}

impl RecordingSink {
  /// Waits until `done` holds for the recorded state, or panics at `timeout`.
  fn wait_until(&self, timeout: Duration, what: &str, done: impl Fn(&Recorded) -> bool) {
    assert!(self.reaches(timeout, done), "timed out after {timeout:?} waiting for {what}");
  }

  /// Whether `done` holds for the recorded state within `timeout`.
  fn reaches(&self, timeout: Duration, done: impl Fn(&Recorded) -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    let mut state = self.state.lock().unwrap();
    while !done(&state) {
      let left = deadline.saturating_duration_since(Instant::now());
      if left.is_zero() {
        return false;
      }
      state = self.changed.wait_timeout(state, left).unwrap().0;
    }
    true
  }
}

impl FrameSink for RecordingSink {
  fn frame(&self, frame: StreamFrame) {
    let mut state = self.state.lock().unwrap();
    if state.stopped {
      state.after_stop += 1;
    }
    state.frames.push((
      frame.time.arrival_time_ns,
      frame.time.source_time_ns,
      frame.pixel_size.width,
      frame.pixel_size.height,
      frame.bounds.size.width,
      frame.bounds.size.height,
    ));
    state.newest = Some(frame);
    self.changed.notify_all();
  }

  fn unchanged(&self, _arrival_time_ns: i64) {
    self.state.lock().unwrap().unchanged += 1;
  }

  fn interrupted(&self, interruption: StreamInterruption) {
    // Never panic on the sample queue; the test asserts afterwards.
    self.state.lock().unwrap().interruptions.push(interruption);
    self.changed.notify_all();
  }

  fn resumed(&self) {}
}

#[test]
#[ignore = "opens a test-owned AppKit window and streams it; requires Screen Recording permission"]
fn window_stream_delivers_timestamped_frames_of_an_animated_window() {
  let mut fixture = Fixture::spawn();
  fixture.window_id = fixture.expect("ready", Duration::from_secs(60));
  let session = MacosDriver.open_local().unwrap();
  let window = fixture_window(&session, &fixture.window_id);

  let sink = Arc::new(RecordingSink::default());
  let mut config = StreamConfig::default();
  config.max_fps = std::num::NonZeroU32::new(60).unwrap();
  let opened = Instant::now();
  let mut stream = session.open_window_stream(&window, config, sink.clone()).expect("open the window stream");
  sink.wait_until(Duration::from_secs(5), "the first frame", |state| !state.frames.is_empty());
  eprintln!("first frame {:.1} ms after open started", opened.elapsed().as_secs_f64() * 1e3);

  // Measure a fixed 5 s window starting after the first frame.
  let start = host_monotonic_ns();
  let end = start + 5_000_000_000;
  sink.wait_until(Duration::from_secs(8), "5 s of frames", |state| state.frames.last().is_some_and(|frame| frame.0 >= end));

  let newest = sink.state.lock().unwrap().newest.clone().unwrap();
  let capture = newest.to_capture().expect("materialize the newest frame");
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
  // NOTICE(capture-stream-transient-suspension): SCK sometimes reports a
  // freshly shown window `suspended` for a few samples (seen at sequence 4,
  // with and without output resizing, 2026-12-24); frames resume on their
  // own. Only a lost stream fails the test.
  assert!(
    !state.interruptions.iter().any(|interruption| matches!(interruption, StreamInterruption::Lost { .. })),
    "stream was lost: {:?}",
    state.interruptions
  );
  eprintln!("{} suspended callbacks", state.interruptions.len());
  assert_eq!(state.after_stop, 0, "no frames after stop");
  assert_eq!(state.frames.len(), stopped_at);

  let measured: Vec<_> = state.frames.iter().filter(|frame| frame.0 >= start && frame.0 < end).collect();
  let fps = measured.len() as f64 / 5.0;
  let mut ages: Vec<f64> = measured.iter().map(|frame| (frame.0 - frame.1.expect("window frames carry a PTS")) as f64 / 1e6).collect();
  let mut intervals: Vec<f64> = measured.windows(2).map(|pair| (pair[1].0 - pair[0].0) as f64 / 1e6).collect();
  eprintln!(
    "delivered {} frames in 5 s at max_fps {}: {fps:.1} fps ({} unchanged callbacks)",
    measured.len(),
    config.max_fps,
    state.unchanged
  );
  eprintln!("frame age (arrival - source): {}", summary(&mut ages));
  eprintln!("arrival interval: {}", summary(&mut intervals));
  eprintln!(
    "frame {}x{} px, bounds {}x{} pt, scale {}",
    newest.pixel_size.width, newest.pixel_size.height, newest.bounds.size.width, newest.bounds.size.height, newest.scale_factor
  );

  assert!(fps >= 30.0, "an animated window should stream at >= 30 fps, got {fps:.1}");
  assert!(fps <= 66.0, "max_fps 60 should cap delivery, got {fps:.1}");
  for pair in state.frames.windows(2) {
    assert!(pair[1].0 >= pair[0].0, "arrival times are monotonic");
  }
  assert!(ages.iter().all(|age| (-50.0..250.0).contains(age)), "source times are on the host clock");
  assert_eq!(capture.image.width(), newest.pixel_size.width);
  assert_eq!(capture.backend, "macos.screencapturekit.stream");
  let window = fixture_window(&session, &fixture.window_id);
  let size = (newest.bounds.size, window.frame.size);
  assert!(
    (size.0.width - size.1.width).abs() <= 1.0 && (size.0.height - size.1.height).abs() <= 1.0,
    "frame bounds {:?} match the window {:?}",
    size.0,
    size.1
  );
}

/// Resizes the fixture to `width`x`height` content points and waits until the
/// stream delivers frames of the new window size at the opened scale.
/// `chrome` is the title bar height in points.
fn resize_and_follow(fixture: &mut Fixture, sink: &RecordingSink, scale: f64, chrome: f64, width: u32, height: u32) {
  let before = sink.state.lock().unwrap().frames.len();
  let requested = host_monotonic_ns();
  fixture.send(&format!("resize {width} {height}"));
  fixture.expect("resized", Duration::from_secs(5));
  let window_size = (f64::from(width), f64::from(height) + chrome);
  let expected = ((window_size.0 * scale).round() as u32, (window_size.1 * scale).round() as u32);
  let matches = |frame: &(i64, Option<i64>, u32, u32, f64, f64)| frame.2.abs_diff(expected.0) <= 2 && frame.3.abs_diff(expected.1) <= 2;
  if !sink.reaches(Duration::from_secs(3), |state| state.frames[before..].iter().any(matches)) {
    let state = sink.state.lock().unwrap();
    let newest = state.newest.as_ref().unwrap();
    panic!(
      "no {}x{} px frame within 3 s of resizing to {window_size:?} pt; newest frame {:?} px, bounds {:?}, scale {}",
      expected.0, expected.1, newest.pixel_size, newest.bounds, newest.scale_factor
    );
  }

  let state = sink.state.lock().unwrap();
  let after = &state.frames[before..];
  let first = after.iter().position(matches).unwrap();
  eprintln!(
    "resize to {}x{} pt: {} frames before the first {}x{} px frame, {:.1} ms after the resize request",
    window_size.0,
    window_size.1,
    first,
    expected.0,
    expected.1,
    (after[first].0 - requested) as f64 / 1e6
  );
  let mut interim: Vec<(u32, u32)> = after[..first].iter().map(|frame| (frame.2, frame.3)).collect();
  interim.dedup();
  eprintln!("  interim pixel sizes: {interim:?}");
  let newest = state.newest.as_ref().unwrap();
  assert!((newest.bounds.size.width - window_size.0).abs() <= 1.0, "bounds follow the window: {:?}", newest.bounds);
  assert!((newest.bounds.size.height - window_size.1).abs() <= 1.0, "bounds follow the window: {:?}", newest.bounds);
  assert!((newest.scale_factor - scale).abs() < 0.01, "the scale stays the opened scale: {}", newest.scale_factor);
}

#[test]
#[ignore = "opens a test-owned AppKit window and streams it; requires Screen Recording permission"]
fn window_stream_follows_a_resized_window() {
  let mut fixture = Fixture::spawn();
  fixture.window_id = fixture.expect("ready", Duration::from_secs(60));
  let session = MacosDriver.open_local().unwrap();
  let window = fixture_window(&session, &fixture.window_id);
  let sink = Arc::new(RecordingSink::default());
  let mut stream = session.open_window_stream(&window, StreamConfig::default(), sink.clone()).expect("open the window stream");
  sink.wait_until(Duration::from_secs(5), "the first frame", |state| !state.frames.is_empty());
  let (scale, opened_height) = {
    let state = sink.state.lock().unwrap();
    let first = state.newest.as_ref().unwrap();
    (first.scale_factor, first.bounds.size.height)
  };
  // The fixture opens with 480x320 pt of content.
  let chrome = opened_height - 320.0;

  // Grow past the opened size, then shrink below it.
  resize_and_follow(&mut fixture, &sink, scale, chrome, 720, 480);
  resize_and_follow(&mut fixture, &sink, scale, chrome, 360, 240);
  let newest = sink.state.lock().unwrap().newest.clone().unwrap();
  let capture = newest.to_capture().expect("materialize the resized frame");
  assert_eq!((capture.image.width(), capture.image.height()), (newest.pixel_size.width, newest.pixel_size.height));
  stream.stop().expect("stop the stream");
  let state = sink.state.lock().unwrap();
  assert!(
    !state.interruptions.iter().any(|interruption| matches!(interruption, StreamInterruption::Lost { .. })),
    "stream was lost: {:?}",
    state.interruptions
  );
}

// ROOT CAUSE:
//
// If ScreenCaptureKit ended a stream on its own (the owning process exited,
// `didStopWithError`), stopping it afterwards called `stopCapture` on a dead
// `SCStream`, which fails.
//
// Before the fix, `stop()` returned a backend error for a stream that was
// already over.
// The fix keeps stopping an ended stream a quiet no-op.
#[test]
#[ignore = "opens a test-owned AppKit window and streams it; requires Screen Recording permission"]
fn stopping_a_stream_whose_window_process_exited_is_a_no_op() {
  let mut fixture = Fixture::spawn();
  fixture.window_id = fixture.expect("ready", Duration::from_secs(60));
  let session = MacosDriver.open_local().unwrap();
  let window = fixture_window(&session, &fixture.window_id);
  let sink = Arc::new(RecordingSink::default());
  let mut stream = session.open_window_stream(&window, StreamConfig::default(), sink.clone()).expect("open the window stream");
  sink.wait_until(Duration::from_secs(5), "the first frame", |state| !state.frames.is_empty());

  // NOTICE: on macOS 26 closing the window does not end its SCK stream (SCK keeps reporting idle
  // frames), so the test ends the owning process, which SCK reports as `.stopped` at once.
  drop(fixture);
  sink.wait_until(Duration::from_secs(5), "the stream to be lost", |state| {
    state.interruptions.iter().any(|interruption| matches!(interruption, StreamInterruption::Lost { .. }))
  });
  stream.stop().expect("stopping an ended stream is a no-op");
  stream.stop().expect("stopping twice is a no-op");
}

// ROOT CAUSE:
//
// If a stream was opened at logical resolution, ScreenCaptureKit reported
// `contentScale` 0.5 on a 2x display: it is output pixels per backing pixel,
// not per configured pixel. The stream read it as a window larger than the
// output, so frames reported half the scale and twice the window size, and
// window streams resized the output to backing pixels.
//
// Before the fix, logical window frames turned into native-size frames with
// doubled bounds after the resize settled.
// The fix keeps logical frames at one pixel per point with the window's bounds.
#[test]
#[ignore = "opens a test-owned AppKit window and streams it; requires Screen Recording permission"]
fn logical_window_stream_keeps_one_pixel_per_point() {
  let mut fixture = Fixture::spawn();
  fixture.window_id = fixture.expect("ready", Duration::from_secs(60));
  let session = MacosDriver.open_local().unwrap();
  let window = fixture_window(&session, &fixture.window_id);
  let sink = Arc::new(RecordingSink::default());
  let mut config = StreamConfig::default();
  config.resolution = auv_driver_common::CaptureResolution::Logical;
  let mut stream = session.open_window_stream(&window, config, sink.clone()).expect("open the logical window stream");
  sink.wait_until(Duration::from_secs(5), "the first frame", |state| !state.frames.is_empty());
  // Past the 150 ms resize settle time, so a wrong output resize shows.
  std::thread::sleep(Duration::from_millis(600));
  let newest = sink.state.lock().unwrap().newest.clone().unwrap();
  stream.stop().expect("stop the stream");
  // NOTICE: list the window again; a listing taken while the window is still
  // being shown can report a few points less (seen: 474x348 for 480x352).
  let window = fixture_window(&session, &fixture.window_id);
  eprintln!(
    "logical window stream: {}x{} px, bounds {:?}, scale {}; window {:?}",
    newest.pixel_size.width, newest.pixel_size.height, newest.bounds, newest.scale_factor, window.frame
  );
  assert!((newest.scale_factor - 1.0).abs() < 0.01, "one pixel per point: {}", newest.scale_factor);
  assert!((f64::from(newest.pixel_size.width) - window.frame.size.width).abs() <= 1.0, "{:?}", newest.pixel_size);
  assert!((newest.bounds.size.width - window.frame.size.width).abs() <= 1.0, "{:?}", newest.bounds);
  assert!((newest.bounds.size.height - window.frame.size.height).abs() <= 1.0, "{:?}", newest.bounds);
}
