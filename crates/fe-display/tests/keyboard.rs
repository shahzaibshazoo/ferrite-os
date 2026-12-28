//! The layouts against the characters their keyboards are known for, dead
//! keys, locks and shortcut names.

use fe_display::keyboard::{
    KeyChord, Keyboard, Layout, Shortcut, ShortcutKey, Symbol, navigation_code,
};
use fe_display::{Event, KeyAction, Modifiers};
use fe_ulib::Errno;
use fe_ulib::abi::input::*;

/// A keyboard to type on.
struct Typist(Keyboard);

impl Typist {
    fn new(layout: Layout) -> Typist {
        Typist(Keyboard::new(layout))
    }

    /// Press and release, and give what the press typed.
    fn key(&mut self, code: u16) -> String {
        let text = self.0.handle(code, 1).map_or(String::new(), |s| s.text);
        if let Some(up) = self.0.handle(code, 0) {
            assert_eq!(up.text, "", "a release types nothing");
        }
        text
    }

    fn with(&mut self, held: &[u16], code: u16) -> String {
        held.iter().for_each(|&c| drop(self.0.handle(c, 1)));
        let text = self.key(code);
        held.iter().for_each(|&c| drop(self.0.handle(c, 0)));
        text
    }

    fn shift(&mut self, code: u16) -> String {
        self.with(&[KEY_LEFTSHIFT], code)
    }

    fn altgr(&mut self, code: u16) -> String {
        self.with(&[KEY_RIGHTALT], code)
    }

    fn row(&mut self, codes: &[u16]) -> String {
        codes.iter().map(|&c| self.key(c)).collect()
    }

    fn shifted_row(&mut self, codes: &[u16]) -> String {
        codes.iter().map(|&c| self.shift(c)).collect()
    }
}

const DIGITS: [u16; 10] = [
    KEY_1, KEY_2, KEY_3, KEY_4, KEY_5, KEY_6, KEY_7, KEY_8, KEY_9, KEY_0,
];
const QWERTY: [u16; 6] = [KEY_Q, KEY_W, KEY_E, KEY_R, KEY_T, KEY_Y];

#[test]
fn us() {
    let mut t = Typist::new(Layout::Us);
    assert_eq!(t.row(&QWERTY), "qwerty");
    assert_eq!(t.shifted_row(&QWERTY), "QWERTY");
    assert_eq!(t.row(&DIGITS), "1234567890");
    assert_eq!(t.shifted_row(&DIGITS), "!@#$%^&*()");
    let punctuation = [
        KEY_GRAVE,
        KEY_MINUS,
        KEY_EQUAL,
        KEY_LEFTBRACE,
        KEY_RIGHTBRACE,
        KEY_BACKSLASH,
        KEY_SEMICOLON,
        KEY_APOSTROPHE,
        KEY_COMMA,
        KEY_DOT,
        KEY_SLASH,
    ];
    assert_eq!(t.row(&punctuation), "`-=[]\\;',./");
    assert_eq!(t.shifted_row(&punctuation), "~_+{}|:\"<>?");
    assert_eq!(t.key(KEY_SPACE), " ");
    assert_eq!(t.shift(KEY_SPACE), " ");
}

#[test]
fn uk() {
    let mut t = Typist::new(Layout::Uk);
    assert_eq!(t.row(&QWERTY), "qwerty");
    assert_eq!(t.shift(KEY_2), "\"");
    assert_eq!(t.shift(KEY_3), "£");
    assert_eq!(t.altgr(KEY_4), "€");
    assert_eq!(t.shift(KEY_APOSTROPHE), "@");
    assert_eq!(t.key(KEY_BACKSLASH), "#");
    assert_eq!(t.shift(KEY_BACKSLASH), "~");
    assert_eq!(t.key(KEY_102ND), "\\");
    assert_eq!(t.shift(KEY_102ND), "|");
    assert_eq!(t.shift(KEY_GRAVE), "¬");
    assert_eq!(t.altgr(KEY_E), "é");
}

