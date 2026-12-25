//! Stream recordings: capture streams recorded as fragmented MP4 segments
//! that become trace artifacts when they close. "Stream recording" is not
//! run recording; see "Capture Stream" in `docs/TERMS_AND_CONCEPTS.md`.
//!
//! A recording is one more subscriber of the stream's shared encoder. Its
//! writer task muxes the encoded chunks without re-encoding (file IO runs on
//! the blocking pool):
//!
//! ```text
//! <root>/recordings/<recording id>/
//!   recording.jsonl        append-only journal: fragments, closed segments
//!   recording.lock         OS lock held by the writer or recovery sweep
//!   seg-<n>.partial.mp4    the open segment, playable to its last fragment
//!   seg-<n>.mp4            a closed segment, until its artifact is stored
//! ```
//!
//! A segment closes at the first key frame after the segment duration, so
//! every segment starts with an IDR. Fragments hold about 1 s. Media time is
//! `frame time - segment base time`, on the host monotonic clock of
//! `FrameTime`, so any span with `mono` times maps into the segment. A killed
//! Runner leaves a `.partial.mp4`; the recovery sweep at the next Runner start
//! truncates it to the last journaled fragment.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use auv_api_proto::auv::api::driver::v1 as proto;
use auv_driver::EncodedChunk;
use auv_video::fmp4;
use auv_video::h264::ParameterSets;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
use tonic::Status;

use super::capture_stream::{ExplicitLeases, Lease, SlotState};
use super::stream_video::{Encoder, Subscription, VideoFormat, VideoItem};

/// NOTICE(stream-recording-defaults): 60 s segments and ~1 s fragments are
/// provisional; a crash loses at most the last unfinished fragment.
pub(super) const DEFAULT_SEGMENT: Duration = Duration::from_secs(60);
/// NOTICE(stream-recording-segment-max): a segment becomes an artifact only
/// when it closes, so one hour bounds how much video waits on the Runner host
/// for its artifact. Provisional, like the defaults above.
pub(super) const MAX_SEGMENT: Duration = Duration::from_secs(60 * 60);
const FRAGMENT: Duration = Duration::from_secs(1);
/// The recording's queue on the shared encoder: ~17 s at 60 fps, so a
/// segment's artifact copy never makes the recording drop chunks.
pub(super) const QUEUE: usize = 1024;
const SEGMENT_PURPOSE: &str = "auv.stream_recording.segment";
/// Items written per blocking-pool hop.
const WRITE_BATCH: usize = 64;
/// NOTICE(stream-recording-stop-deadline): a stop waits this long for the
/// last fragment, the rename and the artifact copy of the last segment;
/// beyond it the stop reports DEADLINE_EXCEEDED and the writer finishes in
/// the background.
const STOP_DEADLINE: Duration = Duration::from_secs(30);
/// NOTICE(stream-recording-retention): stopped recordings stay readable
/// (GetStreamRecording) until this many newer ones have stopped.
const MAX_FINISHED: usize = 32;

/// One journal line.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum JournalEntry {
  /// The segment file is complete up to `end_offset`.
  Fragment {
    segment: u32,
    end_offset: u64,
    first_sequence: u64,
    last_sequence: u64,
    end_time_ns: i64,
  },
  Segment(SegmentRecord),
  /// The recovery sweep kept `byte_length` bytes of an interrupted segment.
  Recovered {
    segment: u32,
    path: PathBuf,
    byte_length: u64,
  },
}

/// A closed segment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct SegmentRecord {
  pub segment: u32,
  pub path: PathBuf,
  pub byte_length: u64,
  pub sha256: [u8; 32],
  pub base_time_ns: i64,
  pub first_sequence: u64,
  pub last_sequence: u64,
  pub frames: u64,
  pub duration_ns: i64,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub artifact_uri: Option<String>,
}

fn segment_path(dir: &Path, index: u32, partial: bool) -> PathBuf {
  dir.join(if partial {
    format!("seg-{index}.partial.mp4")
  } else {
    format!("seg-{index}.mp4")
  })
}

fn ticks(ns: i64) -> u64 {
  // Saturating: a frame time before the base (should not happen) maps to 0.
  (u64::try_from(ns).unwrap_or(0) as u128 * u128::from(fmp4::TIMESCALE) / 1_000_000_000) as u64
}

fn ticks_to_ns(ticks: u64) -> i64 {
  (i128::from(ticks) * 1_000_000_000 / i128::from(fmp4::TIMESCALE)) as i64
}

fn frame_ns(chunk: &EncodedChunk) -> i64 {
  chunk.time.source_time_ns.unwrap_or(chunk.time.arrival_time_ns)
}

