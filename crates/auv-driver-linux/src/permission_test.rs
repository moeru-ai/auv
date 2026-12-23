use super::*;

#[test]
fn portal_probe_maps_to_shared_permission_probe() {
  let probe = LinuxPortalProbe {
    screencast: PortalInterfaceProbe {
      available: PermissionStatus::Granted,
      version: Some(6),
      details: None,
    },
    remote_desktop: PortalInterfaceProbe {
      available: PermissionStatus::Missing,
      version: None,
      details: None,
    },
    ..LinuxPortalProbe::default()
  };

  let shared = probe.as_permission_probe();

  // Interface presence never proves that a consent request was granted.
  assert_eq!(shared.screen_recording, PermissionStatus::Unknown);
  assert_eq!(shared.automation_to_system_events, PermissionStatus::Missing);
}

#[test]
fn portal_probe_keeps_input_unknown_when_wayland_virtual_input_is_available() {
  let probe = LinuxPortalProbe {
    remote_desktop: PortalInterfaceProbe {
      available: PermissionStatus::Missing,
      version: Some(2),
      details: None,
    },
    wayland_virtual_input: PortalInterfaceProbe {
      available: PermissionStatus::Granted,
      version: Some(2),
      details: None,
    },
    ..LinuxPortalProbe::default()
  };

  assert_eq!(probe.as_permission_probe().automation_to_system_events, PermissionStatus::Unknown);
}

#[test]
fn portal_probe_keeps_screen_recording_unknown_when_wlr_screencopy_is_available() {
  let probe = LinuxPortalProbe {
    screencast: PortalInterfaceProbe {
      available: PermissionStatus::Missing,
      version: None,
      details: None,
    },
    wayland_screencopy: PortalInterfaceProbe {
      available: PermissionStatus::Granted,
      version: Some(3),
      details: None,
    },
    ..LinuxPortalProbe::default()
  };

  assert_eq!(probe.as_permission_probe().screen_recording, PermissionStatus::Unknown);
}

#[test]
fn remote_desktop_requires_both_keyboard_and_pointer_device_bits() {
  // ROOT CAUSE:
  //
  // xdg-desktop-portal 会为静态声明了 RemoteDesktop 的后端暴露 version=2，
  // 即使底层合成器（如 niri）未实现该接口且 AvailableDeviceTypes 返回 0。
  //
  // Before the fix, 探测只看 version 导致误报 RemoteDesktop 可用。
  // The fix requires both keyboard (1) and pointer (2) bits to be advertised.
  assert_eq!(classify_remote_desktop(2, 0).available, PermissionStatus::Missing);
  assert_eq!(classify_remote_desktop(2, 1).available, PermissionStatus::Missing);
  assert_eq!(classify_remote_desktop(2, 2).available, PermissionStatus::Missing);
  assert_eq!(classify_remote_desktop(2, 3).available, PermissionStatus::Granted);
  assert_eq!(classify_remote_desktop(2, 7).available, PermissionStatus::Granted);
}
