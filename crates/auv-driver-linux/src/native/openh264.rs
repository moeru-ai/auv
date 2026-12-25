//! H.264 software encoding of capture stream frames with Cisco's openh264,
//! the fallback for hosts without NVENC.
//!
//! `libopenh264` is opened at run time (`libopenh264.so.8`, then `.so.7`;
//! the ABIs are pinned in [`super::openh264_sys`]), so AUV builds and runs
//! without it. [`fall_back`] opens it only when NVENC did not open, and the
//! encoder reports `hardware: false` with NVENC's error as
//! `EncoderInfo::fallback_reason`.
//!
//! NOTICE(openh264-user-installed): Cisco's patent licence for H.264 covers
//! only the binaries Cisco builds and distributes, so AUV must not build,
//! vendor or ship openh264. The user installs it: the distribution package
//! (Debian and Ubuntu `libopenh264-8` / `libopenh264-7`, Fedora's
//! `openh264` from the `fedora-cisco-openh264` repository) or Cisco's binary
//! from `ciscobinary.openh264.org` (`libopenh264-<version>-linux64.<soname
//! major>.so.bz2`, unpacked as `libopenh264.so.<soname major>` on the
//! loader path).
//!
//! TODO(linux-openh264-download): AUV does not fetch Cisco's binary itself.
//! A run-time download (with Cisco's licence shown to the user, as Firefox
//! does) needs the owner's consent (goal decision `0baa9561`) and a place to
//! keep the binary; until then a host without openh264 or NVENC gets
//! `Unsupported` naming both.
//!
//! TODO(openh264-other-platforms): openh264 also runs on macOS and Windows,
//! but there VideoToolbox and the Media Foundation MFT are the encoders; add
//! it there only when a host without those needs stream video
//! (TODO(mf-encoder-software-fallback) covers Windows).
//!
//! Frames are converted to I420 (BT.709, limited range, written in the SPS
//! VUI) on the CPU here: openh264 only takes `videoFormatI420`
//! (`welsEncoderExt.cpp`, `EncodeFrame`).

use std::collections::HashMap;
use std::ffi::{c_int, c_void};
use std::ptr::null_mut;
use std::sync::{Arc, Mutex, OnceLock};

use auv_driver_common::error::{DriverError, DriverResult};
use auv_driver_common::geometry::PixelSize;
use auv_driver_common::{
  EncodedChunk, EncodedSink, EncoderInfo, KeyFrame, StreamFrame, VideoCodec, VideoEncoder, VideoEncoderConfig, host_monotonic_ns,
};
use libloading::Library;

use super::dl::symbol;
use super::openh264_sys as sys;
use crate::error::backend;

/// Opens openh264 for `config` when NVENC did not open.
///
/// An NVENC encoder passes through. An invalid configuration stays an error
/// (openh264 would refuse it too). Any other NVENC error becomes the
/// fallback reason; when openh264 does not open either, the error names
/// both.
pub(crate) fn fall_back(
  nvenc: DriverResult<Box<dyn VideoEncoder>>,
  config: VideoEncoderConfig,
  sink: Arc<dyn EncodedSink>,
) -> DriverResult<Box<dyn VideoEncoder>> {
  let nvenc_error = match nvenc {
    Ok(encoder) => return Ok(encoder),
    Err(error @ DriverError::InvalidInput { .. }) => return Err(error),
    Err(error) => error,
  };
  match Openh264Encoder::open(config, sink, Some(fallback_reason(&nvenc_error))) {
    Ok(encoder) => Ok(Box::new(encoder)),
    Err(openh264_error) => Err(neither(&nvenc_error, openh264_error)),
  }
}

/// Why the stream got the software encoder, in the wording VideoToolbox's
/// fallback uses (`no hardware H.264 encoder; <cause>`).
fn fallback_reason(nvenc: &DriverError) -> String {
  format!("no hardware H.264 encoder; NVENC: {nvenc}")
}

