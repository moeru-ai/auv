#![cfg(target_os = "macos")]

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use auv_driver_common::{ClickOptions, Driver, InputPolicy, MouseButton, WindowInput, WindowPoint};
use auv_driver_macos::MacosDriver;

const CONTENT_HEIGHT: f64 = 360.0;

struct Receiver {
  child: Child,
  events: mpsc::Receiver<String>,
  window_id: String,
}

impl Receiver {
  fn open() -> Self {
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/background_click.swift");
    let mut child = Command::new("swift").arg(script).stdout(Stdio::piped()).spawn().unwrap();
    let stdout = child.stdout.take().unwrap();
    let (send, events) = mpsc::channel();
    let mut receiver = Self {
      child,
      events,
      window_id: String::new(),
    };
    std::thread::spawn(move || {
      for line in BufReader::new(stdout).lines().map_while(Result::ok) {
        if send.send(line).is_err() {
          break;
        }
      }
    });
    let ready = receiver.events.recv_timeout(Duration::from_secs(20)).expect("receiver did not become ready in the background");
    receiver.window_id = ready.strip_prefix("ready ").expect("ready line").to_string();
    receiver
  }

  /// Waits for the first control receipt, then keeps listening for duplicates.
  fn receipts(&self) -> (Vec<String>, Vec<String>) {
    let (mut lifecycle, mut controls) = (Vec::new(), Vec::new());
    loop {
      let wait = if controls.is_empty() { 2_000 } else { 300 };
      match self.events.recv_timeout(Duration::from_millis(wait)) {
        Ok(event) if event == "active" || event == "inactive" => lifecycle.push(event),
        Ok(event) => controls.push(event),
        Err(RecvTimeoutError::Timeout) => return (lifecycle, controls),
        Err(RecvTimeoutError::Disconnected) => panic!("receiver exited"),
      }
    }
  }
}

impl Drop for Receiver {
  fn drop(&mut self) {
    let _ = self.child.kill();
    let _ = self.child.wait();
  }
}

fn click_five_times(receiver: &Receiver, button: MouseButton, y_from_top: f64, expected: &str) -> Vec<Vec<String>> {
  let session = MacosDriver::new().open_local().unwrap();
  let observe =
    || session.window().list().unwrap().into_iter().find(|window| window.reference.id == receiver.window_id).expect("receiver window");
  let window = observe();
  let y = window.frame.size.height - CONTENT_HEIGHT + y_from_top;
  let options = ClickOptions {
    button,
    policy: InputPolicy::BackgroundOnly,
    ..Default::default()
  };
  (1..=5)
    .map(|i| {
      session.window().click(&window, WindowPoint::new(100.0, y), options.clone()).unwrap();
      let (lifecycle, controls) = receiver.receipts();
      assert_eq!(controls, [expected], "{expected} click {i}");
      assert_eq!(observe().frame, window.frame, "window moved or resized on {expected} click {i}");
      lifecycle
    })
    .collect()
}

// ROOT CAUSE:
//
// If a compatibility click was posted through both SkyLight and the public PID
// route, NSButton could lose its action because a second down arrived during
// tracking, and web content received one right click twice.
//
// Before the fix, `native` was missing and `web-right` arrived twice.
// The fix keeps one post per event. The primer must not resize the window.
#[test]
#[ignore = "opens a background AppKit receiver and requires Accessibility"]
fn background_clicks_fire_once_without_resizing() {
  let receiver = Receiver::open();
  let native = click_five_times(&receiver, MouseButton::Left, CONTENT_HEIGHT - 166.0, "native");
  let right = click_five_times(&receiver, MouseButton::Right, 50.0, "web-right");
  assert!(native.iter().chain(&right).all(Vec::is_empty), "receiver activation changed: {native:?} {right:?}");
}
