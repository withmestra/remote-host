// SPDX-License-Identifier: AGPL-3.0-only
//! What the viewer's pointer and key messages become on a Linux screen: plain events with evdev codes, which a platform backend (the
//! Wayland virtual pointer and keyboard under cage, see `wl`) plays. Pure, so it is tested anywhere.
//!
//! The viewer speaks RustDesk's legacy keyboard mode: named keys by `ControlKey`, printable ASCII as `chr`, other text as `seq`. Its
//! modifier keys arrive as events of their own, so the `modifiers` lists are not used: the keys held are the keys the viewer holds.
//! Two things are the host's: a character that needs Shift (`A`, `!`) holds it for the length of the key, and the keys that would take
//! the screen away from the Player (Ctrl+Alt+F1..F12 switch the console) are dropped.

use crate::wire::message::{ControlKey, KeyEvent, MouseEvent};
use crate::wire::message::key_event;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Event {
    /// Absolute position in pixels of the captured output.
    Move { x: i32, y: i32 },
    Button { code: u32, down: bool },
    /// Wheel steps: positive `v` scrolls the page up (the viewer's own sign), as the wheel is read.
    Scroll { h: i32, v: i32 },
    /// An evdev key code.
    Key { code: u32, down: bool },
}

/// The most characters of one typed-text message that are played.
pub const MAX_SEQ_CHARS: usize = 256;

pub const BTN_LEFT: u32 = 0x110;
pub const BTN_RIGHT: u32 = 0x111;
pub const BTN_MIDDLE: u32 = 0x112;
pub const KEY_LEFTCTRL: u32 = 29;
pub const KEY_LEFTSHIFT: u32 = 42;
pub const KEY_LEFTALT: u32 = 56;
pub const KEY_RIGHTCTRL: u32 = 97;
pub const KEY_RIGHTSHIFT: u32 = 54;
pub const KEY_RIGHTALT: u32 = 100;

const TYPE_MOVE: i32 = 0;
const TYPE_DOWN: i32 = 1;
const TYPE_UP: i32 = 2;
const TYPE_WHEEL: i32 = 3;

/// `mask = (button << 3) | type`; buttons: left 1, right 2, middle 4.
pub fn from_mouse(m: &MouseEvent) -> Vec<Event> {
    let (kind, button) = (m.mask & 7, m.mask >> 3);
    match kind {
        TYPE_MOVE => vec![Event::Move { x: m.x, y: m.y }],
        TYPE_DOWN | TYPE_UP => {
            let code = match button {
                1 => BTN_LEFT,
                2 => BTN_RIGHT,
                4 => BTN_MIDDLE,
                _ => return vec![],
            };
            vec![Event::Move { x: m.x, y: m.y }, Event::Button { code, down: kind == TYPE_DOWN }]
        }
        TYPE_WHEEL => vec![Event::Scroll { h: m.x.signum(), v: m.y.signum() }],
        _ => vec![],
    }
}

/// evdev code of a named key, for the ones the viewer names.
pub fn named(k: ControlKey) -> Option<u32> {
    use ControlKey::*;
    Some(match k {
        Alt | Option | Menu => KEY_LEFTALT,
        RAlt => KEY_RIGHTALT,
        Backspace => 14,
        CapsLock => 58,
        Control => KEY_LEFTCTRL,
        RControl => KEY_RIGHTCTRL,
        Delete => 111,
        DownArrow => 108,
        End => 107,
        Escape => 1,
        F1 => 59,
        F2 => 60,
        F3 => 61,
        F4 => 62,
        F5 => 63,
        F6 => 64,
        F7 => 65,
        F8 => 66,
        F9 => 67,
        F10 => 68,
        F11 => 87,
        F12 => 88,
        Home => 102,
        LeftArrow => 105,
        Meta | RWin => 125,
        PageDown => 109,
        PageUp => 104,
        Return => 28,
        NumpadEnter => 96,
        RightArrow => 106,
        Shift => KEY_LEFTSHIFT,
        RShift => KEY_RIGHTSHIFT,
        Space => 57,
        Tab => 15,
        UpArrow => 103,
        Insert => 110,
        Pause => 119,
        NumLock => 69,
        Scroll => 70,
        Apps => 127,
        Snapshot => 99,
        _ => return None,
    })
}

