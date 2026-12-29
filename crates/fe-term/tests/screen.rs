//! Screen functions, in the manner of vttest and esctest. Positions in the
//! sequences count from 1.

mod common;

use common::*;
use fe_term::{Attrs, Color, Terminal, Underline};

#[test]
fn cup_and_hvp_position_and_clamp() {
    let mut t = term(10, 20, "\x1b[3;4H");
    assert_eq!(pos(&t), (3, 4));
    feed(&mut t, "\x1b[H");
    assert_eq!(pos(&t), (1, 1));
    feed(&mut t, "\x1b[0;0f");
    assert_eq!(pos(&t), (1, 1));
    feed(&mut t, "\x1b[;7H");
    assert_eq!(pos(&t), (1, 7));
    feed(&mut t, "\x1b[99;99H");
    assert_eq!(pos(&t), (10, 20));
}

#[test]
fn relative_moves() {
    let mut t = term(10, 20, "\x1b[5;5H\x1b[A");
    assert_eq!(pos(&t), (4, 5));
    feed(&mut t, "\x1b[2B");
    assert_eq!(pos(&t), (6, 5));
    feed(&mut t, "\x1b[3C\x1b[0D");
    assert_eq!(pos(&t), (6, 7));
    feed(&mut t, "\x1b[100A\x1b[100D");
    assert_eq!(pos(&t), (1, 1));
    feed(&mut t, "\x1b[100B\x1b[100C");
    assert_eq!(pos(&t), (10, 20));
    feed(&mut t, "\x1b[5;5H\x1b[2E");
    assert_eq!(pos(&t), (7, 1));
    feed(&mut t, "\x1b[5;5H\x1b[2F");
    assert_eq!(pos(&t), (3, 1));
    feed(&mut t, "\x1b[9G");
    assert_eq!(pos(&t), (3, 9));
    feed(&mut t, "\x1b[4`\x1b[7d");
    assert_eq!(pos(&t), (7, 4));
    feed(&mut t, "\x1b[2a\x1b[e");
    assert_eq!(pos(&t), (8, 6));
}

#[test]
fn moves_stop_at_the_margins_only_from_inside() {
    let mut t = term(10, 10, "\x1b[3;7r");
    feed(&mut t, "\x1b[5;1H\x1b[99A");
    assert_eq!(pos(&t), (3, 1));
    feed(&mut t, "\x1b[99B");
    assert_eq!(pos(&t), (7, 1));
    feed(&mut t, "\x1b[2;1H\x1b[99A");
    assert_eq!(pos(&t), (1, 1));
    feed(&mut t, "\x1b[9;1H\x1b[99B");
    assert_eq!(pos(&t), (10, 1));
}

#[test]
fn line_feed_return_and_newline_mode() {
    let mut t = term(5, 10, "ab\n");
    assert_eq!(pos(&t), (2, 3));
    feed(&mut t, "\x0bc\x0c\rd");
    assert_screen(&t, &["ab", "", "  c", "d"]);
    feed(&mut t, "\x1b[20h\ne");
    assert_screen(&t, &["ab", "", "  c", "d", "e"]);
}

#[test]
fn pending_wrap() {
    let mut t = term(3, 5, "abcde");
    assert_eq!(pos(&t), (1, 5));
    feed(&mut t, "f");
    assert_eq!(pos(&t), (2, 2));
    assert_screen(&t, &["abcde", "f"]);
    assert!(t.view_row(0).wrapped());
    // Carriage return leaves the pending state.
    let t = term(3, 5, "abcde\rX");
    assert_screen(&t, &["Xbcde"]);
    // So does a cursor move.
    let t = term(3, 5, "abcde\x1b[1;5HX");
    assert_screen(&t, &["abcdX"]);
    // And erasing.
    let t = term(3, 5, "abcde\x1b[KX");
    assert_screen(&t, &["abcdX"]);
    // Backspace goes to the column before the last one.
    let t = term(3, 5, "abcde\x08X");
    assert_screen(&t, &["abcXe"]);
    let t = term(3, 5, "abcde\x1b[DX");
    assert_screen(&t, &["abcXe"]);
    let t = term(3, 5, "abcde\x1b[2DX");
    assert_screen(&t, &["abXde"]);
}

