> NOTICE (2026-12-17): This is the historical umbrella design from verified
> integration `6dae330c`. The contract/core split implements only the boundary
> in [capture-stream-core.md](capture-stream-core.md); later platform and
> consumer sections are design context, not current capability claims.
> Historical links describe source-branch evidence. The current RPC IDs are
> `captureStream.{open,close,subscribeFrames}` under #463.

# Video-stream-first capture design

Date: 2026-10-22. Classification: design (draft for owner review).

Status: **draft. The three decision gates (§5, §6, §9) were resolved by the owner on 2026-10-22: the recommendations were accepted (option (b), native encoders, macOS first).**
Every name introduced here is provisional and is listed in
[`docs/TERMS_AND_CONCEPTS.md`](../../../TERMS_AND_CONCEPTS.md) under
"Capture Stream". Nothing in this note is implemented or supported yet.

Inputs. Every number below comes from one of these notes. A number without a
source is marked *not measured*.

| Short name | Note | Where it lives |
| --- | --- | --- |
| Survey | [`2026-10-22-video-stream-first-capture-survey.md`](2026-10-22-video-stream-first-capture-survey.md) | this branch |
| Recognition bench | [`2026-10-22-frame-recognition-latency-benchmark.md`](2026-10-22-frame-recognition-latency-benchmark.md) | this branch |
| macOS probe | `2026-10-22-macos-scstream-videotoolbox-probe.md` (Apple M5 Max, macOS 26.3) | local branch `agent/macos-scstream-probe` |
| Windows probe | `crates/auv-bench-windows-capture` + LobeHub reports T-168 (WinDisc 1024x768) and T-172 (real 4K 59.94 Hz monitor, RTX 2060) | local branch `agent/windows-capture-probe` |
| Linux probe | `2026-10-22-linux-capture-stream-probe.md` (GNOME 48 host + wlroots headless Pod, RTX 4080 SUPER) | local branch `agent/linux-capture-stream-probe` |

## 中文摘要

- **流由 Runner 持有，按采集目标去重。** 每个窗口或显示器在拥有它的 Runner 里至多有一条
  常驻 **采集流**（capture stream）。消费者通过 **流租约**（stream lease）挂上去，租约归 Run，
  流不归 Run。最后一个租约释放后流再保温一小段时间（linger）然后关闭，回收 GPU/OS 资源。
- **每帧带两个单调时钟时间戳**：系统给的 `source_time` 和 Runner 收到帧的 `arrival_time`，
  都换算成本机单调时钟的纳秒（macOS `mach_absolute_time`、Windows QPC、Linux `CLOCK_MONOTONIC`）。
  三个平台的实测都证明系统时间戳与单调时钟同域，但语义不同（目标 vblank、合成时刻、呈现时刻），
  所以延迟预算一律用 `arrival_time`。trace 仍是挂钟，靠周期性的 **时钟锚点** 事件把单调时间映射过去；
  输入 RPC 新增发送时刻的单调时间戳。
- **四类消费者共用一条流**：
  - 在流上取 capture，返回 `CaptureRef`（默认路径，macOS 实测 0.001 ms 拿到引用，对比现在单次截图 293 ms）；
  - Runner 内按引用识别（CoreML 640、2 个检测器每帧 12.9 ms，对比现有“截图→取回→另一个 Runner”513 ms）；
  - 观察→决策→输入闭环（“输入之后的下一帧”原语）；
  - 编码：查看端直播 + 长时间录制（fMP4 分段，每段关闭后作为 trace artifact 发出，崩溃后能恢复正在写的段，靠单调时间与 span 关联）。
- **proto 草案**：`CaptureStreamService`，含 `SubscribeFrames`、`SubscribeRecognition`、`SubscribeVideo`
  三个服务端流式 RPC，以及 `StartRecording` / `StopRecording`。只用“单请求 → 流”形状，JS SDK 现有的
  `serverStream`（浏览器走 WebSocket、Node 走 grpc-js）和 Python 的 grpcio 生成代码都能直接迭代。
- **三个决策 gate（2026-10-22 用户已按推荐确认，决策 `98d81a6f`）**：
  1. 跨 Runner 取帧：推荐 (b)，推理放进持有流的 Runner 进程（§5）。
  2. 编码：推荐平台原生编码器为主，openh264 只作运行时下载的软件兜底，不链接 FFmpeg（§6）。
  3. 首发平台：推荐 macOS → Windows → Linux（§9）。
- **退回单次截图的条件**：目标上没有任何正在运行的流（没开录制、没人订阅或查看、也没在保温），
  或者接入应用的策略要求（例如不允许常驻采集），或者流不可用（§7）。
- **查看端**：`SubscribeVideo` 推送 H.264 Annex B 视频块，浏览器用 WebCodecs `VideoDecoder` 解码画到 canvas。
  不做完整远程桌面：不转发原始键鼠、剪贴板和音频，交互仍走 auv 的类型化命令（§8）。

## 1. Stream lifecycle

### 1.1 Who owns a stream

A **capture stream** is a Runner resource. The Runner that serves capture for
the target owns it. Today that is the local Driver Runner (`auv.core.local`,
lifecycle `unless-idle`, 5 min idle timeout; TERMS "Runner"). The stream lives
in a per-Runner **stream registry**, next to the capture store
(`crates/auv-cli/src/runner/capture_store.rs`) and the recent frame buffers
(`crates/auv-cli/src/runner/recent_frames.rs`).

The registry key is the **normalized capture target** plus the **stream
profile**:

- Target: a resolved `WindowRef` or a display selector. Region targets do not
  get their own stream. They read a crop of the display stream. A
  `RegionCaptureTarget` therefore shares the display's stream.
- Profile: the pixel format and size the OS stream delivers. Examples are
  native BGRA, or a GPU-scaled 1920x1080 NV12. Each platform keeps one profile
  per target where it can and scales per consumer on the GPU. A second OS
  stream is opened only when the platform cannot scale cheaply per consumer.

Measured basis for "one OS stream per target":

- macOS: each window `SCStream` costs +27–32 points of WindowServer CPU and
  ~4 % `replayd`. A display stream runs WindowServer at ~95 %. A second stream
  on the same target doubles a cost that sits in WindowServer, not in AUV.
  `SCStreamConfiguration` scaling is free at 1080p and below (same interval,
  latency and CPU within noise). The profile is therefore set to the largest
  size any consumer needs. `updateConfiguration` changes it in place without a
  restart (macOS probe §1, §7).
- Windows: one WGC session per target. GPU scaling with the D3D11 video
  processor takes 1.1–2.9 ms (WGC, T-172 §3.2), so per-consumer scaling stays
  in the Runner.
- Linux: one portal ScreenCast session per monitor. A second portal session
  needs a second authorization. The single PipeWire node is shared.

### 1.2 Relation to a Run

Streams are Runner resources. **Stream leases** are Run resources.

| Object | Scope | Created by | Ended by |
| --- | --- | --- | --- |
| Capture stream | Runner | The first lease on a target, or a capture promotion (§7) | Last lease released + linger expired, Runner shutdown, or target lost |
| Stream lease | Run (when the Runner knows Run identity), else the RPC or explicit lease id | `OpenCaptureStream`, `SubscribeFrames`/`SubscribeRecognition`/`SubscribeVideo` (implicit lease for the RPC lifetime), `StartRecording` | `CloseCaptureStream`, the end of the streaming RPC, `StopRecording`, Run stop, lease idle timeout |
| Stream frame | Stream | The OS callback | Overwritten in the slot, or evicted from the pin pool (§3.1) |
| `CaptureRef` taken from a stream | Capture store (Runner) | Capture on stream | Capture store eviction, same as today |

Two Runs that observe the same window share one stream. Each holds its own
lease. One Run ending does not stop the other Run's view.

Dependency: Run-scoped leases need the Runner to see Run identity. Today the
daemon strips `auv-run-id` before it forwards to the Runner
(`TODO(capture-store-run-release)` at `capture_store.rs:54`). Until that
lands, leases fall back to two signals. The first is the lifetime of the
streaming RPC that created them. The second is an explicit lease id with an
idle timeout (default 60 s without a renew or a read). The same missing Run
identity blocks Run release of captures. Both should land in one change.

### 1.3 Sharing between consumers

Every consumer attaches to the stream through one of two **delivery queues**:

