//! Live VideoToolbox check: ScreenCaptureKit frames of a window the test owns
//! (`tests/fixtures/capture_stream_window.swift`) are encoded to H.264 and
//! the Annex B output is decoded back with FFmpeg when it is installed.
//!
//! Run it explicitly from a terminal that has Screen Recording permission:
//!
//! ```text
//! cargo test -p auv-driver-macos --test stream_encoder -- --ignored --nocapture
//! ```
//!
//! It prints the encoder identity, encoded fps and encode latency (chunk
//! hand-back minus frame arrival), the numbers recorded as evidence for the
//! encoder backend. Set `AUV_STREAM_TEST_H264_OUT` to keep the bitstream.
#![cfg(target_os = "macos")]
mod support;

use std::process::Command;
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use auv_driver_common::{
  CaptureStreamCapability, Driver, DriverError, EncodedChunk, EncodedSink, FrameSink, KeyFrame, PixelSize, StreamConfig, StreamFrame,
  StreamInterruption, VideoCodec, VideoEncoderCapability, VideoEncoderConfig, host_monotonic_ns,
};
use auv_driver_macos::MacosDriver;
use auv_video::h264;
use support::{Fixture, fixture_window, summary};

/// Hands frames to the encoder thread, as the Runner's frame tap does: the
/// sample queue never waits on the encoder, and a frame that finds the queue
/// full is skipped.
#[derive(Default)]
struct Tap {
  queue: Mutex<Option<SyncSender<StreamFrame>>>,
  skipped: Mutex<usize>,
  interruptions: Mutex<Vec<StreamInterruption>>,
}

impl FrameSink for Tap {
  fn frame(&self, frame: StreamFrame) {
    if let Some(queue) = self.queue.lock().unwrap().as_ref()
      && let Err(TrySendError::Full(_)) = queue.try_send(frame)
    {
      *self.skipped.lock().unwrap() += 1;
    }
  }

  fn unchanged(&self, _arrival_time_ns: i64) {}

  fn interrupted(&self, interruption: StreamInterruption) {
    // Never panic on the sample queue; the test asserts afterwards.
    self.interruptions.lock().unwrap().push(interruption);
  }

  fn resumed(&self) {}
}

#[derive(Default)]
struct Chunks {
  chunks: Mutex<Vec<EncodedChunk>>,
  failures: Mutex<Vec<String>>,
  changed: Condvar,
}

impl EncodedSink for Chunks {
  fn chunk(&self, chunk: EncodedChunk) {
    self.chunks.lock().unwrap().push(chunk);
    self.changed.notify_all();
  }

  fn failed(&self, error: DriverError) {
    self.failures.lock().unwrap().push(error.to_string());
  }
}

/// Submission index the encoder thread forces an IDR at: 1.5 s in at 60 fps,
/// before the 2 s key frame interval would place one.
const FORCED_KEY_AT: usize = 90;

