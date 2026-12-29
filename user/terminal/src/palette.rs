//! Terminal color schemes derived from the active Ferrite theme plus curated presets.

use fe_gfx::Color;
use fe_term::{Palette, Rgb};
use fe_theme::Theme;

/// Selectable terminal color scheme.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ColorScheme {
    /// Follow the active Ferrite OS theme (Core Light, Core Dark, High Contrast, etc.).
    #[default]
    Theme,
    /// Deep charcoal Ferrite dark terminal palette.
    FerriteDark,
    /// Crisp paper Ferrite light terminal palette.
    FerriteLight,
    /// Solarized Dark palette.
    SolarizedDark,
    /// Solarized Light palette.
    SolarizedLight,
    /// Nord arctic blue-slate palette.
    Nord,
    /// Maximum-contrast black/white accessibility palette.
    HighContrast,
}

impl ColorScheme {
    /// All built-in schemes in presentation order.
    pub const ALL: [ColorScheme; 7] = [
        ColorScheme::Theme,
        ColorScheme::FerriteDark,
        ColorScheme::FerriteLight,
        ColorScheme::SolarizedDark,
        ColorScheme::SolarizedLight,
        ColorScheme::Nord,
        ColorScheme::HighContrast,
    ];

    /// Stable machine identifier stored in `~/.config/terminal.conf`.
    pub const fn id(self) -> &'static str {
        match self {
            ColorScheme::Theme => "theme",
            ColorScheme::FerriteDark => "ferrite-dark",
            ColorScheme::FerriteLight => "ferrite-light",
            ColorScheme::SolarizedDark => "solarized-dark",
            ColorScheme::SolarizedLight => "solarized-light",
            ColorScheme::Nord => "nord",
            ColorScheme::HighContrast => "high-contrast",
        }
    }

    /// Human-readable display label.
    pub const fn name(self) -> &'static str {
        match self {
            ColorScheme::Theme => "Follow Theme",
            ColorScheme::FerriteDark => "Ferrite Dark",
            ColorScheme::FerriteLight => "Ferrite Light",
            ColorScheme::SolarizedDark => "Solarized Dark",
            ColorScheme::SolarizedLight => "Solarized Light",
            ColorScheme::Nord => "Nord",
            ColorScheme::HighContrast => "High Contrast",
        }
    }

    /// Parses a scheme identifier or display name (case-insensitive).
    pub fn from_id(raw: &str) -> Option<ColorScheme> {
        let trimmed = raw.trim();
        ColorScheme::ALL.into_iter().find(|&scheme| {
            trimmed.eq_ignore_ascii_case(scheme.id()) || trimmed.eq_ignore_ascii_case(scheme.name())
        })
    }

    /// Builds the full 256-entry [`Palette`] for this scheme and the active Ferrite [`Theme`].
    pub fn build_palette(self, theme: &Theme) -> Palette {
        match self {
            ColorScheme::Theme => palette_from_theme(theme),
            ColorScheme::FerriteDark => build_16(
                0xE6E9EF,
                0x14171D,
                0x5E9BFF,
                [
                    0x1E222A, 0xE06C75, 0x73C991, 0xE5C07B, 0x61AFEF, 0xC678DD, 0x56B6C2, 0xD4D8E0,
                    0x5C6370, 0xF28B93, 0x98E0AF, 0xF2D59B, 0x84C5FA, 0xD99BEE, 0x79D2DC, 0xF8FAFC,
                ],
            ),
            ColorScheme::FerriteLight => build_16(
                0x1B1F27,
                0xFAFBFD,
                0x2B5CE6,
                [
                    0x1B1F27, 0xC53030, 0x1E7E45, 0x9C6500, 0x1E56C5, 0x8B3EA8, 0x0F7482, 0x636B78,
                    0x4A5260, 0xE04646, 0x269B56, 0xB87A0A, 0x326FE3, 0xA852C7, 0x1590A1, 0xF0F3F8,
                ],
            ),
            ColorScheme::SolarizedDark => build_16(
                0x839496,
                0x002B36,
                0x93A1A1,
                [
                    0x073642, 0xDC322F, 0x859900, 0xB58900, 0x268BD2, 0xD33682, 0x2AA198, 0xEEE8D5,
                    0x002B36, 0xCB4B16, 0x586E75, 0x657B83, 0x839496, 0x6C71C4, 0x93A1A1, 0xFDF6E3,
                ],
            ),
            ColorScheme::SolarizedLight => build_16(
                0x657B83,
                0xFDF6E3,
                0x586E75,
                [
                    0x073642, 0xDC322F, 0x859900, 0xB58900, 0x268BD2, 0xD33682, 0x2AA198, 0xEEE8D5,
                    0x002B36, 0xCB4B16, 0x586E75, 0x657B83, 0x839496, 0x6C71C4, 0x93A1A1, 0xFDF6E3,
                ],
            ),
            ColorScheme::Nord => build_16(
                0xD8DEE9,
                0x2E3440,
                0x88C0D0,
                [
                    0x3B4252, 0xBF616A, 0xA3BE8C, 0xEBCB8B, 0x81A1C1, 0xB48EAD, 0x88C0D0, 0xE5E9F0,
                    0x4C566A, 0xD0727B, 0xB5D09E, 0xF2D69B, 0x93B5D6, 0xC6A2BF, 0x8FBCBB, 0xECEFF4,
                ],
            ),
            ColorScheme::HighContrast => build_16(
                0xFFFFFF,
                0x000000,
                0xFFFF00,
                [
                    0x000000, 0xFF4D4D, 0x4DFF88, 0xFFEE4D, 0x66B3FF, 0xFF77FF, 0x4DFFFF, 0xE6E6E6,
                    0x808080, 0xFF8080, 0x80FFAA, 0xFFFF80, 0x99CCFF, 0xFF99FF, 0x80FFFF, 0xFFFFFF,
                ],
            ),
        }
    }

    /// Selection highlight fill color that stays readable over this palette.
    pub fn selection_color(self, theme: &Theme) -> Color {
        match self {
            ColorScheme::Theme => theme.colors.text_selection,
            ColorScheme::FerriteDark | ColorScheme::Nord => Color::rgba(94, 155, 255, 92),
            ColorScheme::FerriteLight | ColorScheme::SolarizedLight => Color::rgba(43, 92, 230, 64),
            ColorScheme::SolarizedDark => Color::rgba(38, 139, 210, 96),
            ColorScheme::HighContrast => Color::rgba(255, 255, 0, 110),
        }
    }

    /// Search match highlight colors: `(inactive_match, active_match)`.
    pub fn search_colors(self, theme: &Theme) -> (Color, Color) {
        match self {
            ColorScheme::Theme => (
                Color::rgba(
                    theme.colors.warn.r,
                    theme.colors.warn.g,
                    theme.colors.warn.b,
                    90,
                ),
                Color::rgba(
                    theme.colors.accent.r,
                    theme.colors.accent.g,
                    theme.colors.accent.b,
                    165,
                ),
            ),
            ColorScheme::HighContrast => {
                (Color::rgba(255, 170, 0, 140), Color::rgba(0, 220, 255, 190))
            }
            _ => (
                Color::rgba(229, 192, 123, 105),
                Color::rgba(230, 126, 34, 185),
            ),
        }
    }
}

