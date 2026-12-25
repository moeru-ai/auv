use std::sync::Mutex;

use auv_driver_common::geometry::Rect;
use auv_driver_common::{DriverError, FramePixels, FrameTime};

use super::*;

#[test]
fn struct_versions_match_the_header_macros() {
  // `printf("%x", NV_*_VER)` against `nvEncodeAPI.h` 12.1 (n12.1.14.0).
  assert_eq!(sys::NVENCAPI_VERSION, 0x0100_000c);
  assert_eq!(sys::NV_ENCODE_API_FUNCTION_LIST_VER, 0x7102_000c);
  assert_eq!(sys::NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS_VER, 0x7101_000c);
  assert_eq!(sys::NV_ENC_PRESET_CONFIG_VER, 0xf104_000c);
  assert_eq!(sys::NV_ENC_CONFIG_VER, 0xf108_000c);
  assert_eq!(sys::NV_ENC_INITIALIZE_PARAMS_VER, 0xf106_000c);
  assert_eq!(sys::NV_ENC_CREATE_INPUT_BUFFER_VER, 0x7101_000c);
  assert_eq!(sys::NV_ENC_CREATE_BITSTREAM_BUFFER_VER, 0x7101_000c);
  assert_eq!(sys::NV_ENC_LOCK_INPUT_BUFFER_VER, 0x7101_000c);
  assert_eq!(sys::NV_ENC_PIC_PARAMS_VER, 0xf106_000c);
  assert_eq!(sys::NV_ENC_LOCK_BITSTREAM_VER, 0xf101_000c);
}

#[test]
fn repeat_sps_pps_sets_the_header_bit_field() {
  let mut preset: sys::NV_ENC_PRESET_CONFIG = sys::zeroed();
  let h264 = &mut preset.presetCfg.encodeCodecConfig;

  h264.set_repeatSPSPPS(true);

  // gcc stores `repeatSPSPPS = 1` as 0x1000 in the first word.
  // SAFETY: the struct starts with that word.
  assert_eq!(unsafe { *(h264 as *const sys::NV_ENC_CONFIG_H264).cast::<u32>() }, 0x1000);
  h264.set_repeatSPSPPS(false);
  // SAFETY: as above.
  assert_eq!(unsafe { *(h264 as *const sys::NV_ENC_CONFIG_H264).cast::<u32>() }, 0);
}

#[test]
fn driver_api_versions_are_compared_as_major_minor() {
  assert!(driver_supports_api(12 << 4 | 1));
  assert!(driver_supports_api(12 << 4 | 2));
  assert!(driver_supports_api(13 << 4));
  assert!(!driver_supports_api(12 << 4));
  assert!(!driver_supports_api(11 << 4 | 9));
}

#[test]
fn vbv_buffer_holds_about_one_frame() {
  assert_eq!(vbv_buffer_bits(8000, 60), 133_333);
  assert_eq!(vbv_buffer_bits(8000, 0), 8_000_000);
}

#[test]
fn rows_are_copied_to_the_input_pitch() {
  let size = PixelSize::new(2, 2);
  let source: Vec<u8> = (0..16).collect();
  let mut target = vec![0xff; 12 + 8];

  copy_rows(&source, size, &mut target, 12).unwrap();

  assert_eq!(&target[0..8], &source[0..8]);
  assert_eq!(&target[8..12], &[0xff; 4]);
  assert_eq!(&target[12..20], &source[8..16]);
}

#[test]
fn rows_that_do_not_fit_are_refused() {
  let size = PixelSize::new(2, 2);
  let mut target = vec![0; 64];

  assert!(copy_rows(&[0; 15], size, &mut target, 8).is_err());
  assert!(copy_rows(&[0; 16], size, &mut target, 4).is_err());
  assert!(copy_rows(&[0; 16], size, &mut [0; 15], 8).is_err());
}

#[test]
fn a_host_without_the_driver_library_gets_unsupported() {
  // NOTICE: a host with the NVIDIA driver loads the real library; only the
  // error shape of a missing library is checked here.
  let Err(error) = open_library("libauv-does-not-exist.so.1", "a test library") else {
    panic!("the library does not exist");
  };

  assert!(matches!(error, DriverError::Unsupported { .. }), "{error:?}");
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

fn config(size: PixelSize) -> VideoEncoderConfig {
  VideoEncoderConfig {
    codec: VideoCodec::H264,
    size,
    target_bitrate_kbps: 4000,
    frame_rate: std::num::NonZeroU32::new(60).unwrap(),
    keyframe_interval_ms: 1000,
  }
}

#[test]
fn an_odd_coded_size_is_refused_before_the_driver_is_opened() {
  let Err(error) = NvencEncoder::open(config(PixelSize::new(641, 360)), Arc::new(Chunks::default())) else {
    panic!("an odd width does not open");
  };

  assert!(matches!(error, DriverError::InvalidInput { .. }), "{error:?}");
}

/// NAL unit types of an Annex B access unit.
fn nal_types(annex_b: &[u8]) -> Vec<u8> {
  annex_b.windows(4).enumerate().filter(|(_, window)| window[..3] == [0, 0, 1]).map(|(_, window)| window[3] & 0x1f).collect()
}

/// A real NVENC session on this host, fed synthetic RGBA frames through the
/// same `encode` path the Runner uses. Needs an NVIDIA GPU and driver.
#[test]
#[ignore = "needs an NVIDIA GPU with NVENC (run with --ignored on neko-gpu-1)"]
fn nvenc_encodes_rgba_frames_into_h264_access_units() {
  struct Pixels(image::RgbaImage);

  impl FramePixels for Pixels {
    fn to_rgba(&self) -> DriverResult<image::RgbaImage> {
      Ok(self.0.clone())
    }

    fn as_any(&self) -> &dyn std::any::Any {
      self
    }
  }

  let sink = Arc::new(Chunks::default());
  let mut encoder = NvencEncoder::open(config(PixelSize::new(640, 360)), sink.clone()).expect("NVENC opens");
  assert!(encoder.info().hardware);
  for index in 0..120_u32 {
    // A frame of another size checks the scaling path too.
    let image = image::RgbaImage::from_fn(1280, 720, |x, _| image::Rgba([(x + index * 8) as u8, index as u8, 0x80, 0xff]));
    let frame = StreamFrame {
      time: FrameTime {
        arrival_time_ns: i64::from(index),
        source_sequence: u64::from(index),
        ..FrameTime::default()
      },
      pixel_size: PixelSize::new(1280, 720),
      bounds: Rect::new(0.0, 0.0, 1280.0, 720.0),
      scale_factor: 1.0,
      origin: None,
      backend: "test",
      pixels: Arc::new(Pixels(image)),
    };
    encoder
      .encode(
        &frame,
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
  for key in keys {
    let types = nal_types(&chunks[key].data);
    assert!(types.contains(&7) && types.contains(&8) && types.contains(&5), "IDR {key} carries SPS, PPS and an IDR slice: {types:?}");
  }
  let sps = chunks[0].data.windows(4).position(|window| window == [0, 0, 1, 0x67]).expect("an SPS");
  assert_eq!(chunks[0].data[sps + 4], 100, "High profile (profile_idc 100)");
  assert_eq!(chunks[7].time.source_sequence, 7);
}
