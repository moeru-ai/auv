//! Wayland foreground input backend based on `zwlr_virtual_pointer_v1` and `zwp_virtual_keyboard_v1`.
//!
//! Used on compositors such as niri that do not implement the `RemoteDesktop` portal / EIS
//! but expose the wlroots virtual pointer and keyboard protocols.
use std::collections::HashSet;
use std::io::Write as _;
use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::thread;

use auv_driver_common::error::DriverResult;
use auv_driver_common::geometry::{Point, Rect};
use auv_driver_common::input::{Click, MouseButton, Scroll};
use evdev::KeyCode;
use wayland_client::{
  Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop,
  globals::{GlobalListContents, registry_queue_init},
  protocol::{
    wl_keyboard,
    wl_output::WlOutput,
    wl_pointer::{self, AxisSource},
    wl_registry,
    wl_seat::WlSeat,
  },
};
use wayland_protocols::xdg::xdg_output::zv1::client::{
  zxdg_output_manager_v1::ZxdgOutputManagerV1,
  zxdg_output_v1::{self, ZxdgOutputV1},
};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
  zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1, zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
  zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1, zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
};
use xkbcommon::xkb;

use crate::error::{backend, invalid_input};
use crate::input::with_held_keys;
use crate::native::click::{ClickInput, ClickPlan, ClickTiming};
use crate::native::keymap::Keymap;

const EXTENT: u32 = 65_535;
const BUTTON_LEFT: u32 = 0x110;
const BUTTON_RIGHT: u32 = 0x111;
const BUTTON_MIDDLE: u32 = 0x112;
/// Standard pixel step per discrete `wl_pointer::axis_discrete` wheel notch (matching libinput/wlroots).
const AXIS_VALUE_PER_NOTCH: f64 = 15.0;

#[derive(Default)]
struct State {
  outputs: Vec<OutputInfo>,
}

struct OutputInfo {
  wl_output: WlOutput,
  logical_position: Option<(i32, i32)>,
  logical_size: Option<(i32, i32)>,
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
  fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {
  }
}
delegate_noop!(State: ignore WlSeat);
delegate_noop!(State: ignore WlOutput);
delegate_noop!(State: ignore ZxdgOutputManagerV1);
delegate_noop!(State: ignore ZwlrVirtualPointerManagerV1);
delegate_noop!(State: ignore ZwlrVirtualPointerV1);
delegate_noop!(State: ignore ZwpVirtualKeyboardManagerV1);
delegate_noop!(State: ignore ZwpVirtualKeyboardV1);

impl Dispatch<ZxdgOutputV1, usize> for State {
  fn event(state: &mut Self, _: &ZxdgOutputV1, event: zxdg_output_v1::Event, index: &usize, _: &Connection, _: &QueueHandle<Self>) {
    let Some(output) = state.outputs.get_mut(*index) else {
      return;
    };
    match event {
      zxdg_output_v1::Event::LogicalPosition { x, y } => output.logical_position = Some((x, y)),
      zxdg_output_v1::Event::LogicalSize { width, height } => output.logical_size = Some((width, height)),
      _ => {}
    }
  }
}

struct PointerTarget {
  rect: Rect,
  pointer: ZwlrVirtualPointerV1,
}

pub(crate) struct InputSession {
  // Keep the Connection alive; otherwise the compositor destroys all virtual input objects on disconnect.
  connection: Connection,
  queue: EventQueue<State>,
  state: State,
  /// TODO(wayland-virtual-output-hotplug): one pointer per output, mapped
  /// from the layout read at open. Output hotplug or mode changes are not
  /// followed; uinput follows them through `OutputLayout`, but here a change
  /// also needs the per-output virtual pointers recreated. A new layout takes
  /// effect when the input session reopens. Trigger: a caller that changes
  /// outputs while one driver session stays open.
  pointers: Vec<PointerTarget>,
  keyboard: ZwpVirtualKeyboardV1,
  keymap: Keymap,
  xkb_state: xkb::State,
  held_keys: HashSet<KeyCode>,
  held_buttons: Vec<(u32, usize)>,
  wheel_remainder: (f64, f64),
  click_timing: ClickTiming,
}

// `wayland_client::Connection` and proxies are Send; `xkb::State` is only accessed
// under exclusive `Mutex<InputSession>` ownership and never shared across threads.
unsafe impl Send for InputSession {}