#[test]
fn german() {
    let mut t = Typist::new(Layout::De);
    assert_eq!(t.row(&QWERTY), "qwertz");
    assert_eq!(t.key(KEY_Z), "y");
    assert_eq!(
        t.row(&[KEY_LEFTBRACE, KEY_SEMICOLON, KEY_APOSTROPHE, KEY_MINUS]),
        "üöäß"
    );
    assert_eq!(t.shifted_row(&DIGITS), "!\"§$%&/()=");
    assert_eq!(t.altgr(KEY_Q), "@");
    assert_eq!(t.altgr(KEY_E), "€");
    assert_eq!(t.altgr(KEY_M), "µ");
    let braces: String = [KEY_7, KEY_8, KEY_9, KEY_0].map(|c| t.altgr(c)).concat();
    assert_eq!(braces, "{[]}");
    assert_eq!(t.altgr(KEY_MINUS), "\\");
    assert_eq!(t.altgr(KEY_RIGHTBRACE), "~");
    assert_eq!(t.key(KEY_102ND), "<");
    assert_eq!(t.altgr(KEY_102ND), "|");
    assert_eq!(t.key(KEY_BACKSLASH), "#");
    assert_eq!(t.shift(KEY_RIGHTBRACE), "*");
}

#[test]
fn french() {
    let mut t = Typist::new(Layout::Fr);
    assert_eq!(t.row(&QWERTY), "azerty");
    assert_eq!(t.row(&[KEY_A, KEY_Z, KEY_SEMICOLON, KEY_M]), "qwm,");
    assert_eq!(t.row(&DIGITS), "&é\"'(-è_çà");
    assert_eq!(t.shifted_row(&DIGITS), "1234567890");
    assert_eq!(t.altgr(KEY_0), "@");
    assert_eq!(t.altgr(KEY_3), "#");
    assert_eq!(t.altgr(KEY_E), "€");
    assert_eq!(t.shift(KEY_COMMA), ".");
    assert_eq!(t.key(KEY_APOSTROPHE), "ù");
}

#[test]
fn spanish() {
    let mut t = Typist::new(Layout::Es);
    assert_eq!(t.row(&QWERTY), "qwerty");
    assert_eq!(t.key(KEY_SEMICOLON), "ñ");
    assert_eq!(t.shift(KEY_SEMICOLON), "Ñ");
    assert_eq!(t.key(KEY_BACKSLASH), "ç");
    assert_eq!(t.key(KEY_EQUAL), "¡");
    assert_eq!(t.shift(KEY_EQUAL), "¿");
    assert_eq!(t.altgr(KEY_2), "@");
    assert_eq!(t.shift(KEY_3), "·");
    assert_eq!(t.shift(KEY_7), "/");
    assert_eq!(t.key(KEY_GRAVE), "º");
}

#[test]
fn italian() {
    let mut t = Typist::new(Layout::It);
    let vowels = [
        KEY_LEFTBRACE,
        KEY_SEMICOLON,
        KEY_APOSTROPHE,
        KEY_BACKSLASH,
        KEY_EQUAL,
    ];
    assert_eq!(t.row(&vowels), "èòàùì");
    assert_eq!(t.shift(KEY_LEFTBRACE), "é");
    assert_eq!(t.altgr(KEY_SEMICOLON), "@");
    assert_eq!(t.altgr(KEY_APOSTROPHE), "#");
    assert_eq!(t.altgr(KEY_LEFTBRACE), "[");
    assert_eq!(t.altgr(KEY_RIGHTBRACE), "]");
    assert_eq!(t.shift(KEY_3), "£");
}

#[test]
fn portuguese() {
    let mut t = Typist::new(Layout::Pt);
    assert_eq!(t.key(KEY_SEMICOLON), "ç");
    assert_eq!(t.key(KEY_APOSTROPHE), "º");
    assert_eq!(t.shift(KEY_APOSTROPHE), "ª");
    assert_eq!(t.key(KEY_EQUAL), "«");
    assert_eq!(t.altgr(KEY_2), "@");
    assert_eq!(t.altgr(KEY_3), "£");
    assert_eq!(t.key(KEY_LEFTBRACE), "+");
}