const INSTALL_RECOVERY: &str = "install openh264 2.3.1 or later (the distribution package, or Cisco's binary from \
                                ciscobinary.openh264.org as libopenh264.so.8 or libopenh264.so.7), or use a host with an \
                                NVIDIA GPU and driver for NVENC";

/// The error when neither encoder opened. Both unsupported stays
/// `Unsupported`, naming both causes; anything else is a backend failure.
fn neither(nvenc: &DriverError, openh264: DriverError) -> DriverError {
  match (nvenc, &openh264) {
    (
      DriverError::Unsupported {
        operation: nvenc_operation,
        ..
      },
      DriverError::Unsupported {
        operation: openh264_operation,
        ..
      },
    ) => DriverError::unsupported_with_recovery(
      interned(format!("H.264 stream encoding (tried NVENC: {nvenc_operation}; then openh264: {openh264_operation})")),
      INSTALL_RECOVERY,
    ),
    _ => backend(format!("no H.264 stream encoder opened: NVENC: {nvenc}; openh264: {openh264}")),
  }
}

/// A `'static` copy of `text`, made once per distinct text.
///
/// NOTICE(openh264-neither-interned): `DriverError::Unsupported` takes a
/// `&'static str`, and the error naming both encoders joins two of them.
/// Both halves come from the fixed set of `Unsupported` operations NVENC
/// and openh264 report, so this leaks at most one string per pair however
/// often a stream retries. Remove it if `Unsupported` takes an owned
/// operation.
fn interned(text: String) -> &'static str {
  static INTERNED: OnceLock<Mutex<HashMap<String, &'static str>>> = OnceLock::new();
  let mut interned = INTERNED.get_or_init(Default::default).lock().expect("interned strings poisoned");
  if let Some(text) = interned.get(&text) {
    return text;
  }
  let leaked: &'static str = Box::leak(text.clone().into_boxed_str());
  interned.insert(text, leaked);
  leaked
}

/// The binary interface of a `libopenh264` soname.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Abi {
  /// `libopenh264.so.7`: openh264 2.3.1 to 2.5.x.
  So7,
  /// `libopenh264.so.8`: openh264 2.6.0 and later.
  So8,
}

/// The sonames AUV opens, newest first. `.so.6` and older (2.3.0 and
/// before) are not bound; neither is the unversioned `libopenh264.so`
/// development link, whose ABI only its version tells.
const SONAMES: [(&str, Abi); 2] = [
  ("libopenh264.so.8", Abi::So8),
  ("libopenh264.so.7", Abi::So7),
];

impl Abi {
  /// Whether a library of this soname that reports `version` is one whose
  /// headers were bound: openh264 bumps the soname on every ABI change, and
  /// a version outside the soname's known releases is not trusted.
  fn binds(self, version: sys::OpenH264Version) -> bool {
    let version = (version.uMajor, version.uMinor, version.uRevision);
    match self {
      Self::So7 => ((2, 3, 1)..(2, 6, 0)).contains(&version),
      Self::So8 => ((2, 6, 0)..(3, 0, 0)).contains(&version),
    }
  }
}

/// openh264's exported functions.
struct Openh264 {
  create: unsafe extern "C" fn(*mut *mut sys::ISVCEncoder) -> c_int,
  destroy: unsafe extern "C" fn(*mut sys::ISVCEncoder),
  abi: Abi,
  version: sys::OpenH264Version,
  // Last: the function pointers above come from it.
  _library: Library,
}

