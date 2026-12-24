//! The subset of the NVENC API (`nvEncodeAPI.h`, NVENC SDK API 12.1) that
//! [`super::nvenc`] calls. Hand-maintained, not generated.
//!
//! Source: FFmpeg `nv-codec-headers` tag `n12.1.14.0`,
//! `include/ffnvcodec/nvEncodeAPI.h` (MIT license, copyright NVIDIA
//! Corporation; the notice is kept below).
//!
//! Every struct keeps the header's size and alignment, and the fields AUV
//! sets or reads sit at the header's offsets. Everything else (fields AUV
//! leaves zeroed, reserved words, other codecs' union members) is opaque
//! padding. The `const` assertions at the end hold the numbers `offsetof`,
//! `sizeof` and `_Alignof` printed for the real header; a field added here
//! must get its assertion from the header the same way, not from this file.
//! On 2026-12-25 a C program that prints every asserted size, alignment and
//! offset was built against the header with gcc 14.4.0 (`gcc:14` image)
//! natively for `x86_64-linux-gnu` and for `aarch64-linux-gnu`. Both targets
//! printed the same numbers, and they match the 2026-12-24 x86_64 run (gcc
//! 14), so one set of assertions covers both; `super` builds this module
//! only for those two architectures.
//!
//! NOTICE(nvenc-sys-subset): the generated bindings of the original branch
//! were 8,834 lines for about 15 types; bindgen at build time would need
//! libclang and the header on every build host. A wrong offset here is a
//! silent memory error, so the assertions are the contract: regenerate them
//! with the header when the API version moves.
//!
//! Copyright (c) 2010-2023 NVIDIA Corporation. Permission is hereby granted,
//! free of charge, to any person obtaining a copy of this software and
//! associated documentation files (the "Software"), to deal in the Software
//! without restriction, including without limitation the rights to use,
//! copy, modify, merge, publish, distribute, sublicense, and/or sell copies
//! of the software, and to permit persons to whom the Software is furnished
//! to do so, subject to the following conditions: The above copyright notice
//! and this permission notice shall be included in all copies or
//! substantial portions of the Software. THE SOFTWARE IS PROVIDED "AS IS",
//! WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT
//! LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR
//! PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT
//! HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN
//! AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN
//! CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
//! SOFTWARE.

// Header names are kept as they are, so the code reads against the header.
#![allow(non_camel_case_types, non_snake_case, clippy::upper_case_acronyms)]

use std::ffi::c_void;
use std::mem::{align_of, offset_of, size_of};

pub(super) type NVENCSTATUS = u32;
pub(super) type NV_ENC_INPUT_PTR = *mut c_void;
pub(super) type NV_ENC_OUTPUT_PTR = *mut c_void;

pub(super) const NV_ENC_SUCCESS: NVENCSTATUS = 0;
pub(super) const NV_ENC_DEVICE_TYPE_CUDA: u32 = 1;
/// Packed 8-bit RGBA with R in the lowest byte (`NV_ENC_BUFFER_FORMAT_ABGR`).
pub(super) const NV_ENC_BUFFER_FORMAT_ABGR: u32 = 0x1000_0000;
pub(super) const NV_ENC_PARAMS_RC_CBR: u32 = 2;
pub(super) const NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY: u32 = 3;
pub(super) const NV_ENC_PIC_STRUCT_FRAME: u32 = 1;
pub(super) const NV_ENC_PIC_TYPE_IDR: u32 = 3;
pub(super) const NV_ENC_PIC_FLAG_FORCEIDR: u32 = 0x2;
pub(super) const NV_ENC_PIC_FLAG_OUTPUT_SPSPPS: u32 = 0x4;
pub(super) const NV_ENC_PIC_FLAG_EOS: u32 = 0x8;

pub(super) const NVENCAPI_MAJOR_VERSION: u32 = 12;
pub(super) const NVENCAPI_MINOR_VERSION: u32 = 1;
pub(super) const NVENCAPI_VERSION: u32 = NVENCAPI_MAJOR_VERSION | (NVENCAPI_MINOR_VERSION << 24);

/// `NVENCAPI_STRUCT_VERSION(ver)`.
const fn struct_version(version: u32) -> u32 {
  NVENCAPI_VERSION | (version << 16) | (0x7 << 28)
}

