use super::*;

#[test]
fn input_action_failure_roundtrip_preserves_progress_and_original_category() {
  let action = auv_driver::InputActionResult::single_success(auv_driver::InputDeliveryPath::AxFocus);
  let mut uncertain = action.clone();
  uncertain.attempts[0].succeeded = false;
  for expected in [
    auv_driver::InputActionProgress::NotDelivered,
    auv_driver::InputActionProgress::DeliveryUncertain { action: uncertain },
    auv_driver::InputActionProgress::Submitted { action },
  ] {
    let wire = input_action_progress_to_proto(expected.clone()).unwrap();
    let status = auv_api_proto::input_action_failure::status(&tonic::Status::permission_denied("UIA denied"), wire);
    let error = capability_status(status);
    assert_eq!(error.client_kind(), Some(crate::error::ClientErrorKind::Unauthorized));
    let CapabilityError::InputAction { source, progress } = error else {
      panic!("typed progress was lost")
    };
    assert_eq!(progress, expected);
    assert!(source.to_string().contains("UIA denied"));
  }
}

#[test]
fn invalid_or_legacy_input_error_metadata_remains_unknown() {
  let cause = tonic::Status::permission_denied("UIA denied");
  assert!(matches!(capability_status(cause.clone()), CapabilityError::Client(_)));
  let mut action = auv_driver::InputActionResult::single_success(auv_driver::InputDeliveryPath::AxFocus);
  action.verified = true;
  let wire = proto::InputActionFailure {
    progress: Some(proto::input_action_failure::Progress::Submitted(input_action_result_to_proto(action).unwrap())),
  };
  let error = capability_status(auv_api_proto::input_action_failure::status(&cause, wire));
  assert_eq!(error.client_kind(), Some(crate::error::ClientErrorKind::Unauthorized));
  assert!(matches!(error, CapabilityError::Client(_)), "invalid evidence must not become zero delivery");
}

#[derive(Debug)]
struct LargeCaptureService;

const LARGE_CAPTURE_ID: &str = "cap-test-1";

fn large_capture_metadata() -> proto::CapturedFrame {
  proto::CapturedFrame {
    r#ref: Some(proto::CaptureRef {
      capture_id: LARGE_CAPTURE_ID.to_string(),
    }),
    origin: None,
    pixel_size: Some(auv_api_proto::auv::api::image::v1::PixelSize {
      width: 1280,
      height: 1024,
    }),
    bounds: Some(proto::ScreenRect {
      width: 1280.0,
      height: 1024.0,
      ..Default::default()
    }),
    scale_factor: 1.0,
    backend: "fixture".to_string(),
    fallback_reason: None,
    thumbhash: vec![1, 2, 3],
    ..Default::default()
  }
}

#[tonic::async_trait]
impl proto::display_service_server::DisplayService for LargeCaptureService {
  async fn list_displays(
    &self,
    _request: tonic::Request<proto::ListDisplaysRequest>,
  ) -> Result<tonic::Response<proto::ListDisplaysResponse>, tonic::Status> {
    Err(tonic::Status::unimplemented("not used by this regression"))
  }

  async fn capture_display(
    &self,
    _request: tonic::Request<proto::CaptureDisplayRequest>,
  ) -> Result<tonic::Response<proto::CaptureDisplayResponse>, tonic::Status> {
    Ok(tonic::Response::new(proto::CaptureDisplayResponse {
      display: Some(proto::Display {
        display_id: "primary".to_string(),
        frame: Some(proto::ScreenRect {
          width: 1280.0,
          height: 1024.0,
          ..Default::default()
        }),
        ..Default::default()
      }),
      capture: Some(large_capture_metadata()),
    }))
  }

  async fn capture_display_region(
    &self,
    _request: tonic::Request<proto::CaptureDisplayRegionRequest>,
  ) -> Result<tonic::Response<proto::CaptureDisplayRegionResponse>, tonic::Status> {
    Err(tonic::Status::unimplemented("not used by this regression"))
  }

  async fn find_display_text(
    &self,
    _request: tonic::Request<proto::FindDisplayTextRequest>,
  ) -> Result<tonic::Response<proto::FindDisplayTextResponse>, tonic::Status> {
    Err(tonic::Status::unimplemented("not used by this regression"))
  }
}

#[tonic::async_trait]
impl proto::capture_service_server::CaptureService for LargeCaptureService {
  async fn get_capture_image(
    &self,
    request: tonic::Request<proto::GetCaptureImageRequest>,
  ) -> Result<tonic::Response<proto::GetCaptureImageResponse>, tonic::Status> {
    let request = request.into_inner();
    if request.capture.map(|capture| capture.capture_id).as_deref() != Some(LARGE_CAPTURE_ID) {
      return Err(tonic::Status::not_found("capture was not found"));
    }
    Ok(tonic::Response::new(proto::GetCaptureImageResponse {
      image: Some(auv_api_proto::auv::api::image::v1::EncodedImage {
        encoding: auv_api_proto::auv::api::image::v1::ImageEncoding::Rgba as i32,
        width: 1280,
        height: 1024,
        data: vec![0; 1280 * 1024 * 4],
      }),
    }))
  }
}

fn disconnected_client() -> GrpcClient {
  let channel = tonic::transport::Endpoint::from_static("http://127.0.0.1:9").connect_lazy();
  GrpcClient::from_channel(channel)
}

fn route() -> auv_api_client::RunnerRoute {
  auv_api_client::RunnerRoute {
    device_id: Some("device_test".to_string()),
    run_id: Some("run_test".to_string()),
    runner_class: "auv.core.local".to_string(),
  }
}

#[derive(Default)]
struct InputFixture {
  downs: std::sync::Mutex<Vec<proto::KeyDownRequest>>,
  ups: std::sync::Mutex<Vec<auv_driver::KeyboardHoldId>>,
  scrolls: std::sync::Mutex<Vec<proto::ScrollPointRequest>>,
  statuses: std::sync::Mutex<std::collections::VecDeque<tonic::Status>>,
}

fn fixture_action(path: proto::InputDeliveryPath) -> proto::InputActionResult {
  proto::InputActionResult {
    verified: false,
    selected_path: path as i32,
    attempts: vec![proto::InputAttempt {
      path: path as i32,
      succeeded: true,
      message: None,
    }],
    mouse_disturbance: proto::DisturbanceLevel::None as i32,
    focus_disturbance: proto::DisturbanceLevel::None as i32,
    clipboard_disturbance: proto::DisturbanceLevel::None as i32,
    applied_timing: None,
  }
}

