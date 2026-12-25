//! H.264 encoding of capture stream frames with NVENC.
//!
//! `libcuda.so.1` and `libnvidia-encode.so.1` come with the NVIDIA driver and
//! are opened at run time, so AUV builds and runs without them; a host
//! without them (or without an NVIDIA GPU) gets `DriverError::Unsupported`.
//! Native encoders only, no FFmpeg. The session runs synchronously on the
//! caller's thread (the Runner's per-stream encoder thread): NVENC's
//! asynchronous mode is Windows-only, and without B-frames every picture is
//! complete when `nvEncEncodePicture` returns.
//!
//! Frames reach NVENC as RGBA (`NV_ENC_BUFFER_FORMAT_ABGR`, R in the lowest
//! byte) in an NVENC-owned input buffer; NVENC converts to YUV 4:2:0 itself.
//!
//! TODO(linux-nvenc-zero-copy): a DMA-BUF frame is copied into a GL texture
//! on the GPU, read back to the CPU at the coded size, and uploaded again
//! (GPU -> CPU -> GPU; one 8 MB round trip per 1080p frame). Sunshine
//! registers the frame's GL texture with CUDA instead
//! (`cuGraphicsGLRegisterImage` + `cuMemcpy2DAsync` into an NVENC CUDA
//! input, `src/platform/linux/cuda.cpp`) or renders NV12 into an exported
//! VA surface for VAAPI (`vaapi.cpp`). That needs the GL context and CUDA
//! on one thread, or CUDA-GL interop across the stream worker and the
//! encoder thread; deferred until the round trip shows up in encode
//! latency (on a hybrid-GPU host an Intel DMA-BUF does not import into
//! CUDA at all, Sunshine `pipewire.cpp:756-761`).
//!
//! Hosts without NVENC (no NVIDIA GPU, or the GNOME VM) fall back to the
//! openh264 software encoder ([`super::openh264::fall_back`]), which reports
//! this module's error as `EncoderInfo::fallback_reason`. VA-API for Intel
//! and AMD GPUs stays a candidate (TODO(linux-vaapi-encoder) in `driver.rs`).

use std::ffi::{CStr, c_char, c_int, c_uint, c_void};
use std::ptr::null_mut;
use std::sync::Arc;

use auv_driver_common::error::{DriverError, DriverResult};
use auv_driver_common::geometry::PixelSize;
use auv_driver_common::{
  EncodedChunk, EncodedSink, EncoderInfo, KeyFrame, StreamFrame, VideoCodec, VideoEncoder, VideoEncoderConfig, host_monotonic_ns,
};
use libloading::Library;

use super::dl::symbol;
use super::nvenc_sys as sys;
use crate::error::backend;

const CUDA_SUCCESS: c_int = 0;
/// `CUDA_ERROR_NO_DEVICE` (`cuda.h`): the driver is installed but no GPU.
const CUDA_ERROR_NO_DEVICE: c_int = 100;

type CuDevice = c_int;
type CuContext = *mut c_void;

/// The CUDA driver API calls NVENC's CUDA device mode needs.
struct Cuda {
  device_get: unsafe extern "C" fn(*mut CuDevice, c_int) -> c_int,
  device_get_name: unsafe extern "C" fn(*mut c_char, c_int, CuDevice) -> c_int,
  context_create: unsafe extern "C" fn(*mut CuContext, c_uint, CuDevice) -> c_int,
  context_destroy: unsafe extern "C" fn(CuContext) -> c_int,
  context_push: unsafe extern "C" fn(CuContext) -> c_int,
  context_pop: unsafe extern "C" fn(*mut CuContext) -> c_int,
  // Last: the function pointers above come from it.
  _library: Library,
}

