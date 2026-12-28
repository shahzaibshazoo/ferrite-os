//! What to send to the program for keys, the mouse, pasted text and focus
//! changes. The bytes are those of xterm and depend on the modes the program
//! has set.

use crate::terminal::{MouseMode, Terminal};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use fe_abi::input as ev;

/// Modifier keys held down.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    /// Shift.
    pub shift: bool,
    /// Alt.
    pub alt: bool,
    /// Control.
    pub ctrl: bool,
    /// The logo key.
    pub meta: bool,
}

impl Mods {
    /// No modifier.
    pub const NONE: Mods = Mods {
        shift: false,
        alt: false,
        ctrl: false,
        meta: false,
    };
    /// Shift only.
    pub const SHIFT: Mods = Mods {
        shift: true,
        ..Mods::NONE
    };
    /// Alt only.
    pub const ALT: Mods = Mods {
        alt: true,
        ..Mods::NONE
    };
    /// Control only.
    pub const CTRL: Mods = Mods {
        ctrl: true,
        ..Mods::NONE
    };

    /// The number xterm puts in key sequences, 1 for none.
    fn param(self) -> u8 {
        1 + u8::from(self.shift)
            + 2 * u8::from(self.alt)
            + 4 * u8::from(self.ctrl)
            + 8 * u8::from(self.meta)
    }
}

/// A key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    /// A key that types a character, named by the character it types without
    /// Shift. Keypad digits typed with NumLock on belong here too.
    Char(char),
    /// Enter or Return.
    Enter,
    /// Tab.
    Tab,
    /// Backspace.
    Backspace,
    /// Escape.
    Escape,
    /// Cursor up.
    Up,
    /// Cursor down.
    Down,
    /// Cursor left.
    Left,
    /// Cursor right.
    Right,
    /// Home.
    Home,
    /// End.
    End,
    /// Page up.
    PageUp,
    /// Page down.
    PageDown,
    /// Insert.
    Insert,
    /// Forward delete.
    Delete,
    /// Function key 1 to 20.
    F(u8),
    /// A keypad key with NumLock off, named by what is printed on it: `0` to
    /// `9`, `.`, `+`, `-`, `*`, `/` or `=`.
    Keypad(char),
    /// Enter on the keypad.
    KeypadEnter,
}

impl Key {
    /// Read a key name such as `Up`, `PageDown`, `F5`, `Enter`, `KP_7` or a
    /// single character. Names are not case sensitive.
    pub fn from_name(name: &str) -> Option<Key> {
        let mut chars = name.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            return Some(Key::Char(c));
        }
        let lower: String = name.chars().map(|c| c.to_ascii_lowercase()).collect();
        if let Some(n) = lower.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()) {
            return (1..=20).contains(&n).then_some(Key::F(n));
        }
        if let Some(rest) = ["kp_", "kp", "keypad_", "keypad"]
            .iter()
            .find_map(|p| lower.strip_prefix(p))
        {
            let c = match rest {
                "enter" => return Some(Key::KeypadEnter),
                "decimal" | "dot" => '.',
                "add" | "plus" => '+',
                "subtract" | "minus" => '-',
                "multiply" | "asterisk" => '*',
                "divide" | "slash" => '/',
                "equal" => '=',
                _ => {
                    let mut chars = rest.chars();
                    match (chars.next(), chars.next()) {
                        (Some(c), None) if c.is_ascii_digit() || ".+-*/=".contains(c) => c,
                        _ => return None,
                    }
                }
            };
            return Some(Key::Keypad(c));
        }
        Some(match lower.as_str() {
            "enter" | "return" => Key::Enter,
            "tab" => Key::Tab,
            "backspace" => Key::Backspace,
            "escape" | "esc" => Key::Escape,
            "space" => Key::Char(' '),
            "up" | "arrowup" => Key::Up,
            "down" | "arrowdown" => Key::Down,
            "left" | "arrowleft" => Key::Left,
            "right" | "arrowright" => Key::Right,
            "home" => Key::Home,
            "end" => Key::End,
            "pageup" => Key::PageUp,
            "pagedown" => Key::PageDown,
            "insert" => Key::Insert,
            "delete" => Key::Delete,
            _ => return None,
        })
    }

    /// The key for an evdev code, for the keys that do not type text. Character
    /// keys depend on the keyboard layout and give `None`. So do keypad digits,
    /// whose meaning depends on NumLock.
    pub fn from_evdev(code: u16) -> Option<Key> {
        Some(match code {
            ev::KEY_ENTER => Key::Enter,
            ev::KEY_TAB => Key::Tab,
            ev::KEY_BACKSPACE => Key::Backspace,
            ev::KEY_ESC => Key::Escape,
            ev::KEY_UP => Key::Up,
            ev::KEY_DOWN => Key::Down,
            ev::KEY_LEFT => Key::Left,
            ev::KEY_RIGHT => Key::Right,
            ev::KEY_HOME => Key::Home,
            ev::KEY_END => Key::End,
            ev::KEY_PAGEUP => Key::PageUp,
            ev::KEY_PAGEDOWN => Key::PageDown,
            ev::KEY_INSERT => Key::Insert,
            ev::KEY_DELETE => Key::Delete,
            ev::KEY_F1..=ev::KEY_F10 => Key::F((code - ev::KEY_F1) as u8 + 1),
            ev::KEY_F11 => Key::F(11),
            ev::KEY_F12 => Key::F(12),
            ev::KEY_KPENTER => Key::KeypadEnter,
            ev::KEY_KPASTERISK => Key::Keypad('*'),
            ev::KEY_KPMINUS => Key::Keypad('-'),
            ev::KEY_KPPLUS => Key::Keypad('+'),
            ev::KEY_KPSLASH => Key::Keypad('/'),
            ev::KEY_KPEQUAL => Key::Keypad('='),
            _ => return None,
        })
    }
}

