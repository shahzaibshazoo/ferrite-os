//! Keeping text readable.

use fe_gfx::Color;

/// Moves `color` towards white or black until it reaches a contrast of at
/// least `min` against every colour in `backgrounds`.
///
/// The direction is the one that leads away from the backgrounds. A colour
/// that is already readable is returned unchanged. When even white or black is
/// not enough, the result is that extreme.
pub fn readable_on(color: Color, backgrounds: &[Color], min: f32) -> Color {
    if min.is_nan() || backgrounds.is_empty() {
        return color;
    }
    let worst = |c: Color| {
        backgrounds
            .iter()
            .map(|&b| c.contrast(b))
            .fold(f32::INFINITY, f32::min)
    };
    if worst(color) >= min {
        return color;
    }
    let towards = if worst(Color::WHITE) >= worst(Color::BLACK) {
        Color::WHITE
    } else {
        Color::BLACK
    };
    let mut out = color;
    for step in 1..=50 {
        out = color.mix(towards, step as f32 / 50.0);
        if worst(out) >= min {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nan_min_returns_color_unchanged() {
        let c = Color::hex(0x336699);
        assert_eq!(readable_on(c, &[Color::BLACK], f32::NAN), c);
    }

    #[test]
    fn picks_extreme_that_maximizes_worst_case_contrast() {
        // Two very light backgrounds and one very dark background: mean luminance is
        // above 0.18 (would pick BLACK), yet BLACK has 1:1 contrast against BLACK.
        // Wait: test asymmetric pair where WHITE beats BLACK on worst-case contrast.
        let bgs = [
            Color::hex(0x000000),
            Color::hex(0x666666),
            Color::hex(0x707070),
        ];
        let out = readable_on(Color::hex(0x444444), &bgs, 21.0);
        let min_of = |c: Color| {
            bgs.iter()
                .map(|&b| c.contrast(b))
                .fold(f32::INFINITY, f32::min)
        };
        assert!(min_of(out) >= min_of(Color::BLACK));
        assert!(min_of(out) >= min_of(Color::WHITE) - 1e-4);
    }
}
