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
#[test]
fn issue_494_native_geometry_rejects_trapping_bounds() {
  let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
  let directory = Scratch(std::env::temp_dir().join(format!("auv-geometry-{}-{nonce}", std::process::id())));
  fs::create_dir(&directory.0).unwrap();
  let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
  let executable = directory.0.join("geometry-tests");
  let compilation = Command::new("swiftc")
    .arg(root.join("native/swift/Sources/AuvMacosNative/Geometry.swift"))
    .arg(root.join("tests/fixtures/geometry_contract.swift"))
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
