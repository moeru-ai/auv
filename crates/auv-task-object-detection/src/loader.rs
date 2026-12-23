//! Detector loading with device fallback, cached for the caller's lifetime.
//!
//! A caller (for example the Driver Runner's stream recognition) asks for a
//! model on a device. When that device cannot run the model in this build,
//! the detector is loaded on the CPU instead and the result says why, so the
//! caller can report the device the detector really runs on.

use std::collections::HashMap;
use std::hash::Hash;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use auv_inference_common::InferenceResult;
use auv_inference_ultralytics::InferenceDevice;

use crate::{UltralyticsObjectDetector, UltralyticsObjectDetectorConfig};

/// A detector loaded for a requested device.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct LoadedDetector {
  pub detector: Arc<UltralyticsObjectDetector>,
  /// The device the detector runs on.
  pub device: InferenceDevice,
  /// Why the requested device is not `device`; `None` without a fallback.
  pub fallback: Option<DeviceFallback>,
}

/// Why a detector runs on the CPU instead of the device it asked for.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct DeviceFallback {
  pub requested: InferenceDevice,
  pub cause: DeviceFallbackCause,
}

/// The layer at which the requested device was refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum DeviceFallbackCause {
  /// This build has no execution provider for the device.
  NotBuilt,
  // TODO(stream-recognition-gpu-providers): `ProviderUnavailable` (the
  // provider is built but ONNX Runtime cannot register it, probed with
  // `error_on_failure` because `ultralytics-inference` registers providers
  // without it and silently stays on the CPU) and `WarmUpFailed` (a GPU
  // session that cannot allocate its memory, found by one inference on a blank
  // frame) land with the GPU providers. They only build against a patched
  // `ultralytics-inference`: 0.0.18 names `ort` execution providers that
  // `ort` 2.0.0-rc.13 renamed (`cargo check -p auv-inference-ultralytics
  // --features coreml` fails with `cannot find CoreMLExecutionProvider`).
  // Re-open when upstream builds against the pinned `ort`.
}

impl std::fmt::Display for DeviceFallback {
  fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    match self.cause {
      DeviceFallbackCause::NotBuilt => {
        write!(formatter, "{:?}: this build has no execution provider for the device; running on the CPU", self.requested)
      }
    }
  }
}

/// Loads detectors on their requested device, or on the CPU with a reported
/// fallback, and reuses each loaded model.
///
/// Concurrent loads of one model share a single load: a second caller waits
/// for the first instead of loading the model twice.
///
/// TODO(capture-stream-detector-cache): models are never unloaded; an LRU or
/// idle release follows once callers can churn many models.
#[derive(Default)]
pub struct DetectorCache {
  slots: OnceSlots<CacheKey, LoadedDetector>,
}

impl std::fmt::Debug for DetectorCache {
  fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    formatter.debug_struct("DetectorCache").finish_non_exhaustive()
  }
}

impl DetectorCache {
  /// Loads (or reuses) the detector `config` describes. Blocking: a model
  /// load takes tens to hundreds of milliseconds.
  pub fn load(&self, config: UltralyticsObjectDetectorConfig) -> InferenceResult<LoadedDetector> {
    self.slots.get_or_load(CacheKey::new(&config), || {
      let (config, fallback) = device_plan(config);
      let device = config.device.clone();
      Ok(LoadedDetector {
        detector: Arc::new(UltralyticsObjectDetector::load(config)?),
        device,
        fallback,
      })
    })
  }
}

/// The config to load with and, when it is not the requested device, why.
fn device_plan(mut config: UltralyticsObjectDetectorConfig) -> (UltralyticsObjectDetectorConfig, Option<DeviceFallback>) {
  let fallback = match config.device {
    InferenceDevice::Cpu => None,
    // TODO(stream-recognition-gpu-providers): every non-CPU device falls back
    // until this crate forwards the provider features (see
    // `DeviceFallbackCause`).
    _ => Some(DeviceFallback {
      requested: std::mem::take(&mut config.device),
      cause: DeviceFallbackCause::NotBuilt,
    }),
  };
  (config, fallback)
}

/// One value per key, produced at most once at a time: concurrent callers of
/// one key wait for the first load instead of loading again, and callers of
/// other keys do not wait at all. A failed load leaves the key empty, so the
/// next caller retries.
struct OnceSlots<K, V> {
  slots: Mutex<HashMap<K, Arc<Mutex<Option<V>>>>>,
}

impl<K, V> Default for OnceSlots<K, V> {
  fn default() -> Self {
    Self {
      slots: Mutex::new(HashMap::new()),
    }
  }
}

impl<K: Eq + Hash, V: Clone> OnceSlots<K, V> {
  fn get_or_load<E>(&self, key: K, load: impl FnOnce() -> Result<V, E>) -> Result<V, E> {
    let slot = Arc::clone(self.slots.lock().expect("detector cache poisoned").entry(key).or_default());
    // The map lock is released; only callers of this key wait here.
    let mut slot = slot.lock().expect("detector cache slot poisoned");
    if let Some(value) = slot.as_ref() {
      return Ok(value.clone());
    }
    let value = load()?;
    *slot = Some(value.clone());
    Ok(value)
  }
}

/// The identity of a loaded model: everything that changes what it detects
/// or where it runs. `model_id` only names results, so it is left out and
/// two callers naming one model differently share it.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct CacheKey {
  model_path: PathBuf,
  input_size: Option<u32>,
  confidence_threshold_bits: u32,
  iou_threshold_bits: u32,
  max_detections: usize,
  device: InferenceDevice,
  class_names_override: Option<Vec<String>>,
}

impl CacheKey {
  fn new(config: &UltralyticsObjectDetectorConfig) -> Self {
    Self {
      model_path: config.model_path.clone(),
      input_size: config.input_size,
      // NOTICE: thresholds are keyed by their bits, so 0.25 and 0.250001 are
      // two models; callers pass the same parsed values for the same request.
      confidence_threshold_bits: config.options.confidence_threshold.to_bits(),
      iou_threshold_bits: config.options.iou_threshold.to_bits(),
      max_detections: config.options.max_detections,
      device: config.device.clone(),
      class_names_override: config.class_names_override.clone(),
    }
  }
}

#[cfg(test)]
#[path = "loader_test.rs"]
mod tests;
