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
use std::io::{BufRead, BufReader};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use auv_driver_common::Driver;
use auv_driver_common::{CaptureStreamCapability, FrameSink, StreamConfig, StreamFrame, StreamInterruption, Window, host_monotonic_ns};
use auv_driver_macos::{MacosDriver, MacosDriverSession};

struct Fixture {
  child: Child,
  /// Held open: the fixture exits when its stdin closes.
  _stdin: ChildStdin,
  lines: Receiver<String>,
  /// The fixture's CGWindowID, from its `ready` line.
  window_id: String,
}

impl Fixture {
  fn spawn() -> Self {
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/capture_stream_window.swift");
    let mut child =
      Command::new("swift").arg(script).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().expect("start the AppKit fixture window");
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let (send, lines) = mpsc::channel();
    std::thread::spawn(move || {
      for line in BufReader::new(stdout).lines() {
        if send.send(line.unwrap()).is_err() {
          break;
        }
      }
    });
    Self {
      child,
      _stdin: stdin,
      lines,
      window_id: String::new(),
    }
  }

  /// The next stdout line, which must start with `prefix`; returns the rest.
  fn expect(&self, prefix: &str, timeout: Duration) -> String {
    let line = self.lines.recv_timeout(timeout).unwrap_or_else(|error| panic!("fixture did not print `{prefix}`: {error}"));
    line.strip_prefix(prefix).unwrap_or_else(|| panic!("expected `{prefix}`, got `{line}`")).trim().to_string()
  }
}

impl Drop for Fixture {
  fn drop(&mut self) {
    let _ = self.child.kill();
    let _ = self.child.wait();
  }
}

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

fn fixture_window(session: &MacosDriverSession, window_id: &str) -> Window {
  let deadline = Instant::now() + Duration::from_secs(5);
  loop {
    if let Some(window) = session.window().list().unwrap().into_iter().find(|window| window.reference.id == window_id) {
      return window;
    }
    assert!(Instant::now() < deadline, "fixture window {window_id} was not listed");
    std::thread::sleep(Duration::from_millis(50));
  }
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
  sorted[((sorted.len() - 1) as f64 * p).round() as usize]
}

fn summary(values: &mut [f64]) -> String {
  values.sort_by(f64::total_cmp);
  format!("p50 {:.2} ms, p95 {:.2} ms, max {:.2} ms", percentile(values, 0.5), percentile(values, 0.95), values[values.len() - 1])
}

#[test]
#[ignore = "opens a test-owned AppKit window and streams it; requires Screen Recording permission"]
fn window_stream_delivers_timestamped_frames_of_an_animated_window() {
  let mut fixture = Fixture::spawn();
  fixture.window_id = fixture.expect("ready", Duration::from_secs(60));
  let session = MacosDriver::default().open_local().unwrap();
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
  assert!(state.interruptions.is_empty(), "stream was interrupted: {:?}", state.interruptions);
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
  assert!((newest.bounds.size.width - window.frame.size.width).abs() <= 1.0);
  assert!((newest.bounds.size.height - window.frame.size.height).abs() <= 1.0);
}

// ROOT CAUSE:
//
// If ScreenCaptureKit ended a stream on its own (the window closed,
// `didStopWithError`), stopping it afterwards called `stopCapture` on a dead
// `SCStream`, which fails.
//
// Before the fix, `stop()` returned a backend error for a stream that was
// already over.
// The fix keeps stopping an ended stream a quiet no-op.
#[test]
#[ignore = "opens a test-owned AppKit window and streams it; requires Screen Recording permission"]
fn stopping_a_stream_of_a_closed_window_is_a_no_op() {
  let mut fixture = Fixture::spawn();
  fixture.window_id = fixture.expect("ready", Duration::from_secs(60));
  let session = MacosDriver.open_local().unwrap();
  let window = fixture_window(&session, &fixture.window_id);
  let sink = Arc::new(RecordingSink::default());
  let mut stream = session.open_window_stream(&window, StreamConfig::default(), sink.clone()).expect("open the window stream");
  sink.wait_until(Duration::from_secs(5), "the first frame", |state| !state.frames.is_empty());

  fixture.send("close");
  fixture.expect("closed", Duration::from_secs(5));
  sink.wait_until(Duration::from_secs(5), "the stream to be lost", |state| {
    state.interruptions.iter().any(|interruption| matches!(interruption, StreamInterruption::Lost { .. }))
  });
  stream.stop().expect("stopping an ended stream is a no-op");
  stream.stop().expect("stopping twice is a no-op");
}