/// Opens a driver library, or reports NVENC as unsupported on this host.
/// `unsupported` names the missing piece (`DriverError::Unsupported` takes a
/// static operation, so the loader's own message is not kept).
fn open_library(name: &str, unsupported: &'static str) -> DriverResult<Library> {
  // SAFETY: NVIDIA driver libraries have no initialisers with preconditions.
  unsafe { Library::new(name) }.map_err(|_| DriverError::unsupported(unsupported))
}

impl Cuda {
  fn open() -> DriverResult<Self> {
    let library = open_library("libcuda.so.1", "NVENC video encoding without the NVIDIA CUDA driver library (libcuda.so.1)")?;
    // SAFETY: signatures from `cuda.h`; `library` outlives them in `Self`.
    let cuda = unsafe {
      let init = symbol::<unsafe extern "C" fn(c_uint) -> c_int>(&library, "cuInit")?;
      let status = init(0);
      if status == CUDA_ERROR_NO_DEVICE {
        return Err(DriverError::unsupported("NVENC video encoding without an NVIDIA GPU"));
      }
      cuda_check(status, "cuInit")?;
      Self {
        device_get: symbol(&library, "cuDeviceGet")?,
        device_get_name: symbol(&library, "cuDeviceGetName")?,
        context_create: symbol(&library, "cuCtxCreate_v2")?,
        context_destroy: symbol(&library, "cuCtxDestroy_v2")?,
        context_push: symbol(&library, "cuCtxPushCurrent_v2")?,
        context_pop: symbol(&library, "cuCtxPopCurrent_v2")?,
        _library: library,
      }
    };
    Ok(cuda)
  }
}

fn cuda_check(status: c_int, what: &str) -> DriverResult<()> {
  if status == CUDA_SUCCESS {
    Ok(())
  } else {
    Err(backend(format!("{what} failed with CUDA error {status}")))
  }
}

/// A CUDA context, current on no thread between calls.
struct CudaContext {
  context: CuContext,
  device_name: String,
  cuda: Cuda,
}

impl CudaContext {
  /// Creates a context on the first CUDA device.
  ///
  /// TODO(linux-nvenc-device-choice): a host with several NVIDIA GPUs
  /// encodes on device 0. Pick the GPU that renders the stream once a
  /// multi-GPU host is a target (the original branch read an undocumented
  /// `AUV_NVENC_CUDA_DEVICE`).
  fn create(cuda: Cuda) -> DriverResult<Self> {
    let mut device = 0;
    // SAFETY: out-pointer to a local.
    cuda_check(unsafe { (cuda.device_get)(&mut device, 0) }, "cuDeviceGet")?;
    let mut name = [0 as c_char; 128];
    // SAFETY: `name` has room for 128 bytes including the terminator.
    let device_name = if unsafe { (cuda.device_get_name)(name.as_mut_ptr(), name.len() as c_int, device) } == CUDA_SUCCESS {
      // SAFETY: CUDA wrote a NUL-terminated string into `name`.
      unsafe { CStr::from_ptr(name.as_ptr()) }.to_string_lossy().into_owned()
    } else {
      "cuda:0".to_string()
    };
    let mut context = null_mut();
    // SAFETY: out-pointer to a local; flags 0 is the default scheduling.
    cuda_check(unsafe { (cuda.context_create)(&mut context, 0, device) }, "cuCtxCreate")?;
    let created = Self {
      context,
      device_name,
      cuda,
    };
    // `cuCtxCreate` made the context current on this thread; every later
    // call pushes it, so leave no context behind here.
    created.pop();
    Ok(created)
  }

  fn push(&self) -> DriverResult<()> {
    // SAFETY: the context is alive until `Drop`.
    cuda_check(unsafe { (self.cuda.context_push)(self.context) }, "cuCtxPushCurrent")
  }

  fn pop(&self) {
    let mut popped = null_mut();
    // SAFETY: out-pointer to a local.
    unsafe { (self.cuda.context_pop)(&mut popped) };
  }
}

