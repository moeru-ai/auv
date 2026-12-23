use std::sync::Arc;

use super::*;

struct NoEncoders;

impl VideoEncoderCapability for NoEncoders {}

struct NullSink;

impl EncodedSink for NullSink {
  fn chunk(&self, _: EncodedChunk) {}
  fn failed(&self, _: String) {}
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