impl std::fmt::Debug for InputSession {
  fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    formatter.debug_struct("WaylandVirtualInputSession").field("outputs", &self.pointers.len()).finish_non_exhaustive()
  }
}

impl InputSession {
  pub fn open(timing: crate::InputTiming) -> DriverResult<Self> {
    let connection = Connection::connect_to_env().map_err(|error| backend(format!("connect to Wayland compositor: {error}")))?;
    let (globals, mut queue) =
      registry_queue_init::<State>(&connection).map_err(|error| backend(format!("initialize Wayland registry: {error}")))?;
    let qh = queue.handle();
    let seat: WlSeat = globals.bind(&qh, 1..=9, ()).map_err(|error| backend(format!("bind wl_seat: {error}")))?;
    let pointer_manager: ZwlrVirtualPointerManagerV1 =
      globals.bind(&qh, 1..=2, ()).map_err(|error| backend(format!("bind zwlr_virtual_pointer_manager_v1: {error}")))?;
    let keyboard_manager: ZwpVirtualKeyboardManagerV1 =
      globals.bind(&qh, 1..=1, ()).map_err(|error| backend(format!("bind zwp_virtual_keyboard_manager_v1: {error}")))?;
    let output_manager: ZxdgOutputManagerV1 =
      globals.bind(&qh, 1..=3, ()).map_err(|error| backend(format!("bind zxdg_output_manager_v1: {error}")))?;

    let mut state = State::default();
    for global in globals.contents().clone_list().into_iter().filter(|global| global.interface == "wl_output") {
      state.outputs.push(OutputInfo {
        wl_output: globals.registry().bind::<WlOutput, _, _>(global.name, global.version.min(4), &qh, ()),
        logical_position: None,
        logical_size: None,
      });
    }
    if state.outputs.is_empty() {
      return Err(backend("Wayland compositor advertised no outputs"));
    }

    let xdg_outputs = state
      .outputs
      .iter()
      .enumerate()
      .map(|(index, output)| output_manager.get_xdg_output(&output.wl_output, &qh, index))
      .collect::<Vec<_>>();
    queue.roundtrip(&mut state).map_err(|error| backend(format!("read Wayland xdg-output geometry: {error}")))?;
    for xdg_output in xdg_outputs {
      xdg_output.destroy();
    }

    let mut rects = Vec::with_capacity(state.outputs.len());
    for output in &state.outputs {
      let (x, y) = output.logical_position.ok_or_else(|| backend("Wayland output is missing logical_position"))?;
      let (width, height) = output.logical_size.ok_or_else(|| backend("Wayland output is missing logical_size"))?;
      if width <= 0 || height <= 0 {
        return Err(backend(format!("Wayland output has invalid logical size {width}x{height}")));
      }
      rects.push(Rect::new(f64::from(x), f64::from(y), f64::from(width), f64::from(height)));
    }

    let pointers = if pointer_manager.version() >= 2 {
      state
        .outputs
        .iter()
        .zip(rects)
        .map(|(output, rect)| PointerTarget {
          rect,
          pointer: pointer_manager.create_virtual_pointer_with_output(Some(&seat), Some(&output.wl_output), &qh, ()),
        })
        .collect()
    } else {
      let union = union_rect(&rects).ok_or_else(|| backend("Wayland output geometry is empty"))?;
      vec![PointerTarget {
        rect: union,
        pointer: pointer_manager.create_virtual_pointer(Some(&seat), &qh, ()),
      }]
    };

    let xkb_text = Keymap::load_xkb_text()?;
    let xkb_context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let xkb_keymap = xkb::Keymap::new_from_string(&xkb_context, xkb_text.clone(), xkb::KEYMAP_FORMAT_TEXT_V1, xkb::COMPILE_NO_FLAGS)
      .ok_or_else(|| backend("compositor returned an invalid XKB keymap"))?;
    let xkb_state = xkb::State::new(&xkb_keymap);
    let keymap = Keymap::from_xkb_text(&xkb_text)?;

    let keyboard = keyboard_manager.create_virtual_keyboard(&seat, &qh, ());
    // Compositor-side xkbcommon expects a NUL-terminated keymap with the NUL included in `size`.
    let mut bytes = xkb_text.into_bytes();
    bytes.push(0);
    let keymap_fd = write_memfd(c"auv-vk", &bytes)?;
    keyboard.keymap(wl_keyboard::KeymapFormat::XkbV1 as u32, keymap_fd.as_fd(), bytes.len() as u32);
    queue.roundtrip(&mut state).map_err(|error| backend(format!("upload virtual keyboard keymap: {error}")))?;

    Ok(Self {
      connection,
      queue,
      state,
      pointers,
      keyboard,
      keymap,
      xkb_state,
      held_keys: HashSet::new(),
      held_buttons: Vec::new(),
      wheel_remainder: (0.0, 0.0),
      click_timing: timing.into(),
    })
  }

