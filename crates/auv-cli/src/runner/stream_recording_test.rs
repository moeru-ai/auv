use std::pin::Pin;

use auv_api_proto::auv::api::driver::v1::capture_stream_service_server::CaptureStreamService as _;
use auv_driver::{FrameTime, PixelSize, SourceTimeKind, StreamInterruption};
use futures_core::Stream;
use tokio_stream::StreamExt as _;
use tonic::{Code, Request};

use super::super::capture_store::{CaptureStore, CaptureStoreOptions};
use super::super::capture_stream::{StreamAnswer, StreamDriver, StreamOptions};
use super::super::capture_stream_fake::{FAKE_SPS, FakeDriver};
use super::super::capture_stream_service::Service;
use super::*;
use proto::stream_recording_segment::Location;

const SPS: [u8; 4] = FAKE_SPS;
const PPS: [u8; 2] = [0x68, 0xee];
const FRAME_NS: i64 = 40_000_000;
const WINDOW_ID: &str = "4242";

/// Removed when the test ends, also when it fails.
fn scratch() -> tempfile::TempDir {
  tempfile::Builder::new().prefix("auv-stream-recording-test-").tempdir().unwrap()
}

fn format() -> Arc<VideoFormat> {
  Arc::new(VideoFormat {
    codec_string: "avc1.64002a".to_string(),
    size: PixelSize::new(8, 4),
    encoder: "fake.h264".to_string(),
    hardware: true,
    encoder_fallback_reason: None,
    target_bitrate_kbps: 8000,
    sps: SPS.to_vec(),
    pps: PPS.to_vec(),
  })
}

/// Chunk `sequence` at `sequence * 40 ms`; a key frame every 10 frames.
fn chunk(sequence: u64) -> VideoItem {
  let key = (sequence - 1).is_multiple_of(10);
  let mut data = Vec::new();
  if key {
    data.extend_from_slice(&[&[0, 0, 0, 1][..], &SPS, &[0, 0, 0, 1], &PPS].concat());
  }
  data.extend_from_slice(&[0, 0, 0, 1, if key { 0x65 } else { 0x41 }, sequence as u8]);
  VideoItem::Chunk(Arc::new(EncodedChunk {
    key,
    data,
    time: FrameTime {
      source_time_ns: Some(sequence as i64 * FRAME_NS),
      source_kind: SourceTimeKind::Composite,
      arrival_time_ns: sequence as i64 * FRAME_NS + 1_000_000,
      source_sequence: sequence,
    },
    encoded_time_ns: sequence as i64 * FRAME_NS + 5_000_000,
  }))
}

fn journal(dir: &Path) -> Vec<JournalEntry> {
  std::fs::read_to_string(dir.join("recording.jsonl")).unwrap().lines().map(|line| serde_json::from_str(line).unwrap()).collect()
}

fn fragments(dir: &Path) -> usize {
  journal(dir).iter().filter(|entry| matches!(entry, JournalEntry::Fragment { .. })).count()
}

#[test]
fn segments_close_at_the_first_key_frame_after_the_duration() {
  let scratch = scratch();
  let dir = scratch.path().to_path_buf();
  let mut writer = SegmentWriter::create(dir.clone(), Duration::from_secs(1)).unwrap();
  writer.push(VideoItem::Format(format())).unwrap();
  let mut closed = Vec::new();
  for sequence in 1..=45 {
    closed.extend(writer.push(chunk(sequence)).unwrap());
  }
  closed.extend(writer.close(None).unwrap());

  // Key frames every 0.4 s: the 1 s boundary is crossed at frame 31 (1.2 s).
  assert_eq!(closed.iter().map(|segment| (segment.first_sequence, segment.last_sequence)).collect::<Vec<_>>(), [(1, 30), (31, 45)]);
  assert_eq!(closed[0].duration_ns, 30 * FRAME_NS);
  assert_eq!(closed[0].base_time_ns, FRAME_NS);
  // The last segment's final frame repeats the previous frame duration.
  assert_eq!(closed[1].duration_ns, 15 * FRAME_NS);
  for segment in &closed {
    let bytes = std::fs::read(&segment.path).unwrap();
    assert_eq!(bytes.len() as u64, segment.byte_length);
    let digest: [u8; 32] = Sha256::digest(&bytes).into();
    assert_eq!(digest, segment.sha256);
    assert_eq!(&bytes[4..8], b"ftyp");
    assert!(!segment.path.to_str().unwrap().contains(".partial."));
  }
  let entries = journal(&dir);
  let first_segment_fragments = entries.iter().filter(|entry| matches!(entry, JournalEntry::Fragment { segment: 0, .. })).count();
  // 30 frames at 40 ms in ~1 s fragments.
  assert_eq!(first_segment_fragments, 2);
  assert!(entries.contains(&JournalEntry::Segment(closed[0].clone())));
  assert_eq!(writer.frames, 45);
}

