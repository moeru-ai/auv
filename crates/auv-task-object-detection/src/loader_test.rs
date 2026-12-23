use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};

use auv_inference_common::{InferenceError, ModelId};

use super::{CacheKey, DetectorCache, DeviceFallback, DeviceFallbackCause, OnceSlots, device_plan};
use crate::{DetectionOptions, InferenceDevice, UltralyticsObjectDetectorConfig};

fn config(device: InferenceDevice) -> UltralyticsObjectDetectorConfig {
  UltralyticsObjectDetectorConfig {
    model_id: ModelId("entities".to_string()),
    model_path: PathBuf::from("does-not-exist.onnx"),
    input_size: Some(640),
    options: DetectionOptions::default(),
    device,
    class_names_override: None,
  }
}

#[test]
fn a_cpu_request_loads_on_the_cpu_without_a_fallback() {
  let (config, fallback) = device_plan(config(InferenceDevice::Cpu));

  assert_eq!(config.device, InferenceDevice::Cpu);
  assert_eq!(fallback, None);
}

#[test]
fn a_gpu_request_without_its_provider_loads_on_the_cpu_and_says_why() {
  let (config, fallback) = device_plan(config(InferenceDevice::Cuda(0)));

  assert_eq!(config.device, InferenceDevice::Cpu);
  let fallback = fallback.expect("a CUDA request falls back in this build");
  assert_eq!(
    fallback,
    DeviceFallback {
      requested: InferenceDevice::Cuda(0),
      cause: DeviceFallbackCause::NotBuilt,
    }
  );
  assert_eq!(fallback.to_string(), "Cuda(0): this build has no execution provider for the device; running on the CPU");
}

#[test]
fn the_model_id_does_not_split_the_cache() {
  let mut renamed = config(InferenceDevice::Cpu);
  renamed.model_id = ModelId("ui".to_string());

  assert_eq!(CacheKey::new(&config(InferenceDevice::Cpu)), CacheKey::new(&renamed));
  assert_ne!(CacheKey::new(&config(InferenceDevice::Cpu)), CacheKey::new(&config(InferenceDevice::CoreMl)));
}

#[test]
fn a_missing_model_fails_to_load_and_is_retried() {
  let cache = DetectorCache::default();

  for _ in 0..2 {
    let error = cache.load(config(InferenceDevice::CoreMl)).expect_err("the model file does not exist");
    assert!(matches!(error, InferenceError::MissingModel { .. }), "unexpected error: {error}");
  }
}

// ROOT CAUSE:
//
// If two subscriptions asked for one model at once, both missed the cache and
// both loaded it, because the original Runner loader checked the cache and
// inserted after loading under two separate locks.
//
// The fix keeps one slot per model: the second caller waits for the first load.
#[test]
fn concurrent_loads_of_one_key_load_once() {
  let slots = Arc::new(OnceSlots::<&str, usize>::default());
  let loads = Arc::new(AtomicUsize::new(0));
  let start = Arc::new(Barrier::new(4));
  let threads = (0..4)
    .map(|_| {
      let (slots, loads, start) = (Arc::clone(&slots), Arc::clone(&loads), Arc::clone(&start));
      std::thread::spawn(move || {
        start.wait();
        slots.get_or_load("model", || Ok::<_, ()>(loads.fetch_add(1, Ordering::SeqCst)))
      })
    })
    .collect::<Vec<_>>();

  let values = threads.into_iter().map(|thread| thread.join().unwrap().unwrap()).collect::<Vec<_>>();

  assert_eq!(loads.load(Ordering::SeqCst), 1);
  assert_eq!(values, [0, 0, 0, 0]);
}

#[test]
fn a_failed_load_leaves_the_key_empty() {
  let slots = OnceSlots::<&str, u32>::default();

  assert_eq!(slots.get_or_load("model", || Err("no model")), Err("no model"));
  assert_eq!(slots.get_or_load("model", || Ok::<_, &str>(7)), Ok(7));
  assert_eq!(slots.get_or_load("model", || Err("not called")), Ok(7));
}

/// Loads a real model when `AUV_TEST_DETECTOR_MODEL` names an Ultralytics
/// ONNX file: `AUV_TEST_DETECTOR_MODEL=yolo11n.onnx cargo test -p
/// auv-task-object-detection --features ultralytics -- --ignored`.
#[test]
#[ignore = "needs an Ultralytics ONNX model in AUV_TEST_DETECTOR_MODEL"]
fn a_real_model_loads_once_and_reports_its_fallback() {
  let path = std::env::var_os("AUV_TEST_DETECTOR_MODEL").expect("AUV_TEST_DETECTOR_MODEL");
  let cache = DetectorCache::default();
  let mut request = config(InferenceDevice::CoreMl);
  request.model_path = PathBuf::from(path);

  let first = cache.load(request.clone()).expect("the model loads on the CPU");
  let second = cache.load(request).expect("the cached model");

  assert!(Arc::ptr_eq(&first.detector, &second.detector), "the second load reused the first");
  assert_eq!(first.device, InferenceDevice::Cpu);
  assert_eq!(first.fallback.map(|fallback| fallback.cause), Some(DeviceFallbackCause::NotBuilt));
  let frame = auv_inference_common::ImageFrame::new(image::RgbImage::new(64, 64));
  first.detector.detect_frame(&frame).expect("one inference on a blank frame");
}
