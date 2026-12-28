//! Keyboard layouts: from key codes to text.
//!
//! The server keeps one [`Keyboard`] and feeds it every key event of the input
//! devices. It tracks the modifiers and locks, composes dead keys and says what
//! each key types. Programs that only read [`Event::Key`](crate::Event) need
//! [`Shortcut`] and [`navigation_code`].
//!
//! ```
//! use fe_display::keyboard::{Keyboard, Layout};
//!
//! let mut keyboard = Keyboard::new(Layout::from_name("de").unwrap_or_default());
//! // KEY_Y of evdev is labelled Z on a German keyboard.
//! let stroke = keyboard.handle(21, 1).expect("a key press");
//! assert_eq!(stroke.text, "z");
//! let event = stroke.into_event(1);
//! assert_eq!(event.window(), Some(1));
//! ```

mod compose;
mod layouts;
mod shortcut;

pub use shortcut::{Shortcut, ShortcutKey};

use fe_ulib::abi::input::*;
use fe_ulib::prelude::*;

use crate::{Event, KeyAction, Modifiers, WindowId};
use layouts::Table;

/// A keyboard layout.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Layout {
    /// English as used in the United States.
    #[default]
    Us,
    /// English as used in the United Kingdom.
    Uk,
    /// German.
    De,
    /// French, AZERTY.
    Fr,
    /// Spanish.
    Es,
    /// Italian.
    It,
    /// Portuguese of Portugal.
    Pt,
    /// Turkish Q.
    Tr,
    /// Urdu, phonetic.
    Ur,
    /// Arabic, phonetic.
    Ar,
}

/// What a key has at one level.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Symbol {
    /// It types this character.
    Char(char),
    /// It is a dead key for this accent.
    Dead(char),
}

/// How to type a character, from [`Layout::find_char`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct KeyChord {
    /// The key.
    pub code: u16,
    /// Hold Shift.
    pub shift: bool,
    /// Hold AltGr, which is [`KEY_RIGHTALT`].
    pub altgr: bool,
}

impl Layout {
    /// Every layout.
    pub const ALL: [Layout; 10] = [
        Layout::Us,
        Layout::Uk,
        Layout::De,
        Layout::Fr,
        Layout::Es,
        Layout::It,
        Layout::Pt,
        Layout::Tr,
        Layout::Ur,
        Layout::Ar,
    ];

