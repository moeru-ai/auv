//! VirtualBox `showvminfo` parsing and Guest Additions `guestcontrol` command construction.

use auv_driver_common::{DriverError, DriverResult};
use base64::Engine as _;

use crate::config::GuestOs;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VmInfo {
  pub ostype: Option<String>,
  pub video_mode: Option<(u32, u32)>,
  pub vm_state: Option<String>,
}

/// Parses `VBoxManage showvminfo <vm> --machinereadable` output.
pub fn parse_showvminfo(output: &str) -> VmInfo {
  let mut info = VmInfo::default();
  for line in output.lines() {
    let Some((key, raw_value)) = line.split_once('=') else {
      continue;
    };
    match key.trim() {
      "ostype" => {
        let value = unquote(raw_value.trim());
        if !value.is_empty() {
          info.ostype = Some(value.to_string());
        }
      }
      "VMState" => {
        let value = unquote(raw_value.trim());
        if !value.is_empty() {
          info.vm_state = Some(value.to_string());
        }
      }
      "VideoMode" => {
        if let Some(size) = parse_video_mode(raw_value.trim()) {
          info.video_mode = Some(size);
        }
      }
      _ => {}
    }
  }
  info
}

fn unquote(value: &str) -> &str {
  value.strip_prefix('"').and_then(|rest| rest.strip_suffix('"')).unwrap_or(value)
}

/// Parses `VideoMode="1920,1080,32"@0,0 1` or `VideoMode="1920,1080,32"`.
fn parse_video_mode(raw: &str) -> Option<(u32, u32)> {
  let quoted = raw.strip_prefix('"').and_then(|rest| rest.split_once('"').map(|(first, _)| first)).unwrap_or(raw);
  let mut parts = quoted.split(',');
  let width = parts.next()?.trim().parse::<u32>().ok()?;
  let height = parts.next()?.trim().parse::<u32>().ok()?;
  (width > 0 && height > 0).then_some((width, height))
}

/// Guest process execution timeout passed to `VBoxManage guestcontrol run --timeout`.
const GUESTCONTROL_TIMEOUT_MS: &str = "15000";

/// Builds `VBoxManage guestcontrol <vm> run ...` arguments to set the guest clipboard UTF-8 safely.
pub fn build_set_clipboard_args(vm: &str, user: &str, password: &str, guest_os: GuestOs, text: &str) -> Vec<String> {
  let encoded = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
  let mut args = guestcontrol_prefix(vm, user, password);
  match guest_os {
    GuestOs::Windows => {
      // Base64-encoded UTF-8 wrapped in UTF-16LE `-EncodedCommand` avoids both
      // codepage mangling and Guest Additions argument-quoting hazards.
      // Empty strings clear the clipboard via `$null` because PowerShell 5.1 rejects `Set-Clipboard -Value ''`.
      let script = format!(
        "$ErrorActionPreference='Stop';$ProgressPreference='SilentlyContinue';$b=[Convert]::FromBase64String('{encoded}');if($b.Length -eq 0){{Set-Clipboard -Value $null}}else{{Set-Clipboard -Value ([Text.Encoding]::UTF8.GetString($b))}}"
      );
      args.extend(windows_powershell_args(&script));
    }
    GuestOs::Linux => {
      let script = format!(
        "printf '%s' '{encoded}' | base64 -d | (if [ -n \"$WAYLAND_DISPLAY\" ] && command -v wl-copy >/dev/null 2>&1; then wl-copy; elif command -v xclip >/dev/null 2>&1; then DISPLAY=\"${{DISPLAY:-:0}}\" xclip -selection clipboard -i; elif command -v xsel >/dev/null 2>&1; then DISPLAY=\"${{DISPLAY:-:0}}\" xsel --clipboard --input; else exit 127; fi)"
      );
      // NOTICE: In VirtualBox 7.x `VBoxManage guestcontrol run --help`, `arg[0]`
      // defaults to `--exe` unless `--arg0` is supplied, so tokens after `--` start at `arg[1]`.
      args.extend([
        "--exe".to_string(),
        "/bin/sh".to_string(),
        "--".to_string(),
        "-c".to_string(),
        script,
      ]);
    }
  }
  args
}

