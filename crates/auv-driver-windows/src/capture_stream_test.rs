use super::*;

fn live() -> Sighting {
  Sighting {
    exists: true,
    ..Sighting::default()
  }
}

const MS: i64 = 1_000_000;

#[test]
fn the_frame_clock_numbers_delivered_frames_from_one() {
  let mut clock = FrameClock::default();

  assert_eq!(clock.deliver(Some(1_000)), 1);
  assert_eq!(clock.deliver(Some(1_167)), 2);
  assert_eq!(clock.deliver(None), 3);
}

// ROOT CAUSE:
//
// With the display off WGC falls back to the DWM composition timer and can deliver the same
// `SystemRelativeTime` twice (42-44 times per 20 s, measured on dev/neko/video-stream-faster,
// T-172 §6). Delivering both would hand consumers one frame twice under two sequence numbers.
//
// The fix drops a frame whose OS time is not later than the last delivered one.
#[test]
fn the_frame_clock_recognizes_a_repeated_or_older_source_time() {
  let mut clock = FrameClock::default();
  assert!(!clock.is_repeat(Some(1_000)));
  clock.deliver(Some(1_000));

  assert!(clock.is_repeat(Some(1_000)));
  assert!(clock.is_repeat(Some(999)));
  assert!(!clock.is_repeat(Some(1_001)));
}

#[test]
fn a_frame_without_a_source_time_is_never_a_repeat() {
  let mut clock = FrameClock::default();
  clock.deliver(Some(1_000));
  assert!(!clock.is_repeat(None));

  // It does not reset the last delivered time either.
  clock.deliver(None);
  assert!(clock.is_repeat(Some(1_000)));
}

#[test]
fn the_pacer_delivers_the_first_frame_at_once() {
  let pacer = FramePacer::new(60);

  assert_eq!(pacer.wait_ns(123 * MS), None);
}

#[test]
fn the_pacer_holds_a_frame_that_comes_before_the_next_interval() {
  let mut pacer = FramePacer::new(60);
  pacer.delivered(0);

  // A 120 Hz frame 8.3 ms later waits until a quarter interval before the 16.7 ms due time.
  assert_eq!(pacer.wait_ns(8_333_333), Some(4_166_667));
  // Compositor jitter just before the due time does not hold a frame.
  assert_eq!(pacer.wait_ns(15 * MS), None);
}

#[test]
fn the_pacer_does_not_hold_frames_slower_than_its_rate() {
  let mut pacer = FramePacer::new(60);
  for frame in 0..30 {
    let now = frame * 33 * MS;
    assert_eq!(pacer.wait_ns(now), None, "a 30 fps frame {frame} was held");
    pacer.delivered(now);
  }
}

// A burst faster than the rate must not raise the long-run rate above `max_fps`, even though each
// delivery may go out a quarter interval early.
#[test]
fn the_pacer_keeps_the_long_run_rate_at_or_below_max_fps() {
  let mut pacer = FramePacer::new(60);
  let mut delivered = 0;
  // A 144 Hz source for one second, each frame delivered as soon as the pacer allows.
  let mut now = 0;
  while now < 1_000 * MS {
    if pacer.wait_ns(now).is_none() {
      pacer.delivered(now);
      delivered += 1;
    }
    now += 6_944_444;
  }

  assert!((55..=61).contains(&delivered), "{delivered} deliveries in one second at 60 fps");
}

#[test]
fn the_pacer_starts_a_new_schedule_after_a_quiet_period() {
  let mut pacer = FramePacer::new(60);
  pacer.delivered(0);
  pacer.delivered(1_000 * MS);

  // The quiet second banked nothing: the next frame waits for the interval after 1 s.
  assert!(pacer.wait_ns(1_001 * MS).is_some());
}

