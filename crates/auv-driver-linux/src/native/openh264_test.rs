use std::sync::Mutex;
use std::time::{Duration, Instant};

use auv_driver_common::geometry::Rect;
use auv_driver_common::{DriverError, FramePixels, FrameTime};
use auv_video::h264::{NalType, annex_b_nal_units};

use super::*;

#[test]
fn each_soname_binds_only_its_known_releases() {
  let version = |major, minor, revision| sys::OpenH264Version {
    uMajor: major,
    uMinor: minor,
    uRevision: revision,
    uReserved: 0,
  };

  // `SHAREDLIB_MAJORVERSION` of the openh264 Makefile: 7 from 2.3.1, 8 from 2.6.0.
  assert!(!Abi::So7.binds(version(2, 3, 0)), "2.3.0 is libopenh264.so.6");
  assert!(Abi::So7.binds(version(2, 3, 1)));
  assert!(Abi::So7.binds(version(2, 5, 0)));
  assert!(!Abi::So7.binds(version(2, 6, 0)), "2.6.0 added the PSNR fields");
  assert!(Abi::So8.binds(version(2, 6, 0)));
  assert!(Abi::So8.binds(version(2, 7, 0)));
  assert!(!Abi::So8.binds(version(2, 5, 0)));
  assert!(!Abi::So8.binds(version(3, 0, 0)));
}

/// One pixel per corner of a 2x2 frame.
fn rgba_2x2(pixels: [[u8; 3]; 4]) -> Vec<u8> {
  pixels.iter().flat_map(|[r, g, b]| [*r, *g, *b, 0xff]).collect()
}

#[test]
fn rgba_converts_to_bt709_limited_range_i420() {
  let mut i420 = Vec::new();
  // H.709 Table 4 (limited range, 8-bit): white 235/128/128, black 16, red
  // 63/102/240 (0.2126 * 219 + 16 = 62.6; 128 - 0.1146 * 224 = 102.3).
  for (rgb, expected) in [
    ([255, 255, 255], [235, 128, 128]),
    ([0, 0, 0], [16, 128, 128]),
    ([255, 0, 0], [63, 102, 240]),
  ] {
    rgba_to_i420(&rgba_2x2([rgb; 4]), PixelSize::new(2, 2), &mut i420).unwrap();

    assert_eq!(
      i420,
      [
        expected[0],
        expected[0],
        expected[0],
        expected[0],
        expected[1],
        expected[2]
      ],
      "{rgb:?}"
    );
  }
}

#[test]
fn chroma_is_the_mean_of_its_2x2_block_and_luma_is_per_pixel() {
  let mut i420 = Vec::new();
  rgba_to_i420(&rgba_2x2([[255, 0, 0], [255, 0, 0], [0, 0, 0], [0, 0, 0]]), PixelSize::new(2, 2), &mut i420).unwrap();

  // Half red, half black: luma per pixel, chroma halfway to red's.
  assert_eq!(&i420[..4], &[63, 63, 16, 16]);
  assert_eq!(&i420[4..], &[115, 184]);
}

#[test]
fn planes_follow_each_other_at_their_own_widths() {
  let size = PixelSize::new(4, 2);
  let rgba = (0..8)
    .flat_map(|x| {
      if x % 4 < 2 {
        [0, 0, 0, 0xff]
      } else {
        [255, 255, 255, 0xff]
      }
    })
    .collect::<Vec<_>>();
  let mut i420 = Vec::new();

  rgba_to_i420(&rgba, size, &mut i420).unwrap();

  assert_eq!(i420, [16, 16, 235, 235, 16, 16, 235, 235, 128, 128, 128, 128]);
}

#[test]
fn frames_that_are_odd_or_short_are_refused() {
  let mut i420 = Vec::new();

  assert!(rgba_to_i420(&[0; 3 * 2 * 4], PixelSize::new(3, 2), &mut i420).is_err());
  assert!(rgba_to_i420(&[0; 15], PixelSize::new(2, 2), &mut i420).is_err());
}

