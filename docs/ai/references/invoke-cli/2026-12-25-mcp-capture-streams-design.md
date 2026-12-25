# MCP capture streams design

Status: accepted by the owner on 2026-12-25 (decisions in section 9) and
implemented on branch `feat/mcp-capture-streams`. Classification: approved
feature (the owner named this slice: capture stream support for
`auv mcp serve`). Evidence: unit tests and one live probe on one Mac (section
7); not a support claim.

The tool names are decided (Q1). Argument names, result field names, limits
and defaults stay *provisional* until the experimental capture stream API
graduates.

## Purpose

FlashCUA (`evals/flashcua`) must drive one desktop fast through MCP. PR #569
adds a second, eval-only MCP server in TypeScript
(`evals/flashcua/src/mcp.ts`, `tools.ts`, `guest.ts` on
`split/F4-flashcua-mcp`) because `auv mcp serve` cannot answer captures from a
capture stream. This design adds the missing parts to `auv mcp serve`, so
FlashCUA can use it and #569 can close.

#569 has six tools. They are the requirements, not the design:

| #569 tool | What it needs from AUV |
| --- | --- |
| `capture_display` | Primary display capture: `CaptureRef` plus bounds, pixel size, scale, ThumbHash, backend, source (one-shot or stream), stream identity and frame time, stream fallback. No pixels. Bounded stream frame age. |
| `get_capture_image` | Explicit bounded pixel fetch of that reference: JPEG or PNG, max size. |
| `click` (count 1 or 2), `move_mouse`, `press_keys`, `type_text` | Screen-point input with the typed `InputActionResult` receipt. |
| (`--display-stream` server flag) | A display stream lease held for the session. |

## 1. The gap today

What `auv mcp serve` has (`crates/auv-cli/src/commands/mcp.rs`):

- Tools: `invoke` (`mcp.rs:462`), `artifact_read_image` (`mcp.rs:557`),
  `device_list_user_sessions` and the other `device_*` tools (`mcp.rs:591`ff),
  `op_run` (`mcp.rs:716`).
- `invoke` uses the same route rule as `auv invoke`
  (`crate::commands::invoke::invoke_route`, called at `mcp.rs:480`). Without a
  root selection and without `--no-daemon`, the call goes to the local daemon's
  Runner (`InvokeRoute::LocalRunner`, `commands/invoke.rs:85-110`). Each call
  creates an implicit Run and stops it at the end
  (`ResolvedExecutionContext::finish`, `commands/plugin.rs:114`).

Input is already covered. These are typed invoke commands with Runner arms, and
every result carries `action: InputActionResult`:

| Need | Invoke command | Runner arm |
| --- | --- | --- |
| click, double click | `input.clickPoint` with `click-count` (`commands/input.rs:600-614`, `789`) | `runner.rs:560`, `611` |
| move | `input.moveMouse` (`commands/input.rs:94`) | `runner.rs:538` |
| keys | `input.pressKeys` (`commands/input.rs:432`) | `runner.rs:170` |
| type | `input.typeText` (`commands/input.rs:337`) | `runner.rs:170` |

A failed or partial delivery returns a structured error with
`failure_details` (an `InvokeFailure` with `input_progress`), see
`invoke_tool_result` at `mcp.rs:394`. **So this design adds no input tools.**

Capture is not covered. `invoke display.capture` exists
(`commands/display.rs:27-66`), but:

1. Its result has no capture reference. `CaptureResult`
   (`commands/mod.rs:12-18`) has only bounds, pixel size, scale, backend and
   `fallback_reason`. The Runner arm (`runner.rs:299-310`) drops the
   `CaptureRef` and ThumbHash that the Runner returned.
2. The Rust client cannot see or request streams.
   `DisplaysClient::capture_with` always sends `max_stream_frame_age: None`
   (`crates/auv/src/client/runner.rs:753-775`, marked
   `TODO(capture-stream-client)` at `runner.rs:762`). `RunnerCapture`
   (`client/runner/capture.rs:33-48`) has no `source`, `frame_time`, `stream`
   or `stream_fallback`, although the wire `CapturedFrame` has them
   (`proto/auv/api/driver/v1/capture.proto:55-64`).
