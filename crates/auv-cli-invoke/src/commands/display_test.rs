use auv_driver::{
  Capture, CoordinateSpace, Display, DisplayCapture,
  geometry::{Point, Rect, Size},
};
use image::RgbaImage;

use super::*;

#[test]
fn display_list_report_uses_human_first_table_and_wide_kind_column() {
  let displays = vec![
    Display {
      id: "display_0".to_string(),
      name: Some("Built-in Retina Display".to_string()),
      frame: Rect {
        origin: Point::new(0.0, 0.0),
        size: Size::new(3008.0, 1692.0),
      },
      coordinate_space: CoordinateSpace::Screen,
      scale_factor: 2.0,
      is_primary: true,
      is_builtin: Some(true),
    },
    Display {
      id: "display_1".to_string(),
      name: None,
      frame: Rect {
        origin: Point::new(3008.0, 0.0),
        size: Size::new(1920.0, 1080.0),
      },
      coordinate_space: CoordinateSpace::Screen,
      scale_factor: 1.0,
      is_primary: false,
      is_builtin: Some(false),
    },
  ];

  let observed = auv_driver::ObservedDisplays { displays };
  let output = InvokeCommandOutput::from_result(&observed)
    .expect("display result should serialize")
    .with_report(display_list_report(&observed.displays));
  assert!(
    output.report.is_some(),
    "display.list live path calls this helper after OS enumeration, so this stable helper test verifies report population without requiring live display state"
  );
  let report = output.report.as_ref().expect("report should be set");

  assert_eq!(report.fields[0].value, "2 display(s)");
  assert!(report.sections.is_empty());
  assert_eq!(report.tables[0].columns, ["REF", "ROLE", "NAME", "FRAME", "SCALE"]);
  assert_eq!(
    report.tables[0].rows[0].cells,
    [
      "display_0",
      "primary",
      "Built-in Retina Display",
      "0,0 3008x1692",
      "2.000"
    ]
  );
  assert_eq!(
    report.tables[0].rows[1].cells,
    [
      "display_1",
      "secondary",
      "display display_1",
      "3008,0 1920x1080",
      "1.000"
    ]
  );
  assert_eq!(report.wide_tables[0].columns, ["REF", "ROLE", "NAME", "FRAME", "SCALE", "KIND"]);
  assert_eq!(report.wide_tables[0].rows[0].cells[5], "built-in");
  assert_eq!(report.wide_tables[0].rows[1].cells[5], "external");
  assert_eq!(output.result(), Some(&serde_json::to_value(&observed).expect("fixture should serialize")));
}

#[test]
fn display_capture_result_keeps_pixels_out_of_json() {
  let capture = DisplayCapture {
    display: Display {
      id: "display_0".to_string(),
      name: Some("Fixture Display".to_string()),
      frame: Rect::new(0.0, 0.0, 1440.0, 900.0),
      coordinate_space: CoordinateSpace::Screen,
      scale_factor: 2.0,
      is_primary: true,
      is_builtin: Some(true),
    },
    capture: Capture {
      origin: None,
      image: RgbaImage::new(2880, 1800),
      bounds: Rect::new(0.0, 0.0, 1440.0, 900.0),
      scale_factor: 2.0,
      backend: "fixture-capture".to_string(),
      fallback_reason: None,
    },
  };

  let facts = super::super::capture_result(&capture.capture);
  let report = display_capture_report(&capture.display, &facts);
  let output = InvokeCommandOutput::from_result(&super::super::display_capture_result(&capture.display, facts))
    .expect("capture result should serialize")
    .with_report(report);
  let result = output.result().expect("capture should have a result");

  assert_eq!(result["display"]["id"], "display_0");
  assert_eq!(result["capture"]["pixel_dimensions"]["width"], 2880);
  assert_eq!(result["capture"]["pixel_dimensions"]["height"], 1800);
  assert_eq!(result["capture"]["backend"], "fixture-capture");
  assert!(result.get("image").is_none());
}

#[tokio::test]
async fn runner_display_capture_reports_metadata_without_pixels() {
  // ROOT CAUSE:
  //
  // If a Runner display capture was projected while no artifact could be
  // recorded, invoke still fetched the full RGBA frame (~80 MB) because the
  // output read pixel size from the pixels.
  //
  // The fix projects results from the capture reference's metadata; pixels
  // are fetched only to write an artifact.
  let display = Display {
    id: "display_0".to_string(),
    name: Some("Fixture Display".to_string()),
    frame: Rect::new(0.0, 0.0, 1440.0, 900.0),
    coordinate_space: CoordinateSpace::Screen,
    scale_factor: 2.0,
    is_primary: true,
    is_builtin: Some(true),
  };
  let capture = auv::client::runner::RunnerCapture {
    reference: auv::client::runner::CaptureRef::new("cap-1-1"),
    bounds: Rect::new(0.0, 0.0, 1440.0, 900.0),
    origin: None,
    scale_factor: 2.0,
    pixel_size: auv_driver::PixelSize::new(2880, 1800),
    backend: "fixture-runner".to_string(),
    fallback_reason: None,
    thumbhash: Vec::new(),
    source: auv::client::runner::CaptureSource::OneShot,
    stream_fallback: None,
  };

  let output = recorded_display_capture_output(&display, super::super::runner_capture_result(&capture), None)
    .await
    .expect("metadata-only capture should project");
  let result = output.result().expect("capture should have a result");

  assert_eq!(result["capture"]["pixel_dimensions"]["width"], 2880);
  assert_eq!(result["capture"]["pixel_dimensions"]["height"], 1800);
  assert_eq!(result["capture"]["backend"], "fixture-runner");
  assert!(output.artifacts().is_empty(), "no artifact without pixels");
  let report = output.report.expect("capture output has a report");
  assert!(report.fields.iter().any(|field| field.label == "Pixel size" && field.value == "2880x1800"), "{report:?}");
}

