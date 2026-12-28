//! Answers to queries, operating system commands, events and damage.

// Damage is a list of ranges, often of one.
#![allow(clippy::single_range_in_vec_init)]

mod common;

use common::*;
use fe_term::{Color, Config, CursorShape, Event, MouseMode, Palette, Rgb, Terminal};

#[test]
fn device_attributes() {
    let mut t = Terminal::new(24, 80);
    assert_eq!(ask(&mut t, "\x1b[c"), "\x1b[?62;22c");
    assert_eq!(ask(&mut t, "\x1b[0c"), "\x1b[?62;22c");
    assert_eq!(ask(&mut t, "\x1bZ"), "\x1b[?62;22c");
    assert_eq!(ask(&mut t, "\x1b[>c"), "\x1b[>41;354;0c");
    assert_eq!(ask(&mut t, "\x1b[=c"), "\x1bP!|00000000\x1b\\");
    assert!(ask(&mut t, "\x1b[>q").starts_with("\x1bP>|ferrite("));
    // Only the plain forms ask.
    assert_eq!(ask(&mut t, "\x1b[1c\x1b[?1;2c"), "");
}

#[test]
fn status_and_cursor_position() {
    let mut t = Terminal::new(24, 80);
    assert_eq!(ask(&mut t, "\x1b[5n"), "\x1b[0n");
    assert_eq!(ask(&mut t, "\x1b[7;9H\x1b[6n"), "\x1b[7;9R");
    assert_eq!(ask(&mut t, "\x1b[?6n"), "\x1b[?7;9;1R");
}

#[test]
fn window_size() {
    let mut t = Terminal::new(30, 100);
    assert_eq!(ask(&mut t, "\x1b[18t"), "\x1b[8;30;100t");
    assert_eq!(ask(&mut t, "\x1b[19t"), "\x1b[9;30;100t");
    // Nothing is made up while the cell size is unknown.
    assert_eq!(ask(&mut t, "\x1b[14t\x1b[16t"), "");
    t.set_cell_pixels(8, 17);
    assert_eq!(ask(&mut t, "\x1b[14t"), "\x1b[4;510;800t");
    assert_eq!(ask(&mut t, "\x1b[16t"), "\x1b[6;17;8t");
    // The title is never sent back, a file could use that to type commands.
    assert_eq!(ask(&mut t, "\x1b]0;evil\x07\x1b[21t\x1b[20t"), "");
}

#[test]
fn mode_queries() {
    let mut t = Terminal::new(24, 80);
    assert_eq!(ask(&mut t, "\x1b[?2026$p"), "\x1b[?2026;2$y");
    assert_eq!(ask(&mut t, "\x1b[?2026h\x1b[?2026$p"), "\x1b[?2026;1$y");
    assert_eq!(ask(&mut t, "\x1b[?7$p"), "\x1b[?7;1$y");
    assert_eq!(ask(&mut t, "\x1b[?31337$p"), "\x1b[?31337;0$y");
    assert_eq!(ask(&mut t, "\x1b[4h\x1b[4$p"), "\x1b[4;1$y");
    assert_eq!(ask(&mut t, "\x1b[20$p"), "\x1b[20;2$y");
}

#[test]
fn every_mode_sets_reports_and_resets() {
    for mode in [
        1, 5, 6, 7, 8, 9, 12, 25, 45, 47, 66, 1000, 1002, 1003, 1004, 1006, 1007, 1047, 1049, 2004,
        2026,
    ] {
        let mut t = Terminal::new(5, 10);
        for (set, value) in [('h', 1), ('l', 2), ('h', 1)] {
            let got = ask(&mut t, &format!("\x1b[?{mode}{set}\x1b[?{mode}$p"));
            assert_eq!(got, format!("\x1b[?{mode};{value}$y"), "mode {mode}");
        }
    }
}

#[test]
fn modes_are_visible_to_the_window() {
    let mut t = Terminal::new(5, 10);
    feed(&mut t, "\x1b[?1;1004;2004;1006;1003h\x1b=\x1b[?5h");
    let m = t.modes();
    assert!(m.app_cursor && m.focus_events && m.bracketed_paste && m.sgr_mouse);
    assert!(m.app_keypad && m.reverse_screen);
    assert_eq!(m.mouse, MouseMode::Motion);
    feed(&mut t, "\x1b[?1000l\x1b>");
    assert_eq!(t.modes().mouse, MouseMode::Off);
    assert!(!t.modes().app_keypad);
}