/// The open segment file.
struct OpenSegment {
  index: u32,
  file: File,
  path: PathBuf,
  hasher: Sha256,
  bytes: u64,
  base_ns: i64,
  first_sequence: u64,
  last_sequence: u64,
  /// Frame time of the newest chunk.
  last_ns: i64,
  frames: u64,
  /// Fragment numbering and the decode timeline; its decode time is the end
  /// of the last written fragment, in ticks.
  fmp4: fmp4::Fragmenter,
  /// Chunks waiting for the next fragment; durations need the next chunk.
  pending: Vec<Arc<EncodedChunk>>,
}

impl OpenSegment {
  fn write(&mut self, bytes: &[u8]) -> std::io::Result<()> {
    self.file.write_all(bytes)?;
    self.hasher.update(bytes);
    self.bytes += bytes.len() as u64;
    Ok(())
  }
}

/// Segments one recording's chunks into files and journals them. Pure
/// blocking file IO; the caller turns closed segments into artifacts.
pub(super) struct SegmentWriter {
  dir: PathBuf,
  journal: File,
  segment_duration: Duration,
  format: Option<Arc<VideoFormat>>,
  open: Option<OpenSegment>,
  next_index: u32,
  pub frames: u64,
  pub dropped: u64,
  closed_duration_ns: i64,
  /// Dropped last, after every writer file. Never unlink the lock file: a
  /// replacement inode would allow another process to take a second lock.
  _lock: File,
}

/// Excludes other writers and recovery without waiting on a live recording.
fn lock_recording(dir: &Path) -> std::io::Result<File> {
  let file = OpenOptions::new().create(true).truncate(false).read(true).write(true).open(dir.join("recording.lock"))?;
  file.try_lock().map_err(std::io::Error::from)?;
  Ok(file)
}

impl SegmentWriter {
  pub(super) fn create(dir: PathBuf, segment_duration: Duration) -> std::io::Result<Self> {
    std::fs::create_dir_all(&dir)?;
    let lock = lock_recording(&dir)?;
    let journal = OpenOptions::new().create(true).append(true).open(dir.join("recording.jsonl"))?;
    Ok(Self {
      dir,
      journal,
      segment_duration,
      format: None,
      open: None,
      next_index: 0,
      frames: 0,
      dropped: 0,
      closed_duration_ns: 0,
      _lock: lock,
    })
  }