/// A frame of two layers in the soname's layout, as openh264 writes an IDR:
/// SPS and PPS, then the slice.
fn joins_layers<const PSNR: usize>() {
  let mut parameter_sets = vec![0, 0, 0, 1, 0x67, 0xaa, 0, 0, 0, 1, 0x68, 0xbb];
  let mut parameter_set_lengths = [6, 6];
  let mut slice = vec![0, 0, 0, 1, 0x65, 0xcc, 0xdd];
  let mut slice_lengths = [7];
  let mut info: Box<sys::SFrameBSInfo<PSNR>> = Box::new(sys::zeroed());
  info.iLayerNum = 2;
  info.eFrameType = sys::VIDEO_FRAME_TYPE_IDR;
  info.iFrameSizeInBytes = 19;
  info.sLayerInfo[0].iNalCount = 2;
  info.sLayerInfo[0].pNalLengthInByte = parameter_set_lengths.as_mut_ptr();
  info.sLayerInfo[0].pBsBuf = parameter_sets.as_mut_ptr();
  info.sLayerInfo[1].iNalCount = 1;
  info.sLayerInfo[1].pNalLengthInByte = slice_lengths.as_mut_ptr();
  info.sLayerInfo[1].pBsBuf = slice.as_mut_ptr();

  let (data, key) = access_unit(&info).unwrap().expect("an encoded frame");

  assert!(key);
  assert_eq!(data, [parameter_sets, slice].concat());
}

#[test]
fn layers_are_joined_into_one_access_unit_in_both_abis() {
  joins_layers::<0>();
  joins_layers::<3>();
}

#[test]
fn a_skipped_frame_has_no_access_unit() {
  let mut info: Box<sys::SFrameBSInfo8> = Box::new(sys::zeroed());
  info.eFrameType = sys::VIDEO_FRAME_TYPE_SKIP;

  assert!(access_unit(&info).unwrap().is_none());
}

#[derive(Default)]
struct Chunks(Mutex<Vec<EncodedChunk>>);

impl EncodedSink for Chunks {
  fn chunk(&self, chunk: EncodedChunk) {
    self.0.lock().unwrap().push(chunk);
  }

  fn failed(&self, error: DriverError) {
    panic!("encoder failed: {error}");
  }
}

fn config(size: PixelSize, target_bitrate_kbps: u32) -> VideoEncoderConfig {
  VideoEncoderConfig {
    codec: VideoCodec::H264,
    size,
    target_bitrate_kbps,
    frame_rate: std::num::NonZeroU32::new(60).unwrap(),
    keyframe_interval_ms: 1000,
  }
}

struct Named(EncoderInfo);

impl VideoEncoder for Named {
  fn info(&self) -> &EncoderInfo {
    &self.0
  }

  fn encode(&mut self, _frame: &StreamFrame, _key_frame: KeyFrame) -> DriverResult<()> {
    Ok(())
  }

  fn finish(&mut self) -> DriverResult<()> {
    Ok(())
  }
}

#[test]
fn an_open_nvenc_encoder_is_kept() {
  let named = Named(EncoderInfo {
    name: "nvenc.test".to_string(),
    hardware: true,
    fallback_reason: None,
  });
  let encoder = fall_back(Ok(Box::new(named)), config(PixelSize::new(640, 360), 4000), Arc::new(Chunks::default())).unwrap();

  assert_eq!(encoder.info().name, "nvenc.test");
}

#[test]
fn an_invalid_configuration_does_not_fall_back() {
  let nvenc = Err(crate::error::invalid_input("NVENC needs an even coded size, got 641x360"));

  let Err(error) = fall_back(nvenc, config(PixelSize::new(641, 360), 4000), Arc::new(Chunks::default())) else {
    panic!("an odd size opens no encoder");
  };

  assert!(matches!(&error, DriverError::InvalidInput { message } if message.contains("NVENC")), "{error:?}");
}

#[test]
fn an_odd_coded_size_is_refused_before_the_library_is_opened() {
  let Err(error) = Openh264Encoder::open(config(PixelSize::new(640, 361), 4000), Arc::new(Chunks::default()), None) else {
    panic!("an odd height does not open");
  };

  assert!(matches!(&error, DriverError::InvalidInput { message } if message.contains("openh264")), "{error:?}");
}

#[test]
fn the_fallback_reason_names_why_nvenc_did_not_open() {
  let reason = fallback_reason(&DriverError::unsupported("NVENC video encoding without an NVIDIA GPU"));

  assert_eq!(reason, "no hardware H.264 encoder; NVENC: NVENC video encoding without an NVIDIA GPU is not supported by this driver");
}

