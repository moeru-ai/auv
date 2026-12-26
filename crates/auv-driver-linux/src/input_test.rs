use super::*;

#[test]
fn reserved_result_uses_shared_input_schema() {
  let result = reserved_input_result("not wired yet");

  assert_eq!(result.selected_path, InputDeliveryPath::Unsupported);
  assert_eq!(result.attempts.len(), 1);
}

#[test]
fn paste_text_returns_typed_input_action_result() {
  let _: fn(&Arc<Mutex<LinuxDriverSessionState>>, PasteTextOptions) -> DriverResult<InputActionResult> = paste_text;
}

#[test]
fn navigation_keys_use_xkb_keysyms() {
  assert_eq!(keysym::named_or_char("left").unwrap(), auv_driver_common::Keysym::Left.raw() as i32);
  assert_eq!(keysym::named_or_char("ArrowDown").unwrap(), auv_driver_common::Keysym::Down.raw() as i32);
  assert_eq!(keysym::named_or_char("page_up").unwrap(), auv_driver_common::Keysym::Page_Up.raw() as i32);
  assert_eq!(keysym::named_or_char("end").unwrap(), auv_driver_common::Keysym::End.raw() as i32);
}

#[test]
fn parses_function_key_shortcuts_for_desktop_commands() {
  // ROOT CAUSE:
  //
  // If a remote Linux workflow needed GNOME's Alt+F2 command launcher, the
  // input parser rejected F2 even though the portal accepts its standard
  // keysym. This made recovery impossible when SSH was unavailable.
  assert_eq!(
    parse_key_chord("alt+f2").expect("Alt+F2"),
    KeyChord {
      modifiers: vec![keysym::ALT_L],
      key: 0xffbf,
    }
  );
  assert!(parse_key_chord("f13").is_err());
}

#[test]
fn parses_modifier_only_keys_for_desktop_shell_commands() {
  // ROOT CAUSE:
  //
  // If a remote Linux workflow needed GNOME's Super-key overview, the input
  // parser accepted Super as a shortcut modifier but rejected it as a
  // standalone key. This left minimized windows unreachable when SSH and
  // app-specific activation were unavailable.
  assert_eq!(
    parse_key_chord("super").expect("Super"),
    KeyChord {
      modifiers: Vec::new(),
      key: keysym::SUPER_L,
    }
  );
}

#[test]
fn click_modifiers_map_to_standard_platform_keys() {
  assert_eq!(
    click_modifier_keysyms(auv_driver_common::ClickModifiers {
      shift: true,
      control: true,
      alt: true,
      meta: true
    }),
    [0xffe1, 0xffe3, 0xffe9, 0xffeb]
  );
  assert!(click_modifier_keysyms(Default::default()).is_empty());
}

// ROOT CAUSE: direct type_text used to resolve characters after emitting the
// replace shortcut and preceding characters. Reject the whole request before
// contacting a backend, using the same prepared plan as batch delivery.
// (Non-ASCII text now pastes instead; an ASCII control character still has
// no key.)
#[test]
fn direct_type_text_rejects_invalid_tail_before_opening_backend() {
  use auv_driver_common::Driver;
  let session = crate::LinuxDriver::new().open_local().unwrap();
  let error = session
    .input()
    .type_text(
      "prefix\u{7}",
      TypeTextOptions {
        replace_existing: true,
        ..Default::default()
      },
    )
    .unwrap_err();
  assert!(matches!(error, DriverError::InvalidInput { .. }));
  assert!(session.state.lock().unwrap().input_session.is_none());
}

#[test]
fn prepared_text_retains_replace_submit_and_per_character_timing() {
  let delay = Duration::from_millis(7);
  let plan = KeyboardPlan::type_text(
    "a!",
    TypeTextOptions {
      replace_existing: true,
      submit: TextSubmit::Return,
      inter_char_delay: delay,
      ..Default::default()
    },
  )
  .unwrap();
  let events = plan.steps.iter().map(|(chord, delay)| (chord.modifiers.as_slice(), chord.key, *delay)).collect::<Vec<_>>();
  assert_eq!(
    events,
    vec![
      (&[keysym::CONTROL_L][..], 'a' as i32, Duration::ZERO),
      (&[][..], keysym::BACKSPACE, Duration::ZERO),
      (&[][..], 'a' as i32, delay),
      (&[][..], '!' as i32, delay),
      (&[][..], keysym::RETURN, Duration::ZERO),
    ]
  );
  let paste = KeyboardPlan::paste_text(
    &PasteTextOptions {
      replace_existing: true,
      submit: TextSubmit::Return,
      ..Default::default()
    },
    false,
  );
  assert_eq!(
    paste.steps.iter().map(|(chord, _)| (chord.modifiers.as_slice(), chord.key)).collect::<Vec<_>>(),
    vec![
      (&[keysym::CONTROL_L][..], 'a' as i32),
      (&[keysym::CONTROL_L][..], 'v' as i32),
      (&[][..], keysym::RETURN),
    ]
  );
}

