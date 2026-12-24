//! Test doubles for the Runner capture stream modules: a fake driver session
//! that records stream opens and stops, hands tests the frame sinks, and opens
//! a synchronous fake H.264 encoder; and a fake detector loader for stream
//! recognition.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use auv_api_proto::auv::api::driver::v1 as proto;
use auv_driver::{
  CaptureStream, CaptureStreamCapability, EncodedChunk, EncodedSink, EncoderInfo, FramePixels, FrameSink, FrameTime, SourceTimeKind,
  StreamConfig, StreamFrame, VideoEncoder, VideoEncoderCapability, VideoEncoderConfig,
};
use tokio::sync::watch;
use tonic::Status;

use super::capture_stream::StreamDriver;
use super::stream_recognition::{DetectorDevice, DetectorLoader, FrameDetector};

/// The OS boundary: a fake driver session that records opens and stops and
/// hands tests the sinks.
pub(super) struct FakeDriver {
  pub(super) opened: AtomicUsize,
  /// Stops so far; tests wait on it instead of polling.
  pub(super) stopped: Arc<watch::Sender<usize>>,
  pub(super) sinks: Mutex<Vec<Arc<dyn FrameSink>>>,
  /// Makes display streams fail, as a platform without them would.
  pub(super) no_display_streams: bool,
  /// Display resolutions, so tests can prove a capture skipped it.
  pub(super) display_resolutions: AtomicUsize,
  /// What each open was for (`window:<id>` / `display:<id>`).
  pub(super) targets: Mutex<Vec<String>>,
  /// When set, an open blocks until the test sends on the gate, or fails
  /// when the test sends `Err`.
  pub(super) gate: Option<Mutex<std::sync::mpsc::Receiver<Result<(), String>>>>,
  /// Opens that have entered the driver, including ones held at the gate.
  pub(super) entered: watch::Sender<usize>,
  /// The config of every encoder opened.
  pub(super) encoders: Mutex<Vec<VideoEncoderConfig>>,
  /// Encoders finished so far; tests wait on it.
  pub(super) encoder_finished: Arc<watch::Sender<usize>>,
  /// Makes `open_video_encoder` fail as Unsupported, as a host without a
  /// native encoder would.
  pub(super) no_encoder: bool,
  /// When set, the encoder blocks inside `encode` of the first frame until
  /// the test passes the barrier twice (entered, released).
  pub(super) encode_gate: Option<Arc<std::sync::Barrier>>,
  /// Source sequences whose `encode` fails.
  pub(super) failing_sequences: Mutex<Vec<u64>>,
  /// The encoder's own key frame spacing in frames; 0 makes only the first
  /// and forced frames key frames.
  pub(super) key_every: u64,
}

impl Default for FakeDriver {
  fn default() -> Self {
    Self {
      opened: AtomicUsize::new(0),
      stopped: Arc::new(watch::channel(0).0),
      sinks: Mutex::new(Vec::new()),
      no_display_streams: false,
      display_resolutions: AtomicUsize::new(0),
      targets: Mutex::new(Vec::new()),
      gate: None,
      entered: watch::channel(0).0,
      encoders: Mutex::new(Vec::new()),
      encoder_finished: Arc::new(watch::channel(0).0),
      no_encoder: false,
      encode_gate: None,
      failing_sequences: Mutex::new(Vec::new()),
      key_every: 10,
    }
  }
}

impl FakeDriver {
  /// A driver whose opens wait at a gate the returned sender opens.
  pub(super) fn gated() -> (Self, std::sync::mpsc::Sender<Result<(), String>>) {
    let (release, gate) = std::sync::mpsc::channel();
    (
      Self {
        gate: Some(Mutex::new(gate)),
        ..Self::default()
      },
      release,
    )
  }

  pub(super) fn sink(&self) -> Arc<dyn FrameSink> {
    Arc::clone(self.sinks.lock().unwrap().last().expect("a stream was opened"))
  }

  /// Delivers frame `sequence` that arrived `age` ago.
  pub(super) fn deliver(&self, sequence: u64, age: Duration) {
    self.sink().frame(frame(sequence, auv_driver::host_monotonic_ns() - age.as_nanos() as i64));
  }

  pub(super) fn stops(&self) -> usize {
    *self.stopped.borrow()
  }

  pub(super) async fn wait_for_stops(&self, count: usize) {
    self.stopped.subscribe().wait_for(|stops| *stops >= count).await.unwrap();
  }

  pub(super) async fn wait_for_encoders_finished(&self, count: usize) {
    self.encoder_finished.subscribe().wait_for(|finished| *finished >= count).await.unwrap();
  }

  pub(super) async fn wait_for_entered(&self, count: usize) {
    self.entered.subscribe().wait_for(|entered| *entered >= count).await.unwrap();
  }