// `*_VER` macros; the high bit marks structs whose layout changed in a way
// the driver must be told about.
pub(super) const NV_ENCODE_API_FUNCTION_LIST_VER: u32 = struct_version(2);
pub(super) const NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS_VER: u32 = struct_version(1);
pub(super) const NV_ENC_PRESET_CONFIG_VER: u32 = struct_version(4) | (1 << 31);
pub(super) const NV_ENC_CONFIG_VER: u32 = struct_version(8) | (1 << 31);
pub(super) const NV_ENC_INITIALIZE_PARAMS_VER: u32 = struct_version(6) | (1 << 31);
pub(super) const NV_ENC_CREATE_INPUT_BUFFER_VER: u32 = struct_version(1);
pub(super) const NV_ENC_CREATE_BITSTREAM_BUFFER_VER: u32 = struct_version(1);
pub(super) const NV_ENC_LOCK_INPUT_BUFFER_VER: u32 = struct_version(1);
pub(super) const NV_ENC_PIC_PARAMS_VER: u32 = struct_version(6) | (1 << 31);
pub(super) const NV_ENC_LOCK_BITSTREAM_VER: u32 = struct_version(1) | (1 << 31);

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct GUID {
  pub(super) Data1: u32,
  pub(super) Data2: u16,
  pub(super) Data3: u16,
  pub(super) Data4: [u8; 8],
}

pub(super) const NV_ENC_CODEC_H264_GUID: GUID = GUID {
  Data1: 0x6bc8_2762,
  Data2: 0x4e63,
  Data3: 0x4ca4,
  Data4: [0xaa, 0x85, 0x1e, 0x50, 0xf3, 0x21, 0xf6, 0xbf],
};
pub(super) const NV_ENC_H264_PROFILE_HIGH_GUID: GUID = GUID {
  Data1: 0xe7cb_c309,
  Data2: 0x4f7a,
  Data3: 0x4b89,
  Data4: [0xaf, 0x2a, 0xd5, 0x37, 0xc9, 0x2b, 0xe3, 0x10],
};
pub(super) const NV_ENC_PRESET_P3_GUID: GUID = GUID {
  Data1: 0x3685_0110,
  Data2: 0x3a07,
  Data3: 0x441f,
  Data4: [0x94, 0xd5, 0x36, 0x70, 0x63, 0x1f, 0x91, 0xf6],
};

type Encoder = *mut c_void;

/// `NV_ENCODE_API_FUNCTION_LIST`: the entry points AUV calls, in their header
/// slots; the other slots are opaque.
#[repr(C)]
pub(super) struct NV_ENCODE_API_FUNCTION_LIST {
  pub(super) version: u32,
  reserved: u32,
  _slots_0: [*mut c_void; 11],
  pub(super) nvEncInitializeEncoder: Option<unsafe extern "C" fn(Encoder, *mut NV_ENC_INITIALIZE_PARAMS) -> NVENCSTATUS>,
  pub(super) nvEncCreateInputBuffer: Option<unsafe extern "C" fn(Encoder, *mut NV_ENC_CREATE_INPUT_BUFFER) -> NVENCSTATUS>,
  pub(super) nvEncDestroyInputBuffer: Option<unsafe extern "C" fn(Encoder, NV_ENC_INPUT_PTR) -> NVENCSTATUS>,
  pub(super) nvEncCreateBitstreamBuffer: Option<unsafe extern "C" fn(Encoder, *mut NV_ENC_CREATE_BITSTREAM_BUFFER) -> NVENCSTATUS>,
  pub(super) nvEncDestroyBitstreamBuffer: Option<unsafe extern "C" fn(Encoder, NV_ENC_OUTPUT_PTR) -> NVENCSTATUS>,
  pub(super) nvEncEncodePicture: Option<unsafe extern "C" fn(Encoder, *mut NV_ENC_PIC_PARAMS) -> NVENCSTATUS>,
  pub(super) nvEncLockBitstream: Option<unsafe extern "C" fn(Encoder, *mut NV_ENC_LOCK_BITSTREAM) -> NVENCSTATUS>,
  pub(super) nvEncUnlockBitstream: Option<unsafe extern "C" fn(Encoder, NV_ENC_OUTPUT_PTR) -> NVENCSTATUS>,
  pub(super) nvEncLockInputBuffer: Option<unsafe extern "C" fn(Encoder, *mut NV_ENC_LOCK_INPUT_BUFFER) -> NVENCSTATUS>,
  pub(super) nvEncUnlockInputBuffer: Option<unsafe extern "C" fn(Encoder, NV_ENC_INPUT_PTR) -> NVENCSTATUS>,
  _slots_1: [*mut c_void; 6],
  pub(super) nvEncDestroyEncoder: Option<unsafe extern "C" fn(Encoder) -> NVENCSTATUS>,
  _slots_2: [*mut c_void; 1],
  pub(super) nvEncOpenEncodeSessionEx: Option<unsafe extern "C" fn(*mut NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS, *mut Encoder) -> NVENCSTATUS>,
  _slots_3: [*mut c_void; 9],
  pub(super) nvEncGetEncodePresetConfigEx: Option<unsafe extern "C" fn(Encoder, GUID, GUID, u32, *mut NV_ENC_PRESET_CONFIG) -> NVENCSTATUS>,
  _slots_4: [*mut c_void; 278],
}

