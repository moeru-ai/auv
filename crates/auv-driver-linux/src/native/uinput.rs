//! Foreground input through named virtual devices; never reads physical inputs.
use std::cell::RefCell;
use std::thread;
use std::time::Duration;

use auv_driver_common::{
  DriverResult,
  geometry::{Point, Rect},
  input::{Click, Scroll},
  input_pacing::{InputPacing, InputPacingField},
};
use evdev::{
  AbsInfo, AbsoluteAxisCode, AttributeSet, EventType, InputEvent, KeyCode, PropType, RelativeAxisCode, UinputAbsSetup, uinput::VirtualDevice,
};

use super::keymap::Keymap;
use crate::{
  capture::list_displays,
  error::{backend, invalid_input},
  input::{combine_release, keysym, with_held_keys},
};

// NOTICE: uinput creation precedes udev/libinput discovery. There is no
// compositor-neutral device-ready acknowledgement. Allow discovery before
// the first event, as described in docs.kernel.org/input/uinput.html.
// Remove this delay when a compositor acknowledgement is available.
// `InputPacing::device_ready` overrides it.
const DEVICE_READY_WAIT: Duration = Duration::from_millis(250);
// Wait between the absolute motion and the press. Same value as the portal
// backend's `POINTER_SETTLE_DURATION` (one 60 Hz frame).
// `InputPacing::pointer_settle` overrides it.
const POINTER_SETTLE: Duration = Duration::from_millis(20);
// NOTICE: Mutter can dispatch a pointer frame before pending keyboard
// modifiers, even on one evdev device. Live GTK probes reproduced this.
// Allow modifier propagation before the click or next pointer action;
// remove when a compositor input-state acknowledgement is available.
// `InputPacing::modifier_settle` overrides it.
const MODIFIER_SETTLE: Duration = Duration::from_millis(40);
// Button down time within one click. Same value as the portal backend's
// `CLICK_PRESS_DURATION` (two 60 Hz frames).
// `InputPacing::button_hold` overrides it.
const BUTTON_HOLD: Duration = Duration::from_millis(34);

#[derive(Debug)]
pub(crate) struct InputSession {
  device: VirtualDevice,
  pacing: InputPacing,
  keys: AttributeSet<KeyCode>,
  wheel_remainder: (f64, f64),
  /// Cumulative high-resolution units, used to emit legacy notches when the
  /// running total crosses a notch boundary.
  hi_res_total: (i64, i64),
  /// `None` reloads output geometry and keymap from Wayland for every action.
  layout_cache: Option<LayoutCache>,
}

/// Output geometry and XKB keymap reused for the lifetime of one session.
///
/// NOTICE(uinput-layout-cache): opt-in through
/// `LinuxDriver::with_uinput_layout_cache`. Without it, each move or click
/// lists Wayland outputs and each modifier click or keyboard action reads the
/// keymap again (one Wayland connection and roundtrip each). The cache does not
/// observe output hotplug, resolution changes, or layout switches: those take
/// effect only in a new input session. Default-on needs an owner decision plus
/// `wl_output` and `wl_keyboard.keymap` change tracking.
#[derive(Debug, Default)]
struct LayoutCache {
  output: Option<Rect>,
  keymap: Option<Keymap>,
}

impl InputSession {
  pub fn open(pacing: InputPacing, cache_layout: bool) -> DriverResult<Self> {
    let keymap = Keymap::load()?;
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
    sleep_if_nonzero(pacing.resolve(InputPacingField::DeviceReady, DEVICE_READY_WAIT));
    Ok(Self {
      device,
      pacing,
      keys,
      wheel_remainder: (0.0, 0.0),
      hi_res_total: (0, 0),
      layout_cache: cache_layout.then_some(LayoutCache {
        output: None,
        keymap: Some(keymap),
      }),
    })
  }

  /// The compositor keymap, from the session cache when enabled.
  pub fn keymap(&mut self) -> DriverResult<Keymap> {
    let Some(cache) = &mut self.layout_cache else {
      return Keymap::load();
    };
    if cache.keymap.is_none() {
      cache.keymap = Some(Keymap::load()?);
    }
    Ok(cache.keymap.clone().expect("keymap was cached above"))
  }

