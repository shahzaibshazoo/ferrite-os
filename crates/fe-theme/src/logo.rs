//! The logo: a thick ring seen at an angle with one wire passing through it,
//! and the word mark.
//!
//! The wire comes from behind the ring at the lower left, shows through the
//! hole and passes in front at the upper right.

use crate::theme::Theme;
use fe_gfx::{BlendMode, Canvas, Cap, Color, FillRule, Join, Path, RectF, Stroke, Surface};

/// The two colours of the mark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LogoColors {
    /// The ferrite ring.
    pub ring: Color,
    /// The wire.
    pub wire: Color,
}

impl LogoColors {
    /// The usual colours of a theme: a ring in the text colour and a copper
    /// wire.
    pub fn from_theme(theme: &Theme) -> LogoColors {
        LogoColors {
            ring: theme.colors.text,
            wire: theme.colors.copper,
        }
    }

    /// Both parts in one colour, for printing and for marks on colour.
    pub const fn mono(color: Color) -> LogoColors {
        LogoColors {
            ring: color,
            wire: color,
        }
    }
}

/// How the mark is drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LogoStyle {
    /// A solid ring.
    #[default]
    Flat,
    /// The ring as two lines.
    Outline,
}

/// The mark is designed in a square of this many units.
const GRID: f32 = 64.0;
/// Semi axes of the outside and of the hole: across the wire and along it.
const OUTER: (f32, f32) = (25.0, 19.5);
const HOLE: (f32, f32) = (13.0, 8.5);
/// Largest mark in pixels, to bound the memory of the work surface.
const MAX_PIXELS: f32 = 2048.0;

const DIAGONAL: f32 = core::f32::consts::FRAC_1_SQRT_2;

/// A point `along` the wire and `across` it from the middle of the mark. The
/// wire runs from the lower left to the upper right.
fn at(across: f32, along: f32) -> (f32, f32) {
    let half = GRID / 2.0;
    (
        half + (across + along) * DIAGONAL,
        half + (across - along) * DIAGONAL,
    )
}

fn wire(from: f32, to: f32) -> Path {
    let mut path = Path::new();
    let (a, b) = (at(0.0, from), at(0.0, to));
    path.move_to(a.0, a.1);
    path.line_to(b.0, b.1);
    path
}

fn ellipse(path: &mut Path, (across, along): (f32, f32)) {
    // Arcs with a rotation give a smooth tilted ellipse.
    let (a, b) = (at(across, 0.0), at(-across, 0.0));
    path.move_to(a.0, a.1);
    path.arc_to(across, along, 45.0, false, true, b.0, b.1);
    path.arc_to(across, along, 45.0, false, true, a.0, a.1);
    path.close();
}

