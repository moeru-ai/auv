//! Encoded video of capture streams: one native platform encoder per stream
//! and video profile, shared by every subscriber of it.
//!
//! ```text
//! capture thread --tap--> latest-wins queue (4) --> encoder thread --> platform encoder
//!                                                                        | (encoder thread)
//!                                              GOP cache + per-subscriber bounded queues
//! ```
//!
//! The capture thread never waits on encoding or fan-out: the tap dedupes
//! sequences locally and hands the frame to a small queue that drops its
//! oldest frame when the encoder falls behind. Dropping a source frame before
//! encoding leaves the bitstream intact. Each subscriber has its own bounded
//! queue; one that falls behind drops to the next key chunk and is told how
//! many chunks it missed, so a slow viewer never holds back the encoder or
//! other subscribers. A late joiner replays the cached chunks since the last
//! key chunk when they span at most 1 s; otherwise the encoder is asked for a
//! key frame, and re-encodes its last frame as one when no new frame comes
//! (a static window). A frame whose coded size differs from the open
//! encoder's (a resized window) reopens the encoder at the new size, so a new
//! format and a key chunk follow. See "Capture Stream" in
//! `docs/TERMS_AND_CONCEPTS.md`.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::thread::JoinHandle;
use std::time::Duration;

use auv_api_proto::auv::api::driver::v1 as proto;
use auv_driver::{
  DriverError, EncodedChunk, EncodedSink, EncoderInfo, KeyFrame, PixelSize, StreamFrame, VideoCodec, VideoEncoder, VideoEncoderConfig,
};
use tokio::sync::mpsc;
use tonic::Status;

use super::capture_stream::{LiveStream, StreamDriver};

/// How a stream is encoded; the key of a shared encoder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct VideoProfile {
  pub codec: VideoCodec,
  pub max_size: PixelSize,
  pub target_bitrate_kbps: u32,
  pub keyframe_interval_ms: u32,
}

impl VideoProfile {
  /// The live viewer profile: at most 1080p, H.264, 8 Mbps, a key frame
  /// every 2 s.
  pub(super) const VIEWER: Self = Self {
    codec: VideoCodec::H264,
    max_size: PixelSize {
      width: 1920,
      height: 1080,
    },
    target_bitrate_kbps: 8000,
    keyframe_interval_ms: 2000,
  };

  pub(super) fn from_proto(profile: Option<proto::VideoProfile>) -> Result<Self, Status> {
    let Some(profile) = profile else {
      return Ok(Self::VIEWER);
    };
    let codec = match proto::VideoCodec::try_from(profile.codec) {
      Ok(proto::VideoCodec::Unspecified | proto::VideoCodec::H264) => VideoCodec::H264,
      Err(_) => return Err(Status::invalid_argument(format!("unknown video codec {}", profile.codec))),
    };
    let max_size = match profile.max_size {
      None => Self::VIEWER.max_size,
      Some(size) if !(16..=4096).contains(&size.width) || !(16..=4096).contains(&size.height) => {
        return Err(Status::invalid_argument("video.max_size must be 16..=4096 pixels per side"));
      }
      Some(size) => PixelSize::new(size.width, size.height),
    };
    let target_bitrate_kbps = match profile.target_bitrate_kbps {
      None => Self::VIEWER.target_bitrate_kbps,
      Some(kbps) if !(100..=100_000).contains(&kbps) => {
        return Err(Status::invalid_argument("video.target_bitrate_kbps must be 100..=100000"));
      }
      Some(kbps) => kbps,
    };
    let keyframe_interval_ms = match profile.keyframe_interval {
      None => Self::VIEWER.keyframe_interval_ms,
      Some(duration) => {
        let duration = Duration::try_from(duration).map_err(|_| Status::invalid_argument("video.keyframe_interval must be non-negative"))?;
        if !(Duration::from_millis(100)..=Duration::from_secs(60)).contains(&duration) {
          return Err(Status::invalid_argument("video.keyframe_interval must be 100 ms..=60 s"));
        }
        // At most 60 000 ms, so the cast cannot truncate.
        duration.as_millis() as u32
      }
    };
    Ok(Self {
      codec,
      max_size,
      target_bitrate_kbps,
      keyframe_interval_ms,
    })
  }

