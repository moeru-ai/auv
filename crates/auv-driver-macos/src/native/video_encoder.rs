//! VideoToolbox H.264 encoders behind `auv_driver_common::VideoEncoder`.
//!
//! Swift owns the `VTCompressionSession` (`VideoEncoder.swift`). Frames are
//! submitted by the handle of the `CVPixelBuffer` the capture stream retained
//! ([`super::capture_stream::retained_handle`]), so VideoToolbox reads the
//! stream's IOSurface with no CPU copy. Encoded samples come back on
//! VideoToolbox's output thread (`native_video_encoder_*` in `binding.rs`) as
//! AVCC bytes plus the SPS/PPS of key samples; this module turns them into
//! Annex B [`EncodedChunk`]s in one copy and routes them to the sink.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};

use auv_driver_common::{
  DriverError, DriverResult, EncodedChunk, EncodedSink, EncoderInfo, FrameTime, KeyFrame, StreamFrame, VideoCodec, VideoEncoder,
  VideoEncoderConfig,
};

use super::binding::ffi;
use super::capture_stream::{call_sink, retained_handle};
use crate::session::backend;

/// The sink of one encoder and the times of frames submitted to it.
struct EncoderContext {
  sink: Arc<dyn EncodedSink>,
  /// Source frame times by encoder-local submission number, until the
  /// frame's sample or failure comes back.
  ///
  /// Keyed by submission and not by `FrameTime::source_sequence`: sequences
  /// restart when the Runner reopens a stream into the same encoder, and a
  /// sequence key would then attach a chunk to the wrong frame's times.
  pending: Mutex<BTreeMap<u64, FrameTime>>,
}

impl EncoderContext {
  fn pending(&self) -> MutexGuard<'_, BTreeMap<u64, FrameTime>> {
    // Every critical section is one insert, remove or pop; a panic cannot
    // leave the map inconsistent.
    self.pending.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
  }

  /// Records the times of `submission`, evicting the oldest entries beyond
  /// [`MAX_PENDING_FRAMES`].
  fn submit(&self, submission: u64, time: FrameTime) {
    let mut pending = self.pending();
    while pending.len() >= MAX_PENDING_FRAMES {
      pending.pop_first();
    }
    pending.insert(submission, time);
  }
}

/// NOTICE(video-encoder-pending-bound): VideoToolbox may drop a frame without
/// calling the output handler (for example when the session is invalidated
/// mid-flight). With frame reordering off, samples return in submission
/// order within a few frames, so times older than this many submissions
/// belong to frames that will never come back and are discarded.
const MAX_PENDING_FRAMES: usize = 120;

static ENCODERS: LazyLock<Mutex<HashMap<u64, Arc<EncoderContext>>>> = LazyLock::new(Default::default);
static NEXT_ENCODER_ID: AtomicU64 = AtomicU64::new(1);

fn encoders() -> MutexGuard<'static, HashMap<u64, Arc<EncoderContext>>> {
  // Every critical section is one insert, get or remove.
  ENCODERS.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn context(encoder_id: u64) -> Option<Arc<EncoderContext>> {
  encoders().get(&encoder_id).cloned()
}

/// Opens a VideoToolbox H.264 session: the hardware encoder in low-latency
/// mode, or the software encoder (reported `hardware: false`) on a Mac
/// without one. Why a preferred session was refused is reported in
/// `EncoderInfo::fallback_reason`.
pub(crate) fn open(config: VideoEncoderConfig, sink: Arc<dyn EncodedSink>) -> DriverResult<NativeVideoEncoder> {
  match config.codec {
    VideoCodec::H264 => {}
    // A codec added to the contract is refused until this backend learns it.
    _ => return Err(DriverError::unsupported("a non-H.264 codec on the VideoToolbox encoder")),
  }
  if config.size.width == 0 || config.size.height == 0 {
    return Err(DriverError::InvalidInput {
      message: format!("video encoder size {}x{} is empty", config.size.width, config.size.height),
    });
  }
  if i32::try_from(config.size.width).is_err() || i32::try_from(config.size.height).is_err() {
    return Err(DriverError::InvalidInput {
      message: format!("video encoder size {}x{} exceeds VideoToolbox dimension limit", config.size.width, config.size.height),
    });
  }
  let encoder_id = NEXT_ENCODER_ID.fetch_add(1, Ordering::Relaxed);
  // Registered first: the output handler of the first frame can run before
  // `encode` returns.
  encoders().insert(
    encoder_id,
    Arc::new(EncoderContext {
      sink,
      pending: Mutex::new(BTreeMap::new()),
    }),
  );
  let response = ffi::open_video_encoder(ffi::NativeVideoEncoderOpenRequest {
    encoder_id,
    width: config.size.width,
    height: config.size.height,
    target_bitrate_kbps: config.target_bitrate_kbps,
    frame_rate: config.frame_rate.get(),
    keyframe_interval_ms: config.keyframe_interval_ms,
    keyframe_interval_frames: config.keyframe_interval_frames(),
  });
  if response.error_message.is_some() {
    encoders().remove(&encoder_id);
    return super::error::native_result("open_video_encoder", None, response.error_message, response.recovery_hint)
      .map_err(crate::session::backend);
  }
  Ok(NativeVideoEncoder {
    id: Some(encoder_id),
    next_submission: 0,
    info: encoder_info(response),
  })
}

