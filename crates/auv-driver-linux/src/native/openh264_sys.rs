//! The subset of the openh264 C API (`codec_api.h`, `codec_app_def.h`,
//! `codec_def.h`) that [`super::openh264`] calls. Hand-maintained, not
//! generated.
//!
//! Source: `https://github.com/cisco/openh264` tag `v2.7.0`
//! (`codec/api/wels/`; BSD 2-clause license, copyright Cisco Systems; the
//! notice is kept below). Two ABIs are bound, one per soname:
//!
//! - `libopenh264.so.8` (2.6.0 and later): the `v2.7.0` header; `v2.6.0`
//!   gives the same numbers.
//! - `libopenh264.so.7` (2.3.1 to 2.5.x): the same header without the PSNR
//!   fields 2.6.0 added (`git diff v2.5.0 v2.6.0 -- codec/api`). Of the
//!   structs AUV passes, only [`SLayerBSInfo`] changes layout, so its PSNR
//!   array is a const parameter: 3 floats on `.so.8`, none on `.so.7`. The
//!   other structs are the `.so.8` ones; the `.so.7` library reads and writes
//!   their shared prefix only (`SEncParamExt`, `SSourcePicture` and
//!   `SFrameBSInfo` only grew at the end).
//!
//! Every struct keeps the header's size and alignment, and the fields AUV
//! sets or reads sit at the header's offsets. Everything else is opaque
//! padding. The `const` assertions at the end hold the numbers `sizeof`,
//! `_Alignof` and `offsetof` gave for the real headers of `v2.7.0`,
//! `v2.6.0`, `v2.5.0` and `v2.3.1` (Apple clang 21, `-target
//! x86_64-linux-gnu` and `-target aarch64-linux-gnu`, identical on both;
//! Debian bookworm's gcc 12.2 on x86_64 and aarch64 Linux agrees,
//! 2026-12-25). A field added here must get its assertion from the header
//! the same way, not from this file.
//!
//! NOTICE(openh264-sys-subset): like `nvenc_sys`, a wrong offset here is a
//! silent memory error, so the assertions are the contract. A new soname
//! (`.so.9`) is a new ABI by openh264's own versioning: bind it from its
//! header, do not probe it blindly.
//!
//! Copyright (c) 2013, Cisco Systems. All rights reserved.
//!
//! Redistribution and use in source and binary forms, with or without
//! modification, are permitted provided that the following conditions are
//! met:
//!
//! * Redistributions of source code must retain the above copyright notice,
//!   this list of conditions and the following disclaimer.
//!
//! * Redistributions in binary form must reproduce the above copyright
//!   notice, this list of conditions and the following disclaimer in the
//!   documentation and/or other materials provided with the distribution.
//!
//! THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS
//! IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO,
//! THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR
//! PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR
//! CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL,
//! EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO,
//! PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR
//! PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF
//! LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING
//! NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
//! SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.

// Header names are kept as they are, so the code reads against the header.
#![allow(non_camel_case_types, non_snake_case, clippy::upper_case_acronyms)]

use std::ffi::{c_int, c_void};
use std::mem::{align_of, offset_of, size_of};