  fn keyframe_interval(&self) -> Duration {
    Duration::from_millis(u64::from(self.keyframe_interval_ms))
  }
}

/// The coded size for `frame` under `max`: scaled down to fit, aspect kept,
/// even sides (4:2:0 chroma needs them), never enlarged.
pub(super) fn coded_size(frame: PixelSize, max: PixelSize) -> PixelSize {
  let scale = (f64::from(max.width) / f64::from(frame.width)).min(f64::from(max.height) / f64::from(frame.height)).min(1.0);
  let even = |side: u32| ((f64::from(side) * scale) as u32 & !1).max(2);
  PixelSize::new(even(frame.width), even(frame.height))
}

/// What a subscriber needs to decode the chunks that follow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct VideoFormat {
  pub codec_string: String,
  pub size: PixelSize,
  pub encoder: String,
  pub hardware: bool,
  pub encoder_fallback_reason: Option<String>,
  pub target_bitrate_kbps: u32,
  pub sps: Vec<u8>,
  pub pps: Vec<u8>,
}

/// Why a subscriber skipped chunks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GapCause {
  SubscriberBehind,
  EncoderError,
}

/// One item of a subscriber's queue.
#[derive(Clone, Debug)]
pub(super) enum VideoItem {
  /// Precedes the first chunk and every format change.
  Format(Arc<VideoFormat>),
  Chunk(Arc<EncodedChunk>),
  /// Chunks this subscriber missed; the next chunk is a key chunk.
  Gap {
    dropped: u64,
    cause: GapCause,
    detail: String,
  },
  /// The encoder cannot serve this stream; no more chunks follow.
  Failed(Status),
}

/// NOTICE(stream-video-queues): the frame queue holds 4 frames (~67 ms at
/// 60 fps) so encoder jitter does not drop frames, while a stalled encoder
/// still encodes the newest ones. The GOP cache is bounded so a stream with a
/// long key frame interval cannot grow it without limit.
const FRAME_QUEUE: usize = 4;
const MAX_GOP_CACHE: usize = 600;
/// A late joiner replays the cache only when it is this short; otherwise it
/// waits for a forced key frame.
const MAX_REPLAY: Duration = Duration::from_secs(1);
/// NOTICE(stream-video-forced-keys): a lagging subscriber forces a key frame
/// at most this often, so one persistently slow viewer cannot fill every
/// other subscriber's bitstream with IDRs. Profiles whose key frame interval
/// is at most [`MAX_REPLAY`] never force one for a lagging viewer.
const MIN_FORCED_KEY_SPACING: Duration = Duration::from_secs(1);

/// Frames waiting for the encoder thread. A full queue drops its oldest
/// frame: a live viewer wants the newest picture, and a frame dropped before
/// encoding does not break the bitstream.
#[derive(Default)]
struct FrameQueue {
  state: Mutex<FrameQueueState>,
  ready: Condvar,
}

#[derive(Default)]
struct FrameQueueState {
  frames: VecDeque<Arc<StreamFrame>>,
  closed: bool,
  /// With no frame queued, the encoder thread re-encodes its last frame as
  /// the requested key frame instead of waiting for a new one.
  repeat_requested: bool,
}

/// What the encoder thread does next.
enum Next {
  Frame(Arc<StreamFrame>),
  /// Re-encode the last frame as the requested key frame: the stream
  /// delivered no newer frame.
  RepeatKey,
}

