//! Turning lines into the outline of a thick stroke.
//!
//! Both sides of a line are built by the same function, the second one walking
//! the line backwards. All resulting outlines wind the same way, so strokes
//! that cross add up and never cancel.

use crate::geom::Point;
use crate::path::Polylines;
use crate::raster::Rasterizer;
use alloc::vec::Vec;
use core::f32::consts::PI;

/// How the ends of an open line look.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Cap {
    /// The line stops at its end point.
    #[default]
    Butt,
    /// A half circle beyond the end point.
    Round,
    /// Half a square beyond the end point.
    Square,
}

/// How two segments meet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Join {
    /// The outer edges are extended until they meet. Very sharp corners beyond
    /// the miter limit are cut off.
    #[default]
    Miter,
    /// A circular corner.
    Round,
    /// The corner is cut off.
    Bevel,
}

/// The pen for [`crate::Canvas::stroke_path`], in logical units.
#[derive(Clone, Debug, PartialEq)]
pub struct Stroke {
    /// Total width of the line.
    pub width: f32,
    /// Look of open ends and of dash ends.
    pub cap: Cap,
    /// Look of corners.
    pub join: Join,
    /// Largest ratio of miter length to width before a corner is cut off.
    pub miter_limit: f32,
    /// Lengths of dashes and gaps in turn. Empty for a solid line. A list of
    /// odd length is repeated once.
    pub dash: Vec<f32>,
    /// How far into the pattern the line starts.
    pub dash_offset: f32,
}

impl Default for Stroke {
    fn default() -> Stroke {
        Stroke::new(1.0)
    }
}

impl Stroke {
    /// A solid line with butt ends and miter corners.
    pub const fn new(width: f32) -> Stroke {
        Stroke {
            width,
            cap: Cap::Butt,
            join: Join::Miter,
            miter_limit: 4.0,
            dash: Vec::new(),
            dash_offset: 0.0,
        }
    }

    /// A solid line with round ends and corners, the style of the icons.
    pub const fn round(width: f32) -> Stroke {
        let mut s = Stroke::new(width);
        s.cap = Cap::Round;
        s.join = Join::Round;
        s
    }

    /// Sets the end style.
    pub fn cap(mut self, cap: Cap) -> Stroke {
        self.cap = cap;
        self
    }

    /// Sets the corner style.
    pub fn join(mut self, join: Join) -> Stroke {
        self.join = join;
        self
    }

    /// Makes the line dashed.
    pub fn dashed(mut self, pattern: &[f32], offset: f32) -> Stroke {
        self.dash = pattern.to_vec();
        self.dash_offset = offset;
        self
    }
}

/// The stroke measured in device pixels.
#[derive(Clone, Copy)]
pub(crate) struct Pen {
    /// Half of the width.
    pub half: f32,
    pub cap: Cap,
    pub join: Join,
    pub miter_limit: f32,
    /// Largest distance between a round corner and its straight pieces.
    pub tolerance: f32,
}

#[derive(Clone, Copy)]
struct Segment {
    /// Unit vector along the segment.
    x: f32,
    y: f32,
    length: f32,
}

impl Segment {
    fn between(a: Point, b: Point) -> Segment {
        let (dx, dy) = (b.x - a.x, b.y - a.y);
        let length = libm::sqrtf(dx * dx + dy * dy);
        if length > 0.0 {
            Segment {
                x: dx / length,
                y: dy / length,
                length,
            }
        } else {
            Segment {
                x: 1.0,
                y: 0.0,
                length: 0.0,
            }
        }
    }

    /// The offset to the side of the segment that is being built.
    fn normal(self) -> (f32, f32) {
        (-self.y, self.x)
    }
}

struct Outline<'a> {
    pen: Pen,
    points: &'a mut Vec<Point>,
}

