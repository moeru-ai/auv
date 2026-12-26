use auv_driver_common::geometry::{PixelSize, Rect};
use auv_driver_common::{FramePixels, SourceTimeKind};
use image::RgbaImage;

use super::*;

#[derive(Default)]
struct Collected {
  chunks: Mutex<Vec<EncodedChunk>>,
  failures: Mutex<Vec<String>>,
}

impl EncodedSink for Collected {
  fn chunk(&self, chunk: EncodedChunk) {
    self.chunks.lock().unwrap().push(chunk);
  }

  fn failed(&self, error: DriverError) {
    self.failures.lock().unwrap().push(error.to_string());
  }
}

/// Registers a callback context without a native session, as `open` does
/// before VideoToolbox is involved.
fn register(sink: Arc<Collected>) -> (u64, Arc<EncoderContext>) {
  let id = NEXT_ENCODER_ID.fetch_add(1, Ordering::Relaxed);
  let context = Arc::new(EncoderContext {
    sink,
    pending: Mutex::new(BTreeMap::new()),
  });
  encoders().insert(id, context.clone());
  (id, context)
}

fn time(sequence: u64) -> FrameTime {
  FrameTime {
    source_time_ns: Some(1_000 + sequence as i64),
    source_kind: SourceTimeKind::Composite,
    arrival_time_ns: 2_000 + sequence as i64,
    source_sequence: sequence,
  }
}

fn sample(encoder_id: u64, submission: u64, key: bool) -> ffi::NativeEncodedSample {
  ffi::NativeEncodedSample {
    encoder_id,
    submission,
    key,
    encoded_ns: 5_000,
    nal_length_size: 4,
  }
}

const SPS_PPS: &[u8] = &[0, 0, 0, 1, 0x67, 0x64, 0x00, 0x2a, 0, 0, 0, 1, 0x68, 0xee];

#[test]
fn avcc_units_become_annex_b_units_behind_start_codes() {
  let mut out = vec![0xaa];
  let avcc = [0, 0, 0, 2, 0x65, 0x88, 0, 0, 0, 1, 0x06];
  append_annex_b(&mut out, &avcc, 4).unwrap();
  assert_eq!(out, [0xaa, 0, 0, 0, 1, 0x65, 0x88, 0, 0, 0, 1, 0x06]);

  let mut out = Vec::new();
  append_annex_b(&mut out, &[0, 3, 0x41, 0x9a, 0x01], 2).unwrap();
  assert_eq!(out, [0, 0, 0, 1, 0x41, 0x9a, 0x01]);
}

#[test]
fn malformed_avcc_is_an_error_instead_of_a_truncated_unit() {
  let mut out = Vec::new();
  assert!(append_annex_b(&mut out, &[0, 0, 0, 5, 0x65, 0x88], 4).unwrap_err().contains("overruns"));
  assert!(append_annex_b(&mut out, &[0, 0], 4).unwrap_err().contains("length prefix"));
  assert!(append_annex_b(&mut out, &[0, 0, 0, 0], 4).unwrap_err().contains("empty"));
  assert!(append_annex_b(&mut out, &[1, 0x65], 3).unwrap_err().contains("length size"));
}

#[test]
fn a_key_sample_arrives_as_one_annex_b_access_unit_with_its_frame_times() {
  let sink = Arc::new(Collected::default());
  let (id, context) = register(sink.clone());
  context.submit(0, time(7));
  deliver_sample(sample(id, 0, true), SPS_PPS, &[0, 0, 0, 2, 0x65, 0x88]);
  encoders().remove(&id);

  let chunks = sink.chunks.lock().unwrap();
  assert_eq!(chunks.len(), 1, "{:?}", sink.failures.lock().unwrap());
  assert!(chunks[0].key);
  assert_eq!(chunks[0].time, time(7));
  assert_eq!(chunks[0].encoded_time_ns, 5_000);
  let mut expected = SPS_PPS.to_vec();
  expected.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x88]);
  assert_eq!(chunks[0].data, expected);
  let sets = auv_video::h264::parameter_sets(&chunks[0].data).expect("the key chunk carries SPS and PPS");
  assert_eq!(auv_video::h264::codec_string(sets.sps).as_deref(), Some("avc1.64002a"));
  assert!(context.pending().is_empty());
}

// ROOT CAUSE:
//
// If the Runner reopened a stream into the same encoder, source sequences
// restarted at 1, and pending times keyed by `source_sequence` attached the
// old stream's frame times to the new stream's chunks.
//
// Before the fix, a chunk carried the times of whichever frame last used its
// sequence number.
// The fix keys pending times by an encoder-local submission number.
#[test]
fn chunks_keep_their_own_times_when_source_sequences_repeat() {
  let sink = Arc::new(Collected::default());
  let (id, context) = register(sink.clone());
  let reopened = FrameTime {
    arrival_time_ns: 9_000,
    ..time(1)
  };
  context.submit(0, time(1));
  context.submit(1, reopened);
  deliver_sample(sample(id, 0, false), &[], &[0, 0, 0, 1, 0x41]);
  deliver_sample(sample(id, 1, false), &[], &[0, 0, 0, 1, 0x41]);
  encoders().remove(&id);

  let times: Vec<_> = sink.chunks.lock().unwrap().iter().map(|chunk| chunk.time).collect();
  assert_eq!(times, [time(1), reopened]);
}

