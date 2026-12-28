//! The field of a magnetic dipole, drawn as fine lines.
//!
//! In the plane through the axis a dipole field line is `r = r0 sin² θ`, so
//! the lines are the level sets of `r0 = r³ / y²`, with `y` the distance from
//! the axis. A small ferrite ring sits where the dipole is.

use super::{
    Frame, Rgb, Shade, WallpaperColors, length, mix, nearest_on_ellipse, rgb, saturate, smooth,
};

/// Where the dipole sits and how its axis is turned.
const CENTRE: (f32, f32) = (-250.0, 130.0);
const TURN: f32 = -0.52;
/// Spacing of the lines where they cross the equator.
const SPACING: f32 = 34.0;
/// Semi axes and thickness of the ring around the axis.
const RING: (f32, f32) = (19.0, 55.0);
const RING_TUBE: f32 = 12.0;
/// Width of the wire along the axis and of the break where it meets the ring.
const AXIS: f32 = 4.0;
const BREAK: f32 = 3.6;

pub(super) struct Scene {
    frame: Frame,
    ground: Rgb,
    glow: Rgb,
    line: Rgb,
    strong: Rgb,
    accent: Rgb,
    copper: Rgb,
    ring_shade: Rgb,
    ring_lit: Rgb,
    strength: f32,
    sin: f32,
    cos: f32,
}

impl Scene {
    pub fn new(frame: &Frame, c: &WallpaperColors) -> Scene {
        let (ground, ink) = (rgb(c.base), rgb(c.ink));
        let white = [255.0; 3];
        let pick = |dark: f32, light: f32| mix(ground, ink, if c.dark { dark } else { light });
        Scene {
            frame: *frame,
            ground,
            glow: if c.dark {
                mix(ground, ink, 0.045)
            } else {
                mix(ground, white, 0.45)
            },
            line: pick(0.13, 0.17),
            strong: pick(0.23, 0.29),
            accent: mix(ground, rgb(c.accent), if c.dark { 0.42 } else { 0.55 }),
            copper: mix(ground, rgb(c.copper), if c.dark { 0.55 } else { 0.62 }),
            ring_shade: pick(0.12, 0.62),
            ring_lit: pick(0.42, 0.30),
            strength: c.strength,
            sin: libm::sinf(TURN),
            cos: libm::cosf(TURN),
        }
    }
}

impl Shade for Scene {
    fn shade(&self, _x: usize, u: f32, v: f32) -> Rgb {
        let (du, dv) = (u - CENTRE.0, v - CENTRE.1);
        // Along and across the axis.
        let x = du * self.cos + dv * self.sin;
        let y = -du * self.sin + dv * self.cos;
        let r = length(du, dv).max(1.0e-3);

        // The ground is a little lighter around the dipole.
        let lift = smooth(1100.0, 0.0, r);
        let mut color = mix(self.ground, self.glow, lift);

        // Field lines. The distance to the nearest one is the difference in
        // level divided by the steepness of the level.
        let y_safe = y.abs().max(0.05);
        let level = r * r * r / (y_safe * y_safe) / SPACING;
        let gx = 3.0 * r * x / (y_safe * y_safe);
        let gy =
            3.0 * r * y_safe / (y_safe * y_safe) - 2.0 * r * r * r / (y_safe * y_safe * y_safe);
        let steep = length(gx, gy) / SPACING;
        let nearest = libm::floorf(level + 0.5);
        if nearest >= 1.0 && steep > 0.0 {
            let spacing = 1.0 / steep;
            // Where lines crowd they would turn into grey noise, so they fade.
            // They also stop short of the ring.
            let room = smooth(5.0, 17.0, spacing)
                * smooth(1.5, 5.0, spacing * self.frame.scale)
                * smooth(62.0, 100.0, r);
            let distance = (level - nearest).abs() * spacing;
            let n = nearest.min(1.0e6) as u32;
            let (ink, width) = match n {
                6 => (self.copper, 2.0),
                13 => (self.accent, 1.5),
                n if n % 5 == 0 => (self.strong, 1.3),
                _ => (self.line, 1.1),
            };
            color = mix(color, ink, self.frame.line(distance, width) * room);
        }

        // Far from the dipole everything calms down.
        let calm = 1.0 - 0.55 * smooth(420.0, 1500.0, r);
        let mut color = mix(self.ground, color, calm);

        // The ring around the axis. The axis passes behind it on one side and
        // in front of it on the other, with a narrow break where they cross.
        if r < 115.0 {
            let (cx, cy) = nearest_on_ellipse(x, y, RING.0, RING.1);
            let d = length(x - cx, y - cy);
            let ring = self.frame.fill(RING_TUBE - d);
            let axis = self.frame.line(y.abs(), AXIS) * smooth(108.0, 80.0, x.abs());
            // A round section, lit from above the axis.
            let round = 1.0 - (d / RING_TUBE).min(1.0) * (d / RING_TUBE).min(1.0);
            let side = saturate(0.5 - y / (2.4 * RING.1));
            let tone = mix(
                self.ring_shade,
                self.ring_lit,
                saturate(0.5 * side + 0.5 * libm::sqrtf(round)),
            );
            let under = color;
            if x < 0.0 {
                color = mix(color, self.copper, axis);
                let beside = self.frame.fill(RING_TUBE + BREAK - d) * smooth(0.0, 1.0, axis);
                color = mix(color, under, beside);
                color = mix(color, tone, ring);
            } else {
                color = mix(color, tone, ring);
                let slot = self.frame.fill(AXIS / 2.0 + BREAK - y.abs());
                color = mix(color, under, ring * slot);
                color = mix(color, self.copper, axis);
            }
        }

        mix(self.ground, color, self.strength)
    }
}
