//! Measuring, wrapping, truncation, alignment and hit testing.

mod common;

use common::*;
use fe_font::{
    Align, Ellipsis, Family, FontSet, Layout, LayoutOptions, Run, TextStyle, Weight, Wrap, layout,
    layout_text, measure,
};

fn style() -> TextStyle {
    TextStyle::new(20.0)
}

fn plain(fonts: &FontSet, text: &str) -> Layout {
    layout_text(fonts, text, style(), &LayoutOptions::default())
}

fn wrapped(width: f32) -> LayoutOptions {
    LayoutOptions {
        max_width: Some(width),
        wrap: Wrap::Word,
        ..LayoutOptions::default()
    }
}

fn cut(width: f32, ellipsis: Ellipsis) -> LayoutOptions {
    LayoutOptions {
        max_width: Some(width),
        ellipsis,
        ..LayoutOptions::default()
    }
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.001
}

/// Width of a text the hard way: advances from the font.
fn sum_of_advances(fonts: &FontSet, text: &str) -> f32 {
    text.chars()
        .map(|c| {
            let source = fonts.resolve(c, Family::Sans, Weight::REGULAR);
            fonts.advance(source, 20.0)
        })
        .sum()
}

#[test]
fn width_is_the_sum_of_advances() {
    let fonts = fonts();
    let text = "Hello, world";
    let no_kerning = LayoutOptions {
        kerning: false,
        ..LayoutOptions::default()
    };
    let width = layout_text(&fonts, text, style(), &no_kerning).width();
    assert!(close(width, sum_of_advances(&fonts, text)));
    // Space 236 and H 707 units at 20 pixels.
    assert!(close(
        measure(&fonts, "H H", style()),
        (707.0 * 2.0 + 236.0) * 0.02
    ));
    // Trailing space does not count.
    assert!(close(measure(&fonts, "H  ", style()), 707.0 * 0.02));
    assert_eq!(measure(&fonts, "", style()), 0.0);
}

#[test]
fn kerning_changes_the_width() {
    let fonts = fonts();
    for (text, units) in [("AV", -41.0), ("To", -65.0)] {
        let expected = sum_of_advances(&fonts, text) + units * 0.02;
        assert!(close(measure(&fonts, text, style()), expected), "{text}");
        let l = plain(&fonts, text);
        assert!(l.glyphs()[1].x < sum_of_advances(&fonts, &text[..1]));
        assert!(close(l.caret(1).x, l.glyphs()[1].x));
    }
    // A combining mark does not get between the pair.
    assert!(close(
        measure(&fonts, "A\u{301}V", style()),
        measure(&fonts, "AV", style())
    ));
}

#[test]
fn letter_spacing_goes_between_graphemes() {
    let fonts = fonts();
    let mut spaced = style();
    spaced.letter_spacing = 2.0;
    let base = measure(&fonts, "abe\u{301}", style());
    assert!(close(measure(&fonts, "abe\u{301}", spaced), base + 4.0));
}

#[test]
fn tabs_move_to_the_next_stop() {
    let fonts = fonts();
    let options = LayoutOptions {
        tab_width: Some(100.0),
        ..LayoutOptions::default()
    };
    let l = layout_text(&fonts, "a\tb\n\t\tc", style(), &options);
    assert!(close(l.glyphs()[1].x, 100.0));
    assert!(close(l.glyphs()[2].x, 200.0));
    // A tab that starts on a stop goes to the following one.
    let l = layout_text(&fonts, "\t\t.", style(), &options);
    assert!(close(l.glyphs()[0].x, 200.0));
    // The default is four digits wide.
    let l = plain(&fonts, "\tx");
    assert!(close(l.glyphs()[0].x, 4.0 * 600.0 * 0.02));
}

/// The text of each line, in order.
fn line_texts<'a>(text: &'a str, l: &Layout) -> Vec<&'a str> {
    l.lines()
        .iter()
        .map(|line| &text[line.start..line.end])
        .collect()
}

#[test]
fn words_wrap_and_nothing_is_lost() {
    let fonts = fonts();
    let text = "The quick brown fox jumps over the lazy dog and keeps running far away.";
    for width in [40.0, 100.0, 173.0, 260.0] {
        let l = layout_text(&fonts, text, style(), &wrapped(width));
        let lines = line_texts(text, &l);
        assert_eq!(lines.concat(), text, "{width}");
        for line in l.lines() {
            assert!(line.width <= width + 0.02, "{width}: {}", line.width);
        }
        assert!(l.width() <= width + 0.02);
        assert_eq!(l.glyphs().len(), text.chars().count());
    }
    let l = layout_text(&fonts, text, style(), &wrapped(260.0));
    // Lines break after spaces, never inside these words.
    for line in line_texts(text, &l).iter().rev().skip(1) {
        assert!(line.ends_with(' '), "{line:?}");
    }
    assert!(l.lines().len() > 2);
}