  /// Sends the queued requests and waits until the compositor has processed
  /// them, so a protocol error or a lost connection surfaces on the action
  /// that caused it.
  ///
  /// TODO(wayland-virtual-gesture-roundtrip): button, scroll and key events
  /// still wait once per event, so a click waits twice and a typed chord
  /// once per transition. Each wait is tens of microseconds, next to the
  /// tens of milliseconds of the click schedule. Flushing per event and
  /// waiting once per gesture needs the gesture boundary from the shared
  /// click plan (#547). Trigger: a typing or held-key probe that shows the
  /// per-event wait.
  fn roundtrip(&mut self) -> DriverResult<()> {
    self.queue.roundtrip(&mut self.state).map_err(|error| backend(format!("Wayland virtual input roundtrip: {error}")))?;
    Ok(())
  }

  /// TODO(wayland-virtual-motion-flush): motion still waits for the
  /// compositor, so a capture on another connection (screencopy, portal)
  /// right after a hover sees the new pointer position. Ending motion with a
  /// flush instead was measured on headless Sway 1.11: one move returned in
  /// 3–13 µs instead of 10–16 µs, and 200 back-to-back moves took 0.4–0.75 ms
  /// instead of 2.2–4.9 ms. That gives up the hover-then-capture order, so it
  /// waits for an owner decision on a flush-only motion mode for fast loops.
  pub fn move_to(&mut self, point: Point) -> DriverResult<()> {
    let rects: Vec<Rect> = self.pointers.iter().map(|target| target.rect).collect();
    let (index, x, y) = map_point_to_output(&rects, point)?;
    let time = event_time_ms();
    let pointer = &self.pointers[index].pointer;
    pointer.motion_absolute(time, x, y, EXTENT, EXTENT);
    pointer.frame();
    self.roundtrip()
  }

  pub fn button(&mut self, point: Point, button: MouseButton, down: bool) -> DriverResult<()> {
    let code = button_code(button);
    let index = if down {
      if self.held_buttons.iter().any(|(held, _)| *held == code) {
        return Ok(());
      }
      let rects: Vec<Rect> = self.pointers.iter().map(|target| target.rect).collect();
      let (index, _, _) = map_point_to_output(&rects, point)?;
      self.held_buttons.push((code, index));
      index
    } else if let Some(pos) = self.held_buttons.iter().position(|(held, _)| *held == code) {
      // For cross-monitor drags, release on the output pointer that received the press to avoid stuck buttons.
      self.held_buttons.remove(pos).1
    } else {
      return Ok(());
    };
    let time = event_time_ms();
    let pointer = &self.pointers[index].pointer;
    pointer.button(
      time,
      code,
      if down {
        wl_pointer::ButtonState::Pressed
      } else {
        wl_pointer::ButtonState::Released
      },
    );
    pointer.frame();
    self.roundtrip()
  }

  pub fn click_at(&mut self, point: Point, button: MouseButton, click: Click, modifiers: &[i32]) -> DriverResult<()> {
    let plan = ClickPlan::new(click, self.click_timing)?;
    let modifier_keys = if modifiers.is_empty() {
      Vec::new()
    } else {
      self.keymap.held_keys(modifiers)?
    };
    plan.perform(
      &modifier_keys,
      |input| match input {
        ClickInput::Move => self.move_to(point),
        ClickInput::Key { key, down } => self.key_transition(key, down),
        ClickInput::Button { down } => self.button(point, button, down),
      },
      thread::sleep,
    )
  }

