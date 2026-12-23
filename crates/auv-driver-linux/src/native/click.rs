//! One click schedule shared by the uinput, portal (EIS) and Wayland virtual
//! input backends.
//!
//! Each backend used to repeat the same move, modifier, press, hold and release
//! sequence with its own sleeps. The schedule and its failure policy live here;
//! a backend only delivers single [`ClickInput`] events.
use std::cell::RefCell;
use std::time::Duration;

use auv_driver_common::error::DriverResult;
use auv_driver_common::input::Click;

use crate::error::invalid_input;
use crate::input::{combine_release, with_held_keys};

/// Waits a backend inserts around one click. Each backend owns its values and
/// the rationale for them.
///
/// TODO(input-timing): these values are fixed per backend. Making them
/// configurable needs an owner-approved frontend surface (CLI/Runner options
/// and a run-record field); until then this type stays private to the crate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ClickTiming {
  /// After the pointer moves, before the first modifier or button press.
  pub pointer_settle: Duration,
  /// Between a successful button press and its release.
  pub button_hold: Duration,
  /// After every modifier press and release, whether or not it succeeded.
  pub modifier_settle: Duration,
}

/// One input event of a click, delivered by the backend.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClickInput<K> {
  /// Move the pointer to the click point.
  Move,
  /// Press or release one held modifier.
  Key { key: K, down: bool },
  /// Press or release the click button.
  Button { down: bool },
}

/// A validated click: how many presses, the gap between them, and the
/// backend's waits.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ClickPlan {
  count: u8,
  interval: Duration,
  timing: ClickTiming,
}

impl ClickPlan {
  /// Rejects a zero-count click before any backend work.
  pub fn new(click: Click, timing: ClickTiming) -> DriverResult<Self> {
    let count = click.count();
    if count == 0 {
      return Err(invalid_input("repeated click count must be greater than zero"));
    }
    Ok(Self {
      count,
      interval: click.interval().unwrap_or(Duration::ZERO),
      timing,
    })
  }

