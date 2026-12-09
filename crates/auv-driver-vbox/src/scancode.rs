//! PS/2 Set-1 scancode encoding for VirtualBox `IKeyboard::PutScancodes`
//! and `VBoxManage controlvm <vm> keyboardputscancode`.

use std::str::FromStr;

use auv_driver_common::{ClickModifiers, DriverError, DriverResult, Key, Keysym, Modifier, PressKeysOptions, split_key_combination};

/// A single PS/2 Set-1 key scancode (normal or `0xE0`-extended).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Scancode {
  pub extended: bool,
  pub code: u8,
}

impl Scancode {
  pub const fn normal(code: u8) -> Self {
    Self {
      extended: false,
      code,
    }
  }

  pub const fn extended(code: u8) -> Self {
    Self {
      extended: true,
      code,
    }
  }

  pub fn push_make(self, out: &mut Vec<u8>) {
    if self.extended {
      out.push(0xE0);
    }
    out.push(self.code);
  }

  pub fn push_break(self, out: &mut Vec<u8>) {
    if self.extended {
      out.push(0xE0);
    }
    out.push(self.code | 0x80);
  }

  pub fn make_bytes(self) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(if self.extended { 2 } else { 1 });
    self.push_make(&mut bytes);
    bytes
  }

  pub fn break_bytes(self) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(if self.extended { 2 } else { 1 });
    self.push_break(&mut bytes);
    bytes
  }
}

pub const LSHIFT: Scancode = Scancode::normal(0x2A);
pub const RSHIFT: Scancode = Scancode::normal(0x36);
pub const LCTRL: Scancode = Scancode::normal(0x1D);
pub const RCTRL: Scancode = Scancode::extended(0x1D);
pub const LALT: Scancode = Scancode::normal(0x38);
pub const RALT: Scancode = Scancode::extended(0x38);
pub const LMETA: Scancode = Scancode::extended(0x5B);
pub const RMETA: Scancode = Scancode::extended(0x5C);
pub const RETURN: Scancode = Scancode::normal(0x1C);
pub const BACKSPACE: Scancode = Scancode::normal(0x0E);
pub const KEY_A: Scancode = Scancode::normal(0x1E);
pub const KEY_C: Scancode = Scancode::normal(0x2E);
pub const KEY_V: Scancode = Scancode::normal(0x2F);

/// Encodes a chord (make in forward order, break in reverse order).
pub fn encode_chord(keys: &[Scancode]) -> Vec<u8> {
  let mut out = Vec::with_capacity(keys.len() * 4);
  for &key in keys {
    key.push_make(&mut out);
  }
  for &key in keys.iter().rev() {
    key.push_break(&mut out);
  }
  out
}