/// A mouse button. The wheel counts as buttons that are only pressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    /// Left button.
    Left,
    /// Middle button.
    Middle,
    /// Right button.
    Right,
    /// One notch of the wheel away from the user.
    WheelUp,
    /// One notch towards the user.
    WheelDown,
    /// Horizontal wheel to the left.
    WheelLeft,
    /// Horizontal wheel to the right.
    WheelRight,
    /// Back button at the side.
    Back,
    /// Forward button at the side.
    Forward,
}

/// What the mouse did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseKind {
    /// A button went down, or the wheel turned.
    Press(MouseButton),
    /// A button went up.
    Release(MouseButton),
    /// The pointer moved, with this button held if any.
    Motion(Option<MouseButton>),
}

/// A mouse action on a cell of the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MouseEvent {
    /// What happened.
    pub kind: MouseKind,
    /// Line, 0 at the top.
    pub row: usize,
    /// Column, 0 at the left.
    pub col: usize,
    /// Modifiers held.
    pub mods: Mods,
}

impl MouseButton {
    fn code(self) -> u8 {
        match self {
            MouseButton::Left => 0,
            MouseButton::Middle => 1,
            MouseButton::Right => 2,
            MouseButton::WheelUp => 64,
            MouseButton::WheelDown => 65,
            MouseButton::WheelLeft => 66,
            MouseButton::WheelRight => 67,
            MouseButton::Back => 128,
            MouseButton::Forward => 129,
        }
    }

    fn is_wheel(self) -> bool {
        matches!(self.code(), 64..=67)
    }
}

