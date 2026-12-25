#![cfg(target_os = "macos")]

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

struct Scratch(PathBuf);

impl Drop for Scratch {
  fn drop(&mut self) {
    let _ = fs::remove_dir_all(&self.0);
  }
}

// Regression test for https://github.com/moeru-ai/auv/issues/494.
//
// ROOT CAUSE:
//
// If CGWindowListCopyWindowInfo(.optionAll) returned an offscreen or helper
// window with CGRect.null, CGRect.infinite, NaN, +/-Inf, or out-of-Int64
// bounds, or a non-finite alpha / out-of-range owner PID, `list_windows`
// trapped with SIGTRAP because `boundsDict` ran unchecked
// `Int64(rect.*.rounded())` before filtering, `alpha <= 0` let `NaN` through,
// and `application(_:)` / `axState(_:_:)` ran unchecked `pid_t(pid)`.
//
// Before the fix, `Int64(rect.origin.x.rounded())` crashed the runner with
// EXC_BREAKPOINT (SIGTRAP) on non-finite or out-of-range coordinates.
// The fix keeps coordinate rounding, bounds decoding, alpha visibility, and
// PID narrowing total and non-trapping in `WindowParsing.swift`.
#[test]
fn issue_494_window_parsing_guards_non_finite_bounds_alpha_and_pids() {
  let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
  let directory = Scratch(std::env::temp_dir().join(format!("auv-window-parsing-{}-{nonce}", std::process::id())));
  fs::create_dir(&directory.0).unwrap();
  let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
  let executable = directory.0.join("window-parsing-tests");
  let compilation = Command::new("swiftc")
    .arg(root.join("native/swift/Sources/AuvMacosNative/WindowParsing.swift"))
    .arg(root.join("tests/fixtures/window_parsing.swift"))
    .arg("-o")
    .arg(&executable)
    .output()
    .unwrap();
  assert!(compilation.status.success(), "{}", String::from_utf8_lossy(&compilation.stderr));
  let result = Command::new(executable).output().unwrap();
  assert!(
    result.status.success(),
    "stdout: {}\nstderr: {}",
    String::from_utf8_lossy(&result.stdout),
    String::from_utf8_lossy(&result.stderr)
  );
  eprintln!("{}", String::from_utf8_lossy(&result.stdout));
}