impl Openh264 {
  fn open() -> DriverResult<Self> {
    let opened = SONAMES.iter().find_map(|&(name, abi)| {
      // SAFETY: openh264's initialisers (C++ statics) have no preconditions.
      unsafe { Library::new(name) }.ok().map(|library| (library, abi))
    });
    let Some((library, abi)) = opened else {
      return Err(DriverError::unsupported_with_recovery(
        "openh264 video encoding without Cisco's libopenh264 (libopenh264.so.8 or libopenh264.so.7)",
        INSTALL_RECOVERY,
      ));
    };
    // SAFETY: signatures from `codec_api.h`; `library` outlives them in `Self`.
    let (version_ex, create, destroy) = unsafe {
      (
        symbol::<unsafe extern "C" fn(*mut sys::OpenH264Version)>(&library, "WelsGetCodecVersionEx")?,
        symbol(&library, "WelsCreateSVCEncoder")?,
        symbol(&library, "WelsDestroySVCEncoder")?,
      )
    };
    let mut version = sys::OpenH264Version::default();
    // SAFETY: out-pointer to a local.
    unsafe { version_ex(&mut version) };
    if !abi.binds(version) {
      return Err(DriverError::unsupported_with_recovery(
        "openh264 video encoding with a libopenh264 release whose ABI AUV does not bind",
        "AUV binds openh264 2.3.1 to 2.5.x as libopenh264.so.7 and 2.6.0 or later as libopenh264.so.8",
      ));
    }
    Ok(Self {
      create,
      destroy,
      abi,
      version,
      _library: library,
    })
  }
}

/// Where `EncodeFrame` writes, in the soname's layout.
enum Output {
  So7(Box<sys::SFrameBSInfo7>),
  So8(Box<sys::SFrameBSInfo8>),
}

impl Output {
  fn new(abi: Abi) -> Self {
    match abi {
      Abi::So7 => Self::So7(Box::new(sys::zeroed())),
      Abi::So8 => Self::So8(Box::new(sys::zeroed())),
    }
  }

  fn as_mut_ptr(&mut self) -> *mut c_void {
    match self {
      Self::So7(info) => (&mut **info as *mut sys::SFrameBSInfo7).cast(),
      Self::So8(info) => (&mut **info as *mut sys::SFrameBSInfo8).cast(),
    }
  }

  /// The encoded frame as one Annex B access unit and whether it is an IDR;
  /// `None` for a frame openh264 skipped.
  fn access_unit(&self) -> DriverResult<Option<(Vec<u8>, bool)>> {
    match self {
      Self::So7(info) => access_unit(info),
      Self::So8(info) => access_unit(info),
    }
  }
}

/// Joins the layers of an encoded frame. openh264 writes each NAL unit with
/// its 4-byte start code, a layer's units back to back in `pBsBuf`, and an
/// IDR's SPS and PPS as a first, non-VCL layer: the result is already the
/// Annex B access unit `EncodedChunk` carries.
fn access_unit<const PSNR: usize>(info: &sys::SFrameBSInfo<PSNR>) -> DriverResult<Option<(Vec<u8>, bool)>> {
  if info.eFrameType == sys::VIDEO_FRAME_TYPE_SKIP {
    return Ok(None);
  }
  let layers = usize::try_from(info.iLayerNum).ok().filter(|layers| *layers <= sys::MAX_LAYER_NUM_OF_FRAME);
  let Some(layers) = layers else {
    return Err(backend(format!("openh264 reported {} layers", info.iLayerNum)));
  };
  let mut data = Vec::with_capacity(usize::try_from(info.iFrameSizeInBytes).unwrap_or(0));
  for layer in &info.sLayerInfo[..layers] {
    let Ok(units) = usize::try_from(layer.iNalCount) else {
      return Err(backend(format!("openh264 reported {} NAL units in a layer", layer.iNalCount)));
    };
    if units == 0 {
      continue;
    }
    // SAFETY: openh264 fills `iNalCount` lengths at `pNalLengthInByte`,
    // valid until the next `EncodeFrame`.
    let lengths = unsafe { std::slice::from_raw_parts(layer.pNalLengthInByte, units) };
    let mut bytes = 0_usize;
    for length in lengths {
      let Ok(length) = usize::try_from(*length) else {
        return Err(backend(format!("openh264 reported a NAL unit of {length} bytes")));
      };
      bytes += length;
    }
    // SAFETY: the layer's units lie back to back in `pBsBuf`.
    data.extend_from_slice(unsafe { std::slice::from_raw_parts(layer.pBsBuf, bytes) });
  }
  Ok(Some((data, info.eFrameType == sys::VIDEO_FRAME_TYPE_IDR)))
}

