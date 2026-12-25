//! Media Foundation H.264 encoding of resident capture stream frames, behind
//! `auv_driver_common::VideoEncoder`.
//!
//! A frame of a resident stream ([`super::FrameStream`]) is a BGRA texture of the stream's pool
//! on the process D3D11 device. The encoder converts it to NV12 at the coded size with the D3D11
//! video processor (one blit, which also scales), wraps the NV12 texture in a DXGI surface buffer
//! and hands it to a hardware H.264 encoder MFT (`NVIDIA H.264 Encoder MFT` on an NVIDIA GPU)
//! through an `IMFDXGIDeviceManager` on the same device. No pixel crosses to the CPU, and no
//! shared texture or keyed mutex is needed, because capture, conversion and encoding all run on
//! one device.
//!
//! Hardware encoder MFTs are asynchronous: they ask for input with `METransformNeedInput` and
//! announce output with `METransformHaveOutput`. One event thread per encoder reads those events,
//! counts input requests and reads output; `encode` waits for an input request before it
//! submits. Output reaches the sink on the event thread as Annex B, with the parameter sets in
//! front of every IDR (`auv_video::h264::prepend_parameter_sets`), and with the source frame's
//! times.
//!
//! Design inputs measured on the source branch (`dev/neko/video-stream-faster`, T-168 on
//! `luoling-windows-11`, RTX 2060): the MFT only takes NV12 (not BGRA).
//!
//! The frame timeline and the in-flight bookkeeping below are platform-neutral, so they are unit
//! tested on every OS; the Media Foundation code is in `native`.

// Off Windows only the tests use the platform-neutral parts.
#![cfg_attr(not(target_os = "windows"), allow(dead_code))]

use std::collections::VecDeque;

use auv_driver_common::{FrameTime, VideoEncoderConfig};

use crate::error::invalid_input;

#[cfg(target_os = "windows")]
pub(crate) use native::open;

/// Frames the encoder may hold at once: submitted, with no output back yet. Each holds one NV12
/// target, so this also bounds the targets. A low-latency MFT holds about one; it asks for no
/// more input than it can take, so reaching the bound means it stalled.
const MAX_IN_FLIGHT: usize = 8;

/// The coded size must be even and non-zero: NV12 subsamples chroma by two in both directions.
fn check_coded_size(config: &VideoEncoderConfig) -> auv_driver_common::DriverResult<()> {
  let (width, height) = (config.size.width, config.size.height);
  if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
    return Err(invalid_input(format!("the coded size must be even and non-zero, got {width}x{height}")));
  }
  Ok(())
}

/// One frame's length on the MF sample timeline (100 ns units) at the expected frame rate.
fn sample_duration_hns(config: &VideoEncoderConfig) -> i64 {
  10_000_000 / i64::from(config.frame_rate.get())
}

/// Maps frame times onto the MF sample timeline (100 ns units from the first frame).
///
/// The stream's source time keeps the encoder's rate control on the frame clock; arrival time
/// stands in when the OS gave none. A sample time is also the key that maps the encoder's output
/// back to its frame, so it must be unique: a time that does not advance moves one unit past the
/// previous one.
#[derive(Debug, Default)]
pub(crate) struct Timeline {
  base_ns: Option<i64>,
  last: Option<i64>,
}

impl Timeline {
  pub(crate) fn sample_time(&mut self, time: &FrameTime) -> i64 {
    let ns = time.source_time_ns.unwrap_or(time.arrival_time_ns);
    let base = *self.base_ns.get_or_insert(ns);
    let mut sample_time = (ns - base) / 100;
    if let Some(last) = self.last
      && sample_time <= last
    {
      sample_time = last + 1;
    }
    self.last = Some(sample_time);
    sample_time
  }
}

/// What an encoder MFT answered to one `ICodecAPI` property the pipeline sets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PropertyAnswer<T> {
  /// `ICodecAPI::IsSupported` returned S_OK.
  pub(crate) supported: bool,
  /// The property write.
  pub(crate) set: Result<(), String>,
  /// The value read back after the write, if the MFT reports one.
  pub(crate) read_back: Option<T>,
}

/// What an encoder MFT answered to the settings `EncoderInfo::fallback_reason` reports on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EncoderSettings {
  /// `CODECAPI_AVLowLatencyMode = true`.
  pub(crate) low_latency: PropertyAnswer<bool>,
  /// `CODECAPI_AVEncMPVDefaultBPictureCount = 0`.
  pub(crate) b_frames_off: PropertyAnswer<u32>,
}

/// The `EncoderInfo::fallback_reason` of hardware MFT `name`: why it is not the preferred
/// encoder, a hardware encoder in low-latency mode; `None` when it is. `settings` is `None` for
/// an MFT without `ICodecAPI`, which cannot be put in low-latency mode.
///
/// The encoder is kept either way: without low-latency mode it works with more latency, and with
/// B-frames `InFlight` keeps frames intact (`TODO(mf-encoder-b-frame-chunks)` for the chunk
/// order).
///
/// NOTICE: B-frames are reported only when the MFT supports the property and refuses it or reads
/// back B-frames. The NVIDIA MFT does not implement the property at all (`E_NOTIMPL`, see
/// `configure_encoder`) and returns frames in submission order in low-latency mode, so an
/// unsupported property says nothing about B-frames, and reporting it would flag the reference
/// encoder on every open.
pub(crate) fn fallback_reason(name: &str, settings: Option<&EncoderSettings>) -> Option<String> {
  let Some(EncoderSettings {
    low_latency,
    b_frames_off,
  }) = settings
  else {
    return Some(format!("hardware encoder without low-latency mode; {name} has no ICodecAPI"));
  };
  let mut lacks = Vec::new();
  let mut details = Vec::new();
  if let Err(error) = &low_latency.set {
    lacks.push("without low-latency mode");
    details.push(format!("{name} refused CODECAPI_AVLowLatencyMode: {error}"));
  } else if low_latency.read_back == Some(false) {
    lacks.push("without low-latency mode");
    details.push(format!("{name} kept CODECAPI_AVLowLatencyMode off after it was set"));
  }
  if b_frames_off.supported {
    if let Err(error) = &b_frames_off.set {
      lacks.push("with B-frames");
      details.push(format!("{name} refused CODECAPI_AVEncMPVDefaultBPictureCount = 0: {error}"));
    } else if let Some(count) = b_frames_off.read_back.filter(|count| *count > 0) {
      lacks.push("with B-frames");
      details.push(format!("{name} kept {count} B-frames after CODECAPI_AVEncMPVDefaultBPictureCount = 0"));
    }
  }
  if lacks.is_empty() {
    return None;
  }
  Some(format!("hardware encoder {}; {}", lacks.join(" and "), details.join("; ")))
}

