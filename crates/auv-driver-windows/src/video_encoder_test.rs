use auv_driver_common::geometry::PixelSize;
use auv_driver_common::{DriverError, FrameTime, SourceTimeKind, VideoCodec, VideoEncoderConfig};

use super::{
  Completed, EncoderSettings, InFlight, MAX_IN_FLIGHT, PropertyAnswer, Timeline, check_coded_size, fallback_reason, sample_duration_hns,
};

fn frame_at(source_ns: Option<i64>, arrival_ns: i64) -> FrameTime {
  FrameTime {
    source_time_ns: source_ns,
    source_kind: SourceTimeKind::default(),
    arrival_time_ns: arrival_ns,
    source_sequence: 0,
  }
}

fn config(width: u32, height: u32, frame_rate: u32) -> VideoEncoderConfig {
  VideoEncoderConfig {
    codec: VideoCodec::H264,
    size: PixelSize::new(width, height),
    target_bitrate_kbps: 8_000,
    frame_rate: std::num::NonZeroU32::new(frame_rate).expect("a positive test frame rate"),
    keyframe_interval_ms: 2_000,
  }
}

#[test]
fn sample_times_count_hundred_nanoseconds_from_the_first_source_time() {
  let mut timeline = Timeline::default();
  assert_eq!(timeline.sample_time(&frame_at(Some(5_000_000_000), 1)), 0);
  assert_eq!(timeline.sample_time(&frame_at(Some(5_016_683_333), 2)), 166_833);
  assert_eq!(timeline.sample_time(&frame_at(Some(5_033_366_666), 3)), 333_666);
}

#[test]
fn arrival_time_stands_in_for_a_missing_source_time() {
  let mut timeline = Timeline::default();
  assert_eq!(timeline.sample_time(&frame_at(None, 1_000_000)), 0);
  assert_eq!(timeline.sample_time(&frame_at(None, 1_020_000)), 200);
}

// ROOT CAUSE:
//
// If two frames map to the same sample time, the second output cannot be matched to its frame,
// because the encoder output is mapped back by sample time.
//
// The timeline keeps every sample time strictly increasing.
#[test]
fn a_sample_time_that_does_not_advance_moves_past_the_previous_one() {
  let mut timeline = Timeline::default();
  assert_eq!(timeline.sample_time(&frame_at(Some(1_000), 0)), 0);
  assert_eq!(timeline.sample_time(&frame_at(Some(1_050), 0)), 1);
  assert_eq!(timeline.sample_time(&frame_at(Some(900), 0)), 2);
  assert_eq!(timeline.sample_time(&frame_at(Some(2_000_000), 0)), 19_990);
}

#[test]
fn a_frame_lasts_one_frame_interval_on_the_sample_timeline() {
  assert_eq!(sample_duration_hns(&config(1920, 1080, 60)), 166_666);
}

#[test]
fn the_coded_size_must_be_even_and_non_zero() {
  assert!(check_coded_size(&config(1920, 1080, 60)).is_ok());
  for (width, height) in [(1921, 1080), (1920, 1081), (0, 1080), (1920, 0)] {
    let error = check_coded_size(&config(width, height, 60)).unwrap_err();
    assert!(matches!(error, DriverError::InvalidInput { .. }), "{width}x{height}: {error}");
  }
}

#[test]
fn an_output_releases_its_frame_and_its_target() {
  let mut in_flight = InFlight::default();
  in_flight.submit(0, frame_at(Some(10), 1), 0);
  in_flight.submit(5, frame_at(Some(20), 2), 1);
  assert!(in_flight.holds_target(0) && in_flight.holds_target(1));

  assert_eq!(
    in_flight.complete(0),
    Completed {
      time: Some(frame_at(Some(10), 1)),
      dropped: 0,
    }
  );
  assert!(!in_flight.holds_target(0));
  assert!(in_flight.holds_target(1));
  assert_eq!(in_flight.len(), 1);
}