/// Formats scancode bytes as lowercase two-digit hex tokens for `keyboardputscancode`.
pub fn format_hex(bytes: &[u8]) -> Vec<String> {
  bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub fn click_modifier_scancodes(modifiers: ClickModifiers) -> Vec<Scancode> {
  [
    (modifiers.shift, LSHIFT),
    (modifiers.control, LCTRL),
    (modifiers.alt, LALT),
    (modifiers.meta, LMETA),
  ]
  .into_iter()
  .filter_map(|(enabled, code)| enabled.then_some(code))
  .collect()
}

/// Parses a single key or `+`-delimited shortcut string (e.g. `ctrl+shift+v`).
pub fn parse_key_chord(raw: &str) -> DriverResult<Vec<Scancode>> {
  let trimmed = raw.trim();
  if trimmed.is_empty() {
    return Err(invalid("key must not be empty"));
  }
  let parts = split_key_combination(trimmed);
  resolve_key_combination(&PressKeysOptions {
    keys: parts,
    ..Default::default()
  })
}

/// Validates and resolves a key combination (`PressKeysOptions`) into PS/2 Set-1 scancodes.
pub fn resolve_key_combination(options: &PressKeysOptions) -> DriverResult<Vec<Scancode>> {
  if options.keys.is_empty() || !(1..=255).contains(&options.count) || (options.count > 1 && options.interval.is_zero()) {
    return Err(invalid("keys must not be empty; count must be 1..255 and repeated presses require a positive interval"));
  }

  let mut codes = Vec::with_capacity(options.keys.len() + 1);
  let mut saw_ordinary = false;

  for raw in &options.keys {
    if let Some(modifier) = resolve_modifier_name(raw) {
      if saw_ordinary {
        return Err(invalid("modifiers must precede ordinary keys"));
      }
      if codes.contains(&modifier) {
        return Err(invalid("a combination cannot contain duplicate keys"));
      }
      codes.push(modifier);
      continue;
    }

    saw_ordinary = true;
    let (code, needs_shift) = resolve_ordinary_key(raw)?;
    if codes.contains(&code) {
      return Err(invalid("a combination cannot contain duplicate keys"));
    }
    if needs_shift && !codes.contains(&LSHIFT) && !codes.contains(&RSHIFT) {
      codes.insert(0, LSHIFT);
    }
    codes.push(code);
  }

  Ok(codes)
}

/// Returns true when every character is pure printable ASCII (`0x20..=0x7E`).
pub fn is_pure_printable_ascii(text: &str) -> bool {
  !text.is_empty() && text.bytes().all(|byte| (0x20..=0x7E).contains(&byte))
}

/// Encodes pure ASCII text (printable ASCII, `\n`, `\t`, ignoring `\r` before `\n`)
/// into PS/2 Set-1 make/break scancodes. Returns `None` if any character is non-ASCII
/// or unsupported so the caller can route it through Guest Additions clipboard paste.
pub fn encode_ascii_text(text: &str) -> Option<Vec<u8>> {
  let mut out = Vec::with_capacity(text.len() * 4);
  let mut chars = text.chars().peekable();
  while let Some(ch) = chars.next() {
    if ch == '\r' && chars.peek() == Some(&'\n') {
      continue;
    }
    let (code, shifted) = ascii_char_to_scancode(ch)?;
    if shifted {
      LSHIFT.push_make(&mut out);
    }
    code.push_make(&mut out);
    code.push_break(&mut out);
    if shifted {
      LSHIFT.push_break(&mut out);
    }
  }
  Some(out)
}

fn resolve_modifier_name(raw: &str) -> Option<Scancode> {
  let normalized: String = raw.trim().chars().filter(|ch| !matches!(ch, '_' | '-' | ' ')).flat_map(char::to_lowercase).collect();
  match normalized.as_str() {
    "shift" | "lshift" | "leftshift" | "shiftl" => Some(LSHIFT),
    "rshift" | "rightshift" | "shiftr" => Some(RSHIFT),
    "ctrl" | "control" | "lctrl" | "lcontrol" | "leftctrl" | "leftcontrol" | "controll" => Some(LCTRL),
    "rctrl" | "rcontrol" | "rightctrl" | "rightcontrol" | "controlr" => Some(RCTRL),
    "alt" | "option" | "lalt" | "leftalt" | "altl" => Some(LALT),
    "ralt" | "rightalt" | "altr" | "altgr" => Some(RALT),
    "meta" | "cmd" | "command" | "super" | "win" | "lwin" | "lmeta" | "lsuper" | "leftwin" | "leftmeta" | "leftsuper" | "superl" => {
      Some(LMETA)
    }
    "rwin" | "rmeta" | "rsuper" | "rightwin" | "rightmeta" | "rightsuper" | "superr" => Some(RMETA),
    _ => None,
  }
}

fn resolve_ordinary_key(raw: &str) -> DriverResult<(Scancode, bool)> {
  let parsed = Key::from_str(raw.trim())?;
  match parsed {
    Key::Modifier(modifier) => Ok((modifier_to_scancode(modifier), false)),
    Key::Symbol(keysym) => keysym_to_scancode(keysym).ok_or_else(|| invalid(format!("unsupported VirtualBox key {raw:?}"))),
  }
}

fn modifier_to_scancode(modifier: Modifier) -> Scancode {
  match modifier {
    Modifier::Shift => LSHIFT,
    Modifier::Control => LCTRL,
    Modifier::Alt => LALT,
    Modifier::Meta => LMETA,
  }
}

fn keysym_to_scancode(keysym: Keysym) -> Option<(Scancode, bool)> {
  let mapped = match keysym {
    Keysym::Escape => (Scancode::normal(0x01), false),
    Keysym::BackSpace => (BACKSPACE, false),
    Keysym::Tab => (Scancode::normal(0x0F), false),
    Keysym::Return => (RETURN, false),
    Keysym::KP_Enter => (Scancode::extended(0x1C), false),
    Keysym::space => (Scancode::normal(0x39), false),
    Keysym::Caps_Lock => (Scancode::normal(0x3A), false),
    Keysym::Num_Lock => (Scancode::normal(0x45), false),
    Keysym::Scroll_Lock => (Scancode::normal(0x46), false),
    Keysym::F1 => (Scancode::normal(0x3B), false),
    Keysym::F2 => (Scancode::normal(0x3C), false),
    Keysym::F3 => (Scancode::normal(0x3D), false),
    Keysym::F4 => (Scancode::normal(0x3E), false),
    Keysym::F5 => (Scancode::normal(0x3F), false),
    Keysym::F6 => (Scancode::normal(0x40), false),
    Keysym::F7 => (Scancode::normal(0x41), false),
    Keysym::F8 => (Scancode::normal(0x42), false),
    Keysym::F9 => (Scancode::normal(0x43), false),
    Keysym::F10 => (Scancode::normal(0x44), false),
    Keysym::F11 => (Scancode::normal(0x57), false),
    Keysym::F12 => (Scancode::normal(0x58), false),
    Keysym::Insert => (Scancode::extended(0x52), false),
    Keysym::Delete => (Scancode::extended(0x53), false),
    Keysym::Home => (Scancode::extended(0x47), false),
    Keysym::End => (Scancode::extended(0x4F), false),
    Keysym::Page_Up => (Scancode::extended(0x49), false),
    Keysym::Page_Down => (Scancode::extended(0x51), false),
    Keysym::Up => (Scancode::extended(0x48), false),
    Keysym::Down => (Scancode::extended(0x50), false),
    Keysym::Left => (Scancode::extended(0x4B), false),
    Keysym::Right => (Scancode::extended(0x4D), false),
    Keysym::Menu => (Scancode::extended(0x5D), false),
    Keysym::Print => (Scancode::extended(0x37), false),
    Keysym::XF86_AudioPlay => (Scancode::extended(0x22), false),
    Keysym::XF86_AudioStop => (Scancode::extended(0x24), false),
    Keysym::XF86_AudioPrev => (Scancode::extended(0x10), false),
    Keysym::XF86_AudioNext => (Scancode::extended(0x19), false),
    other => {
      let ch = other.key_char()?;
      return ascii_char_to_scancode(ch);
    }
  };
  Some(mapped)
}

/// Maps US-QWERTY ASCII characters to `(Scancode, needs_shift)`.
pub fn ascii_char_to_scancode(ch: char) -> Option<(Scancode, bool)> {
  let mapped = match ch {
    '\n' => (RETURN, false),
    '\t' => (Scancode::normal(0x0F), false),
    ' ' => (Scancode::normal(0x39), false),
    '`' => (Scancode::normal(0x29), false),
    '~' => (Scancode::normal(0x29), true),
    '1' => (Scancode::normal(0x02), false),
    '!' => (Scancode::normal(0x02), true),
    '2' => (Scancode::normal(0x03), false),
    '@' => (Scancode::normal(0x03), true),
    '3' => (Scancode::normal(0x04), false),
    '#' => (Scancode::normal(0x04), true),
    '4' => (Scancode::normal(0x05), false),
    '$' => (Scancode::normal(0x05), true),
    '5' => (Scancode::normal(0x06), false),
    '%' => (Scancode::normal(0x06), true),
    '6' => (Scancode::normal(0x07), false),
    '^' => (Scancode::normal(0x07), true),
    '7' => (Scancode::normal(0x08), false),
    '&' => (Scancode::normal(0x08), true),
    '8' => (Scancode::normal(0x09), false),
    '*' => (Scancode::normal(0x09), true),
    '9' => (Scancode::normal(0x0A), false),
    '(' => (Scancode::normal(0x0A), true),
    '0' => (Scancode::normal(0x0B), false),
    ')' => (Scancode::normal(0x0B), true),
    '-' => (Scancode::normal(0x0C), false),
    '_' => (Scancode::normal(0x0C), true),
    '=' => (Scancode::normal(0x0D), false),
    '+' => (Scancode::normal(0x0D), true),
    'q' => (Scancode::normal(0x10), false),
    'Q' => (Scancode::normal(0x10), true),
    'w' => (Scancode::normal(0x11), false),
    'W' => (Scancode::normal(0x11), true),
    'e' => (Scancode::normal(0x12), false),
    'E' => (Scancode::normal(0x12), true),
    'r' => (Scancode::normal(0x13), false),
    'R' => (Scancode::normal(0x13), true),
    't' => (Scancode::normal(0x14), false),
    'T' => (Scancode::normal(0x14), true),
    'y' => (Scancode::normal(0x15), false),
    'Y' => (Scancode::normal(0x15), true),
    'u' => (Scancode::normal(0x16), false),
    'U' => (Scancode::normal(0x16), true),
    'i' => (Scancode::normal(0x17), false),
    'I' => (Scancode::normal(0x17), true),
    'o' => (Scancode::normal(0x18), false),
    'O' => (Scancode::normal(0x18), true),
    'p' => (Scancode::normal(0x19), false),
    'P' => (Scancode::normal(0x19), true),
    '[' => (Scancode::normal(0x1A), false),
    '{' => (Scancode::normal(0x1A), true),
    ']' => (Scancode::normal(0x1B), false),
    '}' => (Scancode::normal(0x1B), true),
    '\\' => (Scancode::normal(0x2B), false),
    '|' => (Scancode::normal(0x2B), true),
    'a' => (KEY_A, false),
    'A' => (KEY_A, true),
    's' => (Scancode::normal(0x1F), false),
    'S' => (Scancode::normal(0x1F), true),
    'd' => (Scancode::normal(0x20), false),
    'D' => (Scancode::normal(0x20), true),
    'f' => (Scancode::normal(0x21), false),
    'F' => (Scancode::normal(0x21), true),
    'g' => (Scancode::normal(0x22), false),
    'G' => (Scancode::normal(0x22), true),
    'h' => (Scancode::normal(0x23), false),
    'H' => (Scancode::normal(0x23), true),
    'j' => (Scancode::normal(0x24), false),
    'J' => (Scancode::normal(0x24), true),
    'k' => (Scancode::normal(0x25), false),
    'K' => (Scancode::normal(0x25), true),
    'l' => (Scancode::normal(0x26), false),
    'L' => (Scancode::normal(0x26), true),
    ';' => (Scancode::normal(0x27), false),
    ':' => (Scancode::normal(0x27), true),
    '\'' => (Scancode::normal(0x28), false),
    '"' => (Scancode::normal(0x28), true),
    'z' => (Scancode::normal(0x2C), false),
    'Z' => (Scancode::normal(0x2C), true),
    'x' => (Scancode::normal(0x2D), false),
    'X' => (Scancode::normal(0x2D), true),
    'c' => (KEY_C, false),
    'C' => (KEY_C, true),
    'v' => (KEY_V, false),
    'V' => (KEY_V, true),
    'b' => (Scancode::normal(0x30), false),
    'B' => (Scancode::normal(0x30), true),
    'n' => (Scancode::normal(0x31), false),
    'N' => (Scancode::normal(0x31), true),
    'm' => (Scancode::normal(0x32), false),
    'M' => (Scancode::normal(0x32), true),
    ',' => (Scancode::normal(0x33), false),
    '<' => (Scancode::normal(0x33), true),
    '.' => (Scancode::normal(0x34), false),
    '>' => (Scancode::normal(0x34), true),
    '/' => (Scancode::normal(0x35), false),
    '?' => (Scancode::normal(0x35), true),
    _ => return None,
  };
  Some(mapped)
}

fn invalid(message: impl Into<String>) -> DriverError {
  DriverError::InvalidInput {
    message: message.into(),
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn ctrl_v_encodes_expected_make_and_reverse_break_bytes() {
    let chord = parse_key_chord("ctrl+v").unwrap();
    let bytes = encode_chord(&chord);
    assert_eq!(bytes, vec![0x1D, 0x2F, 0xAF, 0x9D]);
    assert_eq!(format_hex(&bytes), vec!["1d", "2f", "af", "9d"]);
  }

  #[test]
  fn extended_keys_prefix_e0_on_both_make_and_break() {
    let chord = parse_key_chord("win+right").unwrap();
    let bytes = encode_chord(&chord);
    assert_eq!(bytes, vec![0xE0, 0x5B, 0xE0, 0x4D, 0xE0, 0xCD, 0xE0, 0xDB]);

    let del = parse_key_chord("ctrl+alt+delete").unwrap();
    assert_eq!(encode_chord(&del), vec![0x1D, 0x38, 0xE0, 0x53, 0xE0, 0xD3, 0xB8, 0x9D]);

    let rctrl_home = parse_key_chord("rctrl+home").unwrap();
    assert_eq!(encode_chord(&rctrl_home), vec![0xE0, 0x1D, 0xE0, 0x47, 0xE0, 0xC7, 0xE0, 0x9D]);
  }

  #[test]
  fn shifted_symbols_automatically_wrap_lshift() {
    let chord = parse_key_chord("ctrl++").unwrap();
    assert_eq!(chord, vec![LSHIFT, LCTRL, Scancode::normal(0x0D)]);

    let bytes = encode_ascii_text("A!").unwrap();
    assert_eq!(
      bytes,
      vec![
        0x2A, 0x1E, 0x9E, 0xAA, // Shift + a
        0x2A, 0x02, 0x82, 0xAA, // Shift + 1
      ]
    );
  }

  #[test]
  fn unicode_text_returns_none_from_ascii_scancode_encoder() {
    assert!(encode_ascii_text("hello, world!").is_some());
    assert!(encode_ascii_text("你好").is_none());
    assert!(encode_ascii_text("café").is_none());
    assert!(is_pure_printable_ascii("Hello 123!"));
    assert!(!is_pure_printable_ascii("line1\nline2"));
    assert!(!is_pure_printable_ascii("你好"));
  }

  #[test]
  fn rejects_duplicate_keys_and_trailing_modifiers() {
    assert!(parse_key_chord("a+ctrl").is_err());
    assert!(parse_key_chord("ctrl+ctrl+a").is_err());
    assert!(parse_key_chord("").is_err());
  }
}