#[test]
fn a_segment_never_starts_without_a_key_frame() {
  let scratch = scratch();
  let mut writer = SegmentWriter::create(scratch.path().to_path_buf(), DEFAULT_SEGMENT).unwrap();
  writer.push(VideoItem::Format(format())).unwrap();
  for sequence in 2..=12 {
    writer.push(chunk(sequence)).unwrap();
  }
  let segment = writer.close(None).unwrap().unwrap();

  assert_eq!(segment.first_sequence, 11);
  assert_eq!(writer.dropped, 9);
}

// ROOT CAUSE:
//
// If a window's content stopped changing, the chunks after the last
// fragment waited for a next chunk that never came: nothing reached the
// journal, so a crash lost them.
//
// The writer task now flushes pending chunks after a fragment interval
// without new chunks.
#[test]
fn an_idle_flush_journals_the_pending_chunks_of_a_static_stream() {
  let scratch = scratch();
  let dir = scratch.path().to_path_buf();
  let mut writer = SegmentWriter::create(dir.clone(), DEFAULT_SEGMENT).unwrap();
  writer.push(VideoItem::Format(format())).unwrap();
  for sequence in 1..=3 {
    writer.push(chunk(sequence)).unwrap();
  }
  assert!(writer.has_pending());
  assert_eq!(fragments(&dir), 0);

  writer.flush_idle().unwrap();

  assert!(!writer.has_pending());
  assert_eq!(fragments(&dir), 1);
  // Later chunks continue the segment after the flushed fragment.
  writer.push(chunk(4)).unwrap();
  let segment = writer.close(None).unwrap().unwrap();
  assert_eq!((segment.first_sequence, segment.last_sequence, segment.frames), (1, 4, 4));
  assert_eq!(fragments(&dir), 2);
}

#[test]
fn a_segment_with_unmuxable_parameter_sets_fails_the_write() {
  let scratch = scratch();
  let mut writer = SegmentWriter::create(scratch.path().to_path_buf(), DEFAULT_SEGMENT).unwrap();
  let mut broken = (*format()).clone();
  broken.sps = vec![0x67];
  writer.push(VideoItem::Format(Arc::new(broken))).unwrap();

  let error = writer.push(chunk(1)).unwrap_err();

  assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
}

// ROOT CAUSE (crash recovery):
//
// If the Runner dies mid-segment, the `.partial.mp4` ends in a torn fragment.
// The sweep truncates it to the last fragment the journal saw complete, so
// the recovered file plays to that point.
#[test]
fn recovery_truncates_an_interrupted_segment_to_its_last_journaled_fragment() {
  let scratch = scratch();
  let root = scratch.path();
  let dir = root.join("recordings").join("rec-1");
  let mut writer = SegmentWriter::create(dir.clone(), DEFAULT_SEGMENT).unwrap();
  writer.push(VideoItem::Format(format())).unwrap();
  for sequence in 1..=60 {
    writer.push(chunk(sequence)).unwrap();
  }
  let complete = journal(&dir)
    .iter()
    .rev()
    .find_map(|entry| match entry {
      JournalEntry::Fragment { end_offset, .. } => Some(*end_offset),
      _ => None,
    })
    .expect("at least one fragment was journaled");
  // The crash: a torn write after the last fragment, and no close.
  drop(writer);
  let partial = dir.join("seg-0.partial.mp4");
  std::fs::OpenOptions::new().append(true).open(&partial).unwrap().write_all(&[0xde, 0xad, 0xbe]).unwrap();

  let recovered = recover(root);

  assert_eq!(recovered, vec![dir.join("seg-0.recovered.mp4")]);
  assert!(!partial.exists());
  assert_eq!(std::fs::metadata(&recovered[0]).unwrap().len(), complete);
  assert!(journal(&dir).contains(&JournalEntry::Recovered {
    segment: 0,
    path: recovered[0].clone(),
    byte_length: complete,
  }));
  assert!(recover(root).is_empty(), "a recovered segment is not recovered twice");
}

