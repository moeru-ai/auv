//! Resolve requested keysyms using the compositor's actual keyboard layout.
use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd};
use std::os::unix::fs::FileExt;

use auv_driver_common::error::DriverResult;
use evdev::{AttributeSet, KeyCode};
use wayland_client::{
  Connection, Dispatch, Proxy, QueueHandle, WEnum,
  globals::{GlobalListContents, registry_queue_init},
  protocol::{wl_keyboard, wl_registry, wl_seat},
};
use xkbcommon::xkb;

use crate::error::{backend, invalid_input};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Stroke {
  pub key: KeyCode,
  pub shift: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct Keymap {
  layouts: Vec<HashMap<i32, Stroke>>,
  group: usize,
}

impl Keymap {
  pub fn load() -> DriverResult<Self> {
    Self::from_xkb_text(&Self::load_xkb_text()?)
  }

  /// Reads raw XKB keymap text from the compositor's `wl_keyboard`, or
  /// compiles the default XKB map when the seat has no keyboard.
  ///
  /// Every Wayland keymap read goes through here, so the uinput and virtual
  /// keyboard backends share one keyboardless-seat decision.
  pub(crate) fn load_xkb_text() -> DriverResult<String> {
    let connection = Connection::connect_to_env().map_err(|error| backend(format!("connect to Wayland keyboard: {error}")))?;
    let (globals, mut queue) = registry_queue_init::<KeyboardState>(&connection).map_err(|error| backend(error.to_string()))?;
    let qh = queue.handle();
    let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=8, ()).map_err(|error| backend(format!("bind Wayland seat: {error}")))?;
    let mut state = KeyboardState::default();
    // The compositor answers the bind with wl_seat.capabilities; read it
    // before deciding whether a wl_keyboard may be requested.
    queue.roundtrip(&mut state).map_err(|error| backend(format!("read Wayland seat capabilities: {error}")))?;
    let text = match KeymapSource::for_seat(state.capabilities) {
      KeymapSource::SeatKeyboard => {
        let keyboard = seat.get_keyboard(&qh, ());
        queue.roundtrip(&mut state).map_err(|error| backend(format!("read Wayland keymap: {error}")))?;
        if state.keymap.is_none() {
          // NOTICE: while another client's zwp_virtual_keyboard is open,
          // headless Sway 1.10 advertises the keyboard capability but sends
          // no wl_keyboard.keymap within one roundtrip (seen on neko-gpu-1,
          // 2026-12-24, with a daemon Runner holding a virtual keyboard).
          // Give it one more roundtrip, then compile the same default map
          // Sway itself uses for seats it configures from XKB_DEFAULT_*.
          // Remove once such a compositor is shown to always send the map.
          queue.roundtrip(&mut state).map_err(|error| backend(format!("read Wayland keymap: {error}")))?;
        }
        if keyboard.version() >= 3 {
          keyboard.release();
        }
        match state.keymap.take() {
          Some(text) => text,
          None => default_xkb_text(),
        }
      }
      KeymapSource::Default => default_xkb_text(),
    };
    if seat.version() >= 5 {
      seat.release();
    }
    text
  }

  pub(crate) fn from_xkb_text(text: &str) -> DriverResult<Self> {
    Self::from_xkb(&Self::parse_xkb(text)?)
  }

  fn parse_xkb(text: &str) -> DriverResult<xkb::Keymap> {
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    xkb::Keymap::new_from_string(&context, text.to_owned(), xkb::KEYMAP_FORMAT_TEXT_V1, xkb::COMPILE_NO_FLAGS)
      .ok_or_else(|| backend("compositor returned an invalid XKB keymap"))
  }

  /// Reads the XKB text from the EIS keymap descriptor. EIS descriptors can
  /// share a file offset with the compositor, so use positional reads.
  pub(crate) fn from_fd(fd: BorrowedFd<'_>, size: u32) -> DriverResult<Self> {
    if size > 4 * 1024 * 1024 {
      return Err(backend("EIS XKB keymap is larger than 4 MiB"));
    }
    let mut bytes = vec![0; size as usize];
    let mut offset = 0;
    while offset < bytes.len() {
      // SAFETY: `bytes[offset..]` is writable and `fd` is a borrowed descriptor.
      let read = unsafe { libc::pread(fd.as_raw_fd(), bytes[offset..].as_mut_ptr().cast(), bytes.len() - offset, offset as libc::off_t) };
      if read < 0 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::Interrupted {
          continue;
        }
        return Err(backend(format!("read EIS XKB keymap fd: {error}")));
      }
      if read == 0 {
        break;
      }
      offset += read as usize;
    }
    bytes.truncate(offset);
    let text = String::from_utf8(bytes).map_err(|error| backend(format!("decode EIS XKB keymap: {error}")))?;
    Self::from_xkb_grouped(&Self::parse_xkb(text.trim_end_matches('\0'))?)
  }

  /// Resolve held modifier keysyms and add Shift when a stroke needs it.
  pub(crate) fn held_keys(&self, symbols: &[i32]) -> DriverResult<Vec<KeyCode>> {
    let strokes = symbols.iter().map(|symbol| self.stroke(*symbol)).collect::<DriverResult<Vec<_>>>()?;
    let mut keys = strokes.iter().map(|stroke| stroke.key).collect::<Vec<_>>();
    if strokes.iter().any(|stroke| stroke.shift) {
      let shift = self.stroke(crate::input::keysym::SHIFT_L)?.key;
      if !keys.contains(&shift) {
        keys.insert(0, shift);
      }
    }
    Ok(keys)
  }

  /// Resolve a chord into the keys to hold. Release them in reverse order so
  /// the action key goes up before its modifiers.
  pub(crate) fn chord_keys(&self, modifiers: &[i32], key: i32) -> DriverResult<Vec<KeyCode>> {
    let stroke = self.stroke(key)?;
    let held = modifiers.iter().map(|key| self.stroke(*key)).collect::<DriverResult<Vec<_>>>()?;
    let needs_shift = stroke.shift || held.iter().any(|stroke| stroke.shift);
    let mut presses = held.iter().map(|stroke| stroke.key).collect::<Vec<_>>();
    if needs_shift {
      let shift = self.stroke(crate::input::keysym::SHIFT_L)?.key;
      if !presses.contains(&shift) {
        presses.insert(0, shift);
      }
    }
    if !presses.contains(&stroke.key) {
      presses.push(stroke.key);
    }
    Ok(presses)
  }

  fn from_xkb(map: &xkb::Keymap) -> DriverResult<Self> {
    // TODO(uinput-layout-group): uinput has no focused-seat group source, so
    // keep only mappings that are identical in every layout. EIS uses
    // from_xkb_grouped with its group event.
    let layouts = Self::layouts(map);
    let Some(first) = layouts.first() else {
      return Err(backend("compositor returned an empty XKB keymap"));
    };
    let mut shared = first.clone();
    for other in &layouts[1..] {
      shared.retain(|symbol, stroke| other.get(symbol) == Some(stroke));
    }
    Ok(Self {
      layouts: vec![shared],
      group: 0,
    })
  }

  fn from_xkb_grouped(map: &xkb::Keymap) -> DriverResult<Self> {
    let layouts = Self::layouts(map);
    if layouts.is_empty() {
      return Err(backend("compositor returned an empty XKB keymap"));
    }
    Ok(Self { layouts, group: 0 })
  }

  fn layouts(map: &xkb::Keymap) -> Vec<HashMap<i32, Stroke>> {
    (0..map.num_layouts()).map(|layout| Self::for_layout(map, layout)).collect()
  }

  fn for_layout(map: &xkb::Keymap, layout: u32) -> HashMap<i32, Stroke> {
    let shift = map.mod_get_index(xkb::MOD_NAME_SHIFT);
    let shift_mask = 1_u32.checked_shl(shift).unwrap_or(0);
    let mut strokes = HashMap::new();
    for code in map.min_keycode().raw()..=map.max_keycode().raw() {
      // XKB's evdev rules use the kernel code plus eight.
      let Some(evdev_code) = code.checked_sub(8).and_then(|code| u16::try_from(code).ok()) else {
        continue;
      };
      let key = xkb::Keycode::new(code);
      for level in 0..map.num_levels_for_key(key, layout) {
        let mut masks = [0; 16];
        let count = map.key_get_mods_for_level(key, layout, level, &mut masks);
        let mask = masks[..count].iter().copied().filter(|mask| *mask == 0 || (shift_mask != 0 && *mask == shift_mask)).min();
        let Some(mask) = mask else {
          continue;
        };
        for symbol in map.key_get_syms_by_level(key, layout, level) {
          let stroke = Stroke {
            key: KeyCode(evdev_code),
            shift: mask != 0,
          };
          strokes
            .entry(symbol.raw() as i32)
            .and_modify(|existing: &mut Stroke| {
              if existing.shift && !stroke.shift {
                *existing = stroke;
              }
            })
            .or_insert(stroke);
        }
      }
    }
    strokes
  }

  /// Follow the compositor's effective keyboard group. An out-of-range group
  /// is ignored so a fallback keymap with one layout remains usable.
  pub(crate) fn set_group(&mut self, group: u32) {
    if (group as usize) < self.layouts.len() {
      self.group = group as usize;
    }
  }

  pub fn stroke(&self, symbol: i32) -> DriverResult<Stroke> {
    let layout = self.layouts.get(self.group).ok_or_else(|| backend("active XKB group is outside the loaded keymap"))?;
    layout
      .get(&symbol)
      .copied()
      .ok_or_else(|| invalid_input(format!("keysym {symbol:#x} has no unshifted/Shift mapping in the current XKB layout")))
  }

  /// A uinput device's capabilities are fixed at creation, even when the
  /// compositor later supplies a different map. Reject unadvertised strokes
  /// before emitting any part of the operation (including synthesized Shift).
  pub fn validate_keys(&self, symbols: &[i32], supported: &AttributeSet<KeyCode>) -> DriverResult<()> {
    for symbol in symbols {
      let stroke = self.stroke(*symbol)?;
      if !supported.contains(stroke.key) {
        return Err(invalid_input(format!(
          "keysym {symbol:#x} requires key {} absent from this uinput device; reopen the driver session",
          stroke.key.0
        )));
      }
      if stroke.shift && !supported.contains(self.stroke(crate::input::keysym::SHIFT_L)?.key) {
        return Err(invalid_input("the current Shift mapping is absent from this uinput device; reopen the driver session"));
      }
    }
    Ok(())
  }

  pub fn keys(&self) -> impl Iterator<Item = KeyCode> + '_ {
    self.layouts.iter().flat_map(|layout| layout.values()).map(|stroke| stroke.key)
  }
}

