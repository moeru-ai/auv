//! Out-of-band VirtualBox VM driver for AUV.
//!
//! Drives a running VirtualBox guest VM from the host via VirtualBox COM
//! (`VirtualBox.VirtualBox` / `IConsole`), `VBoxManage` CLI, and VirtualBox
//! Guest Additions (`guestcontrol`), while exposing the same typed session
//! capabilities as the native desktop drivers.

pub mod backend;
#[cfg(target_os = "windows")]
mod com_windows;
pub mod config;
pub mod guest;
pub mod scancode;
mod session;
pub mod vision;

pub use config::{ENV_VBOX_GUEST_OS, ENV_VBOX_GUEST_PASSWORD, ENV_VBOX_GUEST_USER, ENV_VBOX_VM, ENV_VBOXMANAGE, GuestOs, VboxConfig};
pub use session::{
  VBOX_DRIVER_ID, VboxAccessibilityApi, VboxApplicationApi, VboxClipboardApi, VboxDisplayApi, VboxDriver, VboxDriverSession, VboxInputApi,
  VboxVisionApi, VboxWindowApi, vbox_driver_descriptor,
};