#[test]
fn cursor_style() {
    let mut t = Terminal::new(5, 10);
    for (n, shape, blinking) in [
        (1, CursorShape::Block, true),
        (2, CursorShape::Block, false),
        (3, CursorShape::Underline, true),
        (4, CursorShape::Underline, false),
        (5, CursorShape::Bar, true),
        (6, CursorShape::Bar, false),
        (0, CursorShape::Block, true),
    ] {
        feed(&mut t, &format!("\x1b[{n} q"));
        let c = t.cursor().unwrap();
        assert_eq!((c.shape, c.blinking), (shape, blinking), "style {n}");
    }
    feed(&mut t, "\x1b[?25l");
    assert_eq!(t.cursor(), None);
    feed(&mut t, "\x1b[?25h漢\x1b[D");
    let c = t.cursor().unwrap();
    assert_eq!((c.row, c.col, c.wide), (0, 0, true));
}

#[test]
fn titles_and_the_title_stack() {
    let mut t = Terminal::new(5, 10);
    feed(&mut t, "\x1b]0;first\x07");
    assert_eq!(t.title(), "first");
    feed(&mut t, "\x1b[22;0t\x1b]2;sec;ond\x1b\\");
    assert_eq!(t.title(), "sec;ond");
    assert_eq!(t.take_events(), [Event::Title("sec;ond".into())]);
    feed(&mut t, "\x1b[23;0t");
    assert_eq!(t.title(), "first");
    feed(&mut t, "\x1b[23;0t\x1b]1;icon\x07");
    assert_eq!(t.title(), "first");
    // Control characters are removed and the length is bounded.
    feed(&mut t, &format!("\x1b]0;a\tb{}\x07", "c".repeat(5000)));
    assert!(t.title().starts_with("abccc"));
    assert_eq!(t.title().chars().count(), 1024);
}

#[test]
fn bell() {
    let mut t = Terminal::new(5, 10);
    feed(&mut t, "\x07\x07\x07");
    assert_eq!(t.take_events(), [Event::Bell]);
    assert_eq!(t.take_events(), []);
}

#[test]
fn working_directory() {
    let mut t = Terminal::new(5, 10);
    feed(&mut t, "\x1b]7;file://box/home/a%20b\x07");
    assert_eq!(t.working_directory(), Some("/home/a b"));
    assert_eq!(
        t.take_events(),
        [Event::WorkingDirectory("/home/a b".into())]
    );
    feed(&mut t, "\x1b]7;nonsense\x07");
    assert_eq!(t.working_directory(), Some("/home/a b"));
}

#[test]
fn hyperlinks() {
    let mut t = Terminal::new(3, 20);
    feed(
        &mut t,
        "\x1b]8;id=1;http://a.example/x;y\x07ab\x1b[0mc\x1b]8;;\x07d",
    );
    let row = t.view_row(0).into_owned();
    let link = |col: usize| t.hyperlink(row.cells()[col].style.link);
    assert_eq!(link(0), Some("http://a.example/x;y"));
    assert_eq!(link(2), Some("http://a.example/x;y"), "SGR keeps the link");
    assert_eq!(link(3), None);
    // Links go with their lines into the scrollback.
    feed(&mut t, "\r\n\n\n\n");
    let line = t.line(0).unwrap();
    assert_eq!(
        t.hyperlink(line.cells()[0].style.link),
        Some("http://a.example/x;y")
    );
}

#[test]
fn palette_queries_and_changes() {
    let mut t = Terminal::new(5, 10);
    assert_eq!(
        ask(&mut t, "\x1b]4;1;?\x07"),
        "\x1b]4;1;rgb:cdcd/0000/0000\x07"
    );
    assert_eq!(
        ask(&mut t, "\x1b]4;232;?\x1b\\"),
        "\x1b]4;232;rgb:0808/0808/0808\x1b\\"
    );
    feed(&mut t, "\x1b]4;1;#102030;2;rgb:ff/ff/ff\x07");
    assert_eq!(t.palette().indexed[1], Rgb::from_u32(0x102030));
    assert_eq!(t.palette().indexed[2], Rgb::from_u32(0xFFFFFF));
    assert_eq!(t.take_events(), [Event::ColorsChanged]);
    feed(&mut t, "\x1b]104;1\x07");
    assert_eq!(t.palette().indexed[1], Palette::default().indexed[1]);
    assert_eq!(t.palette().indexed[2], Rgb::from_u32(0xFFFFFF));
    feed(&mut t, "\x1b]104\x07");
    assert_eq!(*t.palette(), Palette::default());
}