macro_rules! input_fixture_impl {
  ($($name:ident($request:ty) -> $response:ty;)+) => {
    #[tonic::async_trait]
    impl proto::input_service_server::InputService for InputFixture {
      async fn key_down(
        &self,
        request: tonic::Request<proto::KeyDownRequest>,
      ) -> Result<tonic::Response<proto::KeyDownResponse>, tonic::Status> {
        self.downs.lock().expect("down requests lock").push(request.into_inner());
        Ok(tonic::Response::new(proto::KeyDownResponse {
          hold_id: 42,
          action: Some(fixture_action(proto::InputDeliveryPath::ForegroundSystemEvents)),
        }))
      }

      async fn key_up(&self, request: tonic::Request<proto::KeyUpRequest>) -> Result<tonic::Response<proto::KeyUpResponse>, tonic::Status> {
        // Tests inject raw Runner statuses here to pin how a tonic status a
        // Runner actually returns survives the transport as a category.
        if let Some(status) = self.statuses.lock().expect("status queue lock").pop_front() {
          return Err(status);
        }
        let hold_id = request.into_inner().hold_id;
        let mut ups = self.ups.lock().expect("up requests lock");
        let path = match hold_id {
          42 if !ups.contains(&42) => proto::InputDeliveryPath::ForegroundSystemEvents,
          42 | 43 => proto::InputDeliveryPath::Noop, // Already released or expired at the Runner.
          _ => return Err(tonic::Status::not_found("unknown hold ID")),
        };
        ups.push(hold_id);
        Ok(tonic::Response::new(proto::KeyUpResponse {
          action: Some(fixture_action(path)),
        }))
      }

      async fn scroll_point(
        &self,
        request: tonic::Request<proto::ScrollPointRequest>,
      ) -> Result<tonic::Response<proto::ScrollPointResponse>, tonic::Status> {
        self.scrolls.lock().expect("scroll requests lock").push(request.into_inner());
        Ok(tonic::Response::new(proto::ScrollPointResponse {
          screen_point: Some(proto::ScreenPoint { x: 1290.0, y: 20.0 }),
          action: Some(fixture_action(proto::InputDeliveryPath::ForegroundSystemEvents)),
        }))
      }

      $(async fn $name(&self, _: tonic::Request<$request>) -> Result<tonic::Response<$response>, tonic::Status> {
        Err(tonic::Status::unimplemented("not used by the input fixture"))
      })+

      type MoveMouseStream = tokio_stream::Empty<Result<proto::MoveMouseStreamResponse, tonic::Status>>;
      async fn move_mouse(&self, _: tonic::Request<proto::MoveMouseRequest>) -> Result<tonic::Response<Self::MoveMouseStream>, tonic::Status> {
        Err(tonic::Status::unimplemented("not used by the input fixture"))
      }

      type StreamMouseMotionStream = tokio_stream::Empty<Result<proto::StreamMouseMotionResponse, tonic::Status>>;
      async fn stream_mouse_motion(
        &self,
        _: tonic::Request<tonic::Streaming<proto::StreamMouseMotionRequest>>,
      ) -> Result<tonic::Response<Self::StreamMouseMotionStream>, tonic::Status> {
        Err(tonic::Status::unimplemented("not used by the input fixture"))
      }
    }
  };
}

input_fixture_impl! {
    get_pointer_position(proto::GetPointerPositionRequest) -> proto::GetPointerPositionResponse;
    create_mouse(proto::CreateMouseRequest) -> proto::CreateMouseResponse;
    delete_mouse(proto::DeleteMouseRequest) -> proto::DeleteMouseResponse;
    mouse_down(proto::MouseDownRequest) -> proto::MouseDownResponse;
    mouse_up(proto::MouseUpRequest) -> proto::MouseUpResponse;
    drag_mouse(proto::DragMouseRequest) -> proto::DragMouseResponse;
    perform_keyboard_inputs(proto::PerformKeyboardInputsRequest) -> proto::PerformKeyboardInputsResponse;
    press_keys(proto::PressKeysRequest) -> proto::PressKeysResponse;
    hold_keys(proto::HoldKeysRequest) -> proto::HoldKeysResponse;
    click_point(proto::ClickPointRequest) -> proto::ClickPointResponse;
    type_text(proto::TypeTextRequest) -> proto::TypeTextResponse;
    paste_text(proto::PasteTextRequest) -> proto::PasteTextResponse;
}

/// Serves `InputFixture` on a loopback port and returns a typed input client
/// connected to it.
async fn serve_input_fixture(
  service: std::sync::Arc<InputFixture>,
) -> (InputClient, tokio::task::JoinHandle<Result<(), tonic::transport::Error>>) {
  let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind input fixture");
  let address = listener.local_addr().expect("input fixture address");
  let server = tokio::spawn(async move {
    tonic::transport::Server::builder()
      .add_service(proto::input_service_server::InputServiceServer::from_arc(service))
      .serve_with_incoming(tokio_stream::wrappers::TcpListenerStream::new(listener))
      .await
  });
  tokio::task::yield_now().await;

  let grpc = GrpcClient::connect(format!("http://{address}").parse().expect("fixture URI")).await.expect("connect input fixture");
  (RunnerClient::new(grpc, route()).expect("runner client").input(), server)
}

#[tokio::test]
async fn typed_key_holds_preserve_target_policy_timeout_id_and_release_results() {
  let service = std::sync::Arc::new(InputFixture::default());
  let (input, server) = serve_input_fixture(service.clone()).await;
  let (hold_id, down) = input
    .key_down(
      &auv_driver::InputTarget::Foreground,
      vec!["ctrl".into(), "shift".into()],
      auv_driver::InputPolicy::ForegroundPreferred,
      std::time::Duration::from_millis(1250),
    )
    .await
    .expect("key down");
  assert_eq!(hold_id, 42);
  assert_eq!(down.selected_path, auv_driver::InputDeliveryPath::ForegroundSystemEvents);
  {
    let downs = service.downs.lock().expect("down requests lock");
    assert_eq!(downs.len(), 1);
    assert_eq!(downs[0].target, Some(input_target_to_proto(&auv_driver::InputTarget::Foreground)));
    assert_eq!(downs[0].keys, ["ctrl", "shift"]);
    assert_eq!(downs[0].policy, proto::InputPolicy::ForegroundPreferred as i32);
    assert_eq!(
      downs[0].timeout,
      Some(prost_types::Duration {
        seconds: 1,
        nanos: 250_000_000
      })
    );
  }

  assert_eq!(input.key_up(hold_id).await.expect("release").selected_path, auv_driver::InputDeliveryPath::ForegroundSystemEvents);
  assert_eq!(input.key_up(hold_id).await.expect("already released").selected_path, auv_driver::InputDeliveryPath::Noop);
  assert_eq!(input.key_up(43).await.expect("expired").selected_path, auv_driver::InputDeliveryPath::Noop);
  let unknown = input.key_up(777).await.expect_err("unknown ID remains server NotFound");
  assert_eq!(unknown.client_kind(), Some(crate::error::ClientErrorKind::NotFound));
  assert_eq!(*service.ups.lock().expect("up requests lock"), [42, 42, 43]);

  server.abort();
}

// Pins the transport half of the runner failure roundtrip: a tonic status a
// Runner actually returns survives the wire into the protocol-neutral
// category the invoke layer serializes, and the failing step plus the
// Runner's own status text stay in the message.
#[tokio::test]
async fn loopback_statuses_keep_their_transport_category_and_step_context() {
  let service = std::sync::Arc::new(InputFixture::default());
  let (input, server) = serve_input_fixture(service.clone()).await;
  let cases = [
    (tonic::Status::unimplemented("capability absent"), crate::error::ClientErrorKind::Unsupported),
    (tonic::Status::not_found("window closed"), crate::error::ClientErrorKind::NotFound),
    (tonic::Status::permission_denied("not allowed"), crate::error::ClientErrorKind::Unauthorized),
    (tonic::Status::invalid_argument("bad coordinates"), crate::error::ClientErrorKind::InvalidRequest),
    (tonic::Status::unavailable("daemon restarting"), crate::error::ClientErrorKind::Unavailable),
    (tonic::Status::internal("runner panicked"), crate::error::ClientErrorKind::Protocol),
  ];
  for (status, kind) in cases {
    service.statuses.lock().expect("status queue lock").push_back(status.clone());
    let error = input.key_up(42).await.expect_err("injected status reaches the caller");
    assert_eq!(error.client_kind(), Some(kind), "status {status}");
    let message = error.to_string();
    assert!(message.contains("Runner capability RPC failed:"), "step context missing: {message}");
    assert!(message.contains(status.message()), "runner status text missing: {message}");
  }
  server.abort();
}