impl Terminal {
    /// The bytes for a key press or repeat. `text` is what the keyboard layout
    /// typed, empty for keys that type nothing. The result is empty when the
    /// key sends nothing.
    pub fn encode_key(&self, key: Key, mods: Mods, text: &str) -> Vec<u8> {
        let m = self.modes;
        let param = mods.param();
        let mut out = Vec::new();
        // Keys that send `CSI letter`, or `SS3 letter`, or `CSI 1;m letter`.
        let letter = |c: char, ss3: bool| -> String {
            match (param, ss3) {
                (1, false) => format!("\x1b[{c}"),
                (1, true) => format!("\x1bO{c}"),
                _ => format!("\x1b[1;{param}{c}"),
            }
        };
        let tilde = |n: u8| -> String {
            if param == 1 {
                format!("\x1b[{n}~")
            } else {
                format!("\x1b[{n};{param}~")
            }
        };
        let alt = |out: &mut Vec<u8>| {
            if mods.alt {
                out.push(0x1B);
            }
        };
        let special = match key {
            Key::Up => letter('A', m.app_cursor),
            Key::Down => letter('B', m.app_cursor),
            Key::Right => letter('C', m.app_cursor),
            Key::Left => letter('D', m.app_cursor),
            Key::Home => letter('H', m.app_cursor),
            Key::End => letter('F', m.app_cursor),
            Key::Insert => tilde(2),
            Key::Delete => tilde(3),
            Key::PageUp => tilde(5),
            Key::PageDown => tilde(6),
            Key::F(n @ 1..=4) => letter(char::from(b'P' + n - 1), true),
            Key::F(n @ 5..=20) => {
                const CODES: [u8; 16] = [
                    15, 17, 18, 19, 20, 21, 23, 24, 25, 26, 28, 29, 31, 32, 33, 34,
                ];
                tilde(CODES[usize::from(n - 5)])
            }
            Key::F(_) => return out,
            Key::Enter | Key::KeypadEnter => {
                if key == Key::KeypadEnter && m.app_keypad && param == 1 {
                    String::from("\x1bOM")
                } else {
                    alt(&mut out);
                    String::from(if m.newline { "\r\n" } else { "\r" })
                }
            }
            Key::Tab => {
                alt(&mut out);
                String::from(if mods.shift { "\x1b[Z" } else { "\t" })
            }
            Key::Backspace => {
                alt(&mut out);
                String::from(if mods.ctrl { "\x08" } else { "\x7f" })
            }
            Key::Escape => {
                alt(&mut out);
                String::from("\x1b")
            }
            Key::Keypad(c) => {
                let application = match c {
                    '0'..='9' => Some(char::from(b'p' + (c as u8 - b'0'))),
                    '.' => Some('n'),
                    '+' => Some('k'),
                    '-' => Some('m'),
                    '*' => Some('j'),
                    '/' => Some('o'),
                    '=' => Some('X'),
                    _ => None,
                };
                match application {
                    Some(a) if m.app_keypad && param == 1 => format!("\x1bO{a}"),
                    _ => {
                        let mut buf = [0; 4];
                        let text = if text.is_empty() {
                            c.encode_utf8(&mut buf)
                        } else {
                            text
                        };
                        encode_text(&mut out, c, mods, text);
                        return out;
                    }
                }
            }
            Key::Char(c) => {
                encode_text(&mut out, c, mods, text);
                return out;
            }
        };
        out.extend_from_slice(special.as_bytes());
        out
    }

    /// The bytes for a mouse action. Empty when the program did not ask to hear
    /// of it, in which case the window may use it for selecting or scrolling.
    /// Windows usually keep actions with Shift held for themselves.
    ///
    /// With mouse reporting off, the wheel on the alternate screen sends cursor
    /// keys so that pagers and editors scroll (mode 1007).
    pub fn encode_mouse(&mut self, event: MouseEvent) -> Vec<u8> {
        let mode = self.modes.mouse;
        if mode == MouseMode::Off {
            return self.wheel_as_keys(event);
        }
        let col = event.col.min(self.cols - 1);
        let row = event.row.min(self.rows - 1);
        let (button, release, motion) = match event.kind {
            MouseKind::Press(b) => (Some(b), false, false),
            MouseKind::Release(b) => (Some(b), true, false),
            MouseKind::Motion(b) => (b, false, true),
        };
        let wanted = match mode {
            MouseMode::Off => false,
            MouseMode::Press => !release && !motion,
            MouseMode::PressRelease => !motion,
            MouseMode::Drag => !motion || button.is_some(),
            MouseMode::Motion => true,
        };
        if !wanted || (release && button.is_some_and(MouseButton::is_wheel)) {
            return Vec::new();
        }
        let mut code = button.map_or(3, MouseButton::code);
        if motion {
            // Movement within one cell is not news.
            let here = (row, col, code);
            if self.last_motion == Some(here) {
                return Vec::new();
            }
            self.last_motion = Some(here);
            code += 32;
        } else {
            self.last_motion = None;
        }
        if mode != MouseMode::Press {
            code += 4 * u8::from(event.mods.shift)
                + 8 * u8::from(event.mods.alt)
                + 16 * u8::from(event.mods.ctrl);
        }
        if self.modes.sgr_mouse {
            let end = if release { 'm' } else { 'M' };
            return format!("\x1b[<{code};{};{}{end}", col + 1, row + 1).into_bytes();
        }
        // The old form has one byte each and cannot say which button was let go.
        if release {
            code = (code & !3) | 3;
        }
        if col > 222 || row > 222 || code > 223 {
            return Vec::new();
        }
        let mut out = Vec::from(*b"\x1b[M");
        out.extend_from_slice(&[32 + code, 33 + col as u8, 33 + row as u8]);
        out
    }