  pub fn scroll_at(&mut self, point: Point, scroll: Scroll) -> DriverResult<()> {
    let (notches, remainder) = crate::native::wheel_notches(self.wheel_remainder, scroll)?;
    let rects: Vec<Rect> = self.pointers.iter().map(|target| target.rect).collect();
    let (index, x, y) = map_point_to_output(&rects, point)?;
    let time = event_time_ms();
    let pointer = &self.pointers[index].pointer;
    pointer.motion_absolute(time, x, y, EXTENT, EXTENT);
    if notches != (0, 0) {
      pointer.axis_source(AxisSource::Wheel);
      if notches.0 != 0 {
        pointer.axis_discrete(time, wl_pointer::Axis::HorizontalScroll, f64::from(notches.0) * AXIS_VALUE_PER_NOTCH, notches.0);
        pointer.axis_stop(time, wl_pointer::Axis::HorizontalScroll);
      }
      if notches.1 != 0 {
        pointer.axis_discrete(time, wl_pointer::Axis::VerticalScroll, f64::from(notches.1) * AXIS_VALUE_PER_NOTCH, notches.1);
        pointer.axis_stop(time, wl_pointer::Axis::VerticalScroll);
      }
    }
    pointer.frame();
    self.roundtrip()?;
    self.wheel_remainder = remainder;
    Ok(())
  }

  pub fn key_transition(&mut self, key: KeyCode, down: bool) -> DriverResult<()> {
    if !update_held_key(&mut self.held_keys, key, down) {
      return Ok(());
    }
    let time = event_time_ms();
    self.keyboard.key(time, u32::from(key.0), if down { 1 } else { 0 });
    // XKB evdev keycodes are offset by +8; modifiers must be synced explicitly or chords are ignored.
    let changed = self.xkb_state.update_key(
      xkb::Keycode::new(u32::from(key.0) + 8),
      if down {
        xkb::KeyDirection::Down
      } else {
        xkb::KeyDirection::Up
      },
    );
    if changed != 0 {
      self.keyboard.modifiers(
        self.xkb_state.serialize_mods(xkb::STATE_MODS_DEPRESSED),
        self.xkb_state.serialize_mods(xkb::STATE_MODS_LATCHED),
        self.xkb_state.serialize_mods(xkb::STATE_MODS_LOCKED),
        self.xkb_state.serialize_layout(xkb::STATE_LAYOUT_EFFECTIVE),
      );
    }
    self.roundtrip()
  }

  pub fn key_chord(&mut self, layout: &Keymap, modifiers: &[i32], key: i32) -> DriverResult<()> {
    let presses = layout.chord_keys(modifiers, key)?;
    with_held_keys(&presses, |key, down| self.key_transition(key, down), || Ok(()))
  }

  pub fn keymap(&self) -> DriverResult<Keymap> {
    Ok(self.keymap.clone())
  }

  pub fn validate_keys(&self, layout: &Keymap, keys: &[i32]) -> DriverResult<()> {
    for key in keys {
      layout.stroke(*key)?;
    }
    Ok(())
  }
}

impl Drop for InputSession {
  fn drop(&mut self) {
    let time = event_time_ms();
    while let Some((code, index)) = self.held_buttons.pop() {
      let pointer = &self.pointers[index].pointer;
      pointer.button(time, code, wl_pointer::ButtonState::Released);
      pointer.frame();
    }
    let keys: Vec<KeyCode> = self.held_keys.drain().collect();
    let mut mods_changed = false;
    for key in keys {
      self.keyboard.key(time, u32::from(key.0), 0);
      mods_changed |= self.xkb_state.update_key(xkb::Keycode::new(u32::from(key.0) + 8), xkb::KeyDirection::Up) != 0;
    }
    if mods_changed {
      self.keyboard.modifiers(
        self.xkb_state.serialize_mods(xkb::STATE_MODS_DEPRESSED),
        self.xkb_state.serialize_mods(xkb::STATE_MODS_LATCHED),
        self.xkb_state.serialize_mods(xkb::STATE_MODS_LOCKED),
        self.xkb_state.serialize_layout(xkb::STATE_LAYOUT_EFFECTIVE),
      );
    }
    for target in &self.pointers {
      target.pointer.destroy();
    }
    self.keyboard.destroy();
    let _ = self.connection.flush();
  }
}

fn button_code(button: MouseButton) -> u32 {
  match button {
    MouseButton::Left => BUTTON_LEFT,
    MouseButton::Right => BUTTON_RIGHT,
    MouseButton::Middle => BUTTON_MIDDLE,
  }
}