#[tokio::test]
async fn typed_key_hold_rejects_invalid_timeout_and_id_without_transport() {
  let input = RunnerClient::new(disconnected_client(), route()).expect("runner client").input();
  for timeout in [
    std::time::Duration::ZERO,
    std::time::Duration::from_secs(31),
  ] {
    let error = input
      .key_down(&auv_driver::InputTarget::Foreground, vec!["shift".into()], auv_driver::InputPolicy::ForegroundPreferred, timeout)
      .await
      .expect_err("invalid timeout must be rejected locally");
    assert!(matches!(error, CapabilityError::InvalidArgument(_)));
  }
  let error = input.key_up(0).await.expect_err("zero ID must be rejected locally");
  assert!(matches!(error, CapabilityError::InvalidArgument(_)));
}

#[tokio::test]
async fn runner_hierarchy_rejects_an_empty_class_before_any_transport_call() {
  let error = RunnerClient::new(
    disconnected_client(),
    auv_api_client::RunnerRoute {
      runner_class: String::new(),
      device_id: None,
      run_id: None,
    },
  )
  .expect_err("empty RunnerClass must fail");
  assert!(matches!(error, CapabilityError::InvalidArgument(_)));
}

async fn serve_large_capture_fixture() -> (RunnerClient, tokio::task::JoinHandle<Result<(), tonic::transport::Error>>) {
  let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind capture fixture");
  let address = listener.local_addr().expect("capture fixture address");
  drop(listener);
  let server = tokio::spawn(async move {
    tonic::transport::Server::builder()
      .add_service(proto::display_service_server::DisplayServiceServer::new(LargeCaptureService))
      .add_service(
        proto::capture_service_server::CaptureServiceServer::new(LargeCaptureService)
          .max_encoding_message_size(IMAGE_RPC_MESSAGE_SIZE_LIMIT),
      )
      .serve(address)
      .await
  });
  tokio::task::yield_now().await;
  let grpc = GrpcClient::connect(format!("http://{address}").parse().expect("fixture URI")).await.expect("connect capture fixture");
  (RunnerClient::new(grpc, route()).expect("runner client"), server)
}

#[tokio::test]
async fn capture_returns_a_reference_and_metadata_without_pixels() {
  let (runner, server) = serve_large_capture_fixture().await;
  let response = runner.displays().capture(None).await.expect("capture metadata");
  assert_eq!(response.capture.reference, CaptureRef::new(LARGE_CAPTURE_ID));
  assert_eq!(response.capture.pixel_size, auv_driver::PixelSize::new(1280, 1024));
  assert_eq!(response.capture.bounds, auv_driver::Rect::new(0.0, 0.0, 1280.0, 1024.0));
  server.abort();
}

#[tokio::test]
async fn capture_pixels_accept_desktop_frames_larger_than_tonic_default() {
  // ROOT CAUSE:
  //
  // If a desktop capture exceeded tonic's 4 MiB decoded-message default, the
  // routed client rejected the valid frame before the extension could inspect
  // it. Runner image clients must share the server's image-message policy.
  let (runner, server) = serve_large_capture_fixture().await;
  let capture = runner.displays().capture(None).await.expect("capture metadata").capture;
  let pixels = runner.captures().pixels(&capture).await.expect("decode capture larger than 4 MiB");
  assert!(pixels.image.as_raw().len() > 4 * 1024 * 1024);
  assert_eq!(pixels.bounds, capture.bounds);
  assert_eq!(pixels.backend, "fixture");

  let missing = runner
    .captures()
    .image(&CaptureRef::new("cap-evicted"), CaptureImageOptions::default())
    .await
    .expect_err("an unknown capture must fail");
  assert_eq!(missing.client_kind(), Some(crate::error::ClientErrorKind::NotFound));
  server.abort();
}

#[tokio::test]
async fn resolved_window_child_retains_the_exact_resource_reference() {
  let runner = RunnerClient::new(disconnected_client(), route()).expect("runner client");
  let child = WindowClient {
    runner,
    window: auv_driver::Window {
      reference: auv_driver::WindowRef {
        id: "window_test".to_string(),
      },
      title: None,
      app_name: None,
      application_id: None,
      process_id: None,
      frame: auv_driver::Rect::new(0.0, 0.0, 100.0, 100.0),
      coordinate_space: auv_driver::CoordinateSpace::Screen,
      is_main: true,
      is_visible: true,
      state: Default::default(),
    },
    window_ref: proto::WindowRef {
      window_id: "window_test".to_string(),
    },
  };
  assert_eq!(child.reference().id, "window_test");
  assert_eq!(&child.resource().reference, child.reference());

  // A window-local point is bound to this window; other positions pass
  // through for the Runner to convert with the window's current frame.
  let local = child.pointer_position(auv_driver::WindowPoint::new(10.0, 20.0).into());
  assert_eq!(
    (local.x, local.y, local.coordinate_space),
    (10.0, 20.0, Some(proto::position::CoordinateSpace::WindowId("window_test".to_string())))
  );
  let screen = child.pointer_position(auv_driver::ScreenPoint::new(-5.0, 7.0).into());
  assert_eq!((screen.x, screen.y, screen.coordinate_space), (-5.0, 7.0, Some(proto::position::CoordinateSpace::Screen(true))));
}

#[tokio::test]
async fn runner_input_exposes_typed_position_click() {
  let runner = RunnerClient::new(disconnected_client(), route()).expect("runner client");
  let input = runner.input();
  let point = auv_driver::ScreenPoint::new(10.0, 20.0);
  let call = input.click(&point, Default::default());
  drop(call);
}

#[tokio::test]
async fn typed_point_scroll_sends_a_display_position_and_returns_the_screen_point() {
  let service = std::sync::Arc::new(InputFixture::default());
  let (input, server) = serve_input_fixture(service.clone()).await;
  let position = auv_driver::Position {
    point: auv_driver::Point::new(10.0, 20.0),
    coordinate_space: auv_driver::CoordinateSpace::Display("display-2".to_string()),
  };

  let scrolled = input.scroll(&position, auv_driver::Scroll::new(-2.0, 3.0), std::time::Duration::from_millis(25)).await.expect("scroll");

  assert_eq!(scrolled.screen_point, auv_driver::ScreenPoint::new(1290.0, 20.0));
  assert_eq!(scrolled.action.selected_path, auv_driver::InputDeliveryPath::ForegroundSystemEvents);
  assert_eq!(
    *service.scrolls.lock().expect("scroll requests lock"),
    [proto::ScrollPointRequest {
      position: Some(proto::Position {
        x: 10.0,
        y: 20.0,
        coordinate_space: Some(proto::position::CoordinateSpace::DisplayId("display-2".to_string())),
      }),
      scroll: Some(proto::Scroll {
        delta_x: -2.0,
        delta_y: 3.0,
      }),
      settle: Some(prost_types::Duration {
        seconds: 0,
        nanos: 25_000_000,
      }),
    }]
  );

  server.abort();
}

