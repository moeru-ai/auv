//! Live Linux window stream check against a GTK4 window the test owns
//! (`tests/fixtures/capture_stream_window.py`), never the user's desktop.
//!
//! Needs a Sway 1.12+ session (ext-image-copy-capture-v1 with foreign
//! toplevel sources), its `SWAYSOCK`, an AT-SPI bus, and PyGObject with
//! GTK 4. Run it from inside that session:
//!
//! ```text
//! cargo test -p auv-driver-linux --test window_stream -- --ignored --nocapture
//! ```
//!
//! It prints delivered fps, frame age (arrival minus source time) and frame
//! intervals, the numbers recorded as evidence for the stream backend.
#![cfg(target_os = "linux")]

use std::io::{BufRead, BufReader};
use std::num::NonZeroU32;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use auv_driver_common::{
  CaptureStreamCapability, Driver, FrameSink, StreamConfig, StreamFrame, StreamInterruption, Window, host_monotonic_ns,
};
use auv_driver_linux::{LinuxDriver, LinuxDriverSession};

struct Fixture {
  child: Child,
  /// Held open: the fixture quits when its stdin closes.
  _stdin: ChildStdin,
  lines: Receiver<String>,
  title: String,
}

impl Fixture {
  fn spawn() -> Self {
    let title = format!("AUV window stream fixture {}", std::process::id());
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/capture_stream_window.py");
    let mut child = Command::new("python3")
      .arg(script)
      .arg(&title)
      .stdin(Stdio::piped())
      .stdout(Stdio::piped())
      .spawn()
      .expect("start the GTK fixture window");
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
    let fixture = Self {
      child,
      _stdin: stdin,
      lines,
      title,
    };
    fixture.expect("ready", Duration::from_secs(30));
    fixture
  }

  fn expect(&self, line: &str, timeout: Duration) {
    let got = self.lines.recv_timeout(timeout).unwrap_or_else(|error| panic!("fixture did not print `{line}`: {error}"));
    assert_eq!(got, line);
  }

  /// The fixture's AT-SPI window; the toolkit registers it shortly after
  /// the window maps.
  fn window(&self, session: &LinuxDriverSession) -> Window {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
      let windows = session.window().list().unwrap_or_default();
      if let Some(window) = windows.into_iter().find(|window| window.title.as_deref() == Some(self.title.as_str())) {
        return window;
      }
      assert!(Instant::now() < deadline, "the fixture window never appeared on AT-SPI");
      std::thread::sleep(Duration::from_millis(100));
    }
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
  /// (arrival ns, source ns, pixel width, pixel height)
  frames: Vec<(i64, Option<i64>, u32, u32)>,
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

  fn wait_until(&self, timeout: Duration, what: &str, done: impl Fn(&Recorded) -> bool) {
    assert!(self.reaches(timeout, done), "timed out after {timeout:?} waiting for {what}");
  }
}

impl FrameSink for RecordingSink {
  fn frame(&self, frame: StreamFrame) {
    let mut state = self.state.lock().unwrap();
    if state.stopped {
      state.after_stop += 1;
    }
    state.frames.push((frame.time.arrival_time_ns, frame.time.source_time_ns, frame.pixel_size.width, frame.pixel_size.height));
    state.newest = Some(frame);
    self.changed.notify_all();
  }

  fn unchanged(&self, _arrival_time_ns: i64) {
    self.state.lock().unwrap().unchanged += 1;
  }

  fn interrupted(&self, interruption: StreamInterruption) {
    self.state.lock().unwrap().interruptions.push(interruption);
    self.changed.notify_all();
  }

  fn resumed(&self) {}
}

/// The content size (`window_rect`) Sway reports for the view titled
/// `title`, once a resize settled.
fn sway_content_size(title: &str) -> (u32, u32) {
  fn find(node: &serde_json::Value, title: &str) -> Option<(u32, u32)> {
    if node["name"] == title && node["pid"].is_number() {
      let rect = &node["window_rect"];
      return Some((rect["width"].as_u64()? as u32, rect["height"].as_u64()? as u32));
    }
    let children = node["nodes"].as_array().into_iter().chain(node["floating_nodes"].as_array()).flatten();
    children.into_iter().find_map(|child| find(child, title))
  }
  std::thread::sleep(Duration::from_millis(300));
  let tree = Command::new("swaymsg").args(["-t", "get_tree"]).output().expect("run swaymsg");
  let tree: serde_json::Value = serde_json::from_slice(&tree.stdout).expect("parse the Sway tree");
  find(&tree, title).expect("the fixture view is in the Sway tree")
}

