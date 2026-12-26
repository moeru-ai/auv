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

// https://github.com/moeru-ai/auv/issues/494
//
// ROOT CAUSE:
//
// If CGWindowListCopyWindowInfo returns a window whose kCGWindowBounds decodes
// to CGRect.null (origin +inf), CGRect.infinite, NaN, or out-of-range floats,
// CGRectMakeWithDictionaryRepresentation still returns true.
//
// Before the fix, boundsDict passed those raw CGFloat values straight to
// Int64(value.rounded()), trapping the local-driver runner with SIGTRAP.
// The fix rejects null, infinite, non-finite, and out-of-Int64-range bounds so
// list_windows skips the degenerate entry instead of crashing.
#[test]
fn issue_494_parse_window_bounds_rejects_nonfinite_and_out_of_range_rects() {
  let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
  let directory = Scratch(std::env::temp_dir().join(format!("auv-window-bounds-{}-{nonce}", std::process::id())));
  fs::create_dir(&directory.0).unwrap();
  let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
  let executable = directory.0.join("window-bounds-tests");
  let compilation = Command::new("swiftc")
    .arg(root.join("native/swift/Sources/AuvMacosNative/WindowBounds.swift"))
    .arg(root.join("tests/fixtures/window_bounds.swift"))
    .arg("-o")
    .arg(&executable)
    .output()
    .unwrap();
  assert!(compilation.status.success(), "{}", String::from_utf8_lossy(&compilation.stderr));
  let result = Command::new(executable).output().unwrap();
  assert!(
    result.status.success(),
    "status: {:?}\nstdout: {}\nstderr: {}",
    result.status,
    String::from_utf8_lossy(&result.stdout),
    String::from_utf8_lossy(&result.stderr)
  );
}