#[tokio::test]
async fn runner_point_scroll_rejects_a_window_position_without_transport() {
  let input = RunnerClient::new(disconnected_client(), route()).expect("runner client").input();
  let position = auv_driver::Position {
    point: auv_driver::Point::new(10.0, 20.0),
    coordinate_space: auv_driver::CoordinateSpace::Window("window-1".to_string()),
  };
  let error = input
    .scroll(&position, auv_driver::Scroll::new(0.0, 120.0), std::time::Duration::ZERO)
    .await
    .expect_err("a window position must be rejected locally");
  assert!(matches!(error, CapabilityError::InvalidArgument(_)));
}

#[tokio::test]
async fn runner_input_exposes_typed_mouse_motion() {
  let runner = RunnerClient::new(disconnected_client(), route()).expect("runner client");
  let input = runner.input();
  let call = input.move_mouse(auv_driver::MoveMouseRequest::direct(auv_driver::Point::new(10.0, 20.0)));
  drop(call);

  let plan = auv_driver::MoveMouseRequest::direct(auv_driver::Point::new(10.0, 20.0));
  let streaming_call = input.stream_mouse_motion(&plan);
  drop(streaming_call);
}

#[test]
fn input_action_projection_preserves_typed_delivery_evidence() {
  let action = input_action_result_from_proto(proto::InputActionResult {
    verified: true,
    selected_path: proto::InputDeliveryPath::ForegroundSystemEvents as i32,
    attempts: vec![proto::InputAttempt {
      path: proto::InputDeliveryPath::ForegroundSystemEvents as i32,
      succeeded: true,
      message: None,
    }],
    mouse_disturbance: proto::DisturbanceLevel::None as i32,
    focus_disturbance: proto::DisturbanceLevel::Foreground as i32,
    clipboard_disturbance: proto::DisturbanceLevel::None as i32,
    applied_timing: None,
  })
  .expect("valid protobuf delivery evidence");

  assert_eq!(action.selected_path, auv_driver::InputDeliveryPath::ForegroundSystemEvents);
  assert_eq!(
    action.attempts,
    vec![auv_driver::InputAttempt::success(
      auv_driver::InputDeliveryPath::ForegroundSystemEvents
    )]
  );
  assert_eq!(action.focus_disturbance, auv_driver::DisturbanceLevel::Foreground);
  assert!(action.verified);
}

#[test]
fn input_action_projection_rejects_unspecified_wire_enums() {
  let error = input_action_result_from_proto(proto::InputActionResult {
    selected_path: proto::InputDeliveryPath::Unspecified as i32,
    ..Default::default()
  })
  .expect_err("unspecified path must not become canonical driver evidence");
  assert!(matches!(error, CapabilityError::InvalidResponse(_)));
}

#[test]
fn runner_capture_projection_requires_a_reference_and_keeps_screen_contract() {
  let mut frame = large_capture_metadata();
  frame.bounds = Some(proto::ScreenRect {
    x: -10.0,
    y: 4.0,
    width: 2.0,
    height: 1.0,
  });
  let capture = capture::runner_capture_from_proto(frame.clone()).expect("valid capture metadata");
  assert_eq!(capture.reference.id(), LARGE_CAPTURE_ID);
  assert_eq!(capture.bounds, auv_driver::Rect::new(-10.0, 4.0, 2.0, 1.0));
  assert_eq!(capture.backend, "fixture");

  frame.r#ref = None;
  let error = capture::runner_capture_from_proto(frame).expect_err("a Runner capture without a reference is malformed");
  assert!(matches!(error, CapabilityError::InvalidResponse(_)));
}

#[test]
fn recognition_source_sends_references_without_pixels() {
  let frame = image_frame_to_proto(auv_driver::Capture {
    origin: None,
    image: image::RgbaImage::from_raw(2, 1, vec![1, 2, 3, 4, 5, 6, 7, 8]).expect("valid RGBA fixture"),
    bounds: auv_driver::Rect::new(0.0, 0.0, 2.0, 1.0),
    scale_factor: 1.0,
    backend: "fixture".to_string(),
    fallback_reason: None,
  });
  assert_eq!(frame.image.map(|image| image.data.len()), Some(8), "a caller-owned image carries its pixels");
  assert!(matches!(
    RecognitionSource::from(CaptureRef::new("cap-1")),
    RecognitionSource::Capture(reference) if reference.id() == "cap-1"
  ));
}

#[test]
fn capture_image_converts_to_rgba_only_when_it_is_rgba() {
  let rgba = CaptureImage {
    encoding: CaptureImageEncoding::Rgba,
    size: auv_driver::PixelSize::new(2, 1),
    data: vec![1, 2, 3, 4, 5, 6, 7, 8],
  };
  assert_eq!(rgba.clone().into_rgba_image().expect("RGBA rows").dimensions(), (2, 1));

  let png = CaptureImage {
    encoding: CaptureImageEncoding::Png,
    ..rgba.clone()
  };
  assert!(matches!(png.into_rgba_image(), Err(CapabilityError::InvalidResponse(_))));

  let truncated = CaptureImage {
    data: vec![0; 7],
    ..rgba
  };
  assert!(matches!(truncated.into_rgba_image(), Err(CapabilityError::InvalidResponse(_))));
}

#[test]
fn permission_mapper_preserves_explicit_statuses() {
  let probe = permission_probe_from_proto(macos_proto::ProbePermissionsResponse {
    screen_recording: macos_proto::PermissionStatus::Granted as i32,
    screen_capture_kit: macos_proto::PermissionStatus::Missing as i32,
    accessibility: macos_proto::PermissionStatus::Unknown as i32,
    automation_to_system_events: macos_proto::PermissionStatus::Granted as i32,
  })
  .expect("valid permission projection");
  assert_eq!(probe.screen_recording, auv_driver::PermissionStatus::Granted);
  assert_eq!(probe.screen_capture_kit, auv_driver::PermissionStatus::Missing);
  assert_eq!(probe.accessibility, auv_driver::PermissionStatus::Unknown);
  assert_eq!(probe.automation_to_system_events, auv_driver::PermissionStatus::Granted);
}

#[test]
fn permission_mapper_rejects_unspecified_and_unknown_wire_values() {
  for value in [macos_proto::PermissionStatus::Unspecified as i32, 99] {
    let error = permission_probe_from_proto(macos_proto::ProbePermissionsResponse {
      screen_recording: value,
      screen_capture_kit: macos_proto::PermissionStatus::Unknown as i32,
      accessibility: macos_proto::PermissionStatus::Unknown as i32,
      automation_to_system_events: macos_proto::PermissionStatus::Unknown as i32,
    })
    .expect_err("invalid wire status must not silently become Unknown");
    assert!(matches!(error, CapabilityError::InvalidResponse(_)));
  }
}

