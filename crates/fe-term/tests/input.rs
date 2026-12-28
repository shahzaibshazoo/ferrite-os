//! Keys, mouse, paste and focus, checked against what xterm sends.

mod common;

use common::*;
use fe_term::{Key, Mods, MouseButton, MouseEvent, MouseKind, Terminal};

fn key(t: &Terminal, k: Key, m: Mods, text: &str) -> String {
    String::from_utf8(t.encode_key(k, m, text)).unwrap()
}

const CTRL_SHIFT: Mods = Mods {
    shift: true,
    ctrl: true,
    ..Mods::NONE
};

#[test]
fn cursor_keys() {
    let mut t = Terminal::new(24, 80);
    for (k, c) in [
        (Key::Up, 'A'),
        (Key::Down, 'B'),
        (Key::Right, 'C'),
        (Key::Left, 'D'),
        (Key::Home, 'H'),
        (Key::End, 'F'),
    ] {
        t.feed(b"\x1b[?1l");
        assert_eq!(key(&t, k, Mods::NONE, ""), format!("\x1b[{c}"));
        t.feed(b"\x1b[?1h");
        assert_eq!(key(&t, k, Mods::NONE, ""), format!("\x1bO{c}"));
        // With modifiers the mode does not matter.
        assert_eq!(key(&t, k, Mods::CTRL, ""), format!("\x1b[1;5{c}"));
        assert_eq!(key(&t, k, Mods::SHIFT, ""), format!("\x1b[1;2{c}"));
        assert_eq!(key(&t, k, Mods::ALT, ""), format!("\x1b[1;3{c}"));
        assert_eq!(key(&t, k, CTRL_SHIFT, ""), format!("\x1b[1;6{c}"));
    }
}

#[test]
fn editing_and_function_keys() {
    let t = Terminal::new(24, 80);
    let plain = |k| key(&t, k, Mods::NONE, "");
    assert_eq!(plain(Key::Insert), "\x1b[2~");
    assert_eq!(plain(Key::Delete), "\x1b[3~");
    assert_eq!(plain(Key::PageUp), "\x1b[5~");
    assert_eq!(plain(Key::PageDown), "\x1b[6~");
    assert_eq!(key(&t, Key::Delete, Mods::CTRL, ""), "\x1b[3;5~");
    let expected = [
        "\x1bOP", "\x1bOQ", "\x1bOR", "\x1bOS", "\x1b[15~", "\x1b[17~", "\x1b[18~", "\x1b[19~",
        "\x1b[20~", "\x1b[21~", "\x1b[23~", "\x1b[24~", "\x1b[25~", "\x1b[26~", "\x1b[28~",
        "\x1b[29~", "\x1b[31~", "\x1b[32~", "\x1b[33~", "\x1b[34~",
    ];
    for (n, want) in (1..).zip(expected) {
        assert_eq!(plain(Key::F(n)), want, "F{n}");
    }
    assert_eq!(plain(Key::F(0)), "");
    assert_eq!(plain(Key::F(21)), "");
    assert_eq!(key(&t, Key::F(1), Mods::SHIFT, ""), "\x1b[1;2P");
    assert_eq!(key(&t, Key::F(5), Mods::CTRL, ""), "\x1b[15;5~");
}

#[test]
fn simple_keys() {
    let mut t = Terminal::new(24, 80);
    let cases: [(Key, Mods, &str, &str); 12] = [
        (Key::Enter, Mods::NONE, "\r", "\r"),
        (Key::Enter, Mods::ALT, "\r", "\x1b\r"),
        (Key::Tab, Mods::NONE, "\t", "\t"),
        (Key::Tab, Mods::SHIFT, "", "\x1b[Z"),
        (Key::Backspace, Mods::NONE, "", "\x7f"),
        (Key::Backspace, Mods::CTRL, "", "\x08"),
        (Key::Backspace, Mods::ALT, "", "\x1b\x7f"),
        (Key::Escape, Mods::NONE, "", "\x1b"),
        (Key::Escape, Mods::ALT, "", "\x1b\x1b"),
        (Key::Char(' '), Mods::NONE, " ", " "),
        (Key::Char(' '), Mods::CTRL, " ", "\0"),
        (Key::Char(' '), Mods::ALT, " ", "\x1b "),
    ];
    for (k, m, text, want) in cases {
        assert_eq!(key(&t, k, m, text), want, "{k:?} {m:?}");
    }
    t.feed(b"\x1b[20h");
    assert_eq!(key(&t, Key::Enter, Mods::NONE, ""), "\r\n");
}