  fn journal(&mut self, entry: &JournalEntry) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(entry).map_err(std::io::Error::other)?;
    line.push(b'\n');
    self.journal.write_all(&line)?;
    self.journal.sync_data()
  }

  /// Bytes written so far in the open segment.
  pub(super) fn open_bytes(&self) -> u64 {
    self.open.as_ref().map_or(0, |open| open.bytes)
  }

  /// Media time recorded so far.
  pub(super) fn duration_ns(&self) -> i64 {
    self.closed_duration_ns + self.open.as_ref().map_or(0, |open| open.last_ns - open.base_ns)
  }

  /// Whether chunks wait for a fragment that only a later chunk would flush.
  pub(super) fn has_pending(&self) -> bool {
    self.open.as_ref().is_some_and(|open| !open.pending.is_empty())
  }

  /// Takes one item of the encoder queue. Returns a segment that closed.
  pub(super) fn push(&mut self, item: VideoItem) -> std::io::Result<Option<SegmentRecord>> {
    match item {
      VideoItem::Format(format) => {
        // A new coded format needs a new `avcC`, so it starts a new segment
        // at its key chunk.
        let closed = if self.format.as_ref().is_some_and(|current| current != &format) {
          self.close(None)?
        } else {
          None
        };
        self.format = Some(format);
        Ok(closed)
      }
      VideoItem::Gap { dropped, .. } => {
        self.dropped += dropped;
        Ok(None)
      }
      VideoItem::Failed(_) => Ok(None),
      VideoItem::Chunk(chunk) => self.chunk(chunk),
    }
  }

  fn chunk(&mut self, chunk: Arc<EncodedChunk>) -> std::io::Result<Option<SegmentRecord>> {
    let time = frame_ns(&chunk);
    // Saturating: a duration beyond `i64` nanoseconds must not wrap negative
    // and close a segment at every key frame.
    let segment_ns = i64::try_from(self.segment_duration.as_nanos()).unwrap_or(i64::MAX);
    let mut closed = None;
    if let Some(open) = &self.open
      && chunk.key
      && time.saturating_sub(open.base_ns) >= segment_ns
    {
      closed = self.close(Some(time))?;
    }
    if self.open.is_none() {
      let Some(format) = self.format.clone() else {
        return Ok(closed);
      };
      if !chunk.key {
        // A segment must start with an IDR.
        self.dropped += 1;
        return Ok(closed);
      }
      self.open_segment(&format, &chunk)?;
    }
    let open = self.open.as_mut().expect("segment is open");
    if let Some(first) = open.pending.first()
      && time - frame_ns(first) >= FRAGMENT.as_nanos() as i64
    {
      self.flush_fragment(Some(time))?;
    }
    let open = self.open.as_mut().expect("segment is open");
    open.last_sequence = chunk.time.source_sequence;
    open.last_ns = open.last_ns.max(time);
    open.frames += 1;
    open.pending.push(chunk);
    self.frames += 1;
    Ok(closed)
  }

  fn open_segment(&mut self, format: &VideoFormat, chunk: &EncodedChunk) -> std::io::Result<()> {
    let track = fmp4::Track::new(
      format.size.width,
      format.size.height,
      ParameterSets {
        sps: &format.sps,
        pps: &format.pps,
      },
    )
    .map_err(|error| {
      std::io::Error::new(std::io::ErrorKind::InvalidData, format!("the encoder's parameter sets are not muxable: {error}"))
    })?;
    let index = self.next_index;
    self.next_index += 1;
    let path = segment_path(&self.dir, index, true);
    let file = OpenOptions::new().create(true).write(true).truncate(true).open(&path)?;
    let mut open = OpenSegment {
      index,
      file,
      path,
      hasher: Sha256::new(),
      bytes: 0,
      base_ns: frame_ns(chunk),
      first_sequence: chunk.time.source_sequence,
      last_sequence: chunk.time.source_sequence,
      last_ns: frame_ns(chunk),
      frames: 0,
      fmp4: fmp4::Fragmenter::new(&track),
      pending: Vec::new(),
    };
    let init_segment = open.fmp4.init_segment().to_vec();
    open.write(&init_segment)?;
    self.open = Some(open);
    Ok(())
  }

  /// Writes the pending chunks as one fragment. `next_ns` is the next chunk's
  /// time, which ends the last pending chunk; without it the last chunk
  /// repeats the previous duration.
  fn flush_fragment(&mut self, next_ns: Option<i64>) -> std::io::Result<()> {
    let open = self.open.as_mut().expect("segment is open");
    if open.pending.is_empty() {
      return Ok(());
    }
    let pending = std::mem::take(&mut open.pending);
    let starts: Vec<u64> = pending.iter().map(|chunk| ticks(frame_ns(chunk) - open.base_ns)).collect();
    // Decode times never go backwards, even if frame times do.
    open.fmp4.skip_to(starts[0]);
    let base = open.fmp4.decode_time();
    let mut samples = Vec::with_capacity(pending.len());
    let mut cursor = base;
    for (position, chunk) in pending.iter().enumerate() {
      let end = match (starts.get(position + 1), next_ns) {
        (Some(&next), _) => next,
        (None, Some(next_ns)) => ticks(next_ns - open.base_ns),
        (None, None) => {
          let previous = if position > 0 {
            starts[position] - starts[position - 1]
          } else {
            u64::from(fmp4::TIMESCALE / 60)
          };
          starts[position] + previous
        }
      };
      let duration = end.saturating_sub(cursor).max(1);
      samples.push(fmp4::Sample::from_annex_b(&chunk.data, u32::try_from(duration).unwrap_or(u32::MAX)));
      cursor += duration;
    }
    let fragment = open.fmp4.fragment(&samples);
    open.write(&fragment)?;
    open.file.sync_data()?;
    let entry = JournalEntry::Fragment {
      segment: open.index,
      end_offset: open.bytes,
      first_sequence: pending[0].time.source_sequence,
      last_sequence: pending[pending.len() - 1].time.source_sequence,
      end_time_ns: open.base_ns + ticks_to_ns(cursor),
    };
    self.journal(&entry)
  }

  /// Writes the pending chunks of a stream whose content stopped changing,
  /// so a static window still reaches the journal within about a fragment.
  ///
  /// NOTICE(stream-recording-idle-flush): the last chunk's duration is a
  /// guess (the previous frame interval). A later chunk then starts after a
  /// decode-time gap instead of extending it; players show the last picture
  /// through the gap.
  pub(super) fn flush_idle(&mut self) -> std::io::Result<()> {
    if !self.has_pending() {
      return Ok(());
    }
    self.flush_fragment(None)
  }

  /// Closes the open segment: last fragment, rename, journal.
  pub(super) fn close(&mut self, next_ns: Option<i64>) -> std::io::Result<Option<SegmentRecord>> {
    if self.open.is_none() {
      return Ok(None);
    }
    self.flush_fragment(next_ns)?;
    let open = self.open.take().expect("segment is open");
    open.file.sync_all()?;
    drop(open.file);
    let path = segment_path(&self.dir, open.index, false);
    std::fs::rename(&open.path, &path)?;
    let duration_ns = ticks_to_ns(open.fmp4.decode_time());
    self.closed_duration_ns += duration_ns;
    let record = SegmentRecord {
      segment: open.index,
      path,
      byte_length: open.bytes,
      sha256: open.hasher.finalize().into(),
      base_time_ns: open.base_ns,
      first_sequence: open.first_sequence,
      last_sequence: open.last_sequence,
      frames: open.frames,
      duration_ns,
      artifact_uri: None,
    };
    self.journal(&JournalEntry::Segment(record.clone()))?;
    Ok(Some(record))
  }
}