impl Drop for CudaContext {
  fn drop(&mut self) {
    // SAFETY: created in `create`, destroyed once; NVENC was torn down first.
    unsafe { (self.cuda.context_destroy)(self.context) };
  }
}

/// NVENC's entry points, filled by `NvEncodeAPICreateInstance`.
struct Nvenc {
  api: sys::NV_ENCODE_API_FUNCTION_LIST,
  // Last: the entry points above come from it.
  _library: Library,
}

impl Nvenc {
  fn open() -> DriverResult<Self> {
    let library = open_library("libnvidia-encode.so.1", "NVENC video encoding without the NVIDIA encoder library (libnvidia-encode.so.1)")?;
    // SAFETY: signatures from `nvEncodeAPI.h`.
    let (max_version, create_instance) = unsafe {
      (
        symbol::<unsafe extern "C" fn(*mut u32) -> sys::NVENCSTATUS>(&library, "NvEncodeAPIGetMaxSupportedVersion")?,
        symbol::<unsafe extern "C" fn(*mut sys::NV_ENCODE_API_FUNCTION_LIST) -> sys::NVENCSTATUS>(&library, "NvEncodeAPICreateInstance")?,
      )
    };
    let mut supported = 0;
    // SAFETY: out-pointer to a local.
    nvenc_check(unsafe { max_version(&mut supported) }, "NvEncodeAPIGetMaxSupportedVersion")?;
    if !driver_supports_api(supported) {
      return Err(DriverError::unsupported("NVENC video encoding with an NVIDIA driver older than NVENC API 12.1 (driver 530)"));
    }
    let mut api: sys::NV_ENCODE_API_FUNCTION_LIST = sys::zeroed();
    api.version = sys::NV_ENCODE_API_FUNCTION_LIST_VER;
    // SAFETY: `api` is a valid function list of this API version.
    nvenc_check(unsafe { create_instance(&mut api) }, "NvEncodeAPICreateInstance")?;
    Ok(Self {
      api,
      _library: library,
    })
  }
}

/// Whether a driver that reports `supported` (`major << 4 | minor`, as
/// `NvEncodeAPIGetMaxSupportedVersion` packs it) accepts this API version.
fn driver_supports_api(supported: u32) -> bool {
  (supported >> 4, supported & 0xf) >= (sys::NVENCAPI_MAJOR_VERSION, sys::NVENCAPI_MINOR_VERSION)
}

fn nvenc_check(status: sys::NVENCSTATUS, what: &str) -> DriverResult<()> {
  if status == sys::NV_ENC_SUCCESS {
    Ok(())
  } else {
    Err(backend(format!("{what} failed with NVENCSTATUS {status}")))
  }
}

/// VBV buffer of about one frame at the target bitrate: low-latency CBR keeps
/// every frame near the average size instead of bursting on key frames
/// (NVENC Video Encoder API Programming Guide, "Recommended NVENC settings",
/// low-latency use cases).
fn vbv_buffer_bits(target_bitrate_kbps: u32, frame_rate: u32) -> u32 {
  (u64::from(target_bitrate_kbps) * 1000 / u64::from(frame_rate.max(1))).min(u64::from(u32::MAX)) as u32
}

/// Copies tightly packed RGBA rows into a buffer whose rows are `pitch` bytes.
fn copy_rows(source: &[u8], size: PixelSize, target: &mut [u8], pitch: usize) -> DriverResult<()> {
  let row = size.width as usize * 4;
  let rows = size.height as usize;
  if source.len() < row * rows || pitch < row || target.len() < pitch * (rows.saturating_sub(1)) + row {
    return Err(backend(format!("an RGBA frame of {}x{} does not fit NVENC's input buffer (pitch {pitch})", size.width, size.height)));
  }
  for (index, line) in source.chunks_exact(row).take(rows).enumerate() {
    target[index * pitch..index * pitch + row].copy_from_slice(line);
  }
  Ok(())
}