#[test]
fn typing_with_modifiers() {
    let t = Terminal::new(24, 80);
    let k = |c: char, m: Mods, text: &str| -> String { key(&t, Key::Char(c), m, text) };
    assert_eq!(k('a', Mods::NONE, "a"), "a");
    assert_eq!(k('a', Mods::SHIFT, "A"), "A");
    assert_eq!(k('2', Mods::SHIFT, "@"), "@");
    assert_eq!(k('e', Mods::NONE, "é"), "é");
    assert_eq!(k('a', Mods::CTRL, "a"), "\x01");
    assert_eq!(k('a', Mods::CTRL, ""), "\x01");
    assert_eq!(k('c', CTRL_SHIFT, "C"), "\x03");
    assert_eq!(k('z', Mods::CTRL, "\x1a"), "\x1a");
    for (c, byte) in [
        ('[', 0x1b),
        ('\\', 0x1c),
        (']', 0x1d),
        ('6', 0x1e),
        ('-', b'-'),
        ('/', 0x1f),
        ('8', 0x7f),
        ('2', 0),
    ] {
        let text = c.to_string();
        let got = key(&t, Key::Char(c), Mods::CTRL, &text);
        assert_eq!(got.as_bytes(), [byte], "{c}");
    }
    // Control with a layout that types no Latin letter uses the key itself.
    assert_eq!(k('c', Mods::CTRL, "с"), "\x03");
    assert_eq!(k('x', Mods::ALT, "x"), "\x1bx");
    assert_eq!(k('x', Mods::ALT, ""), "\x1bx");
    let ctrl_alt = Mods {
        ctrl: true,
        alt: true,
        ..Mods::NONE
    };
    assert_eq!(k('c', ctrl_alt, ""), "\x1b\x03");
    assert_eq!(k('a', Mods::NONE, ""), "", "nothing typed, nothing sent");
}

#[test]
fn keypad() {
    let mut t = Terminal::new(24, 80);
    assert_eq!(key(&t, Key::Keypad('7'), Mods::NONE, ""), "7");
    assert_eq!(key(&t, Key::KeypadEnter, Mods::NONE, ""), "\r");
    t.feed(b"\x1b=");
    for (c, a) in "0123456789.+-*/=".chars().zip("pqrstuvwxynkmjoX".chars()) {
        assert_eq!(key(&t, Key::Keypad(c), Mods::NONE, ""), format!("\x1bO{a}"));
    }
    assert_eq!(key(&t, Key::KeypadEnter, Mods::NONE, ""), "\x1bOM");
    // With NumLock on the window passes a character, which stays a character.
    assert_eq!(key(&t, Key::Char('7'), Mods::NONE, "7"), "7");
    t.feed(b"\x1b>");
    assert_eq!(key(&t, Key::Keypad('+'), Mods::NONE, "+"), "+");
}

#[test]
fn key_names() {
    for (name, k) in [
        ("a", Key::Char('a')),
        ("é", Key::Char('é')),
        ("F", Key::Char('F')),
        ("Space", Key::Char(' ')),
        ("Return", Key::Enter),
        ("ESC", Key::Escape),
        ("Up", Key::Up),
        ("ArrowLeft", Key::Left),
        ("pagedown", Key::PageDown),
        ("F12", Key::F(12)),
        ("f20", Key::F(20)),
        ("KP_7", Key::Keypad('7')),
        ("KPEnter", Key::KeypadEnter),
        ("Keypad_Add", Key::Keypad('+')),
    ] {
        assert_eq!(Key::from_name(name), Some(k), "{name}");
    }
    for name in ["", "F0", "F21", "Fn", "KP_x", "KP_77", "Shift"] {
        assert_eq!(Key::from_name(name), None, "{name}");
    }
    use fe_abi::input as ev;
    assert_eq!(Key::from_evdev(ev::KEY_F1), Some(Key::F(1)));
    assert_eq!(Key::from_evdev(ev::KEY_F10), Some(Key::F(10)));
    assert_eq!(Key::from_evdev(ev::KEY_F12), Some(Key::F(12)));
    assert_eq!(Key::from_evdev(ev::KEY_UP), Some(Key::Up));
    assert_eq!(Key::from_evdev(ev::KEY_A), None);
    assert_eq!(Key::from_evdev(ev::KEY_KP7), None);
}

fn mouse(t: &mut Terminal, kind: MouseKind, row: usize, col: usize, mods: Mods) -> Vec<u8> {
    t.encode_mouse(MouseEvent {
        kind,
        row,
        col,
        mods,
    })
}

#[test]
fn mouse_off() {
    let mut t = Terminal::new(24, 80);
    let press = MouseKind::Press(MouseButton::Left);
    assert!(mouse(&mut t, press, 0, 0, Mods::NONE).is_empty());
    let wheel = MouseKind::Press(MouseButton::WheelUp);
    assert!(mouse(&mut t, wheel, 0, 0, Mods::NONE).is_empty());
    // In a pager the wheel moves.
    feed(&mut t, "\x1b[?1049h");
    assert_eq!(mouse(&mut t, wheel, 0, 0, Mods::NONE), b"\x1b[A");
    assert!(mouse(&mut t, wheel, 0, 0, Mods::SHIFT).is_empty());
    feed(&mut t, "\x1b[?1h");
    let down = MouseKind::Press(MouseButton::WheelDown);
    assert_eq!(mouse(&mut t, down, 0, 0, Mods::NONE), b"\x1bOB");
    feed(&mut t, "\x1b[?1007l");
    assert!(mouse(&mut t, down, 0, 0, Mods::NONE).is_empty());
}