/// Builds `VBoxManage guestcontrol <vm> run ...` arguments to read the guest clipboard as Base64-encoded UTF-8.
pub fn build_get_clipboard_args(vm: &str, user: &str, password: &str, guest_os: GuestOs) -> Vec<String> {
  let mut args = guestcontrol_prefix(vm, user, password);
  match guest_os {
    GuestOs::Windows => {
      let script = "$ErrorActionPreference='Stop';$ProgressPreference='SilentlyContinue';$t=Get-Clipboard -Raw;if($null -eq $t -or $t.Length -eq 0){''}else{[Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($t))}";
      args.extend(windows_powershell_args(script));
    }
    GuestOs::Linux => {
      let script = "(if [ -n \"$WAYLAND_DISPLAY\" ] && command -v wl-paste >/dev/null 2>&1; then wl-paste -n; elif command -v xclip >/dev/null 2>&1; then DISPLAY=\"${DISPLAY:-:0}\" xclip -selection clipboard -o; elif command -v xsel >/dev/null 2>&1; then DISPLAY=\"${DISPLAY:-:0}\" xsel --clipboard --output; else exit 127; fi) | base64 | tr -d '\\r\\n'";
      args.extend([
        "--exe".to_string(),
        "/bin/sh".to_string(),
        "--".to_string(),
        "-c".to_string(),
        script.to_string(),
      ]);
    }
  }
  args
}

fn windows_powershell_args(script: &str) -> [String; 15] {
  // NOTICE: In VirtualBox 7.x `VBoxManage guestcontrol run --help`, `arg[0]`
  // defaults to `--exe` unless `--arg0` is supplied. Passing `powershell.exe`
  // after `--` would make it `arg[1]` and spawn a nested PowerShell that mangles `$` variables.
  // `-InputFormat None` prevents PowerShell 5.1 from blocking on redirected guestcontrol stdin.
  [
    "--exe".to_string(),
    r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe".to_string(),
    "--".to_string(),
    "-NoProfile".to_string(),
    "-NonInteractive".to_string(),
    "-WindowStyle".to_string(),
    "Hidden".to_string(),
    "-InputFormat".to_string(),
    "None".to_string(),
    "-OutputFormat".to_string(),
    "Text".to_string(),
    "-ExecutionPolicy".to_string(),
    "Bypass".to_string(),
    "-EncodedCommand".to_string(),
    encode_powershell_utf16le(script),
  ]
}

