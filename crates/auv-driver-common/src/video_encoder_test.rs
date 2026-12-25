use std::sync::Arc;

use super::*;

struct NoEncoders;

impl VideoEncoderCapability for NoEncoders {}

struct NullSink;

impl EncodedSink for NullSink {
  fn chunk(&self, _: EncodedChunk) {}
  fn failed(&self, _: DriverError) {}
}

#[test]
fn capability_default_reports_unsupported() {
  let config = VideoEncoderConfig {
    codec: VideoCodec::H264,
    size: PixelSize::new(1280, 720),
    target_bitrate_kbps: 6_000,
    frame_rate: std::num::NonZeroU32::new(60).unwrap(),
    keyframe_interval_ms: 2_000,
  };
  let error = NoEncoders.open_video_encoder(config, Arc::new(NullSink)).err().unwrap();
  assert!(
    matches!(
      error,
      DriverError::Unsupported {
        operation: "video encoder",
        ..
      }
    ),
    "{error}"
  );
}

fn config_at(frame_rate: u32, keyframe_interval_ms: u32) -> VideoEncoderConfig {
  VideoEncoderConfig {
    codec: VideoCodec::H264,
    size: PixelSize::new(1920, 1080),
    target_bitrate_kbps: 8_000,
    frame_rate: std::num::NonZeroU32::new(frame_rate).expect("a positive test frame rate"),
    keyframe_interval_ms,
  }
}

#[test]
fn the_keyframe_interval_counts_whole_frames_at_the_frame_rate() {
  assert_eq!(config_at(60, 2_000).keyframe_interval_frames(), 120);
  assert_eq!(config_at(30, 1_000).keyframe_interval_frames(), 30);
  // Rounds down: 1.5 frames of interval is one frame, never a longer distance.
  assert_eq!(config_at(30, 50).keyframe_interval_frames(), 1);
}

#[test]
fn the_keyframe_interval_is_never_zero_frames() {
  assert_eq!(config_at(60, 0).keyframe_interval_frames(), 1);
}

#[test]
fn chunk_debug_reports_the_payload_size_without_its_bytes() {
  let chunk = EncodedChunk {
    key: true,
    data: vec![0xab; 4096],
    time: FrameTime::default(),
    encoded_time_ns: 7,
  };
  let debug = format!("{chunk:?}");
  assert!(debug.contains("data_len: 4096"), "{debug}");
  assert!(!debug.contains("171"), "the payload bytes leaked into Debug: {debug}");
}
