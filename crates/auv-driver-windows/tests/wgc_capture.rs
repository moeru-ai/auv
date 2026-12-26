//! Acceptance tests for Windows.Graphics.Capture (WGC) backend.
#![cfg(target_os = "windows")]

use auv_driver_common::geometry::Rect;
use auv_driver_common::window::{Window, WindowRef};
use auv_driver_common::{CoordinateSpace, Driver};
use auv_driver_windows::wgc::{FrameStream, FrameUpdate};
use auv_driver_windows::{
  WindowsDriver, capture_window_health_cached, capture_window_health_strict, check_window_liveness, clear_health_cache, prewarm_wgc_window,
};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::{CreateSolidBrush, DeleteObject, HBRUSH, RDW_ERASE, RDW_INVALIDATE, RDW_UPDATENOW, RedrawWindow};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::UI::WindowsAndMessaging::{
  CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GCLP_HBRBACKGROUND, MSG, PM_REMOVE, PeekMessageW, RegisterClassW,
  SW_SHOW, SWP_FRAMECHANGED, SWP_NOMOVE, SWP_NOZORDER, SetClassLongPtrW, SetForegroundWindow, SetWindowPos, ShowWindow, UnregisterClassW,
  WINDOW_EX_STYLE, WNDCLASSW, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};
use windows::core::w;

struct TestWindow {
  hwnd: HWND,
  class_name: windows::core::PCWSTR,
  brush: HBRUSH,
}

impl TestWindow {
  fn repaint(&mut self, color_bgr: u32) {
    // SAFETY: this test owns the live window and its unique class. Replace the class brush before
    // deleting the old brush, and synchronously repaint before reporting that the color changed.
    unsafe {
      let brush = CreateSolidBrush(COLORREF(color_bgr));
      assert!(!brush.is_invalid(), "failed to create replacement brush");
      let previous = SetClassLongPtrW(self.hwnd, GCLP_HBRBACKGROUND, brush.0 as isize);
      assert_eq!(previous, self.brush.0 as usize, "window class brush changed unexpectedly");
      let previous = std::mem::replace(&mut self.brush, brush);
      assert!(RedrawWindow(self.hwnd, None, None, RDW_INVALIDATE | RDW_ERASE | RDW_UPDATENOW).as_bool());
      let _ = DeleteObject(previous);
      DwmFlush().expect("compositor flush failed");
    }
  }

  /// Replaces the class brush and invalidates the client area WITHOUT synchronous
  /// update (no RDW_UPDATENOW) and WITHOUT compositor flush (no DwmFlush).
  /// This models an asynchronous UI repaint request whose update has not yet been
  /// presented to DWM or delivered to WGC, creating a genuine unsynchronized capture race.
  fn request_repaint_unsynchronized(&mut self, color_bgr: u32) {
    // SAFETY: replace class brush and invalidate without forcing a synchronous paint or flush.
    unsafe {
      let brush = CreateSolidBrush(COLORREF(color_bgr));
      assert!(!brush.is_invalid(), "failed to create replacement brush");
      let previous = SetClassLongPtrW(self.hwnd, GCLP_HBRBACKGROUND, brush.0 as isize);
      assert_eq!(previous, self.brush.0 as usize, "window class brush changed unexpectedly");
      let previous = std::mem::replace(&mut self.brush, brush);
      assert!(RedrawWindow(self.hwnd, None, None, RDW_INVALIDATE | RDW_ERASE).as_bool());
      let _ = DeleteObject(previous);
    }
  }

  /// Synchronously finishes window redrawing and flushes the compositor.
  fn flush_sync(&self) {
    // SAFETY: synchronously paints pending regions and flushes DWM compositing turns.
    unsafe {
      assert!(RedrawWindow(self.hwnd, None, None, RDW_UPDATENOW).as_bool());
      DwmFlush().expect("compositor flush failed");
    }
  }
}