// ROOT CAUSE:
//
// If the encoder dropped a frame without output, its pending entry was only evicted by age once
// the map held `MAX_PENDING_FRAMES`, and that eviction also freed an NV12 target the encoder could
// still be reading, because a target was free whenever its time was no longer pending.
//
// Before the fix, the map was bounded by a time window and eviction could hand out a busy target.
// The fix releases a frame the encoder skipped once a later anchor comes back (see
// `b_frames_keep_their_targets_until_their_own_output`), so the queue stays bounded by
// `MAX_IN_FLIGHT` and a target is only reused once the encoder is done with it.
#[test]
fn a_later_anchor_releases_frames_the_encoder_dropped() {
  let mut in_flight = InFlight::default();
  in_flight.submit(0, frame_at(Some(10), 1), 0);
  in_flight.submit(5, frame_at(Some(20), 2), 1);
  in_flight.submit(9, frame_at(Some(30), 3), 2);

  let completed = in_flight.complete(5);
  assert_eq!(completed.time, Some(frame_at(Some(20), 2)));
  // Frame 0 could still be a B-frame the encoder returns after 5.
  assert_eq!(completed.dropped, 0);
  assert!(in_flight.holds_target(0));
  assert!(!in_flight.holds_target(1));

  let completed = in_flight.complete(9);
  assert_eq!(completed.time, Some(frame_at(Some(30), 3)));
  assert_eq!(completed.dropped, 1);
  assert!(!in_flight.holds_target(0));
  assert_eq!(in_flight.len(), 0);
}

#[test]
fn an_output_that_matches_no_frame_reports_none_and_keeps_the_frames() {
  let mut in_flight = InFlight::default();
  in_flight.submit(0, frame_at(Some(10), 1), 0);
  in_flight.submit(9, frame_at(Some(30), 3), 1);

  assert_eq!(
    in_flight.complete(4),
    Completed {
      time: None,
      dropped: 0
    }
  );
  assert!(in_flight.holds_target(0) && in_flight.holds_target(1));
  assert_eq!(in_flight.len(), 2);
}

// ROOT CAUSE:
//
// If the MFT kept B-frames, an output came back before the B-frames shown ahead of it, and
// `complete` released every frame submitted before that output as dropped, because it relied on
// output in submission order. Setting `CODECAPI_AVEncMPVDefaultBPictureCount = 0` was the only
// guard, and its result was ignored; the NVIDIA MFT does not implement the property at all.
//
// Before the fix, the converter wrote the next frames into NV12 targets the encoder still read,
// which corrupts frames, and the B-frames' own outputs were reported as never submitted.
// The fix releases a frame only by its own output, or as dropped once a later anchor comes back.
#[test]
fn b_frames_keep_their_targets_until_their_own_output() {
  let mut in_flight = InFlight::default();
  for index in 0..4 {
    in_flight.submit(index, frame_at(Some(index * 10), index), index as usize);
  }

  // Decoding order of I0 B1 B2 P3: 0, 3, 1, 2.
  assert_eq!(in_flight.complete(0).time, Some(frame_at(Some(0), 0)));
  let anchor = in_flight.complete(3);
  assert_eq!(
    anchor,
    Completed {
      time: Some(frame_at(Some(30), 3)),
      dropped: 0
    }
  );
  assert!(in_flight.holds_target(1) && in_flight.holds_target(2), "the B-frames' targets were freed");
  assert_eq!(in_flight.complete(1).time, Some(frame_at(Some(10), 1)));
  assert_eq!(in_flight.complete(2).time, Some(frame_at(Some(20), 2)));
  assert_eq!(in_flight.len(), 0);
}

/// Answers of the NVIDIA H.264 Encoder MFT on luoling-windows-11: low-latency mode taken, the
/// B-frame property not implemented.
fn nvidia_settings() -> EncoderSettings {
  EncoderSettings {
    low_latency: PropertyAnswer {
      supported: true,
      set: Ok(()),
      read_back: Some(true),
    },
    b_frames_off: PropertyAnswer {
      supported: false,
      set: Err("The parameter is incorrect. (0x80070057)".to_string()),
      read_back: None,
    },
  }
}

