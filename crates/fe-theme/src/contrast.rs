//! Keeping text readable.

use fe_gfx::Color;

/// Moves `color` towards white or black until it reaches a contrast of at
/// least `min` against every colour in `backgrounds`.
///
/// The direction is the one that leads away from the backgrounds. A colour
/// that is already readable is returned unchanged. When even white or black is
/// not enough, the result is that extreme.
pub fn readable_on(color: Color, backgrounds: &[Color], min: f32) -> Color {
    let passes = |c: Color| backgrounds.iter().all(|&b| c.contrast(b) >= min);
    if passes(color) {
        return color;
    }
    // The luminance at which black and white contrast equally is about 0.18.
    let sum: f32 = backgrounds.iter().map(|b| b.luminance()).sum();
    let towards = if sum / (backgrounds.len().max(1) as f32) < 0.18 {
        Color::WHITE
    } else {
        Color::BLACK
    };
    let mut out = color;
    for step in 1..=50 {
        out = color.mix(towards, step as f32 / 50.0);
        if passes(out) {
            break;
        }
    }
    out
}

/// Black or white, or a deep or pale tint of `fill`, whichever reads best as
/// text on a solid `fill`.
pub fn text_on(fill: Color) -> Color {
    let pale = Color::WHITE;
    let deep = fill.darken(0.88);
    if pale.contrast(fill) >= deep.contrast(fill) {
        pale
    } else {
        deep
    }
}