/// An NVENC entry point, which `NvEncodeAPICreateInstance` fills.
fn call<T>(function: Option<T>) -> DriverResult<T> {
  function.ok_or_else(|| backend("the NVENC function list is missing an entry point"))
}

/// An open NVENC H.264 session with one input and one output buffer.
pub(crate) struct NvencEncoder {
  // Field order is drop order: NVENC is torn down in `Drop` before the CUDA
  // context and the libraries go.
  encoder: *mut c_void,
  input: sys::NV_ENC_INPUT_PTR,
  output: sys::NV_ENC_OUTPUT_PTR,
  size: PixelSize,
  /// Row pitch in bytes of the input buffer, from its last lock.
  pitch: u32,
  frame_index: u64,
  finished: bool,
  info: EncoderInfo,
  sink: Arc<dyn EncodedSink>,
  nvenc: Nvenc,
  context: CudaContext,
}

// SAFETY: the NVENC session and CUDA context are used from one thread at a
// time (`VideoEncoder` methods take `&mut self`), and every call pushes the
// context onto the calling thread first.
unsafe impl Send for NvencEncoder {}

impl NvencEncoder {
  /// Opens a low-latency H.264 session for `config`: High profile, CBR at
  /// the target bitrate, no B-frames, an IDR with SPS/PPS every key frame
  /// interval.
  pub(crate) fn open(config: VideoEncoderConfig, sink: Arc<dyn EncodedSink>) -> DriverResult<Self> {
    match config.codec {
      VideoCodec::H264 => {}
      // A codec added to the contract is refused until this backend learns it.
      _ => return Err(DriverError::unsupported("a non-H.264 codec on the NVENC encoder")),
    }
    let size = config.size;
    if size.width < 2 || size.height < 2 || !size.width.is_multiple_of(2) || !size.height.is_multiple_of(2) {
      return Err(crate::error::invalid_input(format!("NVENC needs an even coded size, got {}x{}", size.width, size.height)));
    }
    let context = CudaContext::create(Cuda::open()?)?;
    let nvenc = Nvenc::open()?;
    context.push()?;
    let opened = open_session(&nvenc.api, &context, config);
    context.pop();
    let (encoder, input, output) = opened?;
    Ok(Self {
      encoder,
      input,
      output,
      size,
      pitch: size.width * 4,
      frame_index: 0,
      finished: false,
      info: EncoderInfo {
        name: format!("nvenc.h264.{}", context.device_name.to_lowercase().replace(' ', "-")),
        hardware: true,
        // NVENC is the preferred encoder: nothing fell back. Without it,
        // `openh264::fall_back` opens the software encoder and reports why.
        fallback_reason: None,
      },
      sink,
      nvenc,
      context,
    })
  }

  fn upload(&mut self, rgba: &[u8]) -> DriverResult<()> {
    let api = &self.nvenc.api;
    let mut lock: sys::NV_ENC_LOCK_INPUT_BUFFER = sys::zeroed();
    lock.version = sys::NV_ENC_LOCK_INPUT_BUFFER_VER;
    lock.inputBuffer = self.input;
    // SAFETY: the input buffer belongs to this session; it stays locked
    // only until the unlock below.
    nvenc_check(unsafe { call(api.nvEncLockInputBuffer)?(self.encoder, &mut lock) }, "nvEncLockInputBuffer")?;
    self.pitch = lock.pitch;
    let pitch = lock.pitch as usize;
    let length = pitch * (self.size.height as usize - 1) + self.size.width as usize * 4;
    // SAFETY: NVENC mapped `height` rows of `pitch` bytes at `bufferDataPtr`.
    let target = unsafe { std::slice::from_raw_parts_mut(lock.bufferDataPtr.cast::<u8>(), length) };
    let copied = copy_rows(rgba, self.size, target, pitch);
    // SAFETY: unlocks the buffer locked above.
    let unlocked = unsafe { call(api.nvEncUnlockInputBuffer)?(self.encoder, self.input) };
    copied?;
    nvenc_check(unlocked, "nvEncUnlockInputBuffer")
  }

