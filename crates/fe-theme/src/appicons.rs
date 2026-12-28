//! Application icons: a rounded square in one flat colour with a light glyph.
//!
//! The glyphs are drawn on a 48 unit grid and snapped to pixels, so they stay
//! sharp from 20 to 96 pixels. Their colours do not change with the theme,
//! a program looks the same everywhere.

use crate::icons::hint::Placement;
use fe_gfx::{Canvas, Color, FillRule, Path, Radii, RectF, Stroke};

const GRID: f32 = 48.0;

/// Which colour a part of a glyph gets.
#[derive(Clone, Copy)]
enum Tone {
    /// The light glyph colour.
    Light,
    /// A half step between the glyph and the background.
    Tint,
    /// The background colour, for holes and details inside light shapes.
    Back,
    /// A small coloured detail.
    Spot(u32),
}

/// One part of a glyph.
enum Part {
    Fill(&'static str, Tone),
    /// Path and width in grid units.
    Line(&'static str, f32, Tone),
}

struct App {
    name: &'static str,
    color: u32,
    parts: &'static [Part],
}

use Part::{Fill, Line};
use Tone::{Back, Light, Spot, Tint};

const GLYPH: u32 = 0xF5F7F9;

const APPS: &[App] = &[
    App {
        name: "terminal",
        color: 0x252C35,
        parts: &[
            Line("M12 15l9 9-9 9", 4.0, Light),
            Line("M25 33h12", 4.0, Spot(0x4FD6A8)),
        ],
    },
    App {
        name: "files",
        color: 0x2D6AA3,
        parts: &[
            Fill("M9 14a3 3 0 0 1 3-3h8.5l4 4.5H36a3 3 0 0 1 3 3V22H9z", Tint),
            Fill("M9 20h30v14a3 3 0 0 1-3 3H12a3 3 0 0 1-3-3z", Light),
        ],
    },
    App {
        name: "textedit",
        color: 0x54677C,
        parts: &[
            Fill(
                "M14 9h13l10 10v17a3 3 0 0 1-3 3H14a3 3 0 0 1-3-3V12a3 3 0 0 1 3-3z",
                Light,
            ),
            Fill("M27 9l10 10h-8a2 2 0 0 1-2-2z", Tint),
            Line("M17 23h14M17 28h14M17 33h8", 2.4, Back),
        ],
    },
    App {
        name: "settings",
        color: 0x646D79,
        parts: &[
            Fill(
                "M20.6 13.4L21.6 8.9h4.8l1 4.500 2.700 1.100 3.900-2.500 3.400 3.400-2.500 3.900 1.100 2.700 4.500 1v4.800l-4.500 1-1.100 2.700 2.500 3.900-3.400 3.400-3.900-2.500-2.700 1.100-1 4.500h-4.800l-1-4.500-2.700-1.100-3.900 2.500-3.400-3.400 2.500-3.900-1.100-2.700-4.500-1v-4.800l4.500-1 1.100-2.700-2.500-3.900 3.400-3.400 3.900 2.500z",
                Light,
            ),
            Fill("M18 24a6 6 0 1 0 12 0a6 6 0 1 0-12 0z", Back),
        ],
    },
    App {
        name: "monitor",
        color: 0x0C6E54,
        parts: &[
            Line("M9 14.500h30M9 33.500h30", 1.5, Tint),
            Line("M8 26h8l4-12 7.500 21 4.500-13 2.500 4H40", 3.4, Light),
        ],
    },
    App {
        name: "calculator",
        color: 0xA94C24,
        parts: &[
            Fill(
                "M13 9h22a2 2 0 0 1 2 2v5a2 2 0 0 1-2 2H13a2 2 0 0 1-2-2v-5a2 2 0 0 1 2-2z",
                Light,
            ),
            Fill(
                "M11 22h6v6h-6zM21 22h6v6h-6zM11 32h6v6h-6zM21 32h6v6h-6z",
                Light,
            ),
            Fill("M31 22h6v16h-6z", Tint),
        ],
    },
    App {
        name: "clock",
        color: 0x2E3B55,
        parts: &[
            Fill("M8 24a16 16 0 1 0 32 0a16 16 0 1 0-32 0z", Light),
            Line("M24 14.500V24l6.500 4", 3.2, Back),
        ],
    },
    App {
        name: "viewer",
        color: 0x744381,
        parts: &[
            Fill("M29 16a4.500 4.500 0 1 0 9 0a4.500 4.500 0 1 0-9 0z", Tint),
            Fill("M8 37l12-18 8.500 12.500 4.500-5.500 7 11z", Light),
        ],
    },
    App {
        name: "paint",
        color: 0x9A600B,
        parts: &[
            Fill(
                "M24 8C15.200 8 8 15.200 8 24s7.200 16 16 16c2.600 0 3.800-1.500 3.800-3.300 0-2.600-2.100-2.700-2.100-5 0-1.900 1.500-3.200 3.500-3.200H34c3.500 0 6-2.700 6-6.200C40 14.800 32.800 8 24 8z",
                Light,
            ),
            Fill(
                "M13 24a3 3 0 1 0 6 0a3 3 0 1 0-6 0zM17 16a3 3 0 1 0 6 0a3 3 0 1 0-6 0zM27 16a3 3 0 1 0 6 0a3 3 0 1 0-6 0z",
                Back,
            ),
        ],
    },
    App {
        name: "mines",
        color: 0x454E5B,
        parts: &[
            Line(
                "M24 8.500v31M8.500 24h31M14.200 14.200l19.6 19.6M33.800 14.200L14.200 33.800",
                3.0,
                Light,
            ),
            Fill(
                "M13.500 24a10.500 10.500 0 1 0 21 0a10.500 10.500 0 1 0-21 0z",
                Light,
            ),
            Fill("M17.500 20.500a3 3 0 1 0 6 0a3 3 0 1 0-6 0z", Back),
        ],
    },
    App {
        name: "snake",
        color: 0x2B7340,
        parts: &[
            Line(
                "M10 35h16a5.500 5.500 0 0 0 0-11h-8a5.500 5.500 0 0 1 0-11h13",
                5.5,
                Light,
            ),
            Fill("M27.500 13a5 5 0 1 0 10 0a5 5 0 1 0-10 0z", Light),
            Fill(
                "M32.500 11.700a1.500 1.500 0 1 0 3 0a1.500 1.500 0 1 0-3 0z",
                Back,
            ),
            Fill(
                "M34 32.500a3.500 3.500 0 1 0 7 0a3.500 3.500 0 1 0-7 0z",
                Spot(0xF2A57C),
            ),
        ],
    },
    App {
        name: "blocks",
        color: 0x40529F,
        parts: &[
            Fill(
                "M9 28h9.500v9.500H9zM19.300 28h9.400v9.500h-9.400zM29.500 28H39v9.500h-9.500zM29.500 17.700H39v9.500h-9.500z",
                Light,
            ),
            Fill("M9 10.500h9.500V20H9zM19.300 10.500h9.400V20h-9.400z", Tint),
        ],
    },
    App {
        name: "help",
        color: 0x1D6A85,
        parts: &[
            Line(
                "M17 17.500a7 7 0 1 1 9.800 6.400c-2 .9-2.8 2.200-2.800 4.300v1.3",
                4.4,
                Light,
            ),
            Fill("M21 37a3 3 0 1 0 6 0a3 3 0 1 0-6 0z", Light),
        ],
    },
    App {
        name: "generic",
        color: 0x6B7785,
        parts: &[Line(
            "M13 12h22a4 4 0 0 1 4 4v16a4 4 0 0 1-4 4H13a4 4 0 0 1-4-4V16a4 4 0 0 1 4-4zM9 19.500h30",
            3.0,
            Light,
        )],
    },
];

fn find(name: &str) -> Option<&'static App> {
    APPS.iter().find(|a| a.name == name)
}

/// The names of the application icons.
pub fn app_icon_names() -> impl ExactSizeIterator<Item = &'static str> {
    APPS.iter().map(|a| a.name)
}

