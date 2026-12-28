//! Contrast correction of glyph coverage.
//!
//! Screens blend in gamma encoded space. Without correction light text on a
//! dark background looks thinner and greyer than dark text on a light one. The
//! correction is a lookup table applied to the mask, so blending stays simple.

/// Which way the text contrasts with what is behind it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tone {
    /// Coverage is used unchanged. Right for code that blends in linear light.
    Linear,
    /// Dark text on a light background.
    DarkOnLight,
    /// Light text on a dark background.
    LightOnDark,
}

impl Tone {
    /// Guess the tone from the text colour (0xAARRGGBB, premultiplied). Light
    /// colours are taken to sit on a dark background and the other way round.
    pub fn for_color(color: u32) -> Tone {
        let [a, r, g, b] = color.to_be_bytes().map(u32::from);
        if a == 0 {
            return Tone::DarkOnLight;
        }
        // Undo the premultiplication, then weigh by perceived brightness.
        let luma = (r * 54 + g * 183 + b * 19) / 256;
        if luma * 255 / a > 140 {
            Tone::LightOnDark
        } else {
            Tone::DarkOnLight
        }
    }
}

/// One correction curve.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Curve {
    /// Above 1 makes partly covered pixels stronger, below 1 weaker.
    pub gamma: f32,
    /// From 0 to 1, pushes partly covered pixels towards empty or full. This
    /// is what sharpens stems that fall between two pixel columns.
    pub contrast: f32,
}

impl Curve {
    /// No change.
    pub const IDENTITY: Curve = Curve {
        gamma: 1.0,
        contrast: 0.0,
    };

    /// The curve as a table from coverage to corrected coverage. Zero stays
    /// zero, full stays full, and the table never decreases.
    pub fn table(&self) -> [u8; 256] {
        let gamma = if self.gamma.is_finite() {
            self.gamma.clamp(0.25, 4.0)
        } else {
            1.0
        };
        let contrast = if self.contrast.is_finite() {
            self.contrast.clamp(0.0, 1.0)
        } else {
            0.0
        };
        core::array::from_fn(|i| {
            let v = libm::powf(i as f32 / 255.0, 1.0 / gamma);
            let s = v * v * (3.0 - 2.0 * v);
            let v = v + contrast * (s - v);
            (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
        })
    }
}

/// The curves used for the two tones.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextGamma {
    /// Applied for [`Tone::DarkOnLight`].
    pub dark_on_light: Curve,
    /// Applied for [`Tone::LightOnDark`].
    pub light_on_dark: Curve,
}

impl Default for TextGamma {
    /// Values chosen for an ordinary desktop screen.
    fn default() -> TextGamma {
        TextGamma {
            dark_on_light: Curve {
                gamma: 1.0,
                contrast: 0.3,
            },
            light_on_dark: Curve {
                gamma: 1.3,
                contrast: 0.3,
            },
        }
    }
}