impl FrameQueue {
  fn lock(&self) -> MutexGuard<'_, FrameQueueState> {
    self.state.lock().expect("stream video frame queue poisoned")
  }

  /// Queues `frame`; returns whether an older frame was dropped for it.
  fn push(&self, frame: Arc<StreamFrame>) -> bool {
    let dropped = {
      let mut queue = self.lock();
      if queue.closed {
        return false;
      }
      let dropped = if queue.frames.len() >= FRAME_QUEUE {
        queue.frames.pop_front()
      } else {
        None
      };
      queue.frames.push_back(frame);
      dropped
    };
    self.ready.notify_one();
    // The dropped frame releases its OS surface outside the lock.
    dropped.is_some()
  }

  /// Wakes the encoder thread to re-encode its last frame as the requested
  /// key frame when no new frame is queued, so a subscriber waiting for a key
  /// frame does not wait for a static stream's content to change.
  fn request_repeat(&self) {
    self.lock().repeat_requested = true;
    self.ready.notify_one();
  }

  /// The next frame, or a repeat request, or `None` once the queue is closed.
  /// A queued frame serves a pending repeat request itself.
  fn pop(&self) -> Option<Next> {
    let mut queue = self.lock();
    loop {
      if queue.closed {
        return None;
      }
      if let Some(frame) = queue.frames.pop_front() {
        queue.repeat_requested = false;
        return Some(Next::Frame(frame));
      }
      if std::mem::take(&mut queue.repeat_requested) {
        return Some(Next::RepeatKey);
      }
      queue = self.ready.wait(queue).expect("stream video frame queue poisoned");
    }
  }

  /// Ends the encoder thread's loop; queued frames are not encoded.
  fn close(&self) {
    let frames = {
      let mut queue = self.lock();
      queue.closed = true;
      std::mem::take(&mut queue.frames)
    };
    self.ready.notify_all();
    drop(frames);
  }
}

struct Subscriber {
  id: u64,
  sender: mpsc::Sender<VideoItem>,
  /// The format this subscriber last received.
  format: Option<Arc<VideoFormat>>,
  /// Waiting for a key chunk: new, fallen behind, or after an encoder error.
  need_key: bool,
  missed: u64,
  /// The cause that started the current gap.
  gap: Option<(GapCause, String)>,
}

impl Subscriber {
  /// Starts (or extends) a gap; the subscriber resumes at the next key chunk.
  fn skip(&mut self, cause: GapCause, detail: impl FnOnce() -> String) {
    if !self.need_key {
      self.need_key = true;
      self.gap = Some((cause, detail()));
    }
    self.missed += 1;
  }
}

struct State {
  gop: Vec<Arc<EncodedChunk>>,
  format: Option<Arc<VideoFormat>>,
  subscribers: Vec<Subscriber>,
  failed: Option<Status>,
  info: Option<EncoderInfo>,
  size: Option<PixelSize>,
  /// Read and cleared by the encoder thread at its next frame.
  force_key: Arc<AtomicBool>,
  keyframe_interval: Duration,
  /// Host monotonic ns of the last key frame forced for a lagging subscriber.
  last_lag_key_ns: Option<i64>,
}

/// How [`State::offer`] went.
enum Offer {
  /// Delivered, or skipped because the queue was full; a full queue sends
  /// the subscriber to the next key chunk.
  Kept,
  Closed,
}

impl State {
  fn new(profile: VideoProfile, force_key: Arc<AtomicBool>) -> Self {
    Self {
      gop: Vec::new(),
      format: None,
      subscribers: Vec::new(),
      failed: None,
      info: None,
      size: None,
      force_key,
      keyframe_interval: profile.keyframe_interval(),
      last_lag_key_ns: None,
    }
  }

  /// Delivers `item` unless the queue is full; a full queue sends the
  /// subscriber to the next key chunk.
  fn offer(subscriber: &mut Subscriber, item: VideoItem) -> Offer {
    match subscriber.sender.try_send(item) {
      Ok(()) => Offer::Kept,
      Err(mpsc::error::TrySendError::Full(item)) => {
        if matches!(item, VideoItem::Format(_)) {
          // Resend the format with the key chunk after the gap.
          subscriber.format = None;
        }
        subscriber.skip(GapCause::SubscriberBehind, || "the subscriber fell behind".to_string());
        Offer::Kept
      }
      Err(mpsc::error::TrySendError::Closed(_)) => Offer::Closed,
    }
  }

