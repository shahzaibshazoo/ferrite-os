//! A memory core plane, cropped large.
//!
//! Every crossing of the wire grid carries a ring, turned by 45 degrees and
//! alternating like in a real plane. The rings are tilted out of the plane, so
//! each wire passes under one side of a ring and over the other. That follows
//! from the heights alone: ring and wire are compared at every pixel.

use super::{
    Frame, Rgb, Shade, WallpaperColors, length, mix, nearest_on_ellipse, rgb, saturate, smooth,
};

/// Distance between wires in frame units.
const PITCH: f32 = 172.0;
/// Turn of the whole plane.
const TURN: f32 = -0.27;
/// Semi axes of the middle line of a ring.
const MAJOR: f32 = 0.315 * PITCH;
const MINOR: f32 = 0.172 * PITCH;
/// Radius of the ring material.
const TUBE: f32 = 0.088 * PITCH;
/// Radius of a wire.
const WIRE: f32 = 0.019 * PITCH;
/// How far from the middle line of a ring its shadow fades out.
const SOFT: f32 = 1.75 * TUBE;
/// Height of the highest point of a ring above the wire plane.
const RISE: f32 = 0.84 * MAJOR;

/// The light, from the upper left and towards the viewer.
const LIGHT: [f32; 3] = [-0.48, -0.62, 0.62];
/// Halfway between the light and the viewer, for the sheen.
const HALF: [f32; 3] = [-0.266, -0.344, 0.90];

struct Palette {
    ground: Rgb,
    ring_shade: Rgb,
    ring_lit: Rgb,
    sheen: Rgb,
    wire_shade: Rgb,
    wire_lit: Rgb,
    shadow: Rgb,
    shadow_strength: f32,
}

pub(super) struct Scene {
    frame: Frame,
    colors: Palette,
    strength: f32,
    sin: f32,
    cos: f32,
}

impl Scene {
    pub fn new(frame: &Frame, c: &WallpaperColors) -> Scene {
        let (ground, ink) = (rgb(c.base), rgb(c.ink));
        let white = [255.0; 3];
        let black = [0.0; 3];
        let copper = rgb(c.copper);
        let colors = if c.dark {
            Palette {
                ground,
                ring_shade: mix(ground, ink, 0.035),
                ring_lit: mix(ground, ink, 0.21),
                sheen: mix(ground, ink, 0.40),
                wire_shade: mix(ground, copper, 0.20),
                wire_lit: mix(ground, copper, 0.50),
                shadow: black,
                shadow_strength: 0.55,
            }
        } else {
            Palette {
                ground,
                ring_shade: mix(ground, ink, 0.20),
                ring_lit: mix(ground, white, 0.56),
                sheen: mix(ground, white, 0.92),
                wire_shade: mix(mix(ground, copper, 0.50), ink, 0.08),
                wire_lit: mix(mix(ground, copper, 0.26), white, 0.30),
                shadow: mix(ground, ink, 0.55),
                shadow_strength: 0.40,
            }
        };
        Scene {
            frame: *frame,
            colors,
            strength: c.strength,
            sin: libm::sinf(TURN),
            cos: libm::cosf(TURN),
        }
    }

    /// A direction in the plane turned to the screen.
    #[inline]
    fn to_screen(&self, x: f32, y: f32) -> (f32, f32) {
        (x * self.cos - y * self.sin, x * self.sin + y * self.cos)
    }

    /// Colour and coverage of a wire at signed distance `d` from its middle.
    /// `normal` is the direction across it in the plane.
    fn wire(&self, d: f32, normal: (f32, f32)) -> (Rgb, f32) {
        let cover = self.frame.fill(WIRE - d.abs());
        if cover <= 0.0 {
            return ([0.0; 3], 0.0);
        }
        let s = (d / WIRE).clamp(-1.0, 1.0);
        let (nx, ny) = self.to_screen(normal.0 * s, normal.1 * s);
        let nz = libm::sqrtf((1.0 - s * s).max(0.0));
        let lit = saturate(nx * LIGHT[0] + ny * LIGHT[1] + nz * LIGHT[2]);
        (
            mix(self.colors.wire_shade, self.colors.wire_lit, lit),
            cover,
        )
    }
}

