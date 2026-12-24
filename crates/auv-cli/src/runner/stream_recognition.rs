//! Object detection on capture stream frames inside the Driver Runner.
//!
//! Detectors read the stream's frame by reference in this process; only
//! detections leave the Runner (owner decision 2026-10-22: recognition runs
//! in the Runner that holds the stream, not across Runners). Model execution
//! sits behind the `stream-recognition` cargo feature; without it the Runner
//! answers `SubscribeRecognition` with UNIMPLEMENTED.
//!
//! Model loading, the model cache and device fallback belong to
//! `auv-task-object-detection` (`DetectorCache`); this module only maps the
//! wire contract onto it and schedules detectors per frame.

use std::sync::Arc;

use auv_api_proto::auv::api::driver::v1 as proto;
use image::RgbImage;
use tonic::Status;

/// A loaded detection model; the model runtime boundary.
pub(super) trait FrameDetector: Send + Sync {
  fn detect(&self, frame: &RgbImage) -> Result<Vec<proto::ObjectDetection>, String>;
}

/// Where a loaded detector runs, for `DetectorResult.device`.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct DetectorDevice {
  pub device: proto::InferenceDevice,
  /// Why the requested device is not `device`; `None` without a fallback.
  pub fallback: Option<proto::InferenceDeviceFallback>,
}

pub(super) trait DetectorLoader: Send + Sync + 'static {
  /// Loads (or reuses) the model `spec` names. Blocking.
  fn load(&self, spec: &proto::ObjectDetectorModel) -> Result<(Arc<dyn FrameDetector>, DetectorDevice), Status>;
}

struct LoadedDetector {
  id: String,
  detector: Arc<dyn FrameDetector>,
  device: DetectorDevice,
}

/// The detectors of one recognition subscription and the threads that run
/// them: one long-lived lane per detector, so the detectors of a frame run
/// side by side.
///
/// NOTICE(stream-recognition-lanes): the lanes live as long as the
/// subscription because ONNX Runtime execution providers keep per-thread
/// state. On the original branch a fresh thread per detector per frame grew
/// CUDA memory until the arena could not allocate (host GNOME 48, RTX 4080
/// SUPER, YOLO 640: one detector 0.2 -> 5.8 GiB in 40 s; T-208 note).
///
/// TODO(stream-recognition-gpu-providers): DirectML detectors share one GPU
/// queue and slow each other down in parallel; they get one shared
/// sequential lane when the DirectML provider builds.
pub(super) struct Detectors {
  detectors: Vec<LoadedDetector>,
  lanes: Vec<Lane>,
}

impl Detectors {
  fn new(detectors: Vec<LoadedDetector>) -> Result<Self, Status> {
    let lanes = (0..detectors.len()).map(Lane::spawn).collect::<Result<Vec<_>, _>>()?;
    Ok(Self { detectors, lanes })
  }
}

type LaneJob = Box<dyn FnOnce() + Send>;

/// One long-lived detector thread; dropping it ends the thread.
struct Lane {
  jobs: Option<std::sync::mpsc::Sender<LaneJob>>,
  thread: Option<std::thread::JoinHandle<()>>,
}

impl Lane {
  fn spawn(index: usize) -> Result<Self, Status> {
    let (jobs, queue) = std::sync::mpsc::channel::<LaneJob>();
    let thread = std::thread::Builder::new()
      .name(format!("auv-recognition-{index}"))
      .spawn(move || {
        for job in queue {
          job();
        }
      })
      .map_err(|error| Status::internal(format!("failed to start a detector thread: {error}")))?;
    Ok(Self {
      jobs: Some(jobs),
      thread: Some(thread),
    })
  }
}

impl Drop for Lane {
  fn drop(&mut self) {
    drop(self.jobs.take());
    if let Some(thread) = self.thread.take() {
      let _ = thread.join();
    }
  }
}

/// Validates the request's detectors and loads each off the Runner runtime.
pub(super) async fn load_detectors(
  loader: &Arc<dyn DetectorLoader>,
  specs: Vec<proto::ObjectDetectorModel>,
) -> Result<Arc<Detectors>, Status> {
  if specs.is_empty() {
    return Err(Status::invalid_argument("detectors must not be empty"));
  }
  let mut ids = std::collections::HashSet::new();
  for spec in &specs {
    if spec.detector_id.trim().is_empty() {
      return Err(Status::invalid_argument("detectors[].detector_id is required"));
    }
    if !ids.insert(spec.detector_id.as_str()) {
      return Err(Status::invalid_argument(format!("detectors[].detector_id {} is not unique", spec.detector_id)));
    }
  }
  let loader = Arc::clone(loader);
  tokio::task::spawn_blocking(move || {
    specs
      .into_iter()
      .map(|spec| {
        let (detector, device) = loader.load(&spec)?;
        Ok(LoadedDetector {
          id: spec.detector_id,
          detector,
          device,
        })
      })
      .collect::<Result<Vec<_>, Status>>()
      .and_then(Detectors::new)
      .map(Arc::new)
  })
  .await
  .map_err(|error| Status::internal(format!("detector load task failed: {error}")))?
}