  /// Asks the encoder for a key frame on behalf of a subscriber that fell
  /// behind and has room again, unless the natural key frame is near or one
  /// was forced recently.
  fn request_lag_key(&mut self) {
    if self.keyframe_interval <= MAX_REPLAY {
      return;
    }
    let now = auv_driver::host_monotonic_ns();
    let spacing = i64::try_from(MIN_FORCED_KEY_SPACING.as_nanos()).unwrap_or(i64::MAX);
    if self.last_lag_key_ns.is_some_and(|last| now - last < spacing) {
      return;
    }
    self.last_lag_key_ns = Some(now);
    // TODO(stream-video-lag-repeat): a lagging viewer of a stream that turns
    // static right after it has room again waits for the next new frame; the
    // repeat that serves late joiners is not used here, since this runs only
    // while chunks still arrive. Revisit when such a viewer is reported.
    self.force_key.store(true, Ordering::SeqCst);
  }

  fn publish(&mut self, chunk: Arc<EncodedChunk>) {
    if chunk.key {
      self.gop.clear();
    }
    if self.gop.len() < MAX_GOP_CACHE {
      self.gop.push(Arc::clone(&chunk));
    }
    let format = self.format.clone();
    let mut resumable = false;
    self.subscribers.retain_mut(|subscriber| {
      if subscriber.need_key {
        // The gap, the format and the key chunk must fit together.
        let room = subscriber.sender.capacity() >= 3;
        if !chunk.key || !room {
          // A new subscriber has not started yet; it already asked for a
          // key frame when it subscribed.
          if subscriber.format.is_some() || subscriber.missed > 0 {
            subscriber.missed += 1;
            resumable |= room;
          }
          return !subscriber.sender.is_closed();
        }
        let gap = subscriber.gap.take();
        if subscriber.missed > 0 {
          let dropped = std::mem::take(&mut subscriber.missed);
          let (cause, detail) = gap.unwrap_or((GapCause::SubscriberBehind, "the subscriber fell behind".to_string()));
          let _ = subscriber.sender.try_send(VideoItem::Gap {
            dropped,
            cause,
            detail,
          });
        }
        subscriber.need_key = false;
      }
      if let Some(format) = &format
        && subscriber.format.as_ref() != Some(format)
      {
        subscriber.format = Some(Arc::clone(format));
        if matches!(Self::offer(subscriber, VideoItem::Format(Arc::clone(format))), Offer::Closed) {
          return false;
        }
        if subscriber.need_key {
          // The format did not fit (counted as missed); the chunk would not
          // decode without it.
          return true;
        }
      }
      matches!(Self::offer(subscriber, VideoItem::Chunk(Arc::clone(&chunk))), Offer::Kept)
    });
    if resumable {
      self.request_lag_key();
    }
  }

  /// The encoder failed a frame: the chunks until the next key chunk may not
  /// decode, so every subscriber skips to it and the encoder is asked for one.
  fn encoder_failed(&mut self, detail: &str) {
    for subscriber in &mut self.subscribers {
      // A subscriber that has not started yet is already waiting for a key.
      if subscriber.format.is_some() {
        subscriber.skip(GapCause::EncoderError, || detail.to_string());
      }
    }
    // The cached GOP is no longer decodable after the failed frame.
    self.gop.clear();
    // NOTICE(stream-video-failed-repeat): the failed frame is not re-encoded
    // at once (no repeat), so an encoder that keeps failing it cannot spin;
    // the next new frame, or a late joiner's repeat, is the key frame.
    self.force_key.store(true, Ordering::SeqCst);
  }

  fn fail(&mut self, status: Status) {
    for subscriber in &self.subscribers {
      let _ = subscriber.sender.try_send(VideoItem::Failed(status.clone()));
    }
    self.failed = Some(status);
  }
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
  state.lock().expect("stream video state poisoned")
}

/// Receives encoder output on the platform encoder's thread.
struct HubSink {
  state: Arc<Mutex<State>>,
  target_bitrate_kbps: u32,
}

