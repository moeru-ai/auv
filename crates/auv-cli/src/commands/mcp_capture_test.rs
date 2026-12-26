use super::*;

fn device(id: &str) -> RootSelection {
  RootSelection {
    device_id: Some(id.to_string()),
    ..Default::default()
  }
}

#[test]
fn one_lease_per_device_and_a_concurrent_open_cannot_pass_the_check() {
  let leases = Arc::new(CaptureStreamLeases::default());
  let first = leases.reserve(&device("a")).expect("the first open takes the Device slot");
  let racing = leases.reserve(&device("a")).err().expect("a concurrent open of the same Device is refused");
  assert_eq!(racing.code, FailureCode::FailedPrecondition);
  leases.reserve(&device("b")).expect("another Device has its own slot");

  first.commit("lease-a", "stream-a");
  let second = leases.reserve(&device("a")).err().expect("an open lease holds the Device slot");
  assert_eq!(second.code, FailureCode::FailedPrecondition);
  assert!(second.message.contains("lease-a"), "the refusal names the held lease: {second}");
  assert_eq!(leases.get("lease-a").map(|lease| lease.stream_id), Some("stream-a".to_string()));
}

#[test]
fn a_failed_open_frees_the_device_slot_and_drain_takes_every_lease() {
  let leases = Arc::new(CaptureStreamLeases::default());
  drop(leases.reserve(&device("a")).expect("reserve"));
  leases.reserve(&device("a")).expect("dropping an uncommitted reservation frees the slot").commit("lease-a", "stream-a");
  leases.reserve(&device("b")).expect("reserve").commit("lease-b", "stream-b");

  let drained = leases.drain().into_iter().map(|(lease_id, lease)| (lease_id, lease.selection.device_id)).collect::<Vec<_>>();
  assert_eq!(
    drained,
    [
      ("lease-a".to_string(), Some("a".to_string())),
      ("lease-b".to_string(), Some("b".to_string()))
    ]
  );
  assert!(leases.get("lease-a").is_none());
  leases.reserve(&device("a")).expect("a drained lease no longer holds its Device");
}

#[test]
fn capture_tool_arguments_are_bounded_before_any_route() {
  let image = |max_width, max_height| CaptureReadImageRequest {
    capture_id: "cap-1".to_string(),
    format: CaptureImageFormat::Png,
    max_width,
    max_height,
    device_name: None,
    device_id: None,
  };
  let options = image(1280, 800).image_options().expect("bounded fetch");
  assert_eq!(options.max_size, Some(auv_driver::PixelSize::new(1280, 800)));
  assert_eq!(options.encoding, CaptureImageEncoding::Png);
  assert!(image(0, 800).image_options().is_err());
  assert!(image(1280, 4097).image_options().is_err());

  let open = |idle_timeout_ms, max_fps| CaptureStreamOpenRequest {
    idle_timeout_ms,
    max_fps,
    device_name: None,
    device_id: None,
  };
  let options = open(Some(1500), Some(30)).stream_options().expect("bounded lease");
  assert_eq!(options.resolution, auv_driver::CaptureResolution::Native, "leases match display.capture's resolution");
  assert_eq!(options.idle_timeout, Some(Duration::from_millis(1500)));
  assert!(open(Some(0), None).stream_options().is_err());
  assert!(open(Some(MAX_LEASE_IDLE_MS + 1), None).stream_options().is_err());
  assert!(open(None, Some(121)).stream_options().is_err());
}

const FIXTURE_DEVICE_ID: &str = "0195000000007000800000000000000101950000000070008000000000000001";
const FIXTURE_RUN_ID: &str = "01950000000070008000000000000001";
const FIXTURE_LEASE_ID: &str = "lease-1";
const FIXTURE_STREAM_ID: &str = "stream-1";

#[derive(Clone, Default)]
struct CaptureFixture {
  opened: Arc<Mutex<Vec<String>>>,
  closed: Arc<Mutex<Vec<String>>>,
  image_size: Arc<Mutex<(u32, u32)>>,
}

#[tonic::async_trait]
impl auv_api_proto::auv::api::daemon::v1::device_service_server::DeviceService for CaptureFixture {
  async fn list_devices(
    &self,
    _request: tonic::Request<auv_api_proto::auv::api::daemon::v1::ListDevicesRequest>,
  ) -> Result<tonic::Response<auv_api_proto::auv::api::daemon::v1::ListDevicesResponse>, tonic::Status> {
    use auv_api_proto::auv::api::daemon::v1 as proto;
    Ok(tonic::Response::new(proto::ListDevicesResponse {
      devices: vec![proto::Device {
        r#ref: Some(proto::DeviceRef {
          device_id: FIXTURE_DEVICE_ID.to_string(),
        }),
        name: "fixture".to_string(),
        platform: proto::DevicePlatform::Macos as i32,
        local: true,
        labels: Default::default(),
      }],
    }))
  }

  async fn get_device(
    &self,
    _request: tonic::Request<auv_api_proto::auv::api::daemon::v1::GetDeviceRequest>,
  ) -> Result<tonic::Response<auv_api_proto::auv::api::daemon::v1::GetDeviceResponse>, tonic::Status> {
    Err(tonic::Status::unimplemented("not used by capture tests"))
  }
}