#[repr(C)]
pub(super) struct NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS {
  pub(super) version: u32,
  pub(super) deviceType: u32,
  pub(super) device: *mut c_void,
  reserved: *mut c_void,
  pub(super) apiVersion: u32,
  _rest: [u32; 381],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct NV_ENC_RC_PARAMS {
  pub(super) version: u32,
  pub(super) rateControlMode: u32,
  _constQP: [u32; 3],
  pub(super) averageBitRate: u32,
  pub(super) maxBitRate: u32,
  pub(super) vbvBufferSize: u32,
  pub(super) vbvInitialDelay: u32,
  _rest: [u32; 23],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct NV_ENC_CONFIG_H264_VUI_PARAMETERS {
  _before: [u32; 12],
  pub(super) bitstreamRestrictionFlag: u32,
  _rest: [u32; 15],
}

/// `NV_ENC_CONFIG_H264`. Its first word holds the header's bit fields; only
/// `repeatSPSPPS` is set, through [`Self::set_repeatSPSPPS`].
#[repr(C, align(8))]
#[derive(Clone, Copy)]
pub(super) struct NV_ENC_CONFIG_H264 {
  bit_fields: u32,
  pub(super) level: u32,
  pub(super) idrPeriod: u32,
  _before_vui: [u32; 15],
  pub(super) h264VUIParameters: NV_ENC_CONFIG_H264_VUI_PARAMETERS,
  _ltr: [u32; 2],
  pub(super) chromaFormatIDC: u32,
  _rest: [u32; 399],
}

impl NV_ENC_CONFIG_H264 {
  /// `repeatSPSPPS : 1` is bit 12 of the first word (gcc sets 0x1000 for it).
  const REPEAT_SPS_PPS: u32 = 1 << 12;

  pub(super) fn set_repeatSPSPPS(&mut self, on: bool) {
    if on {
      self.bit_fields |= Self::REPEAT_SPS_PPS;
    } else {
      self.bit_fields &= !Self::REPEAT_SPS_PPS;
    }
  }
}

/// `NV_ENC_CONFIG`. `encodeCodecConfig` is the `NV_ENC_CODEC_CONFIG` union;
/// its H.264 member has the union's full size, so it stands for the union.
#[repr(C, align(8))]
#[derive(Clone, Copy)]
pub(super) struct NV_ENC_CONFIG {
  pub(super) version: u32,
  pub(super) profileGUID: GUID,
  pub(super) gopLength: u32,
  pub(super) frameIntervalP: i32,
  _before_rc: [u32; 3],
  pub(super) rcParams: NV_ENC_RC_PARAMS,
  pub(super) encodeCodecConfig: NV_ENC_CONFIG_H264,
  _rest: [u32; 406],
}

#[repr(C, align(8))]
pub(super) struct NV_ENC_PRESET_CONFIG {
  pub(super) version: u32,
  reserved: u32,
  pub(super) presetCfg: NV_ENC_CONFIG,
  _rest: [u32; 384],
}

#[repr(C)]
pub(super) struct NV_ENC_INITIALIZE_PARAMS {
  pub(super) version: u32,
  pub(super) encodeGUID: GUID,
  pub(super) presetGUID: GUID,
  pub(super) encodeWidth: u32,
  pub(super) encodeHeight: u32,
  pub(super) darWidth: u32,
  pub(super) darHeight: u32,
  pub(super) frameRateNum: u32,
  pub(super) frameRateDen: u32,
  enableEncodeAsync: u32,
  pub(super) enablePTD: u32,
  _before_config: [u32; 5],
  pub(super) encodeConfig: *mut NV_ENC_CONFIG,
  pub(super) maxEncodeWidth: u32,
  pub(super) maxEncodeHeight: u32,
  _before_tuning: [u32; 8],
  pub(super) tuningInfo: u32,
  _rest: [u32; 417],
}

#[repr(C)]
pub(super) struct NV_ENC_CREATE_INPUT_BUFFER {
  pub(super) version: u32,
  pub(super) width: u32,
  pub(super) height: u32,
  memoryHeap: u32,
  pub(super) bufferFmt: u32,
  reserved: u32,
  pub(super) inputBuffer: NV_ENC_INPUT_PTR,
  _rest: [u32; 186],
}

#[repr(C)]
pub(super) struct NV_ENC_CREATE_BITSTREAM_BUFFER {
  pub(super) version: u32,
  _before: [u32; 3],
  pub(super) bitstreamBuffer: NV_ENC_OUTPUT_PTR,
  _rest: [u32; 188],
}

#[repr(C)]
pub(super) struct NV_ENC_LOCK_INPUT_BUFFER {
  pub(super) version: u32,
  bit_fields: u32,
  pub(super) inputBuffer: NV_ENC_INPUT_PTR,
  pub(super) bufferDataPtr: *mut c_void,
  pub(super) pitch: u32,
  _rest: [u32; 379],
}

#[repr(C)]
pub(super) struct NV_ENC_PIC_PARAMS {
  pub(super) version: u32,
  pub(super) inputWidth: u32,
  pub(super) inputHeight: u32,
  pub(super) inputPitch: u32,
  pub(super) encodePicFlags: u32,
  pub(super) frameIdx: u32,
  pub(super) inputTimeStamp: u64,
  inputDuration: u64,
  pub(super) inputBuffer: NV_ENC_INPUT_PTR,
  pub(super) outputBitstream: NV_ENC_OUTPUT_PTR,
  completionEvent: *mut c_void,
  pub(super) bufferFmt: u32,
  pub(super) pictureStruct: u32,
  _rest: [u32; 822],
}

#[repr(C, align(8))]
pub(super) struct NV_ENC_LOCK_BITSTREAM {
  pub(super) version: u32,
  bit_fields: u32,
  pub(super) outputBitstream: NV_ENC_OUTPUT_PTR,
  _before_size: [u32; 5],
  pub(super) bitstreamSizeInBytes: u32,
  _before_data: [u32; 4],
  pub(super) bitstreamBufferPtr: *mut c_void,
  pub(super) pictureType: u32,
  _rest: [u32; 371],
}

/// Zero-initialized parameters: the documented starting state of every
/// NVENC parameter struct, which the caller then versions.
pub(super) fn zeroed<T: Zeroable>() -> T {
  // SAFETY: `Zeroable` is implemented only for the structs above, which are
  // plain integers, pointers, `Option<fn>` and arrays of those, so all
  // zero bits is a valid value (null pointers, `None` entry points).
  unsafe { std::mem::zeroed() }
}

/// Structs of this file for which all-zero bytes are a valid value.
///
/// # Safety
/// Implement only for types whose every field accepts all-zero bits.
pub(super) unsafe trait Zeroable {}

// SAFETY: integers, pointers, `Option<fn>` and arrays of those.
unsafe impl Zeroable for NV_ENCODE_API_FUNCTION_LIST {}
// SAFETY: integers, pointers, `Option<fn>` and arrays of those.
unsafe impl Zeroable for NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS {}
// SAFETY: integers, pointers, `Option<fn>` and arrays of those.
unsafe impl Zeroable for NV_ENC_PRESET_CONFIG {}
// SAFETY: integers, pointers, `Option<fn>` and arrays of those.
unsafe impl Zeroable for NV_ENC_INITIALIZE_PARAMS {}
// SAFETY: integers, pointers, `Option<fn>` and arrays of those.
unsafe impl Zeroable for NV_ENC_CREATE_INPUT_BUFFER {}
// SAFETY: integers, pointers, `Option<fn>` and arrays of those.
unsafe impl Zeroable for NV_ENC_CREATE_BITSTREAM_BUFFER {}
// SAFETY: integers, pointers, `Option<fn>` and arrays of those.
unsafe impl Zeroable for NV_ENC_LOCK_INPUT_BUFFER {}
// SAFETY: integers, pointers, `Option<fn>` and arrays of those.
unsafe impl Zeroable for NV_ENC_PIC_PARAMS {}
// SAFETY: integers, pointers, `Option<fn>` and arrays of those.
unsafe impl Zeroable for NV_ENC_LOCK_BITSTREAM {}

/// Size and alignment of a struct, and `(field offset, header offset)` pairs.
macro_rules! assert_layout {
  ($type:ty, size $size:literal, align $align:literal $(, $field:ident @ $offset:literal)* $(,)?) => {
    const _: () = assert!(size_of::<$type>() == $size && align_of::<$type>() == $align);
    $(const _: () = assert!(offset_of!($type, $field) == $offset);)*
  };
}

assert_layout!(GUID, size 16, align 4);
assert_layout!(
  NV_ENCODE_API_FUNCTION_LIST, size 2552, align 8,
  nvEncInitializeEncoder @ 96, nvEncCreateInputBuffer @ 104, nvEncDestroyInputBuffer @ 112,
  nvEncCreateBitstreamBuffer @ 120, nvEncDestroyBitstreamBuffer @ 128, nvEncEncodePicture @ 136,
  nvEncLockBitstream @ 144, nvEncUnlockBitstream @ 152, nvEncLockInputBuffer @ 160,
  nvEncUnlockInputBuffer @ 168, nvEncDestroyEncoder @ 224, nvEncOpenEncodeSessionEx @ 240,
  nvEncGetEncodePresetConfigEx @ 320,
);
assert_layout!(NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS, size 1552, align 8, deviceType @ 4, device @ 8, apiVersion @ 24);
assert_layout!(NV_ENC_PRESET_CONFIG, size 5128, align 8, presetCfg @ 8);
assert_layout!(
  NV_ENC_CONFIG, size 3584, align 8,
  profileGUID @ 4, gopLength @ 20, frameIntervalP @ 24, rcParams @ 40, encodeCodecConfig @ 168,
);
assert_layout!(
  NV_ENC_RC_PARAMS, size 128, align 4,
  rateControlMode @ 4, averageBitRate @ 20, maxBitRate @ 24, vbvBufferSize @ 28, vbvInitialDelay @ 32,
);
// `NV_ENC_CODEC_CONFIG` is 1792 bytes, align 8: the size of its H.264 member.
assert_layout!(NV_ENC_CONFIG_H264, size 1792, align 8, level @ 4, idrPeriod @ 8, h264VUIParameters @ 72, chromaFormatIDC @ 192);
assert_layout!(NV_ENC_CONFIG_H264_VUI_PARAMETERS, size 112, align 4, bitstreamRestrictionFlag @ 48);
assert_layout!(
  NV_ENC_INITIALIZE_PARAMS, size 1808, align 8,
  encodeGUID @ 4, presetGUID @ 20, encodeWidth @ 36, encodeHeight @ 40, darWidth @ 44, darHeight @ 48,
  frameRateNum @ 52, frameRateDen @ 56, enablePTD @ 64, encodeConfig @ 88, maxEncodeWidth @ 96,
  maxEncodeHeight @ 100, tuningInfo @ 136,
);
assert_layout!(NV_ENC_CREATE_INPUT_BUFFER, size 776, align 8, width @ 4, height @ 8, bufferFmt @ 16, inputBuffer @ 24);
assert_layout!(NV_ENC_CREATE_BITSTREAM_BUFFER, size 776, align 8, bitstreamBuffer @ 16);
assert_layout!(NV_ENC_LOCK_INPUT_BUFFER, size 1544, align 8, inputBuffer @ 8, bufferDataPtr @ 16, pitch @ 24);
assert_layout!(
  NV_ENC_PIC_PARAMS, size 3360, align 8,
  inputWidth @ 4, inputHeight @ 8, inputPitch @ 12, encodePicFlags @ 16, frameIdx @ 20, inputTimeStamp @ 24,
  inputBuffer @ 40, outputBitstream @ 48, bufferFmt @ 64, pictureStruct @ 68,
);
assert_layout!(
  NV_ENC_LOCK_BITSTREAM, size 1552, align 8,
  outputBitstream @ 8, bitstreamSizeInBytes @ 36, bitstreamBufferPtr @ 56, pictureType @ 64,
);