#[test]
fn a_low_latency_encoder_without_a_b_frame_property_has_no_fallback_reason() {
  assert_eq!(fallback_reason("mediafoundation.NVIDIA H.264 Encoder MFT", Some(&nvidia_settings())), None);
}

// ROOT CAUSE:
//
// If an encoder MFT refused `CODECAPI_AVLowLatencyMode`, the refusal was dropped (`let _ =`) and
// `EncoderInfo::fallback_reason` stayed `None`, because only a software fallback was expected to
// fill it.
//
// Before the fix, a viewer or recording saw the preferred encoder while it ran without low
// latency. The fix keeps the encoder and words the refusal into the fallback reason.
#[test]
fn a_refused_low_latency_mode_is_the_fallback_reason() {
  let mut settings = nvidia_settings();
  settings.low_latency.set = Err("Not implemented (0x80004001)".to_string());
  settings.low_latency.read_back = None;

  assert_eq!(
    fallback_reason("mediafoundation.Test MFT", Some(&settings)).as_deref(),
    Some(
      "hardware encoder without low-latency mode; mediafoundation.Test MFT refused CODECAPI_AVLowLatencyMode: Not implemented (0x80004001)"
    )
  );
}

#[test]
fn a_low_latency_mode_that_reads_back_off_is_the_fallback_reason() {
  let mut settings = nvidia_settings();
  settings.low_latency.read_back = Some(false);

  assert_eq!(
    fallback_reason("mediafoundation.Test MFT", Some(&settings)).as_deref(),
    Some("hardware encoder without low-latency mode; mediafoundation.Test MFT kept CODECAPI_AVLowLatencyMode off after it was set")
  );
}

// ROOT CAUSE:
//
// If an encoder MFT that supports `CODECAPI_AVEncMPVDefaultBPictureCount` refused 0 or kept
// B-frames, the result was dropped (`let _ =`), because the setting was assumed to apply.
//
// Before the fix, nothing said that the encoder ran with B-frames (more latency, and chunks in
// decoding order, `TODO(mf-encoder-b-frame-chunks)`).
// The fix keeps the encoder, whose frames `InFlight` keeps intact, and reports it.
#[test]
fn a_supported_b_frame_setting_the_encoder_refuses_is_the_fallback_reason() {
  let mut settings = nvidia_settings();
  settings.b_frames_off.supported = true;

  assert_eq!(
    fallback_reason("mediafoundation.Test MFT", Some(&settings)).as_deref(),
    Some(
      "hardware encoder with B-frames; mediafoundation.Test MFT refused CODECAPI_AVEncMPVDefaultBPictureCount = 0: The parameter is incorrect. (0x80070057)"
    )
  );
}

#[test]
fn b_frames_read_back_after_the_setting_and_no_low_latency_are_both_reported() {
  let settings = EncoderSettings {
    low_latency: PropertyAnswer {
      supported: true,
      set: Ok(()),
      read_back: Some(false),
    },
    b_frames_off: PropertyAnswer {
      supported: true,
      set: Ok(()),
      read_back: Some(2),
    },
  };

  assert_eq!(
    fallback_reason("mediafoundation.Test MFT", Some(&settings)).as_deref(),
    Some(
      "hardware encoder without low-latency mode and with B-frames; mediafoundation.Test MFT kept CODECAPI_AVLowLatencyMode off after it was set; mediafoundation.Test MFT kept 2 B-frames after CODECAPI_AVEncMPVDefaultBPictureCount = 0"
    )
  );
}

#[test]
fn an_encoder_without_a_codec_api_has_no_low_latency_mode() {
  assert_eq!(
    fallback_reason("mediafoundation.Test MFT", None).as_deref(),
    Some("hardware encoder without low-latency mode; mediafoundation.Test MFT has no ICodecAPI")
  );
}

#[test]
fn the_in_flight_queue_is_bounded() {
  let mut in_flight = InFlight::default();
  for index in 0..MAX_IN_FLIGHT {
    assert!(!in_flight.is_full());
    in_flight.submit(index as i64, frame_at(None, index as i64), index);
  }
  assert!(in_flight.is_full());
  in_flight.cancel(3);
  assert!(!in_flight.is_full());
  assert!(!in_flight.holds_target(3));
}