#[test]
fn long_words_split_by_characters() {
    let fonts = fonts();
    let text = "a incomprehensibilities b";
    let l = layout_text(&fonts, text, style(), &wrapped(60.0));
    assert_eq!(line_texts(text, &l).concat(), text);
    assert!(l.lines().len() > 3);
    assert!(l.lines().iter().all(|line| line.width <= 60.02));
    // Narrower than any letter: one per line, and it still ends.
    let l = layout_text(&fonts, "abc", style(), &wrapped(1.0));
    assert_eq!(l.lines().len(), 3);
    let l = layout_text(&fonts, "abc", style(), &wrapped(0.0));
    assert_eq!(l.lines().len(), 3);
    // A break after a hyphen.
    let text = "self-contained";
    let l = layout_text(&fonts, text, style(), &wrapped(100.0));
    assert_eq!(line_texts(text, &l), ["self-", "contained"]);
    // A width that was just measured does not wrap.
    let text = "Exactly as wide as this";
    let width = measure(&fonts, text, style());
    assert_eq!(
        layout_text(&fonts, text, style(), &wrapped(width))
            .lines()
            .len(),
        1
    );
}

#[test]
fn newlines() {
    let fonts = fonts();
    let text = "one\r\ntwo\n\nthree\n";
    let l = plain(&fonts, text);
    assert_eq!(
        line_texts(text, &l),
        ["one\r\n", "two\n", "\n", "three\n", ""]
    );
    assert_eq!(l.height(), 5 * 26);
    assert_eq!(plain(&fonts, "").lines().len(), 1);
    assert_eq!(plain(&fonts, "").height(), 26);
}

#[test]
fn ellipsis_at_the_end() {
    let fonts = fonts();
    let text = "A rather long window title that cannot fit";
    let full = measure(&fonts, text, style());
    for width in [30.0, 80.0, 150.0, 300.0] {
        let l = layout_text(&fonts, text, style(), &cut(width, Ellipsis::End));
        assert!(l.is_truncated());
        assert!(l.width() <= width + 0.02, "{width}: {}", l.width());
        // The kept glyphs match the untruncated ones, the last is new.
        let all = plain(&fonts, text);
        let kept = l.glyphs().len() - 1;
        assert_eq!(&l.glyphs()[..kept], &all.glyphs()[..kept]);
        // One more character would not have fitted by much.
        assert!(l.width() > width - 30.0, "{width}: {}", l.width());
    }
    assert!(!layout_text(&fonts, text, style(), &cut(full, Ellipsis::End)).is_truncated());
    // No room even for the ellipsis: nothing rather than an overflow.
    let l = layout_text(&fonts, text, style(), &cut(3.0, Ellipsis::End));
    assert_eq!(l.glyphs().len(), 0);
    assert!(l.is_truncated());
    // Without truncation the text stays.
    let l = layout_text(&fonts, text, style(), &cut(80.0, Ellipsis::None));
    assert!(!l.is_truncated() && close(l.width(), full));
}

#[test]
fn ellipsis_in_the_middle() {
    let fonts = fonts();
    let text = "/home/user/documents/reports/annual-summary-final.txt";
    let l = layout_text(&fonts, text, style(), &cut(220.0, Ellipsis::Middle));
    assert!(l.is_truncated() && l.width() <= 220.02 && l.width() > 195.0);
    let glyph = |c| fonts.resolve(c, Family::Sans, Weight::REGULAR);
    let shown: Vec<_> = l.glyphs().iter().map(|g| g.source).collect();
    assert_eq!(shown[0], glyph('/'));
    assert_eq!(shown[1], glyph('h'));
    assert_eq!(shown[shown.len() - 1], glyph('t'));
    assert_eq!(shown[shown.len() - 4], glyph('.'));
    assert_eq!(shown.iter().filter(|&&s| s == glyph('\u{2026}')).count(), 1);
    // Positions inside the removed part give the ellipsis.
    let gone = text.find("reports").unwrap();
    let caret = l.caret(gone);
    assert!(caret.index < gone && caret.x > 0.0 && caret.x < l.width());
    // The end of the text is still the end.
    assert_eq!(l.caret(text.len()).index, text.len());
}