#[test]
fn recovery_leaves_closed_segments_alone() {
  let scratch = scratch();
  let root = scratch.path();
  let dir = root.join("recordings").join("rec-2");
  let mut writer = SegmentWriter::create(dir.clone(), DEFAULT_SEGMENT).unwrap();
  writer.push(VideoItem::Format(format())).unwrap();
  for sequence in 1..=30 {
    writer.push(chunk(sequence)).unwrap();
  }
  let closed = writer.close(None).unwrap().unwrap();

  assert!(recover(root).is_empty());
  assert!(closed.path.exists());
}

// ROOT CAUSE:
//
// If recovery swept another Runner's open partial before it had any
// journaled fragment, it deleted a file that the active writer still needed
// to rename.
//
// The writer holds `recording.lock`; recovery skips locked directories.
#[test]
fn recovery_preserves_an_active_recording_without_a_complete_fragment() {
  let scratch = scratch();
  let root = scratch.path();
  let dir = root.join("recordings").join("active");
  let mut writer = SegmentWriter::create(dir.clone(), DEFAULT_SEGMENT).unwrap();
  writer.push(VideoItem::Format(format())).unwrap();
  writer.push(chunk(1)).unwrap();
  let partial = segment_path(&dir, 0, true);
  let before = std::fs::read(&partial).unwrap();
  assert!(recover(root).is_empty());
  assert_eq!(std::fs::read(&partial).unwrap(), before);
  assert!(writer.close(None).unwrap().unwrap().path.exists());
}

// ROOT CAUSE:
//
// Recovery also truncated and renamed active partials with journaled
// fragments. The writer's OS lock must protect both recovery branches until
// it is dropped.
#[test]
fn recovery_skips_active_fragments_then_recovers_after_writer_drop() {
  let scratch = scratch();
  let root = scratch.path();
  let dir = root.join("recordings").join("active-fragments");
  let mut writer = SegmentWriter::create(dir.clone(), DEFAULT_SEGMENT).unwrap();
  writer.push(VideoItem::Format(format())).unwrap();
  for sequence in 1..=60 {
    writer.push(chunk(sequence)).unwrap();
  }
  let partial = segment_path(&dir, 0, true);
  let before = std::fs::read(&partial).unwrap();
  assert!(recover(root).is_empty());
  assert_eq!(std::fs::read(&partial).unwrap(), before);
  drop(writer);
  assert_eq!(recover(root), vec![dir.join("seg-0.recovered.mp4")]);
}

// ---- through CaptureStreamService ----

type VideoEvents = Pin<Box<dyn Stream<Item = Result<proto::SubscribeVideoResponse, Status>> + Send>>;

fn service_recording_into(driver: &Arc<FakeDriver>, root: &Path) -> Service {
  Service::new(
    Arc::clone(driver) as Arc<dyn StreamDriver>,
    StreamOptions::default(),
    CaptureStore::new(CaptureStoreOptions::default()),
    root.to_path_buf(),
  )
}

fn window_target() -> proto::StreamSelector {
  proto::StreamSelector {
    selector: Some(proto::stream_selector::Selector::Target(proto::CaptureTarget {
      target: Some(proto::capture_target::Target::Window(proto::WindowRef {
        window_id: WINDOW_ID.to_string(),
      })),
    })),
  }
}

async fn start(service: &Service, segment_duration: Option<Duration>) -> proto::StartStreamRecordingResponse {
  service
    .start_stream_recording(Request::new(proto::StartStreamRecordingRequest {
      stream: Some(window_target()),
      segment_duration: segment_duration.map(|duration| duration.try_into().unwrap()),
      ..Default::default()
    }))
    .await
    .unwrap()
    .into_inner()
}

fn id(started: &proto::StartStreamRecordingResponse) -> &str {
  &started.recording.as_ref().expect("a started recording is named").stream_recording_id
}

fn recording_ref(id: &str) -> Option<proto::StreamRecordingRef> {
  Some(proto::StreamRecordingRef {
    stream_recording_id: id.to_string(),
  })
}

async fn stop(service: &Service, id: &str) -> Result<proto::StreamRecording, Status> {
  service
    .stop_stream_recording(Request::new(proto::StopStreamRecordingRequest {
      recording: recording_ref(id),
    }))
    .await
    .map(|response| response.into_inner().recording.unwrap())
}