#[test]
fn turkish() {
    let mut t = Typist::new(Layout::Tr);
    assert_eq!(t.row(&QWERTY), "qwerty");
    assert_eq!(t.key(KEY_I), "ı");
    assert_eq!(t.shift(KEY_I), "I");
    assert_eq!(t.key(KEY_APOSTROPHE), "i");
    assert_eq!(t.shift(KEY_APOSTROPHE), "İ");
    let letters = [
        KEY_LEFTBRACE,
        KEY_RIGHTBRACE,
        KEY_SEMICOLON,
        KEY_COMMA,
        KEY_DOT,
    ];
    assert_eq!(t.row(&letters), "ğüşöç");
    assert_eq!(t.altgr(KEY_Q), "@");
    assert_eq!(t.altgr(KEY_T), "₺");
}

#[test]
fn urdu() {
    let mut t = Typist::new(Layout::Ur);
    assert_eq!(t.row(&[KEY_Q, KEY_W, KEY_E, KEY_R, KEY_T]), "قوعرت");
    assert_eq!(t.row(&[KEY_A, KEY_S, KEY_D, KEY_K, KEY_L]), "اسدکل");
    assert_eq!(t.shift(KEY_T), "ٹ");
    assert_eq!(t.shift(KEY_R), "ڑ");
    assert_eq!(t.shift(KEY_D), "ڈ");
    assert_eq!(t.shift(KEY_H), "ھ");
    assert_eq!(t.row(&[KEY_1, KEY_2, KEY_3]), "۱۲۳");
    assert_eq!(t.shift(KEY_1), "1");
    assert_eq!(t.key(KEY_DOT), "۔");
    assert_eq!(t.shift(KEY_SLASH), "؟");
    assert_eq!(t.altgr(KEY_SPACE), "\u{200C}");
    for letter in "اآبپتٹثجچحخدڈذرڑزژسشصضطظعغفقکگلمنںوہھءیے".chars()
    {
        assert!(Layout::Ur.find_char(letter).is_some(), "{letter}");
    }
}

#[test]
fn arabic() {
    let mut t = Typist::new(Layout::Ar);
    assert_eq!(t.row(&[KEY_Q, KEY_W, KEY_E, KEY_R, KEY_T]), "قشعرت");
    assert_eq!(t.row(&[KEY_A, KEY_S, KEY_D, KEY_F, KEY_H]), "اسدفح");
    assert_eq!(t.shift(KEY_A), "آ");
    assert_eq!(t.altgr(KEY_A), "\u{64E}");
    assert_eq!(t.row(&[KEY_1, KEY_2, KEY_0]), "١٢٠");
    assert_eq!(t.key(KEY_COMMA), "،");
    for letter in "ءآأؤإئابةتثجحخدذرزسشصضطظعغفقكلمنهوىي".chars()
    {
        assert!(Layout::Ar.find_char(letter).is_some(), "{letter}");
    }
}

#[test]
fn every_latin_layout_can_type_all_of_ascii() {
    let latin = Layout::ALL
        .into_iter()
        .filter(|l| !matches!(l, Layout::Ur | Layout::Ar));
    for layout in latin {
        for c in (b' '..=b'~').map(char::from) {
            let dead = || {
                (KEY_1..=KEY_102ND).any(|code| {
                    [(false, false), (true, false), (false, true), (true, true)]
                        .iter()
                        .any(|&(s, a)| layout.symbol(code, s, a) == Some(Symbol::Dead(c)))
                })
            };
            assert!(layout.find_char(c).is_some() || dead(), "{layout:?} {c:?}");
        }
    }
}

#[test]
fn find_char_and_typing_agree() {
    for layout in Layout::ALL {
        let mut t = Typist::new(layout);
        for code in 0..0x100 {
            for level in 0..4 {
                let (shift, altgr) = (level & 1 != 0, level & 2 != 0);
                let Some(Symbol::Char(c)) = layout.symbol(code, shift, altgr) else {
                    continue;
                };
                assert!(!c.is_control(), "{layout:?} {code} {c:?}");
                let Some(chord) = layout.find_char(c) else {
                    panic!("{layout:?} {c:?}");
                };
                let mut held = Vec::new();
                if chord.shift {
                    held.push(KEY_LEFTSHIFT);
                }
                if chord.altgr {
                    held.push(KEY_RIGHTALT);
                }
                assert_eq!(t.with(&held, chord.code), c.to_string(), "{layout:?}");
            }
        }
    }
    assert_eq!(
        Layout::De.find_char('@'),
        Some(KeyChord {
            code: KEY_Q,
            shift: false,
            altgr: true
        })
    );
    assert_eq!(Layout::Us.find_char('é'), None);
}

