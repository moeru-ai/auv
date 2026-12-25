use super::*;

#[derive(Default)]
struct Sink(Mutex<Vec<StreamFrame>>);

impl FrameSink for Sink {
  fn frame(&self, frame: StreamFrame) {
    self.0.lock().unwrap().push(frame);
  }
  fn unchanged(&self, _: i64) {}
  fn interrupted(&self, _: StreamInterruption) {}
  fn resumed(&self) {}
}

fn context(sink: Arc<dyn FrameSink>) -> StreamContext {
  StreamContext {
    sink,
    opened_frame: Rect::new(10., 20., 400., 300.),
    opened_scale: 2.,
    backing_scale: 2.,
    origin: None,
    source_kind: StreamSource::Window(1).source_kind(),
    suspended: AtomicBool::new(false),
  }
}

fn ok() -> ffi::NativeActionResponse {
  ffi::NativeActionResponse {
    ok: true,
    error_message: None,
    recovery_hint: None,
  }
}

/// A frame for `stream_id` whose handle is absent from the Swift
/// retained-buffer table, so releasing it is a no-op.
fn native_frame(stream_id: u64, width: u32, height: u32, content_scale: f64) -> ffi::NativeStreamFrame {
  ffi::NativeStreamFrame {
    stream_id,
    frame_handle: 0,
    arrival_ns: 10,
    source_ns: 9,
    sequence: 1,
    width,
    height,
    content_scale,
  }
}

// ROOT CAUSE:
//
// If a static window's only complete frame arrived during native start, it was
// dropped because Rust registered its callback context only after start
// returned.
//
// Before the fix, such a stream delivered no frame at all.
// The fix keeps the context installed before activation.
#[test]
fn activation_delivers_the_first_frame_before_start_returns() {
  let id = NEXT_STREAM_ID.fetch_add(1, Ordering::Relaxed);
  let sink = Arc::new(Sink::default());
  let stream = start_stream(NativeCaptureStream { id: Some(id) }, context(sink.clone()), |id| {
    // No ScreenCaptureKit, window lookup or pixel read is involved.
    deliver_frame(native_frame(id, 800, 600, 1.));
    ok()
  })
  .unwrap();
  let frames = sink.0.lock().unwrap();
  assert_eq!(frames.len(), 1);
  assert_eq!(frames[0].time.source_sequence, 1);
  assert_eq!(frames[0].time.source_time_ns, Some(9));
  assert_eq!(frames[0].bounds, Rect::new(10., 20., 400., 300.));
  assert_eq!(frames[0].scale_factor, 2.);
  drop(frames);
  drop(stream);
  assert!(super::context(id).is_none(), "stopping removes the callback context");
}

#[test]
fn failed_activation_removes_the_callback_context() {
  let id = NEXT_STREAM_ID.fetch_add(1, Ordering::Relaxed);
  let sink = Arc::new(Sink::default());
  let error = start_stream(NativeCaptureStream { id: Some(id) }, context(sink.clone()), |_| ffi::NativeActionResponse {
    ok: false,
    error_message: Some("start failed".to_string()),
    recovery_hint: None,
  })
  .err()
  .expect("activation failed");
  assert!(error.contains("start failed"), "{error}");
  assert!(super::context(id).is_none());
  deliver_frame(native_frame(id, 800, 600, 1.));
  assert!(sink.0.lock().unwrap().is_empty(), "no frames after a failed start");
}

// A display stream shares the window stream's delivery path; only its
// context differs. Its frames carry the display frame, the screen origin the
// driver passed and the present-target time kind.
#[test]
fn display_stream_frames_carry_the_display_geometry_and_present_target_time() {
  let id = NEXT_STREAM_ID.fetch_add(1, Ordering::Relaxed);
  let sink = Arc::new(Sink::default());
  let origin = Position::in_screen(auv_driver_common::ScreenPoint::new(-1512., 0.));
  let display = StreamContext {
    opened_frame: Rect::new(-1512., 0., 1512., 982.),
    opened_scale: 2.,
    origin: Some(origin.clone()),
    source_kind: StreamSource::Display(2).source_kind(),
    ..context(sink.clone())
  };
  let stream = start_stream(NativeCaptureStream { id: Some(id) }, display, |_| ok()).unwrap();
  deliver_frame(native_frame(id, 3024, 1964, 1.));
  drop(stream);
  let frames = sink.0.lock().unwrap();
  assert_eq!(frames.len(), 1);
  assert_eq!(frames[0].bounds, Rect::new(-1512., 0., 1512., 982.));
  assert_eq!(frames[0].scale_factor, 2.);
  assert_eq!(frames[0].origin, Some(origin));
  assert_eq!(frames[0].time.source_kind, SourceTimeKind::PresentTarget);
  assert_eq!(frames[0].backend, "macos.screencapturekit.stream");
}

#[test]
fn shrunk_window_content_reports_the_real_window_size() {
  let sink: Arc<dyn FrameSink> = Arc::new(Sink::default());
  // The window grew to 800x600 pt; SCK fitted it into the 800x600 px buffer
  // opened for 400x300 pt at 2x, a content scale of 0.5.
  let (bounds, scale) = frame_geometry(&context(sink), PixelSize::new(800, 600), 0.5);
  assert_eq!(bounds, Rect::new(10., 20., 800., 600.));
  assert_eq!(scale, 1.);
}