/// Where the XKB map for synthesized keys comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeymapSource {
  /// Read the compositor's map through `wl_seat.get_keyboard`.
  SeatKeyboard,
  /// Compile the default XKB map locally.
  Default,
}

impl KeymapSource {
  /// `wl_seat.get_keyboard` on a seat that never had the keyboard capability
  /// is a `missing_capability` protocol error, which Sway enforces. A headless
  /// Sway seat has no keyboard until AUV's own virtual keyboard or uinput
  /// device appears, so such a seat must not request one. A seat that sent no
  /// capabilities event is treated the same way: requesting a keyboard
  /// without evidence risks a fatal error for no gain.
  fn for_seat(capabilities: Option<wl_seat::Capability>) -> Self {
    match capabilities {
      Some(capabilities) if capabilities.contains(wl_seat::Capability::Keyboard) => Self::SeatKeyboard,
      _ => Self::Default,
    }
  }
}

/// Compiles the XKB map a keyboardless seat starts from.
///
/// NOTICE: empty rule names let xkbcommon apply `XKB_DEFAULT_RULES`,
/// `XKB_DEFAULT_MODEL`, `XKB_DEFAULT_LAYOUT`, `XKB_DEFAULT_VARIANT` and
/// `XKB_DEFAULT_OPTIONS`, then its built-in default (`evdev`/`pc105`/`us`).
/// Sway configures new keyboards from the same variables, so AUV's map matches
/// the one the compositor gives AUV's device unless the Sway config sets an
/// `input` layout. TODO(linux-keymap-layout): no layout option is exposed
/// because no caller needs a non-default layout on a keyboardless seat yet;
/// add one when an owner-approved slice names that need.
fn default_xkb_text() -> DriverResult<String> {
  let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
  let map = xkb::Keymap::new_from_names(&context, "", "", "", "", None, xkb::COMPILE_NO_FLAGS)
    .ok_or_else(|| backend("compile the default XKB keymap for a keyboardless Wayland seat"))?;
  Ok(map.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1))
}