#[test]
fn names() {
    for layout in Layout::ALL {
        assert_eq!(Layout::from_name(layout.name()), Some(layout));
        assert!(!layout.title().is_empty());
    }
    assert_eq!(Layout::from_name("gb"), Some(Layout::Uk));
    assert_eq!(Layout::from_name("dvorak"), None);
    assert_eq!(Layout::default(), Layout::Us);
}

#[test]
fn caps_lock_changes_letters_only() {
    let mut t = Typist::new(Layout::De);
    t.key(KEY_CAPSLOCK);
    assert!(t.0.modifiers().caps_lock);
    assert_eq!(t.row(&[KEY_Q, KEY_LEFTBRACE]), "QÜ");
    // Shift turns it round.
    assert_eq!(t.shift(KEY_Q), "q");
    assert_eq!(t.shift(KEY_LEFTBRACE), "ü");
    // Digits, punctuation and the sharp s stay.
    assert_eq!(t.row(&[KEY_1, KEY_MINUS, KEY_COMMA]), "1ß,");
    assert_eq!(t.altgr(KEY_Q), "@");
    t.key(KEY_CAPSLOCK);
    assert_eq!(t.key(KEY_Q), "q");

    let mut t = Typist::new(Layout::Tr);
    t.key(KEY_CAPSLOCK);
    assert_eq!(t.row(&[KEY_APOSTROPHE, KEY_I]), "İI");

    let mut t = Typist::new(Layout::Fr);
    t.key(KEY_CAPSLOCK);
    assert_eq!(t.row(&[KEY_2, KEY_Q]), "éA");

    // Holding caps lock does not flicker.
    let mut k = Keyboard::new(Layout::Us);
    k.handle(KEY_CAPSLOCK, 1);
    k.handle(KEY_CAPSLOCK, 2);
    k.handle(KEY_CAPSLOCK, 2);
    k.handle(KEY_CAPSLOCK, 0);
    assert!(k.modifiers().caps_lock);
}

#[test]
fn keypad_follows_num_lock() {
    let pad = [KEY_KP7, KEY_KP0, KEY_KPDOT];
    let mut t = Typist::new(Layout::Us);
    assert_eq!(t.row(&pad), "");
    assert_eq!(t.row(&[KEY_KPSLASH, KEY_KPPLUS, KEY_KPENTER]), "/+");
    t.key(KEY_NUMLOCK);
    assert_eq!(t.row(&pad), "70.");
    // Shift turns it back into navigation.
    assert_eq!(t.shift(KEY_KP7), "");
    let on = t.0.modifiers();
    assert!(on.num_lock);
    let off = Modifiers::NONE;
    assert_eq!(navigation_code(KEY_KP7, off), KEY_HOME);
    assert_eq!(navigation_code(KEY_KP8, off), KEY_UP);
    assert_eq!(navigation_code(KEY_KPDOT, off), KEY_DELETE);
    assert_eq!(navigation_code(KEY_KP5, off), KEY_KP5);
    assert_eq!(navigation_code(KEY_KP7, on), KEY_KP7);
    assert_eq!(
        navigation_code(KEY_KP7, Modifiers { shift: true, ..on }),
        KEY_HOME
    );
    assert_eq!(navigation_code(KEY_KPENTER, on), KEY_ENTER);
    assert_eq!(navigation_code(KEY_A, off), KEY_A);

    for layout in [Layout::De, Layout::Tr] {
        let mut t = Typist::new(layout);
        t.0.set_locks(false, true);
        assert_eq!(t.key(KEY_KPDOT), ",");
    }
}

