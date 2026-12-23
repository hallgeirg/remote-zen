//! The host's control messages: what the client writes on the `input` and `mouse`
//! data channels. Little-endian, one message per write. See docs/TAILREMOTE.md.

use rz_common::buttons;

const MOVE: u8 = 0x01;
const BUTTON_DOWN: u8 = 0x02;
const BUTTON_UP: u8 = 0x03;
const WHEEL: u8 = 0x04;
const KEY_DOWN: u8 = 0x05;
const KEY_UP: u8 = 0x06;
const TEXT: u8 = 0x07;

/// Wheel message flags: distances are in pixels, and the position is filled in.
const WHEEL_PIXELS: u8 = 1;
const WHEEL_AT_POINTER: u8 = 2;

/// How far one wheel click scrolls, in pixels (what a click is worth on Wayland).
const WHEEL_CLICK: f32 = 15.0;

/// The longest text one message carries: its length is a `u16`.
const TEXT_MAX: usize = 1024;

const SHIFT: u8 = 1;
const CTRL: u8 = 2;
const ALT: u8 = 4;
const META: u8 = 8;

/// A message and how it has to travel.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Message {
    /// The pointer moved with no button down. Only the newest matters, so it goes
    /// on the lossy channel and a later one replaces it.
    Hover(Vec<u8>),
    /// Must arrive, in order.
    Reliable(Vec<u8>),
}

/// Turns the app's input (pointer state, HID key usages) into the host's messages.
/// The host wants changes (this button went down), the app sends states (these
/// buttons are down), so this keeps the last state.
#[derive(Default)]
pub(crate) struct Input {
    size: (u32, u32),
    at: (u16, u16),
    buttons: u8,
    held: Vec<u16>,
    seq: u32,
}

impl Input {
    /// The remote picture's size; pointer positions are relative to it.
    pub(crate) fn set_size(&mut self, w: u32, h: u32) {
        self.size = (w, h);
    }

    pub(crate) fn pointer(&mut self, x: u16, y: u16, now: u8) -> Vec<Message> {
        self.at = (share(x, self.size.0), share(y, self.size.1));
        let before = std::mem::replace(&mut self.buttons, now);
        let mut out = Vec::new();
        for (bit, button) in [(buttons::LEFT, 0u8), (buttons::MIDDLE, 1), (buttons::RIGHT, 2)] {
            if (before ^ now) & bit != 0 {
                out.push(Message::Reliable(self.button(button, now & bit != 0)));
            }
        }
        let clicks = |plus: u8, minus: u8| {
            let one = |bit| if now & !before & bit != 0 { WHEEL_CLICK } else { 0.0 };
            one(plus) - one(minus)
        };
        let (dx, dy) = (clicks(buttons::WHEEL_RIGHT, buttons::WHEEL_LEFT), clicks(buttons::WHEEL_DOWN, buttons::WHEEL_UP));
        if dx != 0.0 || dy != 0.0 {
            out.push(Message::Reliable(self.wheel(dx, dy)));
        }
        // A wheel bit going back up is no movement of its own.
        const WHEEL_BITS: u8 = buttons::WHEEL_UP | buttons::WHEEL_DOWN | buttons::WHEEL_LEFT | buttons::WHEEL_RIGHT;
        if out.is_empty() && (before ^ now) & WHEEL_BITS == 0 {
            out.push(self.moved());
        }
        out
    }

    /// The pointer where it is now, with a new sequence number (the host skips old ones).
    pub(crate) fn moved(&mut self) -> Message {
        let mut m = vec![MOVE, self.modifiers()];
        m.extend(self.at.0.to_le_bytes());
        m.extend(self.at.1.to_le_bytes());
        m.extend(self.next_seq().to_le_bytes());
        if self.buttons & (buttons::LEFT | buttons::MIDDLE | buttons::RIGHT) == 0 {
            Message::Hover(m)
        } else {
            Message::Reliable(m)
        }
    }

    /// A key by its place on the keyboard; the remote layout decides what it types.
    /// A key with no place there types its text instead.
    pub(crate) fn key(&mut self, usage: u16, text: Option<&str>, down: bool) -> Vec<Message> {
        let Some(code) = key_code(usage) else {
            return if down { text.map(|t| self.text(t)).unwrap_or_default() } else { vec![] };
        };
        let repeat = down && self.held.contains(&usage);
        if !down {
            self.held.retain(|&u| u != usage);
        } else if !repeat {
            self.held.push(usage);
        }
        let mut m = vec![if down { KEY_DOWN } else { KEY_UP }, self.modifiers(), repeat as u8, code.len() as u8];
        m.extend(code.as_bytes());
        vec![Message::Reliable(m)]
    }