/// The background colour of an application icon, for places that echo it.
/// Unknown names give the colour of the generic icon.
pub fn app_icon_color(name: &str) -> Color {
    let app = find(name).or_else(|| find("generic"));
    Color::hex(app.map_or(0x6B7785, |a| a.color))
}

/// Draws an application icon as the largest square in the middle of `rect`.
///
/// It is meant for sizes from 20 to 96 logical pixels. An unknown name draws
/// the generic icon and returns false.
pub fn draw_app_icon(canvas: &mut Canvas<'_>, name: &str, rect: impl Into<RectF>) -> bool {
    let found = find(name);
    let known = found.is_some();
    let Some(app) = found.or_else(|| find("generic")) else {
        return false;
    };

    let rect: RectF = rect.into();
    let scale = canvas.scale_factor();
    let Some(side) = crate::pixel_side(rect, scale, 4.0, 4096.0) else {
        return known;
    };
    let centre = canvas.to_device(rect.x + rect.w * 0.5, rect.y + rect.h * 0.5);
    let left = libm::floorf(centre.x - side * 0.5 + 0.5);
    let top = libm::floorf(centre.y - side * 0.5 + 0.5);
    let origin = canvas.to_device(0.0, 0.0);
    let logical = |x: f32, y: f32| ((x - origin.x) / scale, (y - origin.y) / scale);

    let back = Color::hex(app.color);
    let square = RectF::new(
        (left - origin.x) / scale,
        (top - origin.y) / scale,
        side / scale,
        side / scale,
    );
    let radius = Radii::all(libm::roundf(side * 0.22) / scale);
    canvas.fill_round_rect(square, radius, back);
    // A faint inner edge keeps dark icons apart from dark surroundings.
    canvas.stroke_round_rect(square, radius, 1.0 / scale, Color::rgba(255, 255, 255, 30));

    let unit = side / GRID;
    for part in app.parts {
        let (data, width, tone) = match *part {
            Fill(data, tone) => (data, None, tone),
            Line(data, width, tone) => (data, Some(width), tone),
        };
        let color = match tone {
            Light => Color::hex(GLYPH),
            Tint => back.mix(Color::hex(GLYPH), 0.55),
            Back => back,
            Spot(rgb) => Color::hex(rgb),
        };
        // Path data is constant and checked by a test.
        let path = Path::from_svg(data).unwrap_or_default();
        // Thin lines must not fade away in small icons.
        let pixels = width.map(|w| (w * unit).max(1.25));
        let placed = Placement::snapped(&path, left, top, unit, pixels.unwrap_or(2.0), GRID)
            .apply(&path, logical);
        match pixels {
            Some(w) => canvas.stroke_path(&placed, &Stroke::round(w / scale), color),
            None => canvas.fill_path(&placed, FillRule::NonZero, color),
        }
    }
    known
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_program_has_an_icon() {
        for name in [
            "terminal",
            "files",
            "textedit",
            "settings",
            "monitor",
            "calculator",
            "clock",
            "viewer",
            "paint",
            "mines",
            "snake",
            "blocks",
            "help",
            "generic",
        ] {
            assert!(find(name).is_some(), "{name}");
        }
    }

    #[test]
    fn glyphs_parse_and_stay_inside_the_square() {
        for app in APPS {
            for part in app.parts {
                let (data, half) = match *part {
                    Fill(data, _) => (data, 0.0),
                    Line(data, w, _) => (data, w / 2.0),
                };
                let path = Path::from_svg(data).unwrap_or_else(|e| panic!("{}: {e}", app.name));
                let b = path
                    .bounds()
                    .unwrap_or_else(|| panic!("{}: empty", app.name));
                assert!(
                    b.x - half >= 4.0
                        && b.y - half >= 4.0
                        && b.right() + half <= 44.0
                        && b.bottom() + half <= 44.0,
                    "{}: {b:?}",
                    app.name
                );
            }
        }
    }

    #[test]
    fn the_glyph_reads_on_its_background() {
        for app in APPS {
            let ratio = Color::hex(GLYPH).contrast(Color::hex(app.color));
            assert!(ratio >= 3.0, "{}: {ratio}", app.name);
        }
    }
}
