//! Hostile input: nothing may panic, the screen must stay consistent, and the
//! result must not depend on how the input was split.

mod common;

use common::*;
use fe_term::{Config, Key, Mods, MouseButton, MouseEvent, MouseKind, SelectMode, Terminal};

/// Fragments that together reach every part of the terminal.
const PIECES: &[&str] = &[
    "a",
    "hello ",
    "漢字",
    "e\u{301}",
    "\u{200d}",
    "👩",
    "\t",
    "\r",
    "\n",
    "\r\n",
    "\x08",
    "\x0b",
    "\x0e",
    "\x0f",
    "\x07",
    "\x1b7",
    "\x1b8",
    "\x1bD",
    "\x1bE",
    "\x1bM",
    "\x1bH",
    "\x1bc",
    "\x1b(0",
    "\x1b(B",
    "\x1b#8",
    "\x1b=",
    "\x1b>",
    "\x1bN",
    "\x1b[",
    "\x1b]",
    "\x1bP",
    "\x1b\\",
    "\x1b",
    "\x18",
    "\u{9b}",
    "\u{9d}",
    "\u{90}",
    "\u{9c}",
    "?",
    ">",
    "!",
    " ",
    "$",
    "\"",
    "'",
    ";",
    ":",
    "0",
    "1",
    "2",
    "3",
    "5",
    "9",
    "99999",
    "@",
    "A",
    "B",
    "C",
    "D",
    "E",
    "F",
    "G",
    "H",
    "I",
    "J",
    "K",
    "L",
    "M",
    "P",
    "S",
    "T",
    "X",
    "Z",
    "`",
    "a",
    "b",
    "c",
    "d",
    "e",
    "f",
    "g",
    "h",
    "l",
    "m",
    "n",
    "p",
    "q",
    "r",
    "s",
    "t",
    "u",
    "}",
    "~",
    "8;;http://x/\x07",
    "0;title\x07",
    "4;1;?\x07",
    "52;c;aGk=\x07",
    "7;file:///a\x07",
    "10;#fff\x07",
    "104\x07",
];

const MODES: &[u16] = &[
    1, 5, 6, 7, 9, 25, 45, 47, 66, 1000, 1002, 1003, 1004, 1006, 1007, 1047, 1048, 1049, 2004, 2026,
];

/// Random input made of text and mostly well formed sequences.
fn stream(rng: &mut Rng, len: usize) -> Vec<u8> {
    let mut out = Vec::new();
    while out.len() < len {
        match rng.below(10) {
            0..=3 => out.extend_from_slice(rng.pick(PIECES).as_bytes()),
            4..=6 => {
                let fin = *rng.pick(b"@ABCDEFGHIJKLMPSTXZ`abdefghlmnrsu");
                let mut s = String::from("\x1b[");
                for i in 0..rng.below(3) {
                    if i > 0 {
                        s.push(';');
                    }
                    let n = if rng.below(20) == 0 {
                        70000
                    } else {
                        rng.below(30)
                    };
                    s.push_str(&n.to_string());
                }
                s.push(char::from(fin));
                out.extend_from_slice(s.as_bytes());
            }
            7 => {
                let mode = rng.pick(MODES);
                let set = rng.pick(&['h', 'l']);
                out.extend_from_slice(format!("\x1b[?{mode}{set}").as_bytes());
            }
            8 => {
                for _ in 0..rng.below(40) {
                    out.push(b' ' + rng.below(95) as u8);
                }
            }
            _ => {
                for _ in 0..1 + rng.below(6) {
                    out.push(rng.next() as u8);
                }
            }
        }
    }
    out
}

fn check(t: &Terminal) {
    let (row, col) = t.cursor_position();
    assert!(row < t.rows() && col < t.cols(), "cursor at {row},{col}");
    assert!(t.view_offset() <= t.history_len());
    let lines = t.line_numbers();
    for number in lines.clone() {
        let row = t.line(number).expect("a numbered line exists");
        let cells = row.cells();
        assert_eq!(cells.len(), t.cols(), "line {number}");
        for (col, cell) in cells.iter().enumerate() {
            if cell.is_wide() {
                assert!(
                    cells.get(col + 1).is_some_and(|c| c.is_spacer()),
                    "half a wide character at {number},{col}: {:?}",
                    row.text()
                );
            }
            if cell.is_spacer() {
                assert!(
                    col > 0 && cells[col - 1].is_wide(),
                    "lone spacer at {number},{col}: {:?}",
                    row.text()
                );
            }
            assert!(!cell.ch.is_control());
        }
    }
    for r in 0..t.rows() {
        assert_eq!(t.view_row(r).cells().len(), t.cols());
    }
}

