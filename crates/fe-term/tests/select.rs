//! Selection and search.

// Damage is a list of ranges, often of one.
#![allow(clippy::single_range_in_vec_init)]

mod common;

use common::*;
use fe_term::{Match, Point, SelectMode, Terminal};

fn select(t: &mut Terminal, from: (usize, usize), to: (usize, usize), mode: SelectMode) -> String {
    t.select_start(from.0, from.1, mode);
    t.select_extend(to.0, to.1);
    t.selection_text().unwrap()
}

#[test]
fn characters() {
    let mut t = term(4, 10, "hello\r\nbig world\r\n\r\nend");
    let mut sel = |a, b| select(&mut t, a, b, SelectMode::Char);
    assert_eq!(sel((0, 1), (0, 3)), "ell");
    assert_eq!(sel((0, 3), (0, 1)), "ell", "dragging backwards");
    assert_eq!(sel((0, 3), (1, 2)), "lo\nbig");
    assert_eq!(sel((0, 0), (3, 9)), "hello\nbig world\n\nend");
    // Spaces inside the text are kept, blank space after it is not.
    assert_eq!(sel((1, 0), (1, 3)), "big ");
    assert_eq!(sel((1, 4), (1, 9)), "world");
}

#[test]
fn wrapped_lines_are_joined() {
    let mut t = term(5, 5, "abc defgh ij\r\nk");
    let got = select(&mut t, (0, 0), (3, 4), SelectMode::Char);
    assert_eq!(got, "abc defgh ij\nk");
}

#[test]
fn words() {
    let mut t = term(5, 12, "see /usr/a-b.rs:12 (now) x");
    let mut word = |row, col| select(&mut t, (row, col), (row, col), SelectMode::Word);
    // The path wraps from the first line to the second.
    assert_eq!(word(0, 4), "/usr/a-b.rs:12");
    assert_eq!(word(1, 2), "/usr/a-b.rs:12");
    assert_eq!(word(0, 0), "see");
    assert_eq!(word(1, 7), "(");
    assert_eq!(word(1, 9), "now");
    assert_eq!(word(0, 3), " ");
    // Dragging takes whole words.
    assert_eq!(
        select(&mut t, (1, 9), (0, 1), SelectMode::Word),
        "see /usr/a-b.rs:12 (now"
    );
}

#[test]
fn lines_take_every_part_of_a_wrapped_line() {
    let mut t = term(5, 5, "abcdefgh\r\nxy");
    assert_eq!(select(&mut t, (1, 1), (1, 1), SelectMode::Line), "abcdefgh");
    assert_eq!(
        select(&mut t, (2, 0), (0, 0), SelectMode::Line),
        "abcdefgh\nxy"
    );
}

#[test]
fn blocks() {
    let mut t = term(5, 10, "abcdef\r\n12\r\nuvwxyz");
    assert_eq!(
        select(&mut t, (0, 1), (2, 3), SelectMode::Block),
        "bcd\n2\nvwx"
    );
    assert_eq!(
        select(&mut t, (2, 3), (0, 1), SelectMode::Block),
        "bcd\n2\nvwx"
    );
    assert_eq!(t.selected_columns(1), Some(1..4));
    assert_eq!(t.selected_columns(3), None);
}

#[test]
fn wide_characters_are_never_cut() {
    let mut t = term(2, 10, "a漢b\u{301}c");
    assert_eq!(select(&mut t, (0, 2), (0, 2), SelectMode::Char), "漢");
    assert_eq!(select(&mut t, (0, 1), (0, 1), SelectMode::Char), "漢");
    assert_eq!(t.selected_columns(0), Some(1..3));
    assert_eq!(
        select(&mut t, (0, 2), (0, 3), SelectMode::Char),
        "漢b\u{301}"
    );
    assert_eq!(select(&mut t, (0, 2), (0, 2), SelectMode::Block), "漢");
    // A wide character that moved to the next line leaves no space behind.
    let mut t = term(3, 4, "abc漢d");
    assert_eq!(select(&mut t, (0, 0), (1, 3), SelectMode::Char), "abc漢d");
    assert_eq!(select(&mut t, (0, 0), (0, 0), SelectMode::Word), "abc漢d");
}

#[test]
fn selection_follows_its_text_into_the_scrollback() {
    let mut t = term(3, 10, "one\r\ntwo\r\nsix");
    select(&mut t, (1, 0), (1, 2), SelectMode::Char);
    feed(&mut t, "\r\n\n\n\n\n");
    assert_eq!(t.selection_text().unwrap(), "two");
    assert_eq!(t.selected_columns(0), None);
    t.scroll_view(100);
    assert_eq!(t.selected_columns(1), Some(0..3));
    t.clear_selection();
    assert_eq!(t.selection_text(), None);
}