// ROOT CAUSE:
//
// If the MFT writes into AUV's reused output sample, the sample kept the attributes of the
// previous frame, because only its buffer length was reset. An MFT sets
// `MFSampleExtension_CleanPoint` on a key frame and need not clear it on the next delta frame.
//
// Before the fix, every frame after the first key frame could be reported as a key frame.
// The fix clears the sample's attributes each time it is handed to the MFT again.
#[cfg(target_os = "windows")]
#[test]
fn a_reused_output_sample_drops_the_previous_frames_attributes() {
  use windows::Win32::Media::MediaFoundation::{MF_VERSION, MFSTARTUP_LITE, MFSampleExtension_CleanPoint, MFStartup};

  // SAFETY: a reference-counted process start; nothing here needs a matching shutdown.
  unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) }.expect("Media Foundation starts");
  let mut cached = None;
  let first = super::native::output_sample_of(&mut cached, 1024).expect("a new output sample");
  // SAFETY: plays the MFT's part on a live sample this test owns.
  unsafe { first.SetUINT32(&MFSampleExtension_CleanPoint, 1) }.expect("the key-frame flag is set");

  let reused = super::native::output_sample_of(&mut cached, 1024).expect("the cached output sample");

  assert_eq!(reused, first, "the cached sample is reused");
  // SAFETY: a plain read on a live sample.
  assert!(unsafe { reused.GetUINT32(&MFSampleExtension_CleanPoint) }.is_err(), "the previous frame's key-frame flag is gone");
}

/// Live Media Foundation runs. They need a GPU with a hardware H.264 encoder MFT but no desktop:
/// the device is made without the input-desktop attach, so they also run from an SSH session.
///
/// `cargo test -p auv-driver-windows --lib video_encoder -- --ignored --test-threads=1 --nocapture`
#[cfg(target_os = "windows")]
mod live {
  use std::io::Write;
  use std::sync::{Arc, Condvar, Mutex};
  use std::time::{Duration, Instant};