#[test]
fn without_autowrap_the_last_column_is_overwritten() {
    let mut t = term(3, 5, "\x1b[?7labcdefgh");
    assert_screen(&t, &["abcdh"]);
    assert_eq!(pos(&t), (1, 5));
    feed(&mut t, "漢");
    assert_screen(&t, &["abc漢"]);
    feed(&mut t, "\x1b[?7h\r\n12345678");
    assert_screen(&t, &["abc漢", "12345", "678"]);
}

#[test]
fn switching_autowrap_leaves_the_pending_wrap() {
    let t = term(3, 5, "\x1b[?7labcdefg\x1b[?7hXY");
    assert_screen(&t, &["abcdX", "Y"]);
}

#[test]
fn a_wide_character_that_wraps_keeps_what_was_in_the_last_column() {
    let t = term(3, 5, "abcde\x1b[1;5H漢");
    assert_screen(&t, &["abcde", "漢"]);
    assert!(!t.view_row(0).cells()[4].is_leading_spacer());
}

#[test]
fn reverse_wraparound() {
    let mut t = term(3, 5, "\x1b[?45habcdefg\x08\x08\x08");
    assert_eq!(pos(&t), (1, 5));
    // Not into a line that ended with a line break.
    feed(&mut t, "\r\n\r\nx\x08\x08");
    assert_eq!(pos(&t), (3, 1));
}

#[test]
fn scrolling_at_the_bottom_keeps_lines() {
    let t = term(3, 10, "1\r\n2\r\n3\r\n4\r\n5");
    assert_screen(&t, &["3", "4", "5"]);
    assert_eq!(t.history_len(), 2);
    assert_eq!(t.dump_all(), "1\n2\n3\n4\n5");
}

#[test]
fn scroll_region() {
    let mut t = term(5, 10, &letters(5));
    feed(&mut t, "\x1b[2;4r");
    // Setting margins homes the cursor.
    assert_eq!(pos(&t), (1, 1));
    feed(&mut t, "\x1b[4;1H\n");
    assert_screen(&t, &["a", "c", "d", "", "e"]);
    feed(&mut t, "\x1b[2;1H\x1bM");
    assert_screen(&t, &["a", "", "c", "d", "e"]);
    // Lines below the region stay where they are, line feed there does not scroll.
    feed(&mut t, "\x1b[5;1H\n\n");
    assert_screen(&t, &["a", "", "c", "d", "e"]);
    assert_eq!(t.history_len(), 0, "a region below the top saves nothing");
    // Bad margins are ignored.
    feed(&mut t, "\x1b[4;4r\x1b[5;2r");
    assert_eq!(pos(&t), (5, 1));
}

#[test]
fn region_at_the_top_saves_lines() {
    let mut t = term(5, 10, &letters(5));
    feed(&mut t, "\x1b[1;3r\x1b[3;1H\n");
    assert_screen(&t, &["b", "c", "", "d", "e"]);
    assert_eq!(t.history_len(), 1);
}

#[test]
fn scroll_up_and_down() {
    let mut t = term(5, 10, &letters(5));
    feed(&mut t, "\x1b[2S");
    assert_screen(&t, &["c", "d", "e"]);
    assert_eq!(t.history_len(), 2);
    feed(&mut t, "\x1b[T");
    assert_screen(&t, &["", "c", "d", "e"]);
    feed(&mut t, "\x1b[99T");
    assert_screen(&t, &[]);
    let mut t = term(5, 10, &letters(5));
    feed(&mut t, "\x1b[2;4r\x1b[99S");
    assert_screen(&t, &["a", "", "", "", "e"]);
}

#[test]
fn insert_and_delete_lines() {
    let mut t = term(5, 10, &letters(5));
    feed(&mut t, "\x1b[2;3H\x1b[2L");
    assert_screen(&t, &["a", "", "", "b", "c"]);
    assert_eq!(pos(&t), (2, 1));
    feed(&mut t, "\x1b[2M");
    assert_screen(&t, &["a", "b", "c"]);
    // Inside a region only the region moves. Outside nothing happens.
    let mut t = term(5, 10, &letters(5));
    feed(&mut t, "\x1b[2;4r\x1b[3;1H\x1b[M");
    assert_screen(&t, &["a", "b", "d", "", "e"]);
    feed(&mut t, "\x1b[L");
    assert_screen(&t, &["a", "b", "", "d", "e"]);
    feed(&mut t, "\x1b[5;1H\x1b[L\x1b[M");
    assert_screen(&t, &["a", "b", "", "d", "e"]);
    assert_eq!(t.history_len(), 0);
}