#[test]
fn dead_keys_compose() {
    let mut t = Typist::new(Layout::De);
    // The dead acute is left of Backspace, the circumflex left of 1.
    assert_eq!(t.key(KEY_EQUAL), "");
    assert_eq!(t.0.pending_accent(), Some('´'));
    assert_eq!(t.key(KEY_E), "é");
    assert_eq!(t.0.pending_accent(), None);
    assert_eq!(t.key(KEY_E), "e");
    // With Shift on the letter, and pressed in between.
    t.key(KEY_GRAVE);
    assert_eq!(t.shift(KEY_A), "Â");
    t.shift(KEY_EQUAL);
    assert_eq!(t.key(KEY_U), "ù");
    // Space and the key itself give the accent alone.
    t.key(KEY_GRAVE);
    assert_eq!(t.key(KEY_SPACE), "^");
    t.key(KEY_GRAVE);
    assert_eq!(t.key(KEY_GRAVE), "^");
    assert_eq!(t.0.pending_accent(), None);
    // A letter without that accent gives both.
    t.key(KEY_EQUAL);
    assert_eq!(t.key(KEY_B), "´b");
    // Another dead key types the first one and waits for itself.
    t.key(KEY_EQUAL);
    assert_eq!(t.key(KEY_GRAVE), "´");
    assert_eq!(t.key(KEY_O), "ô");

    let mut t = Typist::new(Layout::Fr);
    t.key(KEY_LEFTBRACE);
    assert_eq!(t.key(KEY_E), "ê");
    t.shift(KEY_LEFTBRACE);
    assert_eq!(t.key(KEY_I), "ï");

    let mut t = Typist::new(Layout::Pt);
    t.key(KEY_BACKSLASH);
    assert_eq!(t.key(KEY_A), "ã");
    t.key(KEY_BACKSLASH);
    assert_eq!(t.shift(KEY_O), "Õ");

    let mut t = Typist::new(Layout::Es);
    t.key(KEY_APOSTROPHE);
    assert_eq!(t.key(KEY_O), "ó");
    t.shift(KEY_APOSTROPHE);
    assert_eq!(t.key(KEY_U), "ü");
}

#[test]
fn dead_keys_can_be_given_up() {
    let mut k = Keyboard::new(Layout::De);
    for cancel in [KEY_BACKSPACE, KEY_ESC] {
        k.handle(KEY_EQUAL, 1);
        k.handle(KEY_EQUAL, 0);
        // The key that takes it back is not passed on, neither is its release.
        assert_eq!(k.handle(cancel, 1), None);
        assert_eq!(k.handle(cancel, 2), None);
        assert_eq!(k.handle(cancel, 0), None);
        assert_eq!(k.pending_accent(), None);
        assert!(k.handle(cancel, 1).is_some());
        assert!(k.handle(cancel, 0).is_some());
    }
    // Other keys drop the accent and do their work.
    for other in [KEY_LEFT, KEY_ENTER, KEY_TAB] {
        k.handle(KEY_EQUAL, 1);
        assert_eq!(k.handle(other, 1).unwrap().code, other);
        assert_eq!(k.pending_accent(), None);
    }
    let mut t = Typist::new(Layout::De);
    t.key(KEY_EQUAL);
    assert_eq!(t.with(&[KEY_LEFTCTRL], KEY_E), "");
    assert_eq!(t.key(KEY_E), "e");
    // A held dead key waits, it does not type by itself.
    let mut k = Keyboard::new(Layout::De);
    assert_eq!(k.handle(KEY_EQUAL, 1).unwrap().text, "");
    assert_eq!(k.handle(KEY_EQUAL, 2).unwrap().text, "");
    assert_eq!(k.pending_accent(), Some('´'));
    k.set_layout(Layout::Us);
    assert_eq!(k.pending_accent(), None);
}