/// `ENCODER_OPTION_TRACE_LEVEL`, set with a `WELS_LOG_*` level.
pub(super) const ENCODER_OPTION_TRACE_LEVEL: c_int = 25;
pub(super) const WELS_LOG_ERROR: c_int = 1;
pub(super) const VIDEO_FORMAT_I420: c_int = 23;
pub(super) const VIDEO_FRAME_TYPE_IDR: c_int = 1;
pub(super) const VIDEO_FRAME_TYPE_SKIP: c_int = 4;
pub(super) const SCREEN_CONTENT_REAL_TIME: c_int = 1;
pub(super) const RC_BITRATE_MODE: c_int = 1;
pub(super) const PRO_BASELINE: c_int = 66;
pub(super) const CONSTANT_ID: c_int = 0;
pub(super) const SM_FIXEDSLCNUM_SLICE: c_int = 1;
/// `cmResultSuccess`, the `int` status of the encoder calls.
pub(super) const CM_RESULT_SUCCESS: c_int = 0;
/// `MAX_LAYER_NUM_OF_FRAME`: the length of `SFrameBSInfo::sLayerInfo`.
pub(super) const MAX_LAYER_NUM_OF_FRAME: usize = 128;
/// H.273 code points of BT.709 (`CP_BT709`, `TRC_BT709`, `CM_BT709`).
pub(super) const BT709: u8 = 1;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct OpenH264Version {
  pub(super) uMajor: u32,
  pub(super) uMinor: u32,
  pub(super) uRevision: u32,
  pub(super) uReserved: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct SSliceArgument {
  pub(super) uiSliceMode: c_int,
  pub(super) uiSliceNum: u32,
  _rest: [u32; 36],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct SSpatialLayerConfig {
  pub(super) iVideoWidth: c_int,
  pub(super) iVideoHeight: c_int,
  pub(super) fFrameRate: f32,
  pub(super) iSpatialBitrate: c_int,
  pub(super) iMaxSpatialBitrate: c_int,
  pub(super) uiProfileIdc: c_int,
  pub(super) uiLevelIdc: c_int,
  iDLayerQp: c_int,
  pub(super) sSliceArgument: SSliceArgument,
  pub(super) bVideoSignalTypePresent: bool,
  pub(super) uiVideoFormat: u8,
  pub(super) bFullRange: bool,
  pub(super) bColorDescriptionPresent: bool,
  pub(super) uiColorPrimaries: u8,
  pub(super) uiTransferCharacteristics: u8,
  pub(super) uiColorMatrix: u8,
  _aspect_ratio: [u8; 9],
}

/// `SEncParamExt`, the full encoder configuration. Filled by
/// `GetDefaultParams` first, so the opaque runs keep openh264's defaults.
#[repr(C)]
pub(super) struct SEncParamExt {
  pub(super) iUsageType: c_int,
  pub(super) iPicWidth: c_int,
  pub(super) iPicHeight: c_int,
  pub(super) iTargetBitrate: c_int,
  pub(super) iRCMode: c_int,
  pub(super) fMaxFrameRate: f32,
  pub(super) iTemporalLayerNum: c_int,
  pub(super) iSpatialLayerNum: c_int,
  pub(super) sSpatialLayers: [SSpatialLayerConfig; 4],
  iComplexityMode: c_int,
  pub(super) uiIntraPeriod: u32,
  iNumRefFrame: c_int,
  pub(super) eSpsPpsIdStrategy: c_int,
  pub(super) bPrefixNalAddingCtrl: bool,
  pub(super) bEnableSSEI: bool,
  _before_entropy: [u8; 6],
  pub(super) iEntropyCodingModeFlag: c_int,
  pub(super) bEnableFrameSkip: bool,
  _before_max_bitrate: [u8; 3],
  pub(super) iMaxBitrate: c_int,
  _before_threads: [u32; 6],
  pub(super) iMultipleThreadIdc: u16,
  _rest: [u8; 30],
}

/// `SSourcePicture`: one input picture in planes.
#[repr(C)]
pub(super) struct SSourcePicture {
  pub(super) iColorFormat: c_int,
  pub(super) iStride: [c_int; 4],
  pub(super) pData: [*mut u8; 4],
  pub(super) iPicWidth: c_int,
  pub(super) iPicHeight: c_int,
  /// Milliseconds.
  pub(super) uiTimeStamp: i64,
  /// `bPsnrY`, `bPsnrU`, `bPsnrV` (2.6.0 and later), left false.
  _psnr: [u8; 3],
}

/// `SLayerBSInfo`: one layer of an encoded frame. `PSNR` is the length of
/// `rPsnr`: 3 on `libopenh264.so.8`, 0 on `.so.7`, which predates it.
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct SLayerBSInfo<const PSNR: usize> {
  _ids: [u8; 3],
  pub(super) eFrameType: c_int,
  pub(super) uiLayerType: u8,
  iSubSeqId: c_int,
  pub(super) iNalCount: c_int,
  /// Bytes of each NAL unit, start code included.
  pub(super) pNalLengthInByte: *mut c_int,
  pub(super) pBsBuf: *mut u8,
  rPsnr: [f32; PSNR],
}

/// `SFrameBSInfo`: the layers one `EncodeFrame` produced.
#[repr(C)]
pub(super) struct SFrameBSInfo<const PSNR: usize> {
  pub(super) iLayerNum: c_int,
  pub(super) sLayerInfo: [SLayerBSInfo<PSNR>; MAX_LAYER_NUM_OF_FRAME],
  pub(super) eFrameType: c_int,
  pub(super) iFrameSizeInBytes: c_int,
  uiTimeStamp: i64,
}

/// `SFrameBSInfo` of `libopenh264.so.8` (2.6.0 and later).
pub(super) type SFrameBSInfo8 = SFrameBSInfo<3>;
/// `SFrameBSInfo` of `libopenh264.so.7` (2.3.1 to 2.5.x).
pub(super) type SFrameBSInfo7 = SFrameBSInfo<0>;

/// `ISVCEncoder` in C: a pointer to the vtable. Every entry takes the
/// `ISVCEncoder*` it was read from.
pub(super) type ISVCEncoder = *const ISVCEncoderVtbl;

/// `ISVCEncoderVtbl`: the C view of the C++ `ISVCEncoder` vtable, whose
/// virtual destructor comes last.
#[repr(C)]
pub(super) struct ISVCEncoderVtbl {
  _Initialize: *const c_void,
  pub(super) InitializeExt: unsafe extern "C" fn(*mut ISVCEncoder, *const SEncParamExt) -> c_int,
  pub(super) GetDefaultParams: unsafe extern "C" fn(*mut ISVCEncoder, *mut SEncParamExt) -> c_int,
  pub(super) Uninitialize: unsafe extern "C" fn(*mut ISVCEncoder) -> c_int,
  /// The last argument is the soname's `SFrameBSInfo`.
  pub(super) EncodeFrame: unsafe extern "C" fn(*mut ISVCEncoder, *const SSourcePicture, *mut c_void) -> c_int,
  _EncodeParameterSets: *const c_void,
  /// NOTICE(openh264-force-intra-layer): the C header declares
  /// `ForceIntraFrame (ISVCEncoder*, bool bIDR)`, but the one
  /// implementation is the C++ `ForceIntraFrame (bool bIDR, int iLayerId)`
  /// (`codec/encoder/plus/src/welsEncoderExt.cpp:491`), which reads
  /// `iLayerId` from whatever the register holds. AUV passes the C++
  /// default, -1 (all layers).
  pub(super) ForceIntraFrame: unsafe extern "C" fn(*mut ISVCEncoder, bool, c_int) -> c_int,
  pub(super) SetOption: unsafe extern "C" fn(*mut ISVCEncoder, c_int, *mut c_void) -> c_int,
  _GetOption: *const c_void,
}

/// The decoder subset the live test decodes the encoder's output with.
#[cfg(test)]
pub(super) mod decoder {
  use std::ffi::{c_char, c_int, c_long, c_void};
  use std::mem::{align_of, offset_of, size_of};

  pub(crate) const DS_ERROR_FREE: c_int = 0;

  #[repr(C)]
  pub(crate) struct SVideoProperty {
    pub(crate) size: u32,
    pub(crate) eVideoBsType: c_int,
  }

  #[repr(C)]
  pub(crate) struct SDecodingParam {
    pub(crate) pFileNameRestructed: *mut c_char,
    pub(crate) uiCpuLoad: u32,
    pub(crate) uiTargetDqLayer: u8,
    pub(crate) eEcActiveIdc: c_int,
    pub(crate) bParseOnly: bool,
    pub(crate) sVideoProperty: SVideoProperty,
  }

  #[repr(C)]
  pub(crate) struct SSysMEMBuffer {
    pub(crate) iWidth: c_int,
    pub(crate) iHeight: c_int,
    pub(crate) iFormat: c_int,
    pub(crate) iStride: [c_int; 2],
  }

  #[repr(C)]
  pub(crate) struct SBufferInfo {
    pub(crate) iBufferStatus: c_int,
    pub(crate) uiInBsTimeStamp: u64,
    pub(crate) uiOutYuvTimeStamp: u64,
    pub(crate) UsrData: SSysMEMBuffer,
    pub(crate) pDst: [*mut u8; 3],
  }

  pub(crate) type ISVCDecoder = *const ISVCDecoderVtbl;

  #[repr(C)]
  pub(crate) struct ISVCDecoderVtbl {
    pub(crate) Initialize: unsafe extern "C" fn(*mut ISVCDecoder, *const SDecodingParam) -> c_long,
    pub(crate) Uninitialize: unsafe extern "C" fn(*mut ISVCDecoder) -> c_long,
    _DecodeFrame: *const c_void,
    pub(crate) DecodeFrameNoDelay: unsafe extern "C" fn(*mut ISVCDecoder, *const u8, c_int, *mut *mut u8, *mut SBufferInfo) -> c_int,
    _rest: [*const c_void; 6],
  }

  const _: () = assert!(size_of::<SVideoProperty>() == 8 && offset_of!(SVideoProperty, eVideoBsType) == 4);
  const _: () = assert!(size_of::<SDecodingParam>() == 32 && align_of::<SDecodingParam>() == 8);
  const _: () = assert!(offset_of!(SDecodingParam, eEcActiveIdc) == 16 && offset_of!(SDecodingParam, sVideoProperty) == 24);
  const _: () = assert!(size_of::<SSysMEMBuffer>() == 20 && offset_of!(SSysMEMBuffer, iStride) == 12);
  const _: () = assert!(size_of::<SBufferInfo>() == 72 && align_of::<SBufferInfo>() == 8);
  const _: () = assert!(offset_of!(SBufferInfo, UsrData) == 24 && offset_of!(SBufferInfo, pDst) == 48);
  const _: () = assert!(size_of::<ISVCDecoderVtbl>() == 80 && offset_of!(ISVCDecoderVtbl, DecodeFrameNoDelay) == 24);
  const _: () = assert!(offset_of!(ISVCDecoderVtbl, Uninitialize) == 8);
}

/// Zero-initialized parameters: what openh264's own callers start from.
pub(super) fn zeroed<T: Zeroable>() -> T {
  // SAFETY: `Zeroable` is implemented only for the structs above, which are
  // plain integers, floats, bools and raw pointers, and arrays of those, so
  // all zero bits is a valid value.
  unsafe { std::mem::zeroed() }
}

/// Structs of this file for which all-zero bytes are a valid value.
///
/// # Safety
/// Implement only for types whose every field accepts all-zero bits.
pub(super) unsafe trait Zeroable {}

// SAFETY: integers, floats, bools and arrays of those.
unsafe impl Zeroable for SEncParamExt {}
// SAFETY: integers, bools and raw pointers.
unsafe impl Zeroable for SSourcePicture {}
// SAFETY: integers, floats and raw pointers, and arrays of those.
unsafe impl<const PSNR: usize> Zeroable for SFrameBSInfo<PSNR> {}

/// Size and alignment of a struct, and `(field offset, header offset)` pairs.
macro_rules! assert_layout {
  ($type:ty, size $size:literal, align $align:literal $(, $field:ident @ $offset:literal)* $(,)?) => {
    const _: () = assert!(size_of::<$type>() == $size && align_of::<$type>() == $align);
    $(const _: () = assert!(offset_of!($type, $field) == $offset);)*
  };
}

assert_layout!(OpenH264Version, size 16, align 4);
assert_layout!(SSliceArgument, size 152, align 4, uiSliceMode @ 0, uiSliceNum @ 4);
assert_layout!(
  SSpatialLayerConfig, size 200, align 4,
  iVideoWidth @ 0, iVideoHeight @ 4, fFrameRate @ 8, iSpatialBitrate @ 12, iMaxSpatialBitrate @ 16,
  uiProfileIdc @ 20, uiLevelIdc @ 24, sSliceArgument @ 32, bVideoSignalTypePresent @ 184, uiVideoFormat @ 185,
  bFullRange @ 186, bColorDescriptionPresent @ 187, uiColorPrimaries @ 188, uiTransferCharacteristics @ 189,
  uiColorMatrix @ 190,
);
// 920 bytes on `.so.7`, which lacks the trailing PSNR flags.
assert_layout!(
  SEncParamExt, size 924, align 4,
  iUsageType @ 0, iPicWidth @ 4, iPicHeight @ 8, iTargetBitrate @ 12, iRCMode @ 16, fMaxFrameRate @ 20,
  iTemporalLayerNum @ 24, iSpatialLayerNum @ 28, sSpatialLayers @ 32, uiIntraPeriod @ 836, eSpsPpsIdStrategy @ 844,
  bPrefixNalAddingCtrl @ 848, bEnableSSEI @ 849, iEntropyCodingModeFlag @ 856, bEnableFrameSkip @ 860,
  iMaxBitrate @ 864, iMultipleThreadIdc @ 892,
);
// 72 bytes on `.so.7`.
assert_layout!(
  SSourcePicture, size 80, align 8,
  iColorFormat @ 0, iStride @ 4, pData @ 24, iPicWidth @ 56, iPicHeight @ 60, uiTimeStamp @ 64,
);
assert_layout!(
  SLayerBSInfo<3>, size 56, align 8,
  eFrameType @ 4, uiLayerType @ 8, iNalCount @ 16, pNalLengthInByte @ 24, pBsBuf @ 32,
);
assert_layout!(
  SLayerBSInfo<0>, size 40, align 8,
  eFrameType @ 4, uiLayerType @ 8, iNalCount @ 16, pNalLengthInByte @ 24, pBsBuf @ 32,
);
assert_layout!(SFrameBSInfo8, size 7192, align 8, iLayerNum @ 0, sLayerInfo @ 8, eFrameType @ 7176, iFrameSizeInBytes @ 7180);
assert_layout!(SFrameBSInfo7, size 5144, align 8, iLayerNum @ 0, sLayerInfo @ 8, eFrameType @ 5128, iFrameSizeInBytes @ 5132);
assert_layout!(
  ISVCEncoderVtbl, size 72, align 8,
  InitializeExt @ 8, GetDefaultParams @ 16, Uninitialize @ 24, EncodeFrame @ 32, ForceIntraFrame @ 48, SetOption @ 56,
);
