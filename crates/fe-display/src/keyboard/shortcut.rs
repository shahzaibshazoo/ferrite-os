//! Shortcuts and their names, such as `Ctrl+Shift+T`.

use core::fmt;
use core::str::FromStr;

use fe_ulib::abi::input::*;
use fe_ulib::{Errno, Result};

use super::{is_lock, is_modifier, navigation_code};
use crate::Modifiers;

/// The keys that have names: code, the name that is written, other names that
/// are understood.
const NAMED: &[(u16, &str, &[&str])] = &[
    (KEY_ENTER, "Enter", &["Return"]),
    (KEY_TAB, "Tab", &[]),
    (KEY_ESC, "Escape", &["Esc"]),
    (KEY_SPACE, "Space", &[]),
    (KEY_BACKSPACE, "Backspace", &[]),
    (KEY_DELETE, "Delete", &["Del"]),
    (KEY_INSERT, "Insert", &["Ins"]),
    (KEY_HOME, "Home", &[]),
    (KEY_END, "End", &[]),
    (KEY_PAGEUP, "PageUp", &["PgUp"]),
    (KEY_PAGEDOWN, "PageDown", &["PgDn"]),
    (KEY_UP, "Up", &[]),
    (KEY_DOWN, "Down", &[]),
    (KEY_LEFT, "Left", &[]),
    (KEY_RIGHT, "Right", &[]),
    (KEY_F1, "F1", &[]),
    (KEY_F2, "F2", &[]),
    (KEY_F3, "F3", &[]),
    (KEY_F4, "F4", &[]),
    (KEY_F5, "F5", &[]),
    (KEY_F6, "F6", &[]),
    (KEY_F7, "F7", &[]),
    (KEY_F8, "F8", &[]),
    (KEY_F9, "F9", &[]),
    (KEY_F10, "F10", &[]),
    (KEY_F11, "F11", &[]),
    (KEY_F12, "F12", &[]),
    (KEY_SYSRQ, "PrintScreen", &["Print"]),
    (KEY_PAUSE, "Pause", &[]),
    (KEY_COMPOSE, "Menu", &[]),
    (KEY_VOLUMEUP, "VolumeUp", &[]),
    (KEY_VOLUMEDOWN, "VolumeDown", &[]),
    (KEY_MUTE, "Mute", &[]),
    (KEY_POWER, "Power", &[]),
];

/// The key of a shortcut.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum ShortcutKey {
    /// The key with this character on it, in lower case. It moves with the
    /// layout: Ctrl+Z is on the key labelled Z.
    Char(char),
    /// A key with a name, by its `KEY_` code.
    Code(u16),
}

/// A key with the modifiers that must be held, exactly those.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub struct Shortcut {
    /// Control is held.
    pub ctrl: bool,
    /// Alt is held.
    pub alt: bool,
    /// Shift is held.
    pub shift: bool,
    /// Super is held.
    pub meta: bool,
    /// The key.
    pub key: ShortcutKey,
}

/// Lower case, where that is one character again.
fn lower(c: char) -> char {
    let mut l = c.to_lowercase();
    match (l.next(), l.next()) {
        (Some(l), None) => l,
        _ => c,
    }
}

/// The capital that stands for a key, where it leads back to the same key.
fn label(c: char) -> char {
    let mut u = c.to_uppercase();
    match (u.next(), u.next()) {
        (Some(u), None) if lower(u) == c => u,
        _ => c,
    }
}