#[test]
#[ignore = "opens a test-owned AppKit window, streams and encodes it; requires Screen Recording permission"]
fn stream_frames_encode_to_decodable_h264_access_units() {
  let mut fixture = Fixture::spawn();
  fixture.window_id = fixture.expect("ready", Duration::from_secs(60));
  let session = MacosDriver.open_local().unwrap();
  let window = fixture_window(&session, &fixture.window_id);

  let (queue, frames) = mpsc::sync_channel::<StreamFrame>(2);
  let tap = Arc::new(Tap::default());
  *tap.queue.lock().unwrap() = Some(queue);
  let chunks = Arc::new(Chunks::default());

  // The encoder opens at the first frame's size, as the Runner opens it at
  // the stream's size.
  let encoder_thread = {
    let session = session.clone();
    let chunks = chunks.clone();
    let tap = tap.clone();
    std::thread::spawn(move || {
      let first = frames.recv_timeout(Duration::from_secs(5)).expect("the first stream frame");
      let config = VideoEncoderConfig {
        codec: VideoCodec::H264,
        size: first.pixel_size,
        target_bitrate_kbps: 8_000,
        frame_rate: std::num::NonZeroU32::new(60).unwrap(),
        keyframe_interval_ms: 2_000,
      };
      let opening = host_monotonic_ns();
      let mut encoder = session.open_video_encoder(config, chunks).expect("open the VideoToolbox encoder");
      let opened = host_monotonic_ns();
      eprintln!("encoder open took {:.1} ms", (opened - opening) as f64 / 1e6);
      // Frames the stream delivered while the session was being created.
      *tap.skipped.lock().unwrap() = 0;
      let info = encoder.info().clone();
      let mut submitted = vec![first.time];
      encoder.encode(&first, KeyFrame::Auto).expect("encode the first frame");
      drop(first);
      for frame in frames.iter() {
        let key_frame = if submitted.len() == FORCED_KEY_AT {
          KeyFrame::Force
        } else {
          KeyFrame::Auto
        };
        encoder.encode(&frame, key_frame).expect("encode a stream frame");
        submitted.push(frame.time);
      }
      encoder.finish().expect("finish the encoder");
      (config, info, opened, submitted)
    })
  };

  let mut config = StreamConfig::default();
  config.max_fps = std::num::NonZeroU32::new(60).unwrap();
  let mut stream = session.open_window_stream(&window, config, tap.clone()).expect("open the window stream");
  // Stream for 5 s after the first encoded chunk.
  let end = {
    let state = chunks.chunks.lock().unwrap();
    let (state, _) = chunks.changed.wait_timeout_while(state, Duration::from_secs(8), |state| state.is_empty()).unwrap();
    assert!(!state.is_empty(), "no chunk within 8 s; failures: {:?}", chunks.failures.lock().unwrap());
    host_monotonic_ns() + 5_000_000_000
  };
  {
    let state = chunks.chunks.lock().unwrap();
    let wait = Duration::from_secs(8);
    let (_state, timeout) =
      chunks.changed.wait_timeout_while(state, wait, |state| state.last().is_none_or(|chunk| chunk.encoded_time_ns < end)).unwrap();
    assert!(!timeout.timed_out(), "encoding stalled before 5 s of chunks");
  }
  stream.stop().expect("stop the stream");
  // Closing the queue ends the encoder loop, which then finishes the session.
  tap.queue.lock().unwrap().take();
  let (encoder_config, info, opened, submitted) = encoder_thread.join().expect("the encoder thread");

  let failures = chunks.failures.lock().unwrap().clone();
  let chunks = chunks.chunks.lock().unwrap().clone();
  let interruptions = tap.interruptions.lock().unwrap().clone();
  assert!(
    !interruptions.iter().any(|interruption| matches!(interruption, StreamInterruption::Lost { .. })),
    "stream was lost: {interruptions:?}"
  );
  assert!(failures.is_empty(), "encoder failures: {failures:?}");
  eprintln!("encoder {} (hardware: {}) at {}x{}", info.name, info.hardware, encoder_config.size.width, encoder_config.size.height);
  assert!(info.name.starts_with("videotoolbox."), "{}", info.name);

  // One chunk per submitted frame, in order, carrying that frame's times.
  assert_eq!(chunks.len(), submitted.len(), "one chunk per submitted frame");
  assert_eq!(chunks.iter().map(|chunk| chunk.time).collect::<Vec<_>>(), submitted);
  assert!(chunks[0].key, "the first chunk is an IDR");
  assert!(chunks[FORCED_KEY_AT].key, "the forced key frame is an IDR");
  let mut codec = None;
  for chunk in &chunks {
    assert!(chunk.encoded_time_ns >= chunk.time.arrival_time_ns);
    let sets = h264::parameter_sets(&chunk.data);
    assert_eq!(chunk.key, sets.is_some(), "key chunks, and only key chunks, start with SPS and PPS");
    let mut units = h264::annex_b_nal_units(&chunk.data).filter_map(h264::NalType::of);
    let slice = if chunk.key {
      h264::NalType::IDR
    } else {
      h264::NalType::SLICE
    };
    assert!(units.any(|unit| unit == slice), "chunk {} has no {slice:?} slice", chunk.time.source_sequence);
    if let Some(sets) = sets {
      codec.get_or_insert_with(|| h264::codec_string(sets.sps).expect("a valid SPS"));
    }
  }
  let codec = codec.unwrap();
  assert!(codec.starts_with("avc1.64"), "High profile, got {codec}");
  let keys = chunks.iter().filter(|chunk| chunk.key).count();
  let bytes: usize = chunks.iter().map(|chunk| chunk.data.len()).sum();
  eprintln!("{} chunks ({keys} key), {} bytes, codec {codec}", chunks.len(), bytes);
  // Steady state: frames that arrived after the session existed. The first
  // frame waited for the open and is not an encode latency.
  let steady: Vec<_> = chunks.iter().filter(|chunk| chunk.time.arrival_time_ns >= opened && chunk.time.arrival_time_ns < end).collect();
  let span_s = (end - opened) as f64 / 1e9;
  eprintln!(
    "steady state: {} chunks over {span_s:.2} s, {:.1} fps, {} frames skipped at the tap",
    steady.len(),
    steady.len() as f64 / span_s,
    tap.skipped.lock().unwrap()
  );
  let mut latency: Vec<f64> = steady.iter().map(|chunk| (chunk.encoded_time_ns - chunk.time.arrival_time_ns) as f64 / 1e6).collect();
  eprintln!("encode latency (encoded - arrival): {}", summary(&mut latency));

  let annex_b: Vec<u8> = chunks.iter().flat_map(|chunk| chunk.data.iter().copied()).collect();
  let directory = tempfile::tempdir().unwrap();
  let path = directory.path().join("stream.h264");
  std::fs::write(&path, &annex_b).unwrap();
  if let Ok(keep) = std::env::var("AUV_STREAM_TEST_H264_OUT") {
    std::fs::copy(&path, keep).unwrap();
  }
  check_with_ffmpeg(&path, chunks.len(), encoder_config.size);
}

