# FlashCUA paired probe

A latency probe that drives one desktop with a FlashCUA model worker through
the AUV SDK. It is an eval harness, not an AUV feature: the package is private
and never published. A run of this probe is a live measurement, not a support
claim. Numbers measured with an earlier version of this probe, and their
limits, are in
[`docs/ai/references/driver/2026-12-24-flashcua-paired-probe-evidence.md`](../../docs/ai/references/driver/2026-12-24-flashcua-paired-probe-evidence.md).

Each step of an episode:

1. Captures the primary display (`displays.capture`) and fetches its JPEG by
   capture reference (`captures.image`). With `--display-stream` the probe
   holds a display capture stream lease, so captures answer from the stream's
   newest frame.
2. Writes the JPEG to `frames/` and, in parallel, posts the same bytes to the
   FlashCUA worker.
3. After both finished, validates the whole reply, then delivers it as typed
   input (`click`, `moveMouse`, `pressKeys`, `typeText`) on the same
   connection. Each call returns an `InputActionResult`; a missing or
   unsuccessful one stops the episode. It is never retried.

Frames, input and the stream lease share one persistent SDK connection per
episode. The probe uses no MCP and no AUV invoke commands, so it records no
AUV Runs.

`pnpm mcp` serves the same captures and input to an MCP client instead; see
[MCP tools](#mcp-tools).

## FlashCUA

FlashCUA has no license file, so AUV does not vendor its code. The probe talks
to it only over the loopback HTTP adapter `live/osworld/serve.mjs`
(`POST /step`, content type `application/x-flashcua-jpeg`: one JSON line, LF,
then the raw JPEG).

The protocol and the action format match this commit:

| Repository | Branch | Commit |
| --- | --- | --- |
| `nekomeowww/FlashCUA` (fork of `Pranjal2041/FlashCUA`) | `local/auv-owl` | `aec5de7e30dcc8aaf581fd683a85acc2c54d12b4` |

Set up the worker as `live/osworld/README.md` at that commit describes
(GUI-Owl-1.5-2B, BF16, CUDA), on a GPU host. Forward its port to this host,
for example `ssh -L 18234:127.0.0.1:18234 <gpu host>`. A worker serves one
desktop at a time.

## Run

From the repository root: `pnpm install` and `pnpm generate:proto`. Then in
`evals/flashcua`:

```sh
# A paired guest from an AUV profiles file, reached through a loopback forward.
pnpm probe --profiles "$PROFILES" --profile guest --output "$NEW_DIR" "Open the file manager"

# The local daemon's own desktop.
pnpm probe --output "$NEW_DIR" "Open the file manager"
```

A paired guest's daemon should disable Nagle on its remote listener
(`perf(auv-api-server): disable Nagle on accepted TCP connections`, not yet on
`main`). Without it, a small gRPC reply can wait for a delayed ACK: a JPEG
fetch measured 44 ms instead of 1.5 ms.

`pnpm probe` with no arguments prints every option. Both the worker and a
paired endpoint must be http loopback URLs: the probe sends desktop frames and
injects input. Use a disposable desktop.

The episode stops on DONE or FAIL, a rejected reply, three identical replies
on an unchanged frame, `--max-steps` (50) or `--timeout-ms` (five minutes).
Read `result.json`, or `partial.json` after a failure, next to `frames/`. A
model DONE does not verify the task.

Per-step `timing` is in milliseconds. The loop cost is
`display_ms + fetch_ms + request_ms + save_wait_ms + execute_ms`. `save_ms`
overlaps `request_ms`, so do not add it again. Worker fields such as
`infer_ms` are part of `request_ms`.

`--max-size` defaults to 1280x800 because the worker shrinks every frame to
fit that size before inference. Pointer actions are mapped onto the capture's
logical screen bounds, so the JPEG size does not change where input lands.

## Capture streams

`--display-stream` needs a Runner with a display stream backend. Opening the
lease fails with UNIMPLEMENTED otherwise; the probe then stops before the
first step. Each frame records `source` (`stream` or `one-shot`), the
`streamId`, `sourceSequence` and `arrivalTimeNs` of stream frames, and
`streamFallback` (cause and detail) for a capture that fell back to a one-shot
screenshot. `--max-stream-frame-age` bounds how old a stream frame may be.

A fresh frame timestamp is not proof that the frame shows the effect of the
previous input. Verify task effects separately.

## MCP tools

`pnpm mcp` is an MCP server over stdio (newline-delimited JSON-RPC 2.0) for
one desktop, for MCP clients such as FlashCUA's own `live/` benchmarks that
drive a desktop through tool calls. It takes the probe's `--profiles`,
`--profile`, `--display-stream` and `--max-stream-frame-age` flags, plus
`--call-timeout-ms` (default 30000); `pnpm mcp --help` prints them on stderr.
Every tool goes through the same SDK calls as the probe, on one persistent
connection; like the probe, it records no AUV Runs.

| Tool | Arguments | Result |
| --- | --- | --- |
| `capture_display` | none | `captureId`, logical screen `bounds`, `pixelSize`, `scaleFactor`, base64 `thumbhash`, `backend`, `source` and the stream fields of the probe's frame evidence. No pixels |
| `get_capture_image` | `captureId`, `maxWidth` (default 1280), `maxHeight` (default 800), each at most 1920; `format` `jpeg` (default) or `png` | One MCP image block, plus `width`, `height`, `bytes`, `mimeType` |
| `click` | `x`, `y` (logical screen space, as `bounds`), `count` 1 or 2 | The delivery receipt |
| `move_mouse` | `x`, `y` | The delivery receipt |
| `press_keys` | `keys`: 1 to 8 AUV key names, one combination | The delivery receipt |
| `type_text` | `text` | The delivery receipt |

A delivery receipt is the `InputActionResult` as JSON: `delivered`,
`selectedPath`, `attempts`, `verified`, and `error` and `progress` when the
delivery failed or is uncertain. A failed delivery is a tool error. Do not
retry it blindly: the input may already have reached the desktop. A
delivered action does not verify the task.

Pixels leave the Runner only through `get_capture_image`, and only fitted
inside the requested size. Tool calls run one at a time in arrival order, so
input is never reordered; `notifications/cancelled` drops a queued call.

<!-- TODO(capture-stream-input-timing): "the frame after this input" has no
Runner fence yet, so the probe cannot ask for it. -->
<!-- TODO(input-move-to): a `move` action is an empty-curve `moveMouse` until
the SDK has a direct pointer move. -->
