//! Colours with straight (not premultiplied) alpha.

use crate::pixel;
use core::fmt;

/// An sRGB colour with straight alpha.
///
/// Surfaces store premultiplied pixels. [`Color::premultiplied`] converts to
/// that form and [`Color::from_premultiplied`] converts back.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Color {
    /// Red.
    pub r: u8,
    /// Green.
    pub g: u8,
    /// Blue.
    pub b: u8,
    /// Opacity, 0 transparent and 255 opaque.
    pub a: u8,
}

fn unit(t: f32) -> u32 {
    // NaN ends up as zero.
    (t.clamp(0.0, 1.0) * 255.0 + 0.5) as u32
}

impl Color {
    /// Fully transparent.
    pub const TRANSPARENT: Color = Color::rgba(0, 0, 0, 0);
    /// Opaque black.
    pub const BLACK: Color = Color::rgb(0, 0, 0);
    /// Opaque white.
    pub const WHITE: Color = Color::rgb(255, 255, 255);

    /// An opaque colour.
    pub const fn rgb(r: u8, g: u8, b: u8) -> Color {
        Color { r, g, b, a: 255 }
    }

    /// A colour with alpha.
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color {
        Color { r, g, b, a }
    }

    /// An opaque colour from `0xRRGGBB`, for use in constant tables.
    pub const fn hex(rgb: u32) -> Color {
        Color::rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
    }

    /// Reads `RGB`, `RGBA`, `RRGGBB` or `RRGGBBAA`, with or without a leading
    /// `#`. Returns `None` for anything else.
    pub fn from_hex(text: &str) -> Option<Color> {
        let text = text.trim();
        let digits = text.strip_prefix('#').unwrap_or(text).as_bytes();
        let mut v = [0u8; 8];
        if !matches!(digits.len(), 3 | 4 | 6 | 8) {
            return None;
        }
        for (slot, &c) in v.iter_mut().zip(digits) {
            *slot = char::from(c).to_digit(16)? as u8;
        }
        let short = digits.len() < 6;
        let byte = |i: usize| {
            if short {
                v[i] * 17
            } else {
                v[2 * i] * 16 + v[2 * i + 1]
            }
        };
        let alpha = matches!(digits.len(), 4 | 8);
        Some(Color::rgba(
            byte(0),
            byte(1),
            byte(2),
            if alpha { byte(3) } else { 255 },
        ))
    }

    /// The same colour with another alpha.
    pub const fn with_alpha(self, a: u8) -> Color {
        Color { a, ..self }
    }

    /// Multiplies the alpha by `opacity`, which is limited to 0 to 1.
    pub fn fade(self, opacity: f32) -> Color {
        self.with_alpha(pixel::mul_div_255(u32::from(self.a), unit(opacity)) as u8)
    }

    /// The premultiplied pixel `0xAARRGGBB`.
    pub const fn premultiplied(self) -> u32 {
        pixel::premultiply(self.r, self.g, self.b, self.a)
    }

    /// The colour of a premultiplied pixel. A transparent pixel gives
    /// [`Color::TRANSPARENT`].
    pub fn from_premultiplied(p: u32) -> Color {
        let (r, g, b, a) = pixel::unpremultiply(p);
        Color::rgba(r, g, b, a)
    }

    /// Interpolates towards `other`. 0 gives `self`, 1 gives `other`. Colours
    /// are weighted by their alpha, so fading to a transparent colour does not
    /// shift the hue.
    pub fn mix(self, other: Color, t: f32) -> Color {
        match unit(t) {
            0 => self,
            255 => other,
            t => Color::from_premultiplied(pixel::lerp(
                self.premultiplied(),
                other.premultiplied(),
                t,
            )),
        }
    }

    /// Moves towards white by `t` (0 to 1) and keeps the alpha.
    pub fn lighten(self, t: f32) -> Color {
        self.with_alpha(255).mix(Color::WHITE, t).with_alpha(self.a)
    }

    /// Moves towards black by `t` (0 to 1) and keeps the alpha.
    pub fn darken(self, t: f32) -> Color {
        self.with_alpha(255).mix(Color::BLACK, t).with_alpha(self.a)
    }

    /// The opaque colour seen when `self` is painted over an opaque `backdrop`.
    pub fn over(self, backdrop: Color) -> Color {
        let p = pixel::over(
            self.premultiplied(),
            backdrop.with_alpha(255).premultiplied(),
        );
        Color::from_premultiplied(p)
    }

    /// Relative luminance as defined by WCAG 2, from 0 to 1. Alpha is ignored.
    pub fn luminance(self) -> f32 {
        fn linear(c: u8) -> f32 {
            let c = f32::from(c) / 255.0;
            if c <= 0.04045 {
                c / 12.92
            } else {
                libm::powf((c + 0.055) / 1.055, 2.4)
            }
        }
        0.2126 * linear(self.r) + 0.7152 * linear(self.g) + 0.0722 * linear(self.b)
    }

    /// WCAG contrast ratio of two colours, from 1 to 21. Alpha is ignored, so
    /// flatten translucent colours with [`Color::over`] first.
    pub fn contrast(self, other: Color) -> f32 {
        let (a, b) = (self.luminance(), other.luminance());
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }
}

impl fmt::Display for Color {
    /// `#RRGGBB`, followed by the alpha when the colour is not opaque.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{:02X}{:02X}{:02X}", self.r, self.g, self.b)?;
        if self.a != 255 {
            write!(f, "{:02X}", self.a)?;
        }
        Ok(())
    }
}