impl EncodedSink for HubSink {
  fn chunk(&self, chunk: EncodedChunk) {
    let mut state = lock(&self.state);
    if chunk.key
      && let Some(sets) = auv_video::h264::parameter_sets(&chunk.data)
      && state.format.as_ref().is_none_or(|format| format.sps != sets.sps || format.pps != sets.pps)
    {
      match auv_video::h264::codec_string(sets.sps) {
        Some(codec_string) => {
          let info = state.info.clone().unwrap_or(EncoderInfo {
            name: String::new(),
            hardware: false,
            fallback_reason: None,
          });
          state.format = Some(Arc::new(VideoFormat {
            codec_string,
            size: state.size.unwrap_or_default(),
            encoder: info.name,
            hardware: info.hardware,
            encoder_fallback_reason: info.fallback_reason,
            target_bitrate_kbps: self.target_bitrate_kbps,
            sps: sets.sps.to_vec(),
            pps: sets.pps.to_vec(),
          }));
        }
        None => tracing::warn!("stream video key chunk has an unreadable SPS"),
      }
    }
    if state.format.is_none() {
      // Nothing is decodable before the first key chunk with parameter sets.
      return;
    }
    state.publish(Arc::new(chunk));
  }

  fn failed(&self, error: DriverError) {
    tracing::warn!(%error, "stream video encoder failed a frame");
    lock(&self.state).encoder_failed(&error.to_string());
  }
}

/// A shared encoder of one stream and profile. Dropping the last handle
/// removes its frame tap and closes its queue, which ends the encoder thread.
pub(super) struct Encoder {
  stream: Arc<LiveStream>,
  tap: u64,
  queue: Arc<FrameQueue>,
  dropped_frames: Arc<AtomicU64>,
  state: Arc<Mutex<State>>,
  next_subscriber: AtomicU64,
}

impl Drop for Encoder {
  fn drop(&mut self) {
    self.stream.remove_tap(self.tap);
    // The encoder thread finishes the platform encoder and exits. It is not
    // joined here (this may run on the Runner's runtime thread); Runner
    // shutdown joins it through `Encoders::shutdown`.
    self.queue.close();
  }
}

/// A subscriber's handle: its queue, removed from the encoder on drop.
pub(super) struct Subscription {
  pub items: mpsc::Receiver<VideoItem>,
  encoder: Arc<Encoder>,
  id: u64,
}

impl Subscription {
  pub(super) fn encoder(&self) -> &Arc<Encoder> {
    &self.encoder
  }
}

impl Drop for Subscription {
  fn drop(&mut self) {
    lock(&self.encoder.state).subscribers.retain(|subscriber| subscriber.id != self.id);
  }
}

impl Encoder {
  /// Source frames dropped before encoding because the encoder fell behind.
  pub(super) fn dropped_frames(&self) -> u64 {
    self.dropped_frames.load(Ordering::Relaxed)
  }

  /// Adds a subscriber with a queue of `capacity` items. It starts with the
  /// cached GOP when that is short enough, and otherwise forces a key frame.
  pub(super) fn subscribe(self: &Arc<Self>, capacity: usize) -> Subscription {
    let (sender, items) = mpsc::channel(capacity);
    let id = self.next_subscriber.fetch_add(1, Ordering::Relaxed);
    let mut state = lock(&self.state);
    let mut subscriber = Subscriber {
      id,
      sender,
      format: None,
      need_key: true,
      missed: 0,
      gap: None,
    };
    if let Some(status) = &state.failed {
      let _ = subscriber.sender.try_send(VideoItem::Failed(status.clone()));
    } else if let (Some(format), Some(first), Some(last)) = (state.format.clone(), state.gop.first(), state.gop.last()) {
      let span = Duration::from_nanos(u64::try_from(last.time.arrival_time_ns - first.time.arrival_time_ns).unwrap_or(0));
      if first.key && span <= MAX_REPLAY && state.gop.len() < capacity {
        subscriber.format = Some(Arc::clone(&format));
        let _ = subscriber.sender.try_send(VideoItem::Format(format));
        for chunk in &state.gop {
          let _ = subscriber.sender.try_send(VideoItem::Chunk(Arc::clone(chunk)));
        }
        subscriber.need_key = false;
      }
    }
    if subscriber.need_key && state.failed.is_none() {
      state.force_key.store(true, Ordering::SeqCst);
      // A static stream delivers no new frame for the key, so the last one
      // is re-encoded.
      self.queue.request_repeat();
    }
    state.subscribers.push(subscriber);
    drop(state);
    Subscription {
      items,
      encoder: Arc::clone(self),
      id,
    }
  }
}

