# macOS capture streams

Status: current for `CaptureStreamCapability` in `auv-driver-macos`
(`src/driver.rs`, `src/native/capture_stream.rs`,
`native/swift/Sources/AuvMacosNative/CaptureStream.swift`, `Capture.swift`).
Display streams were added on 2026-12-25 for their first Runner consumer, the
MCP `capture_stream_open` lease (design note
`docs/ai/references/invoke-cli/2026-12-25-mcp-capture-streams-design.md` on
branch `feat/mcp-capture-streams`, not on `main` when this note was written).

## Support

| Target | Stream | Evidence level |
| --- | --- | --- |
| Window | ScreenCaptureKit desktop-independent window filter, macOS 14+ | Live tests `tests/window_stream.rs`, `tests/stream_encoder.rs` |
| Display | ScreenCaptureKit display filter that excludes no windows, macOS 14+ | Live tests `tests/display_stream.rs` on one Mac, 2026-12-25; Runner path through MCP on a throwaway merge (below) |

Both report backend `macos.screencapturekit.stream`.

## One stream path

Window and display streams differ only in the content filter:

- Rust `prepare_stream(StreamSource, logical, max_fps)` sends one
  `NativeStreamOpenRequest` (`target` window or display, `target_id` a
  `CGWindowID` or `CGDirectDisplayID`).
- Swift resolves either into one `CaptureTarget` (frame in global points,
  backing scale, filter, BGRA/sRGB configuration without the pointer) and
  runs it in one `ContentStream`.
- Window-only settings: `includeChildWindows` (macOS 14.2+) and following the
  window size (`followWindowSize`).

## Display frames

| Field | Value |
| --- | --- |
| `bounds` | `SCDisplay.frame`, the same rect `display().list()` reports (checked on all three displays of the test Mac) |
| `origin` | `Position::in_screen` at the display frame origin, as one-shot `display.capture` |
| `scale_factor` | Backing scale (2 on the test Mac), or 1 for `CaptureResolution::Logical` |
| `pixel_size` | Display frame times the scale, for example 6016x3384 for a 3008x1692 pt display |
| `time.source_kind` | `PresentTarget`: most frames arrive before their presentation time (below) |

The display id is the `CGDirectDisplayID` string that `display().list()`
returns; a non-numeric id is `InvalidInput` before ScreenCaptureKit is asked,
and an unattached id fails with `display <id> not found`.

The VideoToolbox encoder takes display frames as it takes window frames (it
reads the IOSurface by handle). A native 6016x3384 frame exceeds the H.264
hardware sizes, so the encoder scales it to its coded size.

## Logical streams fix

ScreenCaptureKit reports `SCStreamFrameInfo.contentScale` as output pixels
per backing pixel. A logical stream on a 2x display reports 0.5 at its opened
size. Before 2026-12-25 the stream read that as content larger than the
output: logical frames reported half the scale and twice their bounds, and
logical window streams resized their output to backing pixels after the
150 ms settle time (measured: a 480x352 pt window became 960x704 px frames
with 960x704 pt bounds). Frames now use the backing scale times
`contentScale`, and window resizes keep the configured output scale.
Regression tests: `logical_content_at_the_opened_size_keeps_the_target_frame`
(unit) and `logical_window_stream_keeps_one_pixel_per_point` (live).

## Deferrals

| Marker | Gap |
| --- | --- |
| `TODO(macos-display-stream-exclude-self)` | The display filter excludes no windows, so AUV overlay windows appear, as in one-shot `display.capture`. |
| `TODO(macos-display-stream-gone)` | Display sleep, mirroring and disconnect were not checked live; they are expected to map to `Suspended` and `Lost`. |
| `TODO(macos-display-stream-mode-change)` | A display mode change is not followed; SCK scales the new content into the opened output size. |
| `NOTICE(capture-stream-display-pool)` | Six pool surfaces at the display's pixel size: about 6 x 81 MB for a 6016x3384 display. |
| `NOTICE(capture-stream-cursor)` | Frames never show the pointer, as one-shot captures. |
| `TODO(macos-stream-420v)` | BGRA only (unchanged). |