fn update_held_key(held: &mut HashSet<KeyCode>, key: KeyCode, down: bool) -> bool {
  if down {
    held.insert(key)
  } else {
    held.remove(&key)
  }
}

fn write_memfd(name: &std::ffi::CStr, bytes: &[u8]) -> DriverResult<OwnedFd> {
  // SAFETY: `name` is a valid NUL-terminated C string; negative return values fail immediately.
  let raw = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC) };
  if raw < 0 {
    return Err(backend(format!("create keymap memfd: {}", std::io::Error::last_os_error())));
  }
  // SAFETY: `raw` is a freshly created fd uniquely owned by this scope.
  let mut file = unsafe { std::fs::File::from_raw_fd(raw) };
  file.write_all(bytes).map_err(|error| backend(format!("write keymap memfd: {error}")))?;
  Ok(OwnedFd::from(file))
}

fn union_rect(rects: &[Rect]) -> Option<Rect> {
  let first = rects.first()?;
  let mut min_x = first.origin.x;
  let mut min_y = first.origin.y;
  let mut max_x = first.origin.x + first.size.width;
  let mut max_y = first.origin.y + first.size.height;
  for rect in &rects[1..] {
    min_x = min_x.min(rect.origin.x);
    min_y = min_y.min(rect.origin.y);
    max_x = max_x.max(rect.origin.x + rect.size.width);
    max_y = max_y.max(rect.origin.y + rect.size.height);
  }
  Some(Rect::new(min_x, min_y, max_x - min_x, max_y - min_y))
}

fn rect_contains_point_half_open(rect: Rect, point: Point) -> bool {
  point.x >= rect.origin.x
    && point.y >= rect.origin.y
    && point.x < rect.origin.x + rect.size.width
    && point.y < rect.origin.y + rect.size.height
}

fn rect_contains_point_closed(rect: Rect, point: Point) -> bool {
  point.x >= rect.origin.x
    && point.y >= rect.origin.y
    && point.x <= rect.origin.x + rect.size.width
    && point.y <= rect.origin.y + rect.size.height
}

fn map_point_to_output(rects: &[Rect], point: Point) -> DriverResult<(usize, u32, u32)> {
  if !point.x.is_finite() || !point.y.is_finite() {
    return Err(invalid_input("Wayland pointer target must be finite"));
  }
  let valid = |rect: &&Rect| rect.size.width > 0.0 && rect.size.height > 0.0;
  // Prefer half-open bounds [min, max) so shared multi-monitor edges route to the
  // adjacent output's origin; fall back to closed bounds [min, max] for outer edges.
  let (index, rect) = rects
    .iter()
    .enumerate()
    .find(|(_, rect)| valid(rect) && rect_contains_point_half_open(**rect, point))
    .or_else(|| rects.iter().enumerate().find(|(_, rect)| valid(rect) && rect_contains_point_closed(**rect, point)))
    .ok_or_else(|| invalid_input(format!("no Wayland output contains point {point:?}")))?;
  let nx = ((point.x - rect.origin.x) / rect.size.width).clamp(0.0, 1.0);
  let ny = ((point.y - rect.origin.y) / rect.size.height).clamp(0.0, 1.0);
  Ok((index, (nx * f64::from(EXTENT)).round() as u32, (ny * f64::from(EXTENT)).round() as u32))
}

