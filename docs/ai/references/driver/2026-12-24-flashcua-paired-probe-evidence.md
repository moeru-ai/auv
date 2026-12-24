# FlashCUA paired probe evidence

This note records latency measured while AUV drove a desktop for a FlashCUA
model worker, 2026-12-22 to 2026-12-24. It backs the probe in
[`evals/flashcua`](../../../../evals/flashcua/README.md).

## Evidence level

Read every number below with these limits:

- **Live probe, not a support claim.** No row claims that AUV supports a
  platform, an application or an OSWorld score.
- **Pre-split code.** The runs used the development branch
  `dev/neko/video-stream-faster` (commits up to `a48d74e5` for the final
  OSWorld run) and, for the "before" rows, `main` at `5360d9dc`. Neither is
  the split PR stack. Nothing was re-run on the split stack.
- **Unshipped X11 patch.** OSWorld guests run X11. `main` has no X11 driver,
  so the OSWorld runs used an optional X11 port carried as a patch on the
  development branch (`x11.patch`, commits `f7f430a6` and `74444970`). That
  patch is not part of any PR. The Wayland click grid did not use it.
- **Older probe.** The runs used the original probe in
  `evals/desktop-cua/flashcua` on the development branch. The probe in
  `evals/flashcua` differs: a double click is one click with count 2,
  pointer actions map onto the capture's screen bounds, JPEGs are fetched
  at 1280x800 by default, and the MCP input path is gone. Its timings were
  not measured on a GPU worker.
- **Small samples.** OSWorld has one scored episode per task per
  configuration. The changes between "before" and "after" were applied
  together, so no single change can be isolated from these runs.
- The numbers come from agent reports and the committed TSV files of
  `07e19264` on the development branch. The raw run bundles stay on the
  owner's machine and are not committed.

Common setup unless a row says otherwise:

| Part | Value |
| --- | --- |
| Model | GUI-Owl-1.5-2B-Instruct, BF16 |
| FlashCUA | fork `nekomeowww/FlashCUA`, branch `local/auv-owl`, `aec5de7e30dcc8aaf581fd683a85acc2c54d12b4` |
| GPU hosts | liet-gpu-1 (RTX 3090) for OSWorld; neko-gpu-1 (RTX 4080 SUPER) for some click grids |
| Worker transport | loopback HTTP adapter `live/osworld/serve.mjs`, port-forwarded |
| AUV transport | a paired gRPC connection over a loopback forward (SDK input in the "after" rows; MCP input before) |

## OSWorld, four tasks on X11

Four tasks from the OSWorld-50 speedrun set. The external Vieval 0.11.1
harness provisioned and scored each 1920x1080 guest, allowed ten steps and
waited 20 s before scoring. "Before" is `main` `5360d9dc` with an X11 port,
SDK JPEG capture and MCP input. "After" is `a48d74e5` with the X11 patch,
TurboJPEG, SDK input and binary JPEG frames, with on-demand X11 capture (no
capture stream).

| Task | Before score | After score | Before agent s | After agent s | Before steps | After steps |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Chrome | 1 | 1 | 2.305 | 1.795 | 2 | 2 |
| GIMP | 0 | 1 | 17.628 | 8.620 | 10 | 8 |
| Impress | 0 | 0 | 17.241 | 10.759 | 10 | 10 |
| Writer | 0 | 0 | 14.623 | 3.367 | 8 | 3 |

Result: 2/4 after, 1/4 before. Writer stopped early on an unsupported model
action, so its short time is not a speed-up.

Per-step medians (30 steps before, 23 after; input excludes waits, final
decisions and rejected replies):

| Stage | Before | After |
| --- | ---: | ---: |
| Capture (display capture plus JPEG fetch) | 331 ms | 164 ms |
| Model inference | 609 ms | 615 ms |
| Input execution | 604 ms | 36 ms |