// ROOT CAUSE:
//
// If an agent spelled punctuation out (`ctrl+comma`), the Linux key parser
// failed with `invalid key comma` because a multi-character name had to be in
// the named-key table.
//
// The fix resolves spelled-out names through the shared key names.
#[test]
fn spelled_out_punctuation_resolves_to_its_character_keysym() {
  assert_eq!(keysym::named_or_char("comma").unwrap(), ',' as i32);
  assert_eq!(keysym::named_or_char("bracket_left").unwrap(), '[' as i32);
  assert_eq!(keysym::named_or_char("plus").unwrap(), '+' as i32);
  assert!(keysym::named_or_char("nope").is_err());
}

#[test]
fn shared_key_symbols_preserve_linux_named_key_behavior() {
  assert_eq!(keysym::named_or_char("enter").unwrap(), auv_driver_common::Keysym::Return.raw() as i32);
  assert_eq!(keysym::named_or_char("delete").unwrap(), auv_driver_common::Keysym::Delete.raw() as i32);
  assert_eq!(keysym::named_or_char("F12").unwrap(), auv_driver_common::Keysym::F12.raw() as i32);
  assert!(keysym::named_or_char("F13").is_err());
  assert!(keysym::named_or_char("forward_delete").is_err());
  assert!(keysym::named_or_char("play_pause").is_err());
}

// ROOT CAUSE:
//
// If input.pasteText targeted GNOME Terminal on Wayland, the driver sent
// Ctrl+V, which bash reads as quoted-insert, so the pasted command never
// appeared even though the clipboard was read.
//
// The fix sends Ctrl+Shift+V when the focused window is a terminal emulator.
#[test]
fn terminal_paste_uses_ctrl_shift_v() {
  let paste = KeyboardPlan::paste_text(&PasteTextOptions::default(), true);
  assert_eq!(
    paste.steps.iter().map(|(chord, _)| (chord.modifiers.as_slice(), chord.key)).collect::<Vec<_>>(),
    vec![(&[keysym::CONTROL_L, keysym::SHIFT_L][..], 'v' as i32)]
  );
  assert!(auv_driver_common::is_terminal_emulator("org.gnome.Terminal"));
  assert!(auv_driver_common::is_terminal_emulator("org.gnome.Console"));
  assert!(!auv_driver_common::is_terminal_emulator("org.gnome.TextEditor"));
}

// ROOT CAUSE:
//
// If typeText received non-ASCII text on Linux (CJK, accents), keysym typing
// failed with "only supports ASCII text" and nothing was typed. The fix pastes
// such text, keeping replace/submit/settle, and records the keysym attempt.
#[test]
fn non_ascii_text_is_typed_through_the_clipboard() {
  assert!(keysym_typeable("hello, world\n"));
  assert!(!keysym_typeable("中文 café"));
  let paste = paste_options_for_text(
    "中文",
    TypeTextOptions {
      replace_existing: true,
      submit: TextSubmit::Return,
      settle: Duration::from_millis(5),
      ..Default::default()
    },
  );
  assert_eq!(paste.text, "中文");
  assert!(paste.replace_existing);
  assert_eq!(paste.submit, TextSubmit::Return);
  assert_eq!(paste.settle, Duration::from_millis(5));
  let result = typed_through_paste(keyboard_result());
  assert!(!result.attempts[0].succeeded);
}

#[test]
fn click_result_records_the_waits_the_click_schedule_used() {
  let uinput = InputTiming::for_backend(InputBackend::Uinput);

  let with_modifiers = click_result(uinput, true);
  assert_eq!(
    with_modifiers.applied_timing,
    Some(AppliedInputTiming {
      pointer_settle_ms: 20,
      button_hold_ms: 34,
      modifier_settle_ms: 40,
    })
  );
  assert_eq!(with_modifiers.selected_path, pointer_result().selected_path);
  assert_eq!(with_modifiers.mouse_disturbance, DisturbanceLevel::Temporary);

  // Without modifiers the schedule has no modifier transition to settle after.
  let plain = click_result(uinput, false).applied_timing.expect("click timing");
  assert_eq!(plain.modifier_settle_ms, 0);

  let zero = click_result(InputTiming::ZERO, true).applied_timing.expect("click timing");
  assert_eq!(zero, AppliedInputTiming::default());
}

#[test]
fn actions_without_configurable_waits_report_no_timing() {
  assert_eq!(pointer_result().applied_timing, None);
  assert_eq!(keyboard_result().applied_timing, None);
}