#[test]
fn insert_delete_and_erase_characters() {
    let mut t = term(2, 10, "abcdefgh\x1b[1;3H\x1b[2@");
    assert_screen(&t, &["ab  cdefgh"]);
    assert_eq!(pos(&t), (1, 3));
    feed(&mut t, "\x1b[2P");
    assert_screen(&t, &["abcdefgh"]);
    feed(&mut t, "\x1b[2X");
    assert_screen(&t, &["ab  efgh"]);
    feed(&mut t, "\x1b[99P");
    assert_screen(&t, &["ab"]);
    feed(&mut t, "\x1b[99@\x1b[99X");
    assert_screen(&t, &["ab"]);
}

#[test]
fn erase_in_line_and_display() {
    let full = "11111\r\n22222\r\n33333\x1b[2;3H";
    for (seq, want) in [
        ("\x1b[K", ["11111", "22", "33333"]),
        ("\x1b[0K", ["11111", "22", "33333"]),
        ("\x1b[1K", ["11111", "   22", "33333"]),
        ("\x1b[2K", ["11111", "", "33333"]),
        ("\x1b[J", ["11111", "22", ""]),
        ("\x1b[1J", ["", "   22", "33333"]),
        ("\x1b[2J", ["", "", ""]),
    ] {
        let mut t = term(3, 5, full);
        feed(&mut t, seq);
        assert_screen(&t, &want);
        assert_eq!(pos(&t), (2, 3), "{seq:?} moved the cursor");
    }
}

#[test]
fn erase_scrollback_only() {
    let mut t = term(2, 5, "1\r\n2\r\n3");
    feed(&mut t, "\x1b[3J");
    assert_eq!(t.history_len(), 0);
    assert_screen(&t, &["2", "3"]);
}

#[test]
fn erasing_uses_the_background_colour() {
    let t = term(3, 5, "ab\x1b[44;1;7m\x1b[1;2H\x1b[K\n\x1b[L\x1b[S");
    let row = t.line(0).unwrap();
    for col in 1..5 {
        let style = row.cells()[col].style;
        assert_eq!(style.bg, Color::Indexed(4));
        assert_eq!(style.attrs, Attrs::default(), "attributes are not painted");
    }
}

#[test]
fn selective_erase_spares_protected_cells() {
    let mut t = term(2, 10, "ab\x1b[1\"qCD\x1b[0\"qef");
    feed(&mut t, "\x1b[1;1H\x1b[?K");
    assert_screen(&t, &["  CD"]);
    feed(&mut t, "\x1b[?2J");
    assert_screen(&t, &["  CD"]);
    feed(&mut t, "\x1b[2J");
    assert_screen(&t, &[]);
}

#[test]
fn insert_mode() {
    let t = term(2, 6, "abcd\r\x1b[4hXY\x1b[4lZ");
    assert_screen(&t, &["XYZbcd"]);
    let t = term(2, 6, "abcdef\r\x1b[4hXY");
    assert_screen(&t, &["XYabcd"]);
}

#[test]
fn repeat_last_character() {
    let t = term(3, 8, "-\x1b[3b");
    assert_screen(&t, &["----"]);
    let t = term(3, 8, "é\x1b[10b");
    assert_screen(&t, &["éééééééé", "ééé"]);
    let t = term(3, 8, "\x1b(0q\x1b[2b\x1b(Bq");
    assert_screen(&t, &["───q"]);
    // Nothing printed yet.
    let t = term(3, 8, "\x1b[5b");
    assert_screen(&t, &[]);
    // A huge count does not take for ever.
    let t = term(3, 8, "x\x1b[65535b");
    assert_screen(&t, &["xxxxxxxx", "xxxxxxxx", "x"]);
}

#[test]
fn tab_stops() {
    let mut t = term(2, 30, "\t");
    assert_eq!(pos(&t), (1, 9));
    feed(&mut t, "\t\t");
    assert_eq!(pos(&t), (1, 25));
    feed(&mut t, "\t");
    assert_eq!(pos(&t), (1, 30));
    feed(&mut t, "\x1b[2Z");
    assert_eq!(pos(&t), (1, 17));
    feed(&mut t, "\r\x1b[3I");
    assert_eq!(pos(&t), (1, 25));
    // Set, clear one, clear all, reset.
    feed(&mut t, "\x1b[1;4H\x1bH\r\t");
    assert_eq!(pos(&t), (1, 4));
    feed(&mut t, "\x1b[g\r\t");
    assert_eq!(pos(&t), (1, 9));
    feed(&mut t, "\x1b[3g\r\t");
    assert_eq!(pos(&t), (1, 30));
    feed(&mut t, "\x1b[?5W\r\t");
    assert_eq!(pos(&t), (1, 9));
}