async fn get(service: &Service, id: &str) -> Result<proto::StreamRecording, Status> {
  service
    .get_stream_recording(Request::new(proto::GetStreamRecordingRequest {
      recording: recording_ref(id),
    }))
    .await
    .map(|response| response.into_inner().recording.unwrap())
}

/// A viewer on the recording's encoder (same profile), so tests can wait
/// until a frame was encoded and published to every subscriber.
async fn probe(service: &Service) -> VideoEvents {
  service
    .subscribe_video(Request::new(proto::SubscribeVideoRequest {
      stream: Some(window_target()),
      ..Default::default()
    }))
    .await
    .unwrap()
    .into_inner()
}

async fn next_chunk(events: &mut VideoEvents) -> proto::VideoChunk {
  loop {
    let event = tokio::time::timeout(Duration::from_secs(5), events.next()).await.expect("a video event").expect("stream open").unwrap();
    if let Some(proto::subscribe_video_response::Event::Chunk(chunk)) = event.event {
      return chunk;
    }
  }
}

/// Delivers frame `sequence` at `start + sequence * 40 ms` and waits until the
/// probe received its chunk.
async fn deliver_encoded(driver: &FakeDriver, probe: &mut VideoEvents, start_ns: i64, sequence: u64) {
  driver.sink().frame(super::super::capture_stream_fake::frame(sequence, start_ns + sequence as i64 * FRAME_NS));
  assert_eq!(next_chunk(probe).await.time.unwrap().source_sequence, sequence);
}

#[tokio::test]
async fn a_recording_writes_key_frame_aligned_segments_while_captures_use_the_same_stream() {
  let driver = Arc::new(FakeDriver::default());
  let root = scratch();
  let service = service_recording_into(&driver, root.path());
  let started = start(&service, Some(Duration::from_secs(1))).await;
  let mut probe = probe(&service).await;
  // 2.5 s of frame time at 25 fps; the fake encoder makes a key frame every
  // 10 frames (0.4 s), so segments close at 1.2 s and 2.4 s.
  let start_ns = auv_driver::host_monotonic_ns() - 64 * FRAME_NS;
  for sequence in 1..=63 {
    deliver_encoded(&driver, &mut probe, start_ns, sequence).await;
  }

  let StreamAnswer::Frame(capture) = service
    .capture_window(&driver.resolve_window(WINDOW_ID).unwrap(), auv_driver::CaptureResolution::Native, Some(Duration::from_secs(10)))
    .await
  else {
    panic!("a stream frame");
  };
  assert_eq!(capture.source, proto::CaptureSource::Stream as i32, "captures come from the recorded stream");
  assert_eq!(capture.stream.unwrap().stream_id, started.stream.clone().unwrap().stream_id);

  let recording = stop(&service, id(&started)).await.unwrap();

  assert!(!recording.running);
  assert!(recording.error.is_empty(), "{}", recording.error);
  assert_eq!(recording.frames, 63, "a stop writes every chunk already encoded");
  assert_eq!(recording.segments.iter().map(|segment| segment.frames).collect::<Vec<_>>(), [30, 30, 3]);
  assert_eq!(recording.segments.iter().map(|segment| segment.first_sequence).collect::<Vec<_>>(), [1, 31, 61]);
  assert_eq!(recording.byte_length, recording.segments.iter().map(|segment| segment.byte_length).sum::<u64>());
  for segment in &recording.segments {
    let Some(Location::RunnerPath(path)) = &segment.location else {
      panic!("an untraced recording keeps its files: {:?}", segment.location);
    };
    let bytes = std::fs::read(path).unwrap();
    assert_eq!(bytes.len() as u64, segment.byte_length);
    assert_eq!(&bytes[4..8], b"ftyp");
    assert!(Path::new(path).starts_with(root.path()));
  }
  assert_eq!(recording.segments[0].duration.unwrap().seconds, 1);
  assert_eq!(get(&service, id(&started)).await.unwrap(), recording, "a stopped recording stays readable");
}

