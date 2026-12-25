use auv_driver_common::geometry::{CoordinateSpace, Rect};
use auv_driver_common::window::WindowRef;

use super::*;

fn window(title: Option<&str>) -> Window {
  Window {
    reference: WindowRef {
      id: ":1.42/org/a11y/atspi/accessible/7".to_string(),
    },
    title: title.map(str::to_string),
    app_name: None,
    application_id: None,
    // AT-SPI listings carry no pid; it comes from the AT-SPI bus.
    process_id: None,
    // An AT-SPI window on Wayland does not know its screen position.
    frame: Rect::new(0.0, 0.0, 400.0, 300.0),
    coordinate_space: CoordinateSpace::Screen,
    is_main: true,
    is_visible: true,
    state: Default::default(),
  }
}

fn view(pid: u32, title: &str, identifier: &str) -> SwayView {
  SwayView {
    pid,
    title: Some(title.to_string()),
    app_id: Some("ai.moeru.auv.fixture".to_string()),
    toplevel_identifier: identifier.to_string(),
    content: Rect::new(2.0, 22.0, 400.0, 300.0),
  }
}

#[test]
fn a_window_binds_to_the_view_of_its_process_with_its_title() {
  let views = [
    view(10, "Editor", "a"),
    view(20, "Editor", "b"),
    view(20, "Settings", "c"),
  ];

  assert_eq!(bind_view(&window(Some("Editor")), 20, &views).unwrap().toplevel_identifier, "b");
  assert_eq!(bind_view(&window(Some("Settings")), 20, &views).unwrap().toplevel_identifier, "c");
}

#[test]
fn an_untitled_window_binds_only_when_its_process_has_one_view() {
  let views = [
    view(10, "Editor", "a"),
    view(20, "Editor", "b"),
    view(20, "Settings", "c"),
  ];

  assert_eq!(bind_view(&window(None), 10, &views).unwrap().toplevel_identifier, "a");
  let error = bind_view(&window(Some("  ")), 20, &views).unwrap_err();
  assert!(matches!(error, DriverError::InvalidInput { .. }), "{error:?}");
}

// ROOT CAUSE:
//
// If one process shows two windows with the same title (a GTK application
// opened twice), pid and title name both views.
//
// Streaming either one could show the other window, so binding refuses.
#[test]
fn two_views_of_one_process_with_the_same_title_are_ambiguous() {
  let views = [view(20, "Editor", "b"), view(20, "Editor", "c")];

  let error = bind_view(&window(Some("Editor")), 20, &views).unwrap_err();

  assert!(matches!(error, DriverError::InvalidInput { .. }), "{error:?}");
  assert!(error.to_string().contains("cannot be told apart"), "{error}");
}

#[test]
fn a_title_mismatch_is_not_found_even_for_a_single_view() {
  // An AT-SPI "window" that is not a toplevel (a popup) must not bind to
  // the process's only view.
  let views = [view(20, "Editor", "b")];

  let error = bind_view(&window(Some("Color picker")), 20, &views).unwrap_err();

  assert!(matches!(error, DriverError::NotFound { .. }), "{error:?}");
  assert!(error.to_string().contains("\"Editor\""), "{error}");
}

#[test]
fn a_process_without_a_view_does_not_bind() {
  let views = [view(10, "Editor", "a")];

  assert!(matches!(bind_view(&window(Some("Editor")), 99, &views).unwrap_err(), DriverError::NotFound { .. }));
}

#[test]
fn only_a_sway_session_has_a_window_stream_route() {
  assert_eq!(
    sway_socket(Some("/run/user/1000/sway-ipc.sock".into()), Some("GNOME")).unwrap(),
    std::path::PathBuf::from("/run/user/1000/sway-ipc.sock")
  );

  let gnome = sway_socket(None, Some("ubuntu:GNOME")).unwrap_err();
  assert!(matches!(gnome, DriverError::Unsupported { .. }));
  assert!(gnome.to_string().contains("on GNOME"), "{gnome}");
  let kde = sway_socket(Some("".into()), Some("KDE")).unwrap_err();
  assert!(kde.to_string().contains("on KDE Plasma"), "{kde}");
  let other = sway_socket(None, Some("niri")).unwrap_err();
  assert!(other.to_string().contains("only Sway"), "{other}");
  assert!(sway_socket(None, None).is_err());
}