/// An open openh264 encoder.
pub(crate) struct Openh264Encoder {
  // Torn down in `Drop` before the library goes.
  encoder: *mut sys::ISVCEncoder,
  output: Output,
  size: PixelSize,
  /// The I420 picture of the frame being encoded, reused across frames.
  i420: Vec<u8>,
  finished: bool,
  info: EncoderInfo,
  sink: Arc<dyn EncodedSink>,
  openh264: Openh264,
}

// SAFETY: the encoder is used from one thread at a time (`VideoEncoder`
// methods take `&mut self`); openh264 keeps no thread-local state.
unsafe impl Send for Openh264Encoder {}

/// NOTICE(openh264-max-frame-rate): openh264 clamps frame rates to
/// `MAX_FRAME_RATE` (`codec/encoder/core/inc/wels_const.h`); clamping here
/// keeps its rate control and AUV's GOP length in the same frame rate.
const MAX_FRAME_RATE: u32 = 60;

/// NOTICE(openh264-max-threads): openh264 encodes at most `MAX_THREADS_NUM`
/// (4) slices in parallel (`wels_const.h`).
const MAX_THREADS: usize = 4;

impl Openh264Encoder {
  /// Opens a low-latency H.264 encoder for `config`: Constrained Baseline
  /// profile in screen-content mode, bitrate rate control without frame
  /// skipping, no B-frames, an IDR with SPS/PPS every key frame interval,
  /// one slice per encoding thread. Screen-content mode also codes a scene
  /// change as an IDR (openh264 forces its scene change detection on there,
  /// `encoder_ext.cpp`, `ParamValidation`), so key chunks can come between
  /// key frame intervals.
  ///
  /// `fallback_reason` says why the software encoder was opened.
  fn open(config: VideoEncoderConfig, sink: Arc<dyn EncodedSink>, fallback_reason: Option<String>) -> DriverResult<Self> {
    match config.codec {
      VideoCodec::H264 => {}
      // A codec added to the contract is refused until this backend learns it.
      _ => return Err(DriverError::unsupported("a non-H.264 codec on the openh264 encoder")),
    }
    let size = config.size;
    if size.width < 2 || size.height < 2 || !size.width.is_multiple_of(2) || !size.height.is_multiple_of(2) {
      return Err(crate::error::invalid_input(format!("openh264 needs an even coded size, got {}x{}", size.width, size.height)));
    }
    let (Ok(width), Ok(height)) = (c_int::try_from(size.width), c_int::try_from(size.height)) else {
      return Err(crate::error::invalid_input(format!("a coded size of {}x{} is too large for openh264", size.width, size.height)));
    };
    let openh264 = Openh264::open()?;
    let mut encoder = null_mut();
    // SAFETY: out-pointer to a local.
    if unsafe { (openh264.create)(&mut encoder) } != 0 || encoder.is_null() {
      // Fedora's `noopenh264` placeholder returns 1 here (its
      // `welsEncoderExt.cpp`), until Cisco's library replaces it.
      return Err(DriverError::unsupported_with_recovery(
        "openh264 video encoding with a libopenh264 that cannot create encoders (such as Fedora's noopenh264 placeholder)",
        INSTALL_RECOVERY,
      ));
    }
    let version = openh264.version;
    let mut opened = Self {
      encoder,
      output: Output::new(openh264.abi),
      size,
      i420: Vec::new(),
      finished: false,
      info: EncoderInfo {
        name: format!("openh264.{}.{}.{}", version.uMajor, version.uMinor, version.uRevision),
        hardware: false,
        fallback_reason,
      },
      sink,
      openh264,
    };
    // On failure `opened` drops here and destroys the encoder.
    opened.initialize(&config, width, height)?;
    Ok(opened)
  }

