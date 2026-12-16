# Capture stream contract and Runner core

Classification: owner-approved feature split. Source: verified integration
`6dae330c8c5100413376453223c1a29726dce03f`, based on main
`58f53fb658ed4fba0585e1fa7beef3b064a8a023`. Names remain provisional.

The [umbrella design](2026-10-22-video-stream-first-capture-design.md) records
the wider design. This split keeps only the shared stream/frame/clock
contract, Runner registry and leases, latest-frame slot, capture metadata,
frame subscriptions, and normalized WindowService/DisplayService capture
handlers. It preserves the existing explicit image fetch and one-shot path.

`CaptureStreamService` exposes only `OpenCaptureStream`, `CloseCaptureStream`,
and `SubscribeFrames`, with #463 presentation IDs `captureStream.open`,
`captureStream.close`, and `captureStream.subscribeFrames`. Recognition,
video and recording RPCs, their messages, dependencies and encoders are
intentionally absent until their approved consumer slice.

The registry shares a target/resolution stream, bounds stream count, reports
state and freshness, expires explicit idle leases, lingers after release, and
stops streams at Runner shutdown. Frames remain behind `FramePixels`; opt-in
subscription captures and stream-first still captures copy into the existing
capture store. No full frame is included in an RPC response by default.

The Rust client supplies default frame-age policy in its existing capture
methods. It does not yet wrap stream leases (see its inline TODO). The JS
client exposes minimal open/close/frame subscription methods; generic invoke
also uses the same descriptors.

Evidence level: automated fake-stream behavior and compile checks only.
`crates/auv-cli/src/runner/capture_stream_test.rs` covers shared streams,
latest-frame delivery, skip counts, capture-reference pixels, freshness,
resolution identity, lost/suspended/display-off transitions, lease release
and linger, stream count bounds, display selection and unsupported targets.
`crates/auv-driver-common/src/capture_stream_test.rs` covers clocks and
frame-to-capture metadata/pixel validation. No native/live support is claimed.

TODO(capture-stream-platform-backends): all native openers return typed
unsupported in the core-only commit. The stacked [macOS slice](capture-stream-macos.md)
adds window delivery; Windows and Linux remain separate approved slices. Region streams, pinned capture-store surfaces,
profile reconfiguration, input timing, recognition, encoding and recording
remain deferred to their named slices; inline markers identify those gaps.
