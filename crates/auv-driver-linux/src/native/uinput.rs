//! Foreground input through named virtual devices; never reads physical inputs.
use std::cell::RefCell;
use std::thread;
use std::time::Duration;

use auv_driver_common::{
  DriverResult,
  geometry::{Point, Rect},
  input::{Click, Scroll},
};
use evdev::{
  AbsInfo, AbsoluteAxisCode, AttributeSet, EventType, InputEvent, KeyCode, PropType, RelativeAxisCode, UinputAbsSetup, uinput::VirtualDevice,
};

use super::keymap::Keymap;
use crate::{
  capture::OutputLayout,
  error::{backend, invalid_input},
  input::{combine_release, keysym, with_held_keys},
};

#[derive(Debug)]
pub(crate) struct InputSession {
  device: VirtualDevice,
  /// The layout the device's key set was built from. Every keyboard and
  /// modifier action resolves keysyms through it instead of reading the
  /// compositor keymap again (a Wayland connection and two roundtrips).
  ///
  /// TODO(linux-keymap-layout-change): a layout change after the session
  /// opens is not observed; the device may also lack keys the new layout
  /// needs. Detecting it needs a resident `wl_keyboard` listener, and a
  /// keyboardless seat has none to listen on. A new layout takes effect when
  /// the input session reopens: a new driver session, or after a backend
  /// delivery failure drops the cached one. Trigger: a caller that switches
  /// layouts while one driver session stays open.
  keymap: Keymap,
  keys: AttributeSet<KeyCode>,
  /// The output layout that absolute motion is scaled against. It stays on
  /// one Wayland connection for the session and follows hotplug and mode
  /// changes, so a move neither reconnects nor waits for the compositor.
  outputs: OutputLayout,
  wheel_remainder: (f64, f64),
  /// Cumulative high-resolution units, used to emit legacy notches when the
  /// running total crosses a notch boundary.
  hi_res_total: (i64, i64),
}

impl InputSession {
  pub fn open() -> DriverResult<Self> {
    let keymap = Keymap::load()?;
    let outputs = OutputLayout::open()?;
    let keys: AttributeSet<KeyCode> = keymap.keys().chain([KeyCode::BTN_LEFT, KeyCode::BTN_RIGHT, KeyCode::BTN_MIDDLE]).collect();
    let axes: AttributeSet<RelativeAxisCode> = [
      RelativeAxisCode::REL_WHEEL,
      RelativeAxisCode::REL_HWHEEL,
      RelativeAxisCode::REL_WHEEL_HI_RES,
      RelativeAxisCode::REL_HWHEEL_HI_RES,
    ]
    .into_iter()
    .collect();
    let properties: AttributeSet<PropType> = [PropType::POINTER].into_iter().collect();
    let device = VirtualDevice::builder()
      .and_then(|builder| {
        builder
          .name("AUV Input")
          .with_keys(&keys)?
          .with_relative_axes(&axes)?
          .with_properties(&properties)?
          .with_absolute_axis(&UinputAbsSetup::new(AbsoluteAxisCode::ABS_X, AbsInfo::new(0, 0, 65535, 0, 0, 0)))?
          .with_absolute_axis(&UinputAbsSetup::new(AbsoluteAxisCode::ABS_Y, AbsInfo::new(0, 0, 65535, 0, 0, 0)))?
          .build()
      })
      .map_err(|error| backend(format!("create AUV input through /dev/uinput: {error}; grant this user access to /dev/uinput")))?;
    // NOTICE: uinput creation precedes udev/libinput discovery. There is no
    // compositor-neutral device-ready acknowledgement. Allow discovery before
    // the first event, as described in docs.kernel.org/input/uinput.html.
    // Remove this delay when a compositor acknowledgement is available.
    thread::sleep(Duration::from_millis(250));
    Ok(Self {
      device,
      keymap,
      keys,
      outputs,
      wheel_remainder: (0.0, 0.0),
      hi_res_total: (0, 0),
    })
  }

  pub fn button(&mut self, button: auv_driver_common::MouseButton, down: bool) -> DriverResult<()> {
    let key = match button {
      auv_driver_common::MouseButton::Left => KeyCode::BTN_LEFT,
      auv_driver_common::MouseButton::Right => KeyCode::BTN_RIGHT,
      auv_driver_common::MouseButton::Middle => KeyCode::BTN_MIDDLE,
    };
    emit_key(&mut self.device, key, down)
  }

  pub fn move_to(&mut self, point: Point) -> DriverResult<()> {
    let displays = self.outputs.targets()?;
    // TODO: per-output absolute-device mapping differs across compositors.
    // Multi-output delivery awaits an explicit mapping contract and live tests.
    if displays.len() != 1 {
      return Err(invalid_input("uinput absolute pointer currently requires one Wayland output"));
    }
    let events = motion_events(point, displays[0].display.frame)?;
    self.device.emit(&events).map_err(|error| backend(format!("move uinput pointer: {error}")))
  }