  /// Runs the click: move, settle, hold `modifiers` in order, press and
  /// release the button `count` times, then release the modifiers in reverse.
  ///
  /// Failure policy, shared by every backend:
  /// - A failed move stops before any press.
  /// - A failed modifier press stops further presses and skips the clicks;
  ///   every modifier whose press was attempted is still released.
  /// - A failed button press skips the hold but still attempts the release,
  ///   because a failed reply may follow delivery. The remaining clicks are
  ///   skipped and the modifiers are released.
  ///
  /// `wait` receives every non-zero wait, so the schedule can be checked
  /// without sleeping. Backends pass `std::thread::sleep`.
  pub fn perform<K: Copy>(
    &self,
    modifiers: &[K],
    deliver: impl FnMut(ClickInput<K>) -> DriverResult<()>,
    wait: impl FnMut(Duration),
  ) -> DriverResult<()> {
    let deliver = RefCell::new(deliver);
    let wait = RefCell::new(wait);
    let pause = |duration: Duration| {
      if !duration.is_zero() {
        (wait.borrow_mut())(duration);
      }
    };
    let deliver = |input| (deliver.borrow_mut())(input);

    deliver(ClickInput::Move)?;
    pause(self.timing.pointer_settle);
    with_held_keys(
      modifiers,
      |key, down| {
        let result = deliver(ClickInput::Key { key, down });
        pause(self.timing.modifier_settle);
        result
      },
      || {
        for index in 0..self.count {
          let press = deliver(ClickInput::Button { down: true });
          if press.is_ok() {
            pause(self.timing.button_hold);
          }
          let release = deliver(ClickInput::Button { down: false });
          combine_release(press, release)?;
          if index + 1 < self.count {
            pause(self.interval);
          }
        }
        Ok(())
      },
    )
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::error::backend;

  // Each backend's tests pin its `CLICK_TIMING` to one of these values.
  const UINPUT: ClickTiming = ClickTiming {
    pointer_settle: Duration::from_millis(20),
    button_hold: Duration::from_millis(34),
    modifier_settle: Duration::from_millis(40),
  };
  /// Portal (EIS) and Wayland virtual input.
  const NO_MODIFIER_SETTLE: ClickTiming = ClickTiming {
    pointer_settle: Duration::from_millis(20),
    button_hold: Duration::from_millis(34),
    modifier_settle: Duration::ZERO,
  };

  #[derive(Clone, Copy, Debug, PartialEq, Eq)]
  enum Step {
    Input(ClickInput<char>),
    Wait(u64),
  }
  use Step::Wait;

  fn key(key: char, down: bool) -> Step {
    Step::Input(ClickInput::Key { key, down })
  }
  fn button(down: bool) -> Step {
    Step::Input(ClickInput::Button { down })
  }
  const MOVE: Step = Step::Input(ClickInput::Move);

  /// Records the schedule; `fails` names the delivered inputs that error.
  fn record(click: Click, timing: ClickTiming, modifiers: &[char], fails: &[Step]) -> (DriverResult<()>, Vec<Step>) {
    let steps = RefCell::new(Vec::new());
    let result = ClickPlan::new(click, timing).and_then(|plan| {
      plan.perform(
        modifiers,
        |input| {
          let step = Step::Input(input);
          steps.borrow_mut().push(step);
          if fails.contains(&step) {
            Err(backend("injected failure"))
          } else {
            Ok(())
          }
        },
        |duration| steps.borrow_mut().push(Wait(duration.as_millis() as u64)),
      )
    });
    (result, steps.into_inner())
  }

  #[test]
  fn single_click_moves_settles_and_holds_the_button() {
    for timing in [UINPUT, NO_MODIFIER_SETTLE] {
      let (result, steps) = record(Click::Single, timing, &[], &[]);
      result.unwrap();
      assert_eq!(steps, [MOVE, Wait(20), button(true), Wait(34), button(false)]);
    }
  }

  #[test]
  fn uinput_modifier_double_click_settles_after_every_modifier_transition() {
    let click = Click::Double {
      interval: Click::DEFAULT_INTERVAL,
    };
    let (result, steps) = record(click, UINPUT, &['c', 's'], &[]);
    result.unwrap();
    assert_eq!(
      steps,
      [
        MOVE,
        Wait(20),
        key('c', true),
        Wait(40),
        key('s', true),
        Wait(40),
        button(true),
        Wait(34),
        button(false),
        Wait(75),
        button(true),
        Wait(34),
        button(false),
        key('s', false),
        Wait(40),
        key('c', false),
        Wait(40),
      ]
    );
  }

  #[test]
  fn portal_and_virtual_modifier_clicks_do_not_settle_modifiers() {
    let click = Click::Repeated {
      count: 2,
      interval: Duration::ZERO,
    };
    let (result, steps) = record(click, NO_MODIFIER_SETTLE, &['c'], &[]);
    result.unwrap();
    assert_eq!(
      steps,
      [
        MOVE,
        Wait(20),
        key('c', true),
        button(true),
        Wait(34),
        button(false),
        button(true),
        Wait(34),
        button(false),
        key('c', false)
      ]
    );
  }

  #[test]
  fn failed_move_sends_nothing_else() {
    let (result, steps) = record(Click::Single, UINPUT, &['c'], &[MOVE]);
    assert!(result.is_err());
    assert_eq!(steps, [MOVE]);
  }

  #[test]
  fn failed_press_skips_the_hold_and_remaining_clicks_but_releases_everything() {
    let click = Click::Double {
      interval: Click::DEFAULT_INTERVAL,
    };
    let (result, steps) = record(click, NO_MODIFIER_SETTLE, &['c'], &[button(true)]);
    assert!(result.is_err());
    assert_eq!(
      steps,
      [
        MOVE,
        Wait(20),
        key('c', true),
        button(true),
        button(false),
        key('c', false)
      ]
    );
  }

  #[test]
  fn failed_modifier_press_skips_clicks_and_releases_attempted_modifiers() {
    let (result, steps) = record(Click::Single, UINPUT, &['c', 's', 'a'], &[key('s', true)]);
    assert!(result.is_err());
    assert_eq!(
      steps,
      [
        MOVE,
        Wait(20),
        key('c', true),
        Wait(40),
        key('s', true),
        Wait(40),
        key('s', false),
        Wait(40),
        key('c', false),
        Wait(40)
      ]
    );
  }

  // https://github.com/moeru-ai/auv/actions/runs/30574130256/job/90978006386
  #[test]
  fn ci_90978006386_click_plan_supports_repeated_clicks() {
    // ROOT CAUSE:
    //
    // If Click::Repeated was passed to the Linux portal driver, the crate failed
    // to compile because click_at still matched only the older single/double shape.
    //
    // Before the fix, Ubuntu CI stopped at a non-exhaustive match.
    // The fix keeps every shared Click variant mapped to count/interval values.
    let click = Click::Repeated {
      count: 3,
      interval: Duration::from_millis(60),
    };
    let (result, steps) = record(click, NO_MODIFIER_SETTLE, &[], &[]);
    result.unwrap();
    assert_eq!(steps.iter().filter(|step| **step == button(true)).count(), 3);
    assert_eq!(steps.iter().filter(|step| **step == Wait(60)).count(), 2);
    let zero = Click::Repeated {
      count: 0,
      interval: Duration::from_millis(60),
    };
    assert!(matches!(
      ClickPlan::new(zero, NO_MODIFIER_SETTLE),
      Err(auv_driver_common::error::DriverError::InvalidInput { message })
        if message == "repeated click count must be greater than zero"
    ));
  }
}
