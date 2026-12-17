# Driver capability facade

Status: implemented. Evidence is compile checks and unit tests; this change adds
no live desktop support claim.

`DriverSession` supplies session identity. Subdomain traits in
`auv-driver-common::traits`, re-exported by `auv-driver`, supply operations.
`MacosDriverSession`, `WindowsDriverSession`, `LinuxDriverSession`, and
`LocalDriverSession` implement the same contracts. The local facade delegates
with `match self`; it no longer implements `Deref` or `DerefMut`.

## Capability boundaries

The call-site audit covered `auv-core`, `auv-cli`, `auv-cli-invoke`,
`auv-daemon`, and `supported/`. `auv-scan` also consumed the former dereference
surface and was migrated with its callers.

| Contract | Existing operations covered |
| --- | --- |
| `DisplayCapability` | List displays, capture a display or region |
| `WindowCapability` | List/get/resolve, capture, text search/wait, coordinate conversion, frame/state/focus mutations |
| `WindowInput` (existing) | Window click, drag, scroll, timed motion, scroll stream and quantum |
| `KeyboardCapability` | Key holds, ordered sequences, text/key entry, paste, copy |
| `PointerCapability` | Pointer position/motion, click, scroll, drag, bounded logical mouse lifecycle |
| `ClipboardCapability` | Text snapshot, restore, set |
| `VisionCapability` | Recognize/search text in an existing capture, with recognition options |
| `ApplicationCapability` | Activate an application and return the existing verification evidence |
| `AccessibilityCapability` | Semantic text focus |
| `PermissionCapability` | Existing macOS permission categories; unsupported elsewhere |
| `OverlayCapability` | Show/remove a visual scene; feature-gated implementations |
| `MediaCapability` | System now-playing read and media control |

Consumers import the traits they use. For example,
`session.window().capture(&window)` becomes
`session.capture_window(&window)` with `WindowCapability` in scope.
No single trait requires the entire desktop surface. Capability implementation
is not a backend support promise: unavailable operations return typed
`DriverError::Unsupported`.

Overlay scene/options remain owned by the overlay domain. Associated types on
`OverlayCapability` prevent a dependency cycle: overlay types already depend
on driver-common geometry. Linux returns unsupported without rendering.

## Native extensions and retained dependencies

`LocalDriverSession::macos()`, `windows()`, and `linux()` are explicit,
target-gated accessors. Native-only APIs remain there: macOS preparation and
restore leases, positional click targets and AX tree verification; Windows UIA
trees/background sessions; Linux portal authorization. They are not silently
available through dereferencing. Promoting these operations into a shared
contract requires an owner-approved consumer and portable result shape.

The upper crates retain only these direct OS-driver dependencies:

- `auv-cli` → `auv-driver-macos`: `doctor` calls
  `native::permission::probe_native_permissions` for native diagnostic labels.
  This dependency is now macOS-targeted.
- `auv-cli` → `auv-driver-windows`: `doctor` calls `permission::probe` for
  Windows-specific diagnostics; `op` constructs `WindowsProductionExecutor`.
- `auv-cli` → `auv-driver-linux`: `main` calls
  `bundle::prepare_pipewire_environment`; plugin execution uses
  `bundle::injected_variables`.
- `auv-daemon` → `auv-driver-linux`: the Linux device adapter uses
  `device_unlock::{GnomeSession, LockState, UnlockError, UnlockOutcome}`;
  Runner process bootstrap uses `bundle::injected_variables`.
- `auv-daemon` → `auv-driver-macos`: the device host uses
  `device_session::{ObserveError, observe_console}`.

Daemon target conditions select actual device/session implementations and
process/platform behavior. None was a redundant `LocalDriverSession` branch.
The facade refactor therefore leaves those conditions intact.

## Media ownership and failures

The macOS driver owns `auv-media-macos` adaptation and translates `MediaError`
into `DriverError`. Windows calls its existing SMTC provider; Linux returns
unsupported. The CLI Runner and direct invoke handlers use `MediaCapability`.
`auv-core`, `auv-cli`, and `auv-cli-invoke` no longer depend directly on
`auv-media-macos`; SDK media results use the existing shared `auv-driver::media`
types and output builders. App-specific native media code in supported apps
remains outside this system-media migration.

Runner reads use normal driver status mapping. Controls retain `UNKNOWN` for
an uncertain delivery/verification failure, so a failed post-command read is
not presented as a retryable `UNAVAILABLE`. Unsupported and missing-session
errors keep their categories. Verification remains separate from delivery.

## Validation boundary

Side-by-side unit tests cover facade geometry and validation parity, independent
media consumption, native media error translation, and Linux unsupported
responses without desktop IO. macOS workspace and Windows MSVC cross-checks
cover all affected frontends. Existing live tests stay ignored. No live GUI,
focus, screen capture, media control, or HID probe is part of this validation.