#[test]
fn neither_encoder_unsupported_names_both_and_how_to_get_one() {
  let error = neither(
    &DriverError::unsupported("NVENC video encoding without an NVIDIA GPU"),
    DriverError::unsupported("openh264 video encoding without Cisco's libopenh264"),
  );

  let DriverError::Unsupported {
    operation,
    recovery,
  } = &error
  else {
    panic!("both unsupported stays unsupported: {error:?}");
  };
  assert_eq!(
    *operation,
    "H.264 stream encoding (tried NVENC: NVENC video encoding without an NVIDIA GPU; then openh264: openh264 video encoding without \
     Cisco's libopenh264)"
  );
  assert_eq!(*recovery, Some(INSTALL_RECOVERY));
  // The same pair reuses one interned string.
  let again = neither(
    &DriverError::unsupported("NVENC video encoding without an NVIDIA GPU"),
    DriverError::unsupported("openh264 video encoding without Cisco's libopenh264"),
  );
  assert!(matches!(again, DriverError::Unsupported { operation: again, .. } if std::ptr::eq(again, *operation)));
}

#[test]
fn a_failing_encoder_among_the_two_is_a_backend_error_naming_both() {
  let error = neither(&backend("nvEncOpenEncodeSessionEx failed with NVENCSTATUS 10"), DriverError::unsupported("openh264 video encoding"));

  assert!(
    matches!(&error, DriverError::Backend { message } if message
      == "no H.264 stream encoder opened: NVENC: nvEncOpenEncodeSessionEx failed with NVENCSTATUS 10; openh264: openh264 video \
          encoding is not supported by this driver"),
    "{error:?}"
  );
}

struct Pixels(image::RgbaImage);

impl FramePixels for Pixels {
  fn to_rgba(&self) -> DriverResult<image::RgbaImage> {
    Ok(self.0.clone())
  }

  fn as_any(&self) -> &dyn std::any::Any {
    self
  }
}

fn frame(index: u32, image: image::RgbaImage) -> StreamFrame {
  let (width, height) = image.dimensions();
  StreamFrame {
    time: FrameTime {
      // 60 fps in host monotonic ns.
      arrival_time_ns: i64::from(index) * 16_666_667,
      source_sequence: u64::from(index),
      ..FrameTime::default()
    },
    pixel_size: PixelSize::new(width, height),
    bounds: Rect::new(0.0, 0.0, f64::from(width), f64::from(height)),
    scale_factor: 1.0,
    origin: None,
    backend: "test".into(),
    pixels: Arc::new(Pixels(image)),
  }
}

/// Synthetic screen-like content: a moving gradient with a scrolling band
/// of sharp-edged stripes.
fn screen(width: u32, height: u32, index: u32) -> image::RgbaImage {
  image::RgbaImage::from_fn(width, height, |x, y| {
    if (y + index * 4) % 64 < 16 {
      let on = (x / 3 + y) % 2 == 0;
      image::Rgba(if on {
        [20, 20, 20, 0xff]
      } else {
        [240, 240, 240, 0xff]
      })
    } else {
      image::Rgba([(x + index * 8) as u8, (y / 2) as u8, 0x80, 0xff])
    }
  })
}

/// openh264's own decoder, from the same library as the encoder.
struct Decoder {
  decoder: *mut sys::decoder::ISVCDecoder,
  destroy: unsafe extern "C" fn(*mut sys::decoder::ISVCDecoder),
  _openh264: Openh264,
}

impl Decoder {
  fn open() -> Self {
    let openh264 = Openh264::open().expect("openh264 opens");
    // SAFETY: signatures from `codec_api.h`; the library outlives them.
    let (create, destroy) = unsafe {
      (
        symbol::<unsafe extern "C" fn(*mut *mut sys::decoder::ISVCDecoder) -> std::ffi::c_long>(&openh264._library, "WelsCreateDecoder")
          .unwrap(),
        symbol::<unsafe extern "C" fn(*mut sys::decoder::ISVCDecoder)>(&openh264._library, "WelsDestroyDecoder").unwrap(),
      )
    };
    let mut decoder = null_mut();
    // SAFETY: out-pointer to a local.
    assert_eq!(unsafe { create(&mut decoder) }, 0);
    let param = sys::decoder::SDecodingParam {
      pFileNameRestructed: null_mut(),
      uiCpuLoad: 0,
      uiTargetDqLayer: u8::MAX,
      eEcActiveIdc: 0,
      bParseOnly: false,
      sVideoProperty: sys::decoder::SVideoProperty {
        size: size_of::<sys::decoder::SVideoProperty>() as u32,
        eVideoBsType: 0,
      },
    };
    // SAFETY: a created decoder and valid parameters.
    assert_eq!(unsafe { ((**decoder).Initialize)(decoder, &param) }, 0);
    Self {
      decoder,
      destroy,
      _openh264: openh264,
    }
  }