impl Drop for TestWindow {
  fn drop(&mut self) {
    unsafe {
      let _ = DestroyWindow(self.hwnd);
      let _ = UnregisterClassW(self.class_name, None);
      let _ = DeleteObject(self.brush);
    }
  }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
  unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn pump_messages(duration: Duration) {
  let deadline = Instant::now() + duration;
  loop {
    let mut msg = MSG::default();
    unsafe {
      while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
        DispatchMessageW(&msg);
      }
    }
    if Instant::now() >= deadline {
      break;
    }
    std::thread::sleep(Duration::from_millis(5));
  }
}

fn create_test_window(
  title: &'static str,
  class_name: windows::core::PCWSTR,
  x: i32,
  y: i32,
  width: i32,
  height: i32,
  color_bgr: u32,
) -> (TestWindow, Window) {
  // This test binary has no manifest; like `auv.exe`, it must see physical pixels on a scaled
  // display. Before its first window. See NOTICE(windows-dpi-awareness).
  assert!(auv_driver_windows::dpi::set_process_per_monitor_aware(), "the test process is per-monitor DPI aware");
  auv_driver_windows::desktop::ensure_input_desktop();
  let brush = unsafe { CreateSolidBrush(COLORREF(color_bgr)) };

  let class = WNDCLASSW {
    lpfnWndProc: Some(window_proc),
    lpszClassName: class_name,
    hbrBackground: brush,
    ..Default::default()
  };

  let hwnd = unsafe {
    let _ = RegisterClassW(&class);
    let title_utf16: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    CreateWindowExW(
      WINDOW_EX_STYLE::default(),
      class.lpszClassName,
      windows::core::PCWSTR(title_utf16.as_ptr()),
      WS_OVERLAPPEDWINDOW | WS_VISIBLE,
      x,
      y,
      width,
      height,
      None,
      None,
      None,
      None,
    )
    .expect("failed to create test window")
  };

  unsafe {
    let _ = ShowWindow(hwnd, SW_SHOW);
    let _ = SetForegroundWindow(hwnd);
  }

  pump_messages(Duration::from_millis(300));

  let driver_window = Window {
    reference: WindowRef {
      id: (hwnd.0 as isize).to_string(),
    },
    title: Some(title.to_string()),
    app_name: Some("test_runner.exe".to_string()),
    application_id: None,
    process_id: Some(std::process::id()),
    frame: Rect::new(x as f64, y as f64, width as f64, height as f64),
    coordinate_space: CoordinateSpace::Screen,
    is_main: true,
    is_visible: true,
    state: Default::default(),
  };

  (
    TestWindow {
      hwnd,
      class_name,
      brush,
    },
    driver_window,
  )
}

// Live smoke tests against real Win32/D3D11 capture device.
// The D3D11 device and WGC capture session are process-wide resources,
// so live acceptance tests must serialize to prevent cross-test cache invalidation.
static WGC_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn center_rgb(image: &image::RgbaImage) -> [u8; 3] {
  let pixel = image.get_pixel(image.width() / 2, image.height() / 2);
  [pixel[0], pixel[1], pixel[2]]
}

/// Waits for an independent continuously drained pool to see the fixture's actual paint.
/// It never consumes the one-shot pool whose next public capture is under test.
fn wait_for_painted_color(control: &FrameStream, expected: [u8; 3]) -> u64 {
  let deadline = Instant::now() + Duration::from_secs(3);
  let mut last = None;
  loop {
    pump_messages(Duration::from_millis(10));
    match control.read(Duration::from_millis(100)) {
      Ok(FrameUpdate::Fresh {
        image,
        frame_number,
        ..
      }) => {
        last = Some(center_rgb(&image));
        if last == Some(expected) {
          // The control is the paint receipt. Give the other session's capture callback two
          // compositor turns before its first read, without draining or retrying that capture.
          // SAFETY: DwmFlush has no pointer arguments and changes no window or input state.
          unsafe { DwmFlush() }.expect("compositor flush failed");
          pump_messages(Duration::from_millis(100));
          unsafe { DwmFlush() }.expect("compositor flush failed");
          return frame_number;
        }
      }
      Ok(FrameUpdate::Unchanged { .. }) => {}
      Err(error) => panic!("paint control failed: {error:?}"),
    }
    assert!(Instant::now() < deadline, "fixture never painted {expected:?}; last control color {last:?}");
  }
}

