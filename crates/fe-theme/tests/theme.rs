//! Contrast of every text and background pair in every theme and accent, the
//! values the design fixes, and loading by name.

use fe_gfx::Color;
use fe_theme::{
    Accent, LoadError, MAX_FONT_SIZE, MIN_FONT_SIZE, Theme, ThemeId, accent_names, theme_names,
};

/// Text needs 4.5, large text and icons 3.
const TEXT: f32 = 4.5;
const LARGE: f32 = 3.0;

fn every_theme() -> impl Iterator<Item = Theme> {
    ThemeId::ALL
        .into_iter()
        .flat_map(|id| Accent::ALL.into_iter().map(move |a| Theme::new(id, a, 13)))
}

struct Check {
    theme: Theme,
    failures: Vec<String>,
}

impl Check {
    fn pair(&mut self, fg: (&str, Color), bg: (&str, Color), min: f32) {
        assert_eq!(fg.1.a, 255, "{} must be opaque", fg.0);
        assert_eq!(bg.1.a, 255, "{} must be opaque", bg.0);
        let ratio = fg.1.contrast(bg.1);
        if ratio < min {
            self.failures.push(format!(
                "{} {}: {} {} on {} {} is {ratio:.2}, needs {min}",
                self.theme.id.name(),
                self.theme.accent.name(),
                fg.0,
                fg.1,
                bg.0,
                bg.1,
            ));
        }
    }
}