/// Timestamp for virtual pointer and keyboard requests, in `CLOCK_MONOTONIC`
/// milliseconds truncated to `u32`.
///
/// NOTICE(wayland-virtual-input-clock): the protocol XML only says "timestamp
/// with millisecond granularity", but wlroots forwards the value verbatim
/// (`types/wlr_virtual_pointer_v1.c`, `types/wlr_virtual_keyboard_v1.c`:
/// `.time_msec = time`) into the same seat event stream that its libinput
/// backend feeds with `usec_to_msec(libinput_event_*_get_time_usec())`
/// (`backend/libinput/pointer.c`, `keyboard.c`), and libinput selects
/// `CLOCK_MONOTONIC` for evdev devices (`src/evdev.c`:
/// `libevdev_set_clock_id(device->evdev, CLOCK_MONOTONIC)`). A
/// session-relative base made clients on the same seat see time jump back by
/// about 1.7e9 ms between AUV and physical devices. The `u32` truncation wraps
/// every ~49.7 days, the same as wlroots' own `usec_to_msec`; clients compare
/// these times with wrapping arithmetic.
fn event_time_ms() -> u32 {
  (super::monotonic_micros() / 1_000) as u32
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn event_time_ms_uses_clock_monotonic_milliseconds() {
    // ROOT CAUSE:
    //
    // If an input session had been open for a while, its virtual pointer and
    // keyboard events carried milliseconds since the session opened, while
    // libinput devices on the same seat carried CLOCK_MONOTONIC milliseconds.
    //
    // Before the fix, osu!lazer saw button times near 147,660 ms next to
    // menu-driver times near 1,685,385,662 ms on the same seat.
    // The fix keeps every event time on CLOCK_MONOTONIC milliseconds.
    let mut now = libc::timespec {
      tv_sec: 0,
      tv_nsec: 0,
    };
    // SAFETY: `now` points to valid writable memory.
    unsafe {
      libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now);
    }
    let expected = ((now.tv_sec as u64) * 1_000 + (now.tv_nsec as u64) / 1_000_000) as u32;
    let stamped = event_time_ms();
    assert!(stamped.wrapping_sub(expected) < 50, "stamped {stamped} ms, CLOCK_MONOTONIC {expected} ms");
  }

  #[test]
  fn maps_points_across_dual_outputs_with_boundary_clamping() {
    let rects = [
      Rect::new(0.0, 0.0, 1000.0, 1600.0),
      Rect::new(1000.0, 0.0, 3792.0, 1600.0),
    ];
    assert_eq!(map_point_to_output(&rects, Point::new(0.0, 0.0)).unwrap(), (0, 0, 0));
    assert_eq!(map_point_to_output(&rects, Point::new(500.0, 800.0)).unwrap(), (0, 32_768, 32_768));
    assert_eq!(map_point_to_output(&rects, Point::new(1000.0, 1600.0)).unwrap(), (0, 65_535, 65_535));
    assert_eq!(map_point_to_output(&rects, Point::new(4792.0, 1600.0)).unwrap(), (1, 65_535, 65_535));
    assert!(map_point_to_output(&rects, Point::new(-1.0, 0.0)).is_err());
    assert!(map_point_to_output(&rects, Point::new(5000.0, 0.0)).is_err());
    assert!(map_point_to_output(&rects, Point::new(f64::NAN, 0.0)).is_err());
  }

  #[test]
  fn union_rect_covers_all_outputs() {
    let rects = [
      Rect::new(0.0, 0.0, 1000.0, 1600.0),
      Rect::new(1000.0, 0.0, 3792.0, 1600.0),
    ];
    assert_eq!(union_rect(&rects), Some(Rect::new(0.0, 0.0, 4792.0, 1600.0)));
    assert_eq!(union_rect(&[]), None);
  }

  #[test]
  fn held_key_tracking_is_idempotent() {
    let mut held = HashSet::new();
    assert!(update_held_key(&mut held, KeyCode::KEY_A, true));
    assert!(!update_held_key(&mut held, KeyCode::KEY_A, true));
    assert!(update_held_key(&mut held, KeyCode::KEY_A, false));
    assert!(!update_held_key(&mut held, KeyCode::KEY_A, false));
  }

  #[test]
  fn routes_shared_output_edge_to_adjacent_output_origin() {
    let horizontal = [
      Rect::new(0.0, 0.0, 1000.0, 1600.0),
      Rect::new(1000.0, 0.0, 3792.0, 1600.0),
    ];
    assert_eq!(map_point_to_output(&horizontal, Point::new(1000.0, 0.0)).unwrap(), (1, 0, 0));
    assert_eq!(map_point_to_output(&horizontal, Point::new(1000.0, 800.0)).unwrap(), (1, 0, 32_768));

    let vertical = [
      Rect::new(0.0, 0.0, 1920.0, 1080.0),
      Rect::new(0.0, 1080.0, 1920.0, 1080.0),
    ];
    assert_eq!(map_point_to_output(&vertical, Point::new(960.0, 1080.0)).unwrap(), (1, 32_768, 0));

    let asymmetric = [
      Rect::new(0.0, 0.0, 1000.0, 1600.0),
      Rect::new(1000.0, 0.0, 2000.0, 2000.0),
    ];
    assert_eq!(map_point_to_output(&asymmetric, Point::new(1000.0, 1600.0)).unwrap(), (1, 0, 52_428));
  }
}