impl Outline<'_> {
    fn push(&mut self, at: Point, x: f32, y: f32) {
        let h = self.pen.half;
        self.points.push(Point::new(at.x + x * h, at.y + y * h));
    }

    /// The points between `from` and `from` turned by `angle` around `at`.
    fn arc(&mut self, at: Point, from: (f32, f32), angle: f32) {
        let h = self.pen.half;
        let step = if h > self.pen.tolerance {
            2.0 * libm::acosf(1.0 - self.pen.tolerance / h)
        } else {
            PI / 2.0
        };
        let n = libm::ceilf(angle.abs() / step.max(0.01)).clamp(2.0, 256.0);
        for i in 1..n as u32 {
            let a = angle * i as f32 / n;
            let (s, c) = (libm::sinf(a), libm::cosf(a));
            self.push(at, from.0 * c - from.1 * s, from.0 * s + from.1 * c);
        }
    }

    fn join(&mut self, at: Point, before: Segment, after: Segment) {
        let a = before.normal();
        let b = after.normal();
        let cross = before.x * after.y - before.y * after.x;
        let dot = before.x * after.x + before.y * after.y;
        let k = 1.0 + dot;
        if cross.abs() < 1.0e-6 && dot > 0.0 {
            self.push(at, a.0, a.1);
        } else if cross > 1.0e-6 {
            // The inner side. Meet in one point when both segments are long
            // enough, else go through the corner itself.
            let reach = self.pen.half * cross / k;
            if k > 1.0e-3 && reach <= 0.5 * before.length.min(after.length) {
                self.push(at, (a.0 + b.0) / k, (a.1 + b.1) / k);
            } else {
                self.push(at, a.0, a.1);
                self.points.push(at);
                self.push(at, b.0, b.1);
            }
        } else if dot > 0.0 && self.pen.half * cross * cross <= 4.0 * self.pen.tolerance {
            // So slight a turn that all corner styles look the same. This is
            // the usual case inside a curve.
            self.push(at, (a.0 + b.0) / k, (a.1 + b.1) / k);
        } else {
            let limit = self.pen.miter_limit;
            match self.pen.join {
                Join::Miter if k > 1.0e-6 && 2.0 / k <= limit * limit => {
                    self.push(at, (a.0 + b.0) / k, (a.1 + b.1) / k);
                }
                Join::Miter | Join::Bevel => {
                    self.push(at, a.0, a.1);
                    self.push(at, b.0, b.1);
                }
                Join::Round => {
                    let mut angle = libm::atan2f(cross, dot);
                    // A line that turns back goes round the far side.
                    if angle > 0.0 {
                        angle = -angle;
                    }
                    self.push(at, a.0, a.1);
                    self.arc(at, a, angle);
                    self.push(at, b.0, b.1);
                }
            }
        }
    }

    /// The end of an open line, from one side to the other.
    fn cap(&mut self, at: Point, along: Segment) {
        let n = along.normal();
        self.push(at, n.0, n.1);
        match self.pen.cap {
            Cap::Butt => {}
            Cap::Square => {
                self.push(at, n.0 + along.x, n.1 + along.y);
                self.push(at, -n.0 + along.x, -n.1 + along.y);
            }
            Cap::Round => self.arc(at, n, -PI),
        }
        self.push(at, -n.0, -n.1);
    }

    /// One side of an open line, without its ends.
    fn side(&mut self, line: &[Point]) {
        for w in line.windows(3) {
            self.join(
                w[1],
                Segment::between(w[0], w[1]),
                Segment::between(w[1], w[2]),
            );
        }
    }

    /// One side of a closed line.
    fn ring(&mut self, line: &[Point]) {
        let n = line.len();
        for i in 0..n {
            let (before, at, after) = (line[(i + n - 1) % n], line[i], line[(i + 1) % n]);
            self.join(
                at,
                Segment::between(before, at),
                Segment::between(at, after),
            );
        }
    }

    /// The mark a line of zero length leaves.
    fn dot(&mut self, at: Point) {
        let flat = Segment {
            x: 1.0,
            y: 0.0,
            length: 0.0,
        };
        let back = Segment { x: -1.0, ..flat };
        if self.pen.cap != Cap::Butt {
            self.cap(at, flat);
            self.cap(at, back);
        }
    }
}

/// Adds the outline of every line to the rasterizer. The result is to be filled
/// with the non zero rule.
pub(crate) fn outline(lines: &Polylines, pen: Pen, raster: &mut Rasterizer) {
    let mut points = Vec::new();
    let mut reversed = Vec::new();
    for part in &lines.parts {
        let line = &lines.points[part.start..part.end];
        points.clear();
        let mut out = Outline {
            pen,
            points: &mut points,
        };
        match line {
            [] => continue,
            [at] => out.dot(*at),
            [first, .., last] => {
                reversed.clear();
                reversed.extend(line.iter().rev().copied());
                if part.closed && line.len() > 2 {
                    out.ring(line);
                    raster.polygon(out.points);
                    out.points.clear();
                    out.ring(&reversed);
                } else {
                    let n = line.len();
                    let start = Segment::between(*first, line[1]);
                    let end = Segment::between(line[n - 2], *last);
                    let normal = start.normal();
                    out.push(*first, normal.0, normal.1);
                    out.side(line);
                    out.cap(*last, end);
                    out.side(&reversed);
                    let back = Segment::between(line[1], *first);
                    out.cap(*first, back);
                }
            }
        }
        raster.polygon(&points);
    }
}