#[test]
fn a_zero_frame_rate_paces_at_one_frame_per_second() {
  let mut pacer = FramePacer::new(0);
  pacer.delivered(0);

  assert!(pacer.wait_ns(500 * MS).is_some());
  assert_eq!(pacer.wait_ns(1_000 * MS), None);
}

#[test]
fn console_display_state_values_map_to_display_power() {
  assert_eq!(DisplayPower::from_console_display_state(0), DisplayPower::Off);
  assert_eq!(DisplayPower::from_console_display_state(1), DisplayPower::On);
  assert_eq!(DisplayPower::from_console_display_state(2), DisplayPower::Dimmed);
  assert_eq!(DisplayPower::from_console_display_state(7), DisplayPower::Unknown);
  // The stream's "not reported yet" value.
  assert_eq!(DisplayPower::from_console_display_state(u32::MAX), DisplayPower::Unknown);
}

#[test]
fn a_visible_window_on_a_display_that_is_on_is_live() {
  assert_eq!(condition(&live()), Condition::Live);
}

#[test]
fn a_display_that_is_off_is_reported_as_display_off() {
  let sighting = Sighting {
    display_off: true,
    ..live()
  };

  assert_eq!(condition(&sighting), Condition::DisplayOff);
}

#[test]
fn a_minimized_window_suspends_the_stream_even_with_the_display_off() {
  let sighting = Sighting {
    minimized: true,
    display_off: true,
    ..live()
  };

  assert_eq!(condition(&sighting), Condition::Suspended("the window is minimized"));
}

#[test]
fn a_cloaked_window_suspends_the_stream() {
  let sighting = Sighting {
    cloaked: true,
    ..live()
  };

  assert!(matches!(condition(&sighting), Condition::Suspended(reason) if reason.contains("cloaked")));
}

#[test]
fn a_closed_window_loses_the_stream_before_anything_else() {
  let gone = Sighting {
    exists: false,
    minimized: true,
    display_off: true,
    ..Sighting::default()
  };
  let closed_item = Sighting {
    item_closed: true,
    ..live()
  };

  assert_eq!(condition(&gone), Condition::Lost("the window was closed".to_string()));
  assert_eq!(condition(&closed_item), Condition::Lost("the window was closed".to_string()));
}

#[test]
fn a_failed_capture_session_loses_the_stream() {
  let sighting = Sighting {
    failure: Some("TryGetNextFrame failed: device removed".to_string()),
    minimized: true,
    ..live()
  };

  assert_eq!(condition(&sighting), Condition::Lost("the capture session failed: TryGetNextFrame failed: device removed".to_string()));
}

/// Live checks against a real window and WGC. They need an interactive desktop (session 1 on
/// luoling-windows-11): `cargo test -p auv-driver-windows --lib capture_stream -- --ignored
/// --test-threads=1 --nocapture`.
#[cfg(target_os = "windows")]
mod live {
  use std::sync::atomic::{AtomicU32, Ordering};
  use std::sync::{Arc, Mutex};
  use std::time::{Duration, Instant};