/// The segment index of a `seg-<n>.partial.mp4` path.
fn partial_index(path: &Path) -> Option<u32> {
  path.file_name()?.to_str()?.strip_prefix("seg-")?.strip_suffix(".partial.mp4")?.parse().ok()
}

/// Truncates every interrupted segment under `root` to its last journaled
/// fragment and renames it `seg-<n>.recovered.mp4`. Returns the recovered
/// files. Blocking file IO.
///
/// A directory without a `.partial.mp4` costs one listing: its lock and
/// journal are left alone.
/// TODO(stream-recording-budget): finished recording directories are never
/// removed, so the sweep still lists each one at every Runner start; removing
/// them needs the retention policy.
///
/// TODO(stream-recording-recovered-artifacts): a recovered segment should
/// become an artifact with `recording.recovered = true` and an
/// `interrupted` event. At Runner start no Run context exists for the
/// interrupted recording, so recovered files stay on the Runner host until
/// the Runner can attach them to the recording's Run.
pub(super) fn recover(root: &Path) -> Vec<PathBuf> {
  let Ok(recordings) = std::fs::read_dir(root.join("recordings")) else {
    return Vec::new();
  };
  let mut recovered = Vec::new();
  for dir in recordings.filter_map(Result::ok).map(|entry| entry.path()) {
    // A writer that finishes after this listing leaves nothing to recover; a
    // live one holds the lock either way.
    let interrupted = std::fs::read_dir(&dir)
      .map(|entries| entries.filter_map(Result::ok).any(|entry| partial_index(&entry.path()).is_some()))
      .unwrap_or(false);
    if !interrupted {
      continue;
    }
    // Acquire before reading the journal or touching any segment. Another
    // Runner may still be writing here, or recovering the same directory.
    let _lock = match lock_recording(&dir) {
      Ok(lock) => lock,
      Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => continue,
      Err(error) => {
        tracing::warn!(path = %dir.display(), %error, "recording could not be locked for recovery");
        continue;
      }
    };
    let Ok(journal) = File::open(dir.join("recording.jsonl")) else {
      continue;
    };
    let mut complete: HashMap<u32, u64> = HashMap::new();
    let mut closed = Vec::new();
    for line in std::io::BufReader::new(journal).lines().map_while(Result::ok) {
      match serde_json::from_str::<JournalEntry>(&line) {
        Ok(JournalEntry::Fragment {
          segment,
          end_offset,
          ..
        }) => {
          complete.insert(segment, end_offset);
        }
        Ok(JournalEntry::Segment(record)) => closed.push(record.segment),
        Ok(JournalEntry::Recovered { segment, .. }) => closed.push(segment),
        // A torn last line is the crash itself.
        Err(_) => {}
      }
    }
    let Ok(entries) = std::fs::read_dir(&dir) else {
      continue;
    };
    for partial in entries.filter_map(Result::ok).map(|entry| entry.path()) {
      let Some(index) = partial_index(&partial) else {
        continue;
      };
      if closed.contains(&index) {
        continue;
      }
      let Some(&end_offset) = complete.get(&index) else {
        // No complete fragment: nothing playable survived.
        let _ = std::fs::remove_file(&partial);
        continue;
      };
      let target = dir.join(format!("seg-{index}.recovered.mp4"));
      let result = OpenOptions::new()
        .write(true)
        .open(&partial)
        .and_then(|file| file.set_len(end_offset))
        .and_then(|()| std::fs::rename(&partial, &target));
      match result {
        Ok(()) => {
          let entry = JournalEntry::Recovered {
            segment: index,
            path: target.clone(),
            byte_length: end_offset,
          };
          if let Ok(mut journal) = OpenOptions::new().append(true).open(dir.join("recording.jsonl"))
            && let Ok(mut line) = serde_json::to_vec(&entry)
          {
            line.push(b'\n');
            let _ = journal.write_all(&line);
          }
          recovered.push(target);
        }
        Err(error) => tracing::warn!(path = %partial.display(), %error, "interrupted recording segment could not be recovered"),
      }
    }
  }
  recovered
}

/// What `GetStreamRecording` and `StopStreamRecording` report.
#[derive(Clone, Debug, Default)]
struct Progress {
  running: bool,
  segments: Vec<SegmentRecord>,
  frames: u64,
  dropped: u64,
  /// Final encoder counter, frozen when the writer releases its subscription.
  encoder_dropped: u64,
  bytes: u64,
  duration_ns: i64,
  error: Option<String>,
  /// Order in which recordings finished, for retention.
  finished: Option<u64>,
}