#[test]
fn modifiers_and_commands() {
    let mut k = Keyboard::new(Layout::Us);
    k.handle(KEY_LEFTCTRL, 1);
    let c = k.handle(KEY_C, 1).unwrap();
    assert!(c.modifiers.ctrl && c.modifiers.command());
    assert_eq!((c.text.as_str(), c.symbol), ("", Some('c')));
    k.handle(KEY_LEFTCTRL, 0);

    // Two Shift keys: letting go of one keeps the other.
    k.handle(KEY_LEFTSHIFT, 1);
    k.handle(KEY_RIGHTSHIFT, 1);
    k.handle(KEY_LEFTSHIFT, 0);
    assert!(k.modifiers().shift);
    k.handle(KEY_RIGHTSHIFT, 0);
    assert!(!k.modifiers().shift);

    // On the US layout the right Alt is Alt, elsewhere it is AltGr.
    k.handle(KEY_RIGHTALT, 1);
    assert!(k.modifiers().alt && !k.modifiers().altgr);
    k.set_layout(Layout::De);
    assert!(!k.modifiers().alt && k.modifiers().altgr);
    k.handle(KEY_RIGHTALT, 0);
    k.handle(KEY_LEFTMETA, 1);
    assert_eq!(k.handle(KEY_A, 1).unwrap().text, "");
    k.reset();
    assert_eq!(k.modifiers(), Modifiers::NONE);
    assert_eq!(k.handle(KEY_A, 1).unwrap().text, "a");

    // Repeats type, releases do not.
    assert_eq!(k.handle(KEY_A, 2).unwrap().text, "a");
    assert_eq!(k.handle(KEY_A, 0).unwrap().text, "");
    // Keys without characters.
    for code in [KEY_ENTER, KEY_TAB, KEY_F5, KEY_UP, KEY_BACKSPACE] {
        let stroke = k.handle(code, 1).unwrap();
        assert_eq!((stroke.text.as_str(), stroke.symbol), ("", None), "{code}");
    }
    // Buttons and made up values are none of the keyboard's business.
    assert_eq!(k.handle(BTN_LEFT, 1), None);
    assert_eq!(k.handle(KEY_A, 3), None);
    assert_eq!(k.handle(KEY_A, -1), None);

    let stroke = k.handle(KEY_A, 1).unwrap();
    assert_eq!(
        stroke.into_event(4),
        Event::Key {
            window: 4,
            code: KEY_A,
            action: KeyAction::Pressed,
            modifiers: Modifiers::NONE,
            symbol: Some('a'),
            text: "a".into(),
        }
    );
}

#[test]
fn symbols_name_keys_for_shortcuts() {
    let symbol = |layout, code| Keyboard::new(layout).handle(code, 1).unwrap().symbol;
    assert_eq!(symbol(Layout::Fr, KEY_1), Some('1'));
    assert_eq!(symbol(Layout::Fr, KEY_0), Some('0'));
    assert_eq!(symbol(Layout::Ar, KEY_5), Some('5'));
    assert_eq!(symbol(Layout::De, KEY_Z), Some('y'));
    assert_eq!(symbol(Layout::De, KEY_LEFTBRACE), Some('ü'));
    assert_eq!(symbol(Layout::De, KEY_EQUAL), Some('´'));
    // Layouts for other scripts name keys as the US keyboard does.
    assert_eq!(symbol(Layout::Ur, KEY_C), Some('c'));
    assert_eq!(symbol(Layout::Ar, KEY_V), Some('v'));
    assert_eq!(symbol(Layout::Ur, KEY_COMMA), Some(','));
}

fn modifiers(ctrl: bool, shift: bool) -> Modifiers {
    Modifiers {
        ctrl,
        shift,
        ..Modifiers::NONE
    }
}

