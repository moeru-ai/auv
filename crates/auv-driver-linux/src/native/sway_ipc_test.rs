use auv_driver_common::error::DriverError;
use auv_driver_common::geometry::CoordinateSpace;
use auv_driver_common::window::WindowRef;

use super::*;

// Captured from `swaymsg -t get_tree` on Sway 1.12 (headless, 1280x720): one
// GTK4 process with a tiled and a floating window of the same title.
const TREE: &[u8] = include_bytes!("../../tests/fixtures/sway_get_tree.json");

#[test]
fn parses_tiled_and_floating_views_with_their_content_bounds() {
  let mut views = parse_views(TREE).unwrap();
  views.sort_by(|left, right| left.content.origin.x.total_cmp(&right.content.origin.x));

  assert_eq!(views.len(), 2, "{views:?}");
  let tiled = &views[0];
  assert_eq!(tiled.pid, 1056);
  assert_eq!(tiled.title.as_deref(), Some("AUV probe window"));
  assert_eq!(tiled.app_id.as_deref(), Some("ai.moeru.auv.probe"));
  assert_eq!(tiled.toplevel_identifier.as_deref(), Some("14c125b7fb4b09b881ea6d4369811bf2"));
  // rect (0, 22) below the title bar plus window_rect (2, 0) inside the border.
  assert_eq!(tiled.content, Rect::new(2.0, 22.0, 1276.0, 696.0));
  let floating = &views[1];
  assert_eq!(floating.toplevel_identifier.as_deref(), Some("7e50e2252e13dec0271fef17372c1528"));
  assert_eq!(floating.content, Rect::new(440.0, 210.0, 400.0, 300.0));
}

// ROOT CAUSE:
//
// Sway reports `foreign_toplevel_identifier` since 1.11, and views without it
// were dropped. No window could be placed on Sway 1.9 (Ubuntu 24.04) or 1.10
// (Debian 13), although both report the bounds.
#[test]
fn views_without_a_toplevel_identifier_keep_their_bounds() {
  // One view as Sway 1.9 reports it, reduced to the fields AUV reads.
  let tree = br#"{"type":"root","nodes":[{"type":"con","pid":7,"name":"Right window","app_id":"ai.moeru.auv.receiver","visible":false,
    "rect":{"x":640,"y":28,"width":640,"height":692},"window_rect":{"x":2,"y":0,"width":636,"height":690}}]}"#;

  let views = parse_views(tree).unwrap();

  assert_eq!(views.len(), 1);
  assert_eq!(views[0].content, Rect::new(642.0, 28.0, 636.0, 690.0));
  assert_eq!(views[0].toplevel_identifier, None);
  assert!(!views[0].visible);
}

#[test]
fn a_malformed_reply_is_a_backend_error() {
  let error = parse_views(b"{\"nodes\": 3}").unwrap_err();

  assert!(error.to_string().contains("parse Sway GET_TREE reply"), "{error}");
}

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
    toplevel_identifier: Some(identifier.to_string()),
    content: Rect::new(2.0, 22.0, 400.0, 300.0),
    visible: true,
  }
}

#[test]
fn a_window_binds_to_the_view_of_its_process_with_its_title() {
  let views = [
    view(10, "Editor", "a"),
    view(20, "Editor", "b"),
    view(20, "Settings", "c"),
  ];

  assert_eq!(bind_view(&window(Some("Editor")), 20, &views).unwrap().toplevel_identifier.as_deref(), Some("b"));
  assert_eq!(bind_view(&window(Some("Settings")), 20, &views).unwrap().toplevel_identifier.as_deref(), Some("c"));
}

#[test]
fn an_untitled_window_binds_only_when_its_process_has_one_view() {
  let views = [
    view(10, "Editor", "a"),
    view(20, "Editor", "b"),
    view(20, "Settings", "c"),
  ];

  assert_eq!(bind_view(&window(None), 10, &views).unwrap().toplevel_identifier.as_deref(), Some("a"));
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