/// The explicit stream lease a recording lives under, so the recording ends
/// when its client goes away instead of writing until the disk is full.
pub(super) struct RecordingLease {
  pub id: String,
  /// Cancelled when the lease is closed or expires.
  pub ended: CancellationToken,
  /// The Runner opened the lease for a recording started on a target; the
  /// recording closes it when it stops.
  pub owned: bool,
}

struct Active {
  stream_id: String,
  /// The explicit lease `GetStreamRecording` renews.
  lease_id: String,
  progress: Arc<Mutex<Progress>>,
  stop: CancellationToken,
  writer: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
  /// Weak, so a finished recording does not keep the encoder (and its tap)
  /// alive after its subscription is released.
  encoder: Weak<Encoder>,
}

fn lock_progress(progress: &Mutex<Progress>) -> MutexGuard<'_, Progress> {
  progress.lock().expect("recording progress poisoned")
}

#[derive(Default)]
struct Registry {
  recordings: HashMap<String, Arc<Active>>,
  next_finished: u64,
  closed: bool,
}

/// The stream recordings of one Runner.
#[derive(Clone)]
pub(super) struct Recordings {
  root: PathBuf,
  registry: Arc<Mutex<Registry>>,
  leases: ExplicitLeases,
}

struct RecordingSpan<'a> {
  recording_id: &'a str,
  stream_id: &'a str,
}

impl auv_tracing::SpanSpec for RecordingSpan<'_> {
  const NAME: &'static str = "auv.stream_recording";

  fn attributes(&self) -> auv_tracing::Attributes {
    auv_tracing::Attributes::from_iter([
      ("stream_recording.id".to_string(), auv_tracing::AttributeValue::string(self.recording_id)),
      ("stream.id".to_string(), auv_tracing::AttributeValue::string(self.stream_id)),
    ])
  }
}

impl Recordings {
  /// Must be called inside the Runner's Tokio runtime: the recovery sweep
  /// over `root` runs on the blocking pool, so it does not delay serving.
  /// It skips directories a live writer holds, so new recordings can start
  /// while it runs.
  ///
  /// A recording lives under one of `leases`; see [`RecordingLease`].
  pub(super) fn new(root: PathBuf, leases: ExplicitLeases) -> Self {
    let sweep_root = root.clone();
    tokio::task::spawn_blocking(move || {
      for path in recover(&sweep_root) {
        tracing::warn!(path = %path.display(), "recovered an interrupted stream recording segment");
      }
    });
    Self {
      root,
      registry: Arc::default(),
      leases,
    }
  }

  fn lock(&self) -> MutexGuard<'_, Registry> {
    self.registry.lock().expect("stream recordings mutex poisoned")
  }

  /// Starts recording what `subscription` delivers until it is stopped or
  /// `recording_lease` ends. Call inside the RPC's tracing scope: the
  /// recording span opens under it.
  ///
  /// TODO(stream-recording-budget): a recording has no maximum duration or
  /// byte size, and the Runner has no disk budget or retention policy for
  /// recording directories (untraced segments stay on the Runner host). The
  /// lease bounds a recording whose client went away; a budget or retention
  /// for live clients needs an owner decision on limits and on what to
  /// delete.
  pub(super) async fn start(
    &self,
    lease: Lease,
    recording_lease: RecordingLease,
    subscription: Subscription,
    segment_duration: Duration,
  ) -> Result<proto::StartStreamRecordingResponse, Status> {
    if self.lock().closed {
      return Err(Status::unavailable("the Runner is shutting down"));
    }
    let recording_id = uuid::Uuid::now_v7().to_string();
    let stream_id = lease.stream().id().to_string();
    let dir = self.root.join("recordings").join(&recording_id);
    let writer = tokio::task::spawn_blocking(move || SegmentWriter::create(dir, segment_duration))
      .await
      .map_err(|error| Status::internal(format!("recording directory task failed: {error}")))?
      .map_err(|error| Status::internal(format!("recording directory could not be created: {error}")))?;
    let span = auv_tracing::start_span(RecordingSpan {
      recording_id: &recording_id,
      stream_id: &stream_id,
    });
    let progress = Arc::new(Mutex::new(Progress {
      running: true,
      ..Progress::default()
    }));
    let stop = CancellationToken::new();
    let encoder = Arc::downgrade(subscription.encoder());
    let task = WriterTask {
      recording_id: recording_id.clone(),
      writer: Some(writer),
      subscription,
      lease,
      lease_ended: recording_lease.ended,
      owned_lease: recording_lease.owned.then(|| recording_lease.id.clone()),
      leases: self.leases.clone(),
      stop: stop.clone(),
      progress: Arc::clone(&progress),
      registry: Arc::clone(&self.registry),
    };
    let handle = tokio::spawn(task.run(span));
    let active = Arc::new(Active {
      stream_id: stream_id.clone(),
      lease_id: recording_lease.id,
      progress,
      stop,
      writer: tokio::sync::Mutex::new(Some(handle)),
      encoder,
    });
    self.lock().recordings.insert(recording_id.clone(), active);
    tracing::info!(stream_recording = %recording_id, stream = %stream_id, "stream recording started");
    Ok(proto::StartStreamRecordingResponse {
      recording: Some(proto::StreamRecordingRef {
        stream_recording_id: recording_id,
      }),
      stream: Some(proto::CaptureStreamRef { stream_id }),
    })
  }

  fn find(&self, recording_id: &str) -> Result<Arc<Active>, Status> {
    self
      .lock()
      .recordings
      .get(recording_id)
      .cloned()
      .ok_or_else(|| Status::not_found(format!("stream recording {recording_id} was not found")))
  }

  /// Reports the recording and renews the lease it lives under: a client
  /// polling its recording is still there.
  pub(super) fn get(&self, recording_id: &str) -> Result<proto::StreamRecording, Status> {
    let active = self.find(recording_id)?;
    self.leases.renew(&active.lease_id);
    Ok(snapshot(recording_id, &active))
  }

  /// Stops the recording, waits (bounded) for its last segment and reports
  /// it.
  pub(super) async fn stop(&self, recording_id: &str) -> Result<proto::StreamRecording, Status> {
    let active = self.find(recording_id)?;
    stop_active(&active, STOP_DEADLINE).await?;
    tracing::info!(stream_recording = %recording_id, "stream recording stopped");
    Ok(snapshot(recording_id, &active))
  }

  /// Stops every recording in parallel and refuses new ones; for Runner
  /// shutdown.
  pub(super) async fn shutdown(&self) {
    let active = {
      let mut registry = self.lock();
      registry.closed = true;
      registry.recordings.values().cloned().collect::<Vec<_>>()
    };
    let stops = active.iter().map(|active| stop_active(active, STOP_DEADLINE));
    for result in futures_util::future::join_all(stops).await {
      if let Err(status) = result {
        tracing::warn!(error = %status.message(), "stream recording did not stop cleanly at shutdown");
      }
    }
  }
}