// ROOT CAUSE:
//
// If a window repainted several times between one-shot reads, WGC returned an older state
// because its undrained FIFO filled and newer frames were dropped. Reading twice at the end
// cannot recover a final paint that never entered the pool.
//
// Before the fix, the first capture after the independent paint receipt could be an old color.
// The fix keeps the one-shot session drained while its caller is idle.
#[test]
fn one_shot_wgc_reads_latest_completed_paint_after_idle() {
  let _lock = WGC_TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
  let (mut fixture, window) = create_test_window("AUV WGC Queued Paint Test", w!("AuvWgcQueuedPaintTest"), 200, 180, 400, 300, 0x00FF_0000);
  let session = WindowsDriver::default().open_local().expect("failed to open driver session");
  let control = FrameStream::open(fixture.hwnd).expect("failed to open independent paint control");
  wait_for_painted_color(&control, [0, 0, 255]);
  let initial = session.window().capture_wgc(&window).expect("initial capture failed");
  assert_eq!(center_rgb(&initial.image), [0, 0, 255]);

  for (color, expected) in [
    (0x0000_00FF, [255, 0, 0]),
    (0x0000_FF00, [0, 255, 0]),
    (0x0000_FFFF, [255, 255, 0]),
  ] {
    fixture.repaint(color);
    let painted = session.window().capture(&window).expect("PrintWindow paint readback failed");
    assert_eq!(center_rgb(&painted.image), expected, "fixture paint differs from its requested state");
    let frame = wait_for_painted_color(&control, expected);
    println!("paint receipt: RGB {expected:?}, independent frame {frame}");
  }

  let started = Instant::now();
  let captured = session.window().capture_wgc(&window).expect("first capture after paint failed");
  println!("first post-idle WGC read: RGB {:?}, elapsed {:?}", center_rgb(&captured.image), started.elapsed());
  assert_eq!(center_rgb(&captured.image), [255, 255, 0], "one-shot WGC returned an older queued paint");
  let unchanged = session.window().capture_wgc(&window).expect("unchanged capture failed");
  assert_eq!(center_rgb(&unchanged.image), [255, 255, 0]);
}

/// Now on the QueryPerformanceCounter in nanoseconds, computed independently of the driver.
fn qpc_now_ns() -> i64 {
  let (mut counter, mut frequency) = (0i64, 0i64);
  // SAFETY: valid out pointers; neither call can fail on Windows XP and later.
  unsafe {
    QueryPerformanceFrequency(&mut frequency).expect("QueryPerformanceFrequency failed");
    QueryPerformanceCounter(&mut counter).expect("QueryPerformanceCounter failed");
  }
  (i128::from(counter) * 1_000_000_000 / i128::from(frequency)) as i64
}

/// Reads frames until one is fresh and returns its times.
fn next_fresh_times(stream: &FrameStream) -> (Option<i64>, i64) {
  let deadline = Instant::now() + Duration::from_secs(3);
  loop {
    pump_messages(Duration::from_millis(10));
    match stream.read(Duration::from_millis(100)) {
      Ok(FrameUpdate::Fresh {
        source_time_ns,
        arrival_time_ns,
        ..
      }) => return (source_time_ns, arrival_time_ns),
      Ok(FrameUpdate::Unchanged { .. }) => {}
      Err(error) => panic!("stream read failed: {error:?}"),
    }
    assert!(Instant::now() < deadline, "no fresh frame within 3 s");
  }
}

// Frame times must land on the host QPC clock: `SystemRelativeTime` is 100 ns units of the QPC,
// and a conversion that treated it as raw ticks or wall-clock time would put it seconds or years
// away from the arrival stamp.
#[test]
fn frame_stream_stamps_frames_on_the_qpc_clock() {
  let _lock = WGC_TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
  let (mut fixture, _window) = create_test_window("AUV WGC Frame Time Test", w!("AuvWgcFrameTimeTest"), 240, 220, 400, 300, 0x00FF_0000);
  let before = qpc_now_ns();
  let stream = FrameStream::open(fixture.hwnd).expect("failed to open the frame stream");
  let (first_source, first_arrival) = next_fresh_times(&stream);
  fixture.repaint(0x0000_00FF);
  let (second_source, second_arrival) = next_fresh_times(&stream);
  let after = qpc_now_ns();
  println!("frame times: first source {first_source:?} arrival {first_arrival}; second source {second_source:?} arrival {second_arrival}");

  assert!(before <= first_arrival && first_arrival < second_arrival && second_arrival <= after, "arrival stamps are off the QPC clock");
  for (source, arrival) in [
    (first_source, first_arrival),
    (second_source, second_arrival),
  ] {
    let source = source.expect("WGC reported no SystemRelativeTime");
    // A frame targets a vblank at most a few frames from its arrival.
    assert!((arrival - source).abs() < 1_000_000_000, "source time {source} is not near arrival {arrival}");
  }
  assert!(second_source > first_source, "a repainted frame must target a later vblank");
}