/// Starts the encoder thread of `stream` for `profile` and taps the stream.
fn start(driver: &Arc<dyn StreamDriver>, stream: &Arc<LiveStream>, profile: VideoProfile) -> (Arc<Encoder>, Option<JoinHandle<()>>) {
  let force_key = Arc::new(AtomicBool::new(false));
  let state = Arc::new(Mutex::new(State::new(profile, Arc::clone(&force_key))));
  let queue = Arc::new(FrameQueue::default());
  // The tap runs on the capture thread under the tap registry lock. It keeps
  // its sequence tracking local and never touches `state`, so capture never
  // waits for GOP replay or subscriber fan-out.
  let dropped_frames = Arc::new(AtomicU64::new(0));
  let tap_queue = Arc::clone(&queue);
  let tap_dropped = Arc::clone(&dropped_frames);
  let mut last_sequence = None;
  let tap = stream.add_tap(Box::new(move |frame| {
    let sequence = frame.time.source_sequence;
    if last_sequence.is_some_and(|last| sequence <= last) {
      return;
    }
    last_sequence = Some(sequence);
    if tap_queue.push(Arc::clone(frame)) {
      tap_dropped.fetch_add(1, Ordering::Relaxed);
    }
  }));
  let worker = Worker {
    driver: Arc::clone(driver),
    queue: Arc::clone(&queue),
    state: Arc::clone(&state),
    force_key,
    dropped_frames: Arc::clone(&dropped_frames),
    profile,
    frame_rate: stream.max_fps(),
    stream_id: stream.id().to_string(),
  };
  let spawned = std::thread::Builder::new().name(format!("auv-video-{}", stream.id())).spawn(move || worker.run());
  let handle = match spawned {
    Ok(handle) => Some(handle),
    Err(error) => {
      lock(&state).fail(Status::internal(format!("the video encoder thread could not start: {error}")));
      None
    }
  };
  let encoder = Arc::new(Encoder {
    stream: Arc::clone(stream),
    tap,
    queue,
    dropped_frames,
    state,
    next_subscriber: AtomicU64::new(1),
  });
  (encoder, handle)
}

/// The encoder thread: opens the platform encoder on the first frame,
/// reopens it when the coded size changes, and feeds it frames until the
/// queue closes.
struct Worker {
  driver: Arc<dyn StreamDriver>,
  queue: Arc<FrameQueue>,
  state: Arc<Mutex<State>>,
  force_key: Arc<AtomicBool>,
  /// Source frames the queue dropped because the encoder fell behind. Stream
  /// recordings report it; live viewers see only chunk gaps.
  dropped_frames: Arc<AtomicU64>,
  profile: VideoProfile,
  frame_rate: std::num::NonZeroU32,
  stream_id: String,
}