async fn stop_active(active: &Active, deadline: Duration) -> Result<(), Status> {
  active.stop.cancel();
  let mut writer = active.writer.lock().await;
  let Some(handle) = writer.as_mut() else {
    return Ok(());
  };
  match tokio::time::timeout(deadline, handle).await {
    Ok(joined) => {
      *writer = None;
      joined.map_err(|error| Status::internal(format!("the stream recording writer failed: {error}")))
    }
    Err(_) => Err(Status::deadline_exceeded(format!(
      "the stream recording did not finish its last segment within {} s; it finishes in the background",
      deadline.as_secs()
    ))),
  }
}

/// Removes the oldest finished recordings beyond [`MAX_FINISHED`].
fn evict_finished(registry: &mut Registry) {
  let mut finished = registry
    .recordings
    .iter()
    .filter_map(|(id, active)| lock_progress(&active.progress).finished.map(|order| (order, id.clone())))
    .collect::<Vec<_>>();
  if finished.len() <= MAX_FINISHED {
    return;
  }
  finished.sort_unstable();
  for (_, id) in finished.into_iter().rev().skip(MAX_FINISHED) {
    registry.recordings.remove(&id);
  }
}

/// The writer of one recording: reads the encoder subscription, writes on the
/// blocking pool, and emits closed segments as artifacts.
struct WriterTask {
  recording_id: String,
  /// Taken while a blocking write runs.
  writer: Option<SegmentWriter>,
  subscription: Subscription,
  lease: Lease,
  /// Cancelled when the explicit lease the recording lives under ends.
  lease_ended: CancellationToken,
  /// The Runner-owned lease to close once the recording stopped.
  owned_lease: Option<String>,
  leases: ExplicitLeases,
  stop: CancellationToken,
  progress: Arc<Mutex<Progress>>,
  registry: Arc<Mutex<Registry>>,
}

/// What one blocking write produced.
struct Written {
  closed: Vec<SegmentRecord>,
  error: Option<String>,
}