#[derive(Default)]
struct KeyboardState {
  capabilities: Option<wl_seat::Capability>,
  keymap: Option<DriverResult<String>>,
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for KeyboardState {
  fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {
  }
}
impl Dispatch<wl_seat::WlSeat, ()> for KeyboardState {
  fn event(state: &mut Self, _: &wl_seat::WlSeat, event: wl_seat::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
    if let wl_seat::Event::Capabilities { capabilities } = event {
      // Unknown bits come from a newer protocol; keep the known ones.
      state.capabilities = Some(match capabilities {
        WEnum::Value(capabilities) => capabilities,
        WEnum::Unknown(bits) => wl_seat::Capability::from_bits_truncate(bits),
      });
    }
  }
}
impl Dispatch<wl_keyboard::WlKeyboard, ()> for KeyboardState {
  fn event(state: &mut Self, _: &wl_keyboard::WlKeyboard, event: wl_keyboard::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
    if let wl_keyboard::Event::Keymap { format, fd, size } = event {
      state.keymap = Some((|| {
        if format != WEnum::Value(wl_keyboard::KeymapFormat::XkbV1) || size > 4 * 1024 * 1024 {
          return Err(backend("unsupported Wayland keymap format or size"));
        }
        read_keymap(&File::from(fd), size)
      })());
    }
  }
}

/// The compositor may send duplicated descriptors sharing a file offset.
/// Positional reads preserve that offset and allow subsequent connections.
fn read_keymap(file: &File, size: u32) -> DriverResult<String> {
  let mut bytes = vec![0; size as usize];
  file.read_exact_at(&mut bytes, 0).map_err(|error| backend(format!("read XKB keymap fd: {error}")))?;
  let text = String::from_utf8(bytes).map_err(|error| backend(format!("decode XKB keymap: {error}")))?;
  Ok(text.trim_end_matches('\0').to_owned())
}

#[cfg(test)]
mod tests {
  use super::*;