/// Draws the mark into a transparent square of `side` pixels.
fn render(side: i32, style: LogoStyle, colors: LogoColors) -> Surface<'static> {
    let mut surface = Surface::new(side, side);
    let unit = side as f32 / GRID;
    let mut canvas = surface.canvas();
    canvas.scale(unit);

    // Widths in grid units, but never thinner than can be seen.
    let at_least = |units: f32, pixels: f32| units.max(pixels / unit);
    let wire_width = at_least(5.0, 1.5);
    let gap = at_least(2.2, 1.0);
    let line = at_least(3.0, 1.2);

    let mut outer = Path::new();
    ellipse(&mut outer, OUTER);
    let mut hole = Path::new();
    ellipse(&mut hole, HOLE);
    let mut ring = Path::new();
    ellipse(&mut ring, OUTER);
    ellipse(&mut ring, HOLE);

    let round = Stroke::round(wire_width);
    // The part behind.
    canvas.stroke_path(&wire(-37.0, 0.0), &round, colors.wire);

    // Break the wire where it goes behind the ring.
    canvas.set_blend(BlendMode::Copy);
    let knife = Stroke::new(gap * 2.0);
    match style {
        LogoStyle::Flat => {
            canvas.stroke_path(&outer, &knife, Color::TRANSPARENT);
            canvas.stroke_path(&hole, &knife, Color::TRANSPARENT);
            canvas.set_blend(BlendMode::SourceOver);
            canvas.fill_path(&ring, FillRule::EvenOdd, colors.ring);
        }
        LogoStyle::Outline => {
            canvas.fill_path(&ring, FillRule::EvenOdd, Color::TRANSPARENT);
            canvas.stroke_path(&outer, &knife, Color::TRANSPARENT);
            canvas.stroke_path(&hole, &knife, Color::TRANSPARENT);
            canvas.set_blend(BlendMode::SourceOver);
            let pen = Stroke::new(line).join(Join::Round);
            canvas.stroke_path(&outer, &pen, colors.ring);
            canvas.stroke_path(&hole, &pen, colors.ring);
        }
    }

    // Cut the ring open where the wire passes in front, then lay the wire.
    canvas.set_blend(BlendMode::Copy);
    let slot = Stroke::new(wire_width + gap * 2.0).cap(Cap::Butt);
    let reach = if style == LogoStyle::Flat {
        0.0
    } else {
        line / 2.0
    };
    canvas.stroke_path(
        &wire(HOLE.1 - reach - 0.5, OUTER.1 + reach + 0.5),
        &slot,
        Color::TRANSPARENT,
    );
    canvas.set_blend(BlendMode::SourceOver);
    canvas.stroke_path(&wire(0.0, 37.0), &round, colors.wire);
    surface
}

/// Draws the mark as large as fits in the middle of `rect`.
pub fn draw_logo(
    canvas: &mut Canvas<'_>,
    rect: impl Into<RectF>,
    style: LogoStyle,
    colors: LogoColors,
) {
    let rect: RectF = rect.into();
    let scale = canvas.scale_factor();
    let Some(side) = crate::pixel_side(rect, scale, 4.0, MAX_PIXELS) else {
        return;
    };
    let surface = render(side as i32, style, colors);
    let centre = canvas.to_device(rect.x + rect.w * 0.5, rect.y + rect.h * 0.5);
    let origin = canvas.to_device(0.0, 0.0);
    canvas.blit(
        &surface.image(),
        (libm::floorf(centre.x - side * 0.5 + 0.5) - origin.x) / scale,
        (libm::floorf(centre.y - side * 0.5 + 0.5) - origin.y) / scale,
    );
}

/// Width of the word mark for a capital height of 20.
const WORD_WIDTH: f32 = 83.3;
/// Capital height of the word mark design.
const WORD_CAP: f32 = 20.0;

/// The letters "Ferrite", built on a capital height of 20 with strokes of 3.
/// Returns the areas to fill and the lines to stroke.
fn word() -> (Path, Path) {
    let mut fill = Path::new();
    let mut line = Path::new();
    let bar = |path: &mut Path, x: f32, y: f32, w: f32, h: f32| {
        path.rect(RectF::new(x, y, w, h));
    };
    let e = |line: &mut Path, x: f32| {
        let (cx, cy, r) = (x + 7.25, 12.75, 5.75);
        line.move_to(cx - r, cy);
        line.line_to(cx + r, cy);
        // Round the top and end at the lower right.
        line.arc(cx, cy, r, 0.0, -315f32.to_radians());
    };
    let r = |fill: &mut Path, line: &mut Path, x: f32| {
        bar(fill, x, 5.5, 3.0, 14.5);
        line.move_to(x + 1.5, 12.5);
        line.arc(x + 7.0, 12.5, 5.5, 180f32.to_radians(), 98f32.to_radians());
    };

    // F
    bar(&mut fill, 0.0, 0.0, 3.0, 20.0);
    bar(&mut fill, 3.0, 0.0, 8.5, 3.0);
    bar(&mut fill, 3.0, 8.6, 7.5, 3.0);
    e(&mut line, 13.8);
    r(&mut fill, &mut line, 31.3);
    r(&mut fill, &mut line, 41.8);
    // i
    bar(&mut fill, 52.8, 5.5, 3.0, 14.5);
    fill.circle(54.3, 1.7, 1.9);
    // t
    line.move_to(61.6, 1.5);
    line.line_to(61.6, 15.0);
    line.arc(65.1, 15.0, 3.5, 180f32.to_radians(), -90f32.to_radians());
    line.line_to(66.8, 18.5);
    bar(&mut fill, 58.1, 5.5, 9.2, 3.0);
    e(&mut line, 68.8);
    (fill, line)
}

