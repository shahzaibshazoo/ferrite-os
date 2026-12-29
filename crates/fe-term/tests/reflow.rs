//! Changing the size.

mod common;

use common::*;
use fe_term::{Color, Point, SelectMode, Terminal};

fn text_of(t: &Terminal) -> String {
    // Logical lines, trailing blank ones removed.
    let mut s = String::new();
    for n in t.line_numbers() {
        let row = t.line(n).unwrap();
        if row.wrapped() {
            for (col, c) in row.cells().iter().enumerate() {
                if !c.is_spacer() && !c.is_leading_spacer() {
                    s.push(c.ch);
                    s.extend(row.marks(col));
                }
            }
        } else {
            s.push_str(&row.text());
            s.push('\n');
        }
    }
    s.trim_end_matches('\n').into()
}

#[test]
fn narrower_and_back() {
    let mut t = term(5, 10, "abcdefghij12345\r\nxy");
    assert_screen(&t, &["abcdefghij", "12345", "xy"]);
    t.resize(5, 4);
    assert_screen(&t, &["ij12", "345", "xy"]);
    assert_eq!(t.dump_all(), "abcd\nefgh\nij12\n345\nxy\n\n");
    assert_eq!(pos(&t), (3, 3));
    t.resize(5, 20);
    assert_screen(&t, &["abcdefghij12345", "xy"]);
    assert_eq!(t.history_len(), 0);
    assert_eq!(pos(&t), (2, 3));
    feed(&mut t, "z");
    assert_screen(&t, &["abcdefghij12345", "xyz"]);
}

#[test]
fn lines_with_breaks_are_not_joined() {
    let mut t = term(5, 5, "abcde\r\nfg");
    t.resize(5, 20);
    assert_screen(&t, &["abcde", "fg"]);
}

#[test]
fn scrollback_is_rewrapped() {
    let mut t = term(2, 8, "0123456789ABCDEF\r\nshort\r\nqwertyuiop\r\nz");
    let before = text_of(&t);
    for cols in [3, 1, 2, 5, 7, 16, 40, 8] {
        t.resize(2, cols);
        assert_eq!(text_of(&t), before, "at {cols} columns");
        assert_eq!(
            t.line(t.line_numbers().end - 1).unwrap().cells().len(),
            cols
        );
    }
}

#[test]
fn wide_characters_and_marks_survive() {
    let input = "a漢字かe\u{301}b漢\u{302}\r\nend";
    let mut t = term(4, 20, input);
    let before = text_of(&t);
    for cols in [2, 3, 4, 5, 7, 2, 20] {
        t.resize(4, cols);
        assert_eq!(text_of(&t), before, "at {cols} columns");
    }
    assert_screen(&t, &["a漢字かe\u{301}b漢\u{302}", "end"]);
}

#[test]
fn styles_survive() {
    let mut t = term(3, 10, "\x1b[31mred red red red\x1b[0m");
    t.resize(3, 4);
    t.resize(3, 30);
    let row = t.view_row(0);
    assert!(
        row.cells()[..15]
            .iter()
            .all(|c| c.style.fg == Color::Indexed(1))
    );
    assert_eq!(row.cells()[15].style.fg, Color::Default);
}

#[test]
fn cursor_stays_on_its_character() {
    let mut t = term(6, 20, "one\r\nthe quick brown fox\r\ntail\x1b[2;11H");
    // The cursor is on the b of brown.
    for (rows, cols) in [(6, 7), (6, 3), (3, 5), (10, 40), (6, 11), (6, 10), (6, 20)] {
        t.resize(rows, cols);
        let (r, c) = t.cursor_position();
        assert_eq!(t.view_row(r).cells()[c].ch, 'b', "at {rows}x{cols}");
    }
}

#[test]
fn pending_wrap_survives() {
    let mut t = term(4, 5, "abcde");
    t.resize(4, 10);
    assert_eq!(pos(&t), (1, 6));
    feed(&mut t, "f");
    assert_screen(&t, &["abcdef"]);
    t.resize(4, 6);
    assert_eq!(pos(&t), (1, 6));
    feed(&mut t, "g");
    assert_screen(&t, &["abcdef", "g"]);
    // Text that now fills the line exactly.
    let mut t = term(4, 10, "abcde");
    t.resize(4, 5);
    feed(&mut t, "f");
    assert_screen(&t, &["abcde", "f"]);
}

#[test]
fn height_moves_lines_to_and_from_the_scrollback() {
    let mut t = term(4, 10, "1\r\n2\r\n3\r\n4\r\n5\r\n6");
    assert_eq!(t.history_len(), 2);
    t.resize(2, 10);
    assert_screen(&t, &["5", "6"]);
    assert_eq!(t.history_len(), 4);
    t.resize(5, 10);
    assert_screen(&t, &["2", "3", "4", "5", "6"]);
    assert_eq!(pos(&t), (5, 2));
    t.resize(9, 10);
    assert_screen(&t, &["1", "2", "3", "4", "5", "6"]);
    assert_eq!(pos(&t), (6, 2));
}