#[test]
fn origin_mode() {
    let mut t = term(10, 10, "\x1b[3;6r\x1b[?6h");
    assert_eq!(pos(&t), (3, 1));
    feed(&mut t, "X\x1b[2;2HY\x1b[99;1HZ");
    assert_screen(&t, &["", "", "X", " Y", "", "Z"]);
    assert_eq!(ask(&mut t, "\x1b[6n"), "\x1b[4;2R");
    feed(&mut t, "\x1b[?6l");
    assert_eq!(pos(&t), (1, 1));
}

#[test]
fn save_and_restore_cursor() {
    for (save, restore) in [("\x1b7", "\x1b8"), ("\x1b[s", "\x1b[u")] {
        let mut t = term(5, 10, "\x1b[2;3H\x1b[1;31m\x1b(0");
        feed(&mut t, save);
        feed(&mut t, "\x1b[0m\x1b(B\x1b[5;5Hx");
        feed(&mut t, restore);
        assert_eq!(pos(&t), (2, 3));
        feed(&mut t, "q");
        let row = t.line(1).unwrap();
        assert_eq!(row.cells()[2].ch, '─');
        assert_eq!(row.cells()[2].style.fg, Color::Indexed(1));
        assert!(row.cells()[2].style.attrs.contains(Attrs::BOLD));
    }
    // Restore without save goes home with plain attributes.
    let mut t = term(5, 10, "\x1b[3;3H\x1b[7m\x1b8x");
    assert_screen(&t, &["x"]);
    assert_eq!(t.line(0).unwrap().cells()[0].style, Default::default());
    // The pending wrap is part of what is saved.
    feed(&mut t, "\x1b[1;1Habcdefghij\x1b7\x1b[3;3H\x1b8K");
    assert_screen(&t, &["abcdefghij", "K"]);
}

#[test]
fn alternate_screen() {
    let mut t = term(3, 10, "main\x1b[?1049h");
    assert!(t.alternate_screen());
    assert_screen(&t, &[]);
    feed(&mut t, "\x1b[Halt\r\n\n\n\nmore");
    assert_eq!(t.history_len(), 0, "the alternate screen keeps nothing");
    feed(&mut t, "\x1b[?1049l");
    assert!(!t.alternate_screen());
    assert_screen(&t, &["main"]);
    assert_eq!(pos(&t), (1, 5));

    // 47 keeps the content of the alternate screen.
    feed(&mut t, "\x1b[?47h\x1b[2J\x1b[1;1Hone\x1b[?47l\x1b[?47h");
    assert_screen(&t, &["one"]);
    // 1047 clears it when leaving.
    feed(&mut t, "\x1b[?1047l\x1b[?1047h");
    assert_screen(&t, &[]);
    feed(&mut t, "\x1b[?1047l");
    assert_screen(&t, &["main"]);
    // 1049 clears it when entering.
    feed(&mut t, "\x1b[?47h\x1b[Hold\x1b[?47l\x1b[?1049h");
    assert_screen(&t, &[]);
}

#[test]
fn line_drawing_and_other_character_sets() {
    let t = term(2, 10, "\x1b(0lqwk\x1b(Bq");
    assert_screen(&t, &["┌─┬┐q"]);
    // G1 with shift out and shift in.
    let t = term(2, 10, "\x1b)0x\x0ex\x0fx");
    assert_screen(&t, &["x│x"]);
    // Single shift takes one character.
    let t = term(2, 10, "\x1b*0\x1bNqq");
    assert_screen(&t, &["─q"]);
    let t = term(2, 10, "\x1b(A#\x1b(B#");
    assert_screen(&t, &["£#"]);
}

#[test]
fn alignment_test() {
    let t = term(3, 4, "\x1b[2;3r\x1b#8");
    assert_screen(&t, &["EEEE", "EEEE", "EEEE"]);
    assert_eq!(pos(&t), (1, 1));
}