  fn test_keymap(strokes: HashMap<i32, Stroke>) -> Keymap {
    Keymap {
      layouts: vec![strokes],
      group: 0,
    }
  }

  // ROOT CAUSE: GNOME duplicates a keymap FD with a shared offset. Sequential
  // reads exhausted it, so later connections received an empty keymap.
  #[test]
  fn repeated_reads_ignore_shared_descriptor_offset() {
    use std::io::{Seek, SeekFrom, Write};
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(b"keymap\0").unwrap();
    file.seek(SeekFrom::End(0)).unwrap();
    let duplicate = file.try_clone().unwrap();
    assert_eq!(read_keymap(&file, 7).unwrap(), "keymap");
    assert_eq!(read_keymap(&duplicate, 7).unwrap(), "keymap");
    assert_eq!(file.stream_position().unwrap(), 7);
  }

  // ROOT CAUSE: refreshing an XKB map does not update a uinput device's
  // advertised keys. Such events can be silently ignored by the kernel.
  #[test]
  fn changed_mapping_rejects_keys_absent_from_existing_device() {
    let map = test_keymap(HashMap::from([
      (
        'a' as i32,
        Stroke {
          key: KeyCode::KEY_B,
          shift: false,
        },
      ),
      (
        'A' as i32,
        Stroke {
          key: KeyCode::KEY_A,
          shift: true,
        },
      ),
      (
        crate::input::keysym::SHIFT_L,
        Stroke {
          key: KeyCode::KEY_LEFTSHIFT,
          shift: false,
        },
      ),
    ]));
    let supported: AttributeSet<KeyCode> = [KeyCode::KEY_A].into_iter().collect();
    assert!(map.validate_keys(&['a' as i32], &supported).is_err());
    assert!(map.validate_keys(&['A' as i32], &supported).is_err());
    let supported = [KeyCode::KEY_A, KeyCode::KEY_B, KeyCode::KEY_LEFTSHIFT].into_iter().collect();
    assert!(map.validate_keys(&['a' as i32, 'A' as i32], &supported).is_ok());
  }

  #[test]
  fn chords_add_shift_once_and_release_order_is_reverse_of_presses() {
    let map = test_keymap(HashMap::from([
      (
        'a' as i32,
        Stroke {
          key: KeyCode::KEY_A,
          shift: false,
        },
      ),
      (
        'A' as i32,
        Stroke {
          key: KeyCode::KEY_A,
          shift: true,
        },
      ),
      (
        crate::input::keysym::SHIFT_L,
        Stroke {
          key: KeyCode::KEY_LEFTSHIFT,
          shift: false,
        },
      ),
      (
        crate::input::keysym::CONTROL_L,
        Stroke {
          key: KeyCode::KEY_LEFTCTRL,
          shift: false,
        },
      ),
    ]));
    assert_eq!(map.chord_keys(&[], 'a' as i32).unwrap(), [KeyCode::KEY_A]);
    assert_eq!(map.chord_keys(&[], 'A' as i32).unwrap(), [KeyCode::KEY_LEFTSHIFT, KeyCode::KEY_A]);
    assert_eq!(map.chord_keys(&[crate::input::keysym::SHIFT_L], 'A' as i32).unwrap(), [KeyCode::KEY_LEFTSHIFT, KeyCode::KEY_A]);
    assert_eq!(map.chord_keys(&[crate::input::keysym::CONTROL_L], 'a' as i32).unwrap(), [KeyCode::KEY_LEFTCTRL, KeyCode::KEY_A]);
    assert_eq!(map.held_keys(&['A' as i32]).unwrap(), [KeyCode::KEY_LEFTSHIFT, KeyCode::KEY_A]);
    assert_eq!(map.held_keys(&[crate::input::keysym::CONTROL_L]).unwrap(), [KeyCode::KEY_LEFTCTRL]);
  }