/// One submitted frame whose output has not come back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Submitted {
  sample_time: i64,
  time: FrameTime,
  /// Index of the NV12 target the encoder reads the frame from.
  target: usize,
}

/// What came back for one encoded output.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Completed {
  /// The frame the output belongs to; `None` when no submitted frame has its sample time.
  pub(crate) time: Option<FrameTime>,
  /// Frames the encoder dropped without output, released with it.
  pub(crate) dropped: usize,
}

/// Frames submitted to the encoder whose output has not come back, oldest first, and the NV12
/// targets they hold.
///
/// The encoder is asked for no B-frames, but an MFT may not apply that: the NVIDIA MFT implements
/// no `CODECAPI_AVEncMPVDefaultBPictureCount` at all (`E_NOTIMPL`, live probe on
/// luoling-windows-11). With B-frames, output comes back in decoding order: an anchor frame before
/// the B-frames shown ahead of it, which the encoder still reads. So a frame's target is released
/// by the frame's own output, or once the encoder certainly dropped the frame: a frame older than
/// the latest output so far that is still here when a later anchor comes back. In decoding order
/// every frame before an anchor comes out before the next one, whatever the B-frame structure.
/// In submission order this finds a dropped frame one output late. Either way a target the
/// encoder may still read is never freed, and the queue stays bounded by [`MAX_IN_FLIGHT`].
#[derive(Debug, Default)]
pub(crate) struct InFlight {
  frames: VecDeque<Submitted>,
  /// The latest sample time an output came back for.
  latest_output: Option<i64>,
}

impl InFlight {
  pub(crate) fn is_full(&self) -> bool {
    self.frames.len() >= MAX_IN_FLIGHT
  }

  pub(crate) fn len(&self) -> usize {
    self.frames.len()
  }

  /// Whether the encoder may still read target `index`.
  pub(crate) fn holds_target(&self, index: usize) -> bool {
    self.frames.iter().any(|frame| frame.target == index)
  }

  /// Records a frame handed to the encoder. Sample times come from a [`Timeline`], so they
  /// increase.
  pub(crate) fn submit(&mut self, sample_time: i64, time: FrameTime, target: usize) {
    debug_assert!(!self.is_full(), "a full in-flight queue takes no frame");
    debug_assert!(self.frames.back().is_none_or(|last| last.sample_time < sample_time));
    self.frames.push_back(Submitted {
      sample_time,
      time,
      target,
    });
  }

  /// Forgets a frame the encoder refused.
  pub(crate) fn cancel(&mut self, sample_time: i64) {
    self.frames.retain(|frame| frame.sample_time != sample_time);
  }

  /// Releases the frame with `sample_time` and, when it is a later anchor, every frame older than
  /// the previous latest output, which the encoder dropped.
  pub(crate) fn complete(&mut self, sample_time: i64) -> Completed {
    let index = self.frames.iter().position(|frame| frame.sample_time == sample_time);
    let time = index.and_then(|index| self.frames.remove(index)).map(|frame| frame.time);
    let mut dropped = 0;
    match self.latest_output {
      Some(latest) if sample_time > latest => {
        let before = self.frames.len();
        self.frames.retain(|frame| frame.sample_time >= latest);
        dropped = before - self.frames.len();
        self.latest_output = Some(sample_time);
      }
      Some(_) => {}
      None => self.latest_output = Some(sample_time),
    }
    Completed { time, dropped }
  }

  pub(crate) fn clear(&mut self) {
    self.frames.clear();
    self.latest_output = None;
  }
}

#[cfg(target_os = "windows")]
mod native {
  use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
  use std::thread::{JoinHandle, ThreadId};
  use std::time::{Duration, Instant};