/// The width of the word mark whose capitals are `cap_height` high.
pub fn wordmark_width(cap_height: f32) -> f32 {
    if !cap_height.is_finite() || cap_height <= 0.0 {
        return 0.0;
    }
    cap_height * WORD_WIDTH / WORD_CAP
}

/// Draws the word "Ferrite" with the top left corner of the F at `x`, `y`.
/// The letters are part of the logo and need no font.
pub fn draw_wordmark(canvas: &mut Canvas<'_>, x: f32, y: f32, cap_height: f32, color: Color) {
    if !x.is_finite() || !y.is_finite() || !cap_height.is_finite() || cap_height <= 0.0 {
        return;
    }
    // Start on a whole pixel and make the capitals a whole number of pixels
    // high, so that the stems and bars are sharp.
    let scale = canvas.scale_factor();
    if !scale.is_finite() || scale <= 0.0 {
        return;
    }
    let pixels = libm::roundf(cap_height * scale).max(5.0);
    let corner = canvas.to_device(x, y);
    let origin = canvas.to_device(0.0, 0.0);
    canvas.save();
    canvas.translate(
        (libm::floorf(corner.x + 0.5) - origin.x) / scale,
        (libm::floorf(corner.y + 0.5) - origin.y) / scale,
    );
    canvas.scale(pixels / scale / WORD_CAP);
    let (fill, line) = word();
    canvas.fill_path(&fill, FillRule::NonZero, color);
    canvas.stroke_path(&line, &Stroke::new(3.0).join(Join::Round), color);
    canvas.restore();
}

/// Size of the mark and space after it, in capital heights.
const MARK: f32 = 2.1;
const SPACE: f32 = 0.55;