/// Reads `frame`'s pixels and runs every detector on them, each on its lane.
/// Results keep the order of `detectors`. Blocking.
///
/// TODO(capture-stream-recognition-input): the detectors take RGB8, so the
/// frame is read to RGBA and converted. Scaling in the capture source and
/// feeding borrowed RGBA or the OS surface to the model are deferred; their
/// cost shows in `pixels_ready_ns - started_ns`.
pub(super) fn recognize(
  frame: &auv_driver::StreamFrame,
  detectors: &Detectors,
) -> Result<(Vec<proto::DetectorResult>, proto::RecognitionTiming), Status> {
  let started_ns = auv_driver::host_monotonic_ns();
  let rgba = frame.pixels.to_rgba().map_err(super::local_driver::driver_status)?;
  let rgb = Arc::new(image::DynamicImage::ImageRgba8(rgba).into_rgb8());
  let pixels_ready_ns = auv_driver::host_monotonic_ns();
  let (done, finished) = std::sync::mpsc::channel();
  for (index, (lane, loaded)) in detectors.lanes.iter().zip(&detectors.detectors).enumerate() {
    let jobs = lane.jobs.as_ref().expect("a lane keeps its sender until it drops");
    let (detector, rgb, done) = (Arc::clone(&loaded.detector), Arc::clone(&rgb), done.clone());
    jobs
      .send(Box::new(move || {
        let started = std::time::Instant::now();
        let detections = detector.detect(&rgb);
        let _ = done.send((index, detections, started.elapsed()));
      }))
      .map_err(|_| Status::internal("a detector thread has stopped"))?;
  }
  drop(done);
  let mut results = finished.iter().collect::<Vec<_>>();
  if results.len() != detectors.detectors.len() {
    return Err(Status::internal("a detector thread stopped before its result"));
  }
  results.sort_by_key(|(index, ..)| *index);
  let finished_ns = auv_driver::host_monotonic_ns();
  let results = results
    .into_iter()
    .map(|(index, detections, elapsed)| {
      let loaded = &detectors.detectors[index];
      let detections = detections.map_err(|error| Status::internal(format!("detector {} failed: {error}", loaded.id)))?;
      Ok(proto::DetectorResult {
        detector_id: loaded.id.clone(),
        detections,
        elapsed: prost_types::Duration::try_from(elapsed).ok(),
        device: loaded.device.device as i32,
        device_fallback: loaded.device.fallback.clone(),
      })
    })
    .collect::<Result<Vec<_>, Status>>()?;
  Ok((
    results,
    proto::RecognitionTiming {
      started_ns,
      pixels_ready_ns,
      finished_ns,
    },
  ))
}

pub(super) fn default_loader() -> Arc<dyn DetectorLoader> {
  #[cfg(feature = "stream-recognition")]
  {
    Arc::new(ultralytics::Loader::default())
  }
  #[cfg(not(feature = "stream-recognition"))]
  {
    Arc::new(UnavailableLoader)
  }
}

#[cfg(not(feature = "stream-recognition"))]
struct UnavailableLoader;

#[cfg(not(feature = "stream-recognition"))]
impl DetectorLoader for UnavailableLoader {
  fn load(&self, _: &proto::ObjectDetectorModel) -> Result<(Arc<dyn FrameDetector>, DetectorDevice), Status> {
    Err(Status::unimplemented("this Runner was built without the `stream-recognition` feature"))
  }
}

#[cfg(feature = "stream-recognition")]
mod ultralytics {
  use std::sync::Arc;

  use auv_api_proto::auv::api::driver::v1 as proto;
  use auv_inference_common::InferenceError;
  use auv_task_object_detection::{
    DetectionOptions, DetectorCache, DeviceFallback, DeviceFallbackCause, InferenceDevice, UltralyticsObjectDetector,
    UltralyticsObjectDetectorConfig,
  };
  use image::RgbImage;
  use tonic::Status;

  use super::{DetectorDevice, DetectorLoader, FrameDetector};

  /// Ultralytics YOLO detectors from `DetectorCache`, which keeps every
  /// loaded model for the Runner's lifetime.
  #[derive(Default)]
  pub(super) struct Loader {
    cache: DetectorCache,
  }

