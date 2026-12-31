use auv_driver_common::selector::{App, Window as SelectWindow};

use super::*;

#[test]
fn main_visible_picks_visible_window_without_requiring_main_flag() {
  let snapshot = observed_windows(vec![
    observed_window(1, 10, "com.example.music", "Music", "", 100, 80),
    observed_window(2, 10, "com.example.music", "Music", "Library", 300, 220),
  ]);
  let selector = SelectWindow::main_visible();

  let resolved = resolve_from_observed_windows(&snapshot, &selector).unwrap();

  assert_eq!(resolved.reference.id, "2");
}

#[test]
fn main_visible_owned_by_pid_picks_visible_window_for_owner() {
  let snapshot = observed_windows(vec![
    observed_window(1, 10, "com.example.music", "Music", "Search", 320, 240),
    observed_window(2, 20, "com.example.chat", "Chat", "Conversation", 640, 480),
  ]);
  let selector = SelectWindow::main_visible().owned_by(App::pid(10));

  let resolved = resolve_from_observed_windows(&snapshot, &selector).unwrap();

  assert_eq!(resolved.reference.id, "1");
}

#[test]
fn main_visible_owned_by_bundle_picks_visible_window_without_candidate_display_context() {
  let snapshot = observed_windows(vec![observed_window(
    307,
    15679,
    "com.netease.163music",
    "NetEaseMusic",
    "",
    1389,
    1050,
  )]);
  let selector = SelectWindow::main_visible().owned_by(App::id("com.netease.163music"));

  let resolved = resolve_from_observed_windows(&snapshot, &selector).unwrap();

  assert_eq!(resolved.reference.id, "307");
}

fn minimized_window(window_number: i64, title: &str) -> ObservedWindow {
  let mut window = observed_window(window_number, 10, "com.apple.TextEdit", "TextEdit", title, 800, 600);
  window.state.off_screen = true;
  window.state.minimized = Some(true);
  window
}

// `main_visible` runs the shared main-window cascade over a listing with AX
// state: a shown window beats a minimized one listed in front of it, and an
// application whose only window is minimized still resolves to it.
#[test]
fn main_visible_prefers_a_shown_window_and_falls_back_to_a_minimized_one() {
  let selector = SelectWindow::main_visible().owned_by(App::id("com.apple.TextEdit"));
  let shown = observed_window(2, 10, "com.apple.TextEdit", "TextEdit", "Shown", 400, 300);

  let both = observed_windows(vec![minimized_window(1, "Hidden"), shown]);
  assert_eq!(resolve_from_observed_windows(&both, &selector).unwrap().reference.id, "2");

  let only_minimized = observed_windows(vec![minimized_window(1, "Hidden")]);
  let resolved = resolve_from_observed_windows(&only_minimized, &selector).unwrap();
  assert_eq!(resolved.reference.id, "1");
  assert_eq!(resolved.state.is_minimized, Some(true));
}

// A menu bar extra or panel above the normal layer is listed in front of the
// app's windows; it is never chosen over a normal window, only when alone.
#[test]
fn main_visible_skips_surfaces_above_the_normal_layer() {
  let mut panel = observed_window(1, 10, "com.example.app", "App", "Panel", 900, 700);
  panel.layer = 3;
  let normal = observed_window(2, 10, "com.example.app", "App", "Document", 400, 300);
  let selector = SelectWindow::main_visible().owned_by(App::id("com.example.app"));

  assert_eq!(resolve_from_observed_windows(&observed_windows(vec![panel.clone(), normal]), &selector).unwrap().reference.id, "2");
  assert_eq!(resolve_from_observed_windows(&observed_windows(vec![panel]), &selector).unwrap().reference.id, "1");
}

#[test]
fn display_selector_matches_native_id_and_compat_display_ref() {
  let targets = vec![display_target(0, "100", "display_0", false)];

  let by_native = resolve_display_target(&targets, Some("100")).unwrap();
  let by_ref = resolve_display_target(&targets, Some("display_0")).unwrap();

  assert_eq!(by_native.display.id, "100");
  assert_eq!(by_ref.display.name.as_deref(), Some("display_0"));
}

#[test]
fn display_selector_defaults_to_primary_display() {
  let targets = vec![
    display_target(0, "100", "display_0", false),
    display_target(1, "200", "display_1", true),
  ];

  let resolved = resolve_display_target(&targets, None).unwrap();

  assert_eq!(resolved.display.id, "200");
}