#[test]
fn default_colours() {
    let mut t = Terminal::new(5, 10);
    let theme = Palette {
        foreground: Rgb::from_u32(0x14181D),
        background: Rgb::from_u32(0xF7F9FB),
        cursor: Rgb::from_u32(0x0B7358),
        ..Palette::default()
    };
    t.set_palette(theme.clone());
    assert_eq!(
        ask(&mut t, "\x1b]10;?\x07\x1b]11;?\x07\x1b]12;?\x07"),
        "\x1b]10;rgb:1414/1818/1d1d\x07\x1b]11;rgb:f7f7/f9f9/fbfb\x07\x1b]12;rgb:0b0b/7373/5858\x07"
    );
    // One command may set several.
    feed(&mut t, "\x1b]10;#000000;#ffffff;#ff0000\x07");
    assert_eq!(t.palette().foreground, Rgb::default());
    assert_eq!(t.palette().background, Rgb::from_u32(0xFFFFFF));
    assert_eq!(t.palette().cursor, Rgb::from_u32(0xFF0000));
    // Resets go back to the theme, not to the xterm colours.
    feed(&mut t, "\x1b]110\x07\x1b]111\x07\x1b]112\x07");
    assert_eq!(*t.palette(), theme);
}

#[test]
fn resolving_colours() {
    let t = term(
        2,
        20,
        "\x1b[1;31ma\x1b[0;7mb\x1b[0;8;42mc\x1b[0;38;2;90;90;90;2md",
    );
    let p = t.palette();
    let row = t.view_row(0);
    let resolve = |col: usize, reverse, bright| p.resolve(&row.cells()[col].style, reverse, bright);
    assert_eq!(resolve(0, false, false).0, p.indexed[1]);
    assert_eq!(resolve(0, false, true).0, p.indexed[9]);
    assert_eq!(resolve(1, false, false), (p.background, p.foreground));
    assert_eq!(resolve(1, true, false), (p.foreground, p.background));
    assert_eq!(resolve(2, false, false), (p.indexed[2], p.indexed[2]));
    assert_eq!(
        resolve(3, false, false).0,
        Rgb {
            r: 60,
            g: 60,
            b: 60
        }
    );
    assert_eq!(Color::default(), Color::Default);
}

#[test]
fn clipboard_is_off_by_default_and_never_read() {
    let mut t = Terminal::new(5, 10);
    feed(&mut t, "\x1b]52;c;aGVsbG8=\x07");
    assert_eq!(t.take_events(), []);
    let mut t = Terminal::with_config(Config {
        allow_clipboard_write: true,
        ..Config::default()
    });
    feed(&mut t, "\x1b]52;c;aGVsbG8=\x07");
    assert_eq!(
        t.take_events(),
        [Event::ClipboardWrite {
            primary: false,
            text: "hello".into()
        }]
    );
    feed(&mut t, "\x1b]52;p;aGk=\x07");
    assert_eq!(
        t.take_events(),
        [Event::ClipboardWrite {
            primary: true,
            text: "hi".into()
        }]
    );
    assert_eq!(ask(&mut t, "\x1b]52;c;?\x07"), "");
    assert_eq!(t.take_events(), []);
    // A large one passes, one beyond the limit is dropped whole.
    feed(&mut t, &format!("\x1b]52;c;{}\x07", "QUFB".repeat(100_000)));
    assert!(matches!(
        &t.take_events()[..],
        [Event::ClipboardWrite { text, .. }] if text.len() == 300_000
    ));
    feed(
        &mut t,
        &format!("\x1b]52;c;{}\x07ok", "QUFB".repeat(500_000)),
    );
    assert_eq!(t.take_events(), []);
    assert_screen(&t, &["ok"]);
}

#[test]
fn device_control_strings_are_ignored() {
    let mut t = Terminal::new(5, 20);
    assert_eq!(ask(&mut t, "a\x1bP$qm\x1b\\b\x1bP+q544e\x1b\\c"), "");
    feed(&mut t, "\x1b_Gsecret\x1b\\d\x1b^x\x1b\\e");
    assert_screen(&t, &["abcde"]);
}

#[test]
fn replies_are_bounded() {
    let mut t = Terminal::new(5, 10);
    feed(&mut t, &"\x1b[6n".repeat(100_000));
    assert!(t.take_replies().len() <= 64 * 1024);
}