/// US layout: the key for a printable ASCII character, and whether Shift is needed.
pub fn ascii(c: char) -> Option<(u32, bool)> {
    const ROW_NUM: &str = "1234567890";
    const ROW_NUM_SHIFT: &str = "!@#$%^&*()";
    const Q: &str = "qwertyuiop";
    const A: &str = "asdfghjkl";
    const Z: &str = "zxcvbnm";
    let pos = |row: &str, c: char| row.chars().position(|r| r == c).map(|p| p as u32);
    let lower = c.to_ascii_lowercase();
    if c.is_ascii_alphabetic() {
        let shift = c.is_ascii_uppercase();
        let code = pos(Q, lower).map(|p| 16 + p).or_else(|| pos(A, lower).map(|p| 30 + p)).or_else(|| pos(Z, lower).map(|p| 44 + p))?;
        return Some((code, shift));
    }
    if let Some(p) = pos(ROW_NUM, c) {
        return Some((2 + p, false));
    }
    if let Some(p) = pos(ROW_NUM_SHIFT, c) {
        return Some((2 + p, true));
    }
    Some(match c {
        ' ' => (57, false),
        '-' => (12, false),
        '_' => (12, true),
        '=' => (13, false),
        '+' => (13, true),
        '[' => (26, false),
        '{' => (26, true),
        ']' => (27, false),
        '}' => (27, true),
        ';' => (39, false),
        ':' => (39, true),
        '\'' => (40, false),
        '"' => (40, true),
        '`' => (41, false),
        '~' => (41, true),
        '\\' => (43, false),
        '|' => (43, true),
        ',' => (51, false),
        '<' => (51, true),
        '.' => (52, false),
        '>' => (52, true),
        '/' => (53, false),
        '?' => (53, true),
        '\n' => (28, false),
        '\t' => (15, false),
        _ => return None,
    })
}

fn is_f_key(code: u32) -> bool {
    matches!(code, 59..=68 | 87 | 88)
}

/// Turns pointer and key messages into events, and remembers what is held.
#[derive(Default)]
pub struct Keys {
    held: Vec<u32>,
    /// Shift this struct pressed for a character, to release with the key.
    shifted: Vec<(u32, u32)>,
    /// Pointer buttons that are down.
    buttons: Vec<u32>,
}

impl Keys {
    /// What one pointer message does.
    pub fn mouse(&mut self, m: &MouseEvent) -> Vec<Event> {
        let out = from_mouse(m);
        for e in &out {
            if let Event::Button { code, down } = *e {
                self.buttons.retain(|c| *c != code);
                if down {
                    self.buttons.push(code);
                }
            }
        }
        out
    }

    fn ctrl_alt(&self) -> bool {
        let any = |a: u32, b: u32| self.held.contains(&a) || self.held.contains(&b);
        any(KEY_LEFTCTRL, KEY_RIGHTCTRL) && any(KEY_LEFTALT, KEY_RIGHTALT)
    }

    fn press(&mut self, code: u32, down: bool, out: &mut Vec<Event>) {
        // Ctrl+Alt+F1..F12 would switch the console away from the Player (cage acts on it when a technician menu is set).
        // Only the press: a key that went down before Ctrl and Alt did still has to come up.
        if down && is_f_key(code) && self.ctrl_alt() {
            return;
        }
        if down {
            if !self.held.contains(&code) {
                self.held.push(code);
            }
        } else if let Some(i) = self.held.iter().position(|&c| c == code) {
            self.held.remove(i);
        } else {
            return; // a release of a key never pressed
        }
        out.push(Event::Key { code, down });
    }

    /// What one key message does. `allow_text` is false when nothing may be typed.
    pub fn event(&mut self, k: &KeyEvent) -> Vec<Event> {
        let mut out = Vec::new();
        match &k.union {
            Some(key_event::Union::ControlKey(c)) => {
                let Some(ck) = c.enum_value().ok() else { return out };
                let Some(code) = named(ck) else { return out };
                if k.press {
                    self.press(code, true, &mut out);
                    self.press(code, false, &mut out);
                } else {
                    self.press(code, k.down, &mut out);
                }
            }
            Some(key_event::Union::Chr(c)) => {
                let Some((code, shift)) = char::from_u32(*c).and_then(ascii) else { return out };
                self.character(code, shift, k.down, k.press, &mut out);
            }
            Some(key_event::Union::Seq(s)) => {
                // Typed text is a few lines at most; a message of more is not typing.
                for ch in s.chars().take(MAX_SEQ_CHARS) {
                    if let Some((code, shift)) = ascii(ch) {
                        self.character(code, shift, true, true, &mut out);
                    }
                    // Text that is not ASCII has no key on a US layout: it is not typed (the Pi's page takes no keys at all).
                }
            }
            _ => {}
        }
        out
    }