#[test]
fn column_functions() {
    let mut t = term(3, 6, "abcdef\r\nghijkl\r\nmnopqr");
    feed(&mut t, "\x1b[2 @");
    assert_screen(&t, &["cdef", "ijkl", "opqr"]);
    feed(&mut t, "\x1b[1 A");
    assert_screen(&t, &[" cdef", " ijkl", " opqr"]);
    feed(&mut t, "\x1b[1;2H\x1b['~");
    assert_screen(&t, &[" def", " jkl", " pqr"]);
    feed(&mut t, "\x1b[2'}");
    assert_screen(&t, &["   def", "   jkl", "   pqr"]);
}

#[test]
fn wide_characters() {
    let mut t = term(3, 6, "a漢b");
    assert_screen(&t, &["a漢b"]);
    assert_eq!(pos(&t), (1, 5));
    let row = t.view_row(0);
    assert!(row.cells()[1].is_wide() && row.cells()[2].is_spacer());
    drop(row);
    // Overwriting either half removes the whole character.
    feed(&mut t, "\x1b[1;3HX");
    assert_screen(&t, &["a Xb"]);
    feed(&mut t, "\x1b[1;2H漢\x1b[1;2HY");
    assert_screen(&t, &["aY b"]);
    // Erasing and deleting do too.
    let t2 = term(3, 6, "a漢b\x1b[1;3H\x1b[X");
    assert_screen(&t2, &["a  b"]);
    let t2 = term(3, 6, "a漢b\x1b[1;3H\x1b[P");
    assert_screen(&t2, &["a b"]);
    let t2 = term(3, 6, "a漢b\x1b[1;3H\x1b[@");
    assert_screen(&t2, &["a   b"]);
    let t2 = term(3, 6, "abcd漢\x1b[1;1H\x1b[@");
    assert_screen(&t2, &[" abcd"]);
}

#[test]
fn wide_character_at_the_right_edge_moves_on() {
    let t = term(3, 5, "abcd漢");
    assert_screen(&t, &["abcd", "漢"]);
    let row = t.view_row(0);
    assert!(row.cells()[4].is_leading_spacer());
    assert!(row.wrapped());
    // On a screen of one column it cannot be shown at all.
    let t = term(3, 1, "漢a");
    assert_screen(&t, &["\u{fffd}", "a"]);
}

#[test]
fn combining_marks() {
    let t = term(2, 8, "e\u{301}漢\u{302}x");
    assert_screen(&t, &["e\u{301}漢\u{302}x"]);
    assert_eq!(pos(&t), (1, 5));
    assert_eq!(t.view_row(0).marks(1).collect::<Vec<_>>(), vec!['\u{302}']);
    // In the last column, before the wrap.
    let t = term(2, 3, "abc\u{301}d");
    assert_screen(&t, &["abc\u{301}", "d"]);
    // Nothing to attach to.
    let t = term(2, 3, "\u{301}a");
    assert_screen(&t, &["a"]);
    // Overwriting drops the mark, moving keeps it.
    let t = term(2, 8, "e\u{301}\rf");
    assert_screen(&t, &["f"]);
    let t = term(2, 8, "e\u{301}\r\x1b[2@");
    assert_screen(&t, &["  e\u{301}"]);
    // A flood of marks is bounded.
    let t = term(2, 8, &format!("a{}", "\u{301}".repeat(10_000)));
    assert_eq!(t.view_row(0).marks(0).count(), 8);
}