  fn open(&self, key: String, sink: Arc<dyn FrameSink>) -> auv_driver::DriverResult<Box<dyn CaptureStream>> {
    self.entered.send_modify(|entered| *entered += 1);
    if let Some(gate) = &self.gate {
      let released = gate.lock().unwrap().recv().expect("the test releases the gate");
      released.map_err(|message| auv_driver::DriverError::Backend { message })?;
    }
    self.targets.lock().unwrap().push(key);
    self.opened.fetch_add(1, Ordering::SeqCst);
    self.sinks.lock().unwrap().push(sink);
    Ok(Box::new(FakeStream {
      stopped: Arc::clone(&self.stopped),
    }))
  }
}

impl CaptureStreamCapability for FakeDriver {
  fn open_window_stream(
    &self,
    window: &auv_driver::Window,
    _: StreamConfig,
    sink: Arc<dyn FrameSink>,
  ) -> auv_driver::DriverResult<Box<dyn CaptureStream>> {
    self.open(format!("window:{}", window.reference.id), sink)
  }

  fn open_display_stream(
    &self,
    display: &auv_driver::Display,
    _: StreamConfig,
    sink: Arc<dyn FrameSink>,
  ) -> auv_driver::DriverResult<Box<dyn CaptureStream>> {
    if self.no_display_streams {
      return Err(auv_driver::DriverError::unsupported("display capture stream"));
    }
    self.open(format!("display:{}", display.id), sink)
  }
}

impl VideoEncoderCapability for FakeDriver {
  fn open_video_encoder(&self, config: VideoEncoderConfig, sink: Arc<dyn EncodedSink>) -> auv_driver::DriverResult<Box<dyn VideoEncoder>> {
    if self.no_encoder {
      return Err(auv_driver::DriverError::unsupported("video encoder"));
    }
    self.encoders.lock().unwrap().push(config);
    Ok(Box::new(FakeEncoder {
      sink,
      encoded: 0,
      finished: Arc::clone(&self.encoder_finished),
      gate: self.encode_gate.clone(),
      failing: self.failing_sequences.lock().unwrap().clone(),
      key_every: self.key_every,
    }))
  }
}

impl StreamDriver for FakeDriver {
  fn resolve_window(&self, window_id: &str) -> auv_driver::DriverResult<auv_driver::Window> {
    Ok(auv_driver::Window {
      reference: auv_driver::WindowRef {
        id: window_id.to_string(),
      },
      title: Some("fake".to_string()),
      app_name: None,
      application_id: None,
      process_id: None,
      frame: auv_driver::Rect::new(10.0, 20.0, 4.0, 2.0),
      coordinate_space: auv_driver::CoordinateSpace::Screen,
      is_main: true,
      is_visible: true,
      state: Default::default(),
    })
  }

  fn resolve_display(&self, selector: Option<&str>) -> auv_driver::DriverResult<auv_driver::Display> {
    self.display_resolutions.fetch_add(1, Ordering::SeqCst);
    Ok(auv_driver::Display {
      id: selector.unwrap_or("primary").to_string(),
      name: None,
      frame: auv_driver::Rect::new(0.0, 0.0, 8.0, 4.0),
      coordinate_space: auv_driver::CoordinateSpace::Screen,
      scale_factor: 1.0,
      is_primary: true,
      is_builtin: None,
    })
  }
}

struct FakeStream {
  stopped: Arc<watch::Sender<usize>>,
}

impl CaptureStream for FakeStream {
  fn stop(&mut self) -> auv_driver::DriverResult<()> {
    self.stopped.send_modify(|stops| *stops += 1);
    Ok(())
  }
}

/// 8x4 pixels whose red channel is the frame's sequence.
pub(super) struct SequencePixels(pub(super) u8);

impl FramePixels for SequencePixels {
  fn to_rgba(&self) -> auv_driver::DriverResult<image::RgbaImage> {
    Ok(image::RgbaImage::from_pixel(8, 4, image::Rgba([self.0, 2, 3, 255])))
  }

  fn as_any(&self) -> &dyn std::any::Any {
    self
  }
}

pub(super) fn frame(sequence: u64, arrival_time_ns: i64) -> StreamFrame {
  StreamFrame {
    time: FrameTime {
      source_time_ns: Some(arrival_time_ns - 1_000_000),
      source_kind: SourceTimeKind::Composite,
      arrival_time_ns,
      source_sequence: sequence,
    },
    pixel_size: auv_driver::PixelSize::new(8, 4),
    bounds: auv_driver::Rect::new(10.0, 20.0, 4.0, 2.0),
    scale_factor: 2.0,
    origin: None,
    backend: "fake.stream".to_string(),
    pixels: Arc::new(SequencePixels(sequence as u8)),
  }
}

/// SPS of the fake encoder: High profile (100), level 4.2, as `avc1.64002a`.
pub(super) const FAKE_SPS: [u8; 4] = [0x67, 0x64, 0x00, 0x2a];
const FAKE_PPS: [u8; 2] = [0x68, 0xee];