#[test]
fn every_text_and_background_pair_is_readable() {
    let mut failures = Vec::new();
    for theme in every_theme() {
        let c = theme.colors;
        let mut check = Check {
            theme,
            failures: Vec::new(),
        };
        // In high contrast body text does much better than the minimum.
        let body = if theme.id == ThemeId::HighContrast {
            7.0
        } else {
            TEXT
        };

        let plain = [
            ("desktop", c.desktop),
            ("surface", c.surface),
            ("surface2", c.surface2),
            ("surface3", c.surface3),
            ("hover", c.hover),
            ("pressed", c.pressed),
            ("row_alt", c.row_alt),
            ("selection_inactive", c.selection_inactive),
        ];
        let tinted = [
            ("accent_soft", c.accent_soft),
            ("selection", c.selection),
            ("copper_soft", c.copper_soft),
            ("ok_soft", c.ok_soft),
            ("warn_soft", c.warn_soft),
            ("danger_soft", c.danger_soft),
            ("info_soft", c.info_soft),
        ];
        for bg in plain {
            check.pair(("text", c.text), bg, body);
            check.pair(("text2", c.text2), bg, TEXT);
        }
        for bg in tinted {
            check.pair(("text", c.text), bg, TEXT);
            check.pair(("text2", c.text2), bg, TEXT);
        }
        check.pair(("text", c.text), ("text_selection", c.text_selection), TEXT);

        for (fg, soft) in [
            (
                ("accent_text", c.accent_text),
                ("accent_soft", c.accent_soft),
            ),
            (
                ("copper_text", c.copper_text),
                ("copper_soft", c.copper_soft),
            ),
            (("ok_text", c.ok_text), ("ok_soft", c.ok_soft)),
            (("warn_text", c.warn_text), ("warn_soft", c.warn_soft)),
            (
                ("danger_text", c.danger_text),
                ("danger_soft", c.danger_soft),
            ),
            (("info_text", c.info_text), ("info_soft", c.info_soft)),
        ] {
            for bg in plain {
                check.pair(fg, bg, TEXT);
            }
            check.pair(fg, soft, TEXT);
            check.pair(fg, ("selection", c.selection), TEXT);
        }

        for fill in [
            ("accent", c.accent),
            ("accent_hover", c.accent_hover),
            ("accent_pressed", c.accent_pressed),
        ] {
            check.pair(("on_accent", c.on_accent), fill, TEXT);
        }
        check.pair(("on_copper", c.on_copper), ("copper", c.copper), TEXT);
        check.pair(("on_ok", c.on_ok), ("ok", c.ok), TEXT);
        check.pair(("on_warn", c.on_warn), ("warn", c.warn), TEXT);
        check.pair(("on_danger", c.on_danger), ("danger", c.danger), TEXT);
        check.pair(("on_info", c.on_info), ("info", c.info), TEXT);

        // The role colours as large text and icons, and on the window body
        // also as small text.
        for fg in [
            ("accent", c.accent),
            ("copper", c.copper),
            ("ok", c.ok),
            ("warn", c.warn),
            ("danger", c.danger),
            ("info", c.info),
            ("focus_ring", c.focus_ring),
        ] {
            check.pair(fg, ("surface", c.surface), TEXT);
            for bg in [
                ("desktop", c.desktop),
                ("surface2", c.surface2),
                ("surface3", c.surface3),
            ] {
                check.pair(fg, bg, LARGE);
            }
        }

        check.pair(
            ("title_active_text", c.title_active_text),
            ("title_active", c.title_active),
            TEXT,
        );
        check.pair(
            ("title_inactive_text", c.title_inactive_text),
            ("title_inactive", c.title_inactive),
            TEXT,
        );
        check.pair(
            ("tooltip_text", c.tooltip_text),
            ("tooltip", c.tooltip),
            TEXT,
        );

        let t = theme.terminal;
        let ground = ("terminal background", t.background);
        check.pair(("terminal text", t.foreground), ground, body);
        check.pair(
            ("terminal cursor_text", t.cursor_text),
            ("terminal cursor", t.cursor),
            TEXT,
        );
        check.pair(
            ("terminal text", t.foreground),
            ("terminal selection", t.selection),
            TEXT,
        );
        for (i, color) in t.ansi.into_iter().enumerate() {
            let min = match i {
                // Black on a dark terminal is meant to disappear.
                0 if theme.is_dark() => continue,
                // Dim text, and bright white on a light ground.
                8 => LARGE,
                15 if !theme.is_dark() => LARGE,
                _ => TEXT,
            };
            check.pair((&format!("ansi {i}"), color), ground, min);
        }

        let s = theme.syntax;
        for fg in [
            ("syntax text", s.text),
            ("keyword", s.keyword),
            ("string", s.string),
            ("number", s.number),
            ("comment", s.comment),
            ("function", s.function),
            ("type_name", s.type_name),
            ("constant", s.constant),
            ("attribute", s.attribute),
            ("punctuation", s.punctuation),
            ("heading", s.heading),
            ("invalid", s.invalid),
        ] {
            check.pair(fg, ("surface", c.surface), TEXT);
            check.pair(fg, ("surface2", c.surface2), TEXT);
            // Selected code is read briefly, not studied.
            check.pair(fg, ("text_selection", c.text_selection), LARGE);
        }
        failures.append(&mut check.failures);
    }
    assert!(
        failures.is_empty(),
        "{} pairs fail:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn the_core_themes_match_the_design_table() {
    let hex = Color::hex;
    let light = Theme::new(ThemeId::CoreLight, Accent::Enamel, 13).colors;
    let dark = Theme::new(ThemeId::CoreDark, Accent::Enamel, 13).colors;
    let rows = |c: &fe_theme::Colors| {
        [
            c.desktop,
            c.surface,
            c.surface2,
            c.surface3,
            c.line,
            c.line_strong,
            c.text,
            c.text2,
            c.text3,
            c.accent,
            c.on_accent,
            c.accent_soft,
            c.copper,
            c.ok,
            c.warn,
            c.danger,
            c.info,
        ]
    };
    assert_eq!(
        rows(&light),
        [
            0xD5DBE1, 0xF7F9FB, 0xECF0F4, 0xE0E6EC, 0xCCD4DC, 0xA9B4BF, 0x14181D, 0x4D5966,
            0x78848F, 0x0B7358, 0xFFFFFF, 0xD6ECE4, 0xB4532A, 0x1F7A3D, 0x9A6200, 0xB4232A,
            0x1F5FA8,
        ]
        .map(hex)
    );
    assert_eq!(
        rows(&dark),
        [
            0x0D1014, 0x171B21, 0x1E232B, 0x29303A, 0x333C48, 0x4A5665, 0xEEF2F6, 0xA9B5C2,
            0x6F7C8A, 0x3CC79A, 0x06130E, 0x15362C, 0xE08A5E, 0x5CC97E, 0xE3B341, 0xF0716B,
            0x6FA8F0,
        ]
        .map(hex)
    );
}

#[test]
fn themes_and_accents_differ_from_each_other() {
    for (i, a) in ThemeId::ALL.iter().enumerate() {
        for b in &ThemeId::ALL[i + 1..] {
            let [a, b] = [a, b].map(|&id| Theme::new(id, Accent::Enamel, 13).colors);
            assert_ne!((a.surface, a.desktop), (b.surface, b.desktop));
        }
        for (k, x) in Accent::ALL.iter().enumerate() {
            for y in &Accent::ALL[k + 1..] {
                assert_ne!(x.color_in(ThemeId::ALL[i]), y.color_in(ThemeId::ALL[i]));
            }
        }
    }
}

#[test]
fn names_load_in_every_spelling() {
    for (name, id) in theme_names().into_iter().zip(ThemeId::ALL) {
        for spelling in [
            name.to_string(),
            name.to_uppercase(),
            id.id().to_string(),
            format!("  {}  ", id.id().replace('-', "_")),
        ] {
            let theme = Theme::load(&spelling, "enamel", 13).unwrap();
            assert_eq!(theme.id, id, "{spelling}");
        }
    }
    for (name, accent) in accent_names().into_iter().zip(Accent::ALL) {
        assert_eq!(Theme::load("paper", name, 13).unwrap().accent, accent);
        assert_eq!(
            Theme::load("paper", accent.id(), 13).unwrap().accent,
            accent
        );
    }
}

#[test]
fn unknown_names_are_reported_or_replaced() {
    assert_eq!(
        Theme::load("neon", "enamel", 13),
        Err(LoadError::UnknownTheme)
    );
    assert_eq!(Theme::load("moss", "", 13), Err(LoadError::UnknownAccent));
    for junk in ["", "neon", "core light extra", "\0", "Core\u{2011}Light"] {
        assert!(Theme::load(junk, "enamel", 13).is_err(), "{junk:?}");
    }
    let fallback = Theme::load_or_default("neon", "cobalt", 13);
    assert_eq!(
        (fallback.id, fallback.accent),
        (ThemeId::CoreLight, Accent::Cobalt)
    );
    let fallback = Theme::load_or_default("moss", "pink", 13);
    assert_eq!(
        (fallback.id, fallback.accent),
        (ThemeId::Moss, Accent::Enamel)
    );
}

#[test]
fn font_size_scales_text_and_heights_within_limits() {
    let normal = Theme::default();
    assert_eq!(
        [
            normal.fonts.caption,
            normal.fonts.body,
            normal.fonts.emphasis,
            normal.fonts.section_title,
            normal.fonts.page_title
        ]
        .map(|s| s.size),
        [11.0, 13.0, 15.0, 20.0, 28.0]
    );
    let m = normal.metrics;
    assert_eq!(
        [
            m.control_height,
            m.row_height,
            m.title_height,
            m.bar_height,
            m.radius_control,
            m.radius_window
        ],
        [30.0, 32.0, 34.0, 44.0, 6.0, 10.0]
    );

    assert_eq!(
        Theme::load_or_default("paper", "steel", 0).font_size,
        MIN_FONT_SIZE
    );
    let huge = Theme::load_or_default("paper", "steel", u32::MAX);
    assert_eq!(huge.font_size, MAX_FONT_SIZE);
    assert!(huge.metrics.control_height > m.control_height);
    for size in MIN_FONT_SIZE..=MAX_FONT_SIZE {
        let t = Theme::new(ThemeId::CoreDark, Accent::Plum, size);
        // Text always fits its row, and rows never get smaller than designed.
        assert!(t.metrics.row_height >= t.fonts.body.size * 1.6);
        assert!(t.metrics.control_height >= 30.0);
        assert_eq!(t.fonts.body.size, size as f32);
        assert_eq!(
            t.colors,
            Theme::new(ThemeId::CoreDark, Accent::Plum, 13).colors
        );
    }
}

#[test]
fn text_styles_carry_the_theme_colours() {
    for theme in every_theme() {
        assert_eq!(theme.fonts.body.color, theme.colors.text.premultiplied());
        assert_eq!(
            theme.fonts.caption.color,
            theme.colors.text2.premultiplied()
        );
        let twice = fe_theme::scaled(theme.fonts.body, 2.0);
        assert_eq!(twice.size, 26.0);
    }
}
