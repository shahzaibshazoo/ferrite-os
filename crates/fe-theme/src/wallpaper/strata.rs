//! Layered bands, like a polished cut through sediment.

use super::{Frame, Rgb, Shade, WallpaperColors, mix, rgb, smooth};
use alloc::vec::Vec;

/// Top of each band at the middle of the screen, in frame units.
const TOPS: [f32; 9] = [
    -170.0, -88.0, -30.0, 42.0, 104.0, 190.0, 252.0, 338.0, 420.0,
];
const BANDS: usize = TOPS.len();

/// Height and slope of one boundary in one pixel column.
#[derive(Clone, Copy, Default)]
struct Edge {
    y: f32,
    /// How much longer a vertical distance is than the true one.
    stretch: f32,
}

pub(super) struct Scene {
    frame: Frame,
    edges: Vec<[Edge; BANDS]>,
    sky_top: Rgb,
    ground: Rgb,
    fills: [Rgb; BANDS],
    rim: Rgb,
    hair: Rgb,
    shade: Rgb,
    accent: Rgb,
    copper: Rgb,
    strength: f32,
}

impl Scene {
    pub fn new(frame: &Frame, c: &WallpaperColors) -> Scene {
        let (ground, ink) = (rgb(c.base), rgb(c.ink));
        let white = [255.0; 3];
        let black = [0.0; 3];

        let fills = core::array::from_fn(|i| {
            let depth = (i + 1) as f32 / BANDS as f32;
            // Neighbouring bands differ a little more than the trend.
            let step = if i % 2 == 0 { 0.0 } else { 0.012 };
            if c.dark {
                mix(ground, ink, 0.012 + 0.062 * depth - step)
            } else {
                mix(ground, ink, 0.008 + 0.095 * depth - step)
            }
        });

        let edges = (0..frame.width)
            .map(|x| {
                let (u, _) = frame.at(x, 0);
                core::array::from_fn(|i| {
                    let k = i as f32;
                    // Two long waves. Their phases drift from band to band, so
                    // the bands swell and thin without ever crossing.
                    let (a1, f1, p1) = (30.0 + 2.5 * k, 0.0036, 0.9 + 0.27 * k);
                    let (a2, f2, p2) = (9.0 + 0.6 * k, 0.0097, 4.0 - 0.36 * k);
                    let y = TOPS[i] - 0.045 * u
                        + a1 * libm::sinf(u * f1 + p1)
                        + a2 * libm::sinf(u * f2 + p2);
                    let slope = -0.045
                        + a1 * f1 * libm::cosf(u * f1 + p1)
                        + a2 * f2 * libm::cosf(u * f2 + p2);
                    Edge {
                        y,
                        stretch: 1.0 / libm::sqrtf(1.0 + slope * slope),
                    }
                })
            })
            .collect();

        Scene {
            frame: *frame,
            edges,
            sky_top: if c.dark {
                mix(ground, black, 0.18)
            } else {
                mix(ground, white, 0.42)
            },
            ground,
            fills,
            rim: if c.dark {
                mix(ground, ink, 0.17)
            } else {
                mix(ground, white, 0.80)
            },
            hair: if c.dark {
                mix(ground, ink, 0.12)
            } else {
                mix(ground, ink, 0.16)
            },
            shade: if c.dark { black } else { ink },
            accent: mix(ground, rgb(c.accent), if c.dark { 0.50 } else { 0.58 }),
            copper: mix(ground, rgb(c.copper), if c.dark { 0.62 } else { 0.70 }),
            strength: c.strength,
        }
    }
}

impl Shade for Scene {
    fn shade(&self, x: usize, _u: f32, v: f32) -> Rgb {
        let Some(edges) = self.edges.get(x) else {
            return self.ground;
        };
        let mut color = mix(self.sky_top, self.ground, smooth(-450.0, -100.0, v));

        for (i, edge) in edges.iter().enumerate() {
            // Positive below the boundary.
            let below = (v - edge.y) * edge.stretch;
            // The band above throws a short soft shadow, which lifts each
            // layer off the one behind it.
            if below <= 0.0 {
                if below > -26.0 {
                    let near = 1.0 + below / 26.0;
                    color = mix(color, self.shade, near * near * 0.085);
                }
            } else {
                let cover = self.frame.fill(below);
                let mut fill = self.fills[i];
                // Fine lamination in some layers, fading with depth.
                if i % 3 != 1 {
                    let thickness = edges.get(i + 1).map_or(120.0, |n| (n.y - edge.y).max(1.0));
                    let lines = if i % 3 == 0 { 4.0 } else { 7.0 };
                    let pitch = thickness / lines;
                    let n = libm::floorf(below / edge.stretch / pitch + 0.5);
                    if n >= 1.0 && n < lines {
                        let distance = (below - n * pitch * edge.stretch).abs();
                        let fade = 1.0 - n / lines;
                        fill = mix(fill, self.hair, self.frame.line(distance, 1.0) * fade * 0.6);
                    }
                }
                color = mix(color, fill, cover);
            }
            let (ink, width) = match i {
                3 => (self.copper, 2.0),
                6 => (self.accent, 1.3),
                _ => (self.rim, 1.2),
            };
            color = mix(color, ink, self.frame.line(below.abs(), width));
        }

        mix(self.ground, color, self.strength)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bands_never_cross() {
        for (w, h) in [(1920, 1080), (1024, 600), (3440, 1440), (600, 1024)] {
            let frame = Frame::new(w, h);
            let scene = Scene::new(&frame, &WallpaperColors::dark());
            for column in &scene.edges {
                for pair in column.windows(2) {
                    assert!(pair[1].y > pair[0].y + 6.0, "{w}x{h}");
                }
            }
        }
    }
}