#[test]
fn accessibility_mapper_preserves_ax_identity_and_delivery_evidence() {
  let result = ax_focus_result_from_proto(proto::FocusTextResponse {
    result: Some(proto::AxFocusResult {
      app: "com.example.Editor".to_string(),
      pid: 42,
      path: "root/AXTextArea[0]".to_string(),
      role: "AXTextArea".to_string(),
      title: "Document".to_string(),
      value: "draft".to_string(),
      // Exact-path selection intentionally has no query in the owner result.
      query: String::new(),
      action: Some(proto::InputActionResult {
        verified: false,
        selected_path: proto::InputDeliveryPath::AxFocus as i32,
        attempts: vec![proto::InputAttempt {
          path: proto::InputDeliveryPath::AxFocus as i32,
          succeeded: true,
          message: None,
        }],
        mouse_disturbance: proto::DisturbanceLevel::None as i32,
        focus_disturbance: proto::DisturbanceLevel::Temporary as i32,
        clipboard_disturbance: proto::DisturbanceLevel::None as i32,
        applied_timing: None,
      }),
    }),
  })
  .expect("valid AX focus projection");

  assert_eq!(result.path, "root/AXTextArea[0]");
  assert!(result.query.is_empty());
  assert_eq!(result.input_action_result.selected_path, auv_driver::InputDeliveryPath::AxFocus);
}

#[test]
fn accessibility_mapper_rejects_missing_result_before_rendering() {
  let error = ax_focus_result_from_proto(proto::FocusTextResponse::default()).expect_err("missing focus result");
  assert!(matches!(error, CapabilityError::InvalidResponse(_)));
}

fn activation_response(requested_application_id: &str) -> proto::ActivateApplicationResponse {
  crate::protocol::application::encode(auv_driver::ApplicationActivationResult {
    requested_application_id: requested_application_id.to_string(),
    application_id_kind: auv_driver::ApplicationIdKind::BundleId,
    method: auv_driver::ApplicationActivationMethod::AppleScriptActivate,
    activated_window: None,
    verification: auv_driver::ApplicationActivationVerification::ForegroundMismatch {
      observed_application_id: "com.example.Other".to_string(),
    },
    window_observation: None,
  })
}

#[test]
fn application_activation_mapper_preserves_typed_verification() {
  let result =
    activation_result_from_proto(" com.example.Requested ", activation_response("com.example.Requested")).expect("typed activation result");
  assert_eq!(result.requested_application_id, "com.example.Requested");
  assert_eq!(result.application_id_kind, auv_driver::ApplicationIdKind::BundleId);
  assert_eq!(
    result.verification,
    auv_driver::ApplicationActivationVerification::ForegroundMismatch {
      observed_application_id: "com.example.Other".to_string(),
    }
  );
}

#[test]
fn application_activation_mapper_rejects_missing_evidence_or_a_changed_request() {
  let missing = activation_result_from_proto(
    "com.example.Requested",
    proto::ActivateApplicationResponse {
      verification: None,
      ..activation_response("com.example.Requested")
    },
  )
  .expect_err("missing verification must fail closed");
  assert!(matches!(missing, CapabilityError::InvalidResponse(_)));

  let changed = activation_result_from_proto("com.example.Requested", activation_response("com.example.Other"))
    .expect_err("a response for another application must fail closed");
  assert!(matches!(changed, CapabilityError::InvalidResponse(_)));
}

#[tokio::test]
async fn runner_exposes_hierarchical_macos_permission_client() {
  let runner = RunnerClient::new(disconnected_client(), route()).expect("runner client");
  let permissions = runner.macos().permissions();
  let call = permissions.probe();
  drop(call);
}

#[test]
fn now_playing_mapper_preserves_exact_owner_state() {
  let state = now_playing_from_proto(macos_proto::GetNowPlayingResponse {
    state: Some(macos_proto::NowPlayingState {
      present: true,
      is_playing: false,
      source_bundle_id: Some("com.apple.Music".to_string()),
      title: Some("Current Song".to_string()),
      artist: None,
      album: Some("Album".to_string()),
      duration_seconds: Some(245.5),
      elapsed_seconds: Some(61.25),
      playback_rate: Some(0.0),
      content_item_id: Some("track-42".to_string()),
      supports_like: None,
      is_liked: Some(false),
    }),
  })
  .expect("valid wire state");
  assert!(state.present);
  assert!(!state.is_playing);
  assert_eq!(state.source_bundle_id.as_deref(), Some("com.apple.Music"));
  assert_eq!(state.title.as_deref(), Some("Current Song"));
  assert_eq!(state.artist, None);
  assert_eq!(state.album.as_deref(), Some("Album"));
  assert_eq!(state.duration_seconds, Some(245.5));
  assert_eq!(state.elapsed_seconds, Some(61.25));
  assert_eq!(state.playback_rate, Some(0.0));
  assert_eq!(state.content_item_id.as_deref(), Some("track-42"));
  assert_eq!(state.supports_like, None);
  assert_eq!(state.is_liked, Some(false));
}

#[test]
fn now_playing_mapper_rejects_missing_or_non_finite_wire_state() {
  let missing = now_playing_from_proto(macos_proto::GetNowPlayingResponse::default()).expect_err("state is required");
  assert!(matches!(missing, CapabilityError::InvalidResponse(_)));
  let invalid = now_playing_from_proto(macos_proto::GetNowPlayingResponse {
    state: Some(macos_proto::NowPlayingState {
      duration_seconds: Some(f64::NAN),
      ..Default::default()
    }),
  })
  .expect_err("non-finite wire value must fail closed");
  assert!(matches!(invalid, CapabilityError::InvalidResponse(_)));
}

#[test]
fn media_control_mapper_preserves_owner_outcome_and_method_identity() {
  let state = macos_proto::NowPlayingState {
    present: true,
    is_playing: true,
    title: Some("Song".to_string()),
    playback_rate: Some(1.0),
    ..Default::default()
  };
  let outcome = media_control_outcome_from_proto(
    Some(macos_proto::MediaControlOutcome {
      before: Some(macos_proto::NowPlayingState {
        is_playing: false,
        playback_rate: Some(0.0),
        ..state.clone()
      }),
      after: Some(state),
      verified: true,
    }),
    "play",
  )
  .expect("valid outcome");
  assert_eq!(outcome.command, "play");
  assert!(!outcome.before.is_playing);
  assert!(outcome.after.is_playing);
  assert!(outcome.verified);
}

#[test]
fn media_control_mapper_rejects_missing_or_malformed_evidence() {
  assert!(matches!(media_control_outcome_from_proto(None, "play").expect_err("outcome required"), CapabilityError::InvalidResponse(_)));
  assert!(matches!(
    media_control_outcome_from_proto(Some(macos_proto::MediaControlOutcome::default()), "play").expect_err("before required"),
    CapabilityError::InvalidResponse(_)
  ));
  let malformed = macos_proto::MediaControlOutcome {
    before: Some(macos_proto::NowPlayingState::default()),
    after: Some(macos_proto::NowPlayingState {
      elapsed_seconds: Some(f64::NAN),
      ..Default::default()
    }),
    verified: false,
  };
  assert!(matches!(
    media_control_outcome_from_proto(Some(malformed), "next").expect_err("finite evidence required"),
    CapabilityError::InvalidResponse(_)
  ));
}

#[tokio::test]
async fn runner_exposes_hierarchical_macos_media_client() {
  let runner = RunnerClient::new(disconnected_client(), route()).expect("runner client");
  let media = runner.macos().media();
  drop(media.now_playing());
  drop(media.play());
  drop(media.pause());
  drop(media.toggle_play_pause());
  drop(media.next_track());
  drop(media.previous_track());
}

