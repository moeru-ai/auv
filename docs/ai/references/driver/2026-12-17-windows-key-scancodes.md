# Windows ordinary-key scan-code construction

Evidence level: host unit tests and Windows cross-compilation. No Windows receiver
test was run for this change; it does not establish application compatibility.

`crates/auv-driver-windows/src/input.rs` previously constructed ordinary keys with
`wScan = 0` and virtual-key flags only. Its extended-key table also omitted LWIN,
which the Meta modifier already produced. A host regression test reproduced the
LWIN classification omission before the fix.

Ordinary strokes now resolve through `MapVirtualKeyExW` with
`MAPVK_VK_TO_VSC_EX`, using the foreground window thread's keyboard layout.
The pure `PhysicalKey::from_mapping` decoder applies this policy:

| Mapping | Delivery |
| --- | --- |
| Nonzero make code, no prefix | Low byte in `wScan`, `KEYEVENTF_SCANCODE` |
| Nonzero make code, E0 prefix | Same, plus `KEYEVENTF_EXTENDEDKEY` |
| E1 prefix (Pause) | Original `wVk`, no scan-code flag |
| Zero, empty make code, or unsupported prefix | Original `wVk`, no scan-code flag |

VK fallback retains extended-key classification, now including LWIN and RWIN.
Mapped strokes derive the extended bit from the mapping, which distinguishes
navigation keys from keypad keys sharing a make code. Chords, click modifiers,
editing/submit keys and held keys retain the resolved stroke through key-up and
cleanup, so release never remaps against a changed foreground layout.
Unicode text construction and delivery are unchanged. The separate device-session
keyboard builder is outside this ordinary-input fix.

The decoder follows Microsoft's [mapping contract](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-mapvirtualkeyexw),
[input flags](https://learn.microsoft.com/en-us/windows/win32/api/winuser/ns-winuser-keybdinput),
and [scan-code table](https://learn.microsoft.com/en-us/windows/win32/inputdev/about-keyboard-input#scan-codes)
(Windows keys: E0 5B / E0 5C).

Validation on macOS arm64 with Rust 1.100.1:

- `cargo fmt --all -- --check`: passed.
- `cargo check -p auv-driver-windows --all-targets --target x86_64-pc-windows-msvc`: passed.
- `cargo test -p auv-driver-windows --lib`: 226 passed. Pure mapping tests cover
  ordinary, E0, E1, unmapped, keypad and down/up symmetry cases. The native click
  batch/partial-cleanup test checks scan codes and flags; it was cross-compiled,
  not executed on Windows.
- `cargo check --workspace --all-targets`: blocked by the uninitialized
  `auv-media-macos/vendor/mediaremote-adapter` submodule.
- `git diff --check`: passed.

All Cargo checks used the same external target cache. No desktop input was sent.