  use auv_driver_common::{
    DriverError, DriverResult, EncodedChunk, EncodedSink, EncoderInfo, KeyFrame, StreamFrame, VideoCodec, VideoEncoder, VideoEncoderConfig,
    host_monotonic_ns,
  };
  use windows::Win32::Foundation::{LUID, RECT};
  use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_OPTIMAL_SPEED, D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D,
    ID3D11Texture2D, ID3D11VideoContext, ID3D11VideoContext1, ID3D11VideoDevice, ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator,
    ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView,
  };
  use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709, DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
  };
  use windows::Win32::Graphics::Dxgi::IDXGIDevice;
  use windows::Win32::Media::MediaFoundation::*;
  use windows::Win32::System::Com::CoTaskMemFree;
  use windows::core::{GUID, Interface, PWSTR, VARIANT};

  use super::super::native::{D3dContext, get_or_init_d3d_context};
  use super::super::stream::{FrameTexture, frame_texture};
  use super::{EncoderSettings, InFlight, MAX_IN_FLIGHT, PropertyAnswer, Timeline, check_coded_size, fallback_reason, sample_duration_hns};
  use crate::error::backend;

  /// How long `encode` waits for the MFT to ask for input. A hardware encoder asks within one
  /// encode time (milliseconds); a longer wait means it stalled, and the frame is refused.
  const INPUT_WAIT: Duration = Duration::from_secs(1);

  /// How long `finish` waits for the drained encoder to return its last frames.
  const DRAIN_WAIT: Duration = Duration::from_secs(2);

  /// Input views the converter keeps, one per stream pool texture it has read. A stream pool
  /// hands out at most four textures per size (two idle, the newest frame, one read in flight).
  const INPUT_VIEWS: usize = 4;

  fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
  }

  /// Starts Media Foundation once per process.
  ///
  /// NOTICE: `MFStartup` is reference counted and must be balanced by `MFShutdown`, but encoders
  /// open and close for the whole life of a Runner, and a shutdown while another thread still
  /// holds an MF object is undefined. The process therefore starts MF once and never shuts it
  /// down; the OS releases it at exit. `MFSTARTUP_LITE` skips the sockets library, which only
  /// network sources need. Removal condition: a process-lifetime owner that can call
  /// `MFShutdown` after the last encoder, if a leak check ever needs it.
  fn start_media_foundation() -> DriverResult<()> {
    static STARTED: OnceLock<Result<(), String>> = OnceLock::new();
    STARTED
      // SAFETY: a process-wide start with the SDK version this crate was built against.
      .get_or_init(|| unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) }.map_err(|error| error.to_string()))
      .clone()
      .map_err(|error| backend(format!("MFStartup failed: {error}")))
  }

  /// Opens a hardware H.264 encoder on the device resident stream frames live on.
  pub(crate) fn open(config: VideoEncoderConfig, sink: Arc<dyn EncodedSink>) -> DriverResult<MfVideoEncoder> {
    open_on(get_or_init_d3d_context()?, config, sink)
  }

  /// Opens the encoder on `d3d`. Only frames on that device can be encoded.
  pub(crate) fn open_on(d3d: Arc<D3dContext>, config: VideoEncoderConfig, sink: Arc<dyn EncodedSink>) -> DriverResult<MfVideoEncoder> {
    match config.codec {
      VideoCodec::H264 => {}
      // A codec added to the contract is refused until this backend learns it.
      _ => return Err(DriverError::unsupported("a non-H.264 codec on the Media Foundation encoder")),
    }
    check_coded_size(&config)?;
    let converter = Converter::new(&d3d)?;
    start_media_foundation()?;
    let mut token = 0u32;
    let mut manager = None;
    // SAFETY: writable out parameters.
    unsafe { MFCreateDXGIDeviceManager(&mut token, &mut manager) }
      .map_err(|error| backend(format!("MFCreateDXGIDeviceManager failed: {error}")))?;
    let manager = manager.ok_or_else(|| backend("MFCreateDXGIDeviceManager returned no manager"))?;
    // SAFETY: a live device with multithread protection on (`create_d3d_context`), as MF requires.
    unsafe { manager.ResetDevice(&d3d.device, token) }
      .map_err(|error| backend(format!("IMFDXGIDeviceManager::ResetDevice failed: {error}")))?;

    let Encoder {
      activate,
      transform,
      mut info,
    } = hardware_h264_encoder(adapter_luid(&d3d)?)?;
    // Shuts the activated MFT down if any step below fails; disarmed once the encoder owns it.
    let mut opened = ShutdownOnError(Some((activate.clone(), transform.clone())));
    let codec = transform.cast::<ICodecAPI>().ok();
    // SAFETY: configuration calls on a live transform before streaming starts.
    unsafe {
      let attributes = transform.GetAttributes().map_err(|error| backend(format!("IMFTransform::GetAttributes failed: {error}")))?;
      attributes
        .SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)
        .map_err(|error| backend(format!("unlocking the asynchronous MFT failed: {error}")))?;
      // Optional on an MFT; `CODECAPI_AVLowLatencyMode` below is the encoder-level switch.
      let _ = attributes.SetUINT32(&MF_LOW_LATENCY, 1);
      transform
        .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)
        .map_err(|error| backend(format!("the encoder refused the D3D11 device: {error}")))?;
      let settings = codec.as_ref().map(|codec| configure_encoder(codec, &config));
      info.fallback_reason = fallback_reason(&info.name, settings.as_ref());
      transform
        .SetOutputType(0, &h264_type(&config)?, 0)
        .map_err(|error| backend(format!("the encoder refused the H.264 output type: {error}")))?;
      transform.SetInputType(0, &nv12_type(&config)?, 0).map_err(|error| backend(format!("the encoder refused NV12 input: {error}")))?;
      transform
        .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
        .map_err(|error| backend(format!("starting the encoder failed: {error}")))?;
      transform
        .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
        .map_err(|error| backend(format!("starting the encoder failed: {error}")))?;
    }
    let events: IMFMediaEventGenerator =
      transform.cast().map_err(|error| backend(format!("the encoder MFT is not asynchronous: {error}")))?;
    let shared = Arc::new(Shared {
      sink,
      state: Mutex::new(State::default()),
      changed: Condvar::new(),
    });
    let thread = {
      let shared = Arc::clone(&shared);
      let mft = EventSource {
        transform: transform.clone(),
        events,
        max_output_bytes: max_output_bytes(&config),
      };
      std::thread::Builder::new()
        .name("auv-mf-encoder".to_string())
        .spawn(move || run_events(&mft, &shared))
        .map_err(|error| backend(format!("starting the encoder event thread failed: {error}")))?
    };
    opened.0 = None;
    Ok(MfVideoEncoder {
      config,
      info,
      d3d,
      converter,
      activate: Some(activate),
      transform: Some(transform),
      codec,
      _manager: manager,
      shared,
      event_thread_id: thread.thread().id(),
      thread: Some(thread),
      timeline: Timeline::default(),
    })
  }

  /// The adapter the device runs on, so the encoder is picked from the same GPU.
  fn adapter_luid(d3d: &D3dContext) -> DriverResult<LUID> {
    // SAFETY: plain queries on a live device.
    unsafe {
      let dxgi: IDXGIDevice = d3d.device.cast().map_err(|error| backend(format!("the D3D11 device is not a DXGI device: {error}")))?;
      let adapter = dxgi.GetAdapter().map_err(|error| backend(format!("IDXGIDevice::GetAdapter failed: {error}")))?;
      let description = adapter.GetDesc().map_err(|error| backend(format!("IDXGIAdapter::GetDesc failed: {error}")))?;
      Ok(description.AdapterLuid)
    }
  }

  struct Encoder {
    activate: IMFActivate,
    transform: IMFTransform,
    info: EncoderInfo,
  }

  /// The first hardware H.264 encoder MFT on adapter `luid`, activated.
  ///
  /// `MFTEnum2` with `MFT_ENUM_ADAPTER_LUID` returns only encoders of that adapter: an encoder
  /// on another GPU could not read the device's textures without a cross-adapter copy.
  ///
  /// TODO(mf-encoder-software-fallback): a machine without a hardware H.264 MFT on the capture
  /// adapter (no GPU encoder, a WARP device, a remote session without the GPU) gets no stream
  /// video. The Microsoft software MFT is synchronous and reads CPU NV12, so it needs a second
  /// submit loop; add it when a consumer needs video there, and report why in
  /// `EncoderInfo::fallback_reason`.
  /// TODO(mf-encoder-cross-adapter): a device on one adapter and the only encoder on another
  /// would need a shared texture with an `IDXGIKeyedMutex` (`notes/ref-capture-win-mac.md` §2.6).
  /// Add it when a multi-GPU host shows that case.
  fn hardware_h264_encoder(luid: LUID) -> DriverResult<Encoder> {
    let output = MFT_REGISTER_TYPE_INFO {
      guidMajorType: MFMediaType_Video,
      guidSubtype: MFVideoFormat_H264,
    };
    let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    // SAFETY: a new attribute store with one blob; MF allocates the activation array, and every
    // entry is taken and the array freed below.
    unsafe {
      let mut filter = None;
      MFCreateAttributes(&mut filter, 1).map_err(|error| backend(format!("MFCreateAttributes failed: {error}")))?;
      let filter = filter.ok_or_else(|| backend("MFCreateAttributes returned no attributes"))?;
      let luid_bytes = std::slice::from_raw_parts((&raw const luid).cast::<u8>(), std::mem::size_of::<LUID>());
      filter
        .SetBlob(&MFT_ENUM_ADAPTER_LUID, luid_bytes)
        .map_err(|error| backend(format!("setting the encoder adapter filter failed: {error}")))?;
      MFTEnum2(
        MFT_CATEGORY_VIDEO_ENCODER,
        MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
        None,
        Some(&output),
        &filter,
        &mut activates,
        &mut count,
      )
      .map_err(|error| backend(format!("MFTEnum2 failed: {error}")))?;
    }
    // SAFETY: `count` entries were allocated; each is taken once, then the array is freed.
    let entries = unsafe {
      let entries = (0..count as usize).filter_map(|index| (*activates.add(index)).take()).collect::<Vec<_>>();
      if !activates.is_null() {
        CoTaskMemFree(Some(activates as *const _));
      }
      entries
    };
    let Some(activate) = entries.into_iter().next() else {
      return Err(DriverError::unsupported("stream video encoding without a hardware H.264 encoder on the capture adapter"));
    };
    let name = allocated_string(&activate, &MFT_FRIENDLY_NAME_Attribute).unwrap_or_else(|| "h264".to_string());
    // The enumeration asked for hardware MFTs only; the flags the MFT registered confirm it, so
    // `hardware` reports what the MFT is, not what was asked for.
    // SAFETY: a plain attribute read on a live activation object.
    let flags = unsafe { activate.GetUINT32(&MF_TRANSFORM_FLAGS_Attribute) }.unwrap_or(0);
    let hardware = flags & MFT_ENUM_FLAG_HARDWARE.0 as u32 != 0;
    // SAFETY: a live activation object.
    let transform = unsafe { activate.ActivateObject::<IMFTransform>() }
      .map_err(|error| backend(format!("activating the H.264 encoder failed: {error}")))?;
    Ok(Encoder {
      activate,
      transform,
      info: EncoderInfo {
        name: format!("mediafoundation.{name}"),
        hardware,
        // Set by `open_on` from the MFT's answers to the settings. Only hardware MFTs are
        // opened; without one open fails instead of falling back to a software encoder
        // (TODO(mf-encoder-software-fallback)).
        fallback_reason: None,
      },
    })
  }

  fn allocated_string(attributes: &IMFAttributes, key: &GUID) -> Option<String> {
    let mut value = PWSTR::null();
    let mut length = 0u32;
    // SAFETY: MF allocates the string; it is freed after it is copied.
    unsafe {
      attributes.GetAllocatedString(key, &mut value, &mut length).ok()?;
      let text = value.to_string().ok();
      CoTaskMemFree(Some(value.0 as *const _));
      text
    }
  }

  fn pack(high: u32, low: u32) -> u64 {
    (u64::from(high) << 32) | u64::from(low)
  }

  fn video_type(subtype: &GUID, config: &VideoEncoderConfig) -> DriverResult<IMFMediaType> {
    // SAFETY: a new media type and plain attribute writes.
    unsafe {
      let media = MFCreateMediaType().map_err(|error| backend(format!("MFCreateMediaType failed: {error}")))?;
      let set = || -> windows::core::Result<()> {
        media.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        media.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        media.SetUINT64(&MF_MT_FRAME_SIZE, pack(config.size.width, config.size.height))?;
        media.SetUINT64(&MF_MT_FRAME_RATE, pack(config.frame_rate.get(), 1))?;
        media.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
        media.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        // The video processor writes BT.709 limited range (`Converter::processor`); the encoder
        // signals it in the VUI so decoders convert back with the same matrix.
        media.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        media.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        Ok(())
      };
      set().map_err(|error| backend(format!("building a media type failed: {error}")))?;
      Ok(media)
    }
  }

  fn h264_type(config: &VideoEncoderConfig) -> DriverResult<IMFMediaType> {
    let media = video_type(&MFVideoFormat_H264, config)?;
    // SAFETY: plain attribute writes.
    unsafe {
      media
        .SetUINT32(&MF_MT_AVG_BITRATE, config.target_bitrate_kbps.saturating_mul(1000))
        .and_then(|()| media.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32))
        .map_err(|error| backend(format!("building the H.264 type failed: {error}")))?;
    }
    Ok(media)
  }

  fn nv12_type(config: &VideoEncoderConfig) -> DriverResult<IMFMediaType> {
    video_type(&MFVideoFormat_NV12, config)
  }

  /// Latency, GOP and rate settings: low-latency mode, no B-frames, a key frame every
  /// `keyframe_interval_ms`, peak-constrained VBR at the target bitrate with 2x headroom for
  /// scene changes. Returns what the MFT answered to low-latency mode and to no B-frames.
  ///
  /// NOTICE(mf-encoder-codec-api): `ICodecAPI` properties are optional per encoder; a property
  /// the encoder refuses keeps its default, so each is set on its own and the encoder still
  /// opens. A refused low-latency mode or B-frame setting is reported in
  /// `EncoderInfo::fallback_reason` ([`fallback_reason`]); the others are ignored.
  /// No B-frames keeps latency down but is not load-bearing: `InFlight` keeps each NV12 target
  /// until the frame's own output, so frames stay intact if an MFT keeps B-frames. The NVIDIA MFT
  /// implements no `CODECAPI_AVEncMPVDefaultBPictureCount` (`IsSupported` and `GetValue` return
  /// `E_NOTIMPL`, `SetValue` `E_INVALIDARG`, at every configuration step; live probe on
  /// luoling-windows-11, 2026-12-25), yet in low-latency mode it returns frames in submission
  /// order (`ffprobe` `has_b_frames=0`, `docs/ai/references/driver/2026-12-24-windows-capture-stream.md`).
  ///
  /// TODO(mf-encoder-b-frame-chunks): an MFT that does keep B-frames returns chunks in decoding
  /// order, and `EncodedChunk` carries no decode time, so a muxer or a WebCodecs decoder would see
  /// presentation times going backwards. Add a decode time to the chunk contract when such an MFT
  /// is seen; no encoder AUV runs on produces B-frames today.
  fn configure_encoder(codec: &ICodecAPI, config: &VideoEncoderConfig) -> EncoderSettings {
    let bitrate = config.target_bitrate_kbps.saturating_mul(1000);
    // SAFETY: plain property writes and reads on a live encoder before streaming starts.
    unsafe {
      let low_latency = PropertyAnswer {
        supported: supports(codec, &CODECAPI_AVLowLatencyMode),
        set: codec.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(true)).map_err(|error| error.to_string()),
        read_back: codec.GetValue(&CODECAPI_AVLowLatencyMode).ok().and_then(|value| bool::try_from(&value).ok()),
      };
      let b_frames_off = PropertyAnswer {
        supported: supports(codec, &CODECAPI_AVEncMPVDefaultBPictureCount),
        set: codec.SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount, &VARIANT::from(0u32)).map_err(|error| error.to_string()),
        read_back: codec.GetValue(&CODECAPI_AVEncMPVDefaultBPictureCount).ok().and_then(|value| u32::try_from(&value).ok()),
      };
      let _ = codec.SetValue(&CODECAPI_AVEncMPVGOPSize, &VARIANT::from(config.keyframe_interval_frames()));
      let _ = codec.SetValue(&CODECAPI_AVEncCommonRateControlMode, &VARIANT::from(eAVEncCommonRateControlMode_PeakConstrainedVBR.0 as u32));
      let _ = codec.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(bitrate));
      let _ = codec.SetValue(&CODECAPI_AVEncCommonMaxBitRate, &VARIANT::from(bitrate.saturating_mul(2)));
      EncoderSettings {
        low_latency,
        b_frames_off,
      }
    }
  }

  /// Whether the MFT supports codec property `api`.
  ///
  /// NOTICE: `ICodecAPI::IsSupported` answers S_OK or S_FALSE, and windows-rs' wrapper maps both
  /// to `Ok` (`HRESULT::ok` accepts every success code), so the vtable entry is called to tell
  /// them apart.
  fn supports(codec: &ICodecAPI, api: &GUID) -> bool {
    // SAFETY: a plain query on a live codec API with a valid GUID pointer.
    unsafe { (Interface::vtable(codec).IsSupported)(Interface::as_raw(codec), api) == windows::core::HRESULT(0) }
  }

  /// The largest encoded frame an output buffer must hold when the MFT asks for caller-owned
  /// output samples: one uncompressed NV12 picture, which an H.264 frame does not exceed.
  fn max_output_bytes(config: &VideoEncoderConfig) -> u32 {
    let pixels = u64::from(config.size.width) * u64::from(config.size.height);
    (pixels * 3 / 2).min(u64::from(u32::MAX)) as u32
  }

  /// The Annex B SPS and PPS the encoder reports on its output type, if any.
  fn sequence_header(transform: &IMFTransform) -> Vec<u8> {
    // SAFETY: reads a blob attribute of the live output type into a buffer of its size.
    unsafe {
      let Ok(media) = transform.GetOutputCurrentType(0) else {
        return Vec::new();
      };
      let Ok(size) = media.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) else {
        return Vec::new();
      };
      let mut header = vec![0u8; size as usize];
      if media.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut header, None).is_err() {
        return Vec::new();
      }
      header
    }
  }

  /// Encoder state shared by the submitting thread and the event thread.
  struct Shared {
    sink: Arc<dyn EncodedSink>,
    state: Mutex<State>,
    changed: Condvar,
  }

  #[derive(Default)]
  struct State {
    /// `METransformNeedInput` events not answered with a frame yet.
    needs_input: u32,
    in_flight: InFlight,
    drained: bool,
    /// The event thread stopped (shutdown or a failed event read).
    stopped: bool,
  }

  /// The event thread's handles on the encoder.
  struct EventSource {
    transform: IMFTransform,
    events: IMFMediaEventGenerator,
    max_output_bytes: u32,
  }

  // SAFETY: asynchronous MFTs are free-threaded: `ProcessInput` on the submitting thread and
  // events and `ProcessOutput` on another thread is their documented use
  // (`https://learn.microsoft.com/windows/win32/medfound/asynchronous-mfts`).
  unsafe impl Send for EventSource {}

  /// Reads encoder events until the drain completes or the MFT shuts down.
  fn run_events(source: &EventSource, shared: &Shared) {
    // The event thread joins the MTA itself instead of relying on the process-wide implicit MTA
    // (`keep_mta_alive`), so its MF calls have an apartment even if this module is reached
    // without the WGC device path.
    let _com = crate::com::init_com();
    let mut sequence_header = sequence_header(&source.transform);
    // A caller-owned output sample, reused across outputs when the MFT does not provide its own.
    let mut output_sample = None;
    loop {
      // SAFETY: a blocking read on a live generator; `Shutdown` ends it with MF_E_SHUTDOWN.
      let event = match unsafe { source.events.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0)) } {
        Ok(event) => event,
        Err(error) => {
          if error.code() != MF_E_SHUTDOWN {
            shared.sink.failed(backend(format!("reading encoder events failed: {error}")));
          }
          break;
        }
      };
      // SAFETY: a live event.
      let Ok(kind) = (unsafe { event.GetType() }) else {
        continue;
      };
      let kind = kind as i32;
      if kind == METransformNeedInput.0 {
        lock(&shared.state).needs_input += 1;
        shared.changed.notify_all();
      } else if kind == METransformHaveOutput.0 {
        if let Err(message) = take_output(source, shared, &mut sequence_header, &mut output_sample) {
          shared.sink.failed(backend(message));
        }
      } else if kind == METransformDrainComplete.0 {
        lock(&shared.state).drained = true;
        shared.changed.notify_all();
        break;
      } else if kind == MEError.0 {
        // NOTICE: an asynchronous MFT reports a fatal failure (for example a removed device or a
        // lost hardware session) as `MEError` and then sends nothing more. Without this branch
        // the thread blocks in `GetEvent` forever, `stopped` is never set, and every later
        // `encode` waits the full `INPUT_WAIT` before failing. See
        // https://learn.microsoft.com/en-us/windows/win32/medfound/asynchronous-mfts
        // SAFETY: a live event.
        let status = unsafe { event.GetStatus() }.map_or_else(|error| error.to_string(), |status| format!("{status:?}"));
        shared.sink.failed(backend(format!("the encoder reported an error: {status}")));
        break;
      }
    }
    lock(&shared.state).stopped = true;
    shared.changed.notify_all();
  }

  /// A caller-owned output sample with one memory buffer of `bytes`, emptied for reuse.
  ///
  /// A reused sample also drops the attributes of its previous frame. An MFT sets
  /// `MFSampleExtension_CleanPoint` on a key frame but need not write it on a later delta frame,
  /// so a kept flag would report that delta frame as a key frame.
  pub(super) fn output_sample_of(cached: &mut Option<(IMFSample, IMFMediaBuffer)>, bytes: u32) -> Result<IMFSample, String> {
    if let Some((sample, buffer)) = cached
      // SAFETY: a plain query on a live buffer.
      && unsafe { buffer.GetMaxLength() }.is_ok_and(|length| length >= bytes)
    {
      // SAFETY: a live sample and buffer this thread owns; the MFT writes from the start.
      unsafe {
        sample.DeleteAllItems().map_err(|error| error.to_string())?;
        buffer.SetCurrentLength(0).map_err(|error| error.to_string())?;
      }
      return Ok(sample.clone());
    }
    // SAFETY: a new sample with one new memory buffer.
    let (sample, buffer) = unsafe {
      let sample = MFCreateSample().map_err(|error| error.to_string())?;
      let buffer = MFCreateMemoryBuffer(bytes).map_err(|error| error.to_string())?;
      sample.AddBuffer(&buffer).map_err(|error| error.to_string())?;
      (sample, buffer)
    };
    *cached = Some((sample.clone(), buffer));
    Ok(sample)
  }

  /// Reads one encoded frame and hands it to the sink.
  fn take_output(
    source: &EventSource,
    shared: &Shared,
    sequence_header: &mut Vec<u8>,
    cached_sample: &mut Option<(IMFSample, IMFMediaBuffer)>,
  ) -> Result<(), String> {
    let transform = &source.transform;
    // SAFETY: the stream info of a live transform.
    let info = unsafe { transform.GetOutputStreamInfo(0) }.map_err(|error| format!("reading the encoder output info failed: {error}"))?;
    let provides = info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32 != 0;
    let mut buffer = MFT_OUTPUT_DATA_BUFFER::default();
    if !provides {
      let bytes = if info.cbSize > 0 {
        info.cbSize
      } else {
        source.max_output_bytes
      };
      buffer.pSample = std::mem::ManuallyDrop::new(Some(output_sample_of(cached_sample, bytes)?));
    }
    let mut status = 0u32;
    // SAFETY: one output buffer for stream 0; the sample and events it returns are taken below.
    let result = unsafe { transform.ProcessOutput(0, std::slice::from_mut(&mut buffer), &mut status) };
    let encoded_time_ns = host_monotonic_ns();
    // SAFETY: each ManuallyDrop field is taken exactly once.
    let sample = unsafe { std::mem::ManuallyDrop::take(&mut buffer.pSample) };
    drop(unsafe { std::mem::ManuallyDrop::take(&mut buffer.pEvents) });
    match result {
      Ok(()) => {}
      Err(error) if error.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
        // The encoder renegotiates its output type (it may carry new parameter sets).
        // SAFETY: accept the type the encoder proposes on a live transform.
        unsafe {
          let media = transform.GetOutputAvailableType(0, 0).map_err(|error| error.to_string())?;
          transform.SetOutputType(0, &media, 0).map_err(|error| error.to_string())?;
        }
        *sequence_header = self::sequence_header(transform);
        return Ok(());
      }
      Err(error) => return Err(format!("reading encoded output failed: {error}")),
    }
    let Some(sample) = sample else {
      return Ok(());
    };
    // SAFETY: reads the time, the clean-point flag and the bytes of a live output sample.
    let (sample_time, key, data) = unsafe {
      let sample_time = sample.GetSampleTime().map_err(|error| format!("encoded output had no time: {error}"))?;
      let key = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
      let contiguous = sample.ConvertToContiguousBuffer().map_err(|error| error.to_string())?;
      let mut bytes = std::ptr::null_mut();
      let mut length = 0u32;
      contiguous.Lock(&mut bytes, None, Some(&mut length)).map_err(|error| error.to_string())?;
      let data = std::slice::from_raw_parts(bytes, length as usize).to_vec();
      let _ = contiguous.Unlock();
      (sample_time, key, data)
    };
    let completed = lock(&shared.state).in_flight.complete(sample_time);
    if completed.dropped > 0 {
      shared.sink.failed(backend(format!("the encoder returned no output for {} frame(s)", completed.dropped)));
    }
    let Some(time) = completed.time else {
      return Err(format!("the encoder returned a frame at {sample_time} that was not submitted"));
    };
    let data = if key {
      auv_video::h264::prepend_parameter_sets(data, sequence_header)
    } else {
      data
    };
    shared.sink.chunk(EncodedChunk {
      key,
      data,
      time,
      encoded_time_ns,
    });
    Ok(())
  }

  /// BGRA to NV12 at the coded size on the D3D11 video processor.
  ///
  /// Every call on `video_context` (the immediate context's video interface) runs under
  /// `D3dContext::context`'s mutex, like every other immediate-context call in this crate. The
  /// device-level `Create*` calls are free-threaded and run without it.
  struct Converter {
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    /// The processor for the current input size; rebuilt when a resized window changes it.
    processor: Option<Processor>,
    /// NV12 textures with their output views. At most [`MAX_IN_FLIGHT`].
    targets: Vec<Target>,
  }

  struct Processor {
    input_size: (u32, u32),
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    /// Input views of the stream textures read so far, newest last. A view keeps its texture
    /// alive, so a cached texture's address cannot be reused by a new one.
    input_views: Vec<(ID3D11Texture2D, ID3D11VideoProcessorInputView)>,
  }

  struct Target {
    texture: ID3D11Texture2D,
    view: ID3D11VideoProcessorOutputView,
  }

  impl Converter {
    fn new(d3d: &D3dContext) -> DriverResult<Self> {
      let video_device: ID3D11VideoDevice =
        d3d.device.cast().map_err(|error| backend(format!("the D3D11 device has no video support: {error}")))?;
      let video_context: ID3D11VideoContext =
        lock(&d3d.context).cast().map_err(|error| backend(format!("the D3D11 context has no video support: {error}")))?;
      Ok(Self {
        video_device,
        video_context,
        processor: None,
        targets: Vec::new(),
      })
    }

    /// The processor for frames of `input` size, built on first use and after a resize.
    fn processor(&mut self, d3d: &D3dContext, input: (u32, u32), output: (u32, u32), fps: u32) -> DriverResult<&mut Processor> {
      if self.processor.as_ref().is_some_and(|processor| processor.input_size == input) {
        return Ok(self.processor.as_mut().expect("the processor was just checked"));
      }
      let rate = DXGI_RATIONAL {
        Numerator: fps.max(1),
        Denominator: 1,
      };
      let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
        InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
        InputFrameRate: rate,
        InputWidth: input.0,
        InputHeight: input.1,
        OutputFrameRate: rate,
        OutputWidth: output.0,
        OutputHeight: output.1,
        Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
      };
      // SAFETY: a valid description on a device with video support.
      let (enumerator, processor) = unsafe {
        let enumerator = self
          .video_device
          .CreateVideoProcessorEnumerator(&content)
          .map_err(|error| backend(format!("CreateVideoProcessorEnumerator failed: {error}")))?;
        let processor = self
          .video_device
          .CreateVideoProcessor(&enumerator, 0)
          .map_err(|error| backend(format!("CreateVideoProcessor failed: {error}")))?;
        (enumerator, processor)
      };
      // Scale the whole frame onto the whole coded picture; no driver "enhancements".
      let source = RECT {
        left: 0,
        top: 0,
        right: input.0 as i32,
        bottom: input.1 as i32,
      };
      let target = RECT {
        left: 0,
        top: 0,
        right: output.0 as i32,
        bottom: output.1 as i32,
      };
      let context = lock(&d3d.context);
      // SAFETY: plain processor state on a live processor; the context mutex is held.
      unsafe {
        self.video_context.VideoProcessorSetStreamFrameFormat(&processor, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
        self.video_context.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&source));
        self.video_context.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&target));
        self.video_context.VideoProcessorSetOutputTargetRect(&processor, true, Some(&target));
        self.video_context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
        if let Ok(video_context) = self.video_context.cast::<ID3D11VideoContext1>() {
          video_context.VideoProcessorSetStreamColorSpace1(&processor, 0, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
          video_context.VideoProcessorSetOutputColorSpace1(&processor, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709);
        }
      }
      drop(context);
      // Output views belong to an enumerator; the targets of the old one are rebuilt. A frame
      // still in flight keeps its NV12 texture alive through its MF sample's buffer, and its
      // stale target index only keeps a new target of that index out of reuse until it returns.
      self.targets.clear();
      Ok(self.processor.insert(Processor {
        input_size: input,
        enumerator,
        processor,
        input_views: Vec::new(),
      }))
    }

    /// An NV12 target the encoder no longer reads.
    fn target(&mut self, d3d: &D3dContext, size: (u32, u32), in_flight: &InFlight) -> DriverResult<usize> {
      if let Some(index) = (0..self.targets.len()).find(|&index| !in_flight.holds_target(index)) {
        return Ok(index);
      }
      // `encode` refuses a frame while `MAX_IN_FLIGHT` frames are held, so a free index exists
      // below the bound.
      debug_assert!(self.targets.len() < MAX_IN_FLIGHT);
      let enumerator = &self.processor.as_ref().expect("a processor exists before targets are taken").enumerator;
      let description = D3D11_TEXTURE2D_DESC {
        Width: size.0,
        Height: size.1,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_NV12,
        SampleDesc: DXGI_SAMPLE_DESC {
          Count: 1,
          Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
      };
      let output = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
        ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
        Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
          Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
        },
      };
      let mut texture = None;
      let mut view = None;
      // SAFETY: valid descriptions on a free-threaded device; writable out parameters.
      unsafe {
        d3d
          .device
          .CreateTexture2D(&description, None, Some(&mut texture))
          .map_err(|error| backend(format!("creating an NV12 texture failed: {error}")))?;
        let texture = texture.as_ref().ok_or_else(|| backend("CreateTexture2D returned no texture"))?;
        self
          .video_device
          .CreateVideoProcessorOutputView(texture, enumerator, &output, Some(&mut view))
          .map_err(|error| backend(format!("CreateVideoProcessorOutputView failed: {error}")))?;
      }
      self.targets.push(Target {
        texture: texture.ok_or_else(|| backend("CreateTexture2D returned no texture"))?,
        view: view.ok_or_else(|| backend("CreateVideoProcessorOutputView returned no view"))?,
      });
      Ok(self.targets.len() - 1)
    }

    /// Queues the blit of `source` into target `index`. The GPU runs it in order with the
    /// stream's copies and the encoder's reads on the same device.
    fn convert(&mut self, d3d: &D3dContext, source: &ID3D11Texture2D, index: usize) -> DriverResult<()> {
      let processor = self.processor.as_mut().expect("a processor exists before a conversion");
      let cached = processor.input_views.iter().position(|(texture, _)| texture == source);
      let input = match cached {
        Some(position) => processor.input_views[position].1.clone(),
        None => {
          let description = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
              Texture2D: D3D11_TEX2D_VPIV {
                MipSlice: 0,
                ArraySlice: 0,
              },
            },
          };
          let mut view = None;
          // SAFETY: a live texture of this device and a matching view description.
          unsafe { self.video_device.CreateVideoProcessorInputView(source, &processor.enumerator, &description, Some(&mut view)) }
            .map_err(|error| backend(format!("CreateVideoProcessorInputView failed: {error}")))?;
          let view = view.ok_or_else(|| backend("CreateVideoProcessorInputView returned no view"))?;
          if processor.input_views.len() >= INPUT_VIEWS {
            processor.input_views.remove(0);
          }
          processor.input_views.push((source.clone(), view.clone()));
          view
        }
      };
      let streams = [D3D11_VIDEO_PROCESSOR_STREAM {
        Enable: true.into(),
        pInputSurface: std::mem::ManuallyDrop::new(Some(input)),
        ..Default::default()
      }];
      let context = lock(&d3d.context);
      // SAFETY: live processor and views; the context mutex is held.
      let result = unsafe { self.video_context.VideoProcessorBlt(&processor.processor, &self.targets[index].view, 0, &streams) };
      drop(context);
      let [mut stream] = streams;
      // SAFETY: the view reference moved into the ManuallyDrop above is released once here.
      unsafe { std::mem::ManuallyDrop::drop(&mut stream.pInputSurface) };
      result.map_err(|error| backend(format!("VideoProcessorBlt failed: {error}")))
    }
  }

  /// An open Media Foundation encoder. Dropping it finishes the encoder.
  pub(crate) struct MfVideoEncoder {
    config: VideoEncoderConfig,
    info: EncoderInfo,
    d3d: Arc<D3dContext>,
    converter: Converter,
    activate: Option<IMFActivate>,
    transform: Option<IMFTransform>,
    codec: Option<ICodecAPI>,
    _manager: IMFDXGIDeviceManager,
    shared: Arc<Shared>,
    event_thread_id: ThreadId,
    thread: Option<JoinHandle<()>>,
    timeline: Timeline,
  }

  // SAFETY: the D3D11 video interfaces are used under the device's multithread protection and
  // the context mutex (`Converter`); the asynchronous MFT, its activation object and its codec
  // API are free-threaded; the rest is owned or behind `Shared`'s mutex.
  unsafe impl Send for MfVideoEncoder {}

  impl MfVideoEncoder {
    /// Waits until the encoder asks for input and takes that request.
    fn take_input_request(&self) -> DriverResult<()> {
      let mut state = lock(&self.shared.state);
      let deadline = Instant::now() + INPUT_WAIT;
      while state.needs_input == 0 {
        if state.stopped {
          return Err(backend("encoding a frame failed: the encoder stopped"));
        }
        let now = Instant::now();
        if now >= deadline {
          return Err(backend(format!("encoding a frame failed: the encoder asked for no input within {} ms", INPUT_WAIT.as_millis())));
        }
        state = self.shared.changed.wait_timeout(state, deadline - now).unwrap_or_else(|poisoned| poisoned.into_inner()).0;
      }
      state.needs_input -= 1;
      Ok(())
    }

    /// The encoder's codec API, for settings read-back in tests.
    #[cfg(test)]
    pub(crate) fn codec_api(&self) -> Option<&ICodecAPI> {
      self.codec.as_ref()
    }
  }

  impl VideoEncoder for MfVideoEncoder {
    fn info(&self) -> &EncoderInfo {
      &self.info
    }

    fn encode(&mut self, frame: &StreamFrame, key_frame: KeyFrame) -> DriverResult<()> {
      let Some(transform) = self.transform.clone() else {
        return Err(backend("encoding a frame failed: the video encoder is finished"));
      };
      let Some(FrameTexture {
        texture: source,
        size: input_size,
        device,
      }) = frame_texture(frame.pixels.as_ref())
      else {
        return Err(DriverError::unsupported("encoding frames that are not Windows.Graphics.Capture stream frames"));
      };
      // TODO(mf-encoder-device-reset): after a device loss (`reset_d3d_context`) streams copy into
      // a new device; this encoder stays on the old one and refuses their frames. The Runner then
      // fails the encoder; reopening it on the new device follows when device loss is seen live.
      if !Arc::ptr_eq(&device, &self.d3d) {
        return Err(backend("encoding a frame failed: the frame is on another D3D11 device than the encoder"));
      }
      let coded_size = (self.config.size.width, self.config.size.height);
      self.converter.processor(&self.d3d, input_size, coded_size, self.config.frame_rate.get())?;
      let index = {
        let state = lock(&self.shared.state);
        if state.in_flight.is_full() {
          return Err(backend(format!("encoding a frame failed: the encoder still holds {} frames", state.in_flight.len())));
        }
        self.converter.target(&self.d3d, coded_size, &state.in_flight)?
      };
      self.converter.convert(&self.d3d, &source, index)?;
      let sample_time = self.timeline.sample_time(&frame.time);
      let target = &self.converter.targets[index].texture;
      // SAFETY: a sample whose one buffer wraps the NV12 texture; MF keeps its own reference.
      let sample = unsafe {
        let build = || -> windows::core::Result<IMFSample> {
          let buffer = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, target, 0, false)?;
          let two_d: IMF2DBuffer = buffer.cast()?;
          buffer.SetCurrentLength(two_d.GetContiguousLength()?)?;
          let sample = MFCreateSample()?;
          sample.AddBuffer(&buffer)?;
          sample.SetSampleTime(sample_time)?;
          sample.SetSampleDuration(sample_duration_hns(&self.config))?;
          Ok(sample)
        };
        build().map_err(|error| backend(format!("wrapping the NV12 texture failed: {error}")))?
      };
      self.take_input_request()?;
      lock(&self.shared.state).in_flight.submit(sample_time, frame.time, index);
      if key_frame == KeyFrame::Force
        && let Some(codec) = &self.codec
      {
        // SAFETY: a property write on a live encoder; it applies to the next input.
        let _ = unsafe { codec.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &VARIANT::from(1u32)) };
      }
      // SAFETY: the encoder asked for input; the sample's texture is on its device.
      if let Err(error) = unsafe { transform.ProcessInput(0, &sample, 0) } {
        let mut state = lock(&self.shared.state);
        state.in_flight.cancel(sample_time);
        // NOTICE: a refused sample does not answer the MFT's `METransformNeedInput`, and the MFT
        // sends no new one for a request that is still open. Taking the request anyway left
        // `needs_input` at 0, so every later `encode` timed out. Give it back unless the MFT is
        // shut down or says it accepts no input.
        if error.code() != MF_E_SHUTDOWN && error.code() != MF_E_NOTACCEPTING {
          state.needs_input += 1;
        }
        return Err(backend(format!("the encoder refused the frame: {error}")));
      }
      Ok(())
    }

    fn finish(&mut self) -> DriverResult<()> {
      let Some(transform) = self.transform.take() else {
        return Ok(());
      };
      // SAFETY: end-of-stream and drain on a streaming transform; the drained encoder returns
      // every queued frame before `METransformDrainComplete`.
      let drained = unsafe {
        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0).and_then(|()| transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0))
      };
      // NOTICE: a sink that drops the last owner of this encoder runs `finish` on the event
      // thread itself. That thread cannot wait for its own drain event or join itself, so it
      // only shuts the MFT down; the thread then sees MF_E_SHUTDOWN and ends on its own.
      let on_event_thread = std::thread::current().id() == self.event_thread_id;
      if drained.is_ok() && !on_event_thread {
        let mut state = lock(&self.shared.state);
        let deadline = Instant::now() + DRAIN_WAIT;
        while !state.drained && !state.stopped {
          let now = Instant::now();
          if now >= deadline {
            break;
          }
          state = self.shared.changed.wait_timeout(state, deadline - now).unwrap_or_else(|poisoned| poisoned.into_inner()).0;
        }
      }
      // SAFETY: stop streaming and shut the MFT down; shutdown ends a blocked event read. The
      // activation object then releases the MFT it created.
      let _ = unsafe { transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0) };
      shut_down(self.activate.take().as_ref(), &transform);
      if let Some(thread) = self.thread.take()
        && !on_event_thread
      {
        let _ = thread.join();
      }
      lock(&self.shared.state).in_flight.clear();
      drained.map_err(|error| backend(format!("draining the encoder failed: {error}")))
    }
  }

  impl Drop for MfVideoEncoder {
    fn drop(&mut self) {
      let _ = self.finish();
    }
  }

  /// Shuts an MFT down and lets its activation object release it. Shutdown also ends a blocked
  /// event read with MF_E_SHUTDOWN.
  fn shut_down(activate: Option<&IMFActivate>, transform: &IMFTransform) {
    // SAFETY: shutdown calls on a live transform and activation object.
    unsafe {
      if let Ok(shutdown) = transform.cast::<IMFShutdown>() {
        let _ = shutdown.Shutdown();
      }
      if let Some(activate) = activate {
        let _ = activate.ShutdownObject();
      }
    }
  }

  /// An activated MFT that `open_on` has not handed to an encoder yet.
  ///
  /// NOTICE: hardware encoders hold a limited number of sessions (a few on consumer NVIDIA
  /// GPUs). Without this guard a failed open, for example an input type the MFT refuses, leaked
  /// one session until the process exited, and repeated failed opens used all of them.
  struct ShutdownOnError(Option<(IMFActivate, IMFTransform)>);

  impl Drop for ShutdownOnError {
    fn drop(&mut self) {
      if let Some((activate, transform)) = self.0.take() {
        shut_down(Some(&activate), &transform);
      }
    }
  }
}

#[cfg(test)]
#[path = "video_encoder_test.rs"]
mod tests;