AUV's share of a step fell from about 935 ms to about 200 ms. Inference is
now the largest stage.

Earlier runs of the same four tasks, for context. The reports do not say
whether the second row is the run behind the "before" column above.

| Run | Score | Step | Split |
| --- | ---: | ---: | --- |
| First run, MCP from a Mac host | 1/4 | 2,864 ms | AUV capture 1,550 ms, model 808 ms, action 356 ms |
| `main` `5360d9dc` through the SDK | 1/4 | 1,764 ms | MCP capture 1,032 ms vs SDK JPEG 77 ms; MCP key 177 ms vs SDK key 11 ms; total 103.5 s to 51.8 s |

## Click grid on Wayland

A FlashCUA click-target grid on a headless Wayland guest, 35 steps per mode,
with Wayland virtual input.

| Mode | Step | Hits |
| --- | ---: | ---: |
| General action policy | 776 ms | 2/35 |
| Click-only policy, 768x448 frames | 284 ms | 30/35 |
| Click-only, plus a 25 ms wait before capture | 309 ms | 35/35 (3.21 clicks/s) |

Split of the 309 ms mode: AUV capture 11.8 ms, worker transport 11.5 ms,
model 189.6 ms, Wayland input 57.6 ms. The input time is dominated by the
fixed click waits of the Linux backends (20 ms pointer settle and 34 ms
button hold). All five misses of the 284 ms mode were stale frames; with the
25 ms wait, all 35 clicks hit. AUV has no "first frame after this input" fence yet
(`TODO(capture-stream-input-timing)`).

## Transport

Measured P50 on the development branch, A/B in both orders. 216 xev press and
release events were checked so the input stayed correct.

| Call | Nagle on | `TCP_NODELAY` |
| --- | ---: | ---: |
| `GetCaptureImage` JPEG fetch | 44.35 ms | 1.54 ms |
| MCP key press | 117.07 ms | 3.19 ms |
| SDK key press | 2.53 ms | 1.85 ms |

The fix is `perf(auv-api-server): disable Nagle on accepted TCP connections`.
A paired probe without it pays a delayed ACK on small gRPC replies.

Sending the frame to the worker as one JSON line plus the raw JPEG, instead
of JSON with base64, cut the probe-to-worker hand-off from 0.84 ms to
0.38 ms.

## Other single-step measurements

| Experiment | Result |
| --- | --- |
| GUI-Owl click grid, RTX 4080 SUPER, 768x432 | 184 ms per click, 30/30 (AUV capture 35 ms, model 115 ms, RIL and click 25.6 ms) |
| FlashCUA fork, RTX 3090, 768x448, 100 targets | end to end P50 272 ms to 203 ms (capture 73.8 to 37.8 ms, click 27.4 to 0.89 ms), 4.94 FPS |
| Same-Pod capture stream click, RTX 3090, 640 px wide | 224 ms, 19/20 (frame wait 15, resize 17, model 152, input 35 ms) |
| Wayland desktop frame read, three runner-wayland workspaces | 109.6 ms to 19.4 ms with the capture stream work and fixes |

For comparison, the FlashCUA authors report about 100 ms per turn with a
Qwen4-35B-A3B model on a B300.

## Split-stack check

On 2026-12-24 the split probe ran once against a local debug `auv` daemon on
macOS with a stub worker that answered `wait`, `wait`, `done`. It completed
three steps and wrote three 1280x720 JPEG frames. This checks the wiring
only; a debug build on a busy host gives no meaningful timing. With
`--display-stream` it stopped before the first step with UNIMPLEMENTED,
because macOS has no display capture stream backend.

## Open items

- Re-run the four OSWorld tasks and the click grid with the split probe on a
  stack that includes TCP_NODELAY, before quoting these numbers for it.
- X11 support for OSWorld guests needs its own owner-approved decision.
- A freshness fence ("a frame newer than this input") would replace the
  fixed wait in the click grid.