/// Encodes synchronously on the encoder thread: a key frame on the first
/// frame, every `key_every`th frame and on request. Each access unit's last byte is
/// the frame's sequence.
struct FakeEncoder {
  sink: Arc<dyn EncodedSink>,
  encoded: u64,
  finished: Arc<watch::Sender<usize>>,
  gate: Option<Arc<std::sync::Barrier>>,
  failing: Vec<u64>,
  key_every: u64,
}

impl VideoEncoder for FakeEncoder {
  fn info(&self) -> EncoderInfo {
    EncoderInfo {
      name: "fake.h264".to_string(),
      hardware: true,
      fallback_reason: None,
    }
  }

  fn encode(&mut self, frame: &StreamFrame, force_key: bool) -> auv_driver::DriverResult<()> {
    if self.encoded == 0
      && let Some(gate) = &self.gate
    {
      gate.wait();
      gate.wait();
    }
    if self.failing.contains(&frame.time.source_sequence) {
      return Err(auv_driver::DriverError::Backend {
        message: format!("fake failure at frame {}", frame.time.source_sequence),
      });
    }
    let key = force_key || self.encoded == 0 || (self.key_every > 0 && self.encoded.is_multiple_of(self.key_every));
    self.encoded += 1;
    let mut data = Vec::new();
    if key {
      data.extend_from_slice(&[0, 0, 0, 1]);
      data.extend_from_slice(&FAKE_SPS);
      data.extend_from_slice(&[0, 0, 0, 1]);
      data.extend_from_slice(&FAKE_PPS);
    }
    data.extend_from_slice(&[
      0,
      0,
      0,
      1,
      if key { 0x65 } else { 0x41 },
      frame.time.source_sequence as u8,
    ]);
    self.sink.chunk(EncodedChunk {
      key,
      data,
      time: frame.time,
      encoded_time_ns: auv_driver::host_monotonic_ns(),
    });
    Ok(())
  }

  fn finish(&mut self) -> auv_driver::DriverResult<()> {
    self.finished.send_modify(|finished| *finished += 1);
    Ok(())
  }
}

/// A recordings root for services whose tests never record: a path that is
/// never created, so the recovery sweep finds nothing and nothing is left
/// behind.
pub(super) fn unused_recordings_root() -> std::path::PathBuf {
  std::env::temp_dir().join(format!("auv-test-unused-recordings-{}", uuid::Uuid::now_v7()))
}

// ---- recognition ----

/// Reports one detection labelled with the frame's red channel (its
/// sequence) and spanning the whole frame, so tests see which frame's pixels
/// it read.
pub(super) struct FrameDetectorFake {
  /// When set, each detection waits until the test sends on the gate.
  pub(super) gate: Option<Mutex<std::sync::mpsc::Receiver<()>>>,
  /// Detections that have started, including ones held at the gate.
  pub(super) entered: watch::Sender<usize>,
}

impl FrameDetectorFake {
  pub(super) fn new(gate: Option<std::sync::mpsc::Receiver<()>>) -> Self {
    Self {
      gate: gate.map(Mutex::new),
      entered: watch::channel(0).0,
    }
  }
}

impl FrameDetector for FrameDetectorFake {
  fn detect(&self, frame: &image::RgbImage) -> Result<Vec<proto::ObjectDetection>, String> {
    self.entered.send_modify(|entered| *entered += 1);
    if let Some(gate) = &self.gate {
      gate.lock().unwrap().recv().map_err(|_| "the test dropped the gate".to_string())?;
    }
    Ok(vec![proto::ObjectDetection {
      class_id: 1,
      label: format!("red-{}", frame.get_pixel(0, 0)[0]),
      confidence: 0.9,
      x1: 0.0,
      y1: 0.0,
      x2: frame.width() as f32,
      y2: frame.height() as f32,
    }])
  }
}

/// Loads one shared fake detector for every spec; a spec asking for CUDA is
/// answered as the real loader answers a build without the CUDA provider.
#[derive(Default)]
pub(super) struct FakeLoader {
  pub(super) detector: Option<Arc<FrameDetectorFake>>,
  pub(super) loads: AtomicUsize,
}

impl DetectorLoader for FakeLoader {
  fn load(&self, spec: &proto::ObjectDetectorModel) -> Result<(Arc<dyn FrameDetector>, DetectorDevice), Status> {
    self.loads.fetch_add(1, Ordering::SeqCst);
    let detector = self.detector.clone().unwrap_or_else(|| Arc::new(FrameDetectorFake::new(None)));
    let fallback = (spec.device == proto::InferenceDevice::Cuda as i32).then(|| proto::InferenceDeviceFallback {
      requested: proto::InferenceDevice::Cuda as i32,
      cause: proto::InferenceDeviceFallbackCause::NotBuilt as i32,
      detail: "no CUDA provider".to_string(),
    });
    let device = DetectorDevice {
      device: proto::InferenceDevice::Cpu,
      fallback,
    };
    Ok((detector, device))
  }
}