    fn character(&mut self, code: u32, shift: bool, down: bool, press: bool, out: &mut Vec<Event>) {
        let shift_held = self.held.contains(&KEY_LEFTSHIFT) || self.held.contains(&KEY_RIGHTSHIFT);
        if press || down {
            let add = shift && !shift_held;
            if add {
                self.press(KEY_LEFTSHIFT, true, out);
                self.shifted.push((code, KEY_LEFTSHIFT));
            }
            self.press(code, true, out);
        }
        if press || !down {
            self.press(code, false, out);
            if let Some(i) = self.shifted.iter().position(|(c, _)| *c == code) {
                let (_, s) = self.shifted.remove(i);
                self.press(s, false, out);
            }
        }
    }

    /// Releases for everything held, buttons and keys first and modifiers last: at the end of a session, so nothing stays down on the screen.
    pub fn release_all(&mut self) -> Vec<Event> {
        let is_mod = |c: u32| [KEY_LEFTCTRL, KEY_RIGHTCTRL, KEY_LEFTSHIFT, KEY_RIGHTSHIFT, KEY_LEFTALT, KEY_RIGHTALT, 125, 126].contains(&c);
        let mut held: Vec<u32> = std::mem::take(&mut self.held);
        self.shifted.clear();
        held.reverse();
        held.sort_by_key(|c| is_mod(*c));
        let buttons = std::mem::take(&mut self.buttons).into_iter().map(|code| Event::Button { code, down: false });
        buttons.chain(held.into_iter().map(|code| Event::Key { code, down: false })).collect()
    }