#[test]
fn display_region_resolution_requires_contained_global_region() {
  let targets = vec![display_target(0, "100", "display_0", true)];

  let resolved = resolve_display_for_global_region(&targets, None, Rect::new(10.0, 20.0, 40.0, 50.0)).unwrap();
  let outside = resolve_display_for_global_region(&targets, None, Rect::new(10.0, 20.0, 2000.0, 50.0));

  assert_eq!(resolved.display.id, "100");
  assert!(matches!(outside, Err(DriverError::NotFound { .. })));
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires macOS 14+, an awake Retina display and Screen Recording permission"]
fn self_excluding_capture_honors_logical_resolution() {
  // Regression: this path accepted Logical but returned native Retina pixels.
  let session = MacosDriverSession::new();
  let native = session.display().capture_excluding_self(CaptureOptions::default()).unwrap();
  assert!(native.capture.scale_factor > 1.0, "this regression requires a Retina display");
  let logical = session
    .display()
    .capture_excluding_self(CaptureOptions {
      display: Some(native.display.id.clone()),
      resolution: CaptureResolution::Logical,
      ..CaptureOptions::default()
    })
    .unwrap();

  assert_eq!(logical.capture.image.width(), native.capture.bounds.size.width.round() as u32);
  assert_eq!(logical.capture.image.height(), native.capture.bounds.size.height.round() as u32);
  assert_eq!(logical.capture.scale_factor, 1.0);
  assert_eq!(logical.capture.bounds, native.capture.bounds);
  assert_eq!(logical.capture.origin, native.capture.origin);
  assert_eq!(logical.display, native.display);
  assert_eq!(logical.capture.backend, native.capture.backend);
  assert_eq!(logical.capture.fallback_reason, None);
}

fn observed_windows(windows: Vec<ObservedWindow>) -> ObservedWindowSnapshot {
  ObservedWindowSnapshot {
    frontmost_app_name: String::new(),
    frontmost_app_bundle_id: String::new(),
    frontmost_window_title: String::new(),
    observed_at: "test".to_string(),
    windows,
  }
}

fn observed_window(
  window_number: i64,
  owner_pid: i64,
  owner_bundle_id: &str,
  app_name: &str,
  title: &str,
  width: i64,
  height: i64,
) -> ObservedWindow {
  ObservedWindow {
    window_number,
    app_name: app_name.to_string(),
    owner_pid,
    owner_bundle_id: owner_bundle_id.to_string(),
    layer: 0,
    title: title.to_string(),
    bounds: ObservedRect {
      x: 0,
      y: 0,
      width,
      height,
    },
    state: Default::default(),
  }
}

fn display_target(index: usize, native_id: &str, display_ref: &str, is_primary: bool) -> MacosDisplayTarget {
  MacosDisplayTarget {
    index,
    display: Display {
      id: native_id.to_string(),
      name: Some(display_ref.to_string()),
      frame: Rect::new(0.0, 0.0, 1000.0, 800.0),
      coordinate_space: CoordinateSpace::Screen,
      scale_factor: 2.0,
      is_primary,
      is_builtin: Some(false),
    },
  }
}

mod no_steal_tests {
  use auv_driver_common::geometry::{ScreenPoint, WindowPoint};

  use super::super::*;

  fn sample_window() -> Window {
    Window {
      reference: WindowRef {
        id: "42".to_string(),
      },
      title: None,
      app_name: None,
      application_id: None,
      process_id: Some(123),
      frame: Rect::new(100.0, 200.0, 800.0, 600.0),
      coordinate_space: CoordinateSpace::Screen,
      is_main: true,
      is_visible: true,
      state: Default::default(),
    }
  }

  #[test]
  fn window_point_converts_to_screen_point() {
    let window = sample_window();

    let point = screen_point_for_window_point(&window, WindowPoint::new(25.0, 30.0));

    assert_eq!(point, ScreenPoint::new(125.0, 230.0));
  }

  #[test]
  fn screen_point_converts_to_window_point() {
    let window = sample_window();

    let point = window_point_for_screen_point(&window, ScreenPoint::new(125.0, 230.0));

    assert_eq!(point, WindowPoint::new(25.0, 30.0));
  }

  #[test]
  fn window_number_parses_native_window_id() {
    let window = sample_window();

    let number = window_number(&window).expect("window number");

    assert_eq!(number, 42);
  }

  #[test]
  fn window_number_rejects_missing_or_invalid_native_window_id() {
    let mut missing = sample_window();
    missing.reference.id.clear();
    let mut invalid = sample_window();
    invalid.reference.id = "not-a-window-number".to_string();

    assert!(matches!(window_number(&missing), Err(DriverError::InvalidInput { .. })));
    assert!(matches!(window_number(&invalid), Err(DriverError::InvalidInput { .. })));
  }

  #[test]
  fn window_pid_requires_owner_process_id() {
    let mut window = sample_window();
    window.process_id = None;

    assert!(matches!(window_pid(&window), Err(DriverError::InvalidInput { .. })));
  }

  #[test]
  fn click_parts_converts_click_count_and_interval() {
    assert_eq!(click_parts(&Click::Single).expect("single click"), (1, 0));
    assert_eq!(
      click_parts(&Click::Double {
        interval: Duration::from_millis(75),
      })
      .expect("double click"),
      (2, 75)
    );
    assert_eq!(
      click_parts(&Click::Repeated {
        count: 3,
        interval: Duration::from_millis(60),
      })
      .expect("triple click"),
      (3, 60)
    );
  }

  #[test]
  fn global_click_returns_typed_input_action_result() {
    let _: fn(
      &InputApi<'static>,
      Point,
      auv_driver_common::MouseButton,
      Click,
      auv_driver_common::ClickModifiers,
    ) -> DriverResult<InputActionResult> = InputApi::click_at;
  }

  #[test]
  fn paste_text_returns_typed_input_action_result() {
    let _: fn(&InputApi<'static>, PasteTextOptions) -> DriverResult<InputActionResult> = InputApi::paste_text;
  }

  #[test]
  fn type_text_parts_validate_submit_and_delay_without_delivery() {
    let parts = type_text_parts(TypeTextOptions {
      submit: TextSubmit::Return,
      inter_char_delay: Duration::from_millis(12),
      ..TypeTextOptions::default()
    })
    .expect("type text parts");

    assert_eq!(parts, (Some(36), 12));

    assert!(matches!(
      type_text_parts(TypeTextOptions {
        submit: TextSubmit::Search,
        ..TypeTextOptions::default()
      }),
      Err(DriverError::InvalidInput { .. })
    ));
    assert!(matches!(
      type_text_parts(TypeTextOptions {
        inter_char_delay: Duration::MAX,
        ..TypeTextOptions::default()
      }),
      Err(DriverError::InvalidInput { .. })
    ));
  }

  #[test]
  fn foreground_type_text_rejects_background_only_policy() {
    let error = type_text_foreground(
      "hello",
      TypeTextOptions {
        policy: InputPolicy::BackgroundOnly,
        ..TypeTextOptions::default()
      },
    )
    .expect_err("background-only foreground typing should be invalid");

    assert!(matches!(error, DriverError::InvalidInput { .. }));
  }

  #[test]
  fn special_key_code_supports_legacy_foreground_keys() {
    assert_eq!(special_key_code("return").expect("return"), 36);
    assert_eq!(special_key_code("enter").expect("enter"), 76);
    assert_eq!(special_key_code("tab").expect("tab"), 48);
    assert_eq!(special_key_code("backspace").expect("backspace"), 51);
    assert_eq!(special_key_code("esc").expect("esc"), 53);
    assert_eq!(special_key_code("space").expect("space"), 49);
  }

  #[test]
  fn permission_status_from_label_handles_native_labels() {
    assert_eq!(permission_status_from_label("granted"), PermissionStatus::Granted);
    assert_eq!(permission_status_from_label("missing"), PermissionStatus::Missing);
    assert_eq!(permission_status_from_label("timed_out"), PermissionStatus::Unknown);
    assert_eq!(permission_status_from_label("failed"), PermissionStatus::Unknown);
    assert_eq!(permission_status_from_label("new-native-status"), PermissionStatus::Unknown);
  }

  #[cfg(target_os = "macos")]
  #[test]
  fn empty_display_monitor_list_reports_permission_context() {
    let error = display_targets_from_monitors(&[]).expect_err("empty xcap monitor list should explain the likely permission boundary");

    match error {
      DriverError::PermissionDenied {
        permission,
        message,
        recovery,
      } => {
        assert_eq!(permission, "screen_recording");
        assert_eq!(message, None);
        assert!(recovery.as_deref().is_some_and(|message| message.contains("auv doctor --json")));
      }
      other => panic!("unexpected error: {other}"),
    }
  }

  // ROOT CAUSE:
  //
  // If an agent spelled punctuation out (`cmd+comma`, `ctrl+bracket_left`),
  // the macOS key parser failed with `invalid key "comma"` because only one
  // literal character reached the ANSI table.
  //
  // The fix resolves spelled-out names through the shared key names.
  #[test]
  fn spelled_out_punctuation_resolves_to_its_shortcut_character() {
    let keys = |keys: &[&str]| {
      parse_key_combination(&PressKeysOptions {
        keys: keys.iter().map(|key| key.to_string()).collect(),
        count: 1,
        ..Default::default()
      })
    };
    assert_eq!(keys(&["cmd", "comma"]).unwrap(), keys(&["cmd", ","]).unwrap());
    assert_eq!(keys(&["ctrl", "bracket_left"]).unwrap(), keys(&["ctrl", "["]).unwrap());
    assert_eq!(keys(&["cmd", "plus"]).unwrap(), keys(&["cmd", "+"]).unwrap());
    assert!(keys(&["cmd", "nope"]).is_err());
  }

  #[test]
  fn macos_virtual_key_code_covers_shortcut_characters() {
    assert_eq!(macos_virtual_key_code('a').expect("a"), 0);
    assert_eq!(macos_virtual_key_code('F').expect("F"), 3);
    assert_eq!(macos_virtual_key_code('0').expect("0"), 29);
    assert_eq!(macos_virtual_key_code('_').expect("_"), 27);
  }

  #[test]
  fn input_api_exposes_explicit_global_hid_scroll_method() {
    // NOTICE(compile-only-api-check): nested fn is type-checked but never called (no HID side effects).
    fn assert_api_compiles(session: MacosDriverSession) {
      let _ = session.input().scroll_global_hid(Point::new(20.0, 30.0), Scroll::new(0.0, -120.0), Duration::ZERO);
    }
    let _ = assert_api_compiles;
  }

  #[test]
  fn input_api_exposes_foreground_text_and_key_methods() {
    fn assert_api_compiles(session: MacosDriverSession) {
      let _ = session.input().type_text(
        "hello",
        TypeTextOptions {
          policy: InputPolicy::ForegroundPreferred,
          ..TypeTextOptions::default()
        },
      );
      let _ = session.input().press_key(KeyPressOptions {
        key: "return".to_string(),
        settle: Duration::ZERO,
      });
    }
    let _ = assert_api_compiles;
  }

  #[test]
  fn permission_api_exposes_probe_method() {
    fn assert_api_compiles(session: MacosDriverSession) {
      let _ = session.permission().probe();
    }
    let _ = assert_api_compiles;
  }

  #[test]
  fn scroll_attempt_candidates_background_preferred_keep_background_before_foreground() {
    let candidates = scroll_attempt_candidates(&ScrollOptions::default());

    assert_eq!(
      candidates,
      vec![
        ScrollDeliveryCandidate::AxScroll,
        ScrollDeliveryCandidate::WindowTargetedWheel,
        ScrollDeliveryCandidate::ForegroundHid,
      ]
    );
  }

  #[test]
  fn click_attempt_candidates_foreground_preferred_uses_foreground_hid_first() {
    // ROOT CAUSE:
    //
    // If a pid-targeted CGEvent was accepted by macOS but ignored by a
    // focus-sensitive host window such as QEMU, ForegroundPreferred stopped
    // because dispatch success was mistaken for guest-visible success.
    //
    // Before the fix, click always attempted WindowTargetedMouse first.
    // The fix makes the policy name literal and selects foreground HID first.
    let candidates = click_attempt_candidates(InputPolicy::ForegroundPreferred);

    assert_eq!(candidates, vec![InputDeliveryPath::ForegroundSystemEvents]);
  }

  #[test]
  fn foreground_activation_targets_bundleless_windows_by_pid() {
    let script = foreground_activation_script(&sample_window()).expect("foreground activation script");

    assert_eq!(script, "tell application \"System Events\" to set frontmost of first application process whose unix id is 123 to true");
  }

  #[test]
  fn scroll_delta_maps_later_content_to_negative_core_graphics_wheel() {
    // ROOT CAUSE:
    //
    // If a caller sent positive `delta_y` to mean "scroll down", macOS
    // forwarded it unchanged as CoreGraphics `wheel1`, which scrolls up.
    //
    // Before the fix, macOS used the CoreGraphics sign while Linux used the
    // opposite sign for the same `Scroll`.
    // The fix keeps `Scroll` positive toward later content on every platform.
    assert_eq!(core_graphics_wheel_pixels(Scroll::new(0.0, 120.0)), (-0.0, -120.0));
    assert_eq!(core_graphics_wheel_pixels(Scroll::new(-30.0, -45.5)), (30.0, 45.5));
  }

  #[test]
  fn scroll_attempt_candidates_foreground_preferred_uses_foreground_hid_first() {
    let candidates = scroll_attempt_candidates(&ScrollOptions {
      policy: InputPolicy::ForegroundPreferred,
      ..ScrollOptions::default()
    });

    assert_eq!(candidates, vec![ScrollDeliveryCandidate::ForegroundHid]);
  }

  #[test]
  fn scroll_attempt_candidates_background_only_drops_foreground_hid() {
    let candidates = scroll_attempt_candidates(&ScrollOptions {
      policy: InputPolicy::BackgroundOnly,
      ..ScrollOptions::default()
    });

    assert_eq!(
      candidates,
      vec![
        ScrollDeliveryCandidate::AxScroll,
        ScrollDeliveryCandidate::WindowTargetedWheel,
      ]
    );
  }

  #[test]
  fn prepare_for_input_rejects_unimplemented_focus_guard_without_activation() {
    let session = MacosDriverSession::new();
    let window = sample_window();
    let options = PrepareForInputOptions {
      activation: ActivationPolicy::NoChange,
      preserve_frontmost: false,
      install_focus_guard: true,
      settle: Duration::ZERO,
    };

    let result = session.window().prepare_for_input(&window, options);

    assert!(matches!(
      result,
      Err(DriverError::Unsupported {
        operation: "focus_guard",
        ..
      })
    ));
  }

  #[test]
  fn foreground_input_with_default_restore_options_is_unsupported() {
    let session = MacosDriverSession::new();
    let window = sample_window();
    let options = PrepareForInputOptions {
      activation: ActivationPolicy::Foreground {
        settle: Duration::ZERO,
      },
      ..PrepareForInputOptions::default()
    };

    let result = session.window().prepare_for_input(&window, options);

    assert!(matches!(
      result,
      Err(DriverError::Unsupported {
        operation: "foreground_restore",
        ..
      })
    ));
  }

  #[test]
  fn window_mutation_candidates_use_native_candidate_for_kind() {
    let candidates = window_mutation_candidates(&WindowMutationOptions::default());

    assert_eq!(
      candidates,
      vec![
        WindowMutationCandidate::AxWindowAttribute,
        WindowMutationCandidate::AxWindowAction,
      ]
    );
    let set_frame = WindowMutationKind::SetFrame {
      origin: Some(Point::new(10.0, 20.0)),
      size: None,
    };
    let set_state = WindowMutationKind::SetState {
      state: WindowStateTarget::Minimized,
    };
    assert!(candidate_supports_window_mutation(candidates[0], set_frame));
    assert!(!candidate_supports_window_mutation(candidates[1], set_frame));
    assert!(candidate_supports_window_mutation(candidates[1], set_state));
  }

  #[test]
  fn window_mutation_foreground_policy_is_explicit_deferred_candidate() {
    let candidates = window_mutation_candidates(&WindowMutationOptions {
      policy: WindowMutationPolicy::ForegroundPreferred,
      ..WindowMutationOptions::default()
    });

    assert_eq!(candidates, vec![WindowMutationCandidate::ForegroundSystemEvents]);
  }

  #[test]
  fn window_mutation_native_only_preserves_explicit_foreground_candidate() {
    let candidates = window_mutation_candidates(&WindowMutationOptions {
      policy: WindowMutationPolicy::NativeOnly,
      strategy: auv_driver_common::WindowMutationStrategy {
        candidates: vec![WindowMutationCandidate::ForegroundSystemEvents],
      },
      ..WindowMutationOptions::default()
    });

    assert_eq!(candidates, vec![WindowMutationCandidate::ForegroundSystemEvents]);
  }

  #[test]
  fn set_frame_requires_a_normal_window_and_names_the_recovery() {
    let minimized = WindowState {
      is_minimized: Some(true),
      ..WindowState::default()
    };
    let maximized = WindowState {
      is_minimized: Some(false),
      is_maximized: Some(true),
      ..WindowState::default()
    };

    let error = require_normal_window(&minimized, "set_frame").expect_err("minimized window must be refused");
    let DriverError::FailedPrecondition { recovery, .. } = error else {
      panic!("expected FailedPrecondition, got {error:?}");
    };
    assert_eq!(recovery.as_deref(), Some("call set_state(Normal) first"));
    // A maximized macOS window is only a frame, so it can be moved.
    require_normal_window(&maximized, "set_frame").expect("maximized window is movable");
    // A state the platform cannot tell does not block the call.
    require_normal_window(&WindowState::default(), "set_frame").expect("unknown state is not a precondition failure");
  }

  #[test]
  fn set_frame_corrective_pass_rewrites_only_the_unsettled_component() {
    // The app took the position but kept its old size.
    let current = Rect::new(100.0, 50.0, 800.0, 600.0);

    let pending = unsettled_frame_components(current, Some(Point::new(101.0, 50.0)), Some(Size::new(1024.0, 768.0)), 2.0);
    assert_eq!(
      pending,
      FrameComponents {
        origin: false,
        size: true,
      }
    );
    // A component the caller did not request never needs a write.
    assert!(unsettled_frame_components(current, None, Some(Size::new(800.0, 600.0)), 2.0).is_settled());
  }

  #[test]
  fn set_frame_refuses_windows_of_the_calling_process() {
    let mut window = sample_window();
    window.process_id = Some(std::process::id());

    let error = mutation_target(&window).expect_err("own-process window must be refused");

    assert!(matches!(error, DriverError::InvalidInput { .. }));
  }

  #[test]
  fn set_state_step_skips_states_the_window_is_already_in() {
    use crate::native::window::DecodedWindowMutationKind::{Minimize, Unminimize};
    let normal = WindowState {
      is_minimized: Some(false),
      ..WindowState::default()
    };
    let minimized = WindowState {
      is_minimized: Some(true),
      ..WindowState::default()
    };

    assert_eq!(window_state_step(&normal, WindowStateTarget::Normal).unwrap(), None);
    assert_eq!(window_state_step(&normal, WindowStateTarget::Minimized).unwrap(), Some(Minimize));
    assert_eq!(window_state_step(&minimized, WindowStateTarget::Minimized).unwrap(), None);
    // Maximizing a minimized window unminimizes it before the frame write.
    assert_eq!(window_state_step(&minimized, WindowStateTarget::Maximized).unwrap(), Some(Unminimize));
  }

  #[test]
  fn set_state_normal_restores_only_a_recorded_frame() {
    let maximized = WindowState {
      is_maximized: Some(true),
      ..WindowState::default()
    };
    let recorded = Rect::new(200.0, 200.0, 600.0, 400.0);

    assert_eq!(normal_frame(&maximized, Some(recorded)), NormalFrame::Restore(recorded));
    // Maximized by hand or before a Runner restart: the frame stays.
    assert_eq!(normal_frame(&maximized, None), NormalFrame::Unrecorded);
    assert_eq!(normal_frame(&WindowState::default(), Some(recorded)), NormalFrame::Keep);
  }

  fn display(bounds: ObservedRect, visible_bounds: ObservedRect) -> ObservedDisplay {
    ObservedDisplay {
      display_id: 1,
      is_main: false,
      is_built_in: false,
      pixel_width: bounds.width * 2,
      pixel_height: bounds.height * 2,
      bounds,
      visible_bounds,
      scale_factor: 2.0,
    }
  }

  fn rect(x: i64, y: i64, width: i64, height: i64) -> ObservedRect {
    ObservedRect {
      x,
      y,
      width,
      height,
    }
  }

  /// The owner's layout: a main display with a 30 pt menu bar and a display
  /// below it with no menu bar (global CG coordinates).
  fn stacked_displays() -> Vec<ObservedDisplay> {
    vec![
      display(rect(0, 0, 3008, 1692), rect(0, 30, 3008, 1662)),
      display(rect(0, 1692, 3008, 1692), rect(0, 1692, 3008, 1692)),
    ]
  }

  #[test]
  fn maximized_frame_is_the_visible_frame_of_the_display_under_the_center() {
    let displays = stacked_displays();

    // Mostly on the lower display, center too.
    assert_eq!(maximized_frame(Rect::new(100.0, 1600.0, 600.0, 400.0), &displays), Some(Rect::new(0.0, 1692.0, 3008.0, 1692.0)));
    // Center off every display: the largest overlap wins.
    assert_eq!(maximized_frame(Rect::new(-500.0, 1600.0, 600.0, 400.0), &displays), Some(Rect::new(0.0, 1692.0, 3008.0, 1692.0)));
    assert_eq!(maximized_frame(Rect::new(-900.0, 100.0, 600.0, 400.0), &displays), None);
  }

  #[test]
  fn listing_marks_a_window_that_fills_its_display_visible_frame_as_maximized() {
    // ROOT CAUSE:
    //
    // TextEdit's green-button zoom on the lower display gave `0,1722
    // 3008x1662`, which left a 30 pt menu-bar gap that display does not have,
    // so the window read as not maximized and `set_state(Normal)` did nothing.
    //
    // The listing now reads maximized against the window's own display, the
    // frame `set_state(Maximized)` writes, or against the frame an AUV
    // maximize settled at. TextEdit constrains an AX frame write the same way.
    let constrained = rect(0, 1722, 3008, 1662);
    let mut snapshot = super::observed_windows(vec![
      super::observed_window(1, 10, "com.apple.TextEdit", "TextEdit", "Filled", 0, 0),
      super::observed_window(2, 10, "com.apple.TextEdit", "TextEdit", "Zoomed by hand", 0, 0),
      super::observed_window(3, 10, "com.apple.TextEdit", "TextEdit", "Maximized by AUV", 0, 0),
    ]);
    snapshot.windows[0].bounds = rect(0, 1692, 3008, 1692);
    snapshot.windows[1].bounds = constrained.clone();
    snapshot.windows[2].bounds = constrained.clone();
    let recorded = std::collections::HashMap::from([(
      "3".to_string(),
      MaximizedFrames {
        normal: Rect::new(200.0, 1900.0, 600.0, 400.0),
        maximized: rect_from_observed(&constrained),
      },
    )]);

    let windows = listed_windows(&snapshot, &stacked_displays(), &recorded);

    let maximized = windows.iter().map(|window| window.state.is_maximized).collect::<Vec<_>>();
    assert_eq!(maximized, vec![Some(true), Some(false), Some(true)]);
  }

  #[test]
  fn set_state_verification_rejects_failed_minimize() {
    let after = WindowState {
      is_minimized: Some(false),
      ..WindowState::default()
    };

    let error = verify_window_state(WindowStateTarget::Minimized, &after).expect_err("failed minimize should fail verification");

    assert!(error.to_string().contains("not minimized"));
  }

  #[test]
  fn listing_orders_on_screen_windows_and_marks_minimized_ones() {
    let mut minimized = super::observed_window(3, 10, "com.apple.TextEdit", "TextEdit", "Notes", 500, 400);
    minimized.state = crate::types::ObservedWindowState {
      off_screen: true,
      minimized: Some(true),
      fullscreen: Some(false),
      focused: Some(false),
    };
    let snapshot = super::observed_windows(vec![
      super::observed_window(1, 10, "com.apple.TextEdit", "TextEdit", "Front", 1000, 760),
      minimized,
      super::observed_window(2, 20, "com.apple.Notes", "Notes", "Back", 300, 200),
    ]);
    // The first window fills the visible area of a display whose Dock takes
    // the bottom 40 pt.
    let windows = listed_windows(&snapshot, &[display(rect(0, 0, 1000, 800), rect(0, 0, 1000, 760))], &Default::default());

    let stack = windows.iter().map(|window| window.state.stack_index).collect::<Vec<_>>();
    assert_eq!(stack, vec![Some(0), None, Some(1)]);
    assert_eq!(windows[0].state.is_maximized, Some(true));
    assert_eq!(windows[2].state.is_maximized, Some(false));
    assert_eq!(windows[1].state.is_minimized, Some(true));
    assert!(!windows[1].is_visible);
    // An on-screen window is known not to be minimized without AX.
    assert_eq!(windows[2].state.is_minimized, Some(false));
  }

  #[test]
  fn window_mutation_failure_preserves_attempt_messages() {
    let error = window_mutation_failure(vec![
      WindowMutationAttempt::failure(WindowMutationPath::AxWindowAttribute, "stale window"),
      WindowMutationAttempt::failure(WindowMutationPath::ForegroundSystemEvents, "foreground fallback deferred"),
    ]);

    let message = error.to_string();
    assert!(message.contains("stale window"));
    assert!(message.contains("foreground fallback deferred"));
  }
}

#[test]
fn targeted_keyboard_rejects_invalid_key_before_window_activation() {
  let session = MacosDriverSession::new();
  let window = resolve_from_observed_windows(
    &observed_windows(vec![observed_window(
      999999,
      999999,
      "com.invalid",
      "Invalid",
      "",
      100,
      100,
    )]),
    &SelectWindow::main_visible(),
  )
  .unwrap();
  let error = session
    .input()
    .input_keyboard(
      &auv_driver_common::InputTarget::Window(window),
      vec![auv_driver_common::KeyboardInput::PressKeys {
        policy: InputPolicy::ForegroundPreferred,
        options: PressKeysOptions {
          keys: vec!["cmd".into(), "invalid".into()],
          ..Default::default()
        },
      }],
      false,
    )
    .unwrap_err();
  assert!(matches!(error.cause, DriverError::InvalidInput { .. }), "{error}");
}

// ROOT CAUSE:
//
// A missing application survived the app-filtered retry as a String error,
// which WindowApi mapped to Backend. Callers need NotFound to distinguish a
// stale target from a failed platform service.
#[test]
#[ignore = "requires a live macOS WindowServer"]
fn missing_application_keyboard_target_is_not_found() {
  let session = MacosDriverSession::new();
  let error = session.window().resolve(SelectWindow::main_visible().owned_by(App::id("ai.moeru.auv.nonexistent-input-test"))).unwrap_err();
  assert!(matches!(error, DriverError::NotFound { .. }), "{error}");
}

// The window snapshot cannot separate a bundle that is not running from one
// that is running without a visible window. The error must say which was
// observed, because the recovery differs: launch the application, or bring
// back one of its windows. Only a live probe can answer this, hence the gate.
#[test]
#[ignore = "requires a live macOS WindowServer"]
fn unresolved_bundle_that_is_not_running_says_so() {
  let session = MacosDriverSession::new();
  let error = session.window().resolve(SelectWindow::main_visible().owned_by(App::id("ai.moeru.auv.nonexistent-window-test"))).unwrap_err();
  match error {
    DriverError::NotFound { target } => assert!(target.contains("(not running)"), "{target}"),
    other => panic!("expected NotFound, got {other}"),
  }
}

// Application targets need no AX window. Background delivery must leave
// foreground ownership unchanged and must not be rejected as foreground-only.
#[test]
#[ignore = "requires a running NetEaseMusic application and macOS Accessibility"]
fn background_keyboard_delivery_does_not_activate() {
  let session = MacosDriverSession::new();
  let before = crate::native::window::list_windows(ListWindowsOptions::all_visible(1)).unwrap().frontmost_app_bundle_id;
  for policy in [
    InputPolicy::BackgroundOnly,
    InputPolicy::BackgroundPreferred,
  ] {
    let action = session
      .input()
      .input_keyboard(
        &auv_driver_common::InputTarget::Application {
          id: "com.netease.163music".into(),
        },
        vec![auv_driver_common::KeyboardInput::PressKeys {
          policy,
          options: PressKeysOptions {
            keys: vec!["Escape".into()],
            ..Default::default()
          },
        }],
        false,
      )
      .unwrap()
      .unwrap()
      .remove(0);
    assert_eq!(action.focus_disturbance, DisturbanceLevel::None);
    assert!(!action.verified);
  }
  let after = crate::native::window::list_windows(ListWindowsOptions::all_visible(1)).unwrap().frontmost_app_bundle_id;
  assert_eq!(before, after);
}

// ROOT CAUSE: foreground preparation only activated the owner, so a stale
// window id could pass preparation and leave a different window receiving input.
#[test]
#[ignore = "requires a live macOS WindowServer"]
fn foreground_preparation_rejects_stale_window() {
  let session = MacosDriverSession::new();
  let mut window = session.window().resolve(SelectWindow::main_visible().owned_by(App::id("com.netease.163music"))).unwrap();
  window.reference.id = "999999999".into();
  session
    .window()
    .prepare_for_input(&window, foreground_prepare_options(Duration::ZERO))
    .expect_err("a stale window must fail before foreground preparation succeeds");
  session
    .window()
    .type_text(
      &window,
      "must not reach clipboard",
      TypeTextOptions {
        policy: InputPolicy::ForegroundPreferred,
        allow_clipboard_fallback: true,
        ..Default::default()
      },
    )
    .expect_err("preparation failure must also stop explicitly enabled clipboard fallback");
}

#[test]
fn zero_window_id_cannot_become_application_scope() {
  let session = MacosDriverSession::new();
  let window = resolve_from_observed_windows(
    &observed_windows(vec![observed_window(
      0,
      999999,
      "com.invalid",
      "Invalid",
      "",
      100,
      100,
    )]),
    &SelectWindow::main_visible(),
  )
  .unwrap();
  let error = session
    .window()
    .type_text(
      &window,
      "",
      TypeTextOptions {
        policy: InputPolicy::ForegroundPreferred,
        ..Default::default()
      },
    )
    .unwrap_err();
  assert!(matches!(error, DriverError::InvalidInput { .. }), "{error}");
  let error = session
    .input()
    .prepare_for_input(&auv_driver_common::InputTarget::Window(window), foreground_prepare_options(Duration::ZERO))
    .unwrap_err();
  assert!(matches!(error, DriverError::InvalidInput { .. }), "{error}");
}

// ROOT CAUSE:
// A multi-action request must validate its tail before activation or delivery.
// Otherwise a bad later key can leave a partially executed workflow.
#[test]
fn keyboard_sequence_validates_later_keys_before_resolving_target() {
  let session = MacosDriverSession::new();
  let error = session
    .input()
    .input_keyboard(
      &auv_driver_common::InputTarget::Application {
        id: "ai.moeru.auv.nonexistent-keyboard-test".into(),
      },
      vec![
        auv_driver_common::KeyboardInput::PressKeys {
          options: auv_driver_common::PressKeysOptions {
            keys: vec!["a".into()],
            ..Default::default()
          },
          policy: InputPolicy::ForegroundPreferred,
        },
        auv_driver_common::KeyboardInput::PressKeys {
          options: auv_driver_common::PressKeysOptions {
            keys: vec!["not-a-key".into()],
            ..Default::default()
          },
          policy: InputPolicy::ForegroundPreferred,
        },
      ],
      false,
    )
    .unwrap_err();
  assert!(matches!(error.cause, DriverError::InvalidInput { .. }));
  assert_eq!(error.progress.action_index, 1);
  assert_eq!(error.progress.completed_presses, 0);
  assert!(error.progress.completed.is_empty());
}

#[test]
fn keyboard_combinations_repeat_in_order_and_keep_special_keys_with_modifiers() {
  use crate::native::input::tests::with_combination_recorder;
  let session = MacosDriverSession::new();
  let (result, recorder) = with_combination_recorder(None, || {
    session.input().input_keyboard(
      &InputTarget::Foreground,
      vec![
        KeyboardInput::PressKeys {
          policy: InputPolicy::ForegroundPreferred,
          options: PressKeysOptions {
            keys: vec!["cmd".into(), "return".into()],
            count: 2,
            interval: Duration::from_millis(1),
            ..Default::default()
          },
        },
        KeyboardInput::PressKeys {
          policy: InputPolicy::ForegroundPreferred,
          options: PressKeysOptions {
            keys: vec!["a".into(), "s".into(), "d".into()],
            count: 3,
            interval: Duration::from_millis(1),
            ..Default::default()
          },
        },
      ],
      false,
    )
  });
  let actions = result.unwrap().unwrap();
  assert_eq!(
    recorder.calls,
    vec![
      (None, vec![55, 36]),
      (None, vec![55, 36]),
      (None, vec![0, 1, 2]),
      (None, vec![0, 1, 2]),
      (None, vec![0, 1, 2]),
    ]
  );
  assert_eq!(actions.len(), 2);
  assert_eq!(actions[0].attempts.len(), 2);
  assert_eq!(actions[1].attempts.len(), 3);
  assert!(actions.iter().all(|action| action.attempts.iter().all(|attempt| attempt.succeeded) && !action.verified));
}

#[test]
fn held_keyboard_combination_posts_ordered_transitions_and_modifier_flags() {
  use crate::native::input::tests::with_transition_recorder;
  let session = MacosDriverSession::new();
  let (result, recorder) = with_transition_recorder(|| {
    let mut hold = session.input().key_down(
      &InputTarget::Foreground,
      vec!["cmd".into(), "shift".into(), "a".into()],
      InputPolicy::ForegroundPreferred,
      Duration::from_secs(1),
    )?;
    hold.release()
  });
  assert!(!result.unwrap().verified);
  assert_eq!(
    recorder.calls,
    vec![
      (None, 55, true, 1 << 20),
      (None, 56, true, (1 << 20) | (1 << 17)),
      (None, 0, true, (1 << 20) | (1 << 17)),
      (None, 0, false, (1 << 20) | (1 << 17)),
      (None, 56, false, 1 << 20),
      (None, 55, false, 0),
    ]
  );
}

// ROOT CAUSE:
// Restarting the whole request after a later failed repetition duplicates input.
// The result must retain completed actions, completed repetitions, and the cause.
#[test]
fn keyboard_sequence_stops_at_native_failure_and_keeps_partial_progress() {
  use crate::native::input::tests::with_combination_recorder;
  let session = MacosDriverSession::new();
  let (result, recorder) = with_combination_recorder(Some(2), || {
    session.input().input_keyboard(
      &InputTarget::Foreground,
      vec![
        KeyboardInput::PressKeys {
          policy: InputPolicy::ForegroundPreferred,
          options: PressKeysOptions {
            keys: vec!["a".into()],
            ..Default::default()
          },
        },
        KeyboardInput::PressKeys {
          policy: InputPolicy::ForegroundPreferred,
          options: PressKeysOptions {
            keys: vec!["b".into()],
            count: 3,
            interval: Duration::from_millis(1),
            ..Default::default()
          },
        },
        KeyboardInput::PressKeys {
          policy: InputPolicy::ForegroundPreferred,
          options: PressKeysOptions {
            keys: vec!["c".into()],
            ..Default::default()
          },
        },
      ],
      false,
    )
  });
  let error = result.unwrap_err();
  assert!(matches!(error.cause, DriverError::Backend { .. }));
  assert_eq!(error.progress.action_index, 1);
  assert_eq!(error.progress.completed.len(), 1);
  assert_eq!(error.progress.completed_presses, 1);
  assert!(error.progress.completed[0].attempts[0].succeeded);
  assert_eq!(recorder.calls, vec![(None, vec![0]), (None, vec![11]), (None, vec![11])]);
}

#[test]
fn keyboard_dry_run_does_not_post_or_wait_for_repetitions() {
  use crate::native::input::tests::with_combination_recorder;
  let session = MacosDriverSession::new();
  let (result, recorder) = with_combination_recorder(None, || {
    session.input().press_keys(
      &InputTarget::Foreground,
      PressKeysOptions {
        keys: vec!["cmd".into(), "shift".into(), "p".into()],
        count: 3,
        interval: Duration::from_secs(3600),
        settle: Duration::from_secs(3600),
      },
      InputPolicy::ForegroundPreferred,
      true,
    )
  });
  assert!(result.unwrap().is_none());
  assert!(recorder.calls.is_empty());
}

#[test]
fn keyboard_combination_rejects_duplicate_aliases_and_invalid_repeat_counts() {
  let session = MacosDriverSession::new();
  for options in [
    PressKeysOptions {
      keys: vec!["cmd".into(), "command".into(), "a".into()],
      ..Default::default()
    },
    PressKeysOptions {
      keys: vec!["a".into()],
      count: 0,
      ..Default::default()
    },
    PressKeysOptions {
      keys: vec!["a".into()],
      count: 256,
      interval: Duration::from_millis(1),
      ..Default::default()
    },
    PressKeysOptions::default(),
  ] {
    let error = session.input().press_keys(&InputTarget::Foreground, options, InputPolicy::ForegroundPreferred, true).unwrap_err();
    assert!(matches!(error.cause, DriverError::InvalidInput { .. }));
    assert!(error.progress.completed.is_empty());
  }
}

#[test]
fn keyboard_combination_accepts_navigation_and_function_keys_with_modifiers() {
  use crate::native::input::tests::with_combination_recorder;
  let session = MacosDriverSession::new();
  let (result, recorder) = with_combination_recorder(None, || {
    session.input().press_keys(
      &InputTarget::Foreground,
      PressKeysOptions {
        keys: vec!["ctrl".into(), "arrowleft".into(), "f12".into()],
        ..Default::default()
      },
      InputPolicy::ForegroundPreferred,
      false,
    )
  });
  result.unwrap();
  assert_eq!(recorder.calls, vec![(None, vec![59, 123, 111])]);
}

fn process_is_alive(pid: u32) -> bool {
  pid != 0 && Command::new("/bin/kill").args(["-0", &pid.to_string()]).status().is_ok_and(|status| status.success())
}

// https://github.com/moeru-ai/auv/pull/177
// Exercise the real validate -> System Events activation -> focus confirmation
// chain against the running AppKit fixture, without posting input events.
#[test]
#[ignore = "requires the keyboard AppKit fixture and Accessibility permission"]
fn repeated_preparation_keeps_running_fixture_identity() {
  let session = MacosDriverSession::new();
  let target = InputTarget::Application {
    id: "ai.moeru.auv.keyboard-validation-fixture".into(),
  };
  let (pid, _) = resolve_input_target(&target).unwrap();
  for iteration in 0..30 {
    let result = session.input().prepare_for_input(&target, foreground_prepare_options(Duration::ZERO));
    assert!(
      result.is_ok(),
      "preparation {iteration}: {result:?}; original process alive: {}; fresh recipient: {:?}",
      process_is_alive(pid as u32),
      resolve_input_target(&target)
    );
  }
}

// https://github.com/moeru-ai/auv/pull/177
#[test]
fn legacy_key_entry_preserves_modifier_order_and_supports_named_keys() {
  use crate::native::input::tests::with_combination_recorder;
  let session = MacosDriverSession::new();
  let (result, recorded) = with_combination_recorder(None, || {
    session.input().press_key(KeyPressOptions {
      key: "cmd+shift+p".into(),
      ..Default::default()
    })?;
    session.input().press_key(KeyPressOptions {
      key: "cmd+return".into(),
      ..Default::default()
    })
  });
  assert!(result.is_ok(), "{result:?}");
  assert_eq!(recorded.calls, vec![(None, vec![55, 56, 35]), (None, vec![55, 36])]);
}

// https://github.com/moeru-ai/auv/pull/177
// ROOT CAUSE:
// Workspace entries can outlive a process until AppKit updates its snapshot.
// Warming the lookup before terminating our child checks kernel liveness too.
#[test]
#[ignore = "requires AUV_KEYBOARD_FIXTURE_EXECUTABLE and no other fixture instance"]
fn preparation_rejects_exited_application_and_resolves_restarted_instance() {
  struct Fixture(std::process::Child, std::path::PathBuf);
  impl Drop for Fixture {
    fn drop(&mut self) {
      let _ = self.0.kill();
      let _ = self.0.wait();
      let _ = std::fs::remove_file(&self.1);
    }
  }
  let executable = std::env::var_os("AUV_KEYBOARD_FIXTURE_EXECUTABLE").expect("fixture executable");
  let output = std::env::temp_dir().join(format!("auv-keyboard-exit-{}.json", std::process::id()));
  let _ = std::fs::remove_file(&output);
  let mut fixture = Fixture(Command::new(&executable).arg(&output).spawn().unwrap(), output);
  let session = MacosDriverSession::new();
  let target = InputTarget::Application {
    id: "ai.moeru.auv.keyboard-validation-fixture".into(),
  };
  for generation in 0..2 {
    if generation > 0 {
      std::fs::remove_file(&fixture.1).unwrap();
      fixture.0 = Command::new(&executable).arg(&fixture.1).spawn().unwrap();
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !fixture.1.exists() {
      assert!(std::time::Instant::now() < deadline, "fixture did not publish ready state");
      assert!(fixture.0.try_wait().unwrap().is_none(), "fixture exited before ready");
      thread::sleep(Duration::from_millis(10));
    }
    let recipient = resolve_input_target(&target).unwrap();
    assert_eq!(recipient.0, i64::from(fixture.0.id()), "must resolve the new instance, not a cached PID");
    for _ in 0..10 {
      session.input().prepare_for_input(&target, foreground_prepare_options(Duration::ZERO)).unwrap();
    }
    fixture.0.kill().unwrap();
    fixture.0.wait().unwrap();
    let error = session.input().prepare_for_input(&target, foreground_prepare_options(Duration::ZERO)).unwrap_err();
    assert!(matches!(error, DriverError::NotFound { .. }), "{error}");
  }
}

#[test]
fn shared_key_symbols_preserve_macos_named_key_behavior() {
  assert_eq!(special_key_code("return").unwrap(), 36);
  assert_eq!(special_key_code("enter").unwrap(), 76);
  assert_eq!(special_key_code("delete").unwrap(), 51);
  assert_eq!(special_key_code("forward_delete").unwrap(), 117);
  assert_eq!(special_key_code("f20").unwrap(), 90);
  assert!(special_key_code("f01").is_err());
  assert!(special_key_code("back").is_err());
  assert!(special_key_code("insert").is_err());
}

// ROOT CAUSE:
//
// If Mission Control showed the target window, ScreenCaptureKit captured it
// at its shrunk frame (955x558 pt for a 1644x960 pt window) and the driver
// derived `scale_factor` from the resolved frame instead, returning a black
// image with scale 1.17.
//
// The fix compares the captured frame with the resolved one, and asks the
// application (AX) whether a mismatch is a real resize.
#[cfg(target_os = "macos")]
#[test]
fn captured_frame_is_transformed_while_the_application_keeps_its_size() {
  let ax = || {
    Some(crate::native::capture::WindowAxSize {
      size: Size::new(1644.0, 960.0),
      minimized: false,
    })
  };

  assert_eq!(
    classify_captured_frame(Size::new(1644.0, 960.0), Size::new(955.0, 558.0), ax),
    CapturedWindowFrame::Transformed { minimized: false }
  );
}

#[cfg(target_os = "macos")]
#[test]
fn captured_frame_is_a_resize_when_the_application_agrees_with_it() {
  let ax = || {
    Some(crate::native::capture::WindowAxSize {
      size: Size::new(1056.0, 752.0),
      minimized: false,
    })
  };

  assert_eq!(classify_captured_frame(Size::new(1644.0, 960.0), Size::new(1056.0, 752.0), ax), CapturedWindowFrame::Resized);
}

#[cfg(target_os = "macos")]
#[test]
fn captured_frame_of_a_minimized_window_is_transformed() {
  let ax = || {
    Some(crate::native::capture::WindowAxSize {
      size: Size::new(1644.0, 965.0),
      minimized: true,
    })
  };

  assert_eq!(
    classify_captured_frame(Size::new(1644.0, 965.0), Size::new(101.0, 45.0), ax),
    CapturedWindowFrame::Transformed { minimized: true }
  );
}

#[cfg(target_os = "macos")]
#[test]
fn captured_frame_matches_up_to_rounding_without_asking_the_application() {
  let ax = || -> Option<crate::native::capture::WindowAxSize> { panic!("AX is only consulted on a mismatch") };

  assert_eq!(classify_captured_frame(Size::new(1644.0, 960.0), Size::new(1644.5, 959.5), ax), CapturedWindowFrame::Resolved);
  assert_eq!(classify_captured_frame(Size::new(0.0, 0.0), Size::new(1644.0, 960.0), ax), CapturedWindowFrame::Resolved);
}

#[cfg(target_os = "macos")]
#[test]
fn captured_frame_without_application_size_is_treated_as_transformed() {
  assert_eq!(
    classify_captured_frame(Size::new(1644.0, 960.0), Size::new(1056.0, 752.0), || None),
    CapturedWindowFrame::Transformed { minimized: false }
  );
}

struct TempLockDir {
  path: std::path::PathBuf,
}

impl TempLockDir {
  fn new(label: &str) -> Self {
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("auv-macos-clipboard-lock-{label}-{}-{seq}", std::process::id()));
    std::fs::create_dir_all(&path).expect("create temp lock dir");
    Self { path }
  }

  fn lock_path(&self) -> std::path::PathBuf {
    self.path.join("auv-macos-clipboard.lock")
  }
}

impl Drop for TempLockDir {
  fn drop(&mut self) {
    let _ = std::fs::remove_dir_all(&self.path);
  }
}

#[cfg(unix)]
fn file_inode(path: &Path) -> u64 {
  use std::os::unix::fs::MetadataExt;
  std::fs::metadata(path).expect("lock file metadata").ino()
}

#[test]
fn clipboard_lock_serializes_concurrent_threads_without_unlinking() {
  use std::sync::Arc;
  use std::sync::atomic::{AtomicBool, Ordering};

  let dir = TempLockDir::new("threads");
  let lock_path = dir.lock_path();

  let first = ClipboardLock::acquire(&lock_path, Duration::from_secs(1)).expect("acquire first lock");
  #[cfg(unix)]
  let first_inode = file_inode(&lock_path);

  let immediate_error = ClipboardLock::acquire(&lock_path, Duration::ZERO).err().expect("contender must time out");
  assert!(
    matches!(&immediate_error, DriverError::Backend { message } if message.contains("timed out")),
    "expected timeout backend error, got {immediate_error:?}"
  );

  let second_acquired = Arc::new(AtomicBool::new(false));
  let second_acquired_flag = Arc::clone(&second_acquired);
  let contender_path = lock_path.clone();
  let contender = thread::spawn(move || {
    let _second = ClipboardLock::acquire(&contender_path, Duration::from_secs(2)).expect("acquire after release");
    second_acquired_flag.store(true, Ordering::Release);
  });

  thread::sleep(Duration::from_millis(60));
  assert!(!second_acquired.load(Ordering::Acquire), "second thread entered critical section while first held lock");

  drop(first);
  contender.join().expect("contender thread join");
  assert!(second_acquired.load(Ordering::Acquire));
  assert!(lock_path.is_file(), "lock file must stay in place instead of being unlinked");
  #[cfg(unix)]
  assert_eq!(file_inode(&lock_path), first_inode, "lock file inode must remain stable across acquire/release");
}

#[test]
fn clipboard_lock_recovers_stale_and_empty_lock_files_on_same_inode() {
  let dir = TempLockDir::new("stale");
  let lock_path = dir.lock_path();

  std::fs::write(&lock_path, "pid=999999\n").expect("seed stale pid lock file");
  #[cfg(unix)]
  let seeded_inode = file_inode(&lock_path);

  let guard = ClipboardLock::acquire(&lock_path, Duration::from_millis(100)).expect("acquire over stale pid file");
  #[cfg(unix)]
  assert_eq!(file_inode(&lock_path), seeded_inode);

  let contender_error = ClipboardLock::acquire(&lock_path, Duration::from_millis(20)).err().expect("live lock must block");
  assert!(matches!(contender_error, DriverError::Backend { .. }));
  #[cfg(unix)]
  assert_eq!(file_inode(&lock_path), seeded_inode);
  drop(guard);

  std::fs::write(&lock_path, "").expect("seed empty lock file");
  let guard = ClipboardLock::acquire(&lock_path, Duration::from_millis(100)).expect("acquire over empty lock file");
  #[cfg(unix)]
  assert_eq!(file_inode(&lock_path), seeded_inode);
  drop(guard);
}

#[test]
fn clipboard_lock_releases_automatically_after_holder_process_is_killed() {
  use std::io::{BufRead, BufReader};
  use std::process::Stdio;

  let dir = TempLockDir::new("process-kill");
  let lock_path = dir.lock_path();
  let exe = std::env::current_exe().expect("current test binary");

  let mut child = Command::new(exe)
    .args([
      "--exact",
      "session::tests::clipboard_lock_child_holder_helper",
      "--ignored",
      "--nocapture",
    ])
    .env("AUV_TEST_CLIPBOARD_LOCK_PATH", &lock_path)
    .stdout(Stdio::piped())
    .stderr(Stdio::inherit())
    .spawn()
    .expect("spawn child lock holder");

  let stdout = child.stdout.take().expect("child stdout");
  let mut reader = BufReader::new(stdout);
  let mut locked = false;
  let mut seen_output = String::new();
  loop {
    let mut line = String::new();
    let bytes = reader.read_line(&mut line).expect("read child readiness");
    if bytes == 0 {
      break;
    }
    if line.trim() == "LOCKED" {
      locked = true;
      break;
    }
    seen_output.push_str(&line);
  }
  assert!(locked, "child helper failed to acquire lock; stdout={seen_output:?}");

  #[cfg(unix)]
  let held_inode = file_inode(&lock_path);

  let contended = ClipboardLock::acquire(&lock_path, Duration::from_millis(25)).err().expect("child must hold lock");
  assert!(
    matches!(&contended, DriverError::Backend { message } if message.contains("timed out")),
    "expected timeout while child holds lock, got {contended:?}"
  );

  child.kill().expect("kill child lock holder");
  let _ = child.wait();

  let recovered = ClipboardLock::acquire(&lock_path, Duration::from_secs(2)).expect("kernel must release lock after child exit");
  #[cfg(unix)]
  assert_eq!(file_inode(&lock_path), held_inode, "recovery must lock the same inode without unlinking");
  drop(recovered);
}

#[test]
#[ignore = "helper subprocess invoked by clipboard_lock_releases_automatically_after_holder_process_is_killed"]
fn clipboard_lock_child_holder_helper() {
  use std::io::Write;

  let Ok(path) = std::env::var("AUV_TEST_CLIPBOARD_LOCK_PATH") else {
    return;
  };
  let _lock = ClipboardLock::acquire(Path::new(&path), Duration::from_secs(2)).expect("child acquire clipboard lock");
  println!("LOCKED");
  let _ = std::io::stdout().flush();
  thread::sleep(Duration::from_secs(30));
}