#[test]
fn samples_that_are_not_pending_or_lack_parameter_sets_are_reported_as_failures() {
  let sink = Arc::new(Collected::default());
  let (id, context) = register(sink.clone());
  deliver_sample(sample(id, 42, false), &[], &[0, 0, 0, 1, 0x41]);
  context.submit(0, time(3));
  deliver_sample(sample(id, 0, true), &[], &[0, 0, 0, 1, 0x65]);
  context.submit(1, time(4));
  deliver_failure(id, 1, "VideoToolbox encode failed with status -12902".to_string());
  encoders().remove(&id);

  assert!(sink.chunks.lock().unwrap().is_empty());
  let failures = sink.failures.lock().unwrap();
  assert_eq!(failures.len(), 3, "{failures:?}");
  assert!(failures[0].contains("submission 42"), "{}", failures[0]);
  assert!(failures[1].contains("no SPS/PPS"), "{}", failures[1]);
  assert_eq!(failures[2], "frame 4: VideoToolbox encode failed with status -12902");
  assert!(context.pending().is_empty());
}

// ROOT CAUSE:
//
// If VideoToolbox dropped a frame under real-time rate control, the drop was
// reported through `EncodedSink::failed` because the output handler treated
// `.frameDropped` like an encode error.
//
// Before the fix, every drop made the Runner reset its GOP cache and force a
// key frame. The fix keeps a drop out of the sink and only forgets its time.
#[test]
fn a_dropped_frame_is_forgotten_without_a_failure() {
  let sink = Arc::new(Collected::default());
  let (id, context) = register(sink.clone());
  context.submit(0, time(1));
  context.submit(1, time(2));
  deliver_drop(id, 0);
  deliver_sample(sample(id, 1, false), &[], &[0, 0, 0, 1, 0x41]);
  encoders().remove(&id);

  assert!(sink.failures.lock().unwrap().is_empty());
  let times: Vec<_> = sink.chunks.lock().unwrap().iter().map(|chunk| chunk.time).collect();
  assert_eq!(times, [time(2)]);
  assert!(context.pending().is_empty());
}

#[test]
fn pending_times_are_bounded_by_dropping_the_oldest() {
  let sink = Arc::new(Collected::default());
  let (id, context) = register(sink);
  for submission in 0..(MAX_PENDING_FRAMES as u64 + 5) {
    context.submit(submission, time(submission));
  }
  encoders().remove(&id);
  let pending = context.pending();
  assert_eq!(pending.len(), MAX_PENDING_FRAMES);
  assert_eq!(pending.keys().next(), Some(&5));
}

#[test]
fn callbacks_for_a_finished_encoder_reach_no_sink() {
  let sink = Arc::new(Collected::default());
  let (id, context) = register(sink.clone());
  context.submit(0, time(1));
  encoders().remove(&id);
  deliver_sample(sample(id, 0, false), &[], &[0, 0, 0, 1, 0x41]);
  deliver_failure(id, 0, "late".to_string());
  assert!(sink.chunks.lock().unwrap().is_empty());
  assert!(sink.failures.lock().unwrap().is_empty());
}

#[test]
fn a_panicking_sink_does_not_unwind_into_videotoolbox() {
  struct Panics;
  impl EncodedSink for Panics {
    fn chunk(&self, _: EncodedChunk) {
      panic!("sink panic");
    }
    fn failed(&self, _: DriverError) {
      panic!("sink panic");
    }
  }
  let id = NEXT_ENCODER_ID.fetch_add(1, Ordering::Relaxed);
  let context = Arc::new(EncoderContext {
    sink: Arc::new(Panics),
    pending: Mutex::new(BTreeMap::new()),
  });
  encoders().insert(id, context.clone());
  context.submit(0, time(1));
  deliver_sample(sample(id, 0, false), &[], &[0, 0, 0, 1, 0x41]);
  deliver_failure(id, 1, "late".to_string());
  encoders().remove(&id);
}

/// Pixels of a frame some other driver produced.
struct ForeignPixels;

impl FramePixels for ForeignPixels {
  fn to_rgba(&self) -> DriverResult<RgbaImage> {
    Ok(RgbaImage::new(1, 1))
  }

  fn as_any(&self) -> &dyn std::any::Any {
    self
  }
}