#[tonic::async_trait]
impl auv_api_proto::auv::api::runtime::v1::run_service_server::RunService for CaptureFixture {
  async fn create_run(
    &self,
    _request: tonic::Request<auv_api_proto::auv::api::runtime::v1::CreateRunRequest>,
  ) -> Result<tonic::Response<auv_api_proto::auv::api::runtime::v1::CreateRunResponse>, tonic::Status> {
    Err(tonic::Status::unimplemented("not used by capture tests"))
  }

  async fn list_runs(
    &self,
    _request: tonic::Request<auv_api_proto::auv::api::runtime::v1::ListRunsRequest>,
  ) -> Result<tonic::Response<auv_api_proto::auv::api::runtime::v1::ListRunsResponse>, tonic::Status> {
    use auv_api_proto::auv::api::daemon::v1 as daemon_proto;
    use auv_api_proto::auv::api::runtime::v1 as runtime_proto;
    Ok(tonic::Response::new(runtime_proto::ListRunsResponse {
      runs: vec![runtime_proto::Run {
        r#ref: Some(runtime_proto::RunRef {
          run_id: FIXTURE_RUN_ID.to_string(),
        }),
        phase: runtime_proto::RunPhase::Running as i32,
        devices: vec![daemon_proto::DeviceRef {
          device_id: FIXTURE_DEVICE_ID.to_string(),
        }],
        labels: Default::default(),
        created_at: None,
        completed_at: None,
      }],
    }))
  }

  async fn get_run(
    &self,
    _request: tonic::Request<auv_api_proto::auv::api::runtime::v1::GetRunRequest>,
  ) -> Result<tonic::Response<auv_api_proto::auv::api::runtime::v1::GetRunResponse>, tonic::Status> {
    use auv_api_proto::auv::api::daemon::v1 as daemon_proto;
    use auv_api_proto::auv::api::runtime::v1 as runtime_proto;
    Ok(tonic::Response::new(runtime_proto::GetRunResponse {
      run: Some(runtime_proto::Run {
        r#ref: Some(runtime_proto::RunRef {
          run_id: FIXTURE_RUN_ID.to_string(),
        }),
        phase: runtime_proto::RunPhase::Running as i32,
        devices: vec![daemon_proto::DeviceRef {
          device_id: FIXTURE_DEVICE_ID.to_string(),
        }],
        labels: Default::default(),
        created_at: None,
        completed_at: None,
      }),
    }))
  }

  async fn stop_run(
    &self,
    _request: tonic::Request<auv_api_proto::auv::api::runtime::v1::StopRunRequest>,
  ) -> Result<tonic::Response<auv_api_proto::auv::api::runtime::v1::StopRunResponse>, tonic::Status> {
    Err(tonic::Status::unimplemented("not used by capture tests"))
  }
}

#[tonic::async_trait]
impl auv_api_proto::auv::api::driver::v1::capture_stream_service_server::CaptureStreamService for CaptureFixture {
  type SubscribeFramesStream = tokio_stream::Empty<Result<auv_api_proto::auv::api::driver::v1::SubscribeFramesResponse, tonic::Status>>;
  type SubscribeVideoStream = tokio_stream::Empty<Result<auv_api_proto::auv::api::driver::v1::SubscribeVideoResponse, tonic::Status>>;