    /// The short name, as written in `/etc/ferrite.conf`.
    pub fn name(self) -> &'static str {
        match self {
            Layout::Us => "us",
            Layout::Uk => "uk",
            Layout::De => "de",
            Layout::Fr => "fr",
            Layout::Es => "es",
            Layout::It => "it",
            Layout::Pt => "pt",
            Layout::Tr => "tr",
            Layout::Ur => "ur",
            Layout::Ar => "ar",
        }
    }

    /// The name to show to people.
    pub fn title(self) -> &'static str {
        match self {
            Layout::Us => "English (US)",
            Layout::Uk => "English (UK)",
            Layout::De => "German",
            Layout::Fr => "French",
            Layout::Es => "Spanish",
            Layout::It => "Italian",
            Layout::Pt => "Portuguese",
            Layout::Tr => "Turkish",
            Layout::Ur => "Urdu (phonetic)",
            Layout::Ar => "Arabic (phonetic)",
        }
    }

    /// The layout with this short name. `gb` is taken for `uk`.
    pub fn from_name(name: &str) -> Option<Layout> {
        if name == "gb" {
            return Some(Layout::Uk);
        }
        Layout::ALL.into_iter().find(|l| l.name() == name)
    }

    /// Whether the right Alt key is AltGr, which types more characters.
    pub fn has_altgr(self) -> bool {
        self != Layout::Us
    }

    fn table(self) -> &'static Table {
        match self {
            Layout::Us => &layouts::US,
            Layout::Uk => &layouts::UK,
            Layout::De => &layouts::DE,
            Layout::Fr => &layouts::FR,
            Layout::Es => &layouts::ES,
            Layout::It => &layouts::IT,
            Layout::Pt => &layouts::PT,
            Layout::Tr => &layouts::TR,
            Layout::Ur => &layouts::UR,
            Layout::Ar => &layouts::AR,
        }
    }

    /// What the key has with these modifiers, `None` for keys that type
    /// nothing. The keypad is not part of the layout.
    pub fn symbol(self, code: u16, shift: bool, altgr: bool) -> Option<Symbol> {
        let table = self.table();
        let at = |first: u16| usize::from(code - first);
        let levels = match code {
            KEY_GRAVE => table.number[0],
            KEY_1..=KEY_EQUAL => table.number[1 + at(KEY_1)],
            KEY_Q..=KEY_RIGHTBRACE => table.upper[at(KEY_Q)],
            KEY_A..=KEY_APOSTROPHE => table.home[at(KEY_A)],
            KEY_BACKSLASH => table.home[11],
            KEY_102ND => table.lower[0],
            KEY_Z..=KEY_SLASH => table.lower[1 + at(KEY_Z)],
            KEY_SPACE => table.space,
            _ => return None,
        };
        // Shift does not change the space bar.
        let shift = shift && code != KEY_SPACE;
        let level = usize::from(shift) + 2 * usize::from(altgr);
        let c = levels.chars().nth(level).filter(|&c| c != '\0')?;
        Some(match compose::accent(c) {
            Some(accent) => Symbol::Dead(accent),
            None => Symbol::Char(c),
        })
    }

    /// The key and modifiers that type `c` directly, for turning characters
    /// from elsewhere into key presses. `None` when the layout has no key for
    /// it, or only a dead key sequence.
    pub fn find_char(self, c: char) -> Option<KeyChord> {
        if c == ' ' {
            return Some(KeyChord {
                code: KEY_SPACE,
                shift: false,
                altgr: false,
            });
        }
        // Plain first, so that the simplest way is found. The key that only
        // ISO keyboards have comes last.
        let levels = [(false, false), (true, false), (false, true), (true, true)];
        let usual = levels
            .iter()
            .flat_map(|&level| (KEY_1..KEY_102ND).map(move |code| (code, level)));
        let extra = levels.iter().map(|&level| (KEY_102ND, level));
        usual
            .chain(extra)
            .find(|&(code, (shift, altgr))| {
                self.symbol(code, shift, altgr) == Some(Symbol::Char(c))
            })
            .map(|(code, (shift, altgr))| KeyChord { code, shift, altgr })
    }

    /// The character that names the key in shortcuts.
    fn shortcut_symbol(self, code: u16) -> Option<char> {
        // Digits are digits, also where Shift is needed to type them.
        if (KEY_1..=KEY_0).contains(&code) {
            let n = u32::from(code - KEY_1 + 1) % 10;
            return char::from_digit(n, 10);
        }
        let plain = |layout: Layout| match layout.symbol(code, false, false) {
            Some(Symbol::Char(c) | Symbol::Dead(c)) => Some(c),
            None => None,
        };
        // Shortcuts are written with Latin letters. A layout for another
        // script uses those of the US keyboard.
        plain(self)
            .filter(|&c| c < '\u{250}')
            .or_else(|| plain(Layout::Us))
    }
}

/// Keys of the keypad whose meaning depends on num lock: the code, the
/// character and the key it stands for otherwise.
const KEYPAD: [(u16, char, u16); 11] = [
    (KEY_KP0, '0', KEY_INSERT),
    (KEY_KP1, '1', KEY_END),
    (KEY_KP2, '2', KEY_DOWN),
    (KEY_KP3, '3', KEY_PAGEDOWN),
    (KEY_KP4, '4', KEY_LEFT),
    (KEY_KP5, '5', KEY_KP5),
    (KEY_KP6, '6', KEY_RIGHT),
    (KEY_KP7, '7', KEY_HOME),
    (KEY_KP8, '8', KEY_UP),
    (KEY_KP9, '9', KEY_PAGEUP),
    (KEY_KPDOT, '.', KEY_DELETE),
];

/// Whether the keypad types digits: num lock on, and Shift not held, which
/// turns it round.
fn keypad_types(modifiers: Modifiers) -> bool {
    modifiers.num_lock && !modifiers.shift
}