impl Shortcut {
    /// Read a name such as `Ctrl+Shift+T`, `Super+Left` or `Ctrl++`. Case does
    /// not matter. Modifiers are `Ctrl` (or `Control`), `Alt`, `Shift` and
    /// `Super` (or `Meta`, `Win`). `EINVAL` for anything else.
    pub fn parse(text: &str) -> Result<Shortcut> {
        let text = text.trim();
        // A plus sign as the key would otherwise look like a separator.
        let (held, key) = if text == "+" {
            (None, "+")
        } else if let Some(held) = text.strip_suffix("++") {
            (Some(held), "+")
        } else {
            match text.rsplit_once('+') {
                Some((held, key)) => (Some(held), key.trim()),
                None => (None, text),
            }
        };
        let mut shortcut = Shortcut {
            ctrl: false,
            alt: false,
            shift: false,
            meta: false,
            key: Shortcut::parse_key(key)?,
        };
        for name in held.into_iter().flat_map(|h| h.split('+')) {
            let name = name.trim();
            let is = |other: &str| name.eq_ignore_ascii_case(other);
            let flag = if is("ctrl") || is("control") {
                &mut shortcut.ctrl
            } else if is("alt") {
                &mut shortcut.alt
            } else if is("shift") {
                &mut shortcut.shift
            } else if is("super") || is("meta") || is("win") {
                &mut shortcut.meta
            } else {
                return Err(Errno::EINVAL);
            };
            if *flag {
                return Err(Errno::EINVAL);
            }
            *flag = true;
        }
        Ok(shortcut)
    }

    fn parse_key(name: &str) -> Result<ShortcutKey> {
        let found = NAMED.iter().find(|(_, main, others)| {
            name.eq_ignore_ascii_case(main) || others.iter().any(|o| name.eq_ignore_ascii_case(o))
        });
        if let Some(&(code, ..)) = found {
            return Ok(ShortcutKey::Code(code));
        }
        if name.eq_ignore_ascii_case("plus") {
            return Ok(ShortcutKey::Char('+'));
        }
        if name.eq_ignore_ascii_case("minus") {
            return Ok(ShortcutKey::Char('-'));
        }
        let mut chars = name.chars();
        match (chars.next(), chars.next()) {
            (Some(c), None) if !c.is_whitespace() && !c.is_control() => {
                Ok(ShortcutKey::Char(lower(c)))
            }
            _ => Err(Errno::EINVAL),
        }
    }

    /// Whether a key event is this shortcut. Pass the fields of
    /// [`Event::Key`](crate::Event) of a press or repeat.
    ///
    /// The plus key is forgiving, as zooming with it is expected to work on
    /// every layout: `Ctrl++` also takes the key with `=`, with or without
    /// Shift.
    pub fn matches(&self, code: u16, symbol: Option<char>, modifiers: Modifiers) -> bool {
        if modifiers.altgr
            || self.ctrl != modifiers.ctrl
            || self.alt != modifiers.alt
            || self.meta != modifiers.meta
        {
            return false;
        }
        match self.key {
            ShortcutKey::Char('+') => matches!(symbol, Some('+' | '=')),
            ShortcutKey::Char(c) => self.shift == modifiers.shift && symbol.map(lower) == Some(c),
            ShortcutKey::Code(k) => {
                self.shift == modifiers.shift && navigation_code(code, modifiers) == k
            }
        }
    }

    /// The shortcut a key event makes, for letting the user record one. `None`
    /// for modifier and lock keys and for keys without a name or character.
    pub fn from_event(code: u16, symbol: Option<char>, modifiers: Modifiers) -> Option<Shortcut> {
        if is_modifier(code) || is_lock(code) {
            return None;
        }
        let code = navigation_code(code, modifiers);
        let key = if NAMED.iter().any(|n| n.0 == code) {
            ShortcutKey::Code(code)
        } else {
            ShortcutKey::Char(lower(symbol?))
        };
        Some(Shortcut {
            ctrl: modifiers.ctrl,
            alt: modifiers.alt,
            shift: modifiers.shift,
            meta: modifiers.meta,
            key,
        })
    }
}

impl FromStr for Shortcut {
    type Err = Errno;
    fn from_str(s: &str) -> Result<Shortcut> {
        Shortcut::parse(s)
    }
}

/// Written as `Super+Ctrl+Alt+Shift+Key`, which [`Shortcut::parse`] reads.
impl fmt::Display for Shortcut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (held, name) in [
            (self.meta, "Super+"),
            (self.ctrl, "Ctrl+"),
            (self.alt, "Alt+"),
            (self.shift, "Shift+"),
        ] {
            if held {
                f.write_str(name)?;
            }
        }
        match self.key {
            ShortcutKey::Char(c) => write!(f, "{}", label(c)),
            ShortcutKey::Code(code) => match NAMED.iter().find(|n| n.0 == code) {
                Some(n) => f.write_str(n.1),
                None => write!(f, "Key{code}"),
            },
        }
    }
}