#[tokio::test]
async fn a_traced_recording_emits_each_segment_as_a_run_artifact() {
  let store = Arc::new(auv_tracing::MemoryTracingStore::new());
  let dispatch = auv_tracing::configure().tracing_store(Arc::clone(&store) as Arc<dyn auv_tracing::TracingStore>).build().unwrap();
  let run_id = auv_tracing::RunId::new();
  let context = auv_tracing::dispatcher::with_default(&dispatch, || auv_tracing::Context::root(run_id));
  let driver = Arc::new(FakeDriver::default());
  let root = scratch();
  let service = service_recording_into(&driver, root.path());
  let started = context.instrument(start(&service, None)).await;
  let mut probe = probe(&service).await;
  let start_ns = auv_driver::host_monotonic_ns() - 20 * FRAME_NS;
  for sequence in 1..=12 {
    deliver_encoded(&driver, &mut probe, start_ns, sequence).await;
  }

  let recording = stop(&service, id(&started)).await.unwrap();
  dispatch.flush().await.unwrap();

  assert_eq!(recording.segments.len(), 1);
  let segment = &recording.segments[0];
  let Some(Location::ArtifactUri(uri)) = &segment.location else {
    panic!("the artifact holds the segment: {:?}", segment.location);
  };
  assert!(uri.starts_with("auv://"), "{uri}");
  let artifacts = store
    .records()
    .into_iter()
    .filter_map(|record| match record {
      auv_tracing::TraceRecord::Artifact { metadata, .. } => Some(metadata),
      _ => None,
    })
    .collect::<Vec<_>>();
  assert_eq!(artifacts.len(), 1);
  let artifact = &artifacts[0];
  assert_eq!(&artifact.uri().to_string(), uri);
  assert_eq!(artifact.purpose().as_str(), SEGMENT_PURPOSE);
  assert_eq!(artifact.content_type().as_str(), "video/mp4");
  let body = store.artifact(artifact.uri()).unwrap();
  assert_eq!(body.len() as u64, segment.byte_length);
  assert_eq!(&body[4..8], b"ftyp");
  let local = std::fs::read_dir(root.path().join("recordings").join(id(&started)))
    .unwrap()
    .filter_map(Result::ok)
    .filter(|entry| entry.path().extension().is_some_and(|extension| extension == "mp4"))
    .count();
  assert_eq!(local, 0, "the local segment is removed once the artifact is stored");
}

#[tokio::test]
async fn stop_and_get_reject_an_unknown_recording() {
  let driver = Arc::new(FakeDriver::default());
  let root = scratch();
  let service = service_recording_into(&driver, root.path());
  assert_eq!(stop(&service, "missing").await.unwrap_err().code(), Code::NotFound);
  assert_eq!(get(&service, "missing").await.unwrap_err().code(), Code::NotFound);
}

#[tokio::test]
async fn start_rejects_a_segment_shorter_than_a_second() {
  let driver = Arc::new(FakeDriver::default());
  let root = scratch();
  let service = service_recording_into(&driver, root.path());
  let error = service
    .start_stream_recording(Request::new(proto::StartStreamRecordingRequest {
      stream: Some(window_target()),
      segment_duration: Some(Duration::from_millis(500).try_into().unwrap()),
      ..Default::default()
    }))
    .await
    .unwrap_err();
  assert_eq!(error.code(), Code::InvalidArgument);
}

// ROOT CAUSE:
//
// If a recording joined a stream whose content did not change, its encoder
// tap only saw future frames, so the recording stayed empty.
//
// The tap is seeded with the slot's newest frame.
#[tokio::test]
async fn a_recording_joining_a_static_stream_records_the_cached_frame() {
  let driver = Arc::new(FakeDriver::default());
  let root = scratch();
  let service = service_recording_into(&driver, root.path());
  let _frames = service
    .subscribe_frames(Request::new(proto::SubscribeFramesRequest {
      stream: Some(window_target()),
      ..Default::default()
    }))
    .await
    .unwrap();
  driver.deliver(9, Duration::ZERO);
  let mut probe = probe(&service).await;
  let started = start(&service, None).await;
  assert_eq!(next_chunk(&mut probe).await.time.unwrap().source_sequence, 9);

  let stopped = stop(&service, id(&started)).await.unwrap();

  assert_eq!(stopped.frames, 1);
  assert_eq!(stopped.segments[0].first_sequence, 9);
}