    fn wheel_as_keys(&self, event: MouseEvent) -> Vec<u8> {
        if !self.on_alt || !self.modes.alternate_scroll || event.mods.shift {
            return Vec::new();
        }
        let key = match event.kind {
            MouseKind::Press(MouseButton::WheelUp) => Key::Up,
            MouseKind::Press(MouseButton::WheelDown) => Key::Down,
            _ => return Vec::new(),
        };
        self.encode_key(key, Mods::NONE, "")
    }

    /// The bytes for pasted text. Control characters other than tab and line
    /// breaks are removed, so that pasting cannot send escape sequences or
    /// leave the bracketed paste early. Line breaks are sent as Enter sends them.
    pub fn encode_paste(&self, text: &str) -> Vec<u8> {
        let mut out = Vec::with_capacity(text.len() + 12);
        if self.modes.bracketed_paste {
            out.extend_from_slice(b"\x1b[200~");
        }
        let mut after_cr = false;
        for c in text.chars() {
            match c {
                '\r' => out.push(b'\r'),
                '\n' if after_cr => {}
                '\n' => out.push(b'\r'),
                '\t' => out.push(b'\t'),
                c if c.is_control() => {}
                c => out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
            }
            after_cr = c == '\r';
        }
        if self.modes.bracketed_paste {
            out.extend_from_slice(b"\x1b[201~");
        }
        out
    }

    /// True if pasting this text would press Enter in a program that cannot
    /// tell pasting from typing. A window should ask the user first.
    pub fn paste_runs_commands(&self, text: &str) -> bool {
        !self.modes.bracketed_paste && text.contains(['\n', '\r'])
    }

    /// The bytes for the window gaining or losing focus.
    pub fn encode_focus(&self, focused: bool) -> Vec<u8> {
        if !self.modes.focus_events {
            return Vec::new();
        }
        Vec::from(if focused { *b"\x1b[I" } else { *b"\x1b[O" })
    }
}

/// Keys that type: Control makes control characters, Alt puts an escape first.
fn encode_text(out: &mut Vec<u8>, key: char, mods: Mods, text: &str) {
    if mods.ctrl {
        // The typed character first, then the key itself for layouts where
        // Control gives no text or a letter outside ASCII.
        let typed = text.chars().next().filter(char::is_ascii);
        if let Some(byte) = typed.and_then(control_code).or_else(|| control_code(key)) {
            if mods.alt {
                out.push(0x1B);
            }
            out.push(byte);
            return;
        }
    }
    let mut buf = [0; 4];
    let text = if text.is_empty() && (mods.ctrl || mods.alt) {
        let c = if mods.shift {
            key.to_ascii_uppercase()
        } else {
            key
        };
        c.encode_utf8(&mut buf)
    } else {
        text
    };
    if mods.alt && !text.is_empty() {
        out.push(0x1B);
    }
    out.extend_from_slice(text.as_bytes());
}

/// The byte Control gives with a character.
fn control_code(c: char) -> Option<u8> {
    Some(match c {
        'a'..='z' | 'A'..='Z' => c as u8 & 0x1F,
        ' ' | '@' | '2' => 0,
        '[' | '3' | '{' => 0x1B,
        '\\' | '4' | '|' => 0x1C,
        ']' | '5' | '}' => 0x1D,
        '`' => 0,
        '^' | '6' | '~' => 0x1E,
        '_' | '7' | '/' => 0x1F,
        '8' | '?' => 0x7F,
        _ => return None,
    })
}