  fn encode_uploaded(&mut self, frame: &StreamFrame, key_frame: KeyFrame) -> DriverResult<()> {
    let api = &self.nvenc.api;
    let mut picture: sys::NV_ENC_PIC_PARAMS = sys::zeroed();
    picture.version = sys::NV_ENC_PIC_PARAMS_VER;
    picture.inputWidth = self.size.width;
    picture.inputHeight = self.size.height;
    // NOTICE(nvenc-input-pitch): FFmpeg's `nvenc.c` passes the pitch the
    // input lock returned here, not the width.
    picture.inputPitch = self.pitch;
    picture.inputBuffer = self.input;
    picture.outputBitstream = self.output;
    picture.bufferFmt = sys::NV_ENC_BUFFER_FORMAT_ABGR;
    picture.pictureStruct = sys::NV_ENC_PIC_STRUCT_FRAME;
    picture.inputTimeStamp = self.frame_index;
    picture.frameIdx = self.frame_index as u32;
    if key_frame == KeyFrame::Force {
      picture.encodePicFlags = sys::NV_ENC_PIC_FLAG_FORCEIDR | sys::NV_ENC_PIC_FLAG_OUTPUT_SPSPPS;
    }
    self.frame_index += 1;
    // SAFETY: the buffers belong to this session and stay alive for the call.
    nvenc_check(unsafe { call(api.nvEncEncodePicture)?(self.encoder, &mut picture) }, "nvEncEncodePicture")?;
    let mut lock: sys::NV_ENC_LOCK_BITSTREAM = sys::zeroed();
    lock.version = sys::NV_ENC_LOCK_BITSTREAM_VER;
    lock.outputBitstream = self.output;
    // SAFETY: waits for the picture submitted above (synchronous mode).
    nvenc_check(unsafe { call(api.nvEncLockBitstream)?(self.encoder, &mut lock) }, "nvEncLockBitstream")?;
    // SAFETY: NVENC hands out `bitstreamSizeInBytes` bytes until the unlock.
    let data = unsafe { std::slice::from_raw_parts(lock.bitstreamBufferPtr.cast::<u8>(), lock.bitstreamSizeInBytes as usize) }.to_vec();
    let key = lock.pictureType == sys::NV_ENC_PIC_TYPE_IDR;
    // SAFETY: unlocks the bitstream locked above.
    nvenc_check(unsafe { call(api.nvEncUnlockBitstream)?(self.encoder, self.output) }, "nvEncUnlockBitstream")?;
    self.sink.chunk(EncodedChunk {
      key,
      data,
      time: frame.time,
      encoded_time_ns: host_monotonic_ns(),
    });
    Ok(())
  }

  fn destroy(&mut self) {
    if self.encoder.is_null() {
      return;
    }
    let api = &self.nvenc.api;
    if self.context.push().is_ok() {
      // SAFETY: the buffers and session were created in `open` and are
      // destroyed once, with the session's context current.
      unsafe {
        if let Some(destroy) = api.nvEncDestroyInputBuffer {
          destroy(self.encoder, self.input);
        }
        if let Some(destroy) = api.nvEncDestroyBitstreamBuffer {
          destroy(self.encoder, self.output);
        }
        if let Some(destroy) = api.nvEncDestroyEncoder {
          destroy(self.encoder);
        }
      }
      self.context.pop();
    }
    self.encoder = null_mut();
  }
}