impl Worker {
  fn run(self) {
    let mut encoder: Option<(Box<dyn VideoEncoder>, PixelSize)> = None;
    // NOTICE(stream-video-last-frame): the last encoded frame is kept for a
    // late joiner's repeated key frame. It holds one OS surface of the
    // stream's pool beyond the queue; the stream slot usually holds the
    // same frame.
    let mut last: Option<Arc<StreamFrame>> = None;
    while let Some(next) = self.queue.pop() {
      let frame = match next {
        Next::Frame(frame) => frame,
        Next::RepeatKey => match &last {
          // The frame being encoded when the request came may already have
          // started every waiting subscriber.
          Some(_) if !lock(&self.state).subscribers.iter().any(|subscriber| subscriber.need_key) => continue,
          // `force_key` is still set, so this encodes a key frame. A repeated
          // frame keeps its own times: its pixels are that old, so frame age
          // stays true. Existing subscribers see one more chunk at the same
          // timestamp.
          Some(frame) => Arc::clone(frame),
          // Nothing encoded yet: the first frame starts with a key frame.
          None => continue,
        },
      };
      let size = coded_size(frame.pixel_size, self.profile.max_size);
      if let Some((mut open, _)) = encoder.take_if(|(_, open_size)| *open_size != size) {
        // A resized source: frames are not stretched into the old coded
        // size. Finishing emits every pending chunk of the old size before
        // the new encoder resets the format.
        //
        // TODO(stream-video-resize-debounce): a live window drag reopens the
        // encoder at every new size; coalesce sizes when reopen cost shows
        // in viewer latency.
        if let Err(error) = open.finish() {
          tracing::warn!(stream = %self.stream_id, %error, "stream video encoder finish failed before a resize");
        }
      }
      let (encoder, reopened) = match &mut encoder {
        Some((encoder, _)) => (encoder, false),
        None => match self.open(size) {
          // A new encoder starts with a key frame, also after a resize.
          Some(opened) => (&mut encoder.insert((opened, size)).0, true),
          // The failure reached every subscriber; frames are no longer read.
          None => break,
        },
      };
      let key_frame = if self.force_key.swap(false, Ordering::SeqCst) || reopened {
        KeyFrame::Force
      } else {
        KeyFrame::Auto
      };
      if let Err(error) = encoder.encode(&frame, key_frame) {
        tracing::warn!(stream = %self.stream_id, %error, "stream video frame was not encoded");
        lock(&self.state).encoder_failed(&format!("the video encoder failed a frame: {error}"));
      }
      last = Some(frame);
    }
    if let Some((mut encoder, _)) = encoder
      && let Err(error) = encoder.finish()
    {
      tracing::warn!(stream = %self.stream_id, %error, "stream video encoder finish failed");
    }
    tracing::info!(stream = %self.stream_id, dropped_frames = self.dropped_frames.load(Ordering::Relaxed), "stream video encoder stopped");
  }

  /// Opens the platform encoder at coded `size`. The coded size needs a
  /// frame's size, so this runs on the first frame and on every frame whose
  /// coded size changed.
  fn open(&self, size: PixelSize) -> Option<Box<dyn VideoEncoder>> {
    let sink = Arc::new(HubSink {
      state: Arc::clone(&self.state),
      target_bitrate_kbps: self.profile.target_bitrate_kbps,
    });
    let config = VideoEncoderConfig {
      codec: self.profile.codec,
      size,
      target_bitrate_kbps: self.profile.target_bitrate_kbps,
      frame_rate: self.frame_rate,
      keyframe_interval_ms: self.profile.keyframe_interval_ms,
    };
    match self.driver.open_video_encoder(config, sink) {
      Ok(opened) => {
        let info = opened.info().clone();
        tracing::info!(stream = %self.stream_id, encoder = %info.name, width = size.width, height = size.height, "stream video encoder opened");
        let mut state = lock(&self.state);
        state.info = Some(info);
        state.size = Some(size);
        // The new encoder's first key chunk sets the format, even when its
        // parameter sets equal the old ones; until then nothing of the old
        // format is replayed to a late joiner.
        state.format = None;
        state.gop.clear();
        Some(opened)
      }
      Err(error) => {
        tracing::warn!(stream = %self.stream_id, %error, "stream video encoder could not open");
        let status = super::local_driver::driver_status(error);
        lock(&self.state).fail(Status::new(status.code(), format!("the video encoder could not open: {}", status.message())));
        None
      }
    }
  }
}

