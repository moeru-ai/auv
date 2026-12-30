use super::*;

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
