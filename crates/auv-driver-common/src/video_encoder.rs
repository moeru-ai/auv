//! Hardware video encoding of capture stream frames.
//!
//! A platform encoder takes [`StreamFrame`]s in their OS surface (no CPU
//! copy) and hands back encoded access units on its own thread. The Runner
//! owns encoders and fans their output out to viewers and recordings. Native
//! platform encoders only: AUV does not link FFmpeg. Bitstream and container
//! helpers live in `auv-video`. Every name here is provisional.

use std::num::NonZeroU32;
use std::sync::Arc;

use crate::capture_stream::{FrameTime, StreamFrame};
use crate::geometry::PixelSize;
use crate::{DriverError, DriverResult};

/// Codec of an encoded stream.
///
/// TODO(capture-stream-video-codecs): HEVC (macOS above 4K, where H.264
/// refuses 6016x3384) and AV1 are deferred until a consumer needs them; the
/// viewer and the recorder both take H.264.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum VideoCodec {
  #[default]
  H264,
}

/// What an encoder is opened with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct VideoEncoderConfig {
  pub codec: VideoCodec,
  /// Coded size. Frames of another size are scaled by the encoder.
  pub size: PixelSize,
  pub target_bitrate_kbps: u32,
  /// Expected frame rate, for rate control. Zero is not a frame rate.
  pub frame_rate: NonZeroU32,
  /// Longest distance between key frames, in milliseconds.
  pub keyframe_interval_ms: u32,
}

impl VideoEncoderConfig {
  /// The key frame interval in frames at the expected frame rate: the GOP
  /// length an encoder that counts frames is configured with.
  ///
  /// Rounds down, so the distance between key frames never exceeds
  /// `keyframe_interval_ms`, and is at least 1: some encoders read a GOP of 0
  /// as "their default", which can be infinite.
  pub fn keyframe_interval_frames(&self) -> u32 {
    let frames = u64::from(self.frame_rate.get()) * u64::from(self.keyframe_interval_ms) / 1000;
    frames.clamp(1, u64::from(u32::MAX)) as u32
  }
}

/// One encoded access unit.
#[derive(Clone, PartialEq, Eq)]
pub struct EncodedChunk {
  /// An IDR: decodable on its own, with the parameter sets in `data`.
  pub key: bool,
  /// One H.264 access unit in Annex B form (start codes). Key chunks start
  /// with their SPS and PPS.
  pub data: Vec<u8>,
  /// Times of the source frame.
  pub time: FrameTime,
  /// Host monotonic ns when the encoder handed the chunk back.
  pub encoded_time_ns: i64,
}

impl std::fmt::Debug for EncodedChunk {
  // The payload is elided: a key chunk is hundreds of KiB, which would flood
  // logs that print the chunk.
  fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    formatter
      .debug_struct("EncodedChunk")
      .field("key", &self.key)
      .field("data_len", &self.data.len())
      .field("time", &self.time)
      .field("encoded_time_ns", &self.encoded_time_ns)
      .finish()
  }
}

/// Where an encoder delivers. Called on a platform encoder thread; an
/// implementation must return quickly and must not call back into the
/// encoder.
pub trait EncodedSink: Send + Sync {
  fn chunk(&self, chunk: EncodedChunk);

  /// The encoder failed a frame; later frames may still succeed.
  fn failed(&self, error: DriverError);
}

/// What a platform encoder is, as reported to viewers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EncoderInfo {
  /// Platform encoder identity, e.g.
  /// `videotoolbox.com.apple.videotoolbox.videoencoder.ave.avc`.
  pub name: String,
  pub hardware: bool,
  /// Why the platform did not give the preferred encoder, a hardware encoder
  /// in low-latency mode; `None` when it did. Mirrors
  /// [`Capture::fallback_reason`](crate::Capture::fallback_reason): the
  /// encoder still works, and viewers and recordings can show why it is not
  /// the preferred one.
  pub fallback_reason: Option<String>,
}

/// Whether [`VideoEncoder::encode`] must make a frame a key frame.
///
/// Backends check for [`KeyFrame::Force`], so a variant they do not know
/// falls back to [`KeyFrame::Auto`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum KeyFrame {
  /// The encoder decides, from its key frame interval.
  #[default]
  Auto,
  /// An IDR at this frame, for example for a viewer that just joined.
  Force,
}

/// An open platform encoder. Dropping it stops the encoder.
///
/// TODO(capture-stream-encoder-finish): `finish` takes `&mut self`, so an
/// `encode` after it is a runtime error. Consuming the box would make it a
/// compile error, but `Drop` has to run the same shutdown, so every backend
/// keeps a finished state anyway. Revisit when a backend can drop that state.
pub trait VideoEncoder: Send {
  fn info(&self) -> &EncoderInfo;

  /// Submits one frame. Returns once the platform accepted it; the chunk
  /// arrives later at the sink.
  fn encode(&mut self, frame: &StreamFrame, key_frame: KeyFrame) -> DriverResult<()>;

  /// Emits every submitted frame and stops the encoder.
  fn finish(&mut self) -> DriverResult<()>;
}

/// A driver session that can open a platform video encoder for its own
/// capture stream frames.
///
/// An encoder only accepts frames from streams of the same driver: it reads
/// the OS surface behind [`StreamFrame::pixels`]. The default reports
/// [`DriverError::Unsupported`].
pub trait VideoEncoderCapability {
  fn open_video_encoder(&self, config: VideoEncoderConfig, sink: Arc<dyn EncodedSink>) -> DriverResult<Box<dyn VideoEncoder>> {
    let _ = (config, sink);
    Err(DriverError::unsupported("video encoder"))
  }
}

#[cfg(test)]
#[path = "video_encoder_test.rs"]
mod tests;