#[test]
fn graphic_rendition() {
    let mut t = Terminal::new(2, 40);
    let mut style = |sgr: &str| {
        t.feed(format!("\x1b[0m\x1b[H\x1b[{sgr}mx").as_bytes());
        t.view_row(0).cells()[0].style
    };
    for (sgr, flag) in [
        ("1", Attrs::BOLD),
        ("2", Attrs::DIM),
        ("3", Attrs::ITALIC),
        ("5", Attrs::BLINK),
        ("6", Attrs::BLINK),
        ("7", Attrs::INVERSE),
        ("8", Attrs::HIDDEN),
        ("9", Attrs::STRIKE),
    ] {
        assert!(style(sgr).attrs.contains(flag), "{sgr}");
    }
    for (on, off) in [
        ("1", "22"),
        ("2", "22"),
        ("3", "23"),
        ("5", "25"),
        ("7", "27"),
        ("8", "28"),
        ("9", "29"),
        ("4", "24"),
    ] {
        assert_eq!(
            style(&format!("{on};{off}")).attrs,
            Attrs::default(),
            "{off}"
        );
    }
    assert_eq!(style("4").attrs.underline(), Underline::Single);
    assert_eq!(style("21").attrs.underline(), Underline::Double);
    assert_eq!(style("4:0").attrs.underline(), Underline::None);
    assert_eq!(style("4:2").attrs.underline(), Underline::Double);
    assert_eq!(style("4:3").attrs.underline(), Underline::Curly);
    assert_eq!(style("4:4").attrs.underline(), Underline::Dotted);
    assert_eq!(style("4:5").attrs.underline(), Underline::Dashed);
    assert_eq!(style("31").fg, Color::Indexed(1));
    assert_eq!(style("97").fg, Color::Indexed(15));
    assert_eq!(style("42").bg, Color::Indexed(2));
    assert_eq!(style("103").bg, Color::Indexed(11));
    assert_eq!(style("31;39").fg, Color::Default);
    assert_eq!(style("41;49").bg, Color::Default);
    assert_eq!(style("38;5;200").fg, Color::Indexed(200));
    assert_eq!(style("48;5;17").bg, Color::Indexed(17));
    assert_eq!(style("38;2;1;2;3").fg, Color::Rgb(1, 2, 3));
    assert_eq!(style("48:2:1:2:3").bg, Color::Rgb(1, 2, 3));
    assert_eq!(style("38:2::4:5:6").fg, Color::Rgb(4, 5, 6));
    assert_eq!(style("38:5:9").fg, Color::Indexed(9));
    assert_eq!(style("58:5:9").underline_color, Color::Indexed(9));
    assert_eq!(style("58;2;9;8;7;59").underline_color, Color::Default);
    // What follows an extended colour still applies.
    let s = style("38;2;1;2;3;1;4");
    assert!(s.attrs.contains(Attrs::BOLD));
    assert_eq!(s.attrs.underline(), Underline::Single);
    // A cut off colour is dropped as a whole and not read as other codes.
    assert_eq!(style("38;2;1;2"), Default::default());
    assert_eq!(style("38;5"), Default::default());
    assert_eq!(style("1;;3").attrs, Attrs::ITALIC);
}

#[test]
fn private_sequences_are_not_renditions() {
    // modifyOtherKeys and the kitty keyboard protocol look like SGR and restore.
    let mut t = term(5, 20, "\x1b[3;3H\x1b7\x1b[5;5H");
    feed(
        &mut t,
        "\x1b[>4;2m\x1b[?4m\x1b[<u\x1b[>1u\x1b[=1;1u\x1b[?u\x1b[?1001s\x1b[?1001r",
    );
    assert_eq!(pos(&t), (5, 5));
    feed(&mut t, "x");
    assert_eq!(t.view_row(4).cells()[4].style, Default::default());
}

#[test]
fn soft_reset() {
    let mut t = term(
        5,
        10,
        "ab\x1b[?25l\x1b[4h\x1b[?6h\x1b[?1h\x1b=\x1b[2;3r\x1b[31m\x1b7",
    );
    feed(&mut t, "\x1b[?7l\x1b[!p");
    let m = t.modes();
    assert!(m.cursor_visible && m.autowrap);
    assert!(!m.insert && !m.origin && !m.app_cursor && !m.app_keypad);
    assert_screen(&t, &["ab"]);
    // The margins are gone, the pen is plain and the saved cursor is home.
    feed(&mut t, "\x1b[5;1H\n\x1b8x");
    assert_eq!(t.history_len(), 1);
    assert_eq!(pos(&t), (1, 2));
    assert_eq!(t.view_row(0).cells()[0].style.fg, Color::Default);
}

#[test]
fn full_reset() {
    let mut t = term(
        3,
        10,
        "1\r\n2\r\n3\r\n4\x1b]0;x\x07\x1b[?1000h\x1b[31m\x1b[?1049h\x1b(0",
    );
    feed(&mut t, "\x1bc");
    assert!(!t.alternate_screen());
    assert_screen(&t, &[]);
    assert_eq!(pos(&t), (1, 1));
    assert_eq!(t.title(), "");
    assert_eq!(t.modes(), Terminal::new(3, 10).modes());
    assert_eq!(t.history_len(), 1, "reset keeps the scrollback");
    feed(&mut t, "q");
    assert_screen(&t, &["q"]);
    assert_eq!(t.view_row(0).cells()[0].style, Default::default());
}