  // ROOT CAUSE:
  //
  // If the Wayland seat had no keyboard (headless Sway before AUV creates its
  // own device), opening uinput or virtual keyboard input failed because
  // `load_xkb_text` always sent `wl_seat.get_keyboard`, a fatal
  // `missing_capability` protocol error.
  //
  // Before the fix, every keymap read requested a wl_keyboard.
  // The fix requests one only when the seat advertises a keyboard.
  #[test]
  fn keyboardless_seats_use_the_default_keymap_instead_of_get_keyboard() {
    use wl_seat::Capability;
    assert_eq!(KeymapSource::for_seat(Some(Capability::Keyboard)), KeymapSource::SeatKeyboard);
    assert_eq!(KeymapSource::for_seat(Some(Capability::Pointer | Capability::Keyboard)), KeymapSource::SeatKeyboard);
    assert_eq!(KeymapSource::for_seat(Some(Capability::Pointer)), KeymapSource::Default);
    assert_eq!(KeymapSource::for_seat(Some(Capability::empty())), KeymapSource::Default);
    assert_eq!(KeymapSource::for_seat(None), KeymapSource::Default);
  }

  #[test]
  fn default_keymap_maps_latin_keys_and_shift() {
    let map = Keymap::from_xkb_text(&default_xkb_text().unwrap()).unwrap();
    assert_eq!(map.held_keys(&['a' as i32]).unwrap(), [KeyCode::KEY_A]);
    assert_eq!(map.chord_keys(&[], 'A' as i32).unwrap(), [KeyCode::KEY_LEFTSHIFT, KeyCode::KEY_A]);
    assert_eq!(map.stroke(crate::input::keysym::CONTROL_L).unwrap().key, KeyCode::KEY_LEFTCTRL);
  }

  #[test]
  fn shared_layouts_only_allow_agreed_strokes() {
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let map = xkb::Keymap::new_from_names(&context, "", "", "us,de", "", None, xkb::COMPILE_NO_FLAGS).unwrap();
    let map = Keymap::from_xkb(&map).unwrap();
    assert_eq!(map.stroke('a' as i32).unwrap().key, KeyCode::KEY_A);
    assert!(map.stroke('y' as i32).is_err());
  }

  #[test]
  fn grouped_layout_uses_the_active_compositor_group() {
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let map = xkb::Keymap::new_from_names(&context, "", "", "us,de", "", None, xkb::COMPILE_NO_FLAGS).unwrap();
    let mut map = Keymap::from_xkb_grouped(&map).unwrap();
    assert_eq!(map.stroke('y' as i32).unwrap().key, KeyCode::KEY_Y);
    assert_eq!(map.held_keys(&['y' as i32]).unwrap(), [KeyCode::KEY_Y]);
    map.set_group(1);
    assert_eq!(map.stroke('y' as i32).unwrap().key, KeyCode::KEY_Z);
    assert_eq!(map.held_keys(&['y' as i32]).unwrap(), [KeyCode::KEY_Z]);
    assert_eq!(map.chord_keys(&[], 'y' as i32).unwrap(), [KeyCode::KEY_Z]);
    map.set_group(2);
    assert_eq!(map.stroke('y' as i32).unwrap().key, KeyCode::KEY_Z);
  }

  #[test]
  fn character_mapping_respects_compositor_layout_and_shift() {
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let us = xkb::Keymap::new_from_names(&context, "", "", "us", "", None, xkb::COMPILE_NO_FLAGS).unwrap();
    let de = xkb::Keymap::new_from_names(&context, "", "", "de", "", None, xkb::COMPILE_NO_FLAGS).unwrap();
    let us = Keymap::from_xkb(&us).unwrap();
    let de = Keymap::from_xkb(&de).unwrap();
    assert_eq!(us.stroke('y' as i32).unwrap().key, KeyCode::KEY_Y);
    assert_eq!(de.stroke('y' as i32).unwrap().key, KeyCode::KEY_Z);
    assert_eq!(
      us.stroke('A' as i32).unwrap(),
      Stroke {
        key: KeyCode::KEY_A,
        shift: true
      }
    );
    assert_eq!(
      us.stroke('!' as i32).unwrap(),
      Stroke {
        key: KeyCode::KEY_1,
        shift: true
      }
    );
    assert!(us.stroke(0x1008ffff).is_err());
  }
}
