use super::*;

#[test]
fn qpc_to_ns_scales_by_the_counter_frequency() {
  assert_eq!(qpc_to_ns(10_000_000, 10_000_000), 1_000_000_000);
  // A 24 MHz counter, common on ARM64 and some x86 firmware.
  assert_eq!(qpc_to_ns(36_000_000, 24_000_000), 1_500_000_000);
}

#[test]
fn qpc_to_ns_does_not_overflow_on_long_uptimes() {
  // About 30 years of a 10 MHz counter: `counter * 10^9` overflows i64.
  let counter = 10_000_000_i64 * 60 * 60 * 24 * 365 * 30;
  assert_eq!(qpc_to_ns(counter, 10_000_000), counter * 100);
}

#[test]
fn qpc_to_ns_rejects_a_missing_frequency() {
  assert_eq!(qpc_to_ns(123, 0), 0);
  assert_eq!(qpc_to_ns(123, -1), 0);
}

#[test]
fn system_relative_time_lands_on_the_qpc_clock() {
  // `SystemRelativeTime` is `counter * 10^7 / frequency`; at any frequency its nanoseconds equal
  // the counter's nanoseconds to within the 100 ns unit.
  for frequency in [10_000_000_i64, 24_000_000, 3_579_545] {
    let counter = frequency * 1234 + 987;
    let hundred_ns = (i128::from(counter) * 10_000_000 / i128::from(frequency)) as i64;
    let difference = qpc_to_ns(counter, frequency) - system_relative_time_ns(hundred_ns);
    assert!((0..100).contains(&difference), "frequency {frequency}: {difference} ns apart");
  }
}

#[test]
fn system_relative_time_saturates_instead_of_wrapping() {
  assert_eq!(system_relative_time_ns(i64::MAX), i64::MAX);
}

#[test]
fn idle_textures_reuse_a_returned_texture_of_the_current_size() {
  let mut idle = IdleTextures::new(2);
  assert_eq!(idle.take((640, 480)), None);
  assert!(idle.give_back((640, 480), 1));
  assert_eq!(idle.take((640, 480)), Some(1));
  assert_eq!(idle.take((640, 480)), None);
}

#[test]
fn idle_textures_keep_at_most_the_limit() {
  let mut idle = IdleTextures::new(2);
  idle.take((8, 8));
  assert!(idle.give_back((8, 8), 1));
  assert!(idle.give_back((8, 8), 2));
  assert!(!idle.give_back((8, 8), 3));
}

// ROOT CAUSE:
//
// If a frame copied at the old size was dropped while the stream switched to a new size, its
// texture could re-enter the idle list after the resize cleared it, because the pool size and the
// idle list were two mutexes and the return checked the size before taking the list.
//
// Before the fix (dev/neko/video-stream-faster 4fc43dbf), the return held the size lock through
// insertion and relied on both sides taking the two locks in the same order.
// The fix keeps the size and the idle list in one value behind one lock, so a return at a stale
// size is always rejected and a later take at the new size never sees an old-size texture.
#[test]
fn idle_textures_reject_a_texture_returned_after_a_resize() {
  let mut idle = IdleTextures::new(4);
  idle.take((640, 480));
  assert!(idle.give_back((640, 480), "old-kept"));
  // The window grows: the next copy asks for the new size and retires the kept texture.
  assert_eq!(idle.take((800, 600)), None);
  // A frame still out at the old size comes back afterwards.
  assert!(!idle.give_back((640, 480), "old-late"));
  assert_eq!(idle.take((800, 600)), None);
  assert!(idle.give_back((800, 600), "new"));
  assert_eq!(idle.take((800, 600)), Some("new"));
}

#[test]
fn on_demand_sessions_keep_the_os_update_rate_and_no_secondary_windows() {
  let settings = SessionSettings::on_demand();

  assert!(!settings.border_required);
  assert!(!settings.cursor_capture);
  assert_eq!(settings.min_update_interval_hns, None);
  assert!(!settings.include_secondary_windows);
}

#[test]
fn resident_streams_lift_the_update_rate_and_include_secondary_windows() {
  let settings = SessionSettings::resident(60);

  assert!(!settings.border_required);
  assert!(!settings.cursor_capture);
  assert_eq!(settings.min_update_interval_hns, Some(83_333));
  assert!(settings.include_secondary_windows);
}

#[test]
fn the_minimum_update_interval_is_half_the_frame_interval() {
  assert_eq!(min_update_interval_hns(60), 83_333);
  assert_eq!(min_update_interval_hns(30), 166_666);
  assert_eq!(min_update_interval_hns(120), 41_666);
}