#[test]
fn one_by_one_screen_survives() {
    let mut t = term(1, 1, "abc漢\x1b[2J\x1b[L\x1b[M\x1b[@\x1b[P\x1bM\n\t\x1b[Z");
    feed(&mut t, "z");
    assert_screen(&t, &["z"]);
}

#[test]
fn scrollback_limits() {
    let mut t = Terminal::with_config(fe_term::Config {
        rows: 2,
        cols: 10,
        scrollback_lines: 3,
        ..Default::default()
    });
    for i in 0..10 {
        t.feed(format!("{i}\r\n").as_bytes());
    }
    assert_eq!(t.dump_all(), "6\n7\n8\n9\n");
    t.set_scrollback_limit(1, usize::MAX);
    assert_eq!(t.dump_all(), "8\n9\n");
    t.set_scrollback_limit(0, 0);
    t.feed(b"a\r\nb\r\nc");
    assert_eq!(t.dump_all(), "b\nc");
    // Line numbers go on counting.
    assert_eq!(t.line_numbers().start, t.line_number(0));

    let mut t = Terminal::with_config(fe_term::Config {
        rows: 2,
        cols: 80,
        scrollback_bytes: 4096,
        ..Default::default()
    });
    for _ in 0..1000 {
        t.feed(b"0123456789012345678901234567890123456789\r\n");
    }
    assert!(t.history_bytes() <= 4096);
    assert!(t.history_len() > 10);
}

/// Lines are cleared and stored by how far they were used, so every way of
/// writing far to the right has to be remembered.
#[test]
fn text_far_to_the_right_is_kept_and_cleared() {
    for write in [
        "\x1b[1;10Hx",
        "\x1b[1;10H漢",
        "x\r\x1b[9@",
        "\x1b[1;10Hx\x1b[1;1H\x1b[3@",
        "\x1b[41m\x1b[1;5H\x1b[K\x1b[m",
        "\x1b[41m\x1b[9@\x1b[m",
        "\x1b[41m\x1b[9P\x1b[m",
        "\x1b[41m\x1b[2J\x1b[m",
        "\x1b[1\"q\x1b[1;12Hx\x1b[0\"q\x1b[41m\x1b[?2K\x1b[m",
    ] {
        let mut t = term(2, 20, write);
        let painted = |t: &Terminal, line: u64| -> Vec<(char, Color)> {
            let row = t.line(line).unwrap();
            row.cells().iter().map(|c| (c.ch, c.style.bg)).collect()
        };
        let before = painted(&t, 0);
        // Into the scrollback and back.
        feed(&mut t, "\x1b[2;1H\n\n\n");
        assert_eq!(painted(&t, 0), before, "{write:?} in the scrollback");
        // The recycled rows are blank.
        assert_screen(&t, &[]);
        for line in t.line_numbers().skip(t.history_len()) {
            assert!(
                painted(&t, line)
                    .iter()
                    .all(|c| *c == (' ', Color::Default)),
                "{write:?} left something behind"
            );
        }
    }
}

#[test]
fn selective_erase_preserves_protected_wide_character_at_boundary() {
    // Write protected wide character at cols 0..2, then unprotected 'z' at col 2.
    let mut t = term(2, 6, "\x1b[1\"q漢\x1b[0\"qz");
    // Cursor to col 1 (the spacer half of '漢') and run DECSEL 0 (selective erase to EOL).
    feed(&mut t, "\x1b[1;2H\x1b[?0K");
    assert_eq!(t.view_row(0).text(), "漢");
    assert!(t.view_row(0).cells()[0].is_wide());
    assert!(t.view_row(0).cells()[1].is_spacer());
}

#[test]
fn combining_mark_on_blank_cell_updates_extent() {
    // Cursor at 1-based col 5 (0-based 4) attaches the mark to blank col 3.
    let mut t = term(2, 10, "\x1b[1;5H\u{301}");
    assert_eq!(t.view_row(0).marks(3).collect::<Vec<_>>(), vec!['\u{301}']);
    // Scroll the line into scrollback; extent must cover col 3 so the mark survives.
    feed(&mut t, "\x1b[2;1H\n\n");
    assert_eq!(
        t.line(0).unwrap().marks(3).collect::<Vec<_>>(),
        vec!['\u{301}']
    );
}