/// Draws the mark with the word mark beside it, as large as fits in the middle
/// of `rect`. The height of the result is that of the mark.
pub fn draw_logo_lockup(
    canvas: &mut Canvas<'_>,
    rect: impl Into<RectF>,
    style: LogoStyle,
    colors: LogoColors,
    text: Color,
) {
    let rect: RectF = rect.into();
    if !rect.x.is_finite()
        || !rect.y.is_finite()
        || !rect.w.is_finite()
        || !rect.h.is_finite()
        || rect.w <= 0.0
        || rect.h <= 0.0
    {
        return;
    }
    let per_cap = MARK + SPACE + WORD_WIDTH / WORD_CAP;
    let cap = (rect.w / per_cap).min(rect.h / MARK);
    if !cap.is_finite() || cap <= 0.0 {
        return;
    }
    let x = rect.x + (rect.w - cap * per_cap) / 2.0;
    let y = rect.y + (rect.h - cap * MARK) / 2.0;
    draw_logo(
        canvas,
        RectF::new(x, y, cap * MARK, cap * MARK),
        style,
        colors,
    );
    draw_wordmark(
        canvas,
        x + cap * (MARK + SPACE),
        y + cap * (MARK - 1.0) / 2.0,
        cap,
        text,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alpha(s: &Surface<'_>, unit: (f32, f32)) -> u32 {
        let k = s.width() as f32 / GRID;
        s.get((unit.0 * k) as i32, (unit.1 * k) as i32).unwrap_or(0) >> 24
    }

    #[test]
    fn non_finite_inputs_do_not_draw_or_panic() {
        assert_eq!(wordmark_width(f32::NAN), 0.0);
        assert_eq!(wordmark_width(f32::INFINITY), 0.0);
        assert_eq!(wordmark_width(-10.0), 0.0);
        let mut surface = Surface::new(32, 32);
        let mut canvas = Canvas::new(&mut surface);
        let colors = LogoColors {
            ring: Color::hex(0x0000FF),
            wire: Color::hex(0xFF0000),
        };
        draw_wordmark(&mut canvas, f32::NAN, 0.0, 12.0, Color::BLACK);
        draw_wordmark(&mut canvas, 0.0, 0.0, f32::INFINITY, Color::BLACK);
        draw_logo_lockup(
            &mut canvas,
            RectF::new(0.0, 0.0, f32::NAN, 32.0),
            LogoStyle::Flat,
            colors,
            Color::BLACK,
        );
        draw_logo_lockup(
            &mut canvas,
            RectF::new(0.0, 0.0, f32::INFINITY, 32.0),
            LogoStyle::Flat,
            colors,
            Color::BLACK,
        );
        assert!(surface.pixels().iter().all(|&p| p == 0));
    }

    #[test]
    fn the_wire_goes_under_and_over_the_ring() {
        let colors = LogoColors {
            ring: Color::hex(0x0000FF),
            wire: Color::hex(0xFF0000),
        };
        let s = render(128, LogoStyle::Flat, colors);
        let pixel = |p: (f32, f32)| {
            let k = s.width() as f32 / GRID;
            s.get((p.0 * k) as i32, (p.1 * k) as i32).unwrap_or(0)
        };
        let middle = (OUTER.1 + HOLE.1) / 2.0;
        // Lower left: the ring hides the wire. Upper right: the wire is on top.
        assert_eq!(pixel(at(0.0, -middle)), 0xFF00_00FF);
        assert_eq!(pixel(at(0.0, middle)), 0xFFFF_0000);
        // It shows in the hole, and beside the upper part there is a gap.
        assert_eq!(pixel(at(0.0, 0.0)), 0xFFFF_0000);
        assert_eq!(alpha(&s, at(3.6, middle)), 0);
        // The ring is there beside the wire, the hole is open.
        assert_eq!(pixel(at(18.0, 0.0)), 0xFF00_00FF);
        assert_eq!(alpha(&s, at(9.0, 0.0)), 0);
    }

    #[test]
    fn the_outline_is_hollow() {
        let s = render(128, LogoStyle::Outline, LogoColors::mono(Color::BLACK));
        assert_eq!(alpha(&s, at(19.0, 0.0)), 0);
        assert!(alpha(&s, at(OUTER.0, 0.0)) > 200);
    }

    #[test]
    fn the_word_fits_its_width() {
        let (fill, line) = word();
        let (a, b) = (fill.bounds().unwrap(), line.bounds().unwrap());
        assert!(a.x >= 0.0 && a.right() <= WORD_WIDTH + 0.01);
        assert!(b.right() + 1.5 <= WORD_WIDTH + 1.0, "{b:?}");
        assert!(b.bottom() + 1.5 <= WORD_CAP + 0.3);
    }

    #[test]
    fn absurd_sizes_do_nothing() {
        let mut s = Surface::new(32, 32);
        let mut c = s.canvas();
        let colors = LogoColors::mono(Color::WHITE);
        for size in [0.0, -5.0, f32::NAN] {
            draw_logo(
                &mut c,
                RectF::new(0.0, 0.0, size, size),
                LogoStyle::Flat,
                colors,
            );
            draw_wordmark(&mut c, 0.0, 0.0, size, Color::WHITE);
        }
        draw_logo_lockup(
            &mut c,
            RectF::new(0.0, 0.0, 0.0, 9.0),
            LogoStyle::Flat,
            colors,
            Color::WHITE,
        );
        assert!(s.pixels().iter().all(|&p| p == 0));
    }
}