#[test]
fn mouse_press_release_sgr() {
    let mut t = term(24, 80, "\x1b[?1000h\x1b[?1006h");
    let mut send = |kind, mods| String::from_utf8(mouse(&mut t, kind, 4, 9, mods)).unwrap();
    use MouseButton::*;
    use MouseKind::*;
    assert_eq!(send(Press(Left), Mods::NONE), "\x1b[<0;10;5M");
    assert_eq!(send(Release(Left), Mods::NONE), "\x1b[<0;10;5m");
    assert_eq!(send(Press(Middle), Mods::NONE), "\x1b[<1;10;5M");
    assert_eq!(send(Press(Right), Mods::SHIFT), "\x1b[<6;10;5M");
    assert_eq!(send(Press(Left), Mods::ALT), "\x1b[<8;10;5M");
    assert_eq!(send(Press(Left), Mods::CTRL), "\x1b[<16;10;5M");
    assert_eq!(send(Press(WheelUp), Mods::NONE), "\x1b[<64;10;5M");
    assert_eq!(send(Press(WheelDown), Mods::NONE), "\x1b[<65;10;5M");
    assert_eq!(send(Press(WheelLeft), Mods::NONE), "\x1b[<66;10;5M");
    assert_eq!(send(Press(Back), Mods::NONE), "\x1b[<128;10;5M");
    assert_eq!(send(Release(WheelUp), Mods::NONE), "");
    assert_eq!(send(Motion(Some(Left)), Mods::NONE), "");
}

#[test]
fn mouse_old_encoding_and_limits() {
    let mut t = term(24, 300, "\x1b[?1000h");
    let press = MouseKind::Press(MouseButton::Right);
    let release = MouseKind::Release(MouseButton::Right);
    assert_eq!(
        mouse(&mut t, press, 0, 0, Mods::NONE),
        b"\x1b[M\x22\x21\x21"
    );
    assert_eq!(
        mouse(&mut t, release, 1, 2, Mods::NONE),
        b"\x1b[M\x23\x23\x22"
    );
    assert_eq!(
        mouse(&mut t, press, 0, 222, Mods::NONE),
        [27, 91, 77, 34, 255, 33]
    );
    assert!(mouse(&mut t, press, 0, 223, Mods::NONE).is_empty());
    // Mode 9 reports presses only, without modifiers.
    feed(&mut t, "\x1b[?9h");
    assert_eq!(
        mouse(&mut t, press, 0, 0, Mods::CTRL),
        b"\x1b[M\x22\x21\x21"
    );
    assert!(mouse(&mut t, release, 0, 0, Mods::NONE).is_empty());
}

#[test]
fn mouse_motion() {
    let mut t = term(24, 80, "\x1b[?1002h\x1b[?1006h");
    let held = MouseKind::Motion(Some(MouseButton::Left));
    let free = MouseKind::Motion(None);
    assert_eq!(mouse(&mut t, held, 0, 0, Mods::NONE), b"\x1b[<32;1;1M");
    assert!(
        mouse(&mut t, held, 0, 0, Mods::NONE).is_empty(),
        "same cell"
    );
    assert_eq!(mouse(&mut t, held, 0, 1, Mods::NONE), b"\x1b[<32;2;1M");
    assert!(mouse(&mut t, free, 0, 2, Mods::NONE).is_empty());
    feed(&mut t, "\x1b[?1003h");
    assert_eq!(mouse(&mut t, free, 0, 2, Mods::NONE), b"\x1b[<35;3;1M");
    // Outside the screen means the edge.
    assert_eq!(
        mouse(&mut t, free, 999, 999, Mods::NONE),
        b"\x1b[<35;80;24M"
    );
}

#[test]
fn paste() {
    let mut t = Terminal::new(24, 80);
    assert_eq!(t.encode_paste("a\r\nb\nc\rd\te"), b"a\rb\rc\rd\te");
    assert_eq!(
        t.encode_paste("x\x1b[31my\x00\x03\x7f\u{9b}z é"),
        "x[31myz é".as_bytes()
    );
    assert!(t.paste_runs_commands("ls\n"));
    assert!(!t.paste_runs_commands("ls"));
    feed(&mut t, "\x1b[?2004h");
    assert_eq!(t.encode_paste("ls\n"), b"\x1b[200~ls\r\x1b[201~");
    // The end marker cannot be smuggled in.
    assert_eq!(
        t.encode_paste("a\x1b[201~rm -rf /\n"),
        b"\x1b[200~a[201~rm -rf /\r\x1b[201~"
    );
    assert!(!t.paste_runs_commands("ls\n"));
}

#[test]
fn focus() {
    let mut t = Terminal::new(24, 80);
    assert!(t.encode_focus(true).is_empty());
    feed(&mut t, "\x1b[?1004h");
    assert_eq!(t.encode_focus(true), b"\x1b[I");
    assert_eq!(t.encode_focus(false), b"\x1b[O");
}