/// The key that `code` acts as. With num lock off the keypad moves around:
/// this gives `KEY_HOME` for the 7 of the keypad and so on. The keypad's Enter
/// is always `KEY_ENTER`. Every other code is returned as it is.
pub fn navigation_code(code: u16, modifiers: Modifiers) -> u16 {
    if code == KEY_KPENTER {
        return KEY_ENTER;
    }
    if !keypad_types(modifiers)
        && let Some(&(.., other)) = KEYPAD.iter().find(|k| k.0 == code)
    {
        return other;
    }
    code
}

/// The bit of a modifier key in [`Keyboard::held`].
fn modifier_bit(code: u16) -> Option<u8> {
    [
        KEY_LEFTSHIFT,
        KEY_RIGHTSHIFT,
        KEY_LEFTCTRL,
        KEY_RIGHTCTRL,
        KEY_LEFTALT,
        KEY_RIGHTALT,
        KEY_LEFTMETA,
        KEY_RIGHTMETA,
    ]
    .iter()
    .position(|&k| k == code)
    .map(|i| 1 << i)
}

fn is_modifier(code: u16) -> bool {
    modifier_bit(code).is_some()
}

fn is_lock(code: u16) -> bool {
    matches!(code, KEY_CAPSLOCK | KEY_NUMLOCK | KEY_SCROLLLOCK)
}

/// One key event, ready to be sent to a window.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct KeyStroke {
    /// The `KEY_` code.
    pub code: u16,
    /// Down, up or repeating.
    pub action: KeyAction,
    /// Keys held and locks on, after this event.
    pub modifiers: Modifiers,
    /// The character that names the key, see [`Event::Key`](crate::Event).
    pub symbol: Option<char>,
    /// What is typed.
    pub text: String,
}

impl KeyStroke {
    /// The event that carries this to `window`.
    pub fn into_event(self, window: WindowId) -> Event {
        Event::Key {
            window,
            code: self.code,
            action: self.action,
            modifiers: self.modifiers,
            symbol: self.symbol,
            text: self.text,
        }
    }
}

/// The state of the keyboard: layout, held modifiers, locks and a dead key
/// that waits for its letter.
#[derive(Debug, Default)]
pub struct Keyboard {
    layout: Layout,
    /// One bit per modifier key, so that releasing one Shift key leaves the
    /// other one held.
    held: u8,
    caps_lock: bool,
    num_lock: bool,
    dead: Option<char>,
    /// Keys whose press was used up and whose release must not be seen.
    swallowed: Vec<u16>,
}

impl Keyboard {
    /// A keyboard with nothing held and both locks off, like the lights of a
    /// keyboard that was just plugged in.
    pub fn new(layout: Layout) -> Keyboard {
        Keyboard {
            layout,
            ..Keyboard::default()
        }
    }

    /// The layout in use.
    pub fn layout(&self) -> Layout {
        self.layout
    }

    /// Change the layout. A waiting dead key is forgotten.
    pub fn set_layout(&mut self, layout: Layout) {
        self.layout = layout;
        self.dead = None;
    }

    /// Set caps lock and num lock.
    pub fn set_locks(&mut self, caps_lock: bool, num_lock: bool) {
        self.caps_lock = caps_lock;
        self.num_lock = num_lock;
    }

    /// Forget held keys and a waiting dead key, for when releases may have been
    /// missed. The locks stay.
    pub fn reset(&mut self) {
        self.held = 0;
        self.dead = None;
        self.swallowed.clear();
    }

    /// The accent of the dead key that waits for a letter.
    pub fn pending_accent(&self) -> Option<char> {
        self.dead
    }

    /// The modifiers as they are now, also for pointer events.
    pub fn modifiers(&self) -> Modifiers {
        let held = |code| modifier_bit(code).is_some_and(|bit| self.held & bit != 0);
        let right_alt = held(KEY_RIGHTALT);
        let altgr = right_alt && self.layout.has_altgr();
        Modifiers {
            shift: held(KEY_LEFTSHIFT) || held(KEY_RIGHTSHIFT),
            ctrl: held(KEY_LEFTCTRL) || held(KEY_RIGHTCTRL),
            alt: held(KEY_LEFTALT) || (right_alt && !altgr),
            altgr,
            meta: held(KEY_LEFTMETA) || held(KEY_RIGHTMETA),
            caps_lock: self.caps_lock,
            num_lock: self.num_lock,
        }
    }