fn summary(values: &mut [f64]) -> String {
  values.sort_by(f64::total_cmp);
  let at = |p: f64| values[((values.len() - 1) as f64 * p).round() as usize];
  format!("p50 {:.2} ms, p95 {:.2} ms, max {:.2} ms (n={})", at(0.5), at(0.95), at(1.0), values.len())
}

/// Streams the fixture for 5 s at `max_fps` and returns the delivered fps.
fn measure(session: &LinuxDriverSession, window: &Window, max_fps: u32) -> f64 {
  let sink = Arc::new(RecordingSink::default());
  let mut config = StreamConfig::default();
  config.max_fps = NonZeroU32::new(max_fps).unwrap();
  let opened = Instant::now();
  let mut stream = session.open_window_stream(window, config, sink.clone()).expect("open the window stream");
  sink.wait_until(Duration::from_secs(5), "the first frame", |state| !state.frames.is_empty());
  eprintln!("[max_fps {max_fps}] first frame {:.1} ms after open started", opened.elapsed().as_secs_f64() * 1e3);

  let start = host_monotonic_ns();
  let end = start + 5_000_000_000;
  sink.wait_until(Duration::from_secs(8), "5 s of frames", |state| state.frames.last().is_some_and(|frame| frame.0 >= end));
  let newest = sink.state.lock().unwrap().newest.clone().unwrap();
  let materialize = Instant::now();
  let capture = newest.to_capture().expect("materialize the newest frame");
  let materialize_ms = materialize.elapsed().as_secs_f64() * 1e3;
  stream.stop().expect("stop the stream");
  let stopped_at = {
    let mut state = sink.state.lock().unwrap();
    state.stopped = true;
    state.frames.len()
  };
  // NOTICE: an absence check needs some elapsed time to observe; stop() has
  // already joined the worker, so this only catches a broken join.
  std::thread::sleep(Duration::from_millis(250));

  let state = sink.state.lock().unwrap();
  assert!(state.interruptions.is_empty(), "no interruptions while streaming: {:?}", state.interruptions);
  assert_eq!(state.after_stop, 0, "no frames after stop");
  assert_eq!(state.frames.len(), stopped_at);
  let measured: Vec<_> = state.frames.iter().filter(|frame| frame.0 >= start && frame.0 < end).collect();
  let fps = measured.len() as f64 / 5.0;
  let mut ages: Vec<f64> =
    measured.iter().map(|frame| (frame.0 - frame.1.expect("toplevel frames carry a presentation time")) as f64 / 1e6).collect();
  let mut intervals: Vec<f64> = measured.windows(2).map(|pair| (pair[1].0 - pair[0].0) as f64 / 1e6).collect();
  eprintln!("[max_fps {max_fps}] delivered {} frames in 5 s: {fps:.1} fps ({} unchanged callbacks)", measured.len(), state.unchanged);
  eprintln!("[max_fps {max_fps}] frame age (arrival - source): {}", summary(&mut ages));
  eprintln!("[max_fps {max_fps}] arrival interval: {}", summary(&mut intervals));
  eprintln!(
    "[max_fps {max_fps}] frame {}x{} px, bounds {:?}, scale {}, to_capture {materialize_ms:.2} ms, backend {}",
    newest.pixel_size.width, newest.pixel_size.height, newest.bounds, newest.scale_factor, newest.backend
  );

  for pair in state.frames.windows(2) {
    assert!(pair[1].0 >= pair[0].0, "arrival times are monotonic");
  }
  assert!(ages.iter().all(|age| (-1.0..100.0).contains(age)), "source times are on the host clock: {ages:?}");
  assert_eq!((capture.image.width(), capture.image.height()), (newest.pixel_size.width, newest.pixel_size.height));
  assert_eq!(capture.backend, "linux.ext-image-copy-capture.stream.shm");
  // The fixture paints a white square on a coloured background: a blank or
  // uniform frame means the copy did not land in the buffer.
  let pixel = |x: u32, y: u32| capture.image.get_pixel(x, y).0;
  let background = pixel(0, capture.image.height() - 1);
  assert_ne!(background, [0, 0, 0, 0], "the frame has content");
  let row = capture.image.height() / 2;
  assert!((0..capture.image.width()).any(|x| pixel(x, row) == [255, 255, 255, 255]), "the fixture's white square is in the frame");
  fps
}