  pub fn click_at(&mut self, point: Point, button: auv_driver_common::MouseButton, click: Click, modifiers: &[i32]) -> DriverResult<()> {
    if click.count() == 0 {
      return Err(invalid_input("repeated click count must be greater than zero"));
    }
    let modifiers = if modifiers.is_empty() {
      Vec::new()
    } else {
      self.validate_keys(&self.keymap, modifiers)?;
      modifiers.iter().map(|symbol| self.keymap.stroke(*symbol).map(|stroke| stroke.key)).collect::<DriverResult<Vec<_>>>()?
    };
    let button = match button {
      auv_driver_common::MouseButton::Left => KeyCode::BTN_LEFT,
      auv_driver_common::MouseButton::Right => KeyCode::BTN_RIGHT,
      auv_driver_common::MouseButton::Middle => KeyCode::BTN_MIDDLE,
    };
    self.move_to(point)?;
    thread::sleep(Duration::from_millis(20));
    // Keep keyboard and pointer events on the same kernel device stream.
    let device = RefCell::new(&mut self.device);
    with_held_keys(
      &modifiers,
      |key, pressed| {
        let result = emit_key(&mut device.borrow_mut(), key, pressed);
        // NOTICE: Mutter can dispatch a pointer frame before pending keyboard
        // modifiers, even on one evdev device. Live GTK probes reproduced this.
        // Allow modifier propagation before the click or next pointer action;
        // remove when a compositor input-state acknowledgement is available.
        thread::sleep(Duration::from_millis(40));
        result
      },
      || {
        for index in 0..click.count() {
          let press = emit_key(&mut device.borrow_mut(), button, true);
          if press.is_ok() {
            thread::sleep(Duration::from_millis(34));
          }
          let release = emit_key(&mut device.borrow_mut(), button, false);
          combine_release(press, release)?;
          if index + 1 < click.count() {
            thread::sleep(click.interval().unwrap_or_default());
          }
        }
        Ok(())
      },
    )
  }

  /// The session keymap; see the field for why it is not reloaded.
  pub fn keymap(&self) -> &Keymap {
    &self.keymap
  }

  pub fn validate_keys(&self, layout: &Keymap, keys: &[i32]) -> DriverResult<()> {
    layout.validate_keys(keys, &self.keys)
  }

  pub fn key_transition(&mut self, key: KeyCode, down: bool) -> DriverResult<()> {
    emit_key(&mut self.device, key, down)
  }

  pub fn key_chord(&mut self, layout: &Keymap, modifiers: &[i32], key: i32) -> DriverResult<()> {
    // A prepared operation owns the layout snapshot: no Wayland IO occurs
    // between characters. Lock states, compose and IME remain unmodeled.
    let stroke = layout.stroke(key)?;
    let held = modifiers.iter().map(|key| layout.stroke(*key)).collect::<DriverResult<Vec<_>>>()?;
    let needs_shift = stroke.shift || held.iter().any(|stroke| stroke.shift);
    let mut modifiers = held.iter().map(|stroke| stroke.key).collect::<Vec<_>>();
    if needs_shift {
      let shift = layout.stroke(keysym::SHIFT_L)?.key;
      if !modifiers.contains(&shift) {
        modifiers.insert(0, shift);
      }
    }
    let (presses, releases) = chord_events(&modifiers, stroke.key);
    let press = self.device.emit(&presses).map_err(|error| backend(format!("press uinput chord: {error}")));
    let release = self.device.emit(&releases).map_err(|error| backend(format!("release uinput chord: {error}")));
    combine_release(press, release)
  }

  pub fn scroll_at(&mut self, point: Point, scroll: Scroll) -> DriverResult<()> {
    let (units, remainder) = super::wheel_hi_res_units(self.wheel_remainder, scroll)?;
    self.move_to(point)?;
    let total = (self.hi_res_total.0 + i64::from(units.0), self.hi_res_total.1 + i64::from(units.1));
    let events = wheel_events(self.hi_res_total, total);
    if !events.is_empty() {
      self.device.emit(&events).map_err(|error| backend(format!("scroll uinput pointer: {error}")))?;
    }
    self.hi_res_total = total;
    self.wheel_remainder = remainder;
    Ok(())
  }
}

/// Builds one event batch for a change of the cumulative high-resolution
/// totals (positive toward later content). Hi-res axes carry every unit; the
/// legacy axes carry whole notches when the running total crosses a notch
/// boundary, per the kernel's REL_WHEEL_HI_RES convention
/// (`Documentation/input/event-codes.rst`). REL_WHEEL is positive toward
/// earlier content, and REL_HWHEEL is positive right.
fn wheel_events(before: (i64, i64), after: (i64, i64)) -> Vec<InputEvent> {
  let per_notch = super::HI_RES_UNITS_PER_WHEEL_NOTCH as i64;
  let notches = |from: i64, to: i64| to / per_notch - from / per_notch;
  let mut events = Vec::new();
  let mut push = |code: RelativeAxisCode, value: i64| {
    if value != 0 {
      events.push(InputEvent::new(EventType::RELATIVE.0, code.0, value as i32));
    }
  };
  push(RelativeAxisCode::REL_HWHEEL_HI_RES, after.0 - before.0);
  push(RelativeAxisCode::REL_WHEEL_HI_RES, -(after.1 - before.1));
  push(RelativeAxisCode::REL_HWHEEL, notches(before.0, after.0));
  push(RelativeAxisCode::REL_WHEEL, -notches(before.1, after.1));
  events
}