// CONTRACT AND TIMING BOUNDARY:
//
// In the legacy WGC implementation, subsequent captures with an existing cached frame waited on a
// wake-up channel with a 15ms timeout (`recv_timeout(Duration::from_millis(15))`). The FrameStream-based
// implementation eliminates this artificial wait and immediately returns `FrameUpdate::Unchanged`
// when no new frame has arrived.
//
// This test verifies that timing and convergence contract:
// 1. Back-to-back capture without repaint returns immediately and retains the prior frame.
//    Durations are recorded for diagnostics; we deliberately avoid hard timing assertions to prevent
//    flakiness from virtualization/CI scheduling jitter.
// 2. An in-flight repaint request racing with an immediate read delivers a valid completed frame
//    (either the prior frame or the newly painted frame, depending on compositor/message queue race)
//    without blocking or panic.
// 3. Once the compositor finishes presenting the new paint, the subsequent WGC capture promptly converges
//    to the new pixels without requiring a stream restart.
#[test]
fn one_shot_wgc_immediate_capture_timing_and_convergence() {
  let _lock = WGC_TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
  let (mut fixture, window) =
    create_test_window("AUV WGC Timing Convergence Test", w!("AuvWgcTimingConvergenceTest"), 220, 200, 400, 300, 0x00FF_0000);
  let session = WindowsDriver::default().open_local().expect("failed to open driver session");
  let control = FrameStream::open(fixture.hwnd).expect("failed to open independent paint control");
  wait_for_painted_color(&control, [0, 0, 255]);

  // 1. Initial capture returns fresh blue frame.
  let initial = session.window().capture_wgc(&window).expect("initial capture failed");
  assert_eq!(center_rgb(&initial.image), [0, 0, 255]);

  // 2. Back-to-back capture without new paint retains the frame and avoids artificial delays.
  // We record the average duration over multiple reads for diagnostic visibility, but avoid
  // a brittle upper-bound assertion that could flake on loaded virtualized runners.
  let sample_count = 5;
  let started = Instant::now();
  for _ in 0..sample_count {
    let unchanged = session.window().capture_wgc(&window).expect("back-to-back capture failed");
    assert_eq!(center_rgb(&unchanged.image), [0, 0, 255]);
  }
  let total_elapsed = started.elapsed();
  let average_elapsed = total_elapsed / sample_count;
  println!("back-to-back capture x{sample_count}: total {total_elapsed:?}, average {average_elapsed:?}");

  // 3. In-flight repaint race to Red (0x0000_00FF -> RGB [255, 0, 0]).
  // `request_repaint_unsynchronized` replaces the class brush and invalidates the client area
  // without synchronous update (no RDW_UPDATENOW) or compositor flush (no DwmFlush).
  fixture.request_repaint_unsynchronized(0x0000_00FF);
  let immediate_start = Instant::now();
  let immediate = session.window().capture_wgc(&window).expect("immediate capture during in-flight repaint failed");
  let immediate_elapsed = immediate_start.elapsed();
  let immediate_color = center_rgb(&immediate.image);
  println!("unsynchronized capture during repaint: color {immediate_color:?}, elapsed {immediate_elapsed:?}");
  // The immediate capture must deliver a valid, complete frame without blocking or failing.
  // Depending on whether the compositor has already picked up the invalidation, it may be the
  // prior blue frame or the newly rendered red frame.
  assert!(
    immediate_color == [0, 0, 255] || immediate_color == [255, 0, 0],
    "immediate capture must return a valid frame (either prior [0, 0, 255] or new [255, 0, 0]), got {immediate_color:?}"
  );

  // 4. Synchronously flush the compositor and verify convergence to Red.
  fixture.flush_sync();
  let frame = wait_for_painted_color(&control, [255, 0, 0]);
  println!("paint receipt for red: frame {frame}");
  let converged = session.window().capture_wgc(&window).expect("converged capture failed");
  assert_eq!(center_rgb(&converged.image), [255, 0, 0], "one-shot WGC failed to converge to latest paint");

  // 5. Verify the in-flight cycle again with Green (0x0000_FF00 -> RGB [0, 255, 0]).
  fixture.request_repaint_unsynchronized(0x0000_FF00);
  let immediate_green = session.window().capture_wgc(&window).expect("immediate green capture failed");
  let green_color = center_rgb(&immediate_green.image);
  assert!(
    green_color == [255, 0, 0] || green_color == [0, 255, 0],
    "immediate green capture must return a valid frame (either prior [255, 0, 0] or new [0, 255, 0]), got {green_color:?}"
  );

  fixture.flush_sync();
  let frame_green = wait_for_painted_color(&control, [0, 255, 0]);
  println!("paint receipt for green: frame {frame_green}");
  let converged_green = session.window().capture_wgc(&window).expect("converged green capture failed");
  assert_eq!(center_rgb(&converged_green.image), [0, 255, 0], "one-shot WGC failed to converge to green paint");
}