/// On a closed outline the dash that ends at the start point and the one that
/// begins there are the same dash. `first` is the first piece of the outline,
/// the last piece ends where it begins.
fn join_ends(out: &mut Polylines, first: usize) {
    if out.parts.len() == first + 1 {
        // Never cut, so the outline stays closed.
        if let Some(whole) = out.parts.pop() {
            out.finish(whole.start, true);
        }
    } else if out.parts.len() > first + 1 {
        let head = out.parts.remove(first);
        out.points
            .extend_from_within((head.start + 1).min(head.end)..head.end);
        let end = out.points.len();
        if let Some(tail) = out.parts.last_mut() {
            tail.end = end;
        }
    }
}

/// Cuts lines into dashes. Returns false when the pattern means a solid line or
/// would produce an unreasonable number of pieces, `out` is then unused.
pub(crate) fn dash(lines: &Polylines, pattern: &[f32], offset: f32, out: &mut Polylines) -> bool {
    out.clear();
    if pattern.is_empty() || pattern.iter().any(|v| !(*v >= 0.0 && v.is_finite())) {
        return false;
    }
    let count = if pattern.len() % 2 == 1 {
        pattern.len() * 2
    } else {
        pattern.len()
    };
    let item = |i: usize| pattern[i % pattern.len()];
    let period: f32 = (0..count).map(item).sum();
    let total: f32 = lines
        .parts
        .iter()
        .map(|part| {
            let line = &lines.points[part.start..part.end];
            let open: f32 = line
                .windows(2)
                .map(|w| Segment::between(w[0], w[1]).length)
                .sum();
            match (part.closed, line.first(), line.last()) {
                (true, Some(&a), Some(&b)) => open + Segment::between(b, a).length,
                _ => open,
            }
        })
        .sum();
    if !(period > 0.01 && period.is_finite() && total / period * (count as f32) < 100_000.0) {
        return false;
    }
    let mut skip = offset % period;
    if !skip.is_finite() {
        skip = 0.0;
    }
    if skip < 0.0 {
        skip += period;
    }
    for part in &lines.parts {
        let line = &lines.points[part.start..part.end];
        let Some(&first) = line.first() else {
            continue;
        };
        // Find where in the pattern this line begins.
        let mut index = 0;
        let mut rest = item(0);
        let mut left = skip;
        for _ in 0..count {
            if left < rest {
                break;
            }
            left -= rest;
            index = (index + 1) % count;
            rest = item(index);
        }
        rest = (rest - left).max(0.0);
        let pieces = out.parts.len();
        let starts_on = index % 2 == 0;
        if line.len() == 1 {
            if index % 2 == 0 {
                let start = out.points.len();
                out.points.push(first);
                out.finish(start, false);
            }
            continue;
        }
        let mut start = out.points.len();
        if index % 2 == 0 {
            out.points.push(first);
        }
        let closing = part.closed.then_some(first);
        let mut from = first;
        for to in line.iter().skip(1).copied().chain(closing) {
            let segment = Segment::between(from, to);
            let mut walked = 0.0;
            while segment.length - walked > rest {
                walked += rest;
                let cut = Point::new(from.x + segment.x * walked, from.y + segment.y * walked);
                if index % 2 == 0 {
                    out.push(start, cut);
                    out.finish(start, false);
                    start = out.points.len();
                } else {
                    start = out.points.len();
                    out.points.push(cut);
                }
                index = (index + 1) % count;
                rest = item(index);
            }
            rest -= segment.length - walked;
            if index % 2 == 0 {
                out.push(start, to);
            }
            from = to;
        }
        if index % 2 == 0 && out.points.len() > start {
            out.finish(start, false);
            if part.closed && starts_on {
                join_ends(out, pieces);
            }
        }
    }
    true
}