#[derive(Default)]
struct Running {
  encoders: HashMap<(String, VideoProfile), Weak<Encoder>>,
  /// Every encoder thread not yet known to have exited, so shutdown can join
  /// threads whose encoder was already dropped.
  workers: Vec<JoinHandle<()>>,
  closed: bool,
}

/// Shared encoders of one Runner, by stream and profile.
#[derive(Clone)]
pub(super) struct Encoders {
  driver: Arc<dyn StreamDriver>,
  running: Arc<Mutex<Running>>,
}

impl Encoders {
  pub(super) fn new(driver: Arc<dyn StreamDriver>) -> Self {
    Self {
      driver,
      running: Arc::new(Mutex::new(Running::default())),
    }
  }

  fn lock(&self) -> MutexGuard<'_, Running> {
    self.running.lock().expect("stream video encoders poisoned")
  }

  /// The running encoder of `stream` and `profile`, or a new one.
  pub(super) fn get_or_start(&self, stream: &Arc<LiveStream>, profile: VideoProfile) -> Result<Arc<Encoder>, Status> {
    let mut running = self.lock();
    if running.closed {
      return Err(Status::unavailable("the Runner is shutting down"));
    }
    running.encoders.retain(|_, encoder| encoder.strong_count() > 0);
    running.workers.retain(|worker| !worker.is_finished());
    let key = (stream.id().to_string(), profile);
    if let Some(encoder) = running.encoders.get(&key).and_then(Weak::upgrade)
      && Arc::ptr_eq(&encoder.stream, stream)
    {
      return Ok(encoder);
    }
    let (encoder, worker) = start(&self.driver, stream, profile);
    running.encoders.insert(key, Arc::downgrade(&encoder));
    running.workers.extend(worker);
    Ok(encoder)
  }

  /// Ends every subscription, finishes every platform encoder and joins its
  /// thread; for Runner shutdown.
  pub(super) async fn shutdown(&self) {
    let (encoders, workers) = {
      let mut running = self.lock();
      running.closed = true;
      let encoders = running.encoders.drain().filter_map(|(_, encoder)| encoder.upgrade()).collect::<Vec<_>>();
      (encoders, std::mem::take(&mut running.workers))
    };
    for encoder in &encoders {
      lock(&encoder.state).fail(Status::unavailable("the Runner is shutting down"));
      encoder.queue.close();
    }
    drop(encoders);
    let _ = tokio::task::spawn_blocking(move || {
      for worker in workers {
        let _ = worker.join();
      }
    })
    .await;
  }
}

/// The Unix clock against the host monotonic clock, read back to back.
fn clock_anchor() -> proto::ClockAnchor {
  let host_monotonic_ns = auv_driver::host_monotonic_ns();
  let unix_time_ns = std::time::SystemTime::now()
    .duration_since(std::time::UNIX_EPOCH)
    .map_or(0, |elapsed| i64::try_from(elapsed.as_nanos()).unwrap_or(i64::MAX));
  proto::ClockAnchor {
    host_monotonic_ns,
    unix_time_ns,
  }
}

pub(super) fn format_to_proto(format: &VideoFormat) -> proto::VideoConfig {
  proto::VideoConfig {
    codec: proto::VideoCodec::H264 as i32,
    codec_string: format.codec_string.clone(),
    coded_width: format.size.width,
    coded_height: format.size.height,
    encoder: format.encoder.clone(),
    hardware: format.hardware,
    encoder_fallback_reason: format.encoder_fallback_reason.clone().unwrap_or_default(),
    target_bitrate_kbps: format.target_bitrate_kbps,
    clock: Some(clock_anchor()),
  }
}

pub(super) fn gap_to_proto(dropped: u64, cause: GapCause, detail: String) -> proto::VideoGap {
  proto::VideoGap {
    dropped_chunks: dropped,
    cause: match cause {
      GapCause::SubscriberBehind => proto::VideoGapCause::SubscriberBehind,
      GapCause::EncoderError => proto::VideoGapCause::EncoderError,
    } as i32,
    detail,
  }
}

#[cfg(test)]
#[path = "stream_video_test.rs"]
mod tests;
