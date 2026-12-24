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
  assert_eq!(tiled.toplevel_identifier, "14c125b7fb4b09b881ea6d4369811bf2");
  // rect (0, 22) below the title bar plus window_rect (2, 0) inside the border.
  assert_eq!(tiled.content, Rect::new(2.0, 22.0, 1276.0, 696.0));
  let floating = &views[1];
  assert_eq!(floating.toplevel_identifier, "7e50e2252e13dec0271fef17372c1528");
  assert_eq!(floating.content, Rect::new(440.0, 210.0, 400.0, 300.0));
}

#[test]
fn views_without_a_toplevel_identifier_are_skipped() {
  let tree = br#"{"type":"root","nodes":[{"type":"con","pid":7,"name":"old",
    "rect":{"x":0,"y":0,"width":10,"height":10},"window_rect":{"x":0,"y":0,"width":10,"height":10},
    "foreign_toplevel_identifier":null}]}"#;

  assert_eq!(parse_views(tree).unwrap(), Vec::new());
}

#[test]
fn a_malformed_reply_is_a_backend_error() {
  let error = parse_views(b"{\"nodes\": 3}").unwrap_err();

  assert!(error.to_string().contains("parse Sway GET_TREE reply"), "{error}");
}