/// Checks the bitstream with `ffprobe`/`ffmpeg` when they are installed:
/// every access unit decodes, at the coded size, in the High profile.
fn check_with_ffmpeg(path: &std::path::Path, frames: usize, size: PixelSize) {
  let probe = Command::new("ffprobe")
    .args([
      "-v",
      "error",
      "-f",
      "h264",
      "-count_frames",
      "-select_streams",
      "v:0",
    ])
    .args([
      "-show_entries",
      "stream=codec_name,profile,width,height,nb_read_frames",
      "-of",
      "default=noprint_wrappers=1",
    ])
    .arg(path)
    .output();
  let Ok(probe) = probe else {
    eprintln!("ffprobe is not installed; skipping the decode check");
    return;
  };
  let report = String::from_utf8_lossy(&probe.stdout);
  eprintln!("ffprobe:\n{report}");
  assert!(probe.status.success(), "ffprobe failed: {}", String::from_utf8_lossy(&probe.stderr));
  let field = |name: &str| report.lines().find_map(|line| line.strip_prefix(&format!("{name}="))).unwrap_or_default().to_string();
  assert_eq!(field("codec_name"), "h264");
  assert_eq!(field("profile"), "High");
  assert_eq!(field("width"), size.width.to_string());
  assert_eq!(field("height"), size.height.to_string());
  assert_eq!(field("nb_read_frames"), frames.to_string());

  let decode = Command::new("ffmpeg").args(["-v", "error", "-f", "h264", "-i"]).arg(path).args(["-f", "null", "-"]).output().unwrap();
  let errors = String::from_utf8_lossy(&decode.stderr);
  assert!(decode.status.success() && errors.trim().is_empty(), "ffmpeg decode reported errors:\n{errors}");
}