impl Shade for Scene {
    fn shade(&self, _x: usize, u: f32, v: f32) -> Rgb {
        let c = &self.colors;
        // Into the turned plane.
        let p = u * self.cos + v * self.sin;
        let q = -u * self.sin + v * self.cos;
        let (column, row) = (libm::roundf(p / PITCH), libm::roundf(q / PITCH));
        let (dp, dq) = (p - column * PITCH, q - row * PITCH);
        let parity = (column as i32 + row as i32).rem_euclid(2) == 0;

        // The long axis of this ring, at plus or minus 45 degrees.
        const D: f32 = core::f32::consts::FRAC_1_SQRT_2;
        let (ax, ay) = if parity { (D, D) } else { (D, -D) };
        let local = |x: f32, y: f32| (x * ax + y * ay, -x * ay + y * ax);
        let reach = MAJOR + TUBE;

        let mut color = c.ground;

        // Soft shadows on the ground, cast away from the light.
        // Offset and softness are small enough that a shadow ends inside its
        // own cell, so only one ring has to be looked at.
        let (sx, sy) = {
            let (x, y) = (-LIGHT[0] * 0.11 * PITCH, -LIGHT[1] * 0.11 * PITCH);
            (x * self.cos + y * self.sin, -x * self.sin + y * self.cos)
        };
        let (su, sv) = (dp - sx, dq - sy);
        let mut shadow = 0.0;
        if length(su, sv) < reach + SOFT {
            let (lx, ly) = local(su, sv);
            let (cx, cy) = nearest_on_ellipse(lx, ly, MAJOR, MINOR);
            shadow = smooth(SOFT, 0.2 * TUBE, length(lx - cx, ly - cy));
        }
        let wire_shadow = smooth(4.0 * WIRE, 0.0, (dp - sx * 0.7).abs()).max(smooth(
            4.0 * WIRE,
            0.0,
            (dq - sy * 0.7).abs(),
        ));
        color = mix(
            color,
            c.shadow,
            shadow.max(wire_shadow * 0.6) * c.shadow_strength,
        );

        // The ring: coverage, colour and height here.
        let (mut ring, mut ring_cover, mut ring_height) = ([0.0; 3], 0.0, 0.0);
        if length(dp, dq) < reach + 1.0 {
            let (lx, ly) = local(dp, dq);
            let (cx, cy) = nearest_on_ellipse(lx, ly, MAJOR, MINOR);
            let (ox, oy) = (lx - cx, ly - cy);
            let d = length(ox, oy);
            ring_cover = self.frame.fill(TUBE - d);
            if ring_cover > 0.0 {
                let s = (d / TUBE).min(1.0);
                let nz = libm::sqrtf((1.0 - s * s).max(0.0));
                // Back from the ring to the plane to the screen.
                let k = s / d.max(1.0e-6);
                let (px, py) = ((ox * ax - oy * ay) * k, (ox * ay + oy * ax) * k);
                let (nx, ny) = self.to_screen(px, py);
                let lit = saturate(nx * LIGHT[0] + ny * LIGHT[1] + nz * LIGHT[2]);
                let h = saturate(nx * HALF[0] + ny * HALF[1] + nz * HALF[2]);
                let h2 = h * h;
                let h8 = h2 * h2 * h2 * h2;
                let gloss = h8 * h8;
                // The inner edge lies in the shade of the ring itself.
                let inner = smooth(0.0, -TUBE, (lx * ox / MAJOR + ly * oy / MINOR) * 0.9);
                ring = mix(c.ring_shade, c.ring_lit, lit * (1.0 - 0.28 * inner));
                ring = mix(ring, c.sheen, gloss * 0.75);
                ring_height = RISE * (cy / MINOR) + TUBE * nz;
            }
        }

        // The two wires through this crossing. They lie in the plane.
        let (level, level_cover) = self.wire(dq, (0.0, 1.0));
        let (upright, upright_cover) = self.wire(dp, (1.0, 0.0));
        let ((first, first_cover), (second, second_cover)) = if parity {
            ((level, level_cover), (upright, upright_cover))
        } else {
            ((upright, upright_cover), (level, level_cover))
        };

        let ring_on_top = ring_cover > 0.0 && ring_height > 0.0;
        if !ring_on_top {
            color = mix(color, ring, ring_cover);
        }
        color = mix(color, first, first_cover);
        color = mix(color, second, second_cover);
        if ring_on_top {
            // The ring also darkens the wire a little where it covers it.
            color = mix(color, ring, ring_cover);
        }

        // The plane fades into the ground away from the focus, so that the
        // middle of the screen and the lower left stay quiet.
        let (fu, fv) = ((u - 420.0) / 900.0, (v + 210.0) / 620.0);
        let focus = 0.30 + 0.70 * smooth(1.35, 0.15, length(fu, fv));
        mix(c.ground, color, focus * self.strength)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shadows_stay_inside_their_cell() {
        // The middle line reaches this far along an axis of the grid, turned
        // by 45 degrees. The cast offset and the fade come on top.
        let line = libm::sqrtf((MAJOR * MAJOR + MINOR * MINOR) / 2.0);
        let offset = 0.11 * PITCH * 0.75;
        assert!(line + SOFT + offset <= 0.52 * PITCH);
    }

    #[test]
    fn a_wire_passes_under_one_side_of_a_ring_and_over_the_other() {
        // The level wire through the ring at the origin meets the middle line
        // at these two places. Their heights have opposite signs.
        let t = core::f32::consts::FRAC_1_SQRT_2;
        let meet = 1.0 / libm::sqrtf(t * t / (MAJOR * MAJOR) + t * t / (MINOR * MINOR));
        let heights = [meet, -meet].map(|along| {
            let ly = -along * t;
            RISE * (ly / MINOR)
        });
        assert!(heights[0] * heights[1] < 0.0);
        assert!(heights[0].abs() > WIRE + TUBE);
    }
}