/// Opens the session and its buffers with the CUDA context current.
fn open_session(
  api: &sys::NV_ENCODE_API_FUNCTION_LIST,
  context: &CudaContext,
  config: VideoEncoderConfig,
) -> DriverResult<(*mut c_void, sys::NV_ENC_INPUT_PTR, sys::NV_ENC_OUTPUT_PTR)> {
  let mut session: sys::NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS = sys::zeroed();
  session.version = sys::NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS_VER;
  session.deviceType = sys::NV_ENC_DEVICE_TYPE_CUDA;
  session.device = context.context;
  session.apiVersion = sys::NVENCAPI_VERSION;
  let mut encoder = null_mut();
  // SAFETY: valid parameters and an out-pointer to a local.
  nvenc_check(unsafe { call(api.nvEncOpenEncodeSessionEx)?(&mut session, &mut encoder) }, "nvEncOpenEncodeSessionEx")?;
  let opened = configure(api, encoder, config);
  if opened.is_err()
    && let Some(destroy) = api.nvEncDestroyEncoder
  {
    // SAFETY: the session opened above is destroyed once, on failure only.
    unsafe { destroy(encoder) };
  }
  let (input, output) = opened?;
  Ok((encoder, input, output))
}

fn configure(
  api: &sys::NV_ENCODE_API_FUNCTION_LIST,
  encoder: *mut c_void,
  config: VideoEncoderConfig,
) -> DriverResult<(sys::NV_ENC_INPUT_PTR, sys::NV_ENC_OUTPUT_PTR)> {
  let tuning = sys::NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY;
  let mut preset: sys::NV_ENC_PRESET_CONFIG = sys::zeroed();
  preset.version = sys::NV_ENC_PRESET_CONFIG_VER;
  preset.presetCfg.version = sys::NV_ENC_CONFIG_VER;
  // SAFETY: valid parameters of an open session.
  nvenc_check(
    unsafe {
      call(api.nvEncGetEncodePresetConfigEx)?(encoder, sys::NV_ENC_CODEC_H264_GUID, sys::NV_ENC_PRESET_P3_GUID, tuning, &mut preset)
    },
    "nvEncGetEncodePresetConfigEx",
  )?;
  let mut encode = preset.presetCfg;
  let frame_rate = config.frame_rate.get();
  let gop = config.keyframe_interval_frames();
  encode.profileGUID = sys::NV_ENC_H264_PROFILE_HIGH_GUID;
  encode.gopLength = gop;
  // One P-frame per input frame: no B-frames, so no reordering delay.
  encode.frameIntervalP = 1;
  encode.rcParams.rateControlMode = sys::NV_ENC_PARAMS_RC_CBR;
  encode.rcParams.averageBitRate = config.target_bitrate_kbps.saturating_mul(1000);
  encode.rcParams.maxBitRate = encode.rcParams.averageBitRate;
  encode.rcParams.vbvBufferSize = vbv_buffer_bits(config.target_bitrate_kbps, frame_rate);
  encode.rcParams.vbvInitialDelay = encode.rcParams.vbvBufferSize;
  let h264 = &mut encode.encodeCodecConfig;
  h264.idrPeriod = gop;
  // SPS and PPS in front of every IDR, as `EncodedChunk` requires.
  h264.set_repeatSPSPPS(true);
  // NOTICE(nvenc-vui-reorder): without VUI bitstream restriction a decoder
  // may hold a full DPB of frames for reordering. Chrome's WebCodecs decoder
  // took 67.9 ms p50 per frame on this stream (about four frame intervals)
  // against 1.0 ms on VideoToolbox's, which writes it. With the flag NVENC
  // writes max_num_reorder_frames 0 (no B-frames).
  h264.h264VUIParameters.bitstreamRestrictionFlag = 1;
  h264.chromaFormatIDC = 1;
  let mut initialize: sys::NV_ENC_INITIALIZE_PARAMS = sys::zeroed();
  initialize.version = sys::NV_ENC_INITIALIZE_PARAMS_VER;
  initialize.encodeGUID = sys::NV_ENC_CODEC_H264_GUID;
  initialize.presetGUID = sys::NV_ENC_PRESET_P3_GUID;
  initialize.encodeWidth = config.size.width;
  initialize.encodeHeight = config.size.height;
  initialize.darWidth = config.size.width;
  initialize.darHeight = config.size.height;
  initialize.maxEncodeWidth = config.size.width;
  initialize.maxEncodeHeight = config.size.height;
  initialize.frameRateNum = frame_rate;
  initialize.frameRateDen = 1;
  initialize.enablePTD = 1;
  initialize.tuningInfo = tuning;
  initialize.encodeConfig = &mut encode;
  // SAFETY: `encode` outlives the call.
  nvenc_check(unsafe { call(api.nvEncInitializeEncoder)?(encoder, &mut initialize) }, "nvEncInitializeEncoder")?;
  let mut input: sys::NV_ENC_CREATE_INPUT_BUFFER = sys::zeroed();
  input.version = sys::NV_ENC_CREATE_INPUT_BUFFER_VER;
  input.width = config.size.width;
  input.height = config.size.height;
  input.bufferFmt = sys::NV_ENC_BUFFER_FORMAT_ABGR;
  // SAFETY: valid parameters of an initialized session.
  nvenc_check(unsafe { call(api.nvEncCreateInputBuffer)?(encoder, &mut input) }, "nvEncCreateInputBuffer")?;
  let mut output: sys::NV_ENC_CREATE_BITSTREAM_BUFFER = sys::zeroed();
  output.version = sys::NV_ENC_CREATE_BITSTREAM_BUFFER_VER;
  // SAFETY: valid parameters of an initialized session.
  let created = nvenc_check(unsafe { call(api.nvEncCreateBitstreamBuffer)?(encoder, &mut output) }, "nvEncCreateBitstreamBuffer");
  if let Err(error) = created {
    if let Some(destroy) = api.nvEncDestroyInputBuffer {
      // SAFETY: the input buffer created above is destroyed once.
      unsafe { destroy(encoder, input.inputBuffer) };
    }
    return Err(error);
  }
  Ok((input.inputBuffer, output.bitstreamBuffer))
}