1. **Latest-value slot.** This is for capture-on-stream, recognition and the
   control loop. The slot holds only the newest frame. A slow consumer skips
   frames and never stalls the stream or other consumers. This is Sunshine's
   single overwriting slot and BetterGI's on-demand readback (Survey §3, Part
   4 item 3).
2. **Ordered queue.** This is for the encoder. It is bounded (default 4
   frames). On overflow it drops frames, records a **gap** (first and last
   dropped sequence) and asks the encoder for an IDR at the next frame. The
   recording and the viewer then show a clean cut, not a smeared frame. One
   encoder serves every viewer and the recorder of the same encode profile
   (§3.4).

RustDesk's lockstep wait, where a slow viewer stalls capture, and its
restart-the-encoder-for-each-new-subscriber behaviour are the anti-patterns
(Survey §3.4). Here a late viewer gets the cached GOP since the last IDR, or
forces an IDR (§3.4).

Frames stay in the platform's GPU or shared-memory surface: `IOSurface`
(macOS), `ID3D11Texture2D` (Windows), DMA-BUF or SHM (Linux). A consumer reads
back to CPU only when it needs CPU bytes. This applies AUV's existing
`FrameStream` choice to every platform (Survey Part 4 item 4). Where the OS
pool is small, the Runner copies the frame into its own GPU pool first: WGC
reuses frame-pool textures (T-168 §4.4), and SCK `queueDepth` is 5 with only
2–3 distinct IOSurfaces in use (macOS probe §6).

### 1.4 When a stream closes and how it is reclaimed

A stream moves through `opening → live → (idle | suspended | lost) → closed`:

| State | Entered when | Measured basis |
| --- | --- | --- |
| `opening` | First lease. The OS stream is starting. Captures wait up to `first_frame_wait` (default 1500 ms, the current `BackgroundSession` value). | Linux portal open 386 ms (Linux probe d1). macOS first-frame latency was not measured separately. |
| `live` | Frames arrive. | – |
| `idle` | No new content. The stream is alive. | WGC sends no frames for static content (T-168). macOS window streams keep sending identical frames (171 frames, 1 distinct content), so the Runner deduplicates by content hash or source time. |
| `suspended` | The target is minimized, hidden or off the active display path. | macOS: one `suspended` status frame, then silence, and `deminiaturize` resumes. WGC: one frame at minimize, then none, and restore resumes without reopening (T-168 §4.3). |
| `lost` | The target closed, display unplugged, permission revoked. | macOS does not report window close from the stream. ~13 blank frames then `idle`, so loss comes from window events or `SCShareableContent` (macOS probe §7). WGC `Closed` fires. |
| `closed` | Last lease released and linger expired, Runner shutdown, or `lost`. | – |

Reclamation:

- **Linger.** After the last lease goes, the stream stays `live` for a linger
  period (default 10 s, a *provisional value*), then closes. Back-to-back
  commands on the same window then reuse one stream. While lingering, the
  stream delivers into the latest-value slot only. No encoder runs.
- **Resource caps** per Runner, enforced at open with `RESOURCE_EXHAUSTED`:
  maximum live streams (default 8, the same as recent frame buffers), and a
  pin pool byte budget (§3.1).
- **Runner shutdown** closes every stream, finalizes open recording segments
  (§3.4) and releases leases.
- **Display power.** On Windows the monitor's power state is part of stream
  state. With the display off, DXGI delivers 0 frames and WGC falls back to
  the DWM composition timer, with DWM at ~99 % of a core (T-172 §6). The
  stream reports `display_off` and does not count it as `idle`.

## 2. Frame timestamps and clocks

### 2.1 What every frame carries

```text
FrameTime
  source_time_ns    OS-provided frame time, converted to host monotonic ns
  source_kind       PRESENT_TARGET | COMPOSITE | CAPTURE | UNKNOWN
  arrival_time_ns   host monotonic ns at the top of the Runner's frame callback
  clock             HOST_MONOTONIC (one per Device)
  source_sequence   stream-local, strictly increasing after deduplication
  repeated          true when the OS re-sent a source_time already seen
```

### 2.2 Per-platform mapping (measured)

| Platform | Host monotonic clock | Source time | Same domain? | Meaning, measured |
| --- | --- | --- | --- | --- |
| macOS | `mach_absolute_time` × timebase (125/3 on M5 Max) | `CMSampleBuffer` PTS = `SCStreamFrameInfo.displayTime` | **Yes.** PTS equals displayTime in all 4,646 frames. | Window streams: PTS 0.6–6.8 ms in the past at the callback (p50 0.9). Display streams: PTS up to 15.6 ms **in the future**, on a 33.33 ms grid. |
| Windows | QPC (10 MHz on the test machine) | WGC `SystemRelativeTime`. DXGI `LastPresentTime` (raw QPC). | **Yes.** SRT equals the DWM `qpcVBlank`/`qpcCompose` in 100 ns, difference 0.000 ms (T-168 §4.6). `InterruptTime` is offset by −20.015 ms, so it is the wrong clock. | WGC SRT is the target vblank. The frame arrives 2.4–13.3 ms **before** SRT (T-172). DXGI `LastPresentTime` is 0.06–0.22 ms before arrival. WGC can deliver one SRT twice (42–44 times per 20 s with the display off, T-172 §6). |
| Linux GNOME 48 | `CLOCK_MONOTONIC` | `spa_meta_header.pts` | **Yes** | SHM: pts 7.9 ms before receipt. DMA-BUF: pts 3.5–4.1 ms **after** receipt (Linux probe §2 item 4). |
| Linux wlroots 0.18 | `CLOCK_MONOTONIC` | screencopy `ready`, portal `pts` | **Yes** | `ready` 0.5 ms before receipt (DMA-BUF), portal pts 0.23 ms before receipt. |

Rules that follow:

1. **Latency budgets and ordering use `arrival_time_ns`.** The source time
   can sit in the future (macOS display, Windows WGC, GNOME DMA-BUF), so
   "captured at" must not be read from it.
2. **Deduplication and video PTS use `source_time_ns`.** The Runner drops a
   frame whose source time it already delivered, and sets `repeated` when a
   platform re-sends unchanged content with a new time. That case is detected
   by content hash on macOS window streams. AUV's Windows
   `FrameUpdate::Unchanged` already has this idea (Survey Part 4 item 2).
3. `source_kind` tells consumers which meaning applies. Unknown or unvetted
   compositors get `UNKNOWN`. Sunshine trusts PipeWire pts only on an
   allow-list (Survey §3.3).

### 2.3 Alignment with trace spans

`auv-tracing` uses the wall clock only (`dispatch.rs:294-297`; `Timestamp` is
"a validated wall-clock timestamp"). A trace cannot be switched to monotonic
time without breaking every store and the ATIF projection. The design keeps
wall-clock records and adds a mapping:

- **Clock anchor event** (`auv.runner.clock_anchor`, provisional). The Runner
  reads `(monotonic_ns, wall)` back to back three times and keeps the pair
  with the smallest gap. The gap is recorded as `uncertainty_ns`. It emits
  the event at Runner start, every 60 s, at every recording segment start
  and when a stream opens. A consumer maps a monotonic time to wall time with
  the nearest anchor. Wall clock jumps (NTP) show up as a change in
  `wall − monotonic` between anchors and are reported, not hidden.
- **Monotonic span attributes.** Runner RPC recording (`auv.runner.rpc`
  spans) adds `mono_start_ns` and `mono_end_ns`. Stream-derived records add
  `frame.source_time_ns`, `frame.arrival_time_ns` and `stream.id`. Capture
  evidence artifacts already carry `capture.ref_id`. They gain the frame
  times, and `occurred_at` becomes the anchor-mapped arrival time instead of
  `Timestamp::now()` after the RPC (`recording.rs:107`).
- Monotonic clocks are per Device. Times from two Devices are compared only
  through their wall anchors, with both uncertainties added.

### 2.4 Alignment with input events

Today input results carry no timestamp (`InputActionResult`, `input.proto:401-407`).
Only streaming progress messages carry relative durations. The
`agent/configurable-input-timing` branch (goal_8FDMn9pjmEDS) makes the fixed
waits configurable (`InputPacing`), but it does not record dispatch times.

Design:

- Every input RPC result gains an optional `InputTiming { dispatch_mono_ns,
  return_mono_ns }`. `dispatch_mono_ns` is read right before the OS call that
  injects the first event (`SendInput`, `CGEventPost` or the PID-targeted
  post, the uinput write, the EIS frame). It is on the same host clock as
  frames.