#[test]
fn middle_ellipsis_with_tabs_still_fits() {
    let fonts = fonts();
    let text = "one\ttwo\tthree\tfour\tfive\tsix\tseven";
    for width in [60.0, 150.0, 233.0] {
        let l = layout_text(&fonts, text, style(), &cut(width, Ellipsis::Middle));
        assert!(l.width() <= width + 0.02, "{width}: {}", l.width());
    }
}

#[test]
fn line_limit() {
    let fonts = fonts();
    let text = "one two three four five six seven eight nine ten eleven twelve";
    let mut options = wrapped(100.0);
    options.max_lines = Some(2);
    options.ellipsis = Ellipsis::End;
    let l = layout_text(&fonts, text, style(), &options);
    assert_eq!(l.lines().len(), 2);
    assert!(l.is_truncated());
    assert!(l.lines()[1].width <= 100.02);
    let ellipsis = fonts.resolve('\u{2026}', Family::Sans, Weight::REGULAR);
    assert_eq!(l.glyphs().last().unwrap().source, ellipsis);
    // A last line that fits is still marked.
    options.max_lines = Some(1);
    options.wrap = Wrap::None;
    let l = layout_text(&fonts, "short\nmore", style(), &options);
    assert!(l.is_truncated());
    assert_eq!(l.glyphs().last().unwrap().source, ellipsis);
}

#[test]
fn alignment_and_line_height() {
    let fonts = fonts();
    let mut options = LayoutOptions {
        max_width: Some(300.0),
        align: Align::Right,
        ..LayoutOptions::default()
    };
    let l = layout_text(&fonts, "wide line here\nx", style(), &options);
    for line in l.lines() {
        assert!((line.x + line.width - 300.0).abs() <= 1.0);
    }
    assert!(close(l.glyphs()[0].x, l.lines()[0].x));
    options.align = Align::Center;
    let l = layout_text(&fonts, "x", style(), &options);
    let line = &l.lines()[0];
    assert!((line.x - (300.0 - line.width) / 2.0).abs() <= 1.0);
    // Without a maximum the widest line is the reference.
    options.max_width = None;
    options.align = Align::Right;
    let l = layout_text(&fonts, "wide line here\nx", style(), &options);
    assert_eq!(l.lines()[0].x, 0.0);
    assert!(l.lines()[1].x > 50.0);

    options.line_height = Some(40.0);
    let l = layout_text(&fonts, "a\nb", style(), &options);
    assert_eq!(l.height(), 80);
    assert_eq!(l.lines()[1].baseline - l.lines()[0].baseline, 40);
}

#[test]
fn runs_carry_their_styles() {
    let fonts = fonts();
    let mut underlined = style().color(0xFF11_2233);
    underlined.underline = true;
    underlined.strikethrough = true;
    let runs = [
        Run {
            text: "small ",
            style: TextStyle::new(11.0),
        },
        Run {
            text: "big",
            style: TextStyle::new(28.0).weight(Weight::SEMIBOLD),
        },
        Run {
            text: " marked",
            style: underlined,
        },
    ];
    let l = layout(&fonts, &runs, &LayoutOptions::default());
    // All on one baseline, with the height of the largest.
    assert!(l.glyphs().iter().all(|g| g.y == l.baseline()));
    assert_eq!(l.height(), 36);
    assert_eq!(l.glyphs()[0].size, 11.0);
    assert_eq!(l.glyphs()[7].size, 28.0);
    assert_eq!(l.glyphs().last().unwrap().color, 0xFF11_2233);
    assert_eq!(l.decorations().len(), 2);
    let [under, strike] = [l.decorations()[0], l.decorations()[1]];
    assert!(under.y > l.baseline() && strike.y < l.baseline());
    assert_eq!((under.color, under.x), (0xFF11_2233, strike.x));
    assert!((under.x + under.width as i32 - l.width() as i32).abs() <= 1);
}

#[test]
fn graphemes_are_indivisible() {
    let fonts = fonts();
    // e with acute, q with two marks, a joined pair, a variation selector.
    let text = "e\u{301}q\u{307}\u{323}a\u{200D}bc\u{FE0F}";
    let l = plain(&fonts, text);
    let starts = [0, 3, 8, 13, 17];
    for index in 0..=text.len() {
        let expected = *starts.iter().rfind(|&&s| s <= index).unwrap();
        assert_eq!(l.caret(index).index, expected, "{index}");
    }
    let l = layout_text(&fonts, text, style(), &wrapped(1.0));
    assert_eq!(l.lines().len(), 4);
}

