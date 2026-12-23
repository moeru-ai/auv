//! Shared pieces of the live stream tests: the test-owned AppKit window
//! (`tests/fixtures/capture_stream_window.swift`) and latency summaries.
#![allow(dead_code)]
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use auv_driver_common::Window;
use auv_driver_macos::MacosDriverSession;

pub struct Fixture {
  child: Child,
  stdin: ChildStdin,
  lines: Receiver<String>,
  /// The fixture's CGWindowID, from its `ready` line.
  pub window_id: String,
}

impl Fixture {
  pub fn spawn() -> Self {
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
      stdin,
      lines,
      window_id: String::new(),
    }
  }

  /// The next stdout line, which must start with `prefix`; returns the rest.
  pub fn expect(&self, prefix: &str, timeout: Duration) -> String {
    let line = self.lines.recv_timeout(timeout).unwrap_or_else(|error| panic!("fixture did not print `{prefix}`: {error}"));
    line.strip_prefix(prefix).unwrap_or_else(|| panic!("expected `{prefix}`, got `{line}`")).trim().to_string()
  }

  pub fn send(&mut self, command: &str) {
    writeln!(self.stdin, "{command}").expect("write to the fixture");
  }
}

impl Drop for Fixture {
  fn drop(&mut self) {
    let _ = self.child.kill();
    let _ = self.child.wait();
  }
}

pub fn fixture_window(session: &MacosDriverSession, window_id: &str) -> Window {
  let deadline = Instant::now() + Duration::from_secs(5);
  loop {
    if let Some(window) = session.window().list().unwrap().into_iter().find(|window| window.reference.id == window_id) {
      return window;
    }
    assert!(Instant::now() < deadline, "fixture window {window_id} was not listed");
    std::thread::sleep(Duration::from_millis(50));
  }
}

pub fn percentile(sorted: &[f64], p: f64) -> f64 {
  sorted[((sorted.len() - 1) as f64 * p).round() as usize]
}

pub fn summary(values: &mut [f64]) -> String {
  values.sort_by(f64::total_cmp);
  format!("p50 {:.2} ms, p95 {:.2} ms, max {:.2} ms", percentile(values, 0.5), percentile(values, 0.95), values[values.len() - 1])
}