#[test]
#[ignore = "opens a test-owned GTK4 window and streams it; needs Sway 1.12+, AT-SPI and PyGObject"]
fn window_stream_delivers_timestamped_frames_of_an_animated_window() {
  let fixture = Fixture::spawn();
  let session = LinuxDriver::new().open_local().unwrap();
  let window = fixture.window(&session);

  let at_60 = measure(&session, &window, 60);
  assert!(at_60 >= 50.0, "an animated window on a 60 Hz output should stream at >= 50 fps, got {at_60:.1}");
  assert!(at_60 <= 63.0, "max_fps 60 caps delivery, got {at_60:.1}");
  let at_30 = measure(&session, &window, 30);
  assert!((25.0..=31.5).contains(&at_30), "max_fps 30 caps delivery near 30, got {at_30:.1}");
}

#[test]
#[ignore = "opens a test-owned GTK4 window and streams it; needs Sway 1.12+, AT-SPI and PyGObject"]
fn window_stream_follows_a_resized_window_and_reports_its_close() {
  let fixture = Fixture::spawn();
  let session = LinuxDriver::new().open_local().unwrap();
  let window = fixture.window(&session);
  let sink = Arc::new(RecordingSink::default());
  let _stream = session.open_window_stream(&window, StreamConfig::default(), sink.clone()).expect("open the window stream");
  sink.wait_until(Duration::from_secs(5), "the first frame", |state| !state.frames.is_empty());
  let first = *sink.state.lock().unwrap().frames.last().unwrap();

  // Sway tiles the fixture, so make it float before resizing it.
  let sway = |command: &str| {
    assert!(
      Command::new("swaymsg").arg(format!("[title=\"{}\"] {command}", fixture.title)).stdout(Stdio::null()).status().unwrap().success()
    )
  };
  // Floating restores the fixture's own 480x320 size; resize it only once
  // that frame arrived, or the client's configure ack overrides the resize.
  let requested = host_monotonic_ns();
  sway("floating enable");
  let floated = |frame: &(i64, Option<i64>, u32, u32)| (frame.2, frame.3) != (first.2, first.3);
  sink.wait_until(Duration::from_secs(3), "a frame of the floating size", |state| state.frames.iter().any(floated));
  let floating = *sink.state.lock().unwrap().frames.iter().find(|frame| floated(frame)).unwrap();
  eprintln!(
    "float: {}x{} -> {}x{} px, first new-size frame {:.1} ms after the request",
    first.2,
    first.3,
    floating.2,
    floating.3,
    (floating.0 - requested) as f64 / 1e6
  );

  let requested = host_monotonic_ns();
  sway("resize set 360 240");
  // `resize set` sizes the container; the content excludes Sway's border
  // and title bar, so read the content size Sway settled on.
  let content = sway_content_size(&fixture.title);
  assert_ne!(content, (floating.2, floating.3), "Sway resized the fixture");
  let reached = sink.reaches(Duration::from_secs(3), |state| state.frames.iter().any(|frame| (frame.2, frame.3) == content));
  let state = sink.state.lock().unwrap();
  let mut sizes: Vec<(u32, u32)> = state.frames.iter().map(|frame| (frame.2, frame.3)).collect();
  sizes.dedup();
  eprintln!("resize: frame sizes in order {sizes:?}, Sway content {content:?}");
  assert!(reached, "no frame of the resized content size within 3 s");
  let frame = state.frames.iter().find(|frame| (frame.2, frame.3) == content).unwrap();
  eprintln!("resize: first {}x{} px frame {:.1} ms after the request", frame.2, frame.3, (frame.0 - requested) as f64 / 1e6);
  assert!(state.interruptions.is_empty(), "a resize is not an interruption: {:?}", state.interruptions);
  let newest = state.newest.as_ref().unwrap();
  let capture = newest.to_capture().expect("materialize the resized frame");
  assert_eq!((capture.image.width(), capture.image.height()), (newest.pixel_size.width, newest.pixel_size.height));
  drop(state);

  drop(fixture);
  sink.wait_until(Duration::from_secs(3), "a lost stream after the window closed", |state| {
    state.interruptions.iter().any(|interruption| matches!(interruption, StreamInterruption::Lost { .. }))
  });
  eprintln!("close: {:?}", sink.state.lock().unwrap().interruptions);
}
