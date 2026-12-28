//! Magnetic domains: the labyrinth seen in thin garnet films.
//!
//! The pattern grows from noise on a coarse grid. Each step sharpens one
//! wavelength (the difference of two blurs) and saturates the result, as the
//! magnetisation does. The finished field is smooth, so it is read at any
//! resolution with a cubic filter and its zero line is drawn as the wall
//! between domains.

use super::{Frame, Rgb, Shade, WallpaperColors, length, mix, rgb, smooth};
use alloc::vec::Vec;

/// Distance between grid points in frame units. A stripe period is about nine
/// of them.
const CELL: f32 = 10.0;
/// Steps of the growth.
const STEPS: usize = 36;
/// Larger grids are not needed for any screen shape.
const MAX_SIDE: usize = 512;

struct Grid {
    width: usize,
    height: usize,
    data: Vec<f32>,
}

impl Grid {
    fn at(&self, x: isize, y: isize) -> f32 {
        let x = x.clamp(0, self.width as isize - 1) as usize;
        let y = y.clamp(0, self.height as isize - 1) as usize;
        self.data[y * self.width + x]
    }

    /// A Gaussian blur of the given sigma, in grid points.
    fn blurred(&self, sigma: f32) -> Grid {
        const REACH: isize = 6;
        let mut kernel = [0.0f32; 2 * REACH as usize + 1];
        for (i, k) in kernel.iter_mut().enumerate() {
            let d = i as f32 - REACH as f32;
            *k = libm::expf(-d * d / (2.0 * sigma * sigma));
        }
        let sum: f32 = kernel.iter().sum();
        let pass = |from: &Grid, dx: isize, dy: isize| Grid {
            width: from.width,
            height: from.height,
            data: (0..from.data.len())
                .map(|i| {
                    let (x, y) = ((i % from.width) as isize, (i / from.width) as isize);
                    let mut total = 0.0;
                    for (k, weight) in kernel.iter().enumerate() {
                        let o = k as isize - REACH;
                        total += weight * from.at(x + o * dx, y + o * dy);
                    }
                    total / sum
                })
                .collect(),
        };
        pass(&pass(self, 1, 0), 0, 1)
    }

    fn band(&self) -> Grid {
        let narrow = self.blurred(1.45);
        let wide = self.blurred(2.5);
        Grid {
            width: self.width,
            height: self.height,
            data: narrow
                .data
                .iter()
                .zip(&wide.data)
                .map(|(a, b)| a - b)
                .collect(),
        }
    }
}

/// Small fixed generator, the pattern must be the same every time.
struct Random(u32);

impl Random {
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        (self.0 >> 8) as f32 / (1u32 << 24) as f32 - 0.5
    }
}

fn grow(width: usize, height: usize) -> Grid {
    let mut random = Random(0x0FE2_217E);
    let mut field = Grid {
        width,
        height,
        data: (0..width * height).map(|_| random.next()).collect(),
    };
    // Towards the right edge stripes start out aligned, as under a field, and
    // the labyrinth there runs in long parallel lines.
    for y in 0..height {
        for x in 0..width {
            let weight = smooth(0.55, 0.95, x as f32 / width as f32);
            let phase = (x as f32 * 0.42 + y as f32 * 0.91) * core::f32::consts::TAU / 9.0;
            field.data[y * width + x] += 0.55 * weight * libm::sinf(phase);
        }
    }
    for _ in 0..STEPS {
        let mut next = field.band();
        let peak = next.data.iter().fold(1.0e-6f32, |m, v| m.max(v.abs()));
        for v in &mut next.data {
            *v = libm::tanhf(*v * 5.0 / peak);
        }
        field = next;
    }
    // One gentle blur gives smooth slopes across the walls.
    field.blurred(1.3)
}

pub(super) struct Scene {
    frame: Frame,
    field: Grid,
    ground: Rgb,
    domain: Rgb,
    wall: Rgb,
    inner: Rgb,
    accent: Rgb,
    strength: f32,
}