// ROOT CAUSE:
//
// If a stopped recording kept a strong encoder reference for its statistics,
// a stream kept live by another lease left the recording's tap and encoder
// running after the stop.
//
// The recording keeps the encoder weakly and freezes the final count when
// its writer releases the subscription.
#[tokio::test]
async fn a_stopped_recording_releases_its_encoder_while_capture_stays_live() {
  let gate = Arc::new(std::sync::Barrier::new(2));
  let driver = Arc::new(FakeDriver {
    encode_gate: Some(Arc::clone(&gate)),
    ..FakeDriver::default()
  });
  let root = scratch();
  let service = service_recording_into(&driver, root.path());
  let _frames = service
    .subscribe_frames(Request::new(proto::SubscribeFramesRequest {
      stream: Some(window_target()),
      ..Default::default()
    }))
    .await
    .unwrap();
  let started = start(&service, None).await;
  let mut probe = probe(&service).await;
  driver.deliver(1, Duration::ZERO);
  let entered = Arc::clone(&gate);
  tokio::task::spawn_blocking(move || entered.wait()).await.unwrap();
  for sequence in 2..=10 {
    driver.deliver(sequence, Duration::ZERO);
  }
  // Four frames fit behind the blocked frame; the five oldest are dropped.
  let dropped = get(&service, id(&started)).await.unwrap().dropped_frames;
  // Release the encoder before asserting, so a failure cannot strand it.
  tokio::task::spawn_blocking(move || gate.wait()).await.unwrap();
  assert_eq!(dropped, 5);
  let mut encoded = Vec::new();
  for _ in 0..5 {
    encoded.push(next_chunk(&mut probe).await.time.unwrap().source_sequence);
  }
  assert_eq!(encoded, [1, 7, 8, 9, 10]);
  drop(probe);

  let stopped = stop(&service, id(&started)).await.unwrap();

  assert!(!stopped.running);
  assert_eq!(stopped.frames, 5);
  assert_eq!(stopped.dropped_frames, 5, "the final count survives encoder teardown");
  driver.wait_for_encoders_finished(1).await;
  driver.deliver(11, Duration::ZERO);
  let after = get(&service, id(&started)).await.unwrap();
  assert_eq!((after.frames, after.dropped_frames), (5, 5));
  assert_eq!(driver.stops(), 0, "another lease keeps capture live");
}

#[tokio::test]
async fn a_lost_stream_ends_its_recording_with_an_error() {
  let driver = Arc::new(FakeDriver::default());
  let root = scratch();
  let service = service_recording_into(&driver, root.path());
  let started = start(&service, None).await;
  let mut probe = probe(&service).await;
  let start_ns = auv_driver::host_monotonic_ns() - 10 * FRAME_NS;
  for sequence in 1..=3 {
    deliver_encoded(&driver, &mut probe, start_ns, sequence).await;
  }

  driver.sink().interrupted(StreamInterruption::Lost {
    reason: "the window closed".to_string(),
  });
  let recording = stop(&service, id(&started)).await.unwrap();

  assert!(!recording.running);
  assert!(recording.error.contains("lost"), "{}", recording.error);
  assert_eq!(recording.segments.len(), 1, "the open segment is closed, not dropped");
  assert_eq!(recording.frames, 3);
}

#[tokio::test]
async fn shutdown_closes_every_recording_and_refuses_new_ones() {
  let driver = Arc::new(FakeDriver::default());
  let root = scratch();
  let service = service_recording_into(&driver, root.path());
  let first = start(&service, None).await;
  let second = start(&service, None).await;
  let mut probe = probe(&service).await;
  let start_ns = auv_driver::host_monotonic_ns() - 10 * FRAME_NS;
  for sequence in 1..=3 {
    deliver_encoded(&driver, &mut probe, start_ns, sequence).await;
  }

  service.shutdown().await;

  for id in [id(&first), id(&second)] {
    let recording = get(&service, id).await.unwrap();
    assert!(!recording.running);
    assert_eq!(recording.segments.len(), 1);
    assert_eq!(recording.frames, 3);
  }
  let refused = service
    .start_stream_recording(Request::new(proto::StartStreamRecordingRequest {
      stream: Some(window_target()),
      ..Default::default()
    }))
    .await
    .unwrap_err();
  assert_eq!(refused.code(), Code::Unavailable);
}

#[tokio::test]
async fn only_the_newest_finished_recordings_stay_readable() {
  let driver = Arc::new(FakeDriver::default());
  let root = scratch();
  let service = service_recording_into(&driver, root.path());
  let mut ids = Vec::new();
  for _ in 0..=MAX_FINISHED {
    let started = start(&service, None).await;
    stop(&service, id(&started)).await.unwrap();
    ids.push(id(&started).to_string());
  }

  assert_eq!(get(&service, &ids[0]).await.unwrap_err().code(), Code::NotFound, "the oldest finished recording is evicted");
  for id in &ids[1..] {
    assert!(get(&service, id).await.is_ok());
  }
}