## Evidence (2026-12-25)

Host: Mac17,7 (Apple M5 Max), macOS 27.2 (26B123), three 6K displays at
scale 2 (3008x1692 pt primary at 0,0; 1692x3008 pt rotated at 3008,894;
3008x1692 pt at 0,1692), 60 Hz. Screen Recording granted to the terminal.
Release build.
`cargo test -p auv-driver-macos --release --test display_stream --test window_stream --test stream_encoder -- --ignored --nocapture --test-threads 1`:
`display_stream` 4 of 4, `stream_encoder` 1 of 1 and `window_stream` 4 of 4
passed (`window_stream` three times in a row).

Window streams in the same runs, on the test-owned animated window
(480x352 pt): 59.6 fps at `max_fps` 60, frame age p50 0.4 to 0.5 ms and p95
0.5 to 1.1 ms, first frame 127 to 275 ms after open; after a resize to
720x512 pt the first full-size frame came 214 to 276 ms after the request;
logical streams stayed 480x352 px at scale 1; VideoToolbox encoded 59.7 to
60.2 fps at 960x704 with a p50 encode latency of 2.5 ms.

Primary display stream, with the test-owned animated window on it, 5 s each,
two runs:

| `max_fps` | Delivered | Arrival interval p50 / p95 | Frame age (arrival - source) p50 / p95 / min | First frame after open |
| --- | --- | --- | --- | --- |
| 30 | 30.2, 30.4 fps | 33.1 to 33.2 / 34.7 to 35.5 ms | -3.2 to 0.6 / 18.1 to 20.3 / -13.4 ms | 174 to 256 ms (first stream of the process) |
| 60 | 53.0, 56.6 fps (15, 10 `unchanged`) | 16.6 to 16.8 / 21.8 to 40.5 ms | -10.5 to -7.3 / -0.4 to 1.1 / -13.3 ms | 90 to 123 ms |

A negative age means the frame arrived before its presentation time: 51 and
95 of about 152 frames at 30 fps, 248 of 265 and 272 of 283 at 60 fps. Below
60 fps at `max_fps` 60 the display had no new content for some vblanks
(`unchanged` callbacks), not dropped frames. `to_capture` of a 6016x3384
frame took 6 to 9 ms. Each of the three displays delivered its first frame in
136 to 191 ms with its own bounds and origin. VideoToolbox (hardware
`com.apple.videotoolbox.videoencoder.h264.rtvc`) encoded 60 of 60 display
frames at a 1920x1080 coded size.

### Runner path through MCP

A throwaway branch merged this branch with `feat/mcp-capture-streams`. Its
release `auv serve --no-register` daemon was reached through `AUV_ENDPOINT`,
and `auv mcp serve` was driven over stdio JSON-RPC by a script that was not
committed.

| Step | Result |
| --- | --- |
| `capture_stream_open` (`max_fps` 30) | `completed` in 88 to 236 ms, stream state `opening` |
| `invoke display.capture`, `max-stream-frame-age-ms` 100, twice | `source: "stream"`, backend `macos.screencapturekit.stream`, bounds 3008x1692 pt, pixel size 6016x3384, `frame_time.source_kind` `present_target`, source sequence 16 then 23 with the animated window on screen; 188 to 222 ms per MCP call |
| `capture_read_image` (1280x800, JPEG) | 1280x720 JPEG, about 100 KB, 40 to 67 ms |
| `capture_stream_close` | `completed` in 1 ms; a capture right after still came from the lingering stream |
| Session end | A second session opened a lease with a 600 s idle timeout and closed stdin; the server exited 0 within 5 ms. 13 s later (past the 10 s linger) a new session's `display.capture` was `one_shot` (`xcap.macos`, 343 ms) with no `stream_fallback`, so the stream had closed and the lease was released. |

On a static desktop the stream delivers no new frames, so consecutive
captures return the same frame and `CaptureRef`: SCK `idle` callbacks keep it
fresh.