/// The `EncoderInfo` of an opened session. Swift reports which preferred
/// sessions VideoToolbox refused; the reason names what the open session
/// lacks: low-latency rate control on the hardware encoder, or the hardware
/// encoder itself.
fn encoder_info(response: ffi::NativeVideoEncoderOpenResponse) -> EncoderInfo {
  let fallback_reason = response.refused_sessions.map(|refused| {
    if response.hardware {
      format!("hardware encoder without low-latency rate control; VideoToolbox refused {refused}")
    } else {
      format!("no hardware H.264 encoder; VideoToolbox refused {refused}")
    }
  });
  EncoderInfo {
    name: response.encoder_name,
    hardware: response.hardware,
    fallback_reason,
  }
}

/// An open VideoToolbox session. Dropping it finishes the session.
pub(crate) struct NativeVideoEncoder {
  id: Option<u64>,
  next_submission: u64,
  info: EncoderInfo,
}

impl VideoEncoder for NativeVideoEncoder {
  fn info(&self) -> &EncoderInfo {
    &self.info
  }

  fn encode(&mut self, frame: &StreamFrame, key_frame: KeyFrame) -> DriverResult<()> {
    let Some(id) = self.id else {
      return Err(DriverError::FailedPrecondition {
        message: "the video encoder is finished".to_string(),
        recovery: Some("open a new encoder".to_string()),
      });
    };
    let Some(handle) = retained_handle(frame) else {
      return Err(DriverError::InvalidInput {
        message: format!("the VideoToolbox encoder only takes macOS ScreenCaptureKit stream frames; got a `{}` frame", frame.backend),
      });
    };
    // NOTICE(video-encoder-content-rect): VideoToolbox encodes the whole
    // pixel buffer, scaled to the coded size, not the frame's content rect.
    // The two differ only while a resized window's stream output has not
    // followed it yet (`followWindowSize` in `CaptureStream.swift`): a
    // shrunk window then sits in the top-left of a larger buffer for about
    // 150 ms. Cropping needs a pixel transfer per frame; add it if that
    // transient matters to a viewer.
    let submission = self.next_submission;
    self.next_submission += 1;
    let Some(context) = context(id) else {
      return Err(DriverError::Backend {
        message: format!("video encoder {id} has no callback context"),
      });
    };
    context.submit(submission, frame.time);
    // The stream's source time keeps the encoder's timeline on the frame
    // clock; the arrival time stands in when the OS gave none.
    let pts_ns = frame.time.source_time_ns.unwrap_or(frame.time.arrival_time_ns);
    let response = ffi::encode_stream_frame(id, handle, pts_ns, submission, key_frame == KeyFrame::Force);
    if response.ok {
      return Ok(());
    }
    context.pending().remove(&submission);
    Err(DriverError::Backend {
      message: response.error_message.unwrap_or_else(|| "VideoToolbox rejected the frame".to_string()),
    })
  }

  fn finish(&mut self) -> DriverResult<()> {
    let Some(id) = self.id.take() else {
      return Ok(());
    };
    // Completing the session runs the output handler for every pending frame
    // before it returns; the context is removed afterwards so those chunks
    // still reach the sink, and late callbacks find nothing to call.
    let response = ffi::finish_video_encoder(id);
    encoders().remove(&id);
    if response.ok {
      Ok(())
    } else {
      Err(DriverError::Backend {
        message: response.error_message.unwrap_or_else(|| "video encoder finish failed".to_string()),
      })
    }
  }
}