#[test]
fn marks_sit_over_their_base() {
    let fonts = fonts();
    let l = plain(&fonts, "e\u{301}H\u{301}");
    let g = l.glyphs();
    // Anchors of Plex: 279 units right for e, and higher over a capital.
    assert!(close(g[1].x - g[0].x, 279.0 * 0.02));
    assert_eq!(g[1].y, g[0].y);
    assert!(close(g[3].x - g[2].x, 354.0 * 0.02));
    assert_eq!(g[3].y, g[2].y - 3);
    assert!(close(l.width(), measure(&fonts, "eH", style())));
}

#[test]
fn hit_testing_round_trips() {
    let fonts = fonts();
    let text =
        "AVATAR To e\u{301}te\u{301}\tfi 12\nsecond line, with words that wrap around\r\n\nlast";
    for options in [
        LayoutOptions::default(),
        wrapped(120.0),
        wrapped(33.0),
        LayoutOptions {
            align: Align::Center,
            max_width: Some(600.0),
            ..LayoutOptions::default()
        },
    ] {
        let l = layout_text(&fonts, text, style(), &options);
        let mut seen = 0;
        for index in (0..=text.len()).filter(|&i| text.is_char_boundary(i)) {
            let caret = l.caret(index);
            assert!(caret.index <= index);
            let back = l.hit_test(caret.x, caret.top + caret.height / 2);
            assert_eq!(back, caret.index, "offset {index}");
            seen += usize::from(caret.index == index);
        }
        assert!(seen > 60);
        // Carets move rightwards along a line.
        let mut previous: Option<fe_font::Caret> = None;
        for index in (0..=text.len()).filter(|&i| text.is_char_boundary(i)) {
            let caret = l.caret(index);
            if let Some(p) = previous.filter(|p| p.line == caret.line) {
                assert!(caret.x >= p.x, "offset {index}");
            }
            previous = Some(caret);
        }
    }
    let l = plain(&fonts, "Hello");
    assert_eq!(l.hit_test(-100.0, -5), 0);
    assert_eq!(l.hit_test(1e9, 1000), 5);
    assert_eq!(l.hit_test(f32::NAN, 0), 0);
    // The boundary between two letters is half way.
    let second = l.caret(1).x;
    assert_eq!(l.hit_test(second * 0.4, 0), 0);
    assert_eq!(l.hit_test(second * 0.6, 0), 1);
}

#[test]
fn selections() {
    let fonts = fonts();
    let text = "first line\nsecond";
    let l = plain(&fonts, text);
    assert!(l.selection(3..3).is_empty());
    let one = l.selection(0..5);
    assert_eq!(one.len(), 1);
    assert_eq!((one[0].0, one[0].1, one[0].3), (0, 0, 26));
    assert!((one[0].2 as f32 - measure(&fonts, "first", style())).abs() <= 1.0);
    let two = l.selection(6..14);
    assert_eq!(two.len(), 2);
    // The first line shows that its break is selected too.
    assert!(two[0].0 as f32 + two[0].2 as f32 > l.lines()[0].width);
    assert_eq!((two[1].0, two[1].1), (0, 26));
    assert_eq!(l.selection(0..1000).len(), 2);
}

#[test]
fn odd_input_stays_harmless() {
    let fonts = fonts();
    let nasty =
        "\u{301}\u{301}\0\u{1}\u{7f}\u{200D}\u{200D}\r\r\n\t\u{2028}\u{FEFF}\u{4E2D}\u{6587}";
    for options in [
        LayoutOptions::default(),
        wrapped(1.0),
        cut(1.0, Ellipsis::Middle),
        cut(25.0, Ellipsis::End),
        LayoutOptions {
            max_width: Some(f32::NAN),
            tab_width: Some(f32::INFINITY),
            line_height: Some(f32::NAN),
            max_lines: Some(0),
            ..LayoutOptions::default()
        },
    ] {
        let l = layout_text(&fonts, nasty, style(), &options);
        for index in 0..=nasty.len() {
            l.caret(index);
        }
        l.hit_test(10.0, 10);
        l.selection(0..nasty.len());
    }
    let mut wide = style();
    wide.underline = true;
    for spacing in [-1e38, 1e38] {
        wide.letter_spacing = spacing;
        let l = layout_text(&fonts, nasty, wide, &LayoutOptions::default());
        l.selection(0..nasty.len());
    }
    let mut broken = TextStyle::new(f32::NAN);
    broken.letter_spacing = f32::NAN;
    assert!(measure(&fonts, "abc", broken).is_finite());
    assert!(layout(&fonts, &[], &LayoutOptions::default()).height() > 0);
    // Without any font every character is a box of the same width.
    let empty = FontSet::new();
    assert_eq!(measure(&empty, "abc", TextStyle::new(10.0)), 18.0);
}

