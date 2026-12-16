# macOS resident capture stream backend

Classification: owner-approved platform slice, stacked on the capture stream
contract/core. Source: verified integration
`6dae330c8c5100413376453223c1a29726dce03f`; encoder code is excluded.
See the [core contract](capture-stream-core.md) and
[umbrella design](2026-10-22-video-stream-first-capture-design.md).

`WindowApi::open_stream` opens a macOS 14+ ScreenCaptureKit window stream.
Swift owns SCStream and a serial sample queue; complete samples retain their
CVPixelBuffer behind an integer handle. Rust wraps that handle as FramePixels
and releases it on drop. CPU RGBA is copied only when requested; the Runner
still copies into its existing capture store when making a CaptureRef.
Frames carry stream-local sequence, host arrival time and SCK composition PTS.
Idle callbacks refresh the latest frame; blank/suspended and stopped callbacks
report typed interruption state. Stop drains the sample queue before the Rust
context is removed. The Runner opener enables only macOS window targets.

Evidence level: Cargo compilation, bridge regeneration, native SwiftPM build,
and pure unit/fake-stream tests. The existing ignored live window-stream test
is retained from the verified source for a future explicitly approved desktop
session. It was not executed for this split. No GUI, focus/window operation,
Screen Recording permission request, or live capture was performed.

NOTICE(capture-stream-window-geometry): bounds and configured size come from
open time. Moves can stale screen bounds; resized content is cropped within
the fixed output buffer. Profile/geometry reconfiguration remains deferred
until the approved profile slice. This is not live resize parity evidence.

TODO(capture-stream-encoding): VideoToolbox encoders, ordered frame taps,
video/recognition subscriptions, recording and viewer work belong to later
approved slices. macOS display/region streams remain deferred to the target
decision in design §9. Windows and Linux openers remain typed unsupported.