  impl DetectorLoader for Loader {
    fn load(&self, spec: &proto::ObjectDetectorModel) -> Result<(Arc<dyn FrameDetector>, DetectorDevice), Status> {
      if spec.runner_path.trim().is_empty() {
        return Err(Status::invalid_argument("detectors[].runner_path is required"));
      }
      let requested = proto::InferenceDevice::try_from(spec.device)
        .map_err(|_| Status::invalid_argument("detectors[].device is not a known InferenceDevice"))?;
      let defaults = DetectionOptions::default();
      let loaded = self
        .cache
        .load(UltralyticsObjectDetectorConfig {
          model_id: auv_inference_common::ModelId(spec.detector_id.clone()),
          model_path: std::path::PathBuf::from(&spec.runner_path),
          input_size: spec.input_size,
          options: DetectionOptions {
            confidence_threshold: spec.confidence_threshold.unwrap_or(defaults.confidence_threshold),
            iou_threshold: spec.iou_threshold.unwrap_or(defaults.iou_threshold),
            max_detections: spec.max_detections.map_or(defaults.max_detections, |value| value as usize),
          },
          device: device_from_proto(requested),
          class_names_override: (!spec.class_names.is_empty()).then(|| spec.class_names.clone()),
        })
        .map_err(|error| {
          let message = format!("detector {} failed to load: {error}", spec.detector_id);
          match error {
            InferenceError::InvalidThreshold { .. }
            | InferenceError::InvalidInputSize { .. }
            | InferenceError::InvalidMaxDetections { .. } => Status::invalid_argument(message),
            _ => Status::failed_precondition(message),
          }
        })?;
      if let Some(fallback) = &loaded.fallback {
        tracing::warn!(detector = %spec.detector_id, %fallback, "the requested inference device is not usable");
      }
      let device = DetectorDevice {
        device: device_to_proto(&loaded.device),
        fallback: loaded.fallback.as_ref().map(fallback_to_proto),
      };
      Ok((Arc::new(Detector(loaded.detector)), device))
    }
  }

  fn device_from_proto(device: proto::InferenceDevice) -> InferenceDevice {
    match device {
      proto::InferenceDevice::Unspecified | proto::InferenceDevice::Cpu => InferenceDevice::Cpu,
      proto::InferenceDevice::CoreMl => InferenceDevice::CoreMl,
      // TODO(capture-stream-recognition-devices): adapter and device 0 only.
      proto::InferenceDevice::DirectMl => InferenceDevice::DirectMl(0),
      proto::InferenceDevice::Cuda => InferenceDevice::Cuda(0),
    }
  }

  fn device_to_proto(device: &InferenceDevice) -> proto::InferenceDevice {
    match device {
      InferenceDevice::Cpu => proto::InferenceDevice::Cpu,
      InferenceDevice::CoreMl => proto::InferenceDevice::CoreMl,
      InferenceDevice::DirectMl(_) => proto::InferenceDevice::DirectMl,
      InferenceDevice::Cuda(_) => proto::InferenceDevice::Cuda,
      // The wire contract cannot request the others, so a loaded detector
      // never runs on them.
      _ => proto::InferenceDevice::Unspecified,
    }
  }

  fn fallback_to_proto(fallback: &DeviceFallback) -> proto::InferenceDeviceFallback {
    proto::InferenceDeviceFallback {
      requested: device_to_proto(&fallback.requested) as i32,
      cause: match fallback.cause {
        DeviceFallbackCause::NotBuilt => proto::InferenceDeviceFallbackCause::NotBuilt,
        _ => proto::InferenceDeviceFallbackCause::Unspecified,
      } as i32,
      detail: fallback.to_string(),
    }
  }

  struct Detector(Arc<UltralyticsObjectDetector>);

  impl FrameDetector for Detector {
    fn detect(&self, frame: &RgbImage) -> Result<Vec<proto::ObjectDetection>, String> {
      // NOTICE(capture-stream-recognition-copy): `ImageFrame` owns its RGB8
      // image, so the frame is cloned once here and again inside
      // `UltralyticsSession::predict_frame`. Borrowed input is
      // TODO(capture-stream-recognition-input).
      let result = self.0.detect_frame(&auv_inference_common::ImageFrame::new(frame.clone())).map_err(|error| error.to_string())?;
      Ok(
        result
          .detections
          .into_iter()
          .map(|detection| proto::ObjectDetection {
            class_id: detection.class_id as u32,
            label: detection.label,
            confidence: detection.confidence,
            x1: detection.bbox.x1,
            y1: detection.bbox.y1,
            x2: detection.bbox.x2,
            y2: detection.bbox.y2,
          })
          .collect(),
      )
    }
  }

  #[cfg(test)]
  mod tests {
    use super::*;

    /// Runs a real model when `AUV_TEST_DETECTOR_MODEL` names an Ultralytics
    /// ONNX file: `AUV_TEST_DETECTOR_MODEL=yolo11n.onnx cargo test -p auv-cli
    /// --features stream-recognition -- --ignored a_real_model`.
    #[test]
    #[ignore = "needs an Ultralytics ONNX model in AUV_TEST_DETECTOR_MODEL"]
    fn a_real_model_requested_on_core_ml_runs_on_the_cpu_and_says_why() {
      let path = std::env::var("AUV_TEST_DETECTOR_MODEL").expect("AUV_TEST_DETECTOR_MODEL");
      let (detector, device) = Loader::default()
        .load(&proto::ObjectDetectorModel {
          detector_id: "smoke".to_string(),
          runner_path: path,
          device: proto::InferenceDevice::CoreMl as i32,
          ..Default::default()
        })
        .expect("the model loads");

      assert_eq!(device.device, proto::InferenceDevice::Cpu);
      let fallback = device.fallback.expect("Core ML is not built");
      assert_eq!(fallback.requested, proto::InferenceDevice::CoreMl as i32);
      assert_eq!(fallback.cause, proto::InferenceDeviceFallbackCause::NotBuilt as i32);
      detector.detect(&RgbImage::new(64, 64)).expect("one inference on a blank frame");
    }
  }
}