#[test]
fn damage() {
    let mut t = Terminal::new(6, 10);
    assert_eq!(t.take_damage(), [0..6], "everything is new at the start");
    assert!(t.take_damage().is_empty());
    feed(&mut t, "a");
    assert_eq!(t.take_damage(), [0..1]);
    feed(&mut t, "\x1b[5;1Hb");
    // The old cursor line has to lose the cursor.
    assert_eq!(t.take_damage(), [0..1, 4..5]);
    feed(&mut t, "\x1b[3;1H");
    assert_eq!(t.take_damage(), [2..3, 4..5]);
    feed(&mut t, "\x1b[?25l");
    assert_eq!(t.take_damage(), [2..3]);
    feed(&mut t, "\x1b[2;4r\x1b[4;1H\n");
    assert_eq!(t.take_damage(), [1..4]);
    feed(&mut t, "\x1b]11;#123456\x07");
    assert_eq!(t.take_damage(), [0..6]);
}

#[test]
fn synchronized_output_holds_damage_back() {
    let mut t = Terminal::new(4, 10);
    t.take_damage();
    feed(&mut t, "\x1b[?2026ha");
    assert!(t.synchronized());
    assert!(t.take_damage().is_empty());
    feed(&mut t, "b\x1b[?2026l");
    assert_eq!(t.take_damage(), [0..1]);
    feed(&mut t, "\x1b[?2026hc");
    t.end_synchronized_update();
    assert_eq!(t.take_damage(), [0..1]);
}

#[test]
fn view_stays_on_its_text_while_output_arrives() {
    let mut t = Terminal::new(3, 10);
    for i in 0..10 {
        feed(&mut t, &format!("{i}\r\n"));
    }
    t.scroll_view(3);
    let shown = |t: &Terminal| -> Vec<String> { (0..3).map(|r| t.view_row(r).text()).collect() };
    assert_eq!(shown(&t), ["5", "6", "7"]);
    assert_eq!(t.cursor(), None);
    t.take_damage();
    feed(&mut t, "10\r\n11\r\n");
    assert_eq!(shown(&t), ["5", "6", "7"]);
    assert_eq!(t.view_offset(), 5);
    assert!(t.take_damage().is_empty(), "nothing in view changed");
    t.scroll_view(100);
    assert_eq!(shown(&t), ["0", "1", "2"]);
    t.scroll_view(-1);
    assert_eq!(shown(&t), ["1", "2", "3"]);
    t.scroll_to_bottom();
    assert_eq!(shown(&t), ["10", "11", ""]);
    // Partly scrolled back, a change on the screen shows lower down.
    t.scroll_view(1);
    t.take_damage();
    feed(&mut t, "\x1b[1;1HZ");
    assert_eq!(t.take_damage(), [1..2]);
    assert_eq!(shown(&t), ["9", "Z0", "11"]);
    // The alternate screen has no scrollback.
    feed(&mut t, "\x1b[?1049h");
    t.scroll_view(5);
    assert_eq!(t.view_offset(), 0);
}

#[test]
fn a_view_at_the_oldest_line_moves_when_that_line_goes() {
    let mut t = Terminal::with_config(Config {
        rows: 2,
        cols: 10,
        scrollback_lines: 3,
        ..Config::default()
    });
    feed(&mut t, "0\r\n1\r\n2\r\n3\r\n4");
    t.scroll_view(10);
    assert_eq!(t.view_row(0).text(), "0");
    t.take_damage();
    feed(&mut t, "\r\n5");
    assert_eq!(t.view_row(0).text(), "1");
    assert_eq!(t.take_damage(), [0..2]);
}

#[test]
fn reset_from_the_window_forgets_a_half_sequence() {
    let mut t = Terminal::new(2, 20);
    feed(&mut t, "\x1b]0;never ending");
    t.reset();
    feed(&mut t, "text");
    assert_screen(&t, &["text"]);
}

#[test]
fn restoring_from_the_alternate_screen_restores_the_cursor_as_xterm_does() {
    let t = term(5, 20, "\x1b[3;4H\x1b[?1049l");
    assert_eq!(pos(&t), (1, 1), "nothing was saved");
    let t = term(
        5,
        20,
        "\x1b[3;4H\x1b[?1049h\x1b[5;5H\x1b[?1049l\x1b[2;2H\x1b[?1049l",
    );
    assert_eq!(pos(&t), (3, 4));
}

#[test]
fn a_selection_that_output_moves_away_from_is_dropped_and_redrawn() {
    let mut t = term(4, 10, "a\r\nb\r\nc\r\nstatus");
    t.select_start(3, 0, fe_term::SelectMode::Line);
    t.take_damage();
    feed(&mut t, "\x1b[1;3r\x1b[3;1H\n");
    assert_eq!(t.selection_text(), None);
    assert_eq!(t.take_damage(), [0..4]);
}