#[test]
fn frames_from_another_driver_are_invalid_input_and_not_submitted() {
  let sink = Arc::new(Collected::default());
  let (id, context) = register(sink);
  let mut encoder = NativeVideoEncoder {
    id: Some(id),
    next_submission: 0,
    info: EncoderInfo {
      name: "test".to_string(),
      hardware: false,
      fallback_reason: None,
    },
  };
  let frame = StreamFrame {
    time: time(1),
    pixel_size: PixelSize::new(1, 1),
    bounds: Rect::new(0., 0., 1., 1.),
    scale_factor: 1.,
    origin: None,
    backend: "linux.pipewire.stream",
    pixels: Arc::new(ForeignPixels),
  };
  let error = encoder.encode(&frame, KeyFrame::Auto).unwrap_err();
  assert!(matches!(&error, DriverError::InvalidInput { message } if message.contains("linux.pipewire.stream")), "{error:?}");
  assert!(context.pending().is_empty());
  // Finishing an id Swift never opened is a no-op.
  encoder.finish().unwrap();
  assert!(matches!(encoder.encode(&frame, KeyFrame::Auto), Err(DriverError::FailedPrecondition { .. })));
}

#[test]
fn an_empty_size_is_invalid_input_before_any_native_call() {
  let config = VideoEncoderConfig {
    codec: VideoCodec::H264,
    size: PixelSize::new(0, 720),
    target_bitrate_kbps: 4_000,
    frame_rate: std::num::NonZeroU32::new(60).unwrap(),
    keyframe_interval_ms: 2_000,
  };
  let error = open(config, Arc::new(Collected::default())).err().expect("an empty size is refused");
  assert!(matches!(error, DriverError::InvalidInput { .. }), "{error:?}");
}

// ROOT CAUSE:
//
// If `open_video_encoder` received a width or height above `i32::MAX`, Rust
// only checked for zero and Swift's `Int32(request.width)` trapped and aborted
// the process.
//
// Before the fix, oversized dimensions crashed the process across the Swift
// FFI boundary.
// The fix rejects dimensions above `i32::MAX` as `InvalidInput` in Rust and
// guards the narrowing conversion in Swift.
#[test]
fn an_oversized_dimension_is_invalid_input_and_does_not_trap_in_swift() {
  let oversized = u32::try_from(i32::MAX).unwrap() + 1;
  for size in [
    PixelSize::new(oversized, 720),
    PixelSize::new(1280, oversized),
  ] {
    let config = VideoEncoderConfig {
      codec: VideoCodec::H264,
      size,
      target_bitrate_kbps: 4_000,
      frame_rate: std::num::NonZeroU32::new(60).unwrap(),
      keyframe_interval_ms: 2_000,
    };
    let error = open(config, Arc::new(Collected::default())).err().expect("an oversized size is refused");
    assert!(matches!(error, DriverError::InvalidInput { .. }), "{error:?}");
  }
  let native = ffi::open_video_encoder(ffi::NativeVideoEncoderOpenRequest {
    encoder_id: NEXT_ENCODER_ID.fetch_add(1, Ordering::Relaxed),
    width: oversized,
    height: 720,
    target_bitrate_kbps: 4_000,
    frame_rate: 60,
    keyframe_interval_ms: 2_000,
    keyframe_interval_frames: 120,
  });
  assert!(native.error_message.as_deref().is_some_and(|message| message.contains("out of range")), "{:?}", native.error_message);
}

fn open_response(hardware: bool, refused_sessions: Option<&str>) -> ffi::NativeVideoEncoderOpenResponse {
  ffi::NativeVideoEncoderOpenResponse {
    encoder_name: "videotoolbox.test".to_string(),
    hardware,
    refused_sessions: refused_sessions.map(str::to_string),
    error_message: None,
    recovery_hint: None,
  }
}

#[test]
fn preferred_session_has_no_fallback_reason() {
  let info = encoder_info(open_response(true, None));
  assert_eq!(
    info,
    EncoderInfo {
      name: "videotoolbox.test".to_string(),
      hardware: true,
      fallback_reason: None,
    }
  );
}

#[test]
fn hardware_without_low_latency_names_the_refused_session() {
  let info = encoder_info(open_response(true, Some("hardware, low-latency rate control: status -12908")));
  assert!(info.hardware);
  assert_eq!(
    info.fallback_reason.as_deref(),
    Some("hardware encoder without low-latency rate control; VideoToolbox refused hardware, low-latency rate control: status -12908")
  );
}

#[test]
fn software_fallback_names_every_refused_session() {
  let refused = "hardware, low-latency rate control: status -12908; hardware: status -12908";
  let info = encoder_info(open_response(false, Some(refused)));
  assert!(!info.hardware);
  assert_eq!(
    info.fallback_reason.as_deref(),
    Some("no hardware H.264 encoder; VideoToolbox refused hardware, low-latency rate control: status -12908; hardware: status -12908")
  );
}
