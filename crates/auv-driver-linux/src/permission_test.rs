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
  // xdg-desktop-portal exposes version=2 for backends that statically declare
  // RemoteDesktop even when the compositor (e.g. niri) reports AvailableDeviceTypes=0.
  //
  // Before the fix, probing checked only version and falsely reported RemoteDesktop as available.
  // The fix requires both keyboard (1) and pointer (2) bits to be advertised.
  assert_eq!(classify_remote_desktop(2, 0).available, PermissionStatus::Missing);
  assert_eq!(classify_remote_desktop(2, 1).available, PermissionStatus::Missing);
  assert_eq!(classify_remote_desktop(2, 2).available, PermissionStatus::Missing);
  assert_eq!(classify_remote_desktop(2, 3).available, PermissionStatus::Granted);
  assert_eq!(classify_remote_desktop(2, 7).available, PermissionStatus::Granted);
}