#[test]
fn overlay_cursor_shadow_serializes_without_scaling_native_dimensions() {
  let shadow = auv_driver_overlay_common::style::Shadow {
    color: auv_driver_overlay_common::style::Color::rgba(1.0, 0.6, 0.15, 0.65),
    blur_radius: 8.0,
    offset_x: 0.0,
    offset_y: 2.0,
  };
  let encoded = super::cursor_style_to_proto(auv_driver_overlay_common::style::CursorStyle {
    shadow: Some(shadow),
    ..Default::default()
  });
  assert_eq!(encoded.sprite_size, 24.0);
  assert_eq!(encoded.shadow.as_ref().unwrap().blur_radius, 8.0);
  assert_eq!(encoded.shadow.unwrap().color.unwrap().alpha, 0.65);
}

#[test]
fn coordinate_origins_survive_transport_and_map_decode_errors() {
  for coordinate_space in [
    auv_driver::CoordinateSpace::Screen,
    auv_driver::CoordinateSpace::Display("display-1".into()),
    auv_driver::CoordinateSpace::Window("window-1".into()),
  ] {
    let origin = auv_driver::Position {
      point: auv_driver::Point::new(-200.0, 300.0),
      coordinate_space,
    };
    let wire = position_to_proto(origin.clone());
    assert_eq!(position_from_proto(wire.clone()).unwrap(), origin);
    let recognized = text_recognition_from_proto(proto::RecognizeTextResponse {
      origin: Some(wire),
      ..Default::default()
    })
    .unwrap();
    assert_eq!(recognized.origin, Some(origin));
  }
  assert!(text_recognition_from_proto(proto::RecognizeTextResponse::default()).unwrap().origin.is_none());
  assert!(matches!(position_from_proto(proto::Position::default()), Err(CapabilityError::InvalidResponse(_))));
}

#[test]
fn scroll_options_projection_keeps_policy_candidate_order_and_settle() {
  let options = scroll_options_to_proto(auv_driver::ScrollOptions {
    policy: auv_driver::InputPolicy::BackgroundOnly,
    delivery_strategy: auv_driver::ScrollDeliveryStrategy {
      candidates: vec![
        auv_driver::ScrollDeliveryCandidate::WindowTargetedWheel,
        auv_driver::ScrollDeliveryCandidate::AxScroll,
      ],
    },
    settle: std::time::Duration::from_millis(120),
  })
  .expect("valid scroll options");

  assert_eq!(options.policy, proto::InputPolicy::BackgroundOnly as i32);
  assert_eq!(
    options.delivery_candidates,
    vec![
      proto::ScrollDeliveryCandidate::WindowTargetedWheel as i32,
      proto::ScrollDeliveryCandidate::AxScroll as i32,
    ]
  );
  assert_eq!(options.settle.expect("settle").nanos, 120_000_000);
}

#[test]
fn scroll_motion_projection_keeps_total_duration_function_and_rate() {
  let motion = scroll_motion_to_proto(auv_driver::ScrollMotion {
    total: auv_driver::Scroll::new(-20.0, 480.0),
    timing: auv_driver::MotionTiming::FixedDuration {
      duration: std::time::Duration::from_millis(750),
      function: auv_driver::TimingFunction::CubicBezier {
        x1: 0.2,
        y1: 0.8,
        x2: 0.2,
        y2: 1.0,
      },
    },
    sample_rate_hz: 90,
  })
  .expect("valid motion");
  assert_eq!(motion.total.unwrap().delta_y, 480.0);
  assert_eq!(motion.sample_rate_hz, 90);
  let Some(proto::scroll_motion::Timing::FixedDuration(timing)) = motion.timing else {
    panic!("fixed duration timing");
  };
  assert_eq!(timing.duration.unwrap().nanos, 750_000_000);
  assert_eq!(
    timing.function.unwrap().function,
    Some(proto::motion_timing_function::Function::CubicBezier(proto::CubicBezierMotionTimingFunction {
      x1: 0.2,
      y1: 0.8,
      x2: 0.2,
      y2: 1.0,
    }))
  );
}

#[test]
fn scroll_motion_events_require_their_payloads() {
  let completed = scroll_motion_event_from_proto(proto::ScrollWindowWithMotionResponse {
    event: Some(proto::scroll_window_with_motion_response::Event::Completed(proto::ScrollMotionCompleted {
      delivered: Some(proto::Scroll {
        delta_x: 0.0,
        delta_y: 300.0,
      }),
      action: None,
    })),
  })
  .expect_err("completed without delivery evidence");
  assert!(matches!(completed, CapabilityError::InvalidResponse(_)));
}

#[test]
fn scroll_stream_completion_maps_reason_and_optional_action() {
  let completed = scroll_stream_event_from_proto(proto::StreamWindowScrollResponse {
    event: Some(proto::stream_window_scroll_response::Event::Completed(proto::StreamScrollCompleted {
      delivered: Some(proto::Scroll::default()),
      action: None,
      reason: proto::ScrollStreamStopReason::LeaseExpired as i32,
      elapsed: Some(prost_types::Duration {
        seconds: 1,
        nanos: 0,
      }),
    })),
  })
  .expect("idle stream completion");
  assert_eq!(
    completed,
    ScrollStreamEvent::Completed {
      delivered: auv_driver::Scroll::new(0.0, 0.0),
      action: None,
      reason: auv_driver::ScrollStreamStopReason::LeaseExpired,
      elapsed: std::time::Duration::from_secs(1),
    }
  );
  let unknown = scroll_stream_event_from_proto(proto::StreamWindowScrollResponse {
    event: Some(proto::stream_window_scroll_response::Event::Completed(proto::StreamScrollCompleted {
      delivered: Some(proto::Scroll::default()),
      action: None,
      reason: proto::ScrollStreamStopReason::Unspecified as i32,
      elapsed: Some(prost_types::Duration::default()),
    })),
  })
  .expect_err("unspecified reason");
  assert!(matches!(unknown, CapabilityError::InvalidResponse(_)));
}

#[test]
fn scroll_until_begin_projection_keeps_step_condition_region_and_opt_outs() {
  let begin = scroll_until_begin_to_proto(
    proto::WindowRef {
      window_id: "window-1".to_string(),
    },
    crate::protocol::position::encode(auv_driver::Position::in_screen(auv_driver::ScreenPoint::new(10.0, 20.0))),
    auv_scan::ScrollUntilRequest {
      step: auv_scan::ScrollUntilStep::Instant {
        delta: auv_driver::Scroll::new(0.0, 600.0),
      },
      condition: auv_scan::ScrollUntilCondition::TextVisible {
        query: "Load more".to_string(),
      },
      max_steps: 30,
      settle: std::time::Duration::from_millis(500),
      no_motion_confirmations: 3,
      motion_region: Some(auv_driver::RelativeRect::new(0.0, 0.2, 1.0, 0.6)),
      output: auv_scan::ScrollUntilOutputOptions { text: false },
    },
    auv_driver::ScrollOptions::default(),
    true,
  )
  .expect("valid request");
  assert_eq!(
    begin.step,
    Some(proto::scroll_until_begin::Step::Instant(proto::Scroll {
      delta_x: 0.0,
      delta_y: 600.0
    }))
  );
  assert_eq!(
    begin.condition,
    Some(proto::scroll_until_begin::Condition::TextVisible(proto::ScrollUntilTextVisible {
      query: "Load more".to_string()
    }))
  );
  assert_eq!((begin.max_steps, begin.no_motion_confirmations), (30, 3));
  assert_eq!(begin.motion_region.unwrap().height, 0.6);
  assert_eq!(begin.output, Some(proto::ScrollUntilOutputOptions { omit_text: true }));
  assert!(begin.await_decisions);
}

