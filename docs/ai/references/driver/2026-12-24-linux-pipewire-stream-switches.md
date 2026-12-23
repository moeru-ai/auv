# Linux PipeWire stream switches

Status: current for the resident PipeWire display streams in
`auv-driver-linux` (`native/portal/stream.rs`, `native/portal/egl.rs`).

The Linux display stream negotiates DMA-BUF first and falls back to SHM. The
driver has no configuration surface for this choice. Three environment
variables change it, for diagnostics and for hosts where the default does not
work. They are read by the process that opens the stream, which is the Runner
for `auv` commands.

| Variable | Values | Effect | Default |
| --- | --- | --- | --- |
| `AUV_PIPEWIRE_DMABUF` | `0` | Offers SHM only. Frames use backend `linux.pipewire.stream.shm`. Use it when a GPU driver's DMA-BUF import misbehaves, and for SHM measurements. | DMA-BUF is offered when libEGL and libgbm load and EGL can import a modifier. |
| `AUV_EGL_RENDER_NODE` | a render node path, for example `/dev/dri/renderD129` | Opens the GBM device and EGL display on that node. Use it on hosts with more than one GPU. | The first `/dev/dri/renderD*` node. |
| `AUV_PIPEWIRE_LOG` | `1` | Writes the negotiated format to stderr: memory type, modifier, frame rate, producer, and why DMA-BUF was not offered. | Off. Without it, the negotiation shows only as the per-frame `backend` name. |

Any other value of `AUV_PIPEWIRE_DMABUF` or `AUV_PIPEWIRE_LOG` has no effect.
An empty `AUV_EGL_RENDER_NODE` means the default.

The code sites carry `NOTICE(linux-dmabuf-opt-out)`,
`NOTICE(linux-egl-render-node)` and `NOTICE(linux-stream-diagnostics)`.

TODO(linux-stream-switches-config): these are process-wide environment
switches, not per-stream options. A typed `StreamConfig` or Runner setting is
deferred until a consumer needs to choose the memory type or GPU per stream.