  async fn open_capture_stream(
    &self,
    _request: tonic::Request<auv_api_proto::auv::api::driver::v1::OpenCaptureStreamRequest>,
  ) -> Result<tonic::Response<auv_api_proto::auv::api::driver::v1::OpenCaptureStreamResponse>, tonic::Status> {
    use auv_api_proto::auv::api::driver::v1 as proto;
    self.opened.lock().unwrap().push(FIXTURE_LEASE_ID.to_string());
    let stream = proto::CaptureStreamRef {
      stream_id: FIXTURE_STREAM_ID.to_string(),
    };
    Ok(tonic::Response::new(proto::OpenCaptureStreamResponse {
      stream: Some(stream.clone()),
      lease: Some(proto::StreamLeaseRef {
        lease_id: FIXTURE_LEASE_ID.to_string(),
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
    request: tonic::Request<auv_api_proto::auv::api::driver::v1::CloseCaptureStreamRequest>,
  ) -> Result<tonic::Response<auv_api_proto::auv::api::driver::v1::CloseCaptureStreamResponse>, tonic::Status> {
    let lease_id = request.into_inner().lease.map(|lease| lease.lease_id).unwrap_or_default();
    self.closed.lock().unwrap().push(lease_id);
    Ok(tonic::Response::new(auv_api_proto::auv::api::driver::v1::CloseCaptureStreamResponse {}))
  }

  async fn subscribe_frames(
    &self,
    _request: tonic::Request<auv_api_proto::auv::api::driver::v1::SubscribeFramesRequest>,
  ) -> Result<tonic::Response<Self::SubscribeFramesStream>, tonic::Status> {
    Err(tonic::Status::unimplemented("not used by capture tests"))
  }

  async fn subscribe_video(
    &self,
    _request: tonic::Request<auv_api_proto::auv::api::driver::v1::SubscribeVideoRequest>,
  ) -> Result<tonic::Response<Self::SubscribeVideoStream>, tonic::Status> {
    Err(tonic::Status::unimplemented("not used by capture tests"))
  }

  async fn start_stream_recording(
    &self,
    _request: tonic::Request<auv_api_proto::auv::api::driver::v1::StartStreamRecordingRequest>,
  ) -> Result<tonic::Response<auv_api_proto::auv::api::driver::v1::StartStreamRecordingResponse>, tonic::Status> {
    Err(tonic::Status::unimplemented("not used by capture tests"))
  }

  async fn stop_stream_recording(
    &self,
    _request: tonic::Request<auv_api_proto::auv::api::driver::v1::StopStreamRecordingRequest>,
  ) -> Result<tonic::Response<auv_api_proto::auv::api::driver::v1::StopStreamRecordingResponse>, tonic::Status> {
    Err(tonic::Status::unimplemented("not used by capture tests"))
  }

  async fn get_stream_recording(
    &self,
    _request: tonic::Request<auv_api_proto::auv::api::driver::v1::GetStreamRecordingRequest>,
  ) -> Result<tonic::Response<auv_api_proto::auv::api::driver::v1::GetStreamRecordingResponse>, tonic::Status> {
    Err(tonic::Status::unimplemented("not used by capture tests"))
  }
}

#[tonic::async_trait]
impl auv_api_proto::auv::api::driver::v1::capture_service_server::CaptureService for CaptureFixture {
  async fn get_capture_image(
    &self,
    _request: tonic::Request<auv_api_proto::auv::api::driver::v1::GetCaptureImageRequest>,
  ) -> Result<tonic::Response<auv_api_proto::auv::api::driver::v1::GetCaptureImageResponse>, tonic::Status> {
    use auv_api_proto::auv::api::driver::v1 as proto;
    use auv_api_proto::auv::api::image::v1 as image_proto;
    let (width, height) = *self.image_size.lock().unwrap();
    Ok(tonic::Response::new(proto::GetCaptureImageResponse {
      image: Some(image_proto::EncodedImage {
        encoding: image_proto::ImageEncoding::Jpeg as i32,
        width,
        height,
        data: vec![0xff, 0xd8, 0xff, 0xd9],
      }),
    }))
  }
}

async fn serve_capture_fixture() -> (RunnerClient, CaptureFixture, tokio::task::JoinHandle<Result<(), tonic::transport::Error>>) {
  use auv_api_proto::auv::api::daemon::v1::device_service_server::DeviceServiceServer;
  use auv_api_proto::auv::api::driver::v1::capture_service_server::CaptureServiceServer;
  use auv_api_proto::auv::api::driver::v1::capture_stream_service_server::CaptureStreamServiceServer;
  use auv_api_proto::auv::api::runtime::v1::run_service_server::RunServiceServer;

  let fixture = CaptureFixture::default();
  let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind capture fixture");
  let address = listener.local_addr().expect("fixture address");
  let served = fixture.clone();
  let server = tokio::spawn(async move {
    tonic::transport::Server::builder()
      .add_service(DeviceServiceServer::new(served.clone()))
      .add_service(RunServiceServer::new(served.clone()))
      .add_service(CaptureStreamServiceServer::new(served.clone()))
      .add_service(CaptureServiceServer::new(served))
      .serve_with_incoming(tokio_stream::wrappers::TcpListenerStream::new(listener))
      .await
  });
  let context = auv::AuvContext {
    daemon_endpoint: Some(format!("http://{address}")),
    run_id: Some(FIXTURE_RUN_ID.to_string()),
    ..Default::default()
  };
  let client = auv::Client::from_context_with_credential(context, None).await.expect("connect capture fixture");
  let run = client.run(Default::default()).await.expect("attach fixture run");
  let runner = run.runner(auv::client::RunnerOptions::default()).await.expect("route fixture runner");
  (runner, fixture, server)
}

#[tokio::test]
async fn open_stream_lease_rolls_back_runner_lease_when_run_finish_fails() {
  let (runner, fixture, server) = serve_capture_fixture().await;
  let leases = Arc::new(CaptureStreamLeases::default());
  let selection = device("a");
  let reservation = leases.reserve(&selection).expect("reserve device slot");

  let outcome = open_stream_lease_with(
    reservation,
    runner,
    auv::client::runner::CaptureStreamOptions::default(),
    auv_cli_invoke::InvokeCancellation::new(),
    |_| async { Err("failed to stop the implicit Run".to_string()) },
  )
  .await
  .expect("tool failure, not protocol error");

  assert!(outcome.is_err(), "finish failure surfaces as a tool error");
  assert!(leases.get(FIXTURE_LEASE_ID).is_none(), "failed open must not retain a local lease");
  assert_eq!(
    *fixture.closed.lock().unwrap(),
    vec![FIXTURE_LEASE_ID.to_string()],
    "a newly opened Runner lease must be closed when finalizing its implicit Run fails"
  );
  leases.reserve(&selection).expect("device slot is free after rollback");
  server.abort();
}

#[tokio::test]
async fn open_stream_lease_rolls_back_runner_lease_when_cancelled_after_open() {
  let (runner, fixture, server) = serve_capture_fixture().await;
  let leases = Arc::new(CaptureStreamLeases::default());
  let selection = device("a");
  let reservation = leases.reserve(&selection).expect("reserve device slot");
  let cancellation = auv_cli_invoke::InvokeCancellation::new();
  let (finish_started_tx, finish_started_rx) = tokio::sync::oneshot::channel();
  let (release_finish_tx, release_finish_rx) = tokio::sync::oneshot::channel::<()>();

  let cancel_task = {
    let cancellation = cancellation.clone();
    tokio::spawn(async move {
      finish_started_rx.await.unwrap();
      cancellation.cancel();
      let _ = release_finish_tx.send(());
    })
  };

  let error =
    open_stream_lease_with(reservation, runner, auv::client::runner::CaptureStreamOptions::default(), cancellation, move |_| async move {
      let _ = finish_started_tx.send(());
      let _ = release_finish_rx.await;
      Ok(())
    })
    .await
    .expect_err("cancelled open must report cancellation");

  cancel_task.await.unwrap();
  assert!(error.message.contains("cancelled"), "{error:?}");
  tokio::time::timeout(Duration::from_secs(2), async {
    while fixture.closed.lock().unwrap().is_empty() {
      tokio::task::yield_now().await;
    }
  })
  .await
  .expect("cancelling after OpenCaptureStream succeeded must close the orphaned Runner lease");
  assert_eq!(*fixture.closed.lock().unwrap(), vec![FIXTURE_LEASE_ID.to_string()]);
  assert!(leases.get(FIXTURE_LEASE_ID).is_none(), "cancelled open must not retain a local lease");
  tokio::time::timeout(Duration::from_secs(2), async {
    while leases.reserve(&selection).is_err() {
      tokio::task::yield_now().await;
    }
  })
  .await
  .expect("device slot must be freed once rollback finishes");
  server.abort();
}

#[tokio::test]
async fn close_stream_lease_removes_local_entry_even_when_run_finish_fails() {
  let (runner, fixture, server) = serve_capture_fixture().await;
  let leases = Arc::new(CaptureStreamLeases::default());
  let selection = device("a");
  leases.reserve(&selection).expect("reserve").commit(FIXTURE_LEASE_ID, FIXTURE_STREAM_ID);

  let outcome =
    close_stream_lease_with(&leases, FIXTURE_LEASE_ID, runner, |_| async { Err("failed to stop the implicit Run".to_string()) }).await;

  assert!(outcome.is_err(), "finish failure still surfaces");
  assert_eq!(*fixture.closed.lock().unwrap(), vec![FIXTURE_LEASE_ID.to_string()]);
  assert!(leases.get(FIXTURE_LEASE_ID).is_none(), "already-closed Runner lease must be removed locally even when Run finish fails");
  leases.reserve(&selection).expect("device slot must not stay wedged after the Runner closed the lease");
  server.abort();
}

#[tokio::test]
async fn read_capture_image_rejects_zero_dimension_response() {
  let (runner, fixture, server) = serve_capture_fixture().await;
  *fixture.image_size.lock().unwrap() = (0, 0);

  let error = read_capture_image(
    runner,
    "cap-1".to_string(),
    CaptureImageOptions {
      region: None,
      max_size: Some(auv_driver::PixelSize::new(640, 480)),
      encoding: CaptureImageEncoding::Jpeg,
    },
  )
  .await
  .expect_err("zero-dimension image must be rejected so coordinate scaling cannot divide by zero");

  assert_eq!(error.code, FailureCode::Backend);
  server.abort();
}