#[test]
fn scroll_until_update_event_decodes_capture_ref_text_and_decision_flag() {
  let event = scroll_until_event_from_proto(proto::ScrollWindowUntilResponse {
    event: Some(proto::scroll_window_until_response::Event::Update(proto::ScrollUntilUpdate {
      steps: 2,
      delivered: Some(proto::Scroll {
        delta_x: 0.0,
        delta_y: 1000.0,
      }),
      motion: Some(proto::ViewportPixelMotion {
        estimated_shift: 12,
        normalized_diff: 0.2,
        no_motion: false,
      }),
      no_motion_streak: 0,
      capture: Some(large_capture_metadata()),
      text: Some(proto::RecognizeTextResponse {
        text: "row".to_string(),
        ..Default::default()
      }),
      stop: proto::ScrollUntilStopReason::Unspecified as i32,
      awaiting_decision: true,
    })),
  })
  .expect("valid update");
  let ScrollUntilEvent::Update {
    update,
    awaiting_decision,
  } = event
  else {
    panic!("expected an update");
  };
  assert!(awaiting_decision);
  assert_eq!((update.steps, update.stop), (2, None));
  assert_eq!(update.capture.reference.id(), LARGE_CAPTURE_ID);
  assert_eq!(update.text.expect("text").text, "row");

  let completed = scroll_until_event_from_proto(proto::ScrollWindowUntilResponse {
    event: Some(proto::scroll_window_until_response::Event::Completed(proto::ScrollUntilCompleted {
      reason: proto::ScrollUntilStopReason::PredicateSatisfied as i32,
      delivered: Some(proto::Scroll::default()),
      ..Default::default()
    })),
  })
  .expect("valid completion");
  assert!(matches!(
    completed,
    ScrollUntilEvent::Completed(auv_scan::ScrollUntilResult {
      reason: auv_scan::ScrollUntilStopReason::PredicateSatisfied,
      ..
    })
  ));
}

#[test]
fn text_matches_and_screen_rects_click_at_their_center() {
  // Match bounds and `Rect` helper areas are logical screen rectangles, so
  // they target the screen at their center; the Runner converts the point
  // with the window's current frame.
  let matched = auv_driver::OcrMatch {
    text: "Play".to_string(),
    confidence: 0.9,
    bounds: auv_driver::Rect::new(300.0, 200.0, 60.0, 20.0),
  };
  let expected = PointerTarget::Position(auv_driver::Position::in_screen(auv_driver::ScreenPoint::new(330.0, 210.0)));
  assert_eq!(PointerTarget::from(&matched), expected);
  assert_eq!(PointerTarget::from(matched.bounds), expected);
}

/// Records capture stream and display capture requests, and answers
/// display captures from a stream.
#[derive(Clone, Default)]
struct StreamFixture {
  opens: std::sync::Arc<std::sync::Mutex<Vec<proto::OpenCaptureStreamRequest>>>,
  closes: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
  captures: std::sync::Arc<std::sync::Mutex<Vec<proto::CaptureDisplayRequest>>>,
}

const FIXTURE_LEASE: &str = "lease-1";
const FIXTURE_STREAM: &str = "stream-1";

#[tonic::async_trait]
impl proto::capture_stream_service_server::CaptureStreamService for StreamFixture {
  type SubscribeFramesStream = tokio_stream::Empty<Result<proto::SubscribeFramesResponse, tonic::Status>>;
  type SubscribeVideoStream = tokio_stream::Empty<Result<proto::SubscribeVideoResponse, tonic::Status>>;

  async fn open_capture_stream(
    &self,
    request: tonic::Request<proto::OpenCaptureStreamRequest>,
  ) -> Result<tonic::Response<proto::OpenCaptureStreamResponse>, tonic::Status> {
    self.opens.lock().unwrap().push(request.into_inner());
    let stream = proto::CaptureStreamRef {
      stream_id: FIXTURE_STREAM.to_string(),
    };
    Ok(tonic::Response::new(proto::OpenCaptureStreamResponse {
      stream: Some(stream.clone()),
      lease: Some(proto::StreamLeaseRef {
        lease_id: FIXTURE_LEASE.to_string(),
      }),
      status: Some(proto::StreamStatus {
        stream: Some(stream),
        state: proto::StreamState::Opening as i32,
        reason: String::new(),
        pixel_size: None,
      }),
    }))
  }

  async fn close_capture_stream(
    &self,
    request: tonic::Request<proto::CloseCaptureStreamRequest>,
  ) -> Result<tonic::Response<proto::CloseCaptureStreamResponse>, tonic::Status> {
    let lease = request.into_inner().lease.map(|lease| lease.lease_id).unwrap_or_default();
    let mut closes = self.closes.lock().unwrap();
    let already_closed = closes.contains(&lease);
    closes.push(lease.clone());
    if already_closed || lease != FIXTURE_LEASE {
      return Err(tonic::Status::not_found(format!("capture stream lease {lease} was not found")));
    }
    Ok(tonic::Response::new(proto::CloseCaptureStreamResponse {}))
  }

  async fn subscribe_frames(
    &self,
    _request: tonic::Request<proto::SubscribeFramesRequest>,
  ) -> Result<tonic::Response<Self::SubscribeFramesStream>, tonic::Status> {
    Err(tonic::Status::unimplemented("not used by these tests"))
  }

  async fn subscribe_video(
    &self,
    _request: tonic::Request<proto::SubscribeVideoRequest>,
  ) -> Result<tonic::Response<Self::SubscribeVideoStream>, tonic::Status> {
    Err(tonic::Status::unimplemented("not used by these tests"))
  }

  async fn start_stream_recording(
    &self,
    _request: tonic::Request<proto::StartStreamRecordingRequest>,
  ) -> Result<tonic::Response<proto::StartStreamRecordingResponse>, tonic::Status> {
    Err(tonic::Status::unimplemented("not used by these tests"))
  }

  async fn stop_stream_recording(
    &self,
    _request: tonic::Request<proto::StopStreamRecordingRequest>,
  ) -> Result<tonic::Response<proto::StopStreamRecordingResponse>, tonic::Status> {
    Err(tonic::Status::unimplemented("not used by these tests"))
  }

  async fn get_stream_recording(
    &self,
    _request: tonic::Request<proto::GetStreamRecordingRequest>,
  ) -> Result<tonic::Response<proto::GetStreamRecordingResponse>, tonic::Status> {
    Err(tonic::Status::unimplemented("not used by these tests"))
  }
}

#[tonic::async_trait]
impl proto::display_service_server::DisplayService for StreamFixture {
  async fn list_displays(
    &self,
    _request: tonic::Request<proto::ListDisplaysRequest>,
  ) -> Result<tonic::Response<proto::ListDisplaysResponse>, tonic::Status> {
    Err(tonic::Status::unimplemented("not used by these tests"))
  }

