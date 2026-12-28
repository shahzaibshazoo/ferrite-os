//! Moving straight edges onto the pixel grid.
//!
//! The x positions of vertical edges and the y positions of horizontal edges
//! are snapped, and every other coordinate is moved along in between. This
//! keeps curves joined to their edges and symmetric icons symmetric.

use alloc::vec::Vec;
use fe_gfx::{Path, Point, Verb};

/// One direction: grid positions of edges and how far each one moves.
#[derive(Default)]
struct Axis {
    /// Surface position of grid position 0.
    origin: f32,
    /// Surface pixels per grid unit.
    scale: f32,
    /// Sorted pairs of grid position and shift in pixels.
    edges: Vec<(f32, f32)>,
}

impl Axis {
    /// `found` holds the grid positions of the edges, `odd` is true when the
    /// stroke covers an odd number of pixels and so is centred on half pixels.
    /// `half` is the grid position of the middle.
    fn snapped(mut found: Vec<f32>, mut origin: f32, scale: f32, odd: bool, half: f32) -> Axis {
        found.sort_by(f32::total_cmp);
        found.dedup_by(|a, b| (*a - *b).abs() < 0.05);
        let offset = if odd { 0.5 } else { 0.0 };

        // A line through the middle cannot be centred when the middle falls
        // between two places. Moving the whole icon half a pixel avoids that
        // one arm of a plus sign is longer than the other.
        let middle = origin + half * scale - offset;
        let halfway = (middle - libm::floorf(middle) - 0.5).abs() < 0.01;
        if halfway && found.iter().any(|&e| (e - half).abs() < 0.05) {
            origin -= 0.5;
        }

        let centre = origin + half * scale;
        let snap = |v: f32| {
            let t = v - offset;
            let low = libm::floorf(t);
            let rest = t - low;
            // A tie goes towards the middle, which keeps mirrored edges
            // mirrored.
            let up = if (rest - 0.5).abs() < 0.01 {
                v < centre
            } else {
                rest > 0.5
            };
            low + if up { 1.0 } else { 0.0 } + offset
        };
        let mut at: Vec<f32> = found.iter().map(|&e| snap(origin + e * scale)).collect();
        // Edges that are apart in the design must not fall together.
        let split = found.partition_point(|&e| e < half);
        for i in split.max(1)..found.len() {
            if at[i] <= at[i - 1] && (found[i] - found[i - 1]) * scale > 0.7 {
                at[i] = at[i - 1] + 1.0;
            }
        }
        for i in (0..split.min(found.len().saturating_sub(1))).rev() {
            if at[i] >= at[i + 1] && (found[i + 1] - found[i]) * scale > 0.7 {
                at[i] = at[i + 1] - 1.0;
            }
        }
        let edges = found
            .iter()
            .zip(&at)
            .map(|(&e, &p)| (e, p - (origin + e * scale)))
            .collect();
        Axis {
            origin,
            scale,
            edges,
        }
    }

    fn map(&self, v: f32) -> f32 {
        let after = self.edges.partition_point(|&(e, _)| e < v);
        let shift = match (
            after.checked_sub(1).and_then(|i| self.edges.get(i)),
            self.edges.get(after),
        ) {
            (Some(&(a, da)), Some(&(b, db))) if b > a => da + (db - da) * (v - a) / (b - a),
            (_, Some(&(_, d))) | (Some(&(_, d)), _) => d,
            (None, None) => 0.0,
        };
        self.origin + v * self.scale + shift
    }
}

/// Edge positions of a path: ends of upright and level lines, and the points
/// where curves run upright or level.
fn edges(path: &Path) -> (Vec<f32>, Vec<f32>) {
    let (mut xs, mut ys) = (Vec::new(), Vec::new());
    let mut note = |a: Point, b: Point, shortest: f32| {
        let (dx, dy) = ((b.x - a.x).abs(), (b.y - a.y).abs());
        if dx < 0.02 && dy >= shortest {
            xs.push(a.x);
        } else if dy < 0.02 && dx >= shortest {
            ys.push(a.y);
        }
    };
    let (mut start, mut here) = (Point::default(), Point::default());
    for &verb in path.verbs() {
        match verb {
            Verb::Move(p) => {
                start = p;
                here = p;
            }
            Verb::Line(p) => {
                note(here, p, 0.9);
                here = p;
            }
            Verb::Quad(c, p) => {
                note(here, c, 0.3);
                note(p, c, 0.3);
                here = p;
            }
            Verb::Cubic(a, b, p) => {
                note(here, a, 0.3);
                note(p, b, 0.3);
                here = p;
            }
            Verb::Close => {
                note(here, start, 0.9);
                here = start;
            }
        }
    }
    (xs, ys)
}