    pub fn held(&self) -> &[u32] {
        &self.held
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protobuf::EnumOrUnknown;

    fn mouse(mask: i32, x: i32, y: i32) -> MouseEvent {
        MouseEvent { mask, x, y, ..Default::default() }
    }
    fn named_key(k: ControlKey, down: bool, press: bool) -> KeyEvent {
        KeyEvent { down, press, union: Some(key_event::Union::ControlKey(EnumOrUnknown::new(k))), ..Default::default() }
    }
    fn chr(c: char, down: bool) -> KeyEvent {
        KeyEvent { down, press: false, union: Some(key_event::Union::Chr(c as u32)), ..Default::default() }
    }

    #[test]
    fn a_move_a_click_and_a_wheel() {
        assert_eq!(from_mouse(&mouse(0, 10, 20)), vec![Event::Move { x: 10, y: 20 }]);
        assert_eq!(from_mouse(&mouse((1 << 3) | 1, 5, 6)), vec![Event::Move { x: 5, y: 6 }, Event::Button { code: BTN_LEFT, down: true }]);
        assert_eq!(from_mouse(&mouse((2 << 3) | 2, 5, 6))[1], Event::Button { code: BTN_RIGHT, down: false });
        assert_eq!(from_mouse(&mouse((4 << 3) | 1, 0, 0))[1], Event::Button { code: BTN_MIDDLE, down: true });
        assert_eq!(from_mouse(&mouse(3, -4, 9)), vec![Event::Scroll { h: -1, v: 1 }]);
        assert!(from_mouse(&mouse((8 << 3) | 1, 0, 0)).is_empty(), "no such button");
        assert!(from_mouse(&mouse(7, 0, 0)).is_empty(), "no such type");
    }

    #[test]
    fn a_letter_that_needs_shift_holds_it_for_the_key_and_lets_go() {
        let mut k = Keys::default();
        let down = k.event(&chr('A', true));
        assert_eq!(down, vec![Event::Key { code: KEY_LEFTSHIFT, down: true }, Event::Key { code: 30, down: true }]);
        let up = k.event(&chr('A', false));
        assert_eq!(up, vec![Event::Key { code: 30, down: false }, Event::Key { code: KEY_LEFTSHIFT, down: false }]);
        assert!(k.held().is_empty());
    }

    #[test]
    fn shift_the_viewer_holds_is_not_pressed_twice_or_let_go_early() {
        let mut k = Keys::default();
        k.event(&named_key(ControlKey::Shift, true, false));
        let down = k.event(&chr('A', true));
        assert_eq!(down, vec![Event::Key { code: 30, down: true }]);
        let up = k.event(&chr('A', false));
        assert_eq!(up, vec![Event::Key { code: 30, down: false }]);
        assert_eq!(k.held(), &[KEY_LEFTSHIFT]);
        assert_eq!(k.event(&named_key(ControlKey::Shift, false, false)), vec![Event::Key { code: KEY_LEFTSHIFT, down: false }]);
    }

    #[test]
    fn typed_text_is_ascii_only() {
        let mut k = Keys::default();
        let ev = k.event(&KeyEvent { union: Some(key_event::Union::Seq("a!é".into())), down: true, press: true, ..Default::default() });
        let codes: Vec<(u32, bool)> = ev.iter().map(|e| match e { Event::Key { code, down } => (*code, *down), _ => panic!() }).collect();
        assert_eq!(codes, vec![(30, true), (30, false), (KEY_LEFTSHIFT, true), (2, true), (2, false), (KEY_LEFTSHIFT, false)]);
    }

    #[test]
    fn the_keys_that_switch_the_console_are_dropped() {
        let mut k = Keys::default();
        k.event(&named_key(ControlKey::Control, true, false));
        k.event(&named_key(ControlKey::Alt, true, false));
        assert!(k.event(&named_key(ControlKey::F2, true, false)).is_empty());
        assert!(k.event(&named_key(ControlKey::F2, false, false)).is_empty());
        // F2 alone, or Ctrl+Alt+Delete's neighbours, still work.
        k.release_all();
        assert_eq!(k.event(&named_key(ControlKey::F2, true, true)).len(), 2);
    }

    #[test]
    fn a_release_of_a_key_never_pressed_is_dropped_and_session_end_frees_everything() {
        let mut k = Keys::default();
        assert!(k.event(&named_key(ControlKey::Tab, false, false)).is_empty());
        k.event(&named_key(ControlKey::Control, true, false));
        k.event(&chr('c', true));
        let freed = k.release_all();
        assert_eq!(freed, vec![Event::Key { code: 46, down: false }, Event::Key { code: KEY_LEFTCTRL, down: false }]);
        assert!(k.held().is_empty());
    }

    #[test]
    fn a_button_still_down_is_freed_with_the_keys() {
        let mut k = Keys::default();
        k.mouse(&mouse((1 << 3) | 1, 5, 6));
        k.mouse(&mouse((2 << 3) | 1, 5, 6));
        k.mouse(&mouse((2 << 3) | 2, 5, 6));
        k.event(&named_key(ControlKey::Shift, true, false));
        assert_eq!(k.release_all(), vec![Event::Button { code: BTN_LEFT, down: false }, Event::Key { code: KEY_LEFTSHIFT, down: false }]);
        assert!(k.release_all().is_empty());
    }

    #[test]
    fn an_f_key_pressed_before_ctrl_and_alt_still_comes_up() {
        let mut k = Keys::default();
        for (key, down) in [(ControlKey::F5, true), (ControlKey::Control, true), (ControlKey::Alt, true)] {
            k.event(&named_key(key, down, false));
        }
        assert_eq!(k.event(&named_key(ControlKey::F5, false, false)), vec![Event::Key { code: 63, down: false }]);
        assert!(!k.held().contains(&63));
    }

    #[test]
    fn a_huge_typed_text_is_cut_short() {
        let mut k = Keys::default();
        let text = "a".repeat(1_000_000);
        let ev = k.event(&KeyEvent { union: Some(key_event::Union::Seq(text)), down: true, press: true, ..Default::default() });
        assert_eq!(ev.len(), MAX_SEQ_CHARS * 2);
    }

    #[test]
    fn the_ascii_table_has_every_printable_key() {
        for c in ' '..='~' {
            assert!(ascii(c).is_some(), "{c:?}");
        }
        assert_eq!(ascii('q'), Some((16, false)));
        assert_eq!(ascii('Z'), Some((44, true)));
        assert_eq!(ascii('é'), None);
    }
}
