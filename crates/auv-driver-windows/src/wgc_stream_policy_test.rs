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