  /// Decodes one access unit into its Y plane, width and height.
  fn decode(&mut self, access_unit: &[u8]) -> Option<(Vec<u8>, usize, usize)> {
    let mut planes = [null_mut(); 3];
    // SAFETY: zero is a valid `SBufferInfo` (integers and null pointers).
    let mut info: sys::decoder::SBufferInfo = unsafe { std::mem::zeroed() };
    // SAFETY: `access_unit` and the out-pointers outlive the call.
    let state = unsafe {
      ((**self.decoder).DecodeFrameNoDelay)(self.decoder, access_unit.as_ptr(), access_unit.len() as c_int, planes.as_mut_ptr(), &mut info)
    };
    assert_eq!(state, sys::decoder::DS_ERROR_FREE, "the access unit decodes");
    if info.iBufferStatus != 1 {
      return None;
    }
    let (width, height, stride) = (info.UsrData.iWidth as usize, info.UsrData.iHeight as usize, info.UsrData.iStride[0] as usize);
    // SAFETY: the decoder hands out `height` rows of `stride` bytes until the next call.
    let rows = unsafe { std::slice::from_raw_parts(info.pDst[0], stride * height) };
    Some((rows.chunks(stride).flat_map(|row| &row[..width]).copied().collect(), width, height))
  }
}

impl Drop for Decoder {
  fn drop(&mut self) {
    // SAFETY: created and initialized in `open`, destroyed once.
    unsafe {
      ((**self.decoder).Uninitialize)(self.decoder);
      (self.destroy)(self.decoder);
    }
  }
}

fn psnr(a: &[u8], b: &[u8]) -> f64 {
  let error = a.iter().zip(b).map(|(a, b)| (f64::from(*a) - f64::from(*b)).powi(2)).sum::<f64>() / a.len() as f64;
  10.0 * (255.0 * 255.0 / error.max(1e-9)).log10()
}

