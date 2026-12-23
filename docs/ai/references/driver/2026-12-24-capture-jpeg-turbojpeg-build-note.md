# Capture JPEG: optional TurboJPEG encoder

Status: opt-in build feature of `auv-cli`, off by default. Release builds do
not enable it yet (see "Open decision").

## What it changes

`GetCaptureImage` with `ImageEncoding::Jpeg` encodes the requested pixels in
the Runner. The default build uses the pure-Rust `image` JPEG encoder. With
`--features turbojpeg`, the Runner encodes through libjpeg-turbo instead
(the [`turbojpeg`](https://docs.rs/turbojpeg/1.6.0/turbojpeg/) crate, built
from source with CMake and `require-simd`).

Both encoders:

- read the packed RGBA buffer in place (no RGB copy of the frame),
- use quality 85 (`CAPTURE_JPEG_QUALITY` in
  `crates/auv-cli/src/runner/local_driver.rs`),
- discard alpha without compositing,
- keep full chroma resolution (4:4:4) so colored UI text stays legible.

The JPEG bytes of the two encoders differ; the API, response shape and
encoding enum do not. If libjpeg-turbo returns an error, the Runner logs a
warning and encodes the same pixels with the Rust encoder, so a request never
fails only because the native encoder failed.

## Building

The feature needs a C toolchain and CMake on every platform, and NASM on
x86/x86_64 (`require-simd` makes a missing SIMD assembler a build error
instead of a silent slow build). Apple Silicon needs no NASM.

```sh
cargo build --release --locked -p auv-cli --bin auv --features turbojpeg
cargo test -p auv-cli --features turbojpeg runner::local_driver
```

The default build (`cargo build -p auv-cli`) needs none of these tools.

The feature has its own test,
`capture_jpeg_uses_turbojpeg_444_and_ignores_alpha_for_odd_sized_frames`,
and turns off the default build's byte-identity test against the Rust
encoder. Run the `auv-cli` tests both with and without the feature.

## Evidence

Measured on the branch this feature was split from (see the PR body for the
numbers rerun on this branch):

- M5 Max, 1202x934, Q85 4:4:4: Rust `image` encoder 4.53 ms, libjpeg-turbo
  1.85 ms (4:2:0 would be 1.08 ms; not used, see above).
- Linux Sway guest, changing Chromium page, together with stored pixel reuse:
  JPEG fetch stage 30.05 -> 7.28 ms P50; PSNR 48.004 -> 48.016 dB.

## Open decision

TODO(turbojpeg-release): enabling the feature in Linux and macOS release
builds, and a CI job that builds and tests with `--features turbojpeg`, are
deferred. Both add a CMake (and on x86 NASM) requirement to those jobs. The
trigger is an owner decision on release enablement.
