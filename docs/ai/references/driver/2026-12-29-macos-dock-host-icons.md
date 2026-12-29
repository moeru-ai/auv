# macOS Dock icons inherited from a GUI host

## Cause

On macOS 27.2 beta, a GUI host could pass its LaunchServices application
serial number and bundle identity to `auv` and its `local-driver` child.
AppKit calls such as `NSScreen.screens`, `NSEvent.mouseLocation` and
`NSRunningApplication.activate` caused the child to check in as a foreground
application under the host's name. The Dock could retain a duplicate icon
for the resident process. Short-lived `osascript` children amplified the
problem by repeatedly checking in and quitting.

## Driver behavior

- The CLI embeds only `LSUIElement = true` in its Mach-O info plist. It
  supplies no bundle identifier. CoreGraphics provides display geometry
  and pointer location. `display.list` uses `CGDisplayMirrorsDisplay` to omit
  software mirrors. An unidentified layer-24 owner, invalid menu bounds,
  missing visible Dock geometry or work area that rounds to zero prevents
  a maximize write. Before restoring a minimized window, maximize requires
  a known work area on every active display because the destination is
  uncertain. A restored window needs only its own display's work area.
- ScreenCaptureKit captures displays and regions. On failure the driver
  checks CoreGraphics geometry before and after the xcap fallback, matching
  by display ID. In xcap 0.9.10, `Monitor::friendly_name()` uses
  `NSScreen::screens`. Capture excluding this process never retries unfiltered.
- PID activation sets AX frontmost directly. For legacy windows without
  a PID, the driver asks WindowServer for the live owner of that `CGWindowID`.
  It checks the verified bundle ID or, when absent from the request, the
  declared app name against the owner, localized or executable name. A
  missing window or identity mismatch stops activation.
- `window.focus` keeps `WindowMutationPath::AxWindowAction` as its
  `selected_path`. After the AX raise, the foreground activation attempt
  records `WindowMutationPath::PlatformNative` in `attempts[].path`.
  An already-focused window returns with no attempts.
- Bundle activation uses NSWorkspace to launch a stopped app. A running
  app must resolve to one verified PID. Only AX write results `apiDisabled`,
  `attributeUnsupported` and `notImplemented` allow Reopen on rejection.
  Timeout setup failures and other write errors never trigger Reopen.
  Reopen is also allowed for a confirmed inactive, windowless app after
  AX success. Only Finder's desktop scroll area is ignored. Role reads
  share a monotonic 500 ms budget and stop at the first real window or
  unknown role. No new role read starts with less than 50 ms remaining.
  Unknown roles, budget exhaustion and uncertain AX writes block Reopen.
  The driver rechecks identity before Reopen and verifies the returned PID.
  This detects a mismatch but cannot undo a LaunchServices activation.
- `application.activate` checks system-wide AX focus first. When that query
  yields no bundle ID (including persistent `-25204` on macOS 27.2 beta),
  only a unique verified target reporting `AXFrontmost = true` can confirm
  activation. Missing Accessibility permission returns `Unavailable`
  immediately. With permission, transient AX gaps and
  foreground mismatches retry every 50 ms for up to 2 seconds on activation
  or 5 seconds on launch. A final gap returns `Unavailable` with the last
  reason. Only window listing retains its
  `NSWorkspace.frontmostApplication` fallback, which can be stale when the
  resident process does not run the main event loop.
- The read-only Automation probe uses `AEDeterminePermissionToAutomateTarget`
  without prompting or starting System Events. Its result is informational.

## Compatibility and remaining work

`ApplicationActivationMethod::AppleScriptActivate` and
`InputDeliveryPath::ForegroundSystemEvents` remain wire values for existing
clients. Defer renaming until the protocol and SDKs can migrate together.

Direct `--no-daemon` display capture still presents the default 180 ms
AppKit border after capture. This separate presentation step can register
a host icon. Use `--no-overlay` to isolate capture. Changes to the default
border require a separate CLI decision.

## Verification limits

In a 2026-12-29 Lody Nightly run, `doctor`, display and window listing,
pointer position, activation of the already-frontmost app and overlay-free
display and region capture completed. The sampled LaunchServices and Dock
logs showed zero forced application records, host check-ins or
`Ignoring weird error case` messages. System Events stayed stopped. A
separate default-border run recorded one forced record, one host check-in
and two Dock errors. The paired overlay-free run recorded zero of each.

Those observations cover the sampled host and commands. They do not establish
behavior across all hosts, cold launches or daemon lifetimes. Swift tests use
synthetic roles and a controlled clock. Rust tests simulate display changes.
Live screenshot checks cover screen coordinates and Retina exclusion. A
read-only bridge check resolved one visible window to its listed PID using
both bundle and name metadata. Same-name collisions and mixed work areas
are covered with simulated inputs.