  fn vtable(&self) -> &sys::ISVCEncoderVtbl {
    // SAFETY: `encoder` points at the vtable pointer openh264 created; both
    // live until `destroy`.
    unsafe { &**self.encoder }
  }

  fn initialize(&mut self, config: &VideoEncoderConfig, width: c_int, height: c_int) -> DriverResult<()> {
    let vtable = self.vtable();
    let mut level = sys::WELS_LOG_ERROR;
    // NOTICE(openh264-trace-level): openh264 logs warnings to stderr by
    // default, including one on every open for the frame skipping turned
    // off below. Errors still reach stderr.
    // TODO(openh264-trace-callback): route openh264's messages through
    // `ENCODER_OPTION_TRACE_CALLBACK` into the open error once a caller needs
    // more than the status code.
    // SAFETY: the option takes a pointer to an `int` level.
    unsafe { (vtable.SetOption)(self.encoder, sys::ENCODER_OPTION_TRACE_LEVEL, (&mut level as *mut c_int).cast()) };
    let mut params: sys::SEncParamExt = sys::zeroed();
    // SAFETY: valid parameters of a created encoder.
    openh264_check(unsafe { (vtable.GetDefaultParams)(self.encoder, &mut params) }, "GetDefaultParams")?;
    let frame_rate = config.frame_rate.min(std::num::NonZeroU32::new(MAX_FRAME_RATE).expect("60 is not zero"));
    let bitrate = c_int::try_from(u64::from(config.target_bitrate_kbps) * 1000).unwrap_or(c_int::MAX);
    let threads = std::thread::available_parallelism().map_or(1, |threads| threads.get()).min(MAX_THREADS);
    params.iUsageType = sys::SCREEN_CONTENT_REAL_TIME;
    params.iPicWidth = width;
    params.iPicHeight = height;
    params.iTargetBitrate = bitrate;
    params.iMaxBitrate = bitrate;
    params.iRCMode = sys::RC_BITRATE_MODE;
    params.fMaxFrameRate = frame_rate.get() as f32;
    params.iTemporalLayerNum = 1;
    params.iSpatialLayerNum = 1;
    // The GOP at the frame rate openh264 runs at.
    params.uiIntraPeriod = VideoEncoderConfig {
      frame_rate,
      ..*config
    }
    .keyframe_interval_frames();
    // One SPS/PPS pair for the whole stream, repeated in front of every IDR,
    // so a viewer sees no format change at each key frame.
    params.eSpsPpsIdStrategy = sys::CONSTANT_ID;
    params.bPrefixNalAddingCtrl = false;
    params.bEnableSSEI = false;
    // CAVLC: Baseline has no CABAC.
    params.iEntropyCodingModeFlag = 0;
    // NOTICE(openh264-no-frame-skip): with skipping on, openh264 drops frames
    // to hold the bitrate and returns `videoFrameTypeSkip`; a viewer would
    // then freeze on a stale frame. Off, every frame is encoded and the
    // bitrate may overshoot (openh264 logs a warning about it at open).
    params.bEnableFrameSkip = false;
    params.iMultipleThreadIdc = threads as u16;
    let layer = &mut params.sSpatialLayers[0];
    layer.iVideoWidth = width;
    layer.iVideoHeight = height;
    layer.fFrameRate = frame_rate.get() as f32;
    layer.iSpatialBitrate = bitrate;
    layer.iMaxSpatialBitrate = bitrate;
    layer.uiProfileIdc = sys::PRO_BASELINE;
    layer.sSliceArgument.uiSliceMode = sys::SM_FIXEDSLCNUM_SLICE;
    layer.sSliceArgument.uiSliceNum = threads as u32;
    // The colour of `rgba_to_i420`, so a decoder does not guess BT.601.
    layer.bVideoSignalTypePresent = true;
    // `uiVideoFormat` 5: unspecified (H.264 Table E-2).
    layer.uiVideoFormat = 5;
    layer.bFullRange = false;
    layer.bColorDescriptionPresent = true;
    layer.uiColorPrimaries = sys::BT709;
    layer.uiTransferCharacteristics = sys::BT709;
    layer.uiColorMatrix = sys::BT709;
    // SAFETY: `params` outlives the call.
    openh264_check(unsafe { (vtable.InitializeExt)(self.encoder, &params) }, "InitializeExt")
  }