impl Drop for NativeVideoEncoder {
  fn drop(&mut self) {
    let _ = self.finish();
  }
}

/// Delivers one encoded sample: `parameter_sets` (Annex B SPS and PPS, key
/// samples only) followed by the AVCC NAL units of `avcc` rewritten to Annex B.
pub(super) fn deliver_sample(sample: ffi::NativeEncodedSample, parameter_sets: &[u8], avcc: &[u8]) {
  let Some(context) = context(sample.encoder_id) else {
    return;
  };
  let Some(time) = context.pending().remove(&sample.submission) else {
    call_sink(|| context.sink.failed(backend(format!("VideoToolbox returned submission {}, which is not pending", sample.submission))));
    return;
  };
  if sample.key && parameter_sets.is_empty() {
    call_sink(|| context.sink.failed(backend(format!("VideoToolbox key frame {} has no SPS/PPS", time.source_sequence))));
    return;
  }
  let mut data = Vec::with_capacity(parameter_sets.len() + avcc.len() + avcc.len() / 64 + 16);
  data.extend_from_slice(parameter_sets);
  if let Err(reason) = append_annex_b(&mut data, avcc, sample.nal_length_size as usize) {
    call_sink(|| context.sink.failed(backend(format!("frame {}: {reason}", time.source_sequence))));
    return;
  }
  let chunk = EncodedChunk {
    key: sample.key,
    data,
    time,
    encoded_time_ns: sample.encoded_ns,
  };
  call_sink(|| context.sink.chunk(chunk));
}

pub(super) fn deliver_failure(encoder_id: u64, submission: u64, reason: String) {
  let Some(context) = context(encoder_id) else {
    return;
  };
  let sequence = context.pending().remove(&submission).map(|time| time.source_sequence);
  let message = match sequence {
    Some(sequence) => format!("frame {sequence}: {reason}"),
    None => format!("submission {submission}: {reason}"),
  };
  call_sink(|| context.sink.failed(backend(message)));
}

/// Forgets a submission VideoToolbox dropped on purpose.
///
/// NOTICE(video-encoder-real-time-drops): with `RealTime` on, VideoToolbox
/// drops frames when it falls behind. Frame reordering is off, so a dropped
/// frame was never coded and later frames still decode; reporting it through
/// `EncodedSink::failed` would make the Runner force a key frame per drop,
/// which adds load and causes more drops.
///
/// TODO(video-encoder-drop-count): drops are not counted or reported; add a
/// counter to `EncoderInfo` or a sink callback when a consumer needs it.
pub(super) fn deliver_drop(encoder_id: u64, submission: u64) {
  if let Some(context) = context(encoder_id) {
    context.pending().remove(&submission);
  }
}

/// Appends the NAL units of AVCC sample data (each prefixed by a big-endian
/// length of `length_size` bytes, ISO/IEC 14496-15) to `out` as Annex B,
/// each behind a 4-byte start code.
///
/// NAL payloads already carry emulation prevention bytes, so they are copied
/// unchanged. Malformed data is an error rather than a truncated access unit.
fn append_annex_b(out: &mut Vec<u8>, avcc: &[u8], length_size: usize) -> Result<(), String> {
  if !matches!(length_size, 1 | 2 | 4) {
    return Err(format!("unsupported AVCC NAL length size {length_size}"));
  }
  let mut rest = avcc;
  while !rest.is_empty() {
    let Some((prefix, tail)) = rest.split_at_checked(length_size) else {
      return Err(format!("AVCC data ends inside a {length_size}-byte length prefix"));
    };
    let length = prefix.iter().fold(0usize, |length, &byte| (length << 8) | usize::from(byte));
    if length == 0 {
      return Err("AVCC data holds an empty NAL unit".to_string());
    }
    let Some((unit, tail)) = tail.split_at_checked(length) else {
      return Err(format!("AVCC NAL unit of {length} bytes overruns the sample ({} bytes left)", tail.len()));
    };
    out.extend_from_slice(&[0, 0, 0, 1]);
    out.extend_from_slice(unit);
    rest = tail;
  }
  Ok(())
}

#[cfg(test)]
#[path = "video_encoder_test.rs"]
mod tests;