impl WriterTask {
  async fn run(mut self, span: auv_tracing::Span) {
    let context = span.context();
    let mut slot = self.lease.stream().subscribe();
    let mut pending = false;
    loop {
      let mut items = Vec::new();
      let mut stopping = false;
      tokio::select! {
        // A lost stream wins over a concurrent stop, so the error is kept.
        biased;
        changed = slot.changed() => {
          let lost = changed.is_err() || matches!(slot.borrow_and_update().state, SlotState::Lost(_));
          if !lost {
            continue;
          }
          // Write what the encoder delivered before the loss, then close.
          self.fail("the capture stream was lost".to_string());
          stopping = true;
        }
        () = self.stop.cancelled() => stopping = true,
        () = self.lease_ended.cancelled() => {
          self.fail("the recording's stream lease ended: it was closed or not renewed within its idle timeout".to_string());
          stopping = true;
        }
        item = self.subscription.items.recv() => match item {
          None => break,
          Some(item) => items.push(item),
        },
        () = tokio::time::sleep(FRAGMENT), if pending => {
          let written = self.write(|writer| writer.flush_idle().map(|()| Vec::new())).await;
          pending = false;
          if !self.finish_write(&context, written).await {
            break;
          }
          continue;
        }
      }
      // A stop (or a lost stream) still writes every chunk the encoder
      // already delivered, so the recording ends at the newest encoded frame.
      while (stopping || items.len() < WRITE_BATCH)
        && let Ok(item) = self.subscription.items.try_recv()
      {
        items.push(item);
      }
      let failed = items.iter().find_map(|item| match item {
        VideoItem::Failed(status) => Some(status.message().to_string()),
        _ => None,
      });
      let written = self.write(move |writer| push_all(writer, items)).await;
      pending = self.writer.as_ref().is_some_and(SegmentWriter::has_pending);
      if !self.finish_write(&context, written).await {
        break;
      }
      if let Some(message) = failed {
        self.fail(message);
        break;
      }
      if stopping {
        break;
      }
    }
    // Stop closes the open segment at the newest frame, not the next key
    // frame.
    let written = self.write(|writer| writer.close(None).map(|closed| closed.into_iter().collect())).await;
    let _ = self.finish_write(&context, written).await;
    // The recording's own lease still holds the stream until `self` drops.
    if let Some(id) = self.owned_lease.take() {
      self.leases.remove(&id);
    }
    let encoder_dropped = self.subscription.encoder().dropped_frames();
    {
      let mut progress = lock_progress(&self.progress);
      progress.running = false;
      progress.encoder_dropped = encoder_dropped;
      progress.bytes = progress.segments.iter().map(|segment| segment.byte_length).sum();
    }
    // Ending the span after the last artifact keeps every segment inside it.
    drop(span);
    super::recording::flush().await;
    {
      let mut registry = self.registry.lock().expect("stream recordings mutex poisoned");
      let order = registry.next_finished;
      registry.next_finished += 1;
      lock_progress(&self.progress).finished = Some(order);
      evict_finished(&mut registry);
    }
    // Publish the final counter before releasing the last encoder reference,
    // so a concurrent GetStreamRecording never sees a running record without
    // a counter. The lease drops with `self`.
    drop(self.subscription);
  }

  /// Runs `operation` on the writer on the blocking pool.
  async fn write(&mut self, operation: impl FnOnce(&mut SegmentWriter) -> std::io::Result<Vec<SegmentRecord>> + Send + 'static) -> Written {
    let Some(mut writer) = self.writer.take() else {
      return Written {
        closed: Vec::new(),
        error: None,
      };
    };
    let joined = tokio::task::spawn_blocking(move || {
      let result = operation(&mut writer);
      (writer, result)
    })
    .await;
    match joined {
      Ok((writer, result)) => {
        let written = match result {
          Ok(closed) => Written {
            closed,
            error: None,
          },
          Err(error) => Written {
            closed: Vec::new(),
            error: Some(format!("recording write failed: {error}")),
          },
        };
        let mut progress = lock_progress(&self.progress);
        progress.frames = writer.frames;
        progress.dropped = writer.dropped;
        progress.duration_ns = writer.duration_ns();
        progress.bytes = progress.segments.iter().map(|segment| segment.byte_length).sum::<u64>() + writer.open_bytes();
        drop(progress);
        // A failed writer is dropped: its partial segment stays for the
        // recovery sweep.
        if written.error.is_none() {
          self.writer = Some(writer);
        }
        written
      }
      Err(error) => Written {
        closed: Vec::new(),
        error: Some(format!("the recording write task failed: {error}")),
      },
    }
  }

  /// Emits the closed segments; returns whether the writer is still usable.
  async fn finish_write(&self, context: &auv_tracing::Context, written: Written) -> bool {
    for record in written.closed {
      emit_segment(context, &self.recording_id, record, &self.progress).await;
    }
    match written.error {
      None => true,
      Some(error) => {
        self.fail(error);
        false
      }
    }
  }

  fn fail(&self, error: String) {
    tracing::warn!(stream_recording = %self.recording_id, %error, "stream recording failed");
    lock_progress(&self.progress).error.get_or_insert(error);
  }
}

fn push_all(writer: &mut SegmentWriter, items: Vec<VideoItem>) -> std::io::Result<Vec<SegmentRecord>> {
  let mut closed = Vec::new();
  for item in items {
    closed.extend(writer.push(item)?);
  }
  Ok(closed)
}