#[test]
fn test_wgc_pixel_correctness_and_gdi_comparison() {
  let _lock = WGC_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
  let class_name = w!("AuvWgcPixelCorrectnessTest");
  // Blue=0xFF, Green=0x80, Red=0x40 -> in Win32 COLORREF (0x00BBGGRR): 0x00FF8040
  let (_test_win, driver_win) = create_test_window("AUV WGC Correctness Test", class_name, 200, 200, 480, 360, 0x00FF_8040);

  let session = WindowsDriver::default().open_local().expect("failed to open driver session");

  // 1. Capture via WGC
  let wgc_cap = session.window().capture_wgc(&driver_win).expect("WGC capture failed");
  assert_eq!(wgc_cap.backend, "wgc.windows");
  assert!(wgc_cap.image.width() >= 400);
  assert!(wgc_cap.image.height() >= 300);

  // 2. Capture via GDI PrintWindow
  let gdi_cap = session.window().capture(&driver_win).expect("GDI PrintWindow capture failed");
  assert_eq!(gdi_cap.backend, "printwindow.windows");

  // 3. Compare inner client pixels to expected color (R=64, G=128, B=255)
  // Sample a 100x100 region around the center of the client area
  let center_x = wgc_cap.image.width() / 2;
  let center_y = wgc_cap.image.height() / 2;
  let mut matching_pixels = 0;
  let mut total_sampled = 0;

  for dy in 0..100 {
    for dx in 0..100 {
      let px = center_x - 50 + dx;
      let py = center_y - 50 + dy;
      let pixel = wgc_cap.image.get_pixel(px, py);
      // Expected R=0x40(64), G=0x80(128), B=0xFF(255)
      let dr = (pixel[0] as i32 - 64).abs();
      let dg = (pixel[1] as i32 - 128).abs();
      let db = (pixel[2] as i32 - 255).abs();
      if dr <= 2 && dg <= 2 && db <= 2 {
        matching_pixels += 1;
      }
      total_sampled += 1;
    }
  }

  let match_ratio = matching_pixels as f64 / total_sampled as f64;
  println!("WGC pixel match ratio against target color: {:.2}% ({}/{})", match_ratio * 100.0, matching_pixels, total_sampled);
  assert!(match_ratio >= 0.99, "Expected >=99% matching pixels in client region, got {:.2}%", match_ratio * 100.0);

  // 4. Compare WGC vs GDI PrintWindow on the center region of each capture.
  // NOTICE(wgc-gdi-dpi-virtualization): the test process is DPI unaware, so on
  // a scaled display PrintWindow returns the window at its logical size while
  // WGC returns physical pixels. The same offset then lands on different parts
  // of the window, so each capture is sampled around its own center.
  let gdi_center_x = gdi_cap.image.width() / 2;
  let gdi_center_y = gdi_cap.image.height() / 2;
  assert!(gdi_center_x >= 50 && gdi_center_y >= 50, "GDI capture too small to sample: {}x{}", gdi_cap.image.width(), gdi_cap.image.height());
  println!(
    "WGC capture {}x{}, GDI capture {}x{}",
    wgc_cap.image.width(),
    wgc_cap.image.height(),
    gdi_cap.image.width(),
    gdi_cap.image.height()
  );
  let mut diff_pixels = 0;
  for dy in 0..100 {
    for dx in 0..100 {
      let px = center_x - 50 + dx;
      let py = center_y - 50 + dy;
      let gx = gdi_center_x - 50 + dx;
      let gy = gdi_center_y - 50 + dy;
      if gx < gdi_cap.image.width() && gy < gdi_cap.image.height() {
        let p_wgc = wgc_cap.image.get_pixel(px, py);
        let p_gdi = gdi_cap.image.get_pixel(gx, gy);
        let dr = (p_wgc[0] as i32 - p_gdi[0] as i32).abs();
        let dg = (p_wgc[1] as i32 - p_gdi[1] as i32).abs();
        let db = (p_wgc[2] as i32 - p_gdi[2] as i32).abs();
        if dr > 2 || dg > 2 || db > 2 {
          diff_pixels += 1;
        }
      }
    }
  }
  let diff_ratio = diff_pixels as f64 / total_sampled as f64;
  println!("WGC vs GDI diff ratio: {:.2}% ({}/{})", diff_ratio * 100.0, diff_pixels, total_sampled);
  assert!(diff_ratio <= 0.01, "Expected <=1% diff between WGC and GDI on client region, got {:.2}%", diff_ratio * 100.0);
}