fn display_capture_input(inputs: &[(&str, &str)]) -> crate::InvokeCommandInput {
  crate::InvokeCommandInput {
    command_id: "display.capture".to_string(),
    target: None,
    inputs: inputs.iter().map(|(key, value)| (key.to_string(), value.to_string())).collect(),
    typed_args: None,
    dry_run: true,
    cancellation: crate::InvokeCancellation::new(),
  }
}

#[tokio::test]
async fn direct_display_capture_refuses_a_stream_frame_age_it_cannot_honor() {
  let registry = crate::default_registry();
  let command = registry.resolve("display.capture").expect("display.capture is registered");

  let error = command
    .invoke(display_capture_input(&[("max-stream-frame-age-ms", "50")]))
    .await
    .expect_err("the direct route holds no capture streams");
  assert_eq!(error.code, crate::FailureCode::Unsupported);

  let error = command.invoke(display_capture_input(&[("max-stream-frame-age-ms", "10001")])).await.expect_err("the frame age is bounded");
  assert_eq!(error.code, crate::FailureCode::InvalidInput);

  command.invoke(display_capture_input(&[])).await.expect("a dry run without a frame age still validates");
}

#[tokio::test]
async fn runner_display_capture_reports_its_reference_and_stream_provenance() {
  let display = Display {
    id: "display_0".to_string(),
    name: None,
    frame: Rect::new(0.0, 0.0, 1440.0, 900.0),
    coordinate_space: CoordinateSpace::Screen,
    scale_factor: 2.0,
    is_primary: true,
    is_builtin: None,
  };
  let mut capture = auv::client::runner::RunnerCapture {
    reference: auv::client::runner::CaptureRef::new("cap-7"),
    bounds: Rect::new(0.0, 0.0, 1440.0, 900.0),
    origin: None,
    scale_factor: 2.0,
    pixel_size: auv_driver::PixelSize::new(2880, 1800),
    backend: "fixture-runner".to_string(),
    fallback_reason: None,
    thumbhash: vec![0xab, 0xcd],
    source: auv::client::runner::CaptureSource::Stream {
      stream: auv::client::runner::CaptureStreamRef::new("stream-1"),
      frame_time: auv_driver::FrameTime {
        source_time_ns: None,
        source_kind: auv_driver::SourceTimeKind::PresentTarget,
        // Above 2^53, where a JSON number would lose precision.
        arrival_time_ns: 9_007_199_254_740_993,
        source_sequence: 12,
      },
    },
    stream_fallback: None,
  };

  let output = recorded_display_capture_output(&display, super::super::runner_capture_result(&capture), None).await.expect("stream capture");
  let result = &output.result().expect("capture result")["capture"];
  assert_eq!(result["capture_id"], "cap-7");
  assert_eq!(result["thumbhash"], "q80=");
  assert_eq!(result["source"], "stream");
  assert_eq!(result["stream"]["stream_id"], "stream-1");
  assert_eq!(result["stream"]["frame_time"]["arrival_time_ns"], "9007199254740993");
  assert_eq!(result["stream"]["frame_time"]["source_sequence"], "12");
  assert_eq!(result["stream"]["frame_time"]["source_kind"], "present_target");
  assert!(result["stream"]["frame_time"].get("source_time_ns").is_none());
  assert!(result.get("stream_fallback").is_none());
  let report = output.report.expect("capture report");
  assert!(report.fields.iter().any(|field| field.label == "Source" && field.value == "stream stream-1"), "{report:?}");

  capture.source = auv::client::runner::CaptureSource::OneShot;
  capture.stream_fallback = Some(auv::client::runner::StreamFallback {
    cause: auv::client::runner::StreamFallbackCause::StaleFrame,
    detail: "newest frame is 140 ms old".to_string(),
  });
  let output =
    recorded_display_capture_output(&display, super::super::runner_capture_result(&capture), None).await.expect("one-shot capture");
  let result = &output.result().expect("capture result")["capture"];
  assert_eq!(result["source"], "one_shot");
  assert!(result.get("stream").is_none());
  assert_eq!(result["stream_fallback"]["cause"], "stale_frame");
  assert_eq!(result["stream_fallback"]["detail"], "newest frame is 140 ms old");
}

#[test]
fn in_process_capture_reports_one_shot_without_a_reference() {
  let capture = Capture {
    image: RgbaImage::new(4, 2),
    scale_factor: 1.0,
    bounds: Rect::new(0.0, 0.0, 4.0, 2.0),
    origin: None,
    backend: "fixture".to_string(),
    fallback_reason: None,
  };
  let result = serde_json::to_value(super::super::capture_result(&capture)).expect("capture facts serialize");

  assert_eq!(result["source"], "one_shot");
  assert!(result.get("capture_id").is_none());
  assert!(result.get("thumbhash").is_none());
}