/// Use the parts of the interface a window uses.
fn poke(t: &mut Terminal, rng: &mut Rng) {
    match rng.below(9) {
        0 => t.resize(1 + rng.below(12), 1 + rng.below(30)),
        1 => t.scroll_view(rng.below(41) as isize - 20),
        2 => {
            let mode = *rng.pick(&[
                SelectMode::Char,
                SelectMode::Word,
                SelectMode::Line,
                SelectMode::Block,
            ]);
            t.select_start(rng.below(20), rng.below(40), mode);
            t.select_extend(rng.below(20), rng.below(40));
        }
        3 => {
            let needle = *rng.pick(&["a", "he", "漢", " ", "zz"]);
            for m in t.search(needle, rng.below(2) == 0, 20) {
                assert!(m.start <= m.end);
                t.scroll_to_line(m.start.line);
            }
        }
        4 => {
            let key = *rng.pick(&[
                Key::Char('a'),
                Key::Up,
                Key::F(3),
                Key::Keypad('1'),
                Key::Tab,
            ]);
            let mods = Mods {
                ctrl: rng.below(2) == 0,
                alt: rng.below(2) == 0,
                shift: rng.below(2) == 0,
                meta: false,
            };
            t.encode_key(key, mods, "a");
            t.encode_mouse(MouseEvent {
                kind: MouseKind::Press(MouseButton::WheelUp),
                row: rng.below(500),
                col: rng.below(500),
                mods,
            });
        }
        5 => {
            for range in t.take_damage() {
                assert!(range.start < range.end && range.end <= t.rows());
            }
            if let Some(c) = t.cursor() {
                assert!(c.row < t.rows() && c.col < t.cols());
            }
            t.take_events();
            t.take_replies();
        }
        6 => t.set_scrollback_limit(rng.below(30), rng.below(4000)),
        _ => {}
    }
    t.selection_text();
    for r in 0..t.rows() {
        t.selected_columns(r);
    }
}

#[test]
fn random_input_and_window_actions() {
    for seed in 1..=1500u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let mut t = Terminal::with_config(Config {
            rows: 1 + rng.below(10),
            cols: 1 + rng.below(24),
            scrollback_lines: rng.below(50),
            allow_clipboard_write: true,
            ..Config::default()
        });
        for _ in 0..30 {
            let len = rng.below(120);
            let input = stream(&mut rng, len);
            t.feed(&input);
            poke(&mut t, &mut rng);
        }
        check(&t);
    }
}

/// The same, with the invariants checked after every step, on fewer seeds.
#[test]
fn the_screen_stays_consistent_at_every_step() {
    for seed in 1..=150u64 {
        let mut rng = Rng(seed.wrapping_mul(0xD1B5_4A32_D192_ED03));
        let mut t = Terminal::new(1 + rng.below(6), 2 + rng.below(12));
        for step in 0..200 {
            let input = stream(&mut rng, 8);
            t.feed(&input);
            if step % 7 == 0 {
                poke(&mut t, &mut rng);
            }
            check(&t);
        }
    }
}

#[test]
fn pure_noise() {
    let mut rng = Rng(42);
    let mut t = Terminal::new(24, 80);
    for _ in 0..200 {
        let noise: Vec<u8> = (0..5000).map(|_| rng.next() as u8).collect();
        t.feed(&noise);
        check_cursor(&t);
    }
    check(&t);
    // It is still usable afterwards.
    t.feed(b"\x18\x1b\\\x1bcok");
    assert_eq!(t.view_row(0).text(), "ok");
}

fn check_cursor(t: &Terminal) {
    let (row, col) = t.cursor_position();
    assert!(row < t.rows() && col < t.cols());
}

#[test]
fn chunking_does_not_change_the_result() {
    for seed in 1..=300u64 {
        let mut rng = Rng(seed.wrapping_mul(0x2545_F491_4F6C_DD1D));
        let (rows, cols) = (1 + rng.below(10), 2 + rng.below(30));
        let input = stream(&mut rng, 1500);

        let mut whole = Terminal::new(rows, cols);
        whole.feed(&input);

        let mut single = Terminal::new(rows, cols);
        for b in &input {
            single.feed(std::slice::from_ref(b));
        }
        let mut chunked = Terminal::new(rows, cols);
        let mut rest = &input[..];
        while !rest.is_empty() {
            let n = (1 + rng.below(17)).min(rest.len());
            chunked.feed(&rest[..n]);
            rest = &rest[n..];
        }
        let want = state(&whole);
        assert_eq!(state(&single), want, "byte by byte, seed {seed}");
        assert_eq!(state(&chunked), want, "in pieces, seed {seed}");
        let replies = whole.take_replies();
        assert_eq!(single.take_replies(), replies);
        assert_eq!(chunked.take_replies(), replies);
    }
}

/// The fast path for plain text must behave like printing one at a time.
#[test]
fn printing_runs_equals_printing_single_characters() {
    for seed in 1..=400u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_97F4_A7C1));
        let (rows, cols) = (1 + rng.below(6), 1 + rng.below(12));
        let input = stream(&mut rng, 600);
        let mut fast = Terminal::new(rows, cols);
        fast.feed(&input);
        let mut slow = Terminal::new(rows, cols);
        for b in &input {
            slow.feed(&[*b]);
        }
        assert_eq!(state(&fast), state(&slow), "seed {seed}");
    }
}