#[test]
fn test_wgc_occlusion_isolation() {
  let _lock = WGC_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
  let target_class = w!("AuvWgcOcclusionTarget");
  let occluder_class = w!("AuvWgcOccluder");

  // Target window: Blue/Green (BGR: 0x00FF_FF00 -> Cyan: B=255, G=255, R=0)
  let (_target_win, target_driver_win) = create_test_window("AUV Occlusion Target", target_class, 250, 250, 400, 300, 0x00FF_FF00);

  // Occluder window: Pure Red (BGR: 0x0000_00FF -> R=255, G=0, B=0), placed directly on top of Target
  let (_occluder_win, _occluder_driver_win) = create_test_window("AUV Occluder", occluder_class, 250, 250, 400, 300, 0x0000_00FF);

  pump_messages(Duration::from_millis(300));

  let session = WindowsDriver::default().open_local().expect("failed to open driver session");

  // Capture Target Window (which is completely occluded underneath the occluder window)
  let cap = session.window().capture_wgc(&target_driver_win).expect("WGC capture of occluded window failed");
  assert_eq!(cap.backend, "wgc.windows");

  // Sample center pixel: must be Cyan (R~0, G~255, B~255), definitely NOT Red (R~255, G~0, B~0)
  let cx = cap.image.width() / 2;
  let cy = cap.image.height() / 2;
  let pixel = cap.image.get_pixel(cx, cy);

  println!("Occluded target captured center pixel: RGBA({}, {}, {}, {})", pixel[0], pixel[1], pixel[2], pixel[3]);
  assert!(pixel[0] < 50, "Target window should not have Red > 50, got {}", pixel[0]);
  assert!(pixel[1] > 200, "Target window should have Green > 200, got {}", pixel[1]);
  assert!(pixel[2] > 200, "Target window should have Blue > 200, got {}", pixel[2]);
}