/// Turns a closed segment into a trace artifact under the recording span and
/// drops the local copy once the store holds it. Without a traced Run the
/// file stays on the Runner host.
async fn emit_segment(context: &auv_tracing::Context, recording_id: &str, mut record: SegmentRecord, progress: &Mutex<Progress>) {
  if context.can_publish_artifacts() {
    match segment_artifact(context, recording_id, &record).await {
      Ok(Some(uri)) => {
        record.artifact_uri = Some(uri);
        if let Err(error) = tokio::fs::remove_file(&record.path).await {
          tracing::warn!(path = %record.path.display(), %error, "recorded segment file was not removed after its artifact was stored");
        }
      }
      Ok(None) => {}
      Err(error) => {
        tracing::warn!(stream_recording = recording_id, segment = record.segment, %error, "recording segment artifact was not stored")
      }
    }
    super::recording::flush().await;
  }
  tracing::info!(stream_recording = recording_id, segment = record.segment, bytes = record.byte_length, frames = record.frames, artifact = ?record.artifact_uri, "recording segment closed");
  lock_progress(progress).segments.push(record);
}

async fn segment_artifact(context: &auv_tracing::Context, recording_id: &str, record: &SegmentRecord) -> Result<Option<String>, String> {
  use auv_tracing::AttributeValue;
  let integer = |value: u64| AttributeValue::integer(i64::try_from(value).unwrap_or(i64::MAX));
  let attributes = auv_tracing::Attributes::from_iter([
    ("stream_recording.id".to_string(), AttributeValue::string(recording_id)),
    ("segment.index".to_string(), integer(u64::from(record.segment))),
    ("segment.base_mono_ns".to_string(), AttributeValue::integer(record.base_time_ns)),
    ("segment.first_sequence".to_string(), integer(record.first_sequence)),
    ("segment.last_sequence".to_string(), integer(record.last_sequence)),
    ("segment.frames".to_string(), integer(record.frames)),
    ("segment.duration_ns".to_string(), AttributeValue::integer(record.duration_ns)),
    ("segment.timescale".to_string(), integer(u64::from(fmp4::TIMESCALE))),
  ]);
  let options = auv_tracing::EmitBytesOptions::new()
    .with_purpose(SEGMENT_PURPOSE)
    .with_content_type("video/mp4")
    .with_file_extension("mp4")
    .with_attributes(attributes);
  let byte_length = auv_tracing::ByteLength::new(record.byte_length).map_err(|error| error.to_string())?;
  let file = File::open(&record.path).map_err(|error| format!("{}: {error}", record.path.display()))?;
  // NOTICE(recording-artifact-body): the tracing pipeline reads artifact
  // bodies on its own thread, outside any Tokio runtime, so a `tokio::fs`
  // body panics there ("no reactor running"). A blocking std file read on
  // that dedicated thread is what it expects.
  let body = futures_util::io::AllowStdIo::new(file);
  let artifact = auv_tracing::NewArtifact::new(options, byte_length, auv_tracing::Sha256Digest::new(record.sha256), body);
  let emission = context.in_scope(|| auv_tracing::emit_artifact(artifact));
  emission.await.map(|metadata| metadata.map(|metadata| metadata.uri().to_string())).map_err(|error| error.to_string())
}

fn snapshot(recording_id: &str, active: &Active) -> proto::StreamRecording {
  let progress = lock_progress(&active.progress);
  let encoder_dropped = if progress.running {
    active.encoder.upgrade().map_or(0, |encoder| encoder.dropped_frames())
  } else {
    progress.encoder_dropped
  };
  proto::StreamRecording {
    stream_recording_id: recording_id.to_string(),
    stream: Some(proto::CaptureStreamRef {
      stream_id: active.stream_id.clone(),
    }),
    running: progress.running,
    segments: progress
      .segments
      .iter()
      .map(|segment| proto::StreamRecordingSegment {
        index: segment.segment,
        location: Some(match &segment.artifact_uri {
          Some(uri) => proto::stream_recording_segment::Location::ArtifactUri(uri.clone()),
          None => proto::stream_recording_segment::Location::RunnerPath(segment.path.display().to_string()),
        }),
        byte_length: segment.byte_length,
        base_time_ns: segment.base_time_ns,
        first_sequence: segment.first_sequence,
        last_sequence: segment.last_sequence,
        frames: segment.frames,
        duration: Some(duration_proto(segment.duration_ns)),
      })
      .collect(),
    frames: progress.frames,
    dropped_frames: progress.dropped + encoder_dropped,
    byte_length: progress.bytes,
    duration: Some(duration_proto(progress.duration_ns)),
    error: progress.error.clone().unwrap_or_default(),
  }
}

fn duration_proto(ns: i64) -> prost_types::Duration {
  prost_types::Duration {
    seconds: ns.div_euclid(1_000_000_000),
    nanos: ns.rem_euclid(1_000_000_000) as i32,
  }
}

#[cfg(test)]
#[path = "stream_recording_test.rs"]
mod tests;