  fn output_frame(&mut self) -> DriverResult<Rect> {
    if let Some(frame) = self.layout_cache.as_ref().and_then(|cache| cache.output) {
      return Ok(frame);
    }
    let displays = list_displays()?.displays;
    // TODO: per-output absolute-device mapping differs across compositors.
    // Multi-output delivery awaits an explicit mapping contract and live tests.
    if displays.len() != 1 {
      return Err(invalid_input("uinput absolute pointer currently requires one Wayland output"));
    }
    let frame = displays[0].frame;
    if let Some(cache) = &mut self.layout_cache {
      cache.output = Some(frame);
    }
    Ok(frame)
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
    let events = motion_events(point, self.output_frame()?)?;
    self.device.emit(&events).map_err(|error| backend(format!("move uinput pointer: {error}")))
  }

  pub fn click_at(&mut self, point: Point, button: auv_driver_common::MouseButton, click: Click, modifiers: &[i32]) -> DriverResult<()> {
    if click.count() == 0 {
      return Err(invalid_input("repeated click count must be greater than zero"));
    }
    let modifiers = if modifiers.is_empty() {
      Vec::new()
    } else {
      let layout = self.keymap()?;
      self.validate_keys(&layout, modifiers)?;
      modifiers.iter().map(|symbol| layout.stroke(*symbol).map(|stroke| stroke.key)).collect::<DriverResult<Vec<_>>>()?
    };
    let button = match button {
      auv_driver_common::MouseButton::Left => KeyCode::BTN_LEFT,
      auv_driver_common::MouseButton::Right => KeyCode::BTN_RIGHT,
      auv_driver_common::MouseButton::Middle => KeyCode::BTN_MIDDLE,
    };
    self.move_to(point)?;
    sleep_if_nonzero(self.pacing.resolve(InputPacingField::PointerSettle, POINTER_SETTLE));
    let modifier_settle = self.pacing.resolve(InputPacingField::ModifierSettle, MODIFIER_SETTLE);
    let button_hold = self.pacing.resolve(InputPacingField::ButtonHold, BUTTON_HOLD);
    // Keep keyboard and pointer events on the same kernel device stream.
    let device = RefCell::new(&mut self.device);
    with_held_keys(
      &modifiers,
      |key, pressed| {
        let result = emit_key(&mut device.borrow_mut(), key, pressed);
        // See `MODIFIER_SETTLE`.
        sleep_if_nonzero(modifier_settle);
        result
      },
      || {
        for index in 0..click.count() {
          let press = emit_key(&mut device.borrow_mut(), button, true);
          if press.is_ok() {
            sleep_if_nonzero(button_hold);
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

fn sleep_if_nonzero(duration: Duration) {
  if !duration.is_zero() {
    thread::sleep(duration);
  }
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
  fn uinput_waits_keep_their_default_values() {
    // Default pacing must keep the original click sequence:
    // device +250 ms, move -> 20 ms -> modifiers (40 ms each) -> press -> 34 ms -> release.
    let pacing = InputPacing::default();
    assert_eq!(pacing.resolve(InputPacingField::DeviceReady, DEVICE_READY_WAIT), Duration::from_millis(250));
    assert_eq!(pacing.resolve(InputPacingField::PointerSettle, POINTER_SETTLE), Duration::from_millis(20));
    assert_eq!(pacing.resolve(InputPacingField::ModifierSettle, MODIFIER_SETTLE), Duration::from_millis(40));
    assert_eq!(pacing.resolve(InputPacingField::ButtonHold, BUTTON_HOLD), Duration::from_millis(34));
    let pacing = InputPacing::minimal();
    for (field, default) in [
      (InputPacingField::DeviceReady, DEVICE_READY_WAIT),
      (InputPacingField::PointerSettle, POINTER_SETTLE),
      (InputPacingField::ModifierSettle, MODIFIER_SETTLE),
      (InputPacingField::ButtonHold, BUTTON_HOLD),
    ] {
      assert_eq!(pacing.resolve(field, default), Duration::ZERO);
    }
  }

  #[test]
  fn chord_batches_release_modifiers_in_reverse_without_duplicate_keys() {
    let (press, release) = chord_events(&[KeyCode::KEY_LEFTCTRL, KeyCode::KEY_LEFTSHIFT], KeyCode::KEY_A);
    assert_eq!(press.iter().map(|event| (event.code(), event.value())).collect::<Vec<_>>(), [(29, 1), (42, 1), (30, 1)]);
    assert_eq!(release.iter().map(|event| (event.code(), event.value())).collect::<Vec<_>>(), [(30, 0), (42, 0), (29, 0)]);
    assert_eq!(chord_events(&[KeyCode::KEY_LEFTSHIFT], KeyCode::KEY_LEFTSHIFT).0.len(), 1);
  }
}