  fn destroy(&mut self) {
    if self.encoder.is_null() {
      return;
    }
    // SAFETY: the encoder was created in `open` and is destroyed once;
    // `Uninitialize` on an encoder that never initialized is a no-op.
    unsafe {
      (self.vtable().Uninitialize)(self.encoder);
      (self.openh264.destroy)(self.encoder);
    }
    self.encoder = null_mut();
  }
}

fn openh264_check(status: c_int, what: &str) -> DriverResult<()> {
  if status == sys::CM_RESULT_SUCCESS {
    Ok(())
  } else {
    Err(backend(format!("openh264 {what} failed with status {status}")))
  }
}

impl VideoEncoder for Openh264Encoder {
  fn info(&self) -> &EncoderInfo {
    &self.info
  }

  /// Encodes one frame on the calling thread. A failure is returned, not
  /// also sent to [`EncodedSink::failed`]: the call is synchronous, so the
  /// caller owns the error.
  fn encode(&mut self, frame: &StreamFrame, key_frame: KeyFrame) -> DriverResult<()> {
    if self.finished {
      return Err(backend("the openh264 encoder has finished"));
    }
    let rgba = crate::native::portal::rgba_at(frame.pixels.as_ref(), self.size)?;
    rgba_to_i420(rgba.as_raw(), self.size, &mut self.i420)?;
    let (width, height) = (self.size.width as usize, self.size.height as usize);
    let (luma, chroma) = (width * height, (width / 2) * (height / 2));
    let planes = self.i420.as_mut_ptr();
    let mut picture: sys::SSourcePicture = sys::zeroed();
    picture.iColorFormat = sys::VIDEO_FORMAT_I420;
    picture.iPicWidth = width as c_int;
    picture.iPicHeight = height as c_int;
    picture.iStride = [
      width as c_int,
      (width / 2) as c_int,
      (width / 2) as c_int,
      0,
    ];
    // SAFETY: offsets within `i420`, which holds the three planes.
    picture.pData = unsafe {
      [
        planes,
        planes.add(luma),
        planes.add(luma + chroma),
        null_mut(),
      ]
    };
    // Host monotonic ms; openh264's rate control only reads differences.
    picture.uiTimeStamp = frame.time.arrival_time_ns / 1_000_000;
    let output = self.output.as_mut_ptr();
    let vtable = self.vtable();
    if key_frame == KeyFrame::Force {
      // SAFETY: an initialized encoder; -1 asks for an IDR on every layer.
      openh264_check(unsafe { (vtable.ForceIntraFrame)(self.encoder, true, -1) }, "ForceIntraFrame")?;
    }
    // SAFETY: `picture` points into `i420`, and `output` has the soname's
    // `SFrameBSInfo` layout; both outlive the call.
    openh264_check(unsafe { (vtable.EncodeFrame)(self.encoder, &picture, output) }, "EncodeFrame")?;
    let Some((data, key)) = self.output.access_unit()? else {
      // Not reached while frame skipping is off (NOTICE(openh264-no-frame-skip)).
      return Ok(());
    };
    self.sink.chunk(EncodedChunk {
      key,
      data,
      time: frame.time,
      encoded_time_ns: host_monotonic_ns(),
    });
    Ok(())
  }