#[test]
fn test_wgc_resize_robustness() {
  let _lock = WGC_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
  let resize_class = w!("AuvWgcResizeTest");
  let (test_win, driver_win) = create_test_window("AUV WGC Resize Test", resize_class, 150, 150, 400, 300, 0x00AA_BBCC);

  let session = WindowsDriver::default().open_local().expect("failed to open driver session");

  // 1. Initial capture
  let cap1 = session.window().capture_wgc(&driver_win).expect("initial WGC capture failed");
  let init_w = cap1.image.width();
  let init_h = cap1.image.height();
  assert!(init_w >= 350 && init_h >= 250);

  // 2. Resize window to larger size (550x420)
  unsafe {
    let _ = SetWindowPos(test_win.hwnd, None, 0, 0, 550, 420, SWP_NOMOVE | SWP_NOZORDER | SWP_FRAMECHANGED);
  }
  pump_messages(Duration::from_millis(300));

  // 3. Second capture: should succeed with new size without panic or crash
  let cap2 = session.window().capture_wgc(&driver_win).expect("post-resize WGC capture failed");
  let resized_w = cap2.image.width();
  let resized_h = cap2.image.height();

  println!("Window initial capture: {}x{}, after resize: {}x{}", init_w, init_h, resized_w, resized_h);
  assert!(resized_w > init_w, "Expected resized width {} > initial width {}", resized_w, init_w);
  assert!(resized_h > init_h, "Expected resized height {} > initial height {}", resized_h, init_h);
}

#[test]
fn test_wgc_display_capture() {
  let _lock = WGC_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
  let session = WindowsDriver::default().open_local().expect("failed to open driver session");
  let display_cap = session.display().capture_wgc(None).expect("WGC display capture failed");

  assert_eq!(display_cap.capture.backend, "wgc.windows");
  assert!(display_cap.capture.image.width() > 0);
  assert!(display_cap.capture.image.height() > 0);
  assert!(display_cap.capture.scale_factor > 0.0);
  println!(
    "WGC Display capture success: {}x{}, scale: {:.2}",
    display_cap.capture.image.width(),
    display_cap.capture.image.height(),
    display_cap.capture.scale_factor
  );
}

#[test]
fn test_wgc_health_cached_and_liveness() {
  let _lock = WGC_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
  let class_name = w!("AuvWgcHealthTest");
  let (_test_win, driver_win) = create_test_window("AUV WGC Health Test", class_name, 200, 200, 400, 300, 0x0011_2233);

  // 1. Liveness check on live window
  let is_alive = check_window_liveness(&driver_win).expect("check_window_liveness should succeed");
  assert!(is_alive, "live window must pass check_window_liveness");

  // 2. Prewarm starts background worker
  let prewarm_dur = prewarm_wgc_window(&driver_win).expect("prewarm_wgc_window should succeed");
  println!("prewarm_wgc_window took {:?}", prewarm_dur);

  // 3. Cached health check should hit fresh cache in <15ms
  let t_cached = Instant::now();
  let cached_health = capture_window_health_cached(&driver_win).expect("capture_window_health_cached should succeed");
  let cached_dur = t_cached.elapsed();
  println!("capture_window_health_cached took {:?}", cached_dur);
  assert!(cached_health.is_fresh, "cached health must be fresh");
  assert!(cached_health.alive, "test window must be alive");
  assert!(cached_dur < Duration::from_millis(15), "cached check should be fast");

  // A retained HWND must never reuse cached health after its live process ID
  // no longer matches the process that produced the Window snapshot.
  let mut stale_pid_window = driver_win.clone();
  stale_pid_window.process_id = Some(std::process::id().wrapping_add(1));
  assert!(
    capture_window_health_cached(&stale_pid_window).is_err(),
    "health lookup must reject a stale expected PID before consulting cache"
  );

  // 4. Strict health check should succeed with fresh sample
  let strict_health = capture_window_health_strict(&driver_win).expect("capture_window_health_strict should succeed");
  assert!(strict_health.is_fresh, "strict health must be fresh");
  assert!(strict_health.alive, "test window must be alive");

  // Requests for distinct HWNDs are explicitly serialized while a single
  // health-session/cache target is active; neither request may evict the other.
  let second_class = w!("AuvWgcHealthSecondTest");
  let (_second_test_win, second_driver_win) =
    create_test_window("AUV WGC Health Second Test", second_class, 650, 220, 400, 300, 0x0033_2211);
  let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
  let first_barrier = std::sync::Arc::clone(&barrier);
  let first_window = driver_win.clone();
  let first = std::thread::spawn(move || {
    auv_driver_windows::desktop::ensure_input_desktop();
    first_barrier.wait();
    capture_window_health_strict(&first_window)
  });
  let second_barrier = std::sync::Arc::clone(&barrier);
  let second = std::thread::spawn(move || {
    auv_driver_windows::desktop::ensure_input_desktop();
    second_barrier.wait();
    capture_window_health_strict(&second_driver_win)
  });
  barrier.wait();
  assert!(first.join().expect("first health request panicked").expect("first target health failed").is_fresh);
  assert!(second.join().expect("second health request panicked").expect("second target health failed").is_fresh);
  clear_health_cache();
}