/// Where grid positions end up on the surface.
pub(crate) struct Placement {
    x: Axis,
    y: Axis,
}

impl Placement {
    /// Without snapping.
    pub(crate) fn plain(left: f32, top: f32, scale: f32) -> Placement {
        let axis = |origin| Axis {
            origin,
            scale,
            edges: Vec::new(),
        };
        Placement {
            x: axis(left),
            y: axis(top),
        }
    }

    /// Snapped to the edges of `guide`, for strokes `width` pixels wide on a
    /// grid of `grid` units.
    pub(crate) fn snapped(
        guide: &Path,
        left: f32,
        top: f32,
        scale: f32,
        width: f32,
        grid: f32,
    ) -> Placement {
        let half = grid / 2.0;
        let odd = libm::roundf(width) as i32 % 2 == 1;
        let (xs, ys) = edges(guide);
        Placement {
            x: Axis::snapped(xs, left, scale, odd, half),
            y: Axis::snapped(ys, top, scale, odd, half),
        }
    }

    /// The path moved to its place, with `then` applied to every point.
    pub(crate) fn apply(&self, path: &Path, then: impl Fn(f32, f32) -> (f32, f32)) -> Path {
        let at = |p: Point| then(self.x.map(p.x), self.y.map(p.y));
        let mut out = Path::new();
        for &verb in path.verbs() {
            match verb {
                Verb::Move(p) => {
                    let p = at(p);
                    out.move_to(p.0, p.1);
                }
                Verb::Line(p) => {
                    let p = at(p);
                    out.line_to(p.0, p.1);
                }
                Verb::Quad(c, p) => {
                    let (c, p) = (at(c), at(p));
                    out.quad_to(c.0, c.1, p.0, p.1);
                }
                Verb::Cubic(a, b, p) => {
                    let (a, b, p) = (at(a), at(b), at(p));
                    out.cubic_to(a.0, a.1, b.0, b.1, p.0, p.1);
                }
                Verb::Close => out.close(),
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square() -> Path {
        Path::from_svg("M5 5h14v14H5zM12 5v14").unwrap()
    }

    #[test]
    fn straight_edges_land_on_pixel_centres_for_thin_lines() {
        for side in [16.0f32, 18.0, 20.0, 25.0, 30.0] {
            let p = Placement::snapped(&square(), 3.0, 3.0, side / 24.0, 1.3, 24.0);
            for grid in [5.0, 12.0, 19.0] {
                let at = p.x.map(grid);
                assert!(
                    (at - libm::floorf(at) - 0.5).abs() < 1.0e-3,
                    "{side}: {grid} -> {at}"
                );
            }
            // Mirrored edges stay mirrored about the middle line.
            let left = p.x.map(12.0) - p.x.map(5.0);
            let right = p.x.map(19.0) - p.x.map(12.0);
            assert!((left - right).abs() < 1.0e-3, "{side}: {left} {right}");
        }
    }

    #[test]
    fn even_widths_land_between_pixels() {
        let p = Placement::snapped(&square(), 0.0, 0.0, 1.0, 1.75, 24.0);
        for grid in [5.0, 12.0, 19.0] {
            assert_eq!(p.y.map(grid), grid);
        }
    }

    #[test]
    fn mapping_keeps_the_order_of_points() {
        let p = Placement::snapped(&square(), 0.0, 0.0, 16.0 / 24.0, 1.25, 24.0);
        let mut last = f32::MIN;
        for i in 0..=240 {
            let at = p.x.map(i as f32 / 10.0);
            assert!(at >= last - 1.0e-4, "at {i}: {at} < {last}");
            last = at;
        }
    }
}
