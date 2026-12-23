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