/// A real openh264 encoder on this host, opened through the NVENC fallback
/// and fed synthetic RGBA frames through the same `encode` path the Runner
/// uses; openh264's decoder checks the output. Needs `libopenh264.so.8` or
/// `.so.7` on the loader path.
#[test]
#[ignore = "needs Cisco's libopenh264 (run with --ignored on a host or pod that has it)"]
fn openh264_encodes_rgba_frames_into_decodable_h264_access_units() {
  let size = PixelSize::new(640, 360);
  let sink = Arc::new(Chunks::default());
  let nvenc = Err(DriverError::unsupported("NVENC video encoding without an NVIDIA GPU"));
  let mut encoder = fall_back(nvenc, config(size, 2000), sink.clone()).expect("openh264 opens");
  let info = encoder.info().clone();
  assert!(!info.hardware);
  assert!(info.name.starts_with("openh264.2."), "{}", info.name);
  assert_eq!(
    info.fallback_reason.as_deref(),
    Some("no hardware H.264 encoder; NVENC: NVENC video encoding without an NVIDIA GPU is not supported by this driver")
  );
  let mut sources = Vec::new();
  for index in 0..120_u32 {
    // Every tenth frame comes at twice the coded size, through the scaling
    // path. Same picture: a different one is a scene change, which
    // openh264's screen-content mode codes as an IDR.
    let image = screen(640, 360, index);
    let image = if index % 10 == 9 {
      image::imageops::resize(&image, 1280, 720, image::imageops::FilterType::Nearest)
    } else {
      image
    };
    let scaled = crate::native::portal::rgba_at(&Pixels(image.clone()), size).unwrap();
    let mut i420 = Vec::new();
    rgba_to_i420(scaled.as_raw(), size, &mut i420).unwrap();
    sources.push(i420[..640 * 360].to_vec());
    encoder
      .encode(
        &frame(index, image),
        if index == 100 {
          KeyFrame::Force
        } else {
          KeyFrame::Auto
        },
      )
      .expect("frame encodes");
  }
  encoder.finish().expect("encoder finishes");

  let chunks = sink.0.lock().unwrap();
  assert_eq!(chunks.len(), 120, "one access unit per frame");
  // The first frame, the end of the 1 s GOP at 60 fps, and the forced one.
  let keys = chunks.iter().enumerate().filter(|(_, chunk)| chunk.key).map(|(index, _)| index).collect::<Vec<_>>();
  assert_eq!(keys, [0, 60, 100]);
  for (index, chunk) in chunks.iter().enumerate() {
    assert!(chunk.data.starts_with(&[0, 0, 0, 1]), "chunk {index} is Annex B");
    let types = annex_b_nal_units(&chunk.data).filter_map(NalType::of).map(NalType::value).collect::<Vec<_>>();
    if chunk.key {
      assert_eq!(&types[..2], &[7, 8], "IDR {index} starts with SPS and PPS: {types:?}");
      assert!(types[2..].iter().all(|kind| *kind == 5), "IDR {index} carries IDR slices: {types:?}");
    } else {
      assert!(types.iter().all(|kind| *kind == 1), "frame {index} carries non-IDR slices only: {types:?}");
    }
    assert_eq!(chunk.time.source_sequence, index as u64);
  }
  let sets = auv_video::h264::parameter_sets(&chunks[0].data).expect("SPS and PPS");
  let codec = auv_video::h264::codec_string(sets.sps).expect("a readable SPS");
  assert!(codec.starts_with("avc1.42"), "Baseline profile (profile_idc 66): {codec}");
  // CONSTANT_ID: every IDR repeats the first SPS and PPS byte for byte.
  for key in keys {
    let again = auv_video::h264::parameter_sets(&chunks[key].data).unwrap();
    assert_eq!((again.sps, again.pps), (sets.sps, sets.pps));
  }

  let mut decoder = Decoder::open();
  let mut worst = f64::INFINITY;
  for (index, chunk) in chunks.iter().enumerate() {
    let (luma, width, height) = decoder.decode(&chunk.data).unwrap_or_else(|| panic!("frame {index} decodes without delay"));
    assert_eq!((width, height), (640, 360), "the SPS codes the configured size");
    worst = worst.min(psnr(&luma, &sources[index]));
  }
  eprintln!("openh264 {}: {codec}, worst luma PSNR {worst:.1} dB", info.name);
  assert!(worst > 30.0, "decoded luma follows the source: worst PSNR {worst:.1} dB");
}

/// Encode time per frame (I420 conversion included) at the stream sizes a
/// display usually gets. Prints, asserts only that frames encode.
#[test]
#[ignore = "needs Cisco's libopenh264; prints encode timings"]
fn openh264_encode_timings() {
  for (width, height, kbps) in [(1280, 720, 4000), (1920, 1080, 8000)] {
    let size = PixelSize::new(width, height);
    let sink = Arc::new(Chunks::default());
    let mut encoder = Openh264Encoder::open(config(size, kbps), sink.clone(), None).expect("openh264 opens");
    let frames = (0..16).map(|index| screen(width, height, index)).collect::<Vec<_>>();
    let mut i420 = Vec::new();
    let started = Instant::now();
    for image in &frames {
      rgba_to_i420(image.as_raw(), size, &mut i420).unwrap();
    }
    let conversion = started.elapsed() / frames.len() as u32;
    let count = 240_u32;
    let mut total = Duration::ZERO;
    for index in 0..count {
      let frame = frame(index, frames[index as usize % frames.len()].clone());
      let started = Instant::now();
      encoder.encode(&frame, KeyFrame::Auto).unwrap();
      total += started.elapsed();
    }
    encoder.finish().unwrap();
    let bytes = sink.0.lock().unwrap().iter().map(|chunk| chunk.data.len()).sum::<usize>();
    let per_frame = total / count;
    eprintln!(
      "openh264 {width}x{height} @ {kbps} kbps: {:.2} ms/frame ({:.0} fps), I420 conversion {:.2} ms, {:.0} kbps out at 60 fps",
      per_frame.as_secs_f64() * 1000.0,
      1.0 / per_frame.as_secs_f64(),
      conversion.as_secs_f64() * 1000.0,
      bytes as f64 * 8.0 * 60.0 / f64::from(count) / 1000.0,
    );
    assert_eq!(sink.0.lock().unwrap().len(), count as usize);
  }
}