impl Scene {
    pub fn new(frame: &Frame, c: &WallpaperColors) -> Scene {
        let (half_w, half_h) = frame.half_extent();
        let side = |half: f32| (libm::ceilf(2.0 * half / CELL) as usize + 4).min(MAX_SIDE);
        let (ground, ink) = (rgb(c.base), rgb(c.ink));
        let white = [255.0; 3];
        let accent = rgb(c.accent);
        let (domain, wall, inner) = if c.dark {
            (
                mix(ground, ink, 0.045),
                mix(ground, ink, 0.185),
                mix(ground, ink, 0.09),
            )
        } else {
            (
                mix(ground, white, 0.34),
                mix(ground, ink, 0.17),
                mix(ground, ink, 0.07),
            )
        };
        Scene {
            frame: *frame,
            field: grow(side(half_w), side(half_h)),
            ground,
            domain,
            wall,
            inner,
            accent: mix(ground, accent, if c.dark { 0.40 } else { 0.42 }),
            strength: c.strength,
        }
    }

    /// Value and slope of the field at a grid position (Catmull-Rom).
    fn sample(&self, gx: f32, gy: f32) -> (f32, f32, f32) {
        let (ix, iy) = (libm::floorf(gx), libm::floorf(gy));
        let weights = |t: f32| {
            let (t2, t3) = (t * t, t * t * t);
            (
                [
                    -0.5 * t3 + t2 - 0.5 * t,
                    1.5 * t3 - 2.5 * t2 + 1.0,
                    -1.5 * t3 + 2.0 * t2 + 0.5 * t,
                    0.5 * t3 - 0.5 * t2,
                ],
                [
                    -1.5 * t2 + 2.0 * t - 0.5,
                    4.5 * t2 - 5.0 * t,
                    -4.5 * t2 + 4.0 * t + 0.5,
                    1.5 * t2 - t,
                ],
            )
        };
        let (wx, dx) = weights(gx - ix);
        let (wy, dy) = weights(gy - iy);
        let (mut value, mut slope_x, mut slope_y) = (0.0, 0.0, 0.0);
        for j in 0..4 {
            let (mut row, mut row_slope) = (0.0, 0.0);
            for i in 0..4 {
                let v = self
                    .field
                    .at(ix as isize + i as isize - 1, iy as isize + j as isize - 1);
                row += wx[i] * v;
                row_slope += dx[i] * v;
            }
            value += wy[j] * row;
            slope_x += wy[j] * row_slope;
            slope_y += dy[j] * row;
        }
        (value, slope_x, slope_y)
    }
}

impl Shade for Scene {
    fn shade(&self, _x: usize, u: f32, v: f32) -> Rgb {
        let gx = u / CELL + self.field.width as f32 / 2.0;
        let gy = v / CELL + self.field.height as f32 / 2.0;
        let (value, sx, sy) = self.sample(gx, gy);
        // Change of the field per frame unit.
        let steep = (length(sx, sy) / CELL).max(1.0e-4);
        // Distance from the wall, positive inside the raised domains.
        let inside = value / steep;

        // The pattern is strongest at the right and lower edge.
        let (fu, fv) = ((u - 560.0) / 1250.0, (v - 260.0) / 800.0);
        let focus = 0.34 + 0.66 * smooth(1.25, 0.1, length(fu, fv));

        let mut color = mix(self.ground, self.domain, self.frame.fill(inside));
        // A second fine line follows the wall inside each raised domain.
        let second = (value - 0.34) / steep;
        color = mix(color, self.inner, self.frame.line(second.abs(), 1.0));
        // The walls pick up the accent towards the lower right corner.
        let tint = smooth(0.75, 0.05, length((u - 640.0) / 760.0, (v - 360.0) / 520.0));
        let wall = mix(self.wall, self.accent, tint);
        color = mix(color, wall, self.frame.line(inside.abs(), 1.4));

        mix(self.ground, color, focus * self.strength)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_growth_gives_two_kinds_of_domains_in_balance() {
        let field = grow(96, 64);
        let positive = field.data.iter().filter(|&&v| v > 0.0).count();
        let share = positive as f32 / field.data.len() as f32;
        assert!((0.38..0.62).contains(&share), "{share}");
        // Stripes, not blobs: the sign changes every few grid points.
        let changes = (0..96 * 64 - 1)
            .filter(|&i| i % 96 != 95 && (field.data[i] > 0.0) != (field.data[i + 1] > 0.0))
            .count();
        let period = 2.0 * 95.0 * 64.0 / changes as f32;
        assert!((6.0..18.0).contains(&period), "{period}");
    }
}