  use auv_driver_common::geometry::Rect;
  use auv_driver_common::window::{Window, WindowRef};
  use auv_driver_common::{CaptureStream, CoordinateSpace, FrameSink, StreamConfig, StreamFrame, StreamInterruption};
  use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
  use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, InvalidateRect, PAINTSTRUCT, UpdateWindow,
  };
  use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, MSG, PM_REMOVE, PeekMessageW, RegisterClassW,
    SW_MINIMIZE, SW_RESTORE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos, ShowWindow, WINDOW_EX_STYLE, WM_PAINT, WNDCLASSW,
    WS_OVERLAPPEDWINDOW, WS_VISIBLE,
  };
  use windows::core::w;

  use super::super::native::open_window_stream;

  /// The fixture's fill color as `0x00BBGGRR`.
  static FILL: AtomicU32 = AtomicU32::new(0x0000_00FF);
  /// One window and one WGC stream at a time: the fixture class and its color are process-wide.
  static LIVE: Mutex<()> = Mutex::new(());

  unsafe extern "system" fn paint(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if message == WM_PAINT {
      let mut paint = PAINTSTRUCT::default();
      // SAFETY: a WM_PAINT handler on the window's own thread, with valid out parameters.
      unsafe {
        let dc = BeginPaint(hwnd, &mut paint);
        let mut client = RECT::default();
        let _ = GetClientRect(hwnd, &mut client);
        let brush = CreateSolidBrush(COLORREF(FILL.load(Ordering::Relaxed)));
        FillRect(dc, &client, brush);
        let _ = DeleteObject(brush);
        let _ = EndPaint(hwnd, &paint);
      }
      return LRESULT(0);
    }
    // SAFETY: forwards the unchanged arguments the OS passed.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
  }

  struct Fixture {
    hwnd: HWND,
    window: Window,
  }

  impl Fixture {
    /// A visible window that was moved once after creation, so its DWM frame already is the
    /// visible frame and a later resize keeps its invisible border.
    fn open() -> Self {
      assert!(crate::dpi::set_process_per_monitor_aware(), "the test process is per-monitor DPI aware");
      crate::desktop::ensure_input_desktop();
      FILL.store(0x0000_00FF, Ordering::Relaxed);
      let class = WNDCLASSW {
        lpfnWndProc: Some(paint),
        lpszClassName: w!("AuvCaptureStreamLiveTest"),
        ..Default::default()
      };
      // SAFETY: a static class name and a window procedure that lives for the process. A second
      // registration of the class fails harmlessly.
      let hwnd = unsafe {
        let _ = RegisterClassW(&class);
        CreateWindowExW(
          WINDOW_EX_STYLE::default(),
          class.lpszClassName,
          w!("AUV capture stream live test"),
          WS_OVERLAPPEDWINDOW | WS_VISIBLE,
          200,
          200,
          480,
          360,
          None,
          None,
          None,
          None,
        )
      }
      .expect("failed to create the test window");
      // SAFETY: this test owns the window.
      unsafe {
        let _ = SetWindowPos(hwnd, None, 220, 210, 0, 0, SWP_NOSIZE | SWP_NOZORDER);
      }
      pump_until(Duration::from_millis(300), || false);
      let frame = crate::window::frame_of(hwnd.0 as isize).expect("the test window has a frame");
      let window = Window {
        reference: WindowRef {
          id: (hwnd.0 as isize).to_string(),
        },
        title: Some("AUV capture stream live test".to_string()),
        app_name: None,
        application_id: None,
        process_id: Some(std::process::id()),
        frame,
        coordinate_space: CoordinateSpace::Screen,
        is_main: true,
        is_visible: true,
        state: Default::default(),
      };
      Self { hwnd, window }
    }

    fn fill(&self, color_bgr: u32) {
      FILL.store(color_bgr, Ordering::Relaxed);
      // SAFETY: this test owns the window; repaints synchronously on this thread.
      unsafe {
        let _ = InvalidateRect(self.hwnd, None, true);
        let _ = UpdateWindow(self.hwnd);
      }
    }
  }

  impl Drop for Fixture {
    fn drop(&mut self) {
      // SAFETY: this test owns the window; destroying it twice fails harmlessly.
      unsafe {
        let _ = DestroyWindow(self.hwnd);
      }
    }
  }

  /// Pumps this thread's messages until `done` or the deadline. The fixture window lives on the
  /// test thread, so it repaints only while the test pumps.
  fn pump_until(timeout: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
      let mut message = MSG::default();
      // SAFETY: valid out parameter; dispatches messages of this thread's windows.
      unsafe {
        while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
          DispatchMessageW(&message);
        }
      }
      if done() {
        return true;
      }
      if Instant::now() >= deadline {
        return false;
      }
      std::thread::sleep(Duration::from_millis(5));
    }
  }

  #[derive(Debug)]
  enum Event {
    Frame(StreamFrame),
    Interrupted(StreamInterruption),
    Resumed,
  }

  #[derive(Default)]
  struct Recorder {
    events: Mutex<Vec<Event>>,
    calls_from_other_threads: AtomicU32,
    thread: Mutex<Option<std::thread::ThreadId>>,
  }

  impl Recorder {
    fn push(&self, event: Event) {
      let current = std::thread::current().id();
      let mut thread = self.thread.lock().unwrap();
      if thread.get_or_insert(current) != &current {
        self.calls_from_other_threads.fetch_add(1, Ordering::Relaxed);
      }
      drop(thread);
      self.events.lock().unwrap().push(event);
    }

    fn frames(&self) -> Vec<StreamFrame> {
      let events = self.events.lock().unwrap();
      events
        .iter()
        .filter_map(|event| match event {
          Event::Frame(frame) => Some(frame.clone()),
          _ => None,
        })
        .collect()
    }

    fn len(&self) -> usize {
      self.events.lock().unwrap().len()
    }

    fn any(&self, matches: impl Fn(&Event) -> bool) -> bool {
      self.events.lock().unwrap().iter().any(matches)
    }
  }

  impl FrameSink for Recorder {
    fn frame(&self, frame: StreamFrame) {
      self.push(Event::Frame(frame));
    }

    fn unchanged(&self, _arrival_time_ns: i64) {}

    fn interrupted(&self, interruption: StreamInterruption) {
      self.push(Event::Interrupted(interruption));
    }

    fn resumed(&self) {
      self.push(Event::Resumed);
    }
  }

  fn center_rgb(frame: &StreamFrame) -> [u8; 3] {
    let capture = frame.to_capture().expect("the frame reads back to the CPU");
    let pixel = capture.image.get_pixel(capture.image.width() / 2, capture.image.height() / 2);
    [pixel[0], pixel[1], pixel[2]]
  }

  fn wait_for_color(recorder: &Recorder, rgb: [u8; 3]) -> StreamFrame {
    let mut found = None;
    let seen = pump_until(Duration::from_secs(3), || {
      found = recorder.frames().into_iter().rev().find(|frame| center_rgb(frame) == rgb);
      found.is_some()
    });
    assert!(seen, "no frame showed {rgb:?}");
    found.unwrap()
  }

  #[test]
  #[ignore = "needs an interactive desktop: opens a window and a WGC capture session"]
  fn a_resident_stream_delivers_repaints_on_the_qpc_clock_from_one_thread() {
    let _live = LIVE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let fixture = Fixture::open();
    let recorder = Arc::new(Recorder::default());
    let before = auv_driver_common::host_monotonic_ns();
    let mut stream = open_window_stream(&fixture.window, StreamConfig::default(), recorder.clone()).expect("failed to open the stream");

    let red = wait_for_color(&recorder, [255, 0, 0]);
    fixture.fill(0x0000_FF00);
    let green = wait_for_color(&recorder, [0, 255, 0]);
    stream.stop().unwrap();
    let after = auv_driver_common::host_monotonic_ns();

    println!("red {:?}, green {:?}, counters {:?}", red.time, green.time, stream.counters());
    assert!(red.time.source_sequence < green.time.source_sequence);
    assert!(before <= red.time.arrival_time_ns && red.time.arrival_time_ns < green.time.arrival_time_ns);
    assert!(green.time.arrival_time_ns <= after);
    let source = green.time.source_time_ns.expect("WGC reported no SystemRelativeTime");
    assert!((green.time.arrival_time_ns - source).abs() < 1_000_000_000, "the source time is off the QPC clock");
    assert_eq!(green.backend, "wgc.windows.stream");
    assert!(green.pixel_size.width > 0 && green.pixel_size.height > 0);
    let sequences: Vec<u64> = recorder.frames().iter().map(|frame| frame.time.source_sequence).collect();
    assert!(sequences.windows(2).all(|pair| pair[0] < pair[1]), "sequences are not strictly increasing: {sequences:?}");
    assert_eq!(recorder.calls_from_other_threads.load(Ordering::Relaxed), 0, "the sink was called from two threads");
  }

  // ROOT CAUSE:
  //
  // If a still window was resized, no frame at the new size ever arrived, because the frame that
  // triggered `Recreate` was dropped, the window's repaint had been rendered into the old pool and
  // was dropped as stale, and the compositor sends nothing for a window that does not change.
  //
  // Before the fix, the stream kept its old size forever (4 of 4 live runs on Windows 11).
  // The fix keeps the recreate for windows that keep drawing and reopens the session when a
  // recreated pool gets no frame within `RECREATE_GRACE`, so this still fixture may reopen once.
  #[test]
  #[ignore = "needs an interactive desktop: opens a window and a WGC capture session"]
  fn a_resident_stream_follows_a_resize_in_place() {
    let _live = LIVE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let fixture = Fixture::open();
    let recorder = Arc::new(Recorder::default());
    let mut stream = open_window_stream(&fixture.window, StreamConfig::default(), recorder.clone()).expect("failed to open the stream");
    let first = wait_for_color(&recorder, [255, 0, 0]);

    // SAFETY: this test owns the window.
    unsafe {
      let _ = SetWindowPos(fixture.hwnd, None, 0, 0, 640, 480, SWP_NOMOVE | SWP_NOZORDER);
    }
    let grown =
      pump_until(Duration::from_secs(3), || recorder.frames().last().is_some_and(|frame| frame.pixel_size.width > first.pixel_size.width));
    // The counters are refreshed on the stream thread's tick, after the frame.
    pump_until(Duration::from_secs(1), || stream.counters().recreates >= 1);
    let counters = stream.counters();
    stream.stop().unwrap();

    println!("first {:?}, counters {counters:?}", first.pixel_size);
    assert!(grown, "no frame at the new size arrived");
    assert!(!recorder.any(|event| matches!(event, Event::Interrupted(StreamInterruption::Lost { .. }))));
    // The border did not change, so the pool was recreated in place first. A still window then
    // gets at most one fallback reopen.
    assert!(counters.recreates >= 1, "{counters:?}");
    assert!(counters.reopens <= 1, "{counters:?}");
    let last = recorder.frames().pop().unwrap();
    assert_eq!(center_rgb(&last), [255, 0, 0]);
    assert!(
      (last.bounds.size.width - f64::from(last.pixel_size.width)).abs() <= 1.0,
      "bounds {:?} vs pixels {:?}",
      last.bounds,
      last.pixel_size
    );
  }

  #[test]
  #[ignore = "needs an interactive desktop: opens a window and a WGC capture session"]
  fn a_minimized_window_suspends_its_stream_until_restored() {
    let _live = LIVE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let fixture = Fixture::open();
    let recorder = Arc::new(Recorder::default());
    let mut stream = open_window_stream(&fixture.window, StreamConfig::default(), recorder.clone()).expect("failed to open the stream");
    let before = wait_for_color(&recorder, [255, 0, 0]);

    // SAFETY: this test owns the window.
    unsafe {
      let _ = ShowWindow(fixture.hwnd, SW_MINIMIZE);
    }
    let suspended =
      pump_until(Duration::from_secs(3), || recorder.any(|event| matches!(event, Event::Interrupted(StreamInterruption::Suspended { .. }))));
    assert!(suspended, "minimizing did not suspend the stream");
    let frames_while_minimized = recorder.frames().len();
    // SAFETY: this test owns the window.
    unsafe {
      let _ = ShowWindow(fixture.hwnd, SW_RESTORE);
    }
    // NOTICE: right after the console display wakes, Windows can still report it as off for a
    // few seconds, so the stream first sends `DisplayOff` and only then `Resumed`. The longer wait
    // covers that transient; a display that stays off is an environment problem, reported below.
    let resumed = pump_until(Duration::from_secs(10), || recorder.any(|event| matches!(event, Event::Resumed)));
    let display_off = recorder.any(|event| matches!(event, Event::Interrupted(StreamInterruption::DisplayOff { .. })));
    fixture.fill(0x00FF_0000);
    let after = wait_for_color(&recorder, [0, 0, 255]);
    let counters = stream.counters();
    stream.stop().unwrap();

    println!("frames before minimize {frames_while_minimized}, counters {counters:?}");
    assert!(resumed || !display_off, "the console display stayed off, so the stream could not resume; wake the display and rerun");
    assert!(resumed, "restoring did not resume the stream");
    // The title-bar-sized frames of the minimized window never reached the sink.
    assert_eq!(after.pixel_size, before.pixel_size);
    assert!(!recorder.any(|event| matches!(event, Event::Interrupted(StreamInterruption::Lost { .. }))));
  }

  // ROOT CAUSE:
  //
  // If a minimized window's stream failed with a device-lost message, every 100 ms look reset the
  // shared D3D11 device, because the failed stream stays in place until the window is restored and
  // each look took the message alone as proof of a loss.
  //
  // Before the fix, the device that the other streams, captures and encoders had just reopened on
  // was dropped every tick, so an encoder opened on the shared device refused the other stream's
  // frames as coming from "another D3D11 device".
  // The fix resets the shared device only when it reports itself removed, at most once per loss,
  // and only when the stream is about to reopen, so a minimized stream leaves the device alone.
  #[test]
  #[ignore = "needs an interactive desktop: opens a window and a WGC capture session"]
  fn a_minimized_stream_that_failed_does_not_reset_the_shared_device() {
    let _live = LIVE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let minimized = Fixture::open();
    let other = Fixture::open();
    let minimized_recorder = Arc::new(Recorder::default());
    let other_recorder = Arc::new(Recorder::default());
    let mut minimized_stream =
      open_window_stream(&minimized.window, StreamConfig::default(), minimized_recorder.clone()).expect("failed to open the first stream");
    let mut other_stream =
      open_window_stream(&other.window, StreamConfig::default(), other_recorder.clone()).expect("failed to open the second stream");
    let before = wait_for_color(&minimized_recorder, [255, 0, 0]);
    wait_for_color(&other_recorder, [255, 0, 0]);
    let device = crate::wgc::get_or_init_d3d_context().expect("the shared device");

    // SAFETY: this test owns the window.
    unsafe {
      let _ = ShowWindow(minimized.hwnd, SW_MINIMIZE);
    }
    let suspended = pump_until(Duration::from_secs(3), || {
      minimized_recorder.any(|event| matches!(event, Event::Interrupted(StreamInterruption::Suspended { .. })))
    });
    assert!(suspended, "minimizing did not suspend the stream");
    // The shared device is healthy, so this message alone must not count as a device loss.
    minimized_stream.fail_session("TryGetNextFrame failed: DXGI_ERROR_DEVICE_REMOVED (0x887A0005)");
    // Several looks of the stream thread, while the other window keeps repainting.
    other.fill(0x0000_FF00);
    wait_for_color(&other_recorder, [0, 255, 0]);
    pump_until(Duration::from_millis(800), || false);
    let device_while_minimized = crate::wgc::get_or_init_d3d_context().expect("the shared device");
    let replaced_while_minimized = !Arc::ptr_eq(&device, &device_while_minimized);

    // SAFETY: this test owns the window.
    unsafe {
      let _ = ShowWindow(minimized.hwnd, SW_RESTORE);
    }
    let resumed = pump_until(Duration::from_secs(10), || minimized_recorder.any(|event| matches!(event, Event::Resumed)));
    minimized.fill(0x00FF_0000);
    let after = wait_for_color(&minimized_recorder, [0, 0, 255]);
    let device_after_restore = crate::wgc::get_or_init_d3d_context().expect("the shared device");
    let counters = minimized_stream.counters();
    minimized_stream.stop().unwrap();
    other_stream.stop().unwrap();

    println!("counters of the minimized stream {counters:?}, of the other stream {:?}", other_stream.counters());
    assert!(!replaced_while_minimized, "the shared device was reset while the failed stream's window was minimized");
    assert!(Arc::ptr_eq(&device, &device_after_restore), "the shared device was reset although it was not removed");
    assert!(resumed, "restoring did not resume the stream");
    // The failed session was reopened on the same device once the window came back.
    assert!(counters.reopens >= 1, "{counters:?}");
    assert_eq!(after.pixel_size, before.pixel_size);
    assert!(!minimized_recorder.any(|event| matches!(event, Event::Interrupted(StreamInterruption::Lost { .. }))));
    assert!(!other_recorder.any(|event| matches!(event, Event::Interrupted(StreamInterruption::Lost { .. }))));
  }

  #[test]
  #[ignore = "needs an interactive desktop: opens a window and a WGC capture session"]
  fn a_closed_window_loses_its_stream() {
    let _live = LIVE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let fixture = Fixture::open();
    let recorder = Arc::new(Recorder::default());
    let _stream = open_window_stream(&fixture.window, StreamConfig::default(), recorder.clone()).expect("failed to open the stream");
    wait_for_color(&recorder, [255, 0, 0]);

    drop(fixture);
    let lost =
      pump_until(Duration::from_secs(3), || recorder.any(|event| matches!(event, Event::Interrupted(StreamInterruption::Lost { .. }))));

    assert!(lost, "closing the window did not lose the stream");
  }

  #[test]
  #[ignore = "needs an interactive desktop: opens a window and a WGC capture session"]
  fn a_stopped_stream_never_calls_its_sink_again() {
    let _live = LIVE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let fixture = Fixture::open();
    let recorder = Arc::new(Recorder::default());
    let mut stream = open_window_stream(&fixture.window, StreamConfig::default(), recorder.clone()).expect("failed to open the stream");
    wait_for_color(&recorder, [255, 0, 0]);

    stream.stop().unwrap();
    let calls = recorder.len();
    fixture.fill(0x0000_FF00);
    // Nothing can be awaited here: the assertion is that no event comes. Give a repaint time to
    // reach WGC while pumping.
    pump_until(Duration::from_millis(300), || false);

    assert_eq!(recorder.len(), calls);
  }

  #[test]
  #[ignore = "needs an interactive desktop: opens a window and a WGC capture session"]
  fn the_driver_session_opens_window_streams() {
    use auv_driver_common::{CaptureStreamCapability, Driver};

    let _live = LIVE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let fixture = Fixture::open();
    let recorder = Arc::new(Recorder::default());
    let session = crate::WindowsDriver::new().open_local().unwrap();
    let mut stream =
      session.open_window_stream(&fixture.window, StreamConfig::default(), recorder.clone()).expect("failed to open the stream");

    wait_for_color(&recorder, [255, 0, 0]);
    stream.stop().unwrap();
  }

  #[test]
  fn a_logical_resolution_stream_is_unsupported() {
    let window = Window {
      reference: WindowRef {
        id: "0".to_string(),
      },
      title: None,
      app_name: None,
      application_id: None,
      process_id: None,
      frame: Rect::new(0.0, 0.0, 1.0, 1.0),
      coordinate_space: CoordinateSpace::Screen,
      is_main: false,
      is_visible: false,
      state: Default::default(),
    };
    let mut config = StreamConfig::default();
    config.resolution = auv_driver_common::CaptureResolution::Logical;

    let error = open_window_stream(&window, config, Arc::new(Recorder::default())).err().expect("a logical stream opened");

    assert!(error.to_string().contains("logical-resolution"), "{error}");
  }
}
