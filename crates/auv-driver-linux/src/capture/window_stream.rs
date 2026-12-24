//! Window capture streams: bind an AT-SPI window to the compositor toplevel
//! that shows it, then stream that toplevel.
//!
//! A portal ScreenCast window source cannot be used: the user picks it, and
//! its stream carries no window identity, so nothing proves it shows the
//! requested window. A stream is opened only where the compositor can name
//! the exact toplevel without a picker:
//!
//! - Sway: `GET_TREE` maps the window's client pid and title to the view's
//!   `foreign_toplevel_identifier`, and `ext-image-copy-capture-v1` captures
//!   that toplevel (`native::toplevel_capture`).
//! - GNOME, KDE and other compositors are `Unsupported`; the reasons are at
//!   [`sway_socket`].
#[cfg(target_os = "linux")]
use std::sync::Arc;

#[cfg(any(target_os = "linux", test))]
use auv_driver_common::DriverError;
#[cfg(target_os = "linux")]
use auv_driver_common::error::DriverResult;
#[cfg(any(target_os = "linux", test))]
use auv_driver_common::window::Window;
#[cfg(target_os = "linux")]
use auv_driver_common::{CaptureStream, FrameSink, StreamConfig};

#[cfg(any(target_os = "linux", test))]
use crate::error::{invalid_input, not_found};
#[cfg(any(target_os = "linux", test))]
use crate::native::sway_ipc::SwayView;

/// Opens a stream of `window`'s own content (see the module docs).
#[cfg(target_os = "linux")]
pub(crate) fn open_window_stream(window: &Window, config: StreamConfig, sink: Arc<dyn FrameSink>) -> DriverResult<Box<dyn CaptureStream>> {
  let socket = sway_socket(std::env::var_os("SWAYSOCK"), std::env::var("XDG_CURRENT_DESKTOP").ok().as_deref())?;
  let reference = crate::atspi::ObjectRef::decode(&window.reference.id)?;
  let pid = crate::atspi::process_id(&reference)?;
  let views = crate::native::sway_ipc::views(&socket)?;
  let view = bind_view(window, pid, &views)?;
  let target = crate::native::toplevel_capture::ToplevelTarget {
    identifier: view.toplevel_identifier.clone(),
    content: view.content,
    position: auv_driver_common::Position::in_window(&window.reference, auv_driver_common::WindowPoint::new(0.0, 0.0)),
  };
  crate::native::toplevel_capture::open(target, config, sink)
}

/// The Sway IPC socket of this session, given its `SWAYSOCK` and
/// `XDG_CURRENT_DESKTOP` (a colon-separated list such as `ubuntu:GNOME`), or
/// why this desktop cannot stream a window.
#[cfg(any(target_os = "linux", test))]
fn sway_socket(sway_socket: Option<std::ffi::OsString>, current_desktop: Option<&str>) -> Result<std::path::PathBuf, DriverError> {
  if let Some(socket) = sway_socket.filter(|socket| !socket.is_empty()) {
    return Ok(socket.into());
  }
  let desktops = current_desktop.unwrap_or_default().split(':').map(str::to_ascii_uppercase).collect::<Vec<_>>();
  Err(if desktops.iter().any(|desktop| desktop == "GNOME") {
    // TODO(linux-window-stream-mutter): `org.gnome.Mutter.ScreenCast`
    // `Session.RecordWindow` streams a window without a picker (what
    // gnome-remote-desktop uses) and its PipeWire node fits the portal
    // stream's consumer, but it takes a mutter window id. AT-SPI windows
    // carry none, and `org.gnome.Shell.Introspect.GetWindows`, which lists
    // them, answers only allow-listed callers. Revisit with an
    // owner-approved window id source and a GNOME session AUV may drive.
    DriverError::unsupported_with_recovery(
      "window capture stream on GNOME",
      "mutter streams a window only by its mutter window id, which AT-SPI windows do not carry; stream the window's display",
    )
  } else if desktops.iter().any(|desktop| desktop == "KDE") {
    // TODO(linux-window-stream-kwin): `zkde_screencast_unstable_v1`
    // `stream_window` takes a KWin window uuid; binding an AT-SPI window to
    // it needs KWin's window list over D-Bus scripting. Revisit with a KDE
    // host to verify it on.
    DriverError::unsupported_with_recovery(
      "window capture stream on KDE Plasma",
      "KWin streams a window only by its KWin window id, which AT-SPI windows do not carry; stream the window's display",
    )
  } else {
    // TODO(linux-window-stream-toplevel-binding): other wlroots-family
    // compositors (niri, Hyprland) can offer foreign toplevel capture
    // sources, but `ext_foreign_toplevel_handle_v1` reports only a title and
    // an app id, so an AT-SPI window cannot be bound to its handle exactly.
    // Add a route per compositor IPC that maps a client pid to a toplevel
    // identifier.
    DriverError::unsupported_with_recovery(
      "window capture stream on this Wayland compositor",
      "only Sway can name the toplevel of an AT-SPI window; stream the window's display",
    )
  })
}

/// The Sway view that shows `window`, whose AT-SPI connection belongs to
/// process `pid`: the view of that process, narrowed by exact title when the
/// window has one. A titled window must match a view's title even when the
/// process has one view, so an AT-SPI window that is not that toplevel never
/// binds to the process's main view. An untitled window binds only when its
/// process has exactly one view.
///
/// Geometry is never used: an AT-SPI window on Wayland does not know its
/// screen position, and similar geometry does not prove identity. Two views
/// of one process with the same title cannot be told apart and fail as
/// ambiguous instead of streaming either.
#[cfg(any(target_os = "linux", test))]
fn bind_view<'a>(window: &Window, pid: u32, views: &'a [SwayView]) -> auv_driver_common::error::DriverResult<&'a SwayView> {
  let of_process = views.iter().filter(|view| view.pid == pid).collect::<Vec<_>>();
  if of_process.is_empty() {
    return Err(not_found(format!("Sway view of process {pid} for window {}", window.reference.id)));
  }
  let title = window.title.as_deref().filter(|title| !title.trim().is_empty());
  let matching = match title {
    Some(title) => of_process.iter().copied().filter(|view| view.title.as_deref() == Some(title)).collect::<Vec<_>>(),
    None => of_process.clone(),
  };
  match matching.as_slice() {
    [view] => Ok(view),
    [] => Err(not_found(format!(
      "Sway view titled {:?} of process {pid}; its views are titled {:?}",
      title.unwrap_or_default(),
      of_process.iter().map(|view| view.title.as_deref().unwrap_or_default()).collect::<Vec<_>>()
    ))),
    several => Err(invalid_input(format!(
      "{} Sway views of process {pid} match window {} ({:?}); they cannot be told apart",
      several.len(),
      window.reference.id,
      title
    ))),
  }
}

#[cfg(test)]
#[path = "window_stream_test.rs"]
mod tests;