impl VideoEncoder for NvencEncoder {
  fn info(&self) -> &EncoderInfo {
    &self.info
  }

  /// Encodes one frame. A failure is returned, not also sent to
  /// [`EncodedSink::failed`]: the call is synchronous, so the caller owns
  /// the error.
  fn encode(&mut self, frame: &StreamFrame, key_frame: KeyFrame) -> DriverResult<()> {
    if self.finished {
      return Err(backend("the NVENC session has finished"));
    }
    // Scaled to the coded size on the GPU for DMA-BUF frames
    // (TODO(linux-nvenc-zero-copy) on the read-back itself).
    let rgba = crate::native::portal::rgba_at(frame.pixels.as_ref(), self.size)?;
    self.context.push()?;
    let encoded = self.upload(rgba.as_raw()).and_then(|()| self.encode_uploaded(frame, key_frame));
    self.context.pop();
    encoded
  }

  fn finish(&mut self) -> DriverResult<()> {
    if self.finished {
      return Ok(());
    }
    self.finished = true;
    // Without B-frames nothing is held back: every chunk was delivered by
    // `encode`, so finishing only sends end of stream and tears down.
    self.context.push()?;
    let mut picture: sys::NV_ENC_PIC_PARAMS = sys::zeroed();
    picture.version = sys::NV_ENC_PIC_PARAMS_VER;
    picture.encodePicFlags = sys::NV_ENC_PIC_FLAG_EOS;
    // SAFETY: an EOS picture of an open session.
    let status = call(self.nvenc.api.nvEncEncodePicture).map(|encode| unsafe { encode(self.encoder, &mut picture) });
    self.context.pop();
    self.destroy();
    nvenc_check(status?, "nvEncEncodePicture (end of stream)")
  }
}

impl Drop for NvencEncoder {
  fn drop(&mut self) {
    self.destroy();
  }
}

#[cfg(test)]
#[path = "nvenc_test.rs"]
mod tests;