    pub(crate) fn text(&self, text: &str) -> Vec<Message> {
        let mut out = Vec::new();
        let mut rest = text;
        while !rest.is_empty() {
            let (part, tail) = rest.split_at(rest.floor_char_boundary(TEXT_MAX));
            let mut m = vec![TEXT];
            m.extend((part.len() as u16).to_le_bytes());
            m.extend(part.as_bytes());
            out.push(Message::Reliable(m));
            rest = tail;
        }
        out
    }

    fn button(&mut self, button: u8, down: bool) -> Vec<u8> {
        let mut m = vec![if down { BUTTON_DOWN } else { BUTTON_UP }, self.modifiers(), button];
        m.extend(self.at.0.to_le_bytes());
        m.extend(self.at.1.to_le_bytes());
        m.extend(self.next_seq().to_le_bytes());
        m
    }

    fn wheel(&self, dx: f32, dy: f32) -> Vec<u8> {
        let mut m = vec![WHEEL, self.modifiers(), WHEEL_PIXELS | WHEEL_AT_POINTER];
        m.extend(self.at.0.to_le_bytes());
        m.extend(self.at.1.to_le_bytes());
        m.extend(dx.to_le_bytes());
        m.extend(dy.to_le_bytes());
        m
    }

    fn modifiers(&self) -> u8 {
        self.held.iter().fold(0, |m, u| {
            m | match u {
                0xE0 | 0xE4 => CTRL,
                0xE1 | 0xE5 => SHIFT,
                0xE2 | 0xE6 => ALT,
                0xE3 | 0xE7 => META,
                _ => 0,
            }
        })
    }

    /// Never 0: the host takes that for "no sequence number".
    fn next_seq(&mut self) -> u32 {
        self.seq = self.seq.wrapping_add(1).max(1);
        self.seq
    }
}

/// A pixel position as a share of the picture: 0 is the first pixel, 65535 the last.
fn share(at: u16, size: u32) -> u16 {
    let last = u64::from(size.saturating_sub(1).max(1));
    (u64::from(at).min(last) * 65535 / last) as u16
}