fn palette_from_theme(theme: &Theme) -> Palette {
    let c = &theme.colors;
    let fg = color_to_rgb(c.text);
    let bg = color_to_rgb(c.surface);
    let cursor = color_to_rgb(c.accent);
    if theme.is_dark() {
        let mut pal = build_16(
            0xE6E9EF,
            0x14171D,
            0x5E9BFF,
            [
                0x21262F,
                rgb_u32(c.danger),
                rgb_u32(c.ok),
                rgb_u32(c.warn),
                rgb_u32(c.info),
                0xC678DD,
                0x56B6C2,
                0xD6DBE3,
                0x646D7C,
                brighten(c.danger),
                brighten(c.ok),
                brighten(c.warn),
                brighten(c.info),
                0xDDA0F0,
                0x7BD4DE,
                0xF8FAFC,
            ],
        );
        pal.foreground = fg;
        pal.background = bg;
        pal.cursor = cursor;
        pal
    } else {
        let mut pal = build_16(
            0x1B1F27,
            0xFAFBFD,
            0x2B5CE6,
            [
                0x1B1F27,
                rgb_u32(c.danger_text),
                rgb_u32(c.ok_text),
                rgb_u32(c.warn_text),
                rgb_u32(c.info_text),
                0x8B3EA8,
                0x0F7482,
                0x606875,
                0x4A5260,
                rgb_u32(c.danger),
                rgb_u32(c.ok),
                rgb_u32(c.warn),
                rgb_u32(c.info),
                0xA852C7,
                0x1590A1,
                0xECEFF4,
            ],
        );
        pal.foreground = fg;
        pal.background = bg;
        pal.cursor = cursor;
        pal
    }
}

fn build_16(fg: u32, bg: u32, cursor: u32, ansi16: [u32; 16]) -> Palette {
    let mut pal = Palette::default();
    for (i, hex) in ansi16.iter().enumerate() {
        pal.indexed[i] = Rgb::from_u32(*hex);
    }
    pal.foreground = Rgb::from_u32(fg);
    pal.background = Rgb::from_u32(bg);
    pal.cursor = Rgb::from_u32(cursor);
    pal
}

fn color_to_rgb(c: Color) -> Rgb {
    Rgb {
        r: c.r,
        g: c.g,
        b: c.b,
    }
}

fn rgb_u32(c: Color) -> u32 {
    (u32::from(c.r) << 16) | (u32::from(c.g) << 8) | u32::from(c.b)
}

fn brighten(c: Color) -> u32 {
    let lift = |v: u8| -> u8 { v.saturating_add(((255u16 - u16::from(v)) * 28 / 100) as u8) };
    (u32::from(lift(c.r)) << 16) | (u32::from(lift(c.g)) << 8) | u32::from(lift(c.b))
}