3. Nothing opens or closes a stream lease. The Rust client has no
   `CaptureStreamService` client at all. The TS SDK has one
   (`runner.captureStreams`, used by #569 `guest.ts`).
4. No MCP tool fetches pixels by `CaptureRef`. `artifact_read_image` reads
   stored trace artifacts only, re-encoded as PNG (`mcp_image.rs`). That is
   the slow path: the Runner arm first fetches full RGBA
   (`evidence_pixels`, `runner.rs:600-609`), then encodes a lossless WebP
   artifact inline (`emit_capture_with_receipt`, `artifact.rs:25-43`), then
   the read decodes the WebP and encodes a PNG.

## 2. Proposed surface

The rule I used: put each piece where the shared execution model already
lives.

- **A capture is a typed operation.** `display.capture` is already one invoke
  command for CLI and MCP. Extend that command. Do not add a second MCP
  capture tool.
- **A lease is a session resource.** Its owner must release it when the MCP
  session ends. An invoke command runs one call and keeps no state after it,
  so it cannot own that release. The lease goes in the MCP frontend, as
  first-class tools over a new typed Rust client method. Library callers use
  the same Rust client.
- **Pixels as MCP image content are frontend presentation.** The reason is
  the same as for `artifact_read_image`. The new tool calls the existing
  `GetCaptureImage` RPC through the existing `CapturesClient::image`
  (`client/runner/capture.rs:136`).

### 2.1 `invoke display.capture`, extended (CLI and MCP)

New input (CLI flag and MCP `inputs` key):

| Key | Type | Meaning |
| --- | --- | --- |
| `max-stream-frame-age-ms` | integer, 0..=10000, optional | Oldest stream frame the capture accepts. Absence uses the Runner default (two frame intervals, at most 100 ms). Sent as `CaptureDisplayRequest.max_stream_frame_age`. |

The 0..=10000 bound is provisional. The Runner accepts any non-negative value.

New fields in `result.capture` (the shared `CaptureResult`). A field without a
value is not written:

| Field | Route | Meaning |
| --- | --- | --- |
| `capture_id` | Runner only | `CaptureRef.capture_id`. Use it with `capture_read_image`. |
| `thumbhash` | Runner only | Base64 ThumbHash, about 20 bytes. |
| `source` | both | `"one_shot"` or `"stream"`. The direct route always reports `"one_shot"`. `UNSPECIFIED` from an older Runner is read as `"one_shot"`, as `capture.proto:55-57` says. |
| `stream` | Runner, source stream | `{ "stream_id", "frame_time": { "arrival_time_ns", "source_time_ns"?, "source_kind", "source_sequence" } }`. Nanosecond and sequence fields are JSON strings (proto JSON convention, Q6). |
| `stream_fallback` | Runner | `{ "cause": "stale_frame" \| "no_frame" \| "suspended" \| "lost" \| "target_unresolved" \| "read_failed", "detail" }`, set only when an open stream could not answer. |

`CaptureResult` is shared, so `window.capture` and `display.captureRegion`
results get `capture_id`, `thumbhash` and `source` too. They do not get the
frame-age input (see section 8).

The direct route (`--no-daemon`, or an embedder without the local Runner):
when `max-stream-frame-age-ms` is set, the command fails with `unsupported`:
"capture streams need the Runner route; run without --no-daemon". The flag
cannot have an effect in this process, so it is an error, not an ignored
option. Without the flag, the direct route works as it does today.

MCP call:

```json
{ "name": "invoke", "arguments": { "command_id": "display.capture", "inputs": { "max-stream-frame-age-ms": "50" } } }
```

### 2.2 `capture_stream_open` (MCP tool)

Opens a lease on a primary display capture stream at native resolution. While
the lease is open, `display.capture` answers from the stream's newest frame.

Arguments (`deny_unknown_fields`):

| Field | Type | Default |
| --- | --- | --- |
| `idle_timeout_ms` | integer, 1..=3600000 | Runner default, 60000 |
| `max_fps` | integer, 1..=120 | Runner default, 60 |
| `device_name`, `device_id` | string | Root selection, as `invoke` |

The target is fixed: the primary display, at native resolution. It must match
what `display.capture` asks for. The Runner keeps one stream per
(target, resolution). A lease at another resolution would not match, and every
capture would be one-shot with no `stream_fallback` to explain why.

Result (`structuredContent`):

```json
{ "status": "completed", "run_id": "…", "lease_id": "…",
  "stream": { "stream_id": "…", "state": "opening" | "live" | "suspended" | "lost" | "display_off", "reason": "…" | null, "pixel_size": { "width": 0, "height": 0 } | null } }
```

(Implementation note: the proposal put the stream state under a top-level
`status` object; it moved under `stream` so `status` keeps the
`completed`/`failed` meaning it has in `invoke` results.)

Calls: `OpenCaptureStream { target: display {}, profile: { resolution: NATIVE, max_fps }, idle_timeout }`
through a new `RunnerClient::capture_streams().open(..)`.

### 2.3 `capture_stream_close` (MCP tool)

Arguments: `lease_id` (required). The tool accepts only leases that this
server instance opened. It routes to the Device recorded when the lease
opened, so the tool takes no Device fields. Calls `CloseCaptureStream`.

Result: `{ "status": "completed", "run_id": "…", "lease_id": "…", "stream_id": "…" }`.
A Runner `not_found` (the lease already expired) is returned as the failure,
and the server forgets the lease either way.

### 2.4 `capture_read_image` (MCP tool)

Returns the pixels of a capture held by the Runner, as one MCP image content
block plus a JSON text block.

| Field | Type | Default |
| --- | --- | --- |
| `capture_id` | string, required | from a `result.capture.capture_id` |
| `format` | `"jpeg"` \| `"png"` | `"jpeg"` |
| `max_width`, `max_height` | integer, 1..=4096 | 2048, the same limits as `artifact_read_image` |
| `device_name`, `device_id` | string | Root selection. Must reach the Runner that made the capture. |

The image is fitted inside the maximum size. Its aspect ratio stays the same.
It is never enlarged. Metadata:
`{ capture_id, mime_type, bytes, width, height }`. The description tells the
client how to map a pixel to the screen with the capture's logical bounds:
`x = bounds.x + px * bounds.width / width`. That formula does not need the
scale factor.

Calls `GetCaptureImage { capture, max_size, encoding }` through
`CapturesClient::image`. It shares the existing two-slot `image_read_slots`
admission with `artifact_read_image` (`mcp.rs:58`, `mcp.rs:562-584`). A busy
server answers with the same "retry" error.

### 2.5 Error categories

- **Schema errors** (unknown field, value out of range, wrong type): MCP
  `invalid_params`, before any route resolution. This is the same as the
  existing tools.
- **Execution failures**: a structured error result with the same shape as
  `invoke` failures: `{ status: "failed", failure, failure_details: InvokeFailure, run_id? }`.
  The new tools reuse `InvokeFailure` and `FailureCode`. The existing
  `From<CapabilityError>` / `From<PlacementError>`
  (`crates/auv-cli-invoke/src/command.rs:296-330`) map gRPC status to codes:
  - `unsupported`: the server is on the direct route (`--no-daemon`, an
    embedder), or the Runner answered `UNIMPLEMENTED` (a platform without a
    display stream backend).
  - `not_found`: the Runner evicted or never had the capture, or the lease
    expired. A `lease_id` that this server did not open is also `not_found`.
    The server does not contact the Runner for it.
  - `failed_precondition`: this server already holds a lease for that
    Device (section 4).
  - `invalid_input`: the Runner rejected an argument (`INVALID_ARGUMENT`).
  - `backend` / `command_failed`: other Runner or daemon failures, as invoke
    classifies them today.

## 3. Execution route

All three new tools use the `invoke` route rule. The tool calls
`invoke_route` and `resolve_route` (`commands/invoke.rs:85-133`), connects the
Rust client from the resolved context, takes `run.runner(..)`, makes one RPC,
and calls `ResolvedExecutionContext::finish`. These are the same steps as one
invoke call (`mcp.rs:478-519`). No new placement code.

- **Local Runner** (`auv mcp serve`, the default): same daemon and
  `auv.core.local` Runner as `invoke`. The daemon starts automatically when
  none runs.
- **Selected Device or Run** (root `--device`, `--device-id`, `--run`, or
  per-call `device_name` / `device_id`): routed like `invoke`.
- **Direct** (`--no-daemon`, or a `serve_stdio_with_registry` embedder, where
  `local_runner` is false at `mcp.rs:224-227`): this process has no Runner,
  so it has no capture store and no stream registry. All three tools fail at
  once with `unsupported` and do not try a one-shot fallback.

NOTICE: `CaptureRef` and stream leases are Runner resources ("Resource
reference scope" in `TERMS_AND_CONCEPTS.md`). The contract says they are valid
only on a Run-affine route. Each MCP call makes its own implicit Run, so there
is no Run affinity between calls. In practice this works today for two
reasons. The Runner cannot see Runs (`capture_store.rs:51-58`). And the daemon
reuses one lazily created `auv.core.local` instance
(`TERMS_AND_CONCEPTS.md`, Runner). But this is current behavior, not the
contract. With root `--run <id>`, the affinity is part of the contract. See
open question Q2.

## 4. Lease lifecycle

- **Owner.** The `McpServer` instance owns a lease registry, shared by its
  clones (like `image_artifacts`). Each entry holds `lease_id`, `stream_id`
  and the resolved selection (the route), so close and cleanup reach the same
  Device.
- **One lease per Device per server** in this slice. With one target (the
  primary display at native resolution), a second lease would hold the same
  stream and add nothing. A second open fails with `failed_precondition` and
  names the existing `lease_id`.
- **Release paths:**
  1. `capture_stream_close`.
  2. MCP session end. `serve_server` (`mcp.rs:1203`) keeps a clone of the
     server. When `service.waiting()` returns (stdin EOF or client
     disconnect), it closes every registered lease. Each close has a 3 s
     limit. Failures are logged to stderr, because stdout carries only
     JSON-RPC. The process then exits as it does now.
  3. Lease idle timeout in the Runner. This covers a killed process or
     SIGKILL. Captures answered from the stream renew the lease
     (`capture_stream_service.rs:551-553`), so a capture loop keeps it alive.
- **Silent expiry.** If the client stops capturing for longer than
  `idle_timeout_ms`, the Runner expires the lease. The stream closes after
  its 10 s linger. Later captures are `"one_shot"` with no `stream_fallback`,
  because no stream is open. The registry still lists the lease until
  close, which then fails with `not_found`. The server removes the entry
  anyway. The client can see what happened from `source`. Keepalive is
  deferred (section 8).
- **Runner and daemon retention.** An open lease does not count as Runner
  activity. The Runner is idle when it has no Run attachments and no active
  requests. The local daemon exits 5 minutes after the last call. If the
  client sets `idle_timeout_ms` above 5 minutes and then makes no calls, the
  Runner can stop and the lease is lost. A `NOTICE` at the registry will say
  this.
- **Concurrency and ordering.** rmcp serves requests concurrently. The
  registry is behind a mutex. Open checks and inserts under the lock. The RPC
  runs outside the lock, with a reserved slot so two concurrent opens cannot
  both pass. The server does not order tool calls. A client that needs
  "capture after input" waits for the input result before it captures.
  Choosing a frame newer than an input belongs to
  `TODO(capture-stream-input-timing)` in `capture.proto`. This slice does not
  do it.

## 5. Image payload rule

- `display.capture` returns a reference and metadata. It never returns pixels.
- `capture_read_image` is the explicit fetch. Size is bounded (4096 per edge,
  default 2048). The encoding is JPEG or PNG. Admission is shared and bounded.
- No tool accepts pixels from the client. The read tool takes only a
  reference that AUV produced.
- Evidence stays on the AUV side. Runner-side recording persists the capture
  under the call's Run from the same reference (`runner/recording.rs:111-129`).
  The fetch tool never writes the pixels it returns to the trace.

## 6. Run recording and tracing

- `invoke display.capture`: unchanged. It has a frontend root, the
  `auv.frontend.lifecycle` event, a command span and the capture evidence
  artifact receipt. The new result fields are in the direct result, so the
  command span records them. The daemon routes the call to a Run, so the
  Runner also records its `auv.runner.rpc` span.
- `capture_stream_open`, `capture_stream_close`, `capture_read_image`: each
  runs under its implicit Run (or the selected Run). The Runner records
  `auv.runner.rpc` with the request and the first response message. The
  pixel response is recorded by its byte length only
  (`runner/recording.rs:35-42`). The tool result returns `run_id`. In this
  slice the tools write no frontend-side span:
  `// TODO(mcp-capture-tools-frontend-recording): capture stream and capture image tools rely on Runner-side RPC recording under the call's Run; add a frontend span only when an inspector needs MCP-side timing for them.`
- Possible duplicate recording, found while reading, out of scope: on the
  Runner route, `display.capture` records a WebP evidence artifact in both
  the frontend store (`evidence_pixels` + `emit_capture_with_receipt`) and
  the Runner store (`record_stored_capture`, `local_driver.rs:2624`). The
  frontend copy also costs a full RGBA fetch and an inline encode for every
  capture. Owner decision Q4: measure only (section 7); the
  `TODO(invoke-runner-capture-evidence-double-record)` marker sits at the
  Runner `display.capture` arm.

## 7. Tests and live verification

Unit tests, next to the code, through public behavior:

- `crates/auv/src/client/runner_test.rs` (loopback tonic fixtures, as
  `serve_large_capture_fixture` does):
  - `capture_with` sends `max_stream_frame_age`.
  - `CapturedFrame` with `source = STREAM` maps `stream`, `frame_time` and
    no fallback. `ONE_SHOT` with `stream_fallback` maps cause and detail.
    `UNSPECIFIED` is read as one-shot.
  - `capture_streams().open` sends target display, native resolution,
    `max_fps` and `idle_timeout`, and returns the lease, stream and status.
  - `close` sends the lease. A `NOT_FOUND` keeps its `NotFound` client kind.
- `crates/auv-cli-invoke/src/commands/display_test.rs`: the display capture
  result JSON with the stream fields and without them. Out-of-range
  `max-stream-frame-age-ms` is `invalid_input`. On the direct route the
  option is `unsupported`.
- `crates/auv-cli-invoke/src/commands/display_test.rs` also checks that an
  in-process capture reports `source: "one_shot"` with no `capture_id`.
- `crates/auv-cli/src/commands/mcp_test.rs`:
  - The tool list has the three tools. Their schemas reject unknown fields
    and out-of-range values before dispatch.
  - On the direct route (embedded server, `with_local_runner(false)`), each
    tool returns a structured `unsupported` failure and contacts no daemon.
  - `capture_stream_close` with an unknown `lease_id` is `not_found` and
    contacts no daemon.
- `crates/auv-cli/src/commands/mcp_capture_test.rs`: one lease per Device,
  a concurrent second open is refused, a failed open frees the Device slot,
  and `drain` (what session-end release iterates) takes every lease.
  Argument bounds for both request types. The session-end close itself
  (`release_all`) goes through the real Runner route and is not unit-tested.
- `crates/auv-cli/tests/integrated/mcp_recording/cases.rs` (unix, real
  `auv serve` daemon): `capture_stream_open` on a host without a display
  stream backend returns a typed failure, not a protocol error. Whether a
  CI host has display streams decides the expected code. If no host can
  give a stable answer, this case is left out and the reason is recorded.

The integrated daemon case above was not added: on this Mac the Runner
answers `unsupported` (see the live probe below), and on a Linux CI host the
answer depends on PipeWire and portal availability, so no host gives a stable
expected code. The direct-route `unsupported` path is covered by the
`mcp_test.rs` cases instead.

### Live probe (2026-12-25, one Mac, debug build)

Setup: an isolated daemon from the worktree build
(`target/debug/auv serve --no-register --local-socket <tmp>/auv.sock --store-root <tmp>/store`),
`AUV_ENDPOINT` pointing at it, and `auv mcp serve` driven over stdio JSON-RPC
by a throwaway Python client (not committed). One 3008x1692-point display at
scale 2 (6016x3384 pixels). Screen Recording permission was granted.

| Step | Result |
| --- | --- |
| `capture_stream_open` | Structured failure `unsupported`: "display capture stream is not supported by this driver". The macOS driver implements window streams only (`TODO(macos-display-streams)` in `crates/auv-driver-macos/src/driver.rs`). This is a typed tool error, not a protocol error. |
| `invoke display.capture` ×5 with `max-stream-frame-age-ms: 100` | `completed`, `source: "one_shot"`, no `stream`, no `stream_fallback` (no stream was open), a `capture_id` such as `cap-56418-5`, backend `xcap.macos`. |
| `capture_read_image` (1280x800, JPEG) | 1280x720 JPEG, 95,588 bytes, valid JPEG header. Runner `GetCaptureImage` took 2.6 s in the debug build (resize and encode of a 6016x3384 capture). |
| `input.getPointerPosition` | `completed` in 24 ms. |
| Session end | Server exited 0 after stdin closed. No lease was open, so the release path was not exercised live. |

So the stream-backed capture path (`source: "stream"`) and the session-end
release were **not observed live on any platform**. They are covered only by
unit tests with loopback fixtures. The macOS display stream backend is the
missing piece; it is a driver slice, not part of this one (candidate next
slice: implement `open_display_stream` on macOS with ScreenCaptureKit, which
this MCP lease is now the first Runner consumer of). FlashCUA's guests are
Linux and Windows VMs, where display streams exist, so a live check there is
the next evidence step.

Latency (Q4 measurement, debug build, not representative of release):
Runner `CaptureDisplay` took 3.5 to 8.3 s per one-shot capture of the
6016x3384 display. The whole MCP `invoke` call took 0.34 to 0.53 s longer.
That difference is the frontend cost per call: implicit Run create and stop,
the full RGBA evidence fetch, the inline WebP encode, and the trace flush.
The Runner's `GetCaptureImage` span for the evidence fetch ended within 3 to
11 ms, which does not include the body transfer, so the split between the
transfer and the encode was not measured.
A release-build measurement on a host with display streams remains open.

## 8. Non-goals and deferrals, with markers

| Deferred | Marker at the code site |
| --- | --- |
| Window streams through MCP | `// TODO(mcp-capture-stream-window-targets): leases cover the primary display only; add window targets when an MCP client needs a window stream and window.capture takes max-stream-frame-age-ms.` |
| Display selector and resolution for leases | `// TODO(mcp-capture-stream-display-selection): display.capture takes no selector or resolution, so a lease opens the primary display at native resolution to match it; widen both together.` |
| Frame age for `window.capture` | `// TODO(invoke-window-capture-stream-age): window.capture keeps the Runner default frame age; add max-stream-frame-age-ms with window stream leases.` |
| Stream recording, SubscribeFrames, SubscribeVideo through MCP | `// TODO(mcp-capture-stream-recording): StartStreamRecording, SubscribeFrames and SubscribeVideo stay off MCP; a tool call cannot carry a stream, and recording needs its own lease and budget decision (TODO(stream-recording-budget)).` |
| Lease keepalive | `// TODO(mcp-capture-stream-lease-keepalive): the lease is renewed only by stream captures; add a server-side renewal only if clients pause longer than idle_timeout_ms and need the stream to survive.` |
| Several leases per server | `// TODO(mcp-capture-stream-lease-count): one lease per Device while the only target is the primary display; raise with window targets.` |
| Region crop in `capture_read_image` | `// TODO(mcp-capture-image-region): GetCaptureImage supports region and screen_region; expose them when a client needs crops.` |
| WebP output | `// TODO(mcp-capture-image-webp): JPEG and PNG only; add WebP if MCP clients accept image/webp.` |
| Invoke or CLI commands for leases | `// TODO(invoke-capture-stream-commands): a CLI process cannot release a lease when it exits; leases stay MCP and library surfaces until the owner decides on a CLI lease lifecycle.` |
| Capture tools from the frontend trace | See section 6. |
| Switching FlashCUA to `auv mcp serve`, closing #569 | Follow-up slice in `evals/flashcua`, after this one lands. |
| Input timing (a frame newer than an input) | Already `TODO(capture-stream-input-timing)` in `capture.proto`. |

## 9. Owner decisions (2026-12-25)

- **Q1, tool names: decided.** snake_case: `capture_stream_open`,
  `capture_stream_close`, `capture_read_image`, like `artifact_read_image`.
- **Q2, Run affinity: decided.** One implicit Run per call, like `invoke`. A
  `NOTICE(mcp-capture-runner-affinity)` at the code site says that a
  `capture_id` or lease from one call works in the next only because the
  daemon reuses one local Runner; a daemon that routes Run-less or new-Run
  calls to different Runner instances would require a session-owned Run.
- **Q3, result fields: decided.** On the shared `CaptureResult`, so
  `window.capture` and `display.captureRegion` report `capture_id`,
  `thumbhash` and `source` too.
- **Q4, evidence cost: decided.** Measure only. A
  `TODO(invoke-runner-capture-evidence-double-record)` at the Runner
  `display.capture` arm names the double recording and the full RGBA fetch.
- **Q5, direct route: decided.** `unsupported` when
  `max-stream-frame-age-ms` is set without the Runner route.
- **Q6, nanosecond fields: decided, changed from the proposal.** JSON
  strings, following the proto JSON mapping of 64-bit integers, so
  JavaScript clients never lose precision. `source_sequence` is a string for
  the same reason.
- **Q7, Rust client API: decided.** `DisplaysClient::capture_with(selector, DisplayCaptureOptions)`;
  internal callers updated. The PR discloses the break.

## Files changed in the implementation

- `crates/auv/src/client/runner.rs`: `DisplayCaptureOptions`,
  `capture_with`, `RunnerClient::capture_streams()`.
- `crates/auv/src/client/runner/capture.rs`: capture provenance on
  `RunnerCapture` (`source`, `frame_time`, `stream`, `stream_fallback`) and
  its projection.
- `crates/auv/src/client/runner/capture_stream.rs` (new):
  `CaptureStreamsClient::open` / `close`, the lease, stream and status types.
- `crates/auv/src/client/runner_test.rs`
- `crates/auv-cli-invoke/Cargo.toml` (`base64`), `Cargo.lock`
- `crates/auv-cli-invoke/src/commands/mod.rs`: `CaptureResult` fields and a
  `Source` report line.
- `crates/auv-cli-invoke/src/commands/display.rs`, `display_test.rs`
- `crates/auv-cli-invoke/src/runner.rs`: the Runner `display.capture` arm.
- `crates/auv-cli/src/commands/mcp.rs`, `mcp_test.rs`, `mcp_image.rs`
  (shares its output byte cap).
- `crates/auv-cli/src/commands/mcp_capture.rs`, `mcp_capture_test.rs` (new,
  siblings of `mcp_image.rs`): the route helper, the lease registry and the
  capture image read.
- `docs/TERMS_AND_CONCEPTS.md`: Capture Stream, MCP-owned leases released at
  session end.
- `docs/SUPPORT_MATRIX.md`: the MCP row, at the evidence level reached.
- `docs/ai/references/invoke-cli/INDEX.md` and this note, which becomes the
  implementation reference.