fn emit_key(device: &mut VirtualDevice, key: KeyCode, pressed: bool) -> DriverResult<()> {
  device
    .emit(&[InputEvent::new(EventType::KEY.0, key.0, i32::from(pressed))])
    .map_err(|error| backend(format!("emit uinput key {}: {error}", key.0)))
}

fn chord_events(modifiers: &[KeyCode], key: KeyCode) -> (Vec<InputEvent>, Vec<InputEvent>) {
  let mut codes = modifiers.to_vec();
  if !codes.contains(&key) {
    codes.push(key);
  }
  (
    codes.iter().map(|key| InputEvent::new(EventType::KEY.0, key.0, 1)).collect(),
    codes.iter().rev().map(|key| InputEvent::new(EventType::KEY.0, key.0, 0)).collect(),
  )
}

fn motion_events(point: Point, bounds: Rect) -> DriverResult<[InputEvent; 2]> {
  let x = (point.x - bounds.origin.x) / bounds.size.width;
  let y = (point.y - bounds.origin.y) / bounds.size.height;
  if bounds.size.width <= 0.0
    || bounds.size.height <= 0.0
    || !x.is_finite()
    || !y.is_finite()
    || !(0.0..=1.0).contains(&x)
    || !(0.0..=1.0).contains(&y)
  {
    return Err(invalid_input("uinput pointer target is outside the Wayland output"));
  }
  Ok([
    InputEvent::new(EventType::ABSOLUTE.0, AbsoluteAxisCode::ABS_X.0, (x * 65535.0).round() as i32),
    InputEvent::new(EventType::ABSOLUTE.0, AbsoluteAxisCode::ABS_Y.0, (y * 65535.0).round() as i32),
  ])
}

#[cfg(test)]
mod tests {
  use super::*;
  #[test]
  fn absolute_events_map_logical_output_origin_and_reject_nonfinite_points() {
    let bounds = Rect::new(-800.0, 100.0, 800.0, 600.0);
    let events = motion_events(Point::new(-400.0, 250.0), bounds).unwrap();
    assert_eq!(events[0].value(), 32768);
    assert_eq!(events[1].value(), 16384);
    assert!(motion_events(Point::new(f64::NAN, 250.0), bounds).is_err());
    assert!(motion_events(Point::new(1.0, 250.0), bounds).is_err());
  }
  #[test]
  fn wheel_events_send_hi_res_units_and_legacy_notches_at_boundaries() {
    let values = |events: Vec<InputEvent>| events.iter().map(|event| (event.code(), event.value())).collect::<Vec<_>>();
    let (hwheel_hi, wheel_hi, hwheel, wheel) = (
      RelativeAxisCode::REL_HWHEEL_HI_RES.0,
      RelativeAxisCode::REL_WHEEL_HI_RES.0,
      RelativeAxisCode::REL_HWHEEL.0,
      RelativeAxisCode::REL_WHEEL.0,
    );
    // 60 px down: half a notch, hi-res only (negative REL_WHEEL_HI_RES = down).
    assert_eq!(values(wheel_events((0, 0), (0, 60))), [(wheel_hi, -60)]);
    // Crossing 120 completes one legacy notch.
    assert_eq!(values(wheel_events((0, 60), (0, 130))), [(wheel_hi, -70), (wheel, -1)]);
    assert_eq!(values(wheel_events((0, 0), (240, 0))), [(hwheel_hi, 240), (hwheel, 2)]);
    assert!(wheel_events((5, 5), (5, 5)).is_empty());
  }

  #[test]
  fn chord_batches_release_modifiers_in_reverse_without_duplicate_keys() {
    let (press, release) = chord_events(&[KeyCode::KEY_LEFTCTRL, KeyCode::KEY_LEFTSHIFT], KeyCode::KEY_A);
    assert_eq!(press.iter().map(|event| (event.code(), event.value())).collect::<Vec<_>>(), [(29, 1), (42, 1), (30, 1)]);
    assert_eq!(release.iter().map(|event| (event.code(), event.value())).collect::<Vec<_>>(), [(30, 0), (42, 0), (29, 0)]);
    assert_eq!(chord_events(&[KeyCode::KEY_LEFTSHIFT], KeyCode::KEY_LEFTSHIFT).0.len(), 1);
  }
}