#[test]
fn layout_of_a_large_text_is_quick() {
    let fonts = fonts();
    let text = "word ".repeat(20_000) + &"x".repeat(20_000);
    let start = std::time::Instant::now();
    let l = layout_text(&fonts, &text, style(), &wrapped(200.0));
    assert!(l.lines().len() > 1000);
    let l = layout_text(&fonts, &text, style(), &cut(200.0, Ellipsis::Middle));
    assert!(l.glyphs().len() < 30);
    assert!(start.elapsed().as_secs() < 10);
}

#[test]
fn random_texts_keep_their_promises() {
    let fonts = fonts();
    let alphabet = [
        "a", "b", "W", "i", ".", " ", " ", "  ", "-", "/", "\n", "\r\n", "\r", "\t", "\u{301}",
        "\u{200D}", "\u{4E2D}", "é", "AV", "To", "\u{2026}", "\u{2028}", "\0",
    ];
    let mut random = Random(0x1234_5678_9ABC_DEF1);
    for round in 0..1500 {
        let text: String = (0..random.below(40))
            .map(|_| alphabet[random.below(alphabet.len())])
            .collect();
        let width = [0.0, 1.0, 9.0, 40.0, 75.5, 200.0, 1e9][random.below(7)];
        let options = LayoutOptions {
            max_width: Some(width),
            wrap: [Wrap::None, Wrap::Word][random.below(2)],
            ellipsis: [Ellipsis::None, Ellipsis::End, Ellipsis::Middle][random.below(3)],
            align: [Align::Left, Align::Center, Align::Right][random.below(3)],
            max_lines: [None, Some(1), Some(3)][random.below(3)],
            ..LayoutOptions::default()
        };
        let mut split = random.below(text.len() + 1);
        while !text.is_char_boundary(split) {
            split -= 1;
        }
        let runs = [
            Run {
                text: &text[..split],
                style: style(),
            },
            Run {
                text: &text[split..],
                style: TextStyle::new(11.0).mono(),
            },
        ];
        let l = layout(&fonts, &runs, &options);
        let context = || format!("round {round}: {text:?} {options:?}");

        assert!(!l.lines().is_empty(), "{}", context());
        for pair in l.lines().windows(2) {
            assert_eq!(pair[0].end, pair[1].start, "{}", context());
        }
        assert_eq!(l.lines()[0].start, 0, "{}", context());
        if options.max_lines.is_none() {
            let last = l.lines().last().unwrap();
            assert_eq!(last.end, text.len(), "{}", context());
        }
        // A shortened line fits. A tab may make the middle form overshoot.
        if options.ellipsis != Ellipsis::None && !text.contains('\t') {
            for line in l.lines() {
                assert!(line.width <= width + 0.05, "{} {}", line.width, context());
            }
        }
        for index in (0..=text.len()).filter(|&i| text.is_char_boundary(i)) {
            let caret = l.caret(index);
            assert!(text.is_char_boundary(caret.index), "{}", context());
            assert!(caret.index <= index, "{}", context());
            // Clicking where the cursor is drawn does not move it.
            let back = l.hit_test(caret.x, caret.top + caret.height / 2);
            let there = l.caret(back);
            assert!(
                (there.x - caret.x).abs() < 0.001 && there.line == caret.line,
                "offset {index} gives {back}, {}",
                context()
            );
        }
        l.selection(0..text.len());
    }
}

#[test]
fn a_final_newline_is_not_missing_text() {
    let fonts = fonts();
    let options = LayoutOptions {
        max_width: Some(300.0),
        ellipsis: Ellipsis::End,
        max_lines: Some(1),
        ..LayoutOptions::default()
    };
    for text in ["ready\n", "ready\r\n", "ready\n  \n"] {
        let l = layout_text(&fonts, text, style(), &options);
        assert!(!l.is_truncated(), "{text:?}");
        assert!(close(l.width(), measure(&fonts, "ready", style())));
    }
    let l = layout_text(&fonts, "ready\nmore", style(), &options);
    assert!(l.is_truncated());
    assert!(l.width() > measure(&fonts, "ready", style()));
}
