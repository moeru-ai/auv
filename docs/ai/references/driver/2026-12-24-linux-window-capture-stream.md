# Linux window capture streams

Status: current for `CaptureStreamCapability::open_window_stream` in
`auv-driver-linux` (`capture/window_stream.rs`, `native/sway_ipc.rs`,
`native/toplevel_capture.rs`).

## Support

| Desktop | Window stream | Evidence level |
| --- | --- | --- |
| Sway 1.12 or newer | Yes, over `ext-image-copy-capture-v1` toplevel sources, SHM frames (`linux.ext-image-copy-capture.stream.shm`) | Live test `tests/window_stream.rs` on headless Sway 1.12 (wlroots 0.20, pixman), 2026-12-24 |
| Sway 1.11 and older | `Unsupported`: no `ext_foreign_toplevel_image_capture_source_manager_v1` | Global list of Sway 1.11 / wlroots 0.19.2, 2026-12-24 |
| GNOME | `Unsupported` (`TODO(linux-window-stream-mutter)`) | Not run |
| KDE Plasma | `Unsupported` (`TODO(linux-window-stream-kwin)`) | Not run |
| Other compositors | `Unsupported` (`TODO(linux-window-stream-toplevel-binding)`) | Not run |

A portal ScreenCast WINDOW source is never used. The user picks it, and its
stream carries no window identity, so nothing proves that it shows the
requested window.

## Binding a window to its toplevel

1. The window reference is an AT-SPI object. The AT-SPI bus daemon names the
   process that owns it (`GetConnectionUnixProcessID`).
2. Sway `GET_TREE` lists every view with its pid, title, content box and
   `foreign_toplevel_identifier`.
3. The view must have the same pid and, when the window has a title, the same
   title. No match is `NotFound`. Two matching views are `InvalidInput`.
   Geometry is never used.
4. `ext_foreign_toplevel_list_v1` gives the handle with that identifier, and
   `ext_foreign_toplevel_image_capture_source_manager_v1` creates its source.

## Frames

- One worker thread and Wayland connection per stream. AUV allocates one
  `wl_shm` buffer that matches the session constraints. AUV never writes it,
  so after the first capture the compositor copies only damaged regions.
- Each frame is copied out once into the same SHM frame type the PipeWire
  stream uses (`ShmPixels`).
- The source time is the wlroots render time (`CLOCK_MONOTONIC`,
  `SourceTimeKind::Capture`).
- The scale factor is 1. wlroots renders the toplevel on an offscreen output
  at scale 1.
- Captures follow a fixed `max_fps` grid. wlroots toplevel sources render on
  damage, not on vblank, so a wait measured from each arrival overshot the cap
  (37.4 fps at `max_fps` 30).
- A resize is followed without an interruption. A closed window is `Lost`.
  The first failed capture is `Suspended`. The third failure in a row is
  `Lost`.

Live numbers (1276x696 window, 60 Hz headless output, GTK4 fixture animating
every frame):

| `max_fps` | Delivered | Arrival interval p50 / p95 | Frame age p50 / p95 |
| --- | --- | --- | --- |
| 60 | 59.6–60.0 fps | 16.67–16.81 / 18.2–21.4 ms | 0.50–0.78 / 0.99–1.31 ms |
| 30 | 30.0 fps | 33.34 / 34.2–34.5 ms | 0.61–0.77 / 1.27–1.37 ms |

The first frame arrives 6.5–20.7 ms after the stream starts to open. After a
resize, the first frame of the new size arrives 12.6–13.8 ms after the
request.

## Deferred

- `TODO(linux-window-stream-bounds-follow)`: frame bounds keep the window's
  origin from when the stream opened.
- `TODO(linux-toplevel-capture-dmabuf)`: frames are SHM copies only.
- `TODO(linux-toplevel-capture-cursor)`: the cursor is not painted.
- `TODO(linux-toplevel-capture-damage)`: frame damage is not forwarded.