/// USB HID usage → the key's name in the W3C "UI Events KeyboardEvent code Values",
/// which is what the host knows keys by.
fn key_code(usage: u16) -> Option<&'static str> {
    const LETTERS: [&str; 26] = [
        "KeyA", "KeyB", "KeyC", "KeyD", "KeyE", "KeyF", "KeyG", "KeyH", "KeyI", "KeyJ", "KeyK", "KeyL", "KeyM", "KeyN",
        "KeyO", "KeyP", "KeyQ", "KeyR", "KeyS", "KeyT", "KeyU", "KeyV", "KeyW", "KeyX", "KeyY", "KeyZ",
    ];
    const DIGITS: [&str; 10] =
        ["Digit1", "Digit2", "Digit3", "Digit4", "Digit5", "Digit6", "Digit7", "Digit8", "Digit9", "Digit0"];
    const F1_F12: [&str; 12] = ["F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12"];
    const F13_F24: [&str; 12] =
        ["F13", "F14", "F15", "F16", "F17", "F18", "F19", "F20", "F21", "F22", "F23", "F24"];
    const NUMPAD: [&str; 10] = [
        "Numpad1", "Numpad2", "Numpad3", "Numpad4", "Numpad5", "Numpad6", "Numpad7", "Numpad8", "Numpad9", "Numpad0",
    ];
    const MODIFIERS: [&str; 8] =
        ["ControlLeft", "ShiftLeft", "AltLeft", "MetaLeft", "ControlRight", "ShiftRight", "AltRight", "MetaRight"];
    let nth = |names: &[&'static str], first: u16| Some(names[usize::from(usage - first)]);
    match usage {
        0x04..=0x1D => nth(&LETTERS, 0x04),
        0x1E..=0x27 => nth(&DIGITS, 0x1E),
        0x28 => Some("Enter"),
        0x29 => Some("Escape"),
        0x2A => Some("Backspace"),
        0x2B => Some("Tab"),
        0x2C => Some("Space"),
        0x2D => Some("Minus"),
        0x2E => Some("Equal"),
        0x2F => Some("BracketLeft"),
        0x30 => Some("BracketRight"),
        0x31 | 0x32 => Some("Backslash"),
        0x33 => Some("Semicolon"),
        0x34 => Some("Quote"),
        0x35 => Some("Backquote"),
        0x36 => Some("Comma"),
        0x37 => Some("Period"),
        0x38 => Some("Slash"),
        0x39 => Some("CapsLock"),
        0x3A..=0x45 => nth(&F1_F12, 0x3A),
        0x46 => Some("PrintScreen"),
        0x47 => Some("ScrollLock"),
        0x48 => Some("Pause"),
        0x49 => Some("Insert"),
        0x4A => Some("Home"),
        0x4B => Some("PageUp"),
        0x4C => Some("Delete"),
        0x4D => Some("End"),
        0x4E => Some("PageDown"),
        0x4F => Some("ArrowRight"),
        0x50 => Some("ArrowLeft"),
        0x51 => Some("ArrowDown"),
        0x52 => Some("ArrowUp"),
        0x53 => Some("NumLock"),
        0x54 => Some("NumpadDivide"),
        0x55 => Some("NumpadMultiply"),
        0x56 => Some("NumpadSubtract"),
        0x57 => Some("NumpadAdd"),
        0x58 => Some("NumpadEnter"),
        0x59..=0x62 => nth(&NUMPAD, 0x59),
        0x63 => Some("NumpadDecimal"),
        0x64 => Some("IntlBackslash"),
        0x65 => Some("ContextMenu"),
        0x67 => Some("NumpadEqual"),
        0x68..=0x73 => nth(&F13_F24, 0x68),
        0xE0..=0xE7 => nth(&MODIFIERS, 0xE0),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input() -> Input {
        let mut i = Input::default();
        i.set_size(1920, 1080);
        i
    }

    #[test]
    fn corners_map_to_the_ends_of_the_range() {
        assert_eq!((share(0, 1920), share(1919, 1920), share(5000, 1920)), (0, 65535, 65535));
        // Before the first picture there is no size to divide by.
        assert_eq!(share(7, 0), 65535);
    }

    #[test]
    fn a_move_is_lossy_until_a_button_is_down() {
        let mut i = input();
        assert_eq!(i.pointer(1919, 0, 0), vec![Message::Hover(vec![1, 0, 0xFF, 0xFF, 0, 0, 1, 0, 0, 0])]);
        assert_eq!(i.pointer(1919, 0, buttons::LEFT), vec![Message::Reliable(vec![2, 0, 0, 0xFF, 0xFF, 0, 0, 2, 0, 0, 0])]);
        assert_eq!(i.pointer(0, 0, buttons::LEFT), vec![Message::Reliable(vec![1, 0, 0, 0, 0, 0, 3, 0, 0, 0])]);
        assert_eq!(i.pointer(0, 0, 0), vec![Message::Reliable(vec![3, 0, 0, 0, 0, 0, 0, 4, 0, 0, 0])]);
    }

    /// The app sends a wheel click as its bit going on and off again.
    #[test]
    fn a_wheel_click_scrolls_once() {
        let mut i = input();
        let mut expected = vec![4, 0, 3, 0, 0, 0, 0];
        expected.extend(0f32.to_le_bytes());
        expected.extend(WHEEL_CLICK.to_le_bytes());
        assert_eq!(i.pointer(0, 0, buttons::WHEEL_DOWN), vec![Message::Reliable(expected)]);
        assert_eq!(i.pointer(0, 0, 0), vec![]);
        let Message::Reliable(up) = &i.pointer(0, 0, buttons::WHEEL_UP)[0] else { panic!("lossy wheel") };
        assert_eq!(up[11..], (-WHEEL_CLICK).to_le_bytes());
    }

    #[test]
    fn keys_carry_their_name_modifiers_and_repeat() {
        let mut i = input();
        let key = |op: u8, mods: u8, repeat: u8, code: &str| {
            let mut m = vec![op, mods, repeat, code.len() as u8];
            m.extend(code.as_bytes());
            vec![Message::Reliable(m)]
        };
        assert_eq!(i.key(0xE0, None, true), key(5, CTRL, 0, "ControlLeft"));
        assert_eq!(i.key(0x06, Some("c"), true), key(5, CTRL, 0, "KeyC"));
        assert_eq!(i.key(0x06, Some("c"), true), key(5, CTRL, 1, "KeyC"));
        assert_eq!(i.key(0x06, None, false), key(6, CTRL, 0, "KeyC"));
        assert_eq!(i.key(0xE0, None, false), key(6, 0, 0, "ControlLeft"));
    }

    #[test]
    fn a_key_without_a_place_types_its_text() {
        let mut i = input();
        assert_eq!(i.key(0, Some("ø"), true), vec![Message::Reliable(vec![7, 2, 0, 0xC3, 0xB8])]);
        assert_eq!(i.key(0, Some("ø"), false), vec![]);
    }

    #[test]
    fn long_text_is_split_between_characters() {
        let text = "ø".repeat(TEXT_MAX);
        let parts = input().text(&text);
        let joined: String = parts
            .iter()
            .map(|m| {
                let Message::Reliable(m) = m else { panic!("lossy text") };
                assert_eq!(usize::from(u16::from_le_bytes([m[1], m[2]])), m.len() - 3);
                std::str::from_utf8(&m[3..]).expect("whole characters")
            })
            .collect();
        assert_eq!((parts.len(), joined), (2, text));
    }

    #[test]
    fn every_key_the_other_protocols_know_has_a_name() {
        for u in 0..=0xFFu16 {
            if rz_common::keymap::hid_to_scancode(u).is_some() {
                assert!(key_code(u).is_some(), "usage {u:#x}");
            }
        }
    }
}