  fn finish(&mut self) -> DriverResult<()> {
    // Without B-frames nothing is held back: every chunk was delivered by
    // `encode`, so finishing only tears down.
    self.finished = true;
    self.destroy();
    Ok(())
  }
}

impl Drop for Openh264Encoder {
  fn drop(&mut self) {
    self.destroy();
  }
}

/// Fixed-point (`<< 16`) BT.709 limited-range coefficients for 8-bit RGB:
/// `Y = 16 + 219/255 (Kr R + Kg G + Kb B)`, chroma scaled by 224/255 around
/// 128, with Kr 0.2126 and Kb 0.0722. Each chroma row sums to zero, so grey
/// keeps chroma 128.
const Y_COEFFICIENTS: [i32; 3] = [11966, 40254, 4064];
const U_COEFFICIENTS: [i32; 3] = [-6596, -22188, 28784];
const V_COEFFICIENTS: [i32; 3] = [28784, -26145, -2639];

/// Converts tightly packed RGBA (alpha ignored) of an even `size` into I420
/// in `i420`: the Y plane, then U and V at half size, each chroma sample
/// from the mean of its 2x2 block.
///
/// NOTICE(openh264-rgba-i420): the workspace has no CPU RGB to YUV converter
/// (NVENC, VideoToolbox and the Windows video processor convert on the
/// GPU). Move this to `auv-video` when a second CPU encoder needs it, such
/// as TODO(mf-encoder-software-fallback)'s NV12.
fn rgba_to_i420(rgba: &[u8], size: PixelSize, i420: &mut Vec<u8>) -> DriverResult<()> {
  let (width, height) = (size.width as usize, size.height as usize);
  if !width.is_multiple_of(2) || !height.is_multiple_of(2) || rgba.len() != width * height * 4 {
    return Err(backend(format!("an RGBA frame of {} bytes is not {}x{} with an even size", rgba.len(), size.width, size.height)));
  }
  let (luma, chroma) = (width * height, (width / 2) * (height / 2));
  i420.resize(luma + 2 * chroma, 0);
  let (y_plane, chroma_planes) = i420.split_at_mut(luma);
  let (u_plane, v_plane) = chroma_planes.split_at_mut(chroma);
  let dot = |coefficients: [i32; 3], [r, g, b]: [i32; 3]| coefficients[0] * r + coefficients[1] * g + coefficients[2] * b;
  for (pair, (rows, y_rows)) in rgba.chunks_exact(width * 8).zip(y_plane.chunks_exact_mut(width * 2)).enumerate() {
    let (top, bottom) = rows.split_at(width * 4);
    let (y_top, y_bottom) = y_rows.split_at_mut(width);
    let u_row = &mut u_plane[pair * width / 2..(pair + 1) * width / 2];
    let v_row = &mut v_plane[pair * width / 2..(pair + 1) * width / 2];
    for column in 0..width / 2 {
      let mut sum = [0_i32; 3];
      for (source, target) in [(top, &mut *y_top), (bottom, &mut *y_bottom)] {
        for x in [column * 2, column * 2 + 1] {
          let pixel = [
            i32::from(source[x * 4]),
            i32::from(source[x * 4 + 1]),
            i32::from(source[x * 4 + 2]),
          ];
          target[x] = ((dot(Y_COEFFICIENTS, pixel) + (16 << 16) + (1 << 15)) >> 16) as u8;
          sum = [sum[0] + pixel[0], sum[1] + pixel[1], sum[2] + pixel[2]];
        }
      }
      // `sum` is four pixels: the mean is `sum >> 2`, so shift by 18.
      u_row[column] = ((dot(U_COEFFICIENTS, sum) + (128 << 18) + (1 << 17)) >> 18) as u8;
      v_row[column] = ((dot(V_COEFFICIENTS, sum) + (128 << 18) + (1 << 17)) >> 18) as u8;
    }
  }
  Ok(())
}

#[cfg(test)]
#[path = "openh264_test.rs"]
mod tests;