#[test]
fn smaller_window_content_reports_its_own_size() {
  let sink: Arc<dyn FrameSink> = Arc::new(Sink::default());
  let (bounds, scale) = frame_geometry(&context(sink), PixelSize::new(600, 400), 1.);
  assert_eq!(bounds, Rect::new(10., 20., 300., 200.));
  assert_eq!(scale, 2.);
}

// ROOT CAUSE:
//
// If a stream was opened at logical resolution on a 2x display, SCK reported
// `contentScale` 0.5 for content at the opened size, because it counts output
// pixels per backing pixel. The scale was taken as the opened scale times it.
//
// Before the fix, a logical frame reported scale 0.5 and twice the target
// size.
// The fix keeps the target frame at one pixel per point.
#[test]
fn logical_content_at_the_opened_size_keeps_the_target_frame() {
  let sink: Arc<dyn FrameSink> = Arc::new(Sink::default());
  let logical = StreamContext {
    opened_scale: 1.,
    ..context(sink)
  };
  let (bounds, scale) = frame_geometry(&logical, PixelSize::new(400, 300), 0.5);
  assert_eq!(bounds, Rect::new(10., 20., 400., 300.));
  assert_eq!(scale, 1.);
}

#[test]
fn invalid_content_scale_falls_back_to_the_opened_scale() {
  let sink: Arc<dyn FrameSink> = Arc::new(Sink::default());
  let (bounds, scale) = frame_geometry(&context(sink), PixelSize::new(800, 600), f64::NAN);
  assert_eq!(bounds, Rect::new(10., 20., 400., 300.));
  assert_eq!(scale, 2.);
}

struct PanickingSink;

impl FrameSink for PanickingSink {
  fn frame(&self, _: StreamFrame) {
    panic!("sink bug");
  }
  fn unchanged(&self, _: i64) {}
  fn interrupted(&self, _: StreamInterruption) {}
  fn resumed(&self) {}
}

// ROOT CAUSE:
//
// If a sink panicked, the panic unwound out of an `extern "Rust"` callback
// into the Swift sample queue, which aborts the whole process.
//
// The fix keeps sink panics inside Rust; the frame is dropped.
#[test]
fn a_panicking_sink_does_not_unwind_into_the_sample_queue() {
  let id = NEXT_STREAM_ID.fetch_add(1, Ordering::Relaxed);
  let stream = start_stream(NativeCaptureStream { id: Some(id) }, context(Arc::new(PanickingSink)), |_| ok()).unwrap();
  deliver_frame(native_frame(id, 800, 600, 1.));
  deliver_frame(native_frame(id, 800, 600, 1.));
  drop(stream);
}

/// Every sink call in order, without pixels.
#[derive(Default)]
struct EventSink(Mutex<Vec<&'static str>>);

impl FrameSink for EventSink {
  fn frame(&self, _: StreamFrame) {
    self.0.lock().unwrap().push("frame");
  }
  fn unchanged(&self, _: i64) {
    self.0.lock().unwrap().push("unchanged");
  }
  fn interrupted(&self, interruption: StreamInterruption) {
    self.0.lock().unwrap().push(match interruption {
      StreamInterruption::Suspended { .. } => "suspended",
      StreamInterruption::Lost { .. } => "lost",
      StreamInterruption::DisplayOff { .. } => "display-off",
      _ => "other",
    });
  }
  fn resumed(&self) {
    self.0.lock().unwrap().push("resumed");
  }
}

// ROOT CAUSE:
//
// If SCK reported a window `suspended` and then `idle` because the restored
// content had not changed, the sink never heard that the suspension ended:
// SCK has no resumed status and the stream never called `FrameSink::resumed`.
//
// Before the fix, the Runner kept such a stream suspended until the content
// changed.
// The fix sends `resumed` before the first `unchanged` after a suspension; a
// frame ends the suspension on its own.
#[test]
fn unchanged_content_after_a_suspension_resumes_the_sink() {
  let id = NEXT_STREAM_ID.fetch_add(1, Ordering::Relaxed);
  let sink = Arc::new(EventSink::default());
  let stream = start_stream(NativeCaptureStream { id: Some(id) }, context(sink.clone()), |_| ok()).unwrap();
  deliver_unchanged(id, 1);
  deliver_interruption(id, false, "suspended".to_string());
  deliver_unchanged(id, 2);
  deliver_unchanged(id, 3);
  deliver_interruption(id, false, "suspended".to_string());
  deliver_frame(native_frame(id, 800, 600, 1.));
  deliver_unchanged(id, 4);
  deliver_interruption(id, false, "suspended".to_string());
  deliver_interruption(id, true, "lost".to_string());
  deliver_unchanged(id, 5);
  drop(stream);
  assert_eq!(
    *sink.0.lock().unwrap(),
    [
      "unchanged",
      "suspended",
      "resumed",
      "unchanged",
      "unchanged",
      "suspended",
      "frame",
      "unchanged",
      "suspended",
      "lost",
      "unchanged",
    ]
  );
}