  use auv_driver_common::geometry::{PixelSize, Rect};
  use auv_driver_common::{
    DriverError, EncodedChunk, EncodedSink, FrameTime, KeyFrame, SourceTimeKind, StreamFrame, VideoEncoder, host_monotonic_ns,
  };
  use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Texture2D,
  };
  use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
  use windows::Win32::Media::MediaFoundation::{CODECAPI_AVEncMPVDefaultBPictureCount, CODECAPI_AVLowLatencyMode};

  use super::super::super::native::{D3dContext, create_test_d3d_context};
  use super::super::super::stream::TestFramePool;
  use super::super::native::open_on;
  use super::config;

  const BLOCK: u32 = 128;

  #[derive(Default)]
  struct Collected {
    chunks: Vec<EncodedChunk>,
    failures: Vec<String>,
  }

  #[derive(Default)]
  struct CollectingSink {
    collected: Mutex<Collected>,
    changed: Condvar,
  }

  impl EncodedSink for CollectingSink {
    fn chunk(&self, chunk: EncodedChunk) {
      self.collected.lock().unwrap().chunks.push(chunk);
      self.changed.notify_all();
    }

    fn failed(&self, error: DriverError) {
      self.collected.lock().unwrap().failures.push(error.to_string());
      self.changed.notify_all();
    }
  }

  /// A BGRA picture: the left half red, the right half blue, and a white block that moves.
  fn picture(width: u32, height: u32) -> Vec<u8> {
    let mut pixels = vec![0u8; width as usize * height as usize * 4];
    for (index, pixel) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
      let x = index as u32 % width;
      let bgra = if x < width / 2 {
        [0, 0, 255, 255]
      } else {
        [255, 0, 0, 255]
      };
      pixel.copy_from_slice(&bgra);
    }
    pixels
  }

  fn source_texture(d3d: &D3dContext, width: u32, height: u32) -> ID3D11Texture2D {
    let pixels = picture(width, height);
    let description = D3D11_TEXTURE2D_DESC {
      Width: width,
      Height: height,
      MipLevels: 1,
      ArraySize: 1,
      Format: DXGI_FORMAT_B8G8R8A8_UNORM,
      SampleDesc: DXGI_SAMPLE_DESC {
        Count: 1,
        Quality: 0,
      },
      Usage: D3D11_USAGE_DEFAULT,
      BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
      CPUAccessFlags: 0,
      MiscFlags: 0,
    };
    let data = D3D11_SUBRESOURCE_DATA {
      pSysMem: pixels.as_ptr().cast(),
      SysMemPitch: width * 4,
      SysMemSlicePitch: 0,
    };
    let mut texture = None;
    unsafe { d3d.device.CreateTexture2D(&description, Some(&data), Some(&mut texture)) }.unwrap();
    texture.unwrap()
  }

  /// Paints the moving block for frame `index` into the top band of `texture`.
  fn paint_block(d3d: &D3dContext, texture: &ID3D11Texture2D, width: u32, index: u32, white: &[u8], background: &[u8]) {
    let context = d3d.context.lock().unwrap();
    let band = D3D11_BOX {
      left: 0,
      top: 0,
      front: 0,
      right: width,
      bottom: BLOCK,
      back: 1,
    };
    unsafe { context.UpdateSubresource(texture, 0, Some(&band), background.as_ptr().cast(), width * 4, 0) };
    let x = (index * 16) % (width - BLOCK);
    let block = D3D11_BOX {
      left: x,
      top: 0,
      front: 0,
      right: x + BLOCK,
      bottom: BLOCK,
      back: 1,
    };
    unsafe { context.UpdateSubresource(texture, 0, Some(&block), white.as_ptr().cast(), BLOCK * 4, 0) };
  }

  fn stream_frame(pixels: Arc<dyn auv_driver_common::FramePixels>, width: u32, height: u32, index: u32, source_ns: i64) -> StreamFrame {
    StreamFrame {
      time: FrameTime {
        source_time_ns: Some(source_ns),
        source_kind: SourceTimeKind::PresentTarget,
        arrival_time_ns: host_monotonic_ns(),
        source_sequence: u64::from(index) + 1,
      },
      pixel_size: PixelSize::new(width, height),
      bounds: Rect::new(0.0, 0.0, f64::from(width), f64::from(height)),
      scale_factor: 1.0,
      origin: None,
      backend: "test.synthetic",
      pixels,
    }
  }

  fn percentile(sorted: &[f64], fraction: f64) -> f64 {
    sorted[((sorted.len() - 1) as f64 * fraction).round() as usize]
  }

  /// Encodes `frames` synthetic frames at 60 fps, forcing a key frame at frame 45, and checks the
  /// Annex B output. Writes it to the temp directory and prints the latency.
  fn encode_synthetic(width: u32, height: u32, frames: u32) {
    let d3d = create_test_d3d_context().expect("a D3D11 device");
    let sink = Arc::new(CollectingSink::default());
    let mut encoder = open_on(Arc::clone(&d3d), config(width, height, 60), sink.clone()).expect("a hardware H.264 encoder");
    let info = encoder.info();
    println!("encoder: {} (hardware: {}, fallback reason: {:?})", info.name, info.hardware, info.fallback_reason);
    assert!(info.name.starts_with("mediafoundation."), "{}", info.name);
    assert!(info.hardware, "a hardware MFT reports hardware");
    if let Some(codec) = encoder.codec_api() {
      let low_latency = unsafe { codec.GetValue(&CODECAPI_AVLowLatencyMode) }.map(|value| bool::try_from(&value));
      let b_frames = unsafe { codec.GetValue(&CODECAPI_AVEncMPVDefaultBPictureCount) }.map(|value| u32::try_from(&value));
      println!("read-back: low latency {low_latency:?}, B-frames {b_frames:?}");
    }

    let source = source_texture(&d3d, width, height);
    let pool = TestFramePool::new(Arc::clone(&d3d));
    let white = vec![255u8; (BLOCK * BLOCK * 4) as usize];
    let background = picture(width, BLOCK);
    let interval = Duration::from_nanos(16_666_667);
    let start = Instant::now();
    let mut submit_ms = Vec::new();
    for index in 0..frames {
      // NOTICE: the synthetic source paces itself like a 60 fps stream; this is the source clock,
      // not a wait for the encoder, which `encode` itself blocks on.
      let due = start + interval * index;
      if let Some(wait) = due.checked_duration_since(Instant::now()) {
        std::thread::sleep(wait);
      }
      paint_block(&d3d, &source, width, index, &white, &background);
      let pixels = pool.frame(&source, (width, height));
      let frame = stream_frame(pixels, width, height, index, 1_000_000_000 + i64::from(index) * 16_666_667);
      let submitted = Instant::now();
      encoder
        .encode(
          &frame,
          if index == 45 {
            KeyFrame::Force
          } else {
            KeyFrame::Auto
          },
        )
        .expect("the encoder takes the frame");
      submit_ms.push(submitted.elapsed().as_secs_f64() * 1000.0);
    }
    encoder.finish().expect("the encoder drains");

    let collected = sink.collected.lock().unwrap();
    assert!(collected.failures.is_empty(), "{:?}", collected.failures);
    assert_eq!(collected.chunks.len(), frames as usize, "every frame comes back once");
    let sequences: Vec<u64> = collected.chunks.iter().map(|chunk| chunk.time.source_sequence).collect();
    assert_eq!(sequences, (1..=u64::from(frames)).collect::<Vec<_>>(), "output in submission order, times attached");
    assert!(collected.chunks[0].key, "the first frame is an IDR");
    assert!(collected.chunks[45].key, "a forced key frame is an IDR");
    for (index, chunk) in collected.chunks.iter().enumerate() {
      if chunk.key {
        let sets = auv_video::h264::parameter_sets(&chunk.data).unwrap_or_else(|| panic!("key chunk {index} carries SPS and PPS"));
        let codec = auv_video::h264::codec_string(sets.sps).expect("an SPS codec string");
        assert!(codec.starts_with("avc1."), "{codec}");
        if index == 0 {
          println!("codec: {codec}");
        }
      }
    }

    let mut latency_ms: Vec<f64> =
      collected.chunks.iter().map(|chunk| (chunk.encoded_time_ns - chunk.time.arrival_time_ns) as f64 / 1e6).collect();
    latency_ms.sort_by(f64::total_cmp);
    submit_ms.sort_by(f64::total_cmp);
    println!(
      "{width}x{height}, {frames} frames: frame-to-chunk latency p50 {:.2} ms, p95 {:.2} ms, max {:.2} ms; encode() p50 {:.2} ms, p95 {:.2} ms",
      percentile(&latency_ms, 0.5),
      percentile(&latency_ms, 0.95),
      percentile(&latency_ms, 1.0),
      percentile(&submit_ms, 0.5),
      percentile(&submit_ms, 0.95),
    );
    let keys = collected.chunks.iter().filter(|chunk| chunk.key).count();
    let bytes: usize = collected.chunks.iter().map(|chunk| chunk.data.len()).sum();
    println!("key chunks: {keys}, total bytes: {bytes}");

    let path = std::env::temp_dir().join(format!("auv-mf-encoder-{width}x{height}.h264"));
    let mut file = std::fs::File::create(&path).unwrap();
    for chunk in &collected.chunks {
      file.write_all(&chunk.data).unwrap();
    }
    println!("annex b: {}", path.display());
  }

  #[test]
  #[ignore = "needs a GPU with a hardware H.264 Media Foundation encoder"]
  fn encodes_1080p_stream_frames_on_the_gpu_to_annex_b() {
    encode_synthetic(1920, 1080, 180);
  }

  #[test]
  #[ignore = "needs a GPU with a hardware H.264 Media Foundation encoder"]
  fn encodes_4k_stream_frames_on_the_gpu_to_annex_b() {
    encode_synthetic(3840, 2160, 120);
  }

  #[test]
  #[ignore = "needs a GPU with a hardware H.264 Media Foundation encoder"]
  fn scales_frames_of_another_size_to_the_coded_size() {
    let d3d = create_test_d3d_context().expect("a D3D11 device");
    let sink = Arc::new(CollectingSink::default());
    let mut encoder = open_on(Arc::clone(&d3d), config(1280, 720, 60), sink.clone()).expect("a hardware H.264 encoder");
    let pool = TestFramePool::new(Arc::clone(&d3d));
    // A window resized mid-stream: the processor is rebuilt and both sizes scale to 1280x720.
    for (index, (width, height)) in [(1920, 1080), (1920, 1080), (1000, 700), (1000, 700)].into_iter().enumerate() {
      let source = source_texture(&d3d, width, height);
      let frame = stream_frame(pool.frame(&source, (width, height)), width, height, index as u32, index as i64 * 16_666_667);
      encoder.encode(&frame, KeyFrame::Auto).expect("the encoder takes the frame");
    }
    encoder.finish().expect("the encoder drains");
    let collected = sink.collected.lock().unwrap();
    assert!(collected.failures.is_empty(), "{:?}", collected.failures);
    assert_eq!(collected.chunks.len(), 4);
  }

  #[test]
  #[ignore = "needs a GPU with a hardware H.264 Media Foundation encoder"]
  fn refuses_a_frame_from_another_device() {
    let encoder_device = create_test_d3d_context().expect("a D3D11 device");
    let other_device = create_test_d3d_context().expect("a second D3D11 device");
    let sink = Arc::new(CollectingSink::default());
    let mut encoder = open_on(encoder_device, config(640, 360, 60), sink.clone()).expect("a hardware H.264 encoder");
    let source = source_texture(&other_device, 640, 360);
    let frame = stream_frame(TestFramePool::new(Arc::clone(&other_device)).frame(&source, (640, 360)), 640, 360, 0, 0);
    let error = encoder.encode(&frame, KeyFrame::Auto).unwrap_err();
    assert!(error.to_string().contains("another D3D11 device"), "{error}");
    encoder.finish().expect("an encoder with no frames finishes");
  }

  // ROOT CAUSE:
  //
  // If a sink drops the last owner of the encoder from its `chunk` callback, `finish` runs on
  // the encoder's event thread, which then waited for its own drain event and joined itself.
  //
  // The fix keeps `finish` on the event thread to a shutdown without waiting or joining.
  #[test]
  #[ignore = "needs a GPU with a hardware H.264 Media Foundation encoder"]
  fn a_sink_can_drop_the_encoder_from_its_callback() {
    struct DroppingSink {
      encoder: Mutex<Option<Box<dyn VideoEncoder>>>,
      dropped: Condvar,
    }
    impl EncodedSink for DroppingSink {
      fn chunk(&self, _: EncodedChunk) {
        drop(self.encoder.lock().unwrap().take());
        self.dropped.notify_all();
      }
      fn failed(&self, _: DriverError) {}
    }
    let d3d = create_test_d3d_context().expect("a D3D11 device");
    let sink = Arc::new(DroppingSink {
      encoder: Mutex::new(None),
      dropped: Condvar::new(),
    });
    let mut encoder = open_on(Arc::clone(&d3d), config(640, 360, 60), sink.clone()).expect("a hardware H.264 encoder");
    let source = source_texture(&d3d, 640, 360);
    let frame = stream_frame(TestFramePool::new(Arc::clone(&d3d)).frame(&source, (640, 360)), 640, 360, 0, 0);
    // Holding the slot makes the sink's first chunk wait until the encoder is in it.
    let mut slot = sink.encoder.lock().unwrap();
    encoder.encode(&frame, KeyFrame::Auto).expect("the encoder takes the frame");
    *slot = Some(Box::new(encoder));
    let (slot, timeout) = sink.dropped.wait_timeout_while(slot, Duration::from_secs(5), |slot| slot.is_some()).unwrap();
    assert!(!timeout.timed_out() && slot.is_none(), "the sink dropped the encoder on the event thread");
  }
}