#[test]
fn blank_lines_below_the_cursor_go_first() {
    let mut t = term(6, 10, "a\r\nb");
    t.resize(3, 10);
    assert_screen(&t, &["a", "b"]);
    assert_eq!(t.history_len(), 0);
    // After clearing the screen the old lines come back above the cursor, in
    // the new space only.
    let mut t = term(3, 10, "1\r\n2\r\n3\r\n4\r\n5\x1b[H\x1b[2J");
    assert_eq!(t.history_len(), 2);
    t.resize(4, 10);
    assert_screen(&t, &["2"]);
    assert_eq!(pos(&t), (2, 1));
    t.resize(4, 12);
    assert_screen(&t, &["2"]);
    assert_eq!(pos(&t), (2, 1));
}

#[test]
fn cursor_above_the_content_stays_visible() {
    let mut t = term(5, 10, &letters(5));
    feed(&mut t, "\x1b[1;1H");
    t.resize(2, 10);
    assert_screen(&t, &["a", "b"]);
    assert_eq!(pos(&t), (1, 1));
    assert_eq!(t.history_len(), 0);
}

#[test]
fn alternate_screen_is_cut_and_the_main_one_rewrapped() {
    let mut t = term(
        4,
        12,
        "hello world!again\r\n$ \x1b[?1049h\x1b[2J\x1b[Halternate text\r\nmore",
    );
    t.resize(3, 6);
    assert!(t.alternate_screen());
    assert_screen(&t, &["altern", "xt", "more"]);
    feed(&mut t, "\x1b[?1049l");
    assert_screen(&t, &["world!", "again", "$"]);
    assert_eq!(pos(&t), (3, 3));
    assert_eq!(t.dump_all(), "hello\nworld!\nagain\n$");
    t.resize(4, 20);
    assert_screen(&t, &["hello world!again", "$"]);
}

#[test]
fn selection_and_view_stay_on_their_text() {
    let mut t = term(3, 20, "alpha beta gamma\r\n1\r\n2\r\n3\r\n4");
    t.scroll_view(2);
    t.select_start(0, 6, SelectMode::Word);
    assert_eq!(t.selection_text().unwrap(), "beta");
    for cols in [4, 7, 30] {
        t.resize(3, cols);
        assert_eq!(t.selection_text().unwrap(), "beta", "at {cols}");
        let top = t.view_row(0).text();
        assert!("alpha beta gamma".starts_with(&top[..3]), "{top}");
    }
    let (start, end) = t.selection_range().unwrap();
    assert_eq!(
        (start, end),
        (
            Point {
                line: t.line_number(0),
                col: 6
            },
            Point {
                line: t.line_number(0),
                col: 9
            },
        )
    );
}

#[test]
fn saved_cursor_and_margins() {
    let mut t = term(10, 20, "\x1b[9;19H\x1b7\x1b[2;5r");
    t.resize(4, 6);
    feed(&mut t, "\x1b8");
    let (r, c) = t.cursor_position();
    assert!(r < 4 && c < 6);
    // The margins cover the new screen.
    feed(&mut t, "\x1b[4;1H\n\n");
    assert!(t.history_len() > 0);
}

#[test]
fn limits_apply_after_rewrapping() {
    let mut t = Terminal::with_config(fe_term::Config {
        rows: 3,
        cols: 40,
        scrollback_lines: 5,
        ..Default::default()
    });
    for i in 0..10 {
        feed(&mut t, &format!("{i} aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\r\n"));
    }
    t.select_start(0, 0, SelectMode::Line);
    t.scroll_view(5);
    t.resize(3, 3);
    assert_eq!(t.history_len(), 5);
    assert!(t.view_offset() <= 5);
    for r in 0..3 {
        assert_eq!(t.view_row(r).cells().len(), 3);
    }
    let _ = t.selection_text();
}

#[test]
fn extreme_sizes_are_limited() {
    let mut t = term(5, 5, "abc");
    t.resize(0, 0);
    assert_eq!((t.rows(), t.cols()), (1, 1));
    t.resize(100_000, 100_000);
    assert_eq!((t.rows(), t.cols()), (fe_term::MAX_ROWS, fe_term::MAX_COLS));
    t.resize(5, 5);
    assert_eq!(text_of(&t), "abc");
}

#[test]
fn many_random_resizes_keep_the_text() {
    let mut rng = Rng(0x5eed);
    let words = [
        "a",
        "bb",
        " ",
        "漢字",
        "e\u{301}",
        "longwordwithoutspaces",
        "\r\n",
    ];
    for _ in 0..60 {
        let mut t = Terminal::new(1 + rng.below(8), 2 + rng.below(30));
        for _ in 0..rng.below(60) {
            let word = *rng.pick(&words);
            feed(&mut t, word);
        }
        let before = text_of(&t);
        let before = before.trim_end();
        for _ in 0..12 {
            t.resize(1 + rng.below(10), 2 + rng.below(40));
            let now = text_of(&t);
            // Trailing blanks may be trimmed where a line stops being wrapped.
            assert_eq!(
                now.replace(' ', ""),
                before.replace(' ', ""),
                "after resizing to {}x{}",
                t.rows(),
                t.cols()
            );
        }
    }
}

#[test]
fn resize_to_one_column_remaps_combining_marks_and_cursor_past_wide() {
    let mut t = Terminal::new(4, 6);
    feed(&mut t, "漢e\u{301}x");
    // Cursor is at col 4 (after 'x').
    t.resize(8, 1);
    // Row 0: replacement for '漢', Row 1: 'e' with combining acute, Row 2: 'x'.
    assert_eq!(t.view_row(0).text(), "\u{fffd}");
    assert_eq!(t.view_row(1).text(), "e\u{301}");
    assert_eq!(t.view_row(2).text(), "x");
}
