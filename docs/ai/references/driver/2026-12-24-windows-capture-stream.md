# Windows resident capture stream (WGC window streams)

Status: implemented, live behavior **not yet verified**. Evidence level:
compilation for `x86_64-pc-windows-msvc`, a native MSVC build of the library
tests on luoling-windows-11, and platform-neutral policy tests on every OS. No
live capture, resize, minimize or display-power run has happened yet (the host
had no interactive session). Do not claim Windows capture stream support until
the live tests below pass.

## Shape

- `WindowsDriverSession` implements `CaptureStreamCapability::open_window_stream`
  (see "Capture Stream" in `docs/TERMS_AND_CONCEPTS.md`). Display streams keep
  the `Unsupported` default (`TODO(windows-display-streams)`). Logical-resolution
  streams are `Unsupported` (`TODO(capture-stream-windows-scale)`).
- `crate::wgc::FrameStream::open_resident` is the OS stream. The `FrameArrived`
  handler copies the newest frame into the stream's texture pool and keeps it in
  a latest-frame-wins slot, then wakes the stream thread. It never calls the sink
  and never queries the window per frame.
- `crate::capture_stream` (private) runs one thread per stream. All `FrameSink`
  calls come from that thread: frames (deduplicated by `SystemRelativeTime`,
  paced to `max_fps` without dropping the last frame of a burst), suspension
  (minimized or cloaked window), `DisplayOff` (console display power) and loss.
- A stream whose session fails with a device-lost error reopens on a new device.
  It resets the shared D3D11 device first only if that device reports itself
  removed (`wgc::reset_d3d_context_if_lost`), so one loss resets it once and a
  device that other streams already reopened on survives. A minimized window's
  failed stream waits for the restore before it resets or reopens anything.
- Frame times reuse the W2 QPC helpers (`wgc::stream_policy`); `source_time_ns`
  is `SystemRelativeTime * 100`, and `arrival_time_ns` is taken at the top of
  `FrameArrived`.

## Session settings (resident streams only)

| Setting | Value | Note |
| --- | --- | --- |
| `IsBorderRequired` | false | as on-demand capture |
| `IsCursorCaptureEnabled` | false | the overlay owns the cursor |
| `MinUpdateInterval` | half the frame interval, at least 1 ms | OS throttle; the stream paces delivery itself |
| `IncludeSecondaryWindows` | true | menus and popups of the window |

Each setter is feature-detected by trying it; a build without the property keeps
the OS default. On-demand captures and background sessions keep the OS defaults
for the update interval and secondary windows.

## Resize

- Background sessions and on-demand captures are unchanged. A content size
  change ends the stream with `StreamError::Resized`, and the owner reopens it.
  The measured `Recreate` misalignment NOTICE still applies.
- A resident stream recreates the frame pool in place only while the window's
  invisible border (`window::invisible_border`) is the one it opened with.
  Otherwise it reopens behind the same `CaptureStream`, and the frame sequence
  continues.
- It ignores a size change while the window is minimized (title-bar-sized
  content). It also drops frames whose surface still has the pre-`Recreate` size.
  Both follow the ScreenCapture.NET guards.

## Stream encoder (Media Foundation H.264)

Status: implemented and verified on synthetic stream frames. Evidence level:
live encode on luoling-windows-11 (RTX 2060, `NVIDIA H.264 Encoder MFT`) from
an SSH session, with the output checked by `ffprobe`/`ffmpeg`. No WGC-captured
frame has been encoded yet (no interactive session); the test frames go
through the same stream texture pool, bind flags and `frame_texture` accessor.

- `WindowsDriverSession` implements `VideoEncoderCapability::open_video_encoder`.
  The encoder (`src/video_encoder.rs`, `pub(crate)`) opens on the process D3D11
  device the streams capture into and only accepts frames from that device.
- BGRA to NV12 runs on the D3D11 video processor (it also scales to the coded
  size), BT.709 limited range, signalled in the VUI. The NV12 texture goes to
  the MFT as a DXGI surface buffer through `IMFDXGIDeviceManager`. No CPU copy,
  and no shared texture or keyed mutex, because everything runs on one device.
- The MFT is the first hardware H.264 encoder on the device's adapter
  (`MFTEnum2` + `MFT_ENUM_ADAPTER_LUID`). `EncoderInfo.hardware` comes from the
  MFT's registered flags. No software fallback yet
  (`TODO(mf-encoder-software-fallback)`). `EncoderInfo.fallback_reason` names
  a refused (or read back off) `CODECAPI_AVLowLatencyMode`, an MFT without
  `ICodecAPI`, and a supported `CODECAPI_AVEncMPVDefaultBPictureCount` that is
  refused or reads back B-frames; the MFT is kept in every case. The NVIDIA MFT
  does not implement the B-frame property, so it reports `None`.
- Settings: `CODECAPI_AVLowLatencyMode`, no B-frames, GOP from
  `VideoEncoderConfig::keyframe_interval_frames`, peak-constrained VBR with 2x
  headroom. Key chunks carry SPS/PPS (`auv_video::h264::prepend_parameter_sets`
  with `MF_MT_MPEG_SEQUENCE_HEADER`).
- Lifecycle: `MFStartup` once per process (never shut down, NOTICE). One event
  thread per encoder joins the MTA itself. `finish` drains, shuts the MFT and its
  activation object down, and joins the thread, except when it runs on the event
  thread (a sink dropping the encoder), where it only shuts down.
- At most 8 frames in flight, each holding one NV12 target. A frame's target is
  released by its own output, or as dropped (reported through
  `EncodedSink::failed`) once a later anchor frame comes back, so it stays
  intact even if an MFT keeps B-frames and returns output in decoding order.
  The NVIDIA MFT implements no `CODECAPI_AVEncMPVDefaultBPictureCount`
  (`E_NOTIMPL`), so "no B-frames" cannot be enforced there; in low-latency mode
  it returns frames in submission order (`has_b_frames=0` below).

Measured with `cargo test -p auv-driver-windows --lib video_encoder -- --ignored --test-threads=1 --nocapture`
(debug build, 60 fps synthetic source, 2026-12-24):

| Coded size | Frames | Frame-to-chunk p50 / p95 / max | `encode()` p50 / p95 | ffprobe |
| --- | --- | --- | --- | --- |
| 1920x1080 | 180 | 3.17 / 7.19 / 7.26 ms | 0.33 / 0.44 ms | High, level 4.2, `has_b_frames=0`, tv range, bt709, 180 frames, IDR at 0, 45 (forced), 165 |
| 3840x2160 | 120 | 9.82 / 10.08 / 14.55 ms | 0.33 / 0.41 ms | High, level 5.2, `has_b_frames=0`, 120 frames |

Frame-to-chunk is `EncodedChunk.encoded_time_ns - FrameTime.arrival_time_ns`,
with the arrival stamped just before `encode`. A decoded 1080p frame keeps the
synthetic colors (red `255,0,0`, blue `1,0,255`, white `255,255,255`), so the
NV12 matrix and range round-trip.

## Live checks still to run (interactive session 1)

```text
cargo test -p auv-driver-windows --lib capture_stream -- --ignored --test-threads=1 --nocapture
cargo test -p auv-driver-windows --test wgc_capture -- --test-threads=1
```

The first command runs the ignored live tests: repaint delivery on the QPC
clock from one thread, resize in place (`recreates >= 1`, `reopens == 0`),
minimize and restore, window close, no sink calls after `stop`, and the driver
session entry point. The second command checks that on-demand capture did not
regress. Display-off is not automated; it needs owner approval to turn the
console display off.