  async fn capture_display(
    &self,
    request: tonic::Request<proto::CaptureDisplayRequest>,
  ) -> Result<tonic::Response<proto::CaptureDisplayResponse>, tonic::Status> {
    self.captures.lock().unwrap().push(request.into_inner());
    let mut capture = large_capture_metadata();
    capture.source = proto::CaptureSource::Stream as i32;
    capture.stream = Some(proto::CaptureStreamRef {
      stream_id: FIXTURE_STREAM.to_string(),
    });
    capture.frame_time = Some(proto::FrameTime {
      source_time_ns: Some(9_007_199_254_740_993),
      source_kind: proto::SourceTimeKind::PresentTarget as i32,
      arrival_time_ns: 9_007_199_254_740_995,
      source_sequence: 42,
    });
    Ok(tonic::Response::new(proto::CaptureDisplayResponse {
      display: Some(proto::Display {
        display_id: "primary".to_string(),
        frame: Some(proto::ScreenRect {
          width: 1280.0,
          height: 1024.0,
          ..Default::default()
        }),
        ..Default::default()
      }),
      capture: Some(capture),
    }))
  }

  async fn capture_display_region(
    &self,
    _request: tonic::Request<proto::CaptureDisplayRegionRequest>,
  ) -> Result<tonic::Response<proto::CaptureDisplayRegionResponse>, tonic::Status> {
    Err(tonic::Status::unimplemented("not used by these tests"))
  }

  async fn find_display_text(
    &self,
    _request: tonic::Request<proto::FindDisplayTextRequest>,
  ) -> Result<tonic::Response<proto::FindDisplayTextResponse>, tonic::Status> {
    Err(tonic::Status::unimplemented("not used by these tests"))
  }
}

async fn serve_stream_fixture() -> (RunnerClient, StreamFixture, tokio::task::JoinHandle<Result<(), tonic::transport::Error>>) {
  let fixture = StreamFixture::default();
  let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind stream fixture");
  let address = listener.local_addr().expect("stream fixture address");
  let served = fixture.clone();
  let server = tokio::spawn(async move {
    tonic::transport::Server::builder()
      .add_service(proto::capture_stream_service_server::CaptureStreamServiceServer::new(served.clone()))
      .add_service(proto::display_service_server::DisplayServiceServer::new(served))
      .serve_with_incoming(tokio_stream::wrappers::TcpListenerStream::new(listener))
      .await
  });
  let grpc = GrpcClient::connect(format!("http://{address}").parse().expect("fixture URI")).await.expect("connect stream fixture");
  (RunnerClient::new(grpc, route()).expect("runner client"), fixture, server)
}

#[tokio::test]
async fn capture_stream_open_sends_the_display_profile_and_returns_the_lease() {
  let (runner, fixture, server) = serve_stream_fixture().await;
  let opened = runner
    .capture_streams()
    .open(
      CaptureStreamTarget::Display(None),
      CaptureStreamOptions {
        resolution: auv_driver::CaptureResolution::Native,
        max_fps: Some(30),
        idle_timeout: Some(std::time::Duration::from_millis(1500)),
      },
    )
    .await
    .expect("open a display stream lease");

  assert_eq!(opened.lease, StreamLeaseRef::new(FIXTURE_LEASE));
  assert_eq!(opened.stream, CaptureStreamRef::new(FIXTURE_STREAM));
  assert_eq!(opened.status.state, StreamState::Opening);
  assert_eq!(opened.status.pixel_size, None);
  let request = fixture.opens.lock().unwrap().pop().expect("one open request");
  assert!(matches!(
    request.target.and_then(|target| target.target),
    Some(proto::capture_target::Target::Display(proto::DisplayCaptureTarget { selector: None }))
  ));
  let profile = request.profile.expect("stream profile");
  assert_eq!(profile.resolution, proto::CaptureResolution::Native as i32);
  assert_eq!(profile.max_fps, Some(30));
  assert_eq!(
    request.idle_timeout,
    Some(prost_types::Duration {
      seconds: 1,
      nanos: 500_000_000
    })
  );
  server.abort();
}

#[tokio::test]
async fn capture_stream_close_releases_the_lease_and_keeps_not_found_typed() {
  let (runner, fixture, server) = serve_stream_fixture().await;
  let lease = StreamLeaseRef::new(FIXTURE_LEASE);
  runner.capture_streams().close(&lease).await.expect("close the lease");
  let expired = runner.capture_streams().close(&lease).await.expect_err("a closed lease is gone");

  assert_eq!(expired.client_kind(), Some(crate::error::ClientErrorKind::NotFound));
  assert_eq!(*fixture.closes.lock().unwrap(), vec![FIXTURE_LEASE.to_string(), FIXTURE_LEASE.to_string()]);
  server.abort();
}

#[tokio::test]
async fn display_capture_sends_the_frame_age_and_maps_stream_provenance() {
  let (runner, fixture, server) = serve_stream_fixture().await;
  let capture = runner
    .displays()
    .capture_with(
      None,
      DisplayCaptureOptions {
        resolution: auv_driver::CaptureResolution::Native,
        max_stream_frame_age: Some(std::time::Duration::from_millis(50)),
      },
    )
    .await
    .expect("stream capture")
    .capture;

  let request = fixture.captures.lock().unwrap().pop().expect("one capture request");
  assert_eq!(
    request.max_stream_frame_age,
    Some(prost_types::Duration {
      seconds: 0,
      nanos: 50_000_000
    })
  );
  assert_eq!(
    capture.source,
    CaptureSource::Stream {
      stream: CaptureStreamRef::new(FIXTURE_STREAM),
      frame_time: auv_driver::FrameTime {
        source_time_ns: Some(9_007_199_254_740_993),
        source_kind: auv_driver::SourceTimeKind::PresentTarget,
        arrival_time_ns: 9_007_199_254_740_995,
        source_sequence: 42,
      },
    }
  );
  assert_eq!(capture.stream_fallback, None);
  server.abort();
}

#[test]
fn runner_capture_projection_reads_one_shot_provenance_and_stream_fallback() {
  // Runners that predate capture streams send UNSPECIFIED; it reads as one-shot.
  let legacy = capture::runner_capture_from_proto(large_capture_metadata()).expect("legacy capture");
  assert_eq!(legacy.source, CaptureSource::OneShot);
  assert_eq!(legacy.stream_fallback, None);

  let mut stale = large_capture_metadata();
  stale.source = proto::CaptureSource::OneShot as i32;
  stale.stream_fallback = Some(proto::StreamFallback {
    cause: proto::StreamFallbackCause::StaleFrame as i32,
    detail: "newest frame is 140 ms old".to_string(),
  });
  let stale = capture::runner_capture_from_proto(stale).expect("one-shot capture with a fallback");
  assert_eq!(stale.source, CaptureSource::OneShot);
  assert_eq!(
    stale.stream_fallback,
    Some(StreamFallback {
      cause: StreamFallbackCause::StaleFrame,
      detail: "newest frame is 140 ms old".to_string(),
    })
  );

  let mut unbound = large_capture_metadata();
  unbound.source = proto::CaptureSource::Stream as i32;
  let error = capture::runner_capture_from_proto(unbound).expect_err("a stream capture must name its stream");
  assert!(matches!(error, CapabilityError::InvalidResponse(_)));
}
