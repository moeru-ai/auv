//! MCP access to Runner-held captures and capture stream leases.
//!
//! `display.capture` (an invoke command) returns a `capture_id`; this module
//! backs the tools that fetch its pixels (`capture_read_image`) and hold a
//! display capture stream for the session (`capture_stream_open`,
//! `capture_stream_close`). Pixels leave the Runner only through the bounded
//! fetch (see "Image Payloads" in `AGENTS.md`). Design:
//! `docs/ai/references/invoke-cli/2026-12-25-mcp-capture-streams-design.md`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use auv::client::runner::{CaptureImageEncoding, CaptureImageOptions, CaptureRef, OpenedCaptureStream, RunnerClient};
use auv::selection::RootSelection;
use auv_cli_invoke::{FailureCode, InvokeFailure};
use base64::Engine as _;
use rmcp::model::{CallToolResult, Content};
use schemars::JsonSchema;
use serde::Deserialize;

use crate::commands::invoke::InvokeRoute;

/// NOTICE(mcp-capture-image-edge): the same per-edge bounds as
/// `artifact_read_image`, so both image tools answer one size contract.
const MAX_IMAGE_EDGE: u32 = 4096;
const DEFAULT_IMAGE_EDGE: u32 = 2048;
/// Matches the Runner's lease idle cap (`MAX_LEASE_IDLE`).
const MAX_LEASE_IDLE_MS: u64 = 60 * 60 * 1000;
/// Matches the Runner's frame rate cap (`MAX_FPS`).
const MAX_STREAM_FPS: u32 = 120;
/// NOTICE(mcp-capture-stream-release-timeout): a release at session end must
/// not hold the exiting server; the Runner's idle timeout ends a lease that
/// this limit cut short.
const LEASE_RELEASE_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct CaptureReadImageRequest {
  /// `result.capture.capture_id` from `invoke display.capture`, `window.capture` or `display.captureRegion` (Runner route).
  pub(super) capture_id: String,
  /// Output encoding. Defaults to jpeg.
  #[serde(default)]
  pub(super) format: CaptureImageFormat,
  /// Maximum output width in pixels, 1..=4096. Defaults to 2048.
  #[serde(default = "default_image_edge")]
  pub(super) max_width: u32,
  /// Maximum output height in pixels, 1..=4096. Defaults to 2048.
  #[serde(default = "default_image_edge")]
  pub(super) max_height: u32,
  /// Exact configured Device name; must reach the Runner that made the capture. Omit for the server's root selection.
  #[serde(default)]
  pub(super) device_name: Option<String>,
  /// Canonical Device ID or unambiguous prefix; omit for the server's root selection.
  #[serde(default)]
  pub(super) device_id: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum CaptureImageFormat {
  #[default]
  Jpeg,
  Png,
  // TODO(mcp-capture-image-webp): JPEG and PNG only; add WebP if MCP clients
  // accept image/webp content.
}

fn default_image_edge() -> u32 {
  DEFAULT_IMAGE_EDGE
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct CaptureStreamOpenRequest {
  /// The lease ends after this many milliseconds without a capture answered from the stream, 1..=3600000. Defaults to the Runner's 60000.
  #[serde(default)]
  pub(super) idle_timeout_ms: Option<u64>,
  /// Upper bound on frames per second the OS delivers, 1..=120. Defaults to the Runner's 60.
  #[serde(default)]
  pub(super) max_fps: Option<u32>,
  /// Exact configured Device name; omit for the server's root selection or the local Runner.
  #[serde(default)]
  pub(super) device_name: Option<String>,
  /// Canonical Device ID or unambiguous prefix; omit for the server's root selection or the local Runner.
  #[serde(default)]
  pub(super) device_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct CaptureStreamCloseRequest {
  /// `lease_id` returned by `capture_stream_open` on this server instance.
  pub(super) lease_id: String,
}

impl CaptureReadImageRequest {
  pub(super) fn image_options(&self) -> Result<CaptureImageOptions, String> {
    if self.capture_id.trim().is_empty() {
      return Err("capture_id must be nonempty".to_string());
    }
    for (name, value) in [
      ("max_width", self.max_width),
      ("max_height", self.max_height),
    ] {
      if !(1..=MAX_IMAGE_EDGE).contains(&value) {
        return Err(format!("{name} must be within 1..={MAX_IMAGE_EDGE}"));
      }
    }
    // TODO(mcp-capture-image-region): GetCaptureImage also crops to `region`
    // or `screen_region`; expose them when a client needs crops.
    Ok(CaptureImageOptions {
      region: None,
      max_size: Some(auv_driver::PixelSize::new(self.max_width, self.max_height)),
      encoding: match self.format {
        CaptureImageFormat::Jpeg => CaptureImageEncoding::Jpeg,
        CaptureImageFormat::Png => CaptureImageEncoding::Png,
      },
    })
  }
}

impl CaptureStreamOpenRequest {
  /// The primary display at native resolution: the target and resolution
  /// that `display.capture` reads, since the Runner keeps one stream per
  /// target and resolution and a mismatched lease would never answer.
  // TODO(mcp-capture-stream-display-selection): display.capture takes no
  // selector or resolution, so a lease opens the primary display at native
  // resolution to match it; widen both together.
  // TODO(mcp-capture-stream-window-targets): leases cover the primary display
  // only; add window targets when an MCP client needs a window stream and
  // window.capture takes max-stream-frame-age-ms.
  pub(super) fn stream_options(&self) -> Result<auv::client::runner::CaptureStreamOptions, String> {
    if let Some(timeout) = self.idle_timeout_ms
      && !(1..=MAX_LEASE_IDLE_MS).contains(&timeout)
    {
      return Err(format!("idle_timeout_ms must be within 1..={MAX_LEASE_IDLE_MS}"));
    }
    if let Some(fps) = self.max_fps
      && !(1..=MAX_STREAM_FPS).contains(&fps)
    {
      return Err(format!("max_fps must be within 1..={MAX_STREAM_FPS}"));
    }
    Ok(auv::client::runner::CaptureStreamOptions {
      resolution: auv_driver::CaptureResolution::Native,
      max_fps: self.max_fps,
      idle_timeout: self.idle_timeout_ms.map(Duration::from_millis),
    })
  }
}

/// Connects a Runner client for one call on `selection` and returns the
/// resolved daemon execution context (for implicit-Run finalization) and its
/// Run ID.
async fn connect_runner(
  selection: &RootSelection,
  local_runner: bool,
) -> Result<(RunnerClient, crate::commands::plugin::ResolvedExecutionContext, Option<String>), InvokeFailure> {
  let route = if !selection.is_empty() {
    InvokeRoute::Selected
  } else if local_runner {
    InvokeRoute::LocalRunner
  } else {
    // Direct: this process owns no capture store and no stream registry.
    return Err(InvokeFailure::new(
      FailureCode::Unsupported,
      "captures held by a Runner and capture streams need the Runner route; serve MCP without --no-daemon or select a Device",
    ));
  };
  let context = match crate::commands::invoke::resolve_route(route, selection).await {
    Ok(Some((context, _))) => context,
    Ok(None) => unreachable!("Runner routes always resolve a daemon context"),
    Err(failure) => return Err(failure),
  };
  let run_id = context.context.run_id.clone();
  let connected = async {
    let credential = context.credential.as_ref().map(auv::selection::Credential::expose);
    let client = auv::Client::from_context_with_credential(context.context.clone(), credential).await?;
    let run = client.run(Default::default()).await?;
    run.runner(auv::client::RunnerOptions::default()).await
  }
  .await;
  match connected {
    Ok(runner) => Ok((runner, context, run_id)),
    Err(error) => {
      let _ = context.finish(false).await;
      Err(error.into())
    }
  }
}

/// Runs one Runner call on the route an `invoke` call with `selection`
/// would take (see `commands::invoke::invoke_route`), under its own implicit
/// Run or the selected Run. Returns the result and the daemon Run ID.
///
/// NOTICE(mcp-capture-runner-affinity): `CaptureRef`s and stream leases are
/// Runner resources, valid on a Run-affine route to the same Runner. Each
/// call here makes its own implicit Run, so a `capture_id` or lease from one
/// call works in the next only because the daemon reuses its one lazily
/// created `auv.core.local` Runner, not by contract. If the daemon starts
/// routing new Runs to different Runner instances, the MCP session must own
/// one Run for its lifetime (owner decision Q2 in the design note; a root
/// `--run` already gives contract affinity).
pub(super) async fn on_runner<T, Call, Fut>(
  selection: &RootSelection,
  local_runner: bool,
  call: Call,
) -> (Result<T, InvokeFailure>, Option<String>)
where
  Call: FnOnce(RunnerClient) -> Fut,
  Fut: Future<Output = Result<T, InvokeFailure>>,
{
  let (runner, context, run_id) = match connect_runner(selection, local_runner).await {
    Ok(connected) => connected,
    Err(failure) => return (Err(failure), None),
  };
  let result = call(runner).await;
  let finished = context.finish(result.is_ok()).await;
  let result = match (result, finished) {
    (Ok(_), Err(error)) => Err(error.into()),
    (result, _) => result,
  };
  (result, run_id)
}

/// Fetches bounded, encoded pixels of a Runner-held capture.
pub(super) async fn read_capture_image(
  runner: RunnerClient,
  capture_id: String,
  options: CaptureImageOptions,
) -> Result<CallToolResult, InvokeFailure> {
  let image = runner.captures().image(&CaptureRef::new(capture_id.clone()), options).await?;
  if image.encoding != options.encoding || image.data.is_empty() || image.size.width == 0 || image.size.height == 0 {
    return Err(InvokeFailure::new(FailureCode::Backend, "GetCaptureImage returned no valid image in the requested encoding"));
  }
  if image.data.len() > super::artifact_image::MAX_OUTPUT_BYTES {
    return Err(InvokeFailure::new(FailureCode::InvalidInput, "encoded image exceeds 8 MiB; request a smaller image"));
  }
  let mime_type = match options.encoding {
    CaptureImageEncoding::Png => "image/png",
    _ => "image/jpeg",
  };
  Ok(CallToolResult::success(vec![
    Content::text(
      serde_json::json!({
        "capture_id": capture_id,
        "mime_type": mime_type,
        "bytes": image.data.len(),
        "width": image.size.width,
        "height": image.size.height,
      })
      .to_string(),
    ),
    Content::image(base64::engine::general_purpose::STANDARD.encode(&image.data), mime_type),
  ]))
}

pub(super) fn opened_stream_result(opened: &OpenedCaptureStream, run_id: Option<&str>) -> serde_json::Value {
  let status = &opened.status;
  serde_json::json!({
    "status": "completed",
    "run_id": run_id,
    "lease_id": opened.lease.id(),
    "stream": {
      "stream_id": opened.stream.id(),
      "state": status.state.as_str(),
      "reason": (!status.reason.is_empty()).then_some(status.reason.as_str()),
      "pixel_size": status.pixel_size.map(|size| serde_json::json!({ "width": size.width, "height": size.height })),
    },
  })
}

/// A failed capture tool call, in the shape of an `invoke` failure.
pub(super) fn failed(tool: &str, failure: InvokeFailure, run_id: Option<String>) -> CallToolResult {
  CallToolResult::structured_error(serde_json::json!({
    "status": "failed",
    "tool": tool,
    "run_id": run_id,
    "failure": failure.to_string(),
    "failure_details": failure,
  }))
}

/// A lease this server opened, with the route that reaches its Runner.
#[derive(Clone, Debug)]
pub(super) struct OpenLease {
  pub(super) selection: RootSelection,
  pub(super) stream_id: String,
}

/// The capture stream leases one MCP server instance holds. The server
/// releases them at session end; the Runner's idle timeout ends them when the
/// process dies first.
///
/// NOTICE(mcp-capture-stream-retention): an open lease is not Runner or
/// daemon activity. A local daemon exits 5 minutes after its last call and
/// takes the Runner and its leases with it, so an `idle_timeout_ms` above 5
/// minutes does not keep a stream through a longer pause without calls.
// TODO(mcp-capture-stream-lease-keepalive): the lease is renewed only by
// captures answered from its stream; add a server-side renewal only if
// clients pause longer than idle_timeout_ms and need the stream to survive.
// TODO(mcp-capture-stream-lease-count): one lease per Device while the only
// target is the primary display; raise it with window targets.
#[derive(Debug, Default)]
pub(super) struct CaptureStreamLeases {
  state: Mutex<LeaseState>,
}

#[derive(Debug, Default)]
struct LeaseState {
  open: BTreeMap<String, OpenLease>,
  /// Devices with an open call in flight, so concurrent opens cannot both
  /// pass the one-lease check.
  opening: BTreeSet<String>,
}

/// A Device slot taken for one open call; dropping it without `commit`
/// frees the slot.
pub(super) struct LeaseReservation {
  leases: Arc<CaptureStreamLeases>,
  device: String,
  selection: RootSelection,
}

impl LeaseReservation {
  pub(super) fn commit(self, lease_id: &str, stream_id: &str) {
    self.leases.lock().open.insert(
      lease_id.to_string(),
      OpenLease {
        selection: self.selection.clone(),
        stream_id: stream_id.to_string(),
      },
    );
  }
}

impl Drop for LeaseReservation {
  fn drop(&mut self) {
    self.leases.lock().opening.remove(&self.device);
  }
}

impl CaptureStreamLeases {
  fn lock(&self) -> MutexGuard<'_, LeaseState> {
    self.state.lock().unwrap_or_else(PoisonError::into_inner)
  }

  /// Takes the Device slot for a new lease, or names the lease that holds it.
  pub(super) fn reserve(self: &Arc<Self>, selection: &RootSelection) -> Result<LeaseReservation, InvokeFailure> {
    let device = device_key(selection);
    let mut state = self.lock();
    if let Some((lease_id, _)) = state.open.iter().find(|(_, lease)| device_key(&lease.selection) == device) {
      return Err(InvokeFailure::new(
        FailureCode::FailedPrecondition,
        format!("this server already holds capture stream lease {lease_id} for that Device; close it first"),
      ));
    }
    if !state.opening.insert(device.clone()) {
      return Err(InvokeFailure::new(FailureCode::FailedPrecondition, "a capture stream lease for that Device is already opening"));
    }
    Ok(LeaseReservation {
      leases: Arc::clone(self),
      device,
      selection: selection.clone(),
    })
  }

  pub(super) fn get(&self, lease_id: &str) -> Option<OpenLease> {
    self.lock().open.get(lease_id).cloned()
  }

  pub(super) fn remove(&self, lease_id: &str) -> Option<OpenLease> {
    self.lock().open.remove(lease_id)
  }

  /// Removes every lease, for release at session end.
  pub(super) fn drain(&self) -> Vec<(String, OpenLease)> {
    std::mem::take(&mut self.lock().open).into_iter().collect()
  }
}

/// The Device a selection reaches, as far as the server can tell before
/// resolving it.
fn device_key(selection: &RootSelection) -> String {
  format!("name={:?};id={:?};run={:?}", selection.device_name.as_deref(), selection.device_id.as_deref(), selection.run_id.as_deref())
}

/// Best-effort rollback for a lease that was opened on the Runner but could
/// not be returned to the MCP caller (implicit-Run finalization failed or the
/// request was cancelled).
async fn rollback_opened_lease(runner: &RunnerClient, lease: &auv::client::runner::StreamLeaseRef) {
  match tokio::time::timeout(LEASE_RELEASE_TIMEOUT, runner.capture_streams().close(lease)).await {
    Ok(Ok(())) => {}
    Ok(Err(error)) => eprintln!("warning: failed to roll back capture stream lease {}: {error}", lease.id()),
    Err(_) => eprintln!("warning: rolling back capture stream lease {} timed out; the Runner ends it after its idle timeout", lease.id()),
  }
}

/// Opens a primary display stream lease on the Runner route, rolling it back
/// if finalizing the implicit Run fails or the request is cancelled.
pub(super) async fn open_stream_lease(
  leases: &Arc<CaptureStreamLeases>,
  selection: &RootSelection,
  local_runner: bool,
  options: auv::client::runner::CaptureStreamOptions,
  cancellation: auv_cli_invoke::InvokeCancellation,
) -> Result<(Result<OpenedCaptureStream, InvokeFailure>, Option<String>), rmcp::ErrorData> {
  if cancellation.is_cancelled() {
    return Err(rmcp::ErrorData::internal_error("capture_stream_open cancelled", None));
  }
  let reservation = match leases.reserve(selection) {
    Ok(reservation) => reservation,
    Err(failure) => return Ok((Err(failure), None)),
  };
  let (runner, context, run_id) = tokio::select! {
    biased;
    _ = cancellation.cancelled() => {
      return Err(rmcp::ErrorData::internal_error("capture_stream_open cancelled", None));
    }
    connected = connect_runner(selection, local_runner) => match connected {
      Ok(connected) => connected,
      Err(failure) => return Ok((Err(failure), None)),
    },
  };
  let result = open_stream_lease_with(reservation, runner, options, cancellation, |succeeded| context.finish(succeeded)).await?;
  Ok((result, run_id))
}

/// Opens a primary display stream lease on an already-connected Runner and
/// finalizes its implicit Run. If finalizing fails or the caller cancels
/// before receiving `lease_id`, the newly opened Runner lease is closed so it
/// does not leak.
pub(super) async fn open_stream_lease_with<Finish, FinishFut>(
  reservation: LeaseReservation,
  runner: RunnerClient,
  options: auv::client::runner::CaptureStreamOptions,
  cancellation: auv_cli_invoke::InvokeCancellation,
  finish: Finish,
) -> Result<Result<OpenedCaptureStream, InvokeFailure>, rmcp::ErrorData>
where
  Finish: FnOnce(bool) -> FinishFut + Send + 'static,
  FinishFut: Future<Output = Result<(), String>> + Send + 'static,
{
  if cancellation.is_cancelled() {
    let _ = finish(false).await;
    return Err(rmcp::ErrorData::internal_error("capture_stream_open cancelled", None));
  }
  let (tx, mut rx) = tokio::sync::oneshot::channel::<Result<(OpenedCaptureStream, LeaseReservation, RunnerClient), InvokeFailure>>();
  let task_cancel = cancellation.clone();
  // Spawned so cancelling the MCP waiter never abandons an in-flight
  // OpenCaptureStream lease or its implicit Run: if cancelled before the
  // caller receives `lease_id`, the task closes the lease on the Runner and
  // finalizes the Run before releasing the Device reservation.
  tokio::spawn(async move {
    let opened =
      runner.capture_streams().open(auv::client::runner::CaptureStreamTarget::Display(None), options).await.map_err(InvokeFailure::from);
    match opened {
      Err(failure) => {
        let _ = finish(false).await;
        let _ = tx.send(Err(failure));
      }
      Ok(opened) => {
        if task_cancel.is_cancelled() {
          rollback_opened_lease(&runner, &opened.lease).await;
          let _ = finish(false).await;
          return;
        }
        match finish(true).await {
          Err(error) => {
            rollback_opened_lease(&runner, &opened.lease).await;
            let _ = tx.send(Err(error.into()));
          }
          Ok(()) => {
            if task_cancel.is_cancelled() {
              rollback_opened_lease(&runner, &opened.lease).await;
              return;
            }
            if let Err(Ok((opened, _reservation, runner))) = tx.send(Ok((opened, reservation, runner))) {
              rollback_opened_lease(&runner, &opened.lease).await;
            }
          }
        }
      }
    }
  });
  tokio::select! {
    biased;
    _ = cancellation.cancelled() => {
      if let Ok(Ok((opened, reservation, runner))) = rx.try_recv() {
        tokio::spawn(async move {
          let _reservation = reservation;
          rollback_opened_lease(&runner, &opened.lease).await;
        });
      }
      Err(rmcp::ErrorData::internal_error("capture_stream_open cancelled", None))
    }
    outcome = &mut rx => match outcome {
      Ok(Ok((opened, reservation, _runner))) => {
        reservation.commit(opened.lease.id(), opened.stream.id());
        Ok(Ok(opened))
      }
      Ok(Err(failure)) => Ok(Err(failure)),
      Err(_) => Err(rmcp::ErrorData::internal_error("capture_stream_open did not complete", None)),
    },
  }
}

/// Closes a lease on its recorded route and removes it from `leases` as soon
/// as the Runner accepts the close or reports `NotFound`.
pub(super) async fn close_stream_lease(
  leases: &CaptureStreamLeases,
  lease_id: &str,
  lease: &OpenLease,
  local_runner: bool,
) -> (Result<(), InvokeFailure>, Option<String>) {
  let (runner, context, run_id) = match connect_runner(&lease.selection, local_runner).await {
    Ok(connected) => connected,
    Err(failure) => return (Err(failure), None),
  };
  let result = close_stream_lease_with(leases, lease_id, runner, |succeeded| context.finish(succeeded)).await;
  (result, run_id)
}

/// Closes a lease on an already-connected Runner and finalizes its implicit
/// Run. The local lease entry is removed before finalizing the Run so a finish
/// failure or cancellation cannot leave an already-closed lease wedged.
pub(super) async fn close_stream_lease_with<Finish, FinishFut>(
  leases: &CaptureStreamLeases,
  lease_id: &str,
  runner: RunnerClient,
  finish: Finish,
) -> Result<(), InvokeFailure>
where
  Finish: FnOnce(bool) -> FinishFut,
  FinishFut: Future<Output = Result<(), String>>,
{
  let reference = auv::client::runner::StreamLeaseRef::new(lease_id);
  let result = runner.capture_streams().close(&reference).await.map_err(InvokeFailure::from);
  // A lease the Runner closed or no longer knows is gone either way.
  if result.is_ok() || result.as_ref().is_err_and(|failure| failure.code == FailureCode::NotFound) {
    leases.remove(lease_id);
  }
  let finished = finish(result.is_ok()).await;
  match (result, finished) {
    (Ok(()), Err(error)) => Err(error.into()),
    (result, _) => result,
  }
}

/// Closes one lease on its own route, within the release limit.
pub(super) async fn close_lease(lease_id: &str, lease: &OpenLease, local_runner: bool) -> (Result<(), InvokeFailure>, Option<String>) {
  let reference = auv::client::runner::StreamLeaseRef::new(lease_id);
  on_runner(&lease.selection, local_runner, |runner| async move { runner.capture_streams().close(&reference).await.map_err(Into::into) })
    .await
}

/// Releases every lease at session end. Failures go to stderr: stdout
/// carries only JSON-RPC.
pub(super) async fn release_all(leases: &CaptureStreamLeases, local_runner: bool) {
  for (lease_id, lease) in leases.drain() {
    match tokio::time::timeout(LEASE_RELEASE_TIMEOUT, close_lease(&lease_id, &lease, local_runner)).await {
      Ok((Ok(()), _)) => {}
      Ok((Err(failure), _)) => eprintln!("warning: failed to release capture stream lease {lease_id}: {failure}"),
      Err(_) => eprintln!("warning: releasing capture stream lease {lease_id} timed out; the Runner ends it after its idle timeout"),
    }
  }
}

#[cfg(test)]
#[path = "mcp_capture_test.rs"]
mod tests;