#[test]
fn selection_goes_when_its_text_does() {
    let mut t = Terminal::with_config(fe_term::Config {
        rows: 2,
        cols: 10,
        scrollback_lines: 2,
        ..Default::default()
    });
    feed(&mut t, "gone\r\nx");
    select(&mut t, (0, 0), (0, 3), SelectMode::Char);
    feed(&mut t, "\r\n\n\n\n\n");
    assert_eq!(t.selection_text(), None);
    assert_eq!(t.selection_range(), None);

    let mut t = term(2, 10, "text");
    select(&mut t, (0, 0), (0, 3), SelectMode::Char);
    feed(&mut t, "\x1b[?1049h");
    assert_eq!(t.selection_text(), None, "another screen");
}

#[test]
fn select_all() {
    let mut t = term(2, 10, "1\r\n2\r\n3");
    t.select_all();
    assert_eq!(t.selection_text().unwrap(), "1\n2\n3");
}

#[test]
fn selecting_marks_damage() {
    let mut t = term(2, 10, "x");
    t.take_damage();
    t.select_start(0, 0, SelectMode::Char);
    assert_eq!(t.take_damage(), [0..2]);
    t.clear_selection();
    assert_eq!(t.take_damage(), [0..2]);
    t.clear_selection();
    assert!(t.take_damage().is_empty());
}

fn found(t: &Terminal, m: &Match) -> String {
    let mut c = String::new();
    for line in m.start.line..=m.end.line {
        let row = t.line(line).unwrap();
        for (col, cell) in row.cells().iter().enumerate() {
            let p = Point { line, col };
            if p >= m.start && p <= m.end && !cell.is_spacer() {
                c.push(cell.ch);
            }
        }
    }
    c
}

#[test]
fn search_screen_and_scrollback() {
    let mut t = term(3, 8, "Needle 1\r\nhay needle hay\r\n\r\n\r\nneedle");
    let m = t.search("needle", true, 100);
    assert_eq!(m.len(), 2);
    assert!(m[0].start < m[1].start, "reading order");
    // The second match of the first pass crosses a wrapped line.
    assert!(m.iter().all(|m| found(&t, m) == "needle"));
    assert_eq!(t.search("needle", false, 100).len(), 3);
    assert_eq!(t.search("NEEDLE", false, 100).len(), 3);
    assert_eq!(t.search("y needle h", true, 100).len(), 1);
    // Line breaks are not crossed.
    assert!(t.search("1hay", true, 100).is_empty());
    assert!(t.search("", true, 100).is_empty());
    assert!(t.search("absent", true, 100).is_empty());
    // The newest ones are kept.
    let last = t.search("needle", false, 1);
    assert_eq!(last, t.search("needle", false, 100)[2..]);
    // Reveal the first one.
    let first = t.search("Needle", true, 1)[0];
    t.scroll_to_line(first.start.line);
    let shown: Vec<String> = (0..3).map(|r| t.view_row(r).text()).collect();
    assert!(shown.contains(&"Needle 1".to_string()), "{shown:?}");
    feed(&mut t, "");
}

#[test]
fn search_wide_and_combining() {
    let t = term(2, 20, "x漢字e\u{301}y 漢字");
    let m = t.search("漢字", true, 10);
    assert_eq!(m.len(), 2);
    assert_eq!((m[0].start.col, m[0].end.col), (1, 4));
    let m = t.search("e\u{301}y", true, 10);
    assert_eq!((m[0].start.col, m[0].end.col), (5, 6));
}

#[test]
fn search_alternate_screen_only() {
    let t = term(2, 10, "abc\r\n\n\n\x1b[?1049hxyz");
    assert!(t.search("abc", true, 10).is_empty());
    assert_eq!(t.search("xyz", true, 10).len(), 1);
}

#[test]
fn a_very_long_wrapped_line() {
    let mut t = Terminal::new(10, 20);
    t.feed("ab".repeat(150_000).as_bytes());
    feed(&mut t, "END");
    assert_eq!(t.search("bEND", true, 10).len(), 1);
    t.select_start(5, 3, SelectMode::Line);
    let text = t.selection_text().unwrap();
    assert!(text.ends_with("ababEND"));
    t.select_start(5, 3, SelectMode::Word);
    assert!(t.selection_text().unwrap().ends_with("END"));
}

#[test]
fn text_dump_is_stable() {
    let t = term(3, 5, "a\r\n\r\nb");
    assert_eq!(t.dump(), "a\n\nb");
    assert_screen(&t, &["a", "", "b"]);
}

#[test]
fn positions_out_of_range_are_limited() {
    let mut t = term(2, 10, "abc");
    let far = Point {
        line: u64::MAX,
        col: usize::MAX,
    };
    let start = Point { line: 0, col: 0 };
    for mode in [
        SelectMode::Char,
        SelectMode::Word,
        SelectMode::Line,
        SelectMode::Block,
    ] {
        t.select_points(start, far, mode);
        assert!(t.selection_text().unwrap().starts_with('a'));
        t.select_points(far, far, mode);
        assert_eq!(t.selection_text(), None);
    }
    t.select_start(usize::MAX, usize::MAX, SelectMode::Char);
    assert_eq!(t.selection_text().unwrap(), "");
    assert_eq!(t.selected_columns(usize::MAX), None);
    t.scroll_to_line(u64::MAX);
    t.scroll_view(isize::MIN);
    t.scroll_view(isize::MAX);
}