- The same values go into the input span as attributes.
- "Input → first changed frame" is then
  `min(arrival_time_ns of frames with arrival_time_ns > dispatch_mono_ns and changed content) − dispatch_mono_ns`.
  This is the measure the control loop and the input-latency goal both need.
  It is an upper bound on input-to-pixel latency. Photon latency needs a
  camera and stays out of scope.

## 3. One stream, many consumers

### 3.1 Capture on the stream returns a `CaptureRef` (default path)

`CaptureWindow`, `CaptureDisplay` and `CaptureRegion` keep their request and
response shapes. Their source changes:

1. If the target has a live stream and its newest frame is fresh enough, the
   Runner takes that frame. Freshness is `max_age_ms` (default: two frame
   intervals of the stream, at most 100 ms). With `newer_than_mono_ns`, the
   caller can also ask for a frame newer than a given time, for example an
   input's `dispatch_mono_ns` (§3.3).
2. Otherwise the capture source policy decides (§7): open or promote a
   stream, or do a one-shot capture.

The frame goes into the capture store as a **pinned stream frame**. The store
entry holds a reference to the Runner-owned GPU or shared-memory copy, not
CPU pixels. It is materialized to CPU RGBA on first pixel use
(`GetCaptureImage`, OCR, evidence encode), when the pin pool is over its byte
budget, or after 2 s, whichever comes first. After that it is an ordinary
capture-store entry with the existing LRU, dedupe and QOI packing. The
response is the existing `CapturedFrame` (ref, bounds, origin, scale,
`pixel_size`, ThumbHash), plus new fields: `frame_time`, `stream_id`,
`source = STREAM | ONE_SHOT`, and `fallback_reason` when it was a one-shot.

Why lazy materialization:

| Platform | Reference from the stream | CPU bytes on demand | One-shot today |
| --- | --- | --- | --- |
| macOS 1080p window | 0.001 ms | 0.23 ms memcpy (12 ms through today's `CIContext`/`CGImage` path) | 293 ms p50 (`SCShareableContent` 249 ms + capture). Even with the filter cached, 68 ms. (macOS probe §3) |
| Windows 4K monitor | texture copy only | 18.4 ms (monitor) / 31.8 ms (window) full readback. 6.3–10.4 ms after GPU scale to 1080p. (T-172 §3.3) | – (PrintWindow/xcap; not re-measured here) |
| Linux GNOME 2560x1440 | DMA-BUF import 0.08–0.10 ms | SHM memcpy 2.1 ms, RGBA convert 5.9 ms | `display().capture()` 116 ms per call at the 10 fps cap, 7.1 ms CPU per call (Linux probe d1) |

Every 4K readback that nobody uses is 18–32 ms of waste, so CPU bytes are
produced only when needed. The ThumbHash needs CPU pixels. It is computed
from a GPU-downscaled copy (≤ 100x100), not from the full frame.

The recent frame buffer moves onto streams. `RecentFramesService` becomes a
thin view over a stream lease that returns `CapturedFrame` references
instead of RGBA `ImageFrame`s. This closes `TODO(recent-frames-capture-refs)`
(`recent_frames.rs:141`, `capture.proto:85`), and matches the "Image
Payloads" rule in `AGENTS.md`. The service has no production caller, so no
consumer breaks (Survey §2.5 item 3).

### 3.2 Near-real-time recognition inside the Runner, by reference

A **recognition subscription** runs detectors on stream frames inside the
process that holds the stream (assuming option (b) of §5 is accepted). It reads the
latest-value slot. When it is busy, newer frames overwrite the slot, so it
always works on the newest frame and never queues.

Pipeline per frame:

1. **Scale in the capture source, not on the CPU.** CPU `image` resize from
   3840x1768 costs 14–38 ms to 640 and 41–74 ms to 1280. That is 2–5x the
   inference time on CoreML and DirectML (Recognition bench finding 2). Use
   `SCStreamConfiguration` size (free), the D3D11 video processor (1.1–2.9 ms),
   or a GL blit from DMA-BUF.
2. **Hand the GPU surface to the execution provider without a CPU copy
   where measured.** Core ML takes the SCK `CVPixelBuffer` directly
   (frame callback → result 2.7 ms p50, macOS probe §6). D3D11 → D3D12 →
   DirectML works (0.067 + 0.243 ms at 1080p, T-168 §3.5). The ORT DirectML
   EP binding (`CreateGPUAllocationFromD3DResource`) is *not verified*.
   DMA-BUF → EGLImage → GL → CUDA works with one GPU blit (0.16 ms, Linux
   probe §5). Otherwise, read back the scaled frame only.
3. **Feed RGBA directly.** The detectors pay 9.5 ms `frame_copy` plus
   9.5–15 ms of hidden copies per detector on Windows 2x frames (Recognition
   bench finding 1). `auv-inference-ultralytics` should accept borrowed RGBA.
4. **Schedule per backend.** CoreML and CUDA scale with parallel sessions.
   DirectML collapses: 640 N=2 is 144 ms against 14.6 ms for N=1. On DirectML,
   run detectors in sequence or merge them (Recognition bench findings 4, 7).
5. **Emit** a `RecognitionEvent` with the frame's `FrameTime`, the detector
   results, and (opt-in) a `CaptureRef` to the exact frame. Pixels and
   results are then tied to one source time.

Budget per frame, Runner-held frames, median (`runner_ref_total_ms`,
Recognition bench, `full_1x` 1920x884 frames, 640 input):

| Backend | N=1 | N=2 | Baseline today (macOS, one-shot → client → other Runner, N=2) |
| --- | --- | --- | --- |
| macOS CoreML | 9.5 ms | 12.9 ms | 513.5 ms (capture RPC 452.5, fetch 27.9, detect RPC 27.2) |
| Linux CUDA (RTX 4080 SUPER, HAMi share) | 7.1 ms | 10.0 ms | not measured (no Runner IPC baseline on Linux) |
| Windows DirectML (RTX 2060) | 14.6 ms | 144.4 ms (parallel collapse) | not measured (Balatro Runner has no Windows IPC) |

OCR does not fit the per-frame budget: 1–7 fps on full frames. Windows OCR on
a small region (11–20 ms) is the only exception. OCR therefore runs on a
slower cadence, on regions, or when the frame changes (Recognition bench OCR
table).

### 3.3 Low-latency observe → decide → act loop

The loop needs three things, and the stream supplies all of them:

1. **The newest frame with its time**, without a capture RPC: latest-value
   slot, or `SubscribeFrames` with metadata and a `CaptureRef`.
2. **A decision** in the app: a Runner, an in-process Rust consumer
   (`CaptureStream::latest()`), or a remote client.
3. **"The first frame after my input."** Input results return
   `dispatch_mono_ns` (§2.4). The next observation asks for a frame with
   `newer_than_mono_ns = dispatch_mono_ns` and content changed. Verification
   then never reads a frame that was composited before the input. Today
   that needs fixed sleeps.

Latency budget of one loop iteration, per platform. Medians. "Content
change → frame in Runner" is the measured capture leg. Input dispatch comes
from goal_8FDMn9pjmEDS and is not restated here.

| Leg | macOS (window stream) | Windows (WGC, 4K 59.94 Hz) | Linux GNOME (DMA-BUF) | Linux wlroots headless |
| --- | --- | --- | --- | --- |
| Content change → frame in Runner | 12–14 ms commit→callback. p99 114–220 ms on the loaded test machine. | 32.4 ms monitor / 38.0 ms window (random phase). 5.7 ms with continuous change. | 16.1 ms full screen, 8.4 ms window | 16.6 ms |
| Frame → recognition result (640, N=1) | 9.5 ms CoreML | 14.6 ms DirectML | 7.1 ms CUDA (measured in a Pod, not on the GNOME host) | 7.1 ms CUDA (same Pod measurement) |
| Decision | app-defined | app-defined | app-defined | app-defined |
| Input dispatch → event delivered | see goal_8FDMn9pjmEDS | see goal_8FDMn9pjmEDS | see goal_8FDMn9pjmEDS | see goal_8FDMn9pjmEDS |
| Total measured legs | ~22–24 ms + decision + input | ~47–53 ms + decision + input | ~23 ms + decision + input | ~24 ms + decision + input |

A turn-based app (cards, menus) needs the same primitives without the
deadline. It captures on the stream, recognizes, acts, then waits for "first
changed frame after dispatch" instead of sleeping. A real-time app runs the
loop at the stream rate and lets recognition drop frames.

### 3.4 Encoded video: live viewer and long recording

**Encoder.** One encoder per (stream, encode profile). It reads the ordered
queue (§1.3), takes the GPU surface directly, and outputs H.264 (HEVC where
H.264 cannot: macOS 6016x3384, see below). Settings: real-time, no B-frames,
GOP 2 s, CBR or capped VBR.

| Platform | Encoder (measured) | Per-frame encode, p50 | Notes |
| --- | --- | --- | --- |
| macOS | VideoToolbox `ave.avc` / `rtvc` / `ave.hevc`, IOSurface passed directly | 1080p 4.4–5.7 ms. 4K H.264 14.6 ms. 6K HEVC 17.1 ms. | H.264 refuses 6016x3384 (−12903). `ForceKeyFrame` gave IDRs on 10/10 requested frames. First frame costs 20–110 ms. |
| Windows | NVIDIA H.264 Encoder MFT, BGRA → NV12 on the D3D11 video processor | 1080p 7.1 ms (real frames). 4K 12.9 ms, NVENC 67 % busy. | Feed NV12. Direct BGRA feed keeps the latency but costs 54.8 % 3D engine at 4K. CBR is accurate at 8 and 20 Mbps. |
| Linux | NVENC through GStreamer `nvh264enc`/`nvh265enc`/`nvav1enc` from DMA-BUF via `glupload` | live 1440p 4.3 / 3.5 / 4.5 ms | VA-API is unavailable on the test machine (NVIDIA only). Every caps stage stays off system memory. |

**Profiles.**

- *Viewer profile*: ≤ 1920x1080, H.264, 8 Mbps target, low-latency rate
  control. At 1080p NVENC is 28 % busy on the RTX 2060 and can run next to
  other work (T-172 §5). 4K encoding used 67 % of that NVENC, so 4K is for
  recording only.
- *Recording profile*: native size up to 4K with H.264. Above 4K on macOS,
  use HEVC or a scaled stream.

**Late joiners and loss.** The encoder caches the encoded frames since the
last IDR (a GOP cache, as in cua, Survey §3.5). A new viewer gets the cache
first. If the cache is longer than 1 s, the encoder forces an IDR instead. A
viewer whose send queue is full drops to the next keyframe. Each viewer has
its own bounded queue, so one slow viewer does not affect others or the
recorder.

**Recording into trace artifacts.**

`NewArtifact` needs `byte_length` and `sha256` at construction
(`artifact.rs:84`), so a growing file cannot be an artifact (Survey §1.4). The
recording is therefore a series of **recording segments**. Each is a closed,
self-contained file, emitted as a normal artifact when it closes.

- **Container: fragmented MP4.** Measured on Windows (T-168 §4.5): the process
  was killed 5 s into recording without `Finalize`. The fMP4 file still
  played 306 frames (5.1 s). A plain mp4 failed with `moov atom not found`.
  On macOS, `AVAssetWriter` with `movieFragmentInterval` and the HLS fMP4
  profile both work (macOS probe §5). Fragment duration is 1 s.
- **Segmentation by duration at a keyframe.** Default 60 s. The recorder
  closes the segment at the first IDR after the boundary. Segments
  therefore always start with a sync sample. AVAssetWriter's HLS profile also
  cuts only at sync samples. Rotation must not block the encoder: one MF
  writer `Finalize` + reopen blocked 157–195 ms and dropped ~10 frames at
  60 fps (T-168 §4.5). The recorder writes fMP4 boxes itself, or keeps the
  next writer open ahead of time. Encoded samples are muxed without
  re-encoding (RustDesk, Survey Part 4 item 8).
- **Timeline.** Media time in each segment is `source_time_ns −
  segment.base_mono_ns`, so it starts at 0. macOS host-clock PTS made
  `baseMediaDecodeTime` start at the machine uptime (~411,198 s, macOS probe
  §5). Gaps from the ordered queue appear as gaps in sample times, not as
  repeated frames.
- **Crash recovery.** The open segment is written as
  `<runner trace root>/recordings/<recording_id>/seg-<n>.partial.mp4`, next
  to an append-only journal `recording.jsonl`. The journal holds one line per
  closed fragment (index, byte offset, first and last source sequence,
  mono times) and one per closed segment. On Runner start, a recovery sweep
  looks at every `*.partial.mp4`. It truncates the file to the last fragment
  the journal says is complete, renames it, and emits it as an artifact with
  `recording.recovered = true`. It also emits a `auv.recording.interrupted`
  event. Loss is bounded to the last unfinished fragment (≤ 1 s).
- **Span linkage.** `StartRecording` opens a span `auv.recording` under the
  caller's Run and span. Every segment artifact is emitted under that span
  with these attributes: `recording.id`, `segment.index`,
  `segment.base_mono_ns`, `segment.first_sequence`, `segment.last_sequence`,
  `segment.gaps`, and a clock anchor. Any other span or event with
  `mono_*` times (input RPCs, recognition events, capture evidence) maps to
  video time by `t = mono − segment.base_mono_ns` in the segment whose range
  contains it. A viewer can then jump from an input span to the exact frame
  in the recording. When the Runner does not know the Run (§1.2), segments go
  to the span of the `StartRecording` RPC, the same as capture evidence today.
- **Stop.** `StopRecording` closes the current segment at the next frame
  (not the next IDR), finalizes it, emits it, ends the span and returns
  the list of segment artifact URIs.

Recording is Runner-side only. Clients never pull frames to record them
(`TODO(runner-side-capture-artifacts)`, `crates/auv-cli-invoke/src/runner.rs:494`).

## 4. Proto API draft

New file `proto/auv/api/driver/v1/capture_stream.proto`, marked
`EXPERIMENTAL / UNSTABLE` like `recent_frames.proto`. The draft is
illustrative. The method-option annotations (`frames.open_buffer`-style tool
names) follow the existing pattern and are omitted here.

```proto
syntax = "proto3";
package auv.api.driver.v1;

import "google/protobuf/duration.proto";
import "auv/api/driver/v1/capture.proto";        // CapturedFrame, CaptureRef
import "auv/api/driver/v1/recent_frames.proto";  // CaptureTarget
import "auv/api/image/v1/image.proto";           // PixelSize

service CaptureStreamService {
  // Explicit lease. Optional: every Subscribe* call holds an implicit lease
  // for its own lifetime.
  rpc OpenCaptureStream(OpenCaptureStreamRequest) returns (OpenCaptureStreamResponse);
  rpc CloseCaptureStream(CloseCaptureStreamRequest) returns (CloseCaptureStreamResponse);

  // Frame metadata (and opt-in references) for every new source frame.
  rpc SubscribeFrames(SubscribeFramesRequest) returns (stream FrameEvent);

  // Runner-side recognition results on stream frames (§3.2, §5).
  rpc SubscribeRecognition(SubscribeRecognitionRequest) returns (stream RecognitionEvent);

  // Encoded video chunks for a live viewer (§3.4, §8).
  rpc SubscribeVideo(SubscribeVideoRequest) returns (stream VideoEvent);

  rpc StartRecording(StartRecordingRequest) returns (StartRecordingResponse);
  rpc StopRecording(StopRecordingRequest) returns (StopRecordingResponse);
}

// ---- shared ----

message CaptureStreamRef { string stream_id = 1; }   // Runner resource, Run-affine
message StreamLeaseRef  { string lease_id = 1; }

// Exactly one of target / lease selects the stream.
message StreamSelector {
  oneof selector {
    CaptureTarget target = 1;    // opens or reuses the target's stream
    StreamLeaseRef lease = 2;    // reuses an explicit lease
  }
}

message FrameTime {
  int64 source_time_ns = 1;      // host monotonic ns
  SourceTimeKind source_kind = 2;
  int64 arrival_time_ns = 3;     // host monotonic ns
  uint64 source_sequence = 4;
  bool repeated = 5;
}
enum SourceTimeKind {
  SOURCE_TIME_KIND_UNSPECIFIED = 0;
  SOURCE_TIME_KIND_PRESENT_TARGET = 1;  // WGC SystemRelativeTime, macOS display PTS
  SOURCE_TIME_KIND_COMPOSITE = 2;       // macOS window PTS
  SOURCE_TIME_KIND_CAPTURE = 3;         // wlroots ready
  SOURCE_TIME_KIND_UNKNOWN = 4;
}

enum StreamState {
  STREAM_STATE_UNSPECIFIED = 0;
  STREAM_STATE_OPENING = 1;
  STREAM_STATE_LIVE = 2;
  STREAM_STATE_IDLE = 3;
  STREAM_STATE_SUSPENDED = 4;     // minimized / hidden
  STREAM_STATE_DISPLAY_OFF = 5;
  STREAM_STATE_LOST = 6;
}

message StreamStatus {
  StreamState state = 1;
  string reason = 2;
  auv.api.image.v1.PixelSize source_size = 3;
}

// ---- lease ----

message OpenCaptureStreamRequest {
  CaptureTarget target = 1;
  auv.api.image.v1.PixelSize max_size = 2;      // largest size this consumer needs
  google.protobuf.Duration idle_timeout = 3;     // lease expiry without reads
}
message OpenCaptureStreamResponse {
  CaptureStreamRef stream = 1;
  StreamLeaseRef lease = 2;
  StreamStatus status = 3;
}
message CloseCaptureStreamRequest { StreamLeaseRef lease = 1; }
message CloseCaptureStreamResponse {}

// ---- frames ----

message SubscribeFramesRequest {
  StreamSelector stream = 1;
  uint32 max_fps = 2;              // server-side decimation; 0 = every source frame
  bool include_capture_ref = 3;    // pin each frame into the capture store
  bool skip_repeated = 4;
}
message FrameEvent {
  oneof event {
    StreamFrame frame = 1;
    StreamStatus status = 2;
  }
}
message StreamFrame {
  CaptureStreamRef stream = 1;
  FrameTime time = 2;
  CapturedFrame capture = 3;       // set when include_capture_ref; never pixels
  uint64 skipped_since_last = 4;   // frames the slot overwrote for this subscriber
}

// ---- recognition ----

message SubscribeRecognitionRequest {
  StreamSelector stream = 1;
  repeated RecognizerSpec recognizers = 2;
  uint32 max_fps = 3;
  bool include_capture_ref = 4;
}
message RecognizerSpec {
  string id = 1;
  oneof kind {
    ObjectDetectorModel object_detector = 2;  // ONNX model + task, executed by the Runner
    TextRecognizer text = 3;                  // platform OCR on a region and cadence
  }
}
message ObjectDetectorModel {
  string model_uri = 1;            // file or hf:// reference resolved by the Runner
  uint32 input_size = 2;           // 640, 1280
  float confidence_threshold = 3;
  repeated string labels = 4;
}
message TextRecognizer {
  RelativeRect region = 1;
  google.protobuf.Duration min_interval = 2;
  bool only_on_change = 3;
}
message RecognitionEvent {
  oneof event {
    RecognitionResult result = 1;
    StreamStatus status = 2;
  }
}
message RecognitionResult {
  FrameTime time = 1;
  string recognizer_id = 2;
  repeated Detection detections = 3;   // reuse the task result types in the implementation
  repeated TextMatch text = 4;
  CapturedFrame capture = 5;           // when include_capture_ref
  google.protobuf.Duration processing = 6;
}

// ---- video ----

message SubscribeVideoRequest {
  StreamSelector stream = 1;
  VideoCodec codec = 2;                    // H264 default
  auv.api.image.v1.PixelSize max_size = 3; // viewer profile: 1920x1080
  uint32 target_bitrate_kbps = 4;
  uint32 max_fps = 5;
}
enum VideoCodec {
  VIDEO_CODEC_UNSPECIFIED = 0;
  VIDEO_CODEC_H264 = 1;
  VIDEO_CODEC_HEVC = 2;
  VIDEO_CODEC_AV1 = 3;
}
message VideoEvent {
  oneof event {
    VideoConfig config = 1;   // first message, and again whenever size/codec changes
    VideoChunk chunk = 2;
    VideoGap gap = 3;
    StreamStatus status = 4;
  }
}
message VideoConfig {
  VideoCodec codec = 1;
  string codec_string = 2;   // WebCodecs codec, e.g. "avc1.64002A"
  uint32 coded_width = 3;
  uint32 coded_height = 4;
  bytes description = 5;     // empty for Annex B H.264 (parameter sets in key chunks)
  string encoder = 6;        // e.g. "videotoolbox.ave.avc", "mf.nvidia", "openh264"
  string fallback_reason = 7;
}
message VideoChunk {
  bool key = 1;
  int64 timestamp_us = 2;    // source_time relative to the subscription start
  int64 duration_us = 3;
  bytes data = 4;            // one access unit
  FrameTime time = 5;
}
message VideoGap { uint64 first_sequence = 1; uint64 last_sequence = 2; }

// ---- recording ----

message StartRecordingRequest {
  StreamSelector stream = 1;
  VideoCodec codec = 2;
  auv.api.image.v1.PixelSize max_size = 3;
  uint32 target_bitrate_kbps = 4;
  google.protobuf.Duration segment_duration = 5;   // default 60 s
}
message StartRecordingResponse {
  string recording_id = 1;
  string span_id = 2;
}
message StopRecordingRequest { string recording_id = 1; }
message StopRecordingResponse {
  repeated string segment_artifact_uris = 1;   // auv://runs/{run}/artifacts/{id}
  uint64 dropped_frames = 2;
}
```

Shape rules for SDK use:

- **Only unary or "one request → stream of responses".** No client
  streaming, so the browser does not need a duplex upload path. The JS SDK
  already exposes server streaming on its `duplex` transport: `serverStream`
  in `js/packages/sdk/src/apis/auv/client.ts:37`, and `moveMouse` returns an
  `AsyncIterable` (`apis/auv/driver.ts:164`). The browser runs it over the
  daemon WebSocket (`GET /apis/auv/runtime/v1/invoke`, one operation per
  socket). Node runs it over `@grpc/grpc-js`. Usage:
  `for await (const ev of runner.captureStream.subscribeVideo({ stream: { target } })) { … }`.
- **Python.** There is no Python SDK in this repository today. A Python SDK
  built from these protos with `grpcio` gets a stub where the call returns
  an iterator: `for ev in stub.SubscribeVideo(req, metadata=routing):`. The
  same applies to `grpc.aio` with `async for`. The daemon proxies gRPC by
  method path without decoding, so no daemon change is needed per method
  (TERMS "Runner service surface").
- **Every stream starts with a self-describing message** (`StreamStatus`,
  `VideoConfig`), so a client never needs a second call to interpret it.
- **Bounded messages.** Measured key frames are 238–372 KB at 4K 20–40 Mbps
  (T-172 §5) and ~66 KB at 1080p 8 Mbps. They fit the existing unlimited
  Runner message size and the WebSocket path.
- **Back-pressure is server-side.** Frames and recognition use the
  latest-value slot, and `skipped_since_last` tells the client what it
  missed. Video drops to the next keyframe and sends `VideoGap`. HTTP/2 or
  WebSocket flow control alone would otherwise stall the producer.
- **Routing.** Every call needs the Run-affine route (`auv-run-id`,
  `auv-device-id`, `auv-runner-class`), the same as `FrameBufferRef` today.

## 5. Frames across Runners — **decision gate, resolved: (b)**

> Status: **resolved 2026-10-22.** The owner accepted the recommendation (b)
> in goal_F3iun52FA4kX (decision `98d81a6f-e1ce-4504-a334-a4b216c7c3d5`,
> covering nodes `64b12490-5ca7-49aa-a90d-3e7ea9845444`,
> `3f8a1fb2-abdc-4e1a-a711-4769ef5db355` and
> `ba9f13b1-8522-43ca-88cf-a3512433fd7f`).

Problem. Detection today is app-owned (`auv.game.balatro`). The frame lives
in the Driver Runner. Today the client fetches RGBA from the Driver Runner
and uploads RGB8 to the app Runner: 4 hops. Measured on macOS CoreML 640
N=2, that path costs 513.5 ms per frame. Inside one Runner the same detection
costs 12.9 ms (Recognition bench baseline table). Moving a 2x frame (~20 MB
RGB8) by value costs 12–34 ms per IPC hop on macOS and 20–29 ms on Windows
(loopback TCP), plus 1–11 ms encode and decode on each side.

| Option | What moves | Measured cost | Cost to build | Risks |
| --- | --- | --- | --- | --- |
| **(a)** Pixels by reference between Runners. The app Runner resolves a `CaptureRef` against the Driver Runner and pulls pixels (scaled or cropped). | Pixels, once, Runner → Runner (today: twice, through the client) | One hop: 12–34 ms (macOS) / 20–29 ms (Windows) for a 2x frame. Less for a scaled frame (*scaled transfer not measured*). | Low. Needs Runner-to-Runner calls (Runners do not call each other today), or a daemon route. | Still copies every frame. It cannot reach the 10–15 ms budget at 2x. |
| **(b)** Inference in the process that holds the stream. The app Runner sends a model *spec* (ONNX, input size, labels) and receives results (`SubscribeRecognition`). | Results only (< 3 KB per frame, < 0.04 ms) | `runner_ref`: 9.5–12.9 ms CoreML, 7.1–10.0 ms CUDA, 14.6 ms DirectML N=1 (640, `full_1x`) | Medium. `auv-inference-ort` / `ultralytics` go into the Driver Runner behind a cargo feature. Detector post-processing must be expressible as data (YOLO detect is; custom heads are not). | A native crash in an execution provider takes down the Driver Runner and its streams. The ORT binary (~tens of MB with GPU EPs) grows the Driver Runner (*size not measured*). App-specific logic beyond "model + labels" stays in the app Runner. |
| **(c)** GPU or shared-memory handles between processes: IOSurface (mach port), D3D11 shared NT handle, DMA-BUF fd over `SCM_RIGHTS`. | A handle | Import is cheap where measured *in process*: DMA-BUF→CUDA 0.08–0.10 ms, D3D11→D3D12 0.37 ms copy. **Cross-process handle passing was not measured on any platform.** | High. Three platform implementations, cross-process GPU sync (fences, keyed mutex), lifetime of pooled surfaces across processes, and a handle transport the daemon does not have (Runner IPC is gRPC over fd 3 / a named pipe). | Pool exhaustion when a remote process holds a surface. Driver-specific behaviour (the HAMi Pod could not use GBM EGL). Hardest to debug. |

**Recommendation: (b).** It is the only option with measured numbers inside
the budget on all three platforms. It needs no new cross-process mechanism,
and it moves the smallest payload. It also matches the "pixels stay in the
Runner" rule (`AGENTS.md` Image Payloads). Mitigations for its risks:

- Recognition runs on its own worker thread with bounded queues. Model
  loading errors and EP registration failures are typed results, not panics.
  `auv-bench-recognition` already logs failed EP registration, because a
  missing CUDA 13 runtime once silently fell back to CPU (Recognition bench
  incidents).
- Inference is a cargo feature of the Driver Runner build. A build without it
  answers `SubscribeRecognition` with `UNIMPLEMENTED` and keeps (a)-style
  `GetCaptureImage` as the compatibility path.
- If native crash isolation becomes a real problem, the next step is a
  recognition **child process** of the Driver Runner with (c)-style handles
  for that one pair. That narrows (c) to one process pair, and it can be
  measured then.

## 6. Encoding strategy — **decision gate, resolved: native encoders**

> Status: **resolved 2026-10-22** (same owner decision as §5). The macOS
> prototype of S6–S7 follows it: VideoToolbox only, fMP4 written by AUV, no
> FFmpeg or openh264
> ([`2026-10-22-encoded-stream-and-recording.md`](2026-10-22-encoded-stream-and-recording.md)).

| Path | Platforms | License | Patent position for H.264 | Binary / build size | crates.io impact | Measured here |
| --- | --- | --- | --- | --- | --- | --- |
| **Native OS / vendor encoders**: VideoToolbox (macOS), Media Foundation hardware MFT (Windows; the OS also ships a software `H264 Encoder MFT`), NVENC via the driver's `libnvidia-encode` (Linux), VA-API via `libva` (Linux Intel/AMD) | all | OS frameworks. NVENC loaded from the installed driver. libva is MIT. | Encoders shipped by the OS or GPU vendor. AUV distributes no codec implementation. | No codec code in AUV binaries. Bindings only (`objc2-*`, `windows`; NVENC/VA-API through `dlopen`). | **None.** Crates stay pure Rust with OS bindings. No build-time native dependency when Linux encoders are loaded at runtime. | VT 4.4–5.7 ms at 1080p. MF/NVENC 7.1 ms at 1080p and 12.9 ms at 4K. NVENC (GStreamer) 3.5–4.5 ms at 1440p. VA-API not available on the test machine. |
| **FFmpeg** (`ffmpeg-next` / `ffmpeg-sys-next`, crates WTFPL; FFmpeg itself LGPL-2.1+, GPL when built with x264 or `--enable-gpl`) | all | LGPL requires dynamic linking (or relinkable objects) in distributed binaries. A GPL build would make AUV binaries GPL, which conflicts with Apache-2.0 distribution. | Depends on the codec inside. The hardware wrappers (`h264_nvenc`, `h264_videotoolbox`, `h264_mf`) use the same vendor encoders as the native path. | FFmpeg shared libraries are tens of MB (*not measured for an AUV-minimal build*). | **Large.** `ffmpeg-sys-next` needs system FFmpeg headers and libraries at build time (or its `build` feature compiles FFmpeg from source). Every `cargo install` user and docs.rs would need FFmpeg. The Linux crates already need pipewire and leptonica dev packages (`release.yml:78-94`); FFmpeg adds a much larger one. | `h264_nvenc`/`hevc_nvenc`/`av1_nvenc` CLI cross-check on Linux: 20.1–20.4 Mb/s at a 20 Mb/s target (Linux probe §4). |
| **openh264** (`openh264` 0.9.9, BSD-2-Clause; default feature `source` compiles bundled C/C++ through `openh264-sys2`, an 886 KB crate; feature `libloading` loads Cisco's prebuilt binary at runtime and checks its hash) | all, CPU | BSD-2-Clause, compatible with Apache-2.0 | Cisco pays the H.264 pool royalties **only for its own binary downloaded from Cisco**. A copy compiled from source and shipped by AUV gets no such coverage. *Not legal advice; the owner should confirm.* | Source build adds a C/C++ build step and needs `nasm` for the fast paths. *Final binary growth not measured.* | `source`: publishable (under the 10 MB crate limit), but adds a C++ toolchain requirement for every build. `libloading`: no build-time cost, needs a first-run download. | Not measured. CPU-only, so expect far higher per-frame cost than the hardware paths. |

**Recommendation.**

1. **Native encoders are the primary path on every platform.** VideoToolbox
   on macOS (measured). The Media Foundation hardware MFT on Windows
   (measured), with the OS software `H264 Encoder MFT` as the in-OS fallback
   (present on the test machine, *not measured*). NVENC on Linux, loaded at
   runtime from the driver (measured through GStreamer; a direct
   `nvEncodeAPI` binding is *not measured*). VA-API next, also loaded at
   runtime (*unavailable on the test machine*).
2. **openh264 is only the software fallback, through the `libloading` feature.**
   It is used on Linux machines without NVENC or VA-API, and only after the
   user opts in to the Cisco binary download. AUV does not ship a
   source-built openh264. The `source` feature stays off in published
   crates.
3. **FFmpeg is not linked into any published crate.** If container work
   beyond fMP4 ever needs it (transcoding archives, other containers), call
   an external `ffmpeg` binary from a tool, not from the Runner.
4. Every encoder is probed with a real one-frame encode at stream start.
   Choice and reason go into `VideoConfig.encoder` and
   `VideoConfig.fallback_reason` (Survey Part 4 item 7).
5. **When no encoder is available**, `SubscribeVideo` and `StartRecording`
   fail with `FAILED_PRECONDITION` and a typed reason. The viewer falls back
   to JPEG polling (§8). Capture and recognition on the stream do not depend
   on an encoder.

## 7. When to fall back to one-shot capture

The capture source policy is a new, provisional field on capture requests:

```proto
enum CaptureSourcePolicy {
  CAPTURE_SOURCE_POLICY_UNSPECIFIED = 0;  // = AUTO
  CAPTURE_SOURCE_POLICY_AUTO = 1;
  CAPTURE_SOURCE_POLICY_STREAM_ONLY = 2;  // fail instead of one-shot
  CAPTURE_SOURCE_POLICY_ONE_SHOT = 3;     // never open or use a stream
}
```

Under `AUTO`, a capture uses the stream whenever the target has one: a
recording, a viewer, a subscription, an explicit lease, or a lingering
stream. It falls back to a **one-shot capture** only in these cases:

1. **No stream is running for the target.** Nothing records, views or
   subscribes, and no stream lingers. A single isolated capture does not pay
   for a stream open. Stream open costs up to 386 ms on the Linux portal, and
   a resident stream keeps the OS screen-capture indicator on for as long as
   it runs (macOS menu bar, the WGC border unless disabled). The exception is
   **promotion**: when the same Run captures the same target at least twice
   within 5 s (*provisional values*), the Runner opens a lingering stream.
   Repeated observation therefore lands on the stream by default.
2. **The integrating app's policy requires it.** An app or integration can
   forbid resident capture, for example for privacy indicators, protected
   content, or battery. It does so per RunnerClass (provider manifest
   environment, the way the capture store reads `AUV_CAPTURE_STORE_*`) or per
   request (`ONE_SHOT`). AUV has no app capture policy today; this is the
   first one.
3. **The stream is unavailable.** Examples: the platform has no stream backend
   yet, open failed, permission is missing, the Linux portal needs an
   interactive authorization that nobody can give, or the window target is
   not supported by the portal (wlroots has no window source; Linux probe
   §3). Under `STREAM_ONLY` these cases fail instead.

Not fallback cases: a `suspended` (minimized) or `display_off` stream is
reported as state. A one-shot capture would not get better pixels.

Every one-shot capture sets `CapturedFrame.source = ONE_SHOT` and a
`fallback_reason` from a closed set (`no_stream`, `policy`,
`stream_unavailable:<cause>`), reusing the existing field
(`capture.proto:70-71`).

## 8. Viewer display

**Path.** The viewer (repl-playground first) calls `SubscribeVideo` through
the JS SDK. In the browser this goes over the daemon WebSocket. It feeds each
`VideoChunk` to a WebCodecs `VideoDecoder`, configured from `VideoConfig`
(`codec_string`, and no `description` for Annex B H.264). It draws each
`VideoFrame` to a canvas and closes it right away. This replaces the current
live mode: a 900 ms gap after each tick, then `CaptureDisplay(LOGICAL)` +
`GetCaptureImage(JPEG)` per display, in sequence
(`apps/repl-playground/src/runtime/session.ts:210-231,402-411`).

- **Codec choice for viewers:** H.264. WebCodecs H.264 decode is available in
  current Chromium, Safari and Firefox desktop builds. HEVC and AV1 decode
  depend on browser and hardware, and are offered only when the client asks.
  *Browser decode latency was not measured in this goal.*
- **Cursor:** not burned into the video. Identification streams turn the
  cursor off (WGC cursor capture also adds frames on every mouse move,
  T-168 §4.2). The viewer draws the pointer from AUV's pointer position.
- **Fallback:** without WebCodecs, or without an encoder on the host, the
  viewer keeps JPEG polling through `GetCaptureImage`, at a fixed rate
  instead of a gap after each tick.
- **Budget:** encode 4.4–7.1 ms at 1080p (measured) + local transport +
  browser decode (*not measured*). Glass-to-glass latency of the viewer is
  *not measured*. It needs a viewer-side probe that decodes a frame counter,
  like the macOS probe's.

**Why not a full remote desktop.** The viewer shows what the agent sees, at
remote-desktop smoothness. It does not become a remote-desktop product:

- **Input stays typed.** AUV acts through typed commands with an input mode
  (background-only, background-preferred, foreground) that must not steal
  focus. A remote desktop forwards raw keyboard and mouse to the foreground.
  That is the opposite contract and would bypass input targeting, background
  delivery and the recorded evidence of each action. A user who wants to act
  from the viewer issues the same typed commands the REPL already sends
  (click at a `Position`, type text).
- **Scope.** Full remote desktop means clipboard sync, audio, file transfer,
  multi-monitor layout, adaptive bitrate and FEC over lossy networks, NAT
  traversal, end-to-end auth and encryption. Sunshine, Parsec and RustDesk
  already do this (Survey Part 3). None of it is needed to look at a local or
  LAN Runner.
- **Security surface.** Raw input relay from a browser is a remote-control
  channel. The current daemon routes typed, Run-affine operations only.
- **Resource fit.** The viewer profile (1080p, 8 Mbps, NVENC 28 %) is
  sized to run next to recognition and recording. A remote desktop would
  want native resolution and the full encoder.

## 9. Implementation order — **first platform: macOS (resolved)**

> Status: **resolved 2026-10-22** (same owner decision as §5): macOS first.

Platform-neutral slices first, then one platform end to end, then the other
two.

| # | Slice | Platform | Depends on | Delivers | Closes |
| --- | --- | --- | --- | --- | --- |
| S1 | Stream core: registry, leases, linger, latest-value slot, ordered queue, `FrameTime`, clock anchor events, pinned stream frames in the capture store | neutral | – | In-process `CaptureStream` API, unit-tested with a synthetic source | – |
| S2 | macOS window `SCStream` backend: IOSurface frames, PTS → `FrameTime`, state mapping (suspended, idle, lost from window events), GPU scale through `updateConfiguration` | macOS | S1 | Capture on stream for windows; `CapturedFrame.frame_time`, `source`, `fallback_reason` | the 293 ms `SCShareableContent` + one-shot path for streamed targets |
| S3 | `CaptureStreamService` lease + `SubscribeFrames`, capture source policy, promotion, recent frames on streams; JS SDK async iterator | neutral + macOS | S1, S2 | First streaming capture API usable from JS | `TODO(recent-frames-capture-refs)` |
| S4 | Runner-side recognition (per §5 decision): ORT feature in the Driver Runner, `SubscribeRecognition`, scale in capture source, borrowed RGBA input, per-EP scheduling | macOS (CoreML) | S3, gate §5 | Runner-side detection at ~10–13 ms per frame | Balatro's 4-hop path (as a migration option) |
| S5 | Input timing: `InputTiming` on input results, `newer_than_mono_ns` captures, "first changed frame after dispatch" | neutral + macOS | S2 | Sleep-free verification and loop latency evidence | – |
| S6 | Encoder + `SubscribeVideo` (VideoToolbox), GOP cache, per-viewer queues; repl-playground WebCodecs viewer with JPEG fallback | macOS + playground | S3, gate §6 | Smooth live viewer | the 900 ms polling loop |
| S7 | Recording: fMP4 segments, journal, crash recovery sweep, span linkage, `StartRecording`/`StopRecording` | macOS | S6 | Long recordings in trace artifacts | – |
| S8 | macOS display streams (real desktop content) | macOS | S2, owner go-ahead | Display capture on stream | *needs a decision gate: records the user's desktop* |
| W1 | Windows: generalize `FrameStream` into the S1 backend (all targets, not just `BackgroundSession`). Border off, cursor off, drain-newest, SRT dedupe, `Recreate` vs reopen, display power state | Windows | S1–S3 | Capture on stream on Windows | `TODO(wgc-capture-latest-frame)` |
| W2 | Windows recognition (DirectML sequential), MF encoder (NV12 via video processor), fMP4 recording | Windows | W1, S4, S6, S7 | Parity with macOS | – |
| L1 | Linux: EnumFormat with EGL-importable modifiers (DMA-BUF) + SHM fallback, push to subscribers instead of request + 150 ms wait, raise the 10 fps cap, VideoCrop meta for window sources, pts allow-list | Linux | S1–S3 | Capture on stream on GNOME and wlroots | `TODO(linux-window-source-target-binding)` (window streams) |
| L2 | Linux recognition (CUDA via GL interop), NVENC encoder, openh264 `libloading` fallback, recording | Linux | L1, S4, S6, S7 | Parity | – |

Within this goal, the prototype covers S1–S4 (minimal slice: resident
stream, subscription, capture on the stream, Runner-side recognition), and
S6–S7 (encoded stream and long recording), on the platform the owner
picks.

Status (2026-10-23):

| Slice | State | Where |
| --- | --- | --- |
| S1–S4, S6–S7 | macOS prototype | local branches `agent/video-stream-first-slice`, `agent/video-stream-encoding`; [`2026-10-22-capture-stream-minimal-slice.md`](2026-10-22-capture-stream-minimal-slice.md), [`2026-10-22-encoded-stream-and-recording.md`](2026-10-22-encoded-stream-and-recording.md) |
| W1 | Windows prototype: generalized `FrameStream` as the `CaptureStream` backend for any window, border and cursor off, drain-newest, SRT dedupe, QPC `FrameTime`, `Recreate` while the DWM frame insets are unchanged and reopen otherwise, `display_off` state; `SubscribeFrames` and capture on stream through the Runner. Measured on a Windows 11 test host session 1: 52.7 fps, capture on stream 16.7 ms p50 vs one-shot 37.0 ms. Logical-resolution streams deferred to W2 (`TODO(capture-stream-windows-scale)`). `TODO(wgc-capture-latest-frame)` stays for the one-shot path; streamed targets no longer take it. | local branch `agent/video-stream-windows`; [`2026-10-22-windows-capture-stream-backend.md`](2026-10-22-windows-capture-stream-backend.md) |
| W2 | Windows prototype: Media Foundation H.264 encoder on the stream's GPU texture (D3D11 video processor BGRA → NV12 + scale, async hardware MFT on the same device), wired into `open_encoder`; `SubscribeVideo`, fMP4 recording and the playground viewer on Windows; DirectML Runner recognition with sequential DirectML scheduling. Measured on a Windows 11 test host session 1: encode p50 7.1 ms (~1080p) / 13.5 ms (4K); viewer 43 fps, capture → shown 12.6 ms p50; 11 min recording 11 segments, 1 dropped frame; recovered segment decodes after a hard kill. An in-Runner A/B shows why DirectML runs sequentially: in parallel the two sessions share the GPU queue and one detector slows 1.4–1.6× (entities 15 → 25 ms, ui 166 → 260 ms p50); in order each keeps its single-session time, for a 4–11 % longer frame. It also corrects T-169 finding 4 (its 144 ms included the `ui` model, slow on DirectML by itself). Owner confirmation pending in the W2 note. | local branch `agent/video-stream-windows-w2`; [`2026-10-22-windows-encoding-recognition-recording.md`](2026-10-22-windows-encoding-recognition-recording.md) |
| L1 | Linux prototype: display streams over Portal ScreenCast + PipeWire push frames to subscribers; DMA-BUF with EGL-importable modifiers and SHM fallback; the `maxFramerate` cap follows subscriber demand (10 fps only for one-shot use); VideoCrop; pts allow-list; `FrameTime` on every frame; Runner display targets and `CaptureDisplay` on stream. Measured on a wlroots Pod (DMA-BUF and SHM, 57–58 fps) and a GNOME 50 VM (SHM, 38.7 fps). Host GNOME 48 with the GPU is not measured yet (accessibility bus gate). Window streams on Linux are refused (`TODO(linux-window-source-target-binding)`); the owner gate on that choice is open. | local branch `agent/video-stream-linux`; [`2026-10-22-linux-capture-stream-backend.md`](2026-10-22-linux-capture-stream-backend.md) |
| L2 | Linux prototype: NVENC H.264 loaded at run time (no build-time link), `SubscribeVideo` and fMP4 recording on Linux display streams, CUDA detectors with a reported CPU fallback (`DetectorResult.device`), display video in the playground. Measured on the wlroots Pod: 57–58 fps encoded, arrival → encoded 6.6 ms p50 at 1080p; browser arrival → presented 22.0 ms p50; an 11-minute recording in 11 segments with 11 dropped frames. Recognition ran on the CPU (28.6 ms p50 at 640): the free HAMi share was too small for CUDA. Deferred: openh264 fallback (gate `0baa9561`), zero-copy NVENC input. | local branch `agent/video-stream-linux-l2`; [`2026-10-22-linux-stream-encoding-recording.md`](2026-10-22-linux-stream-encoding-recording.md) |
| W1 + W2 + L1 + L2 integrated | All four platform slices merged onto the macOS prototype; no platform returns `unsupported` from the Runner opener for its own stream kind (`TODO(capture-stream-platforms)` removed). Found by the merge: the Linux worker now ends a reported pause through W1's `FrameSink::resumed`, so a static display does not stay suspended (regression tests). On the final tree `cargo fmt --check`, `cargo check` and `cargo clippy` (workspace, all targets) pass on macOS, Windows and Linux with no clippy warning on slice lines; `cargo test` fails only outside the stream code (see the note). macOS A/B base vs integration shows no regression (57 fps, capture on stream 9–10.5 ms, Core ML 5.4–6.5 ms, VideoToolbox 4.5–5 ms, 0 dropped frames). Integrated smoke: Windows 53.9 fps, capture on stream 15.2 vs one-shot 49.1 ms, MF 7.1 ms, 2-minute recording 0 dropped; Linux 57.8 fps, 28.0 vs 48.6 ms, NVENC 6.8 ms, 0 dropped. | local branch `agent/video-stream-platforms`; [`2026-10-23-video-stream-platforms-integration.md`](2026-10-23-video-stream-platforms-integration.md) |
| Acceptance (T-208) | Final code `2f18c6ec` (measurements on `654b5b1d`). Two fixes: the recording tests no longer leave temp directories (`783322a4`), and stream detectors run on lanes that live as long as the subscription (`654b5b1d`, `NOTICE(stream-recognition-lanes)`), because a new thread per frame made CUDA GPU memory grow until the arena failed. `cargo test --workspace`: macOS 1559 passed / 0 failed (base 1526, no test lost except the one L1 replaced), Linux 1593 / 0 (umask 022), Windows 1583 / 1 at `654b5b1d`; the failure was the `wgc_capture` GDI comparison, which also fails on `main` on that 150 % DPI host because the DPI-unaware test sampled both captures at the same coordinates. `2f18c6ec` samples each capture around its own center: Windows 1584 / 0, macOS 1559 / 0 on `2f18c6ec`. New measurements: Linux host GNOME 48 (DMA-BUF on mutter, 42 fps, capture on stream 42 vs one-shot 68 ms, CUDA recognition 10 ms, NVENC 6.6 ms, 11-minute recording 11 segments 0 dropped) and a KDE Plasma VM (52 fps, 22 vs 51 ms, CPU recognition; no encoder without NVIDIA). Open: Linux window streams and openh264 (gates `4619ef11`, `0baa9561`), Windows display streams. | local branch `agent/video-stream-platforms`; [`2026-10-23-video-stream-platforms-acceptance.md`](2026-10-23-video-stream-platforms-acceptance.md) |
| Open after integration | Linux window streams (`TODO(linux-window-source-target-binding)`, owner gate open), Windows and macOS display streams (`TODO(capture-stream-display-targets)`; macOS is S8), CUDA recognition timings (needs a larger HAMi share), openh264 / software MF fallbacks, zero-copy NVENC input, MF device-loss reopen. | markers in code; integration note |
| S5, S8 | not started | – |

Why macOS is the recommended first platform:

- Largest measured gain. One-shot capture costs 293 ms. A stream reference
  costs 0.001 ms. The capture-detect baseline costs 513 ms against 12.9 ms.
- It is the only platform with no resident stream today, so the change is
  the largest.
- It has the most complete zero-copy evidence: IOSurface → VideoToolbox and
  IOSurface → Core ML, both in one process.
- Constraint: the development machine is in use. Window streams of
  test-owned windows are allowed in the background. Display streams of the
  real desktop need the owner's go-ahead (S8).

Alternatives for the gate:

- **Windows first.** `FrameStream` already exists, and MF encoding plus fMP4
  crash safety are measured with real 4K frames. But the machine is remote,
  and DirectML collapses with parallel detectors.
- **Linux first.** A stream already exists, and wlroots headless gives a
  reproducible CI-like environment with 60 Hz DMA-BUF. But GNOME portal
  authorization is not unattended, the GPU share on the Linux GPU test host is
  contended, and VA-API is unavailable there.

## 10. Open questions

1. Linger and promotion values (10 s; 2 captures in 5 s) are guesses. Measure
   stream open time on macOS (not measured separately) before fixing them.
2. Whether `CaptureRef` from a stream should dedupe against the existing
   blake3 content key (cost: hashing every pinned frame) or only on
   materialization.
3. The recording artifact shape. Closed segments are the design here. A
   growing-artifact API in `auv-tracing` would remove the journal, but
   changes the artifact contract.
4. Who resolves `model_uri` for Runner-side recognition (Runner download vs
   app Runner upload of model bytes), under option (b).
5. Real display-stream cost on macOS with real desktop content. It was not
   measured, because it would capture the user's desktop.