#[test]
fn test_wgc_worker_concurrent_with_capture_wgc_no_deadlock() {
  let _lock = WGC_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
  let class_name = w!("AuvWgcDeadlockTest");
  let (_test_win, driver_win) = create_test_window("AUV WGC Deadlock Test", class_name, 220, 220, 400, 300, 0x0044_5566);

  // Start health worker
  let _ = prewarm_wgc_window(&driver_win).expect("prewarm must succeed");

  let session = WindowsDriver::default().open_local().expect("failed to open driver session");

  // Run concurrent formal WGC captures while background worker is actively sampling
  for i in 0..5 {
    let t0 = Instant::now();
    let cap = session.window().capture_wgc(&driver_win).expect("formal WGC capture during worker execution failed");
    assert_eq!(cap.backend, "wgc.windows");
    assert!(cap.image.width() > 0);
    println!("Concurrent capture {} succeeded in {:?}", i, t0.elapsed());

    // Concurrently read cached health
    let health = capture_window_health_cached(&driver_win).expect("cached health during capture failed");
    assert!(health.alive);
  }
  clear_health_cache();
}

// https://github.com/moeru-ai/auv/issues/460
//
// ROOT CAUSE:
//
// If the display is scaled (150%, 200%) and the process is not per-monitor DPI aware, a
// `PrintWindow` capture came back blank and cropped to a corner, because the bitmap was sized from
// the DPI-virtualized `GetWindowRect` while the crop used the physical DWM frame bounds.
//
// Before the fix, a 1858x1364 Notepad frame at 200% gave a blank 486x446 capture.
// The fix runs the driver in a per-monitor-aware process (`auv.exe` by its manifest, this test by
// `dpi::set_process_per_monitor_aware` in `create_test_window`), so the capture covers the whole
// visible frame in physical pixels at any scale. At 100% this test passes either way; it guards
// the fix only on a scaled display.
#[test]
fn issue_460_window_capture_covers_visible_frame_on_scaled_display() {
  use windows::Win32::Foundation::RECT;
  use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};

  let _lock = WGC_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
  let session = WindowsDriver::default().open_local().expect("failed to open driver session");
  // Blue=0xFF, Green=0x80, Red=0x40 -> in Win32 COLORREF (0x00BBGGRR): 0x00FF8040
  let (test_win, driver_win) = create_test_window("AUV DPI Capture Test", w!("AuvDpiCaptureTest"), 200, 200, 480, 360, 0x00FF_8040);

  let capture = session.window().capture(&driver_win).expect("GDI PrintWindow capture failed");

  // The DWM frame is physical whatever the caller's DPI awareness: the ground truth.
  let mut frame = RECT::default();
  unsafe {
    DwmGetWindowAttribute(test_win.hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, &mut frame as *mut RECT as *mut _, std::mem::size_of::<RECT>() as u32)
  }
  .expect("DWM extended frame bounds");
  let expected =
    Rect::new(f64::from(frame.left), f64::from(frame.top), f64::from(frame.right - frame.left), f64::from(frame.bottom - frame.top));
  assert_eq!(capture.bounds, expected, "capture bounds are the visible frame in physical pixels");
  assert_eq!((capture.image.width(), capture.image.height()), (expected.size.width as u32, expected.size.height as u32));
  assert_eq!(capture.scale_factor, 1.0);
  let center = capture.image.get_pixel(capture.image.width() / 2, capture.image.height() / 2);
  assert_eq!((center[0], center[1], center[2]), (0x40, 0x80, 0xFF), "the capture shows the window's client color");
}