#[test]
fn shortcut_names() {
    let s = Shortcut::parse("Ctrl+Shift+T").unwrap();
    assert_eq!(s.key, ShortcutKey::Char('t'));
    assert!(s.ctrl && s.shift && !s.alt && !s.meta);
    assert_eq!(s.to_string(), "Ctrl+Shift+T");
    assert_eq!("control + SHIFT + t".parse(), Ok(s));

    for (written, canonical) in [
        ("alt+f4", "Alt+F4"),
        ("Win+left", "Super+Left"),
        ("shift+ctrl+alt+meta+a", "Super+Ctrl+Alt+Shift+A"),
        ("Ctrl++", "Ctrl++"),
        ("+", "+"),
        ("Ctrl+plus", "Ctrl++"),
        ("Ctrl+-", "Ctrl+-"),
        ("Ctrl+Minus", "Ctrl+-"),
        ("esc", "Escape"),
        ("Ctrl+pgdn", "Ctrl+PageDown"),
        ("Return", "Enter"),
        ("Ctrl+ü", "Ctrl+Ü"),
        ("Ctrl+ß", "Ctrl+ß"),
        ("Ctrl+ı", "Ctrl+ı"),
        ("Print", "PrintScreen"),
    ] {
        let s = Shortcut::parse(written).unwrap();
        assert_eq!(s.to_string(), canonical, "{written}");
        assert_eq!(Shortcut::parse(canonical), Ok(s), "{canonical}");
    }
    for bad in [
        "",
        " ",
        "Ctrl+",
        "+T",
        "Ctrl+Ctrl+A",
        "Hyper+A",
        "Ctrl+Shift",
        "Ctrl+ab",
        "Ctrl++A",
        "F13",
        "++",
    ] {
        assert_eq!(Shortcut::parse(bad), Err(Errno::EINVAL), "{bad:?}");
    }
}

#[test]
fn shortcuts_match_key_events() {
    let copy = Shortcut::parse("Ctrl+C").unwrap();
    assert!(copy.matches(KEY_C, Some('c'), modifiers(true, false)));
    // Locks do not matter.
    let locked = Modifiers {
        caps_lock: true,
        num_lock: true,
        ..modifiers(true, false)
    };
    assert!(copy.matches(KEY_C, Some('c'), locked));
    assert!(!copy.matches(KEY_C, Some('c'), modifiers(true, true)));
    assert!(!copy.matches(KEY_C, Some('c'), modifiers(false, false)));
    assert!(!copy.matches(KEY_V, Some('v'), modifiers(true, false)));
    let altgr = Modifiers {
        altgr: true,
        ..modifiers(true, false)
    };
    assert!(!copy.matches(KEY_C, Some('c'), altgr));

    let zoom = Shortcut::parse("Ctrl++").unwrap();
    for (code, symbol, shift) in [
        (KEY_EQUAL, '=', false),
        (KEY_EQUAL, '=', true),
        (KEY_KPPLUS, '+', false),
        (KEY_RIGHTBRACE, '+', false),
    ] {
        assert!(zoom.matches(code, Some(symbol), modifiers(true, shift)));
    }

    let enter = Shortcut::parse("Ctrl+Enter").unwrap();
    assert!(enter.matches(KEY_ENTER, None, modifiers(true, false)));
    assert!(enter.matches(KEY_KPENTER, None, modifiers(true, false)));
    let home = Shortcut::parse("Home").unwrap();
    assert!(home.matches(KEY_KP7, None, Modifiers::NONE));
}

#[test]
fn every_recorded_shortcut_can_be_saved_and_used() {
    let mut recorded = 0;
    for layout in Layout::ALL {
        for code in 0..0x100 {
            for bits in 0..16 {
                let mut k = Keyboard::new(layout);
                k.set_locks(false, bits & 8 != 0);
                if bits & 1 != 0 {
                    k.handle(KEY_LEFTCTRL, 1);
                }
                if bits & 2 != 0 {
                    k.handle(KEY_LEFTSHIFT, 1);
                }
                if bits & 4 != 0 {
                    k.handle(KEY_LEFTALT, 1);
                }
                let Some(stroke) = k.handle(code, 1) else {
                    continue;
                };
                let found = Shortcut::from_event(code, stroke.symbol, stroke.modifiers);
                let Some(s) = found else {
                    continue;
                };
                let name = s.to_string();
                assert_eq!(Shortcut::parse(&name), Ok(s), "{layout:?} {code} {name}");
                assert!(
                    s.matches(code, stroke.symbol, stroke.modifiers),
                    "{layout:?} {code} {name}"
                );
                recorded += 1;
            }
        }
    }
    assert!(recorded > 5000, "{recorded}");
    assert_eq!(
        Shortcut::from_event(KEY_LEFTSHIFT, None, modifiers(false, true)),
        None
    );
}