// Below 1 ms WGC falls back to its default cap of about 60 updates per second, so a high frame
// rate must not push the interval under 1 ms; a zero cap counts as 1 fps instead of dividing by 0.
#[test]
fn the_minimum_update_interval_stays_at_or_above_one_millisecond() {
  assert_eq!(min_update_interval_hns(500), 10_000);
  assert_eq!(min_update_interval_hns(1_000), 10_000);
  assert_eq!(min_update_interval_hns(u32::MAX), 10_000);
  assert_eq!(min_update_interval_hns(0), 5_000_000);
}

#[test]
fn a_frame_of_the_pool_size_fits() {
  assert_eq!(frame_fit((800, 600), (800, 600), (800, 600)), FrameFit::Fits);
  // A zero content size is not a resize.
  assert_eq!(frame_fit((800, 600), (0, 0), (800, 600)), FrameFit::Fits);
}

#[test]
fn a_new_content_size_on_a_pool_sized_surface_is_a_resize() {
  assert_eq!(frame_fit((800, 600), (1024, 768), (800, 600)), FrameFit::Resized);
  assert_eq!(frame_fit((800, 600), (800, 601), (800, 600)), FrameFit::Resized);
}

// ROOT CAUSE:
//
// After `Recreate`, frames rendered before it still arrive with the old surface size. Copying one
// would deliver a frame of the old size after the stream switched to the new one.
//
// The fix drops a frame whose surface differs from the pool, whatever its content size says.
#[test]
fn a_frame_whose_surface_predates_the_recreate_is_stale() {
  assert_eq!(frame_fit((1024, 768), (1024, 768), (800, 600)), FrameFit::Stale);
  assert_eq!(frame_fit((1024, 768), (800, 600), (800, 600)), FrameFit::Stale);
}

fn border(left: f64, top: f64, right: f64, bottom: f64) -> Insets {
  Insets {
    top,
    right,
    bottom,
    left,
  }
}

#[test]
fn a_resize_with_the_border_the_stream_opened_with_recreates_in_place() {
  assert_eq!(resize_action(false, Some(border(7.0, 0.0, 7.0, 7.0)), Some(border(7.0, 0.0, 7.0, 7.0))), ResizeAction::Recreate);
  assert_eq!(resize_action(false, Some(border(0.0, 0.0, 0.0, 0.0)), Some(border(0.0, 0.0, 0.0, 0.0))), ResizeAction::Recreate);
}

// ROOT CAUSE:
//
// A window that was never moved reports its whole rectangle as its DWM frame; after its first
// move DWM reports the visible frame, 7 px in. A frame pool recreated across that change kept the
// old origin, so every frame was offset by the invisible border
// (docs/ai/references/driver/2026-10-10-windows-background-session.md).
//
// The fix reopens the stream whenever the border differs from the one it opened with.
#[test]
fn a_resize_that_changed_the_invisible_border_reopens_the_stream() {
  assert_eq!(resize_action(false, Some(border(0.0, 0.0, 0.0, 0.0)), Some(border(7.0, 0.0, 7.0, 7.0))), ResizeAction::Reopen);
}

#[test]
fn a_resize_with_an_unreadable_border_reopens_the_stream() {
  assert_eq!(resize_action(false, None, Some(border(7.0, 0.0, 7.0, 7.0))), ResizeAction::Reopen);
  assert_eq!(resize_action(false, Some(border(7.0, 0.0, 7.0, 7.0)), None), ResizeAction::Reopen);
  assert_eq!(resize_action(false, None, None), ResizeAction::Reopen);
}

// ROOT CAUSE:
//
// A minimized window reports a title-bar-sized content (about 160x28). Treating that as a resize
// would recreate the pool at the title bar's size, or reopen a stream on a window with nothing to
// show.
//
// The fix ignores size changes while the window is minimized (ScreenCapture.NET's guard).
#[test]
fn a_size_change_of_a_minimized_window_is_ignored() {
  assert_eq!(resize_action(true, Some(border(7.0, 0.0, 7.0, 7.0)), Some(border(7.0, 0.0, 7.0, 7.0))), ResizeAction::Ignore);
  assert_eq!(resize_action(true, None, None), ResizeAction::Ignore);
}

#[test]
fn a_wake_raised_before_the_wait_is_not_lost() {
  let wake = Wake::default();
  wake.notify();

  assert!(wake.wait(Duration::from_secs(60)));
  // The notification was consumed.
  assert!(!wake.wait(Duration::ZERO));
}

#[test]
fn a_wake_from_another_thread_ends_the_wait() {
  let wake = std::sync::Arc::new(Wake::default());
  let notifier = {
    let wake = std::sync::Arc::clone(&wake);
    std::thread::spawn(move || wake.notify())
  };

  assert!(wake.wait(Duration::from_secs(60)));
  notifier.join().unwrap();
}