    /// Take one `EV_KEY` event of the input device: `value` 1 is a press, 0 a
    /// release and 2 a repeat.
    ///
    /// `None` when nothing is to be told: for buttons and unknown values, and
    /// for Backspace or Escape that only cancelled a dead key.
    pub fn handle(&mut self, code: u16, value: i32) -> Option<KeyStroke> {
        let action = match value {
            0 => KeyAction::Released,
            1 => KeyAction::Pressed,
            2 => KeyAction::Repeated,
            _ => return None,
        };
        // Buttons start here.
        if code >= 0x100 {
            return None;
        }
        if let Some(at) = self.swallowed.iter().position(|&c| c == code) {
            if action == KeyAction::Repeated {
                return None;
            }
            self.swallowed.swap_remove(at);
            if action == KeyAction::Released {
                return None;
            }
        }
        if let Some(bit) = modifier_bit(code) {
            if action == KeyAction::Released {
                self.held &= !bit;
            } else {
                self.held |= bit;
            }
        } else if action == KeyAction::Pressed {
            match code {
                KEY_CAPSLOCK => self.caps_lock = !self.caps_lock,
                KEY_NUMLOCK => self.num_lock = !self.num_lock,
                _ => {}
            }
        }
        let modifiers = self.modifiers();
        let mut text = String::new();
        if action != KeyAction::Released && !is_modifier(code) && !is_lock(code) {
            if modifiers.command() {
                self.dead = None;
            } else {
                match self.typed(code, modifiers) {
                    // A held dead key does nothing more.
                    Some(Symbol::Dead(_)) if action == KeyAction::Repeated => {}
                    Some(Symbol::Dead(accent)) => match self.dead.replace(accent) {
                        None => {}
                        Some(before) => {
                            text.push(before);
                            // Twice the same key types the accent once.
                            if before == accent {
                                self.dead = None;
                            }
                        }
                    },
                    Some(Symbol::Char(c)) => match self.dead.take() {
                        Some(accent) => compose::after_dead(accent, c, &mut text),
                        None => text.push(c),
                    },
                    None => {
                        let cancelled = self.dead.take().is_some();
                        if cancelled
                            && action == KeyAction::Pressed
                            && matches!(code, KEY_BACKSPACE | KEY_ESC)
                        {
                            self.swallowed.push(code);
                            return None;
                        }
                    }
                }
            }
        }
        Some(KeyStroke {
            code,
            action,
            modifiers,
            symbol: self.symbol_of(code, modifiers),
            text,
        })
    }

    /// What the key types with these modifiers, keypad and caps lock
    /// included.
    fn typed(&self, code: u16, modifiers: Modifiers) -> Option<Symbol> {
        if let Some(c) = self.keypad_char(code, modifiers) {
            return Some(Symbol::Char(c));
        }
        let altgr = modifiers.altgr;
        let mut shift = modifiers.shift;
        // Caps lock turns Shift round for letters only.
        if modifiers.caps_lock
            && let (Some(Symbol::Char(small)), Some(Symbol::Char(capital))) = (
                self.layout.symbol(code, false, altgr),
                self.layout.symbol(code, true, altgr),
            )
            && small.is_lowercase()
            && capital.is_uppercase()
        {
            shift = !shift;
        }
        self.layout.symbol(code, shift, altgr)
    }

    fn keypad_char(&self, code: u16, modifiers: Modifiers) -> Option<char> {
        match code {
            KEY_KPSLASH => Some('/'),
            KEY_KPASTERISK => Some('*'),
            KEY_KPMINUS => Some('-'),
            KEY_KPPLUS => Some('+'),
            KEY_KPEQUAL => Some('='),
            KEY_KPDOT if keypad_types(modifiers) => {
                // These two keyboards have a comma on the keypad.
                Some(if matches!(self.layout, Layout::De | Layout::Tr) {
                    ','
                } else {
                    '.'
                })
            }
            _ if keypad_types(modifiers) => KEYPAD.iter().find(|k| k.0 == code).map(|k| k.1),
            _ => None,
        }
    }

    fn symbol_of(&self, code: u16, modifiers: Modifiers) -> Option<char> {
        self.keypad_char(code, modifiers)
            .or_else(|| self.layout.shortcut_symbol(code))
    }
}