fn encode_powershell_utf16le(script: &str) -> String {
  let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
  base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Decodes Base64 UTF-8 stdout produced by [`build_get_clipboard_args`].
pub fn decode_clipboard_stdout(stdout: &str) -> DriverResult<String> {
  let trimmed: String = stdout.chars().filter(|ch| !ch.is_ascii_whitespace()).collect();
  if trimmed.is_empty() {
    return Ok(String::new());
  }
  let bytes = base64::engine::general_purpose::STANDARD.decode(&trimmed).map_err(|error| DriverError::Backend {
    message: format!("failed to decode VirtualBox guest clipboard base64 payload: {error}"),
  })?;
  String::from_utf8(bytes).map_err(|error| DriverError::Backend {
    message: format!("VirtualBox guest clipboard payload is not valid UTF-8: {error}"),
  })
}

fn guestcontrol_prefix(vm: &str, user: &str, password: &str) -> Vec<String> {
  vec![
    "guestcontrol".to_string(),
    vm.to_string(),
    "run".to_string(),
    "--username".to_string(),
    user.to_string(),
    "--password".to_string(),
    password.to_string(),
    "--timeout".to_string(),
    GUESTCONTROL_TIMEOUT_MS.to_string(),
    "--wait-stdout".to_string(),
    "--wait-stderr".to_string(),
  ]
}

#[cfg(test)]
mod tests {
  use super::*;

  fn decode_powershell_utf16le(encoded: &str) -> String {
    let bytes = base64::engine::general_purpose::STANDARD.decode(encoded).expect("valid base64");
    assert_eq!(bytes.len() % 2, 0);
    let units: Vec<u16> = bytes.chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect();
    String::from_utf16(&units).expect("valid utf-16le")
  }

  #[test]
  fn parses_showvminfo_machinereadable_fields() {
    let raw = r#"
name="win11"
ostype="Windows11_64"
VMState="running"
VideoMode="1920,1080,32"@0,0 1
"#;
    let info = parse_showvminfo(raw);
    assert_eq!(info.ostype.as_deref(), Some("Windows11_64"));
    assert_eq!(info.vm_state.as_deref(), Some("running"));
    assert_eq!(info.video_mode, Some((1920, 1080)));
  }

  // ROOT CAUSE:
  //
  // In VirtualBox 7.x `VBoxManage guestcontrol run --exe <path> -- <args...>`,
  // `arg[0]` defaults to `--exe` and tokens after `--` start at `arg[1]`.
  //
  // Before the fix, passing `powershell.exe` after `--` spawned a nested PowerShell
  // that expanded `$b` to empty and silently exited 0 while clearing the clipboard.
  // The fix passes PowerShell flags directly after `--` and uses UTF-16LE `-EncodedCommand`.
  #[test]
  fn builds_windows_guestcontrol_set_and_get_clipboard_commands() {
    let set_args = build_set_clipboard_args("win11", "alice", "pw", GuestOs::Windows, "你好 AUV");
    assert_eq!(
      &set_args[..7],
      [
        "guestcontrol",
        "win11",
        "run",
        "--username",
        "alice",
        "--password",
        "pw"
      ]
    );
    assert!(set_args.contains(&"--wait-stdout".to_string()));
    assert!(set_args.contains(&"--timeout".to_string()));
    let sep = set_args.iter().position(|arg| arg == "--").expect("-- separator");
    assert_eq!(set_args[sep + 1], "-NoProfile");
    assert_eq!(set_args[set_args.len() - 2], "-EncodedCommand");
    let script = decode_powershell_utf16le(set_args.last().expect("encoded command payload"));
    let encoded = base64::engine::general_purpose::STANDARD.encode("你好 AUV".as_bytes());
    assert!(script.contains("$ErrorActionPreference='Stop'"));
    assert!(script.contains(&encoded));
    assert!(script.contains("Set-Clipboard"));

    let get_args = build_get_clipboard_args("win11", "alice", "pw", GuestOs::Windows);
    let sep = get_args.iter().position(|arg| arg == "--").expect("-- separator");
    assert_eq!(get_args[sep + 1], "-NoProfile");
    assert_eq!(get_args[get_args.len() - 2], "-EncodedCommand");
    let get_script = decode_powershell_utf16le(get_args.last().unwrap());
    assert!(get_script.contains("Get-Clipboard -Raw"));
  }

  #[test]
  fn builds_linux_guestcontrol_set_and_get_clipboard_commands() {
    let set_args = build_set_clipboard_args("ubuntu", "bob", "pw", GuestOs::Linux, "hello");
    assert!(set_args.contains(&"/bin/sh".to_string()));
    let sep = set_args.iter().position(|arg| arg == "--").expect("-- separator");
    assert_eq!(set_args[sep + 1], "-c");
    assert!(set_args.last().unwrap().contains("xclip"));

    let get_args = build_get_clipboard_args("ubuntu", "bob", "pw", GuestOs::Linux);
    assert!(get_args.contains(&"/bin/sh".to_string()));
    let sep = get_args.iter().position(|arg| arg == "--").expect("-- separator");
    assert_eq!(get_args[sep + 1], "-c");
    assert!(get_args.last().unwrap().contains("base64"));
  }

  #[test]
  fn decodes_base64_clipboard_stdout_roundtrip() {
    let sample = "Line 1\r\n你好世界 🚀";
    let encoded = base64::engine::general_purpose::STANDARD.encode(sample.as_bytes());
    assert_eq!(decode_clipboard_stdout(&format!("{encoded}\r\n")).unwrap(), sample);
    assert_eq!(decode_clipboard_stdout("  \r\n").unwrap(), "");
  }
}
