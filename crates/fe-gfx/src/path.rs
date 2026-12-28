//! Outlines made of straight lines and curves.

use crate::geom::{Point, RectF};
use alloc::vec::Vec;
use core::f64::consts::{FRAC_PI_4, TAU};

/// The distance of the control points that make a cubic follow a quarter circle.
const KAPPA: f32 = 0.552_284_8;

/// The largest number of lines one curve is split into.
const MAX_SEGMENTS: f32 = 1024.0;

/// Once a flattened path has this many points, its remaining curves become
/// single lines. A short text can ask for millions of them otherwise.
const MAX_CURVE_POINTS: usize = 1 << 19;

/// One drawing command of a path.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Verb {
    /// Start a new subpath at the point.
    Move(Point),
    /// A straight line to the point.
    Line(Point),
    /// A quadratic curve with one control point.
    Quad(Point, Point),
    /// A cubic curve with two control points.
    Cubic(Point, Point, Point),
    /// Back to the start of the subpath.
    Close,
}

/// The corner radii of a rounded rectangle.
///
/// A plain number converts into four equal radii. When two radii on one side
/// are longer than that side, all four shrink by the same factor.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Radii {
    /// Top left.
    pub top_left: f32,
    /// Top right.
    pub top_right: f32,
    /// Bottom right.
    pub bottom_right: f32,
    /// Bottom left.
    pub bottom_left: f32,
}

impl Radii {
    /// Radii listed clockwise from the top left.
    pub const fn new(top_left: f32, top_right: f32, bottom_right: f32, bottom_left: f32) -> Radii {
        Radii {
            top_left,
            top_right,
            bottom_right,
            bottom_left,
        }
    }

    /// The same radius at every corner.
    pub const fn all(r: f32) -> Radii {
        Radii::new(r, r, r, r)
    }

    /// Rounded top corners only, as for a window title bar.
    pub const fn top(r: f32) -> Radii {
        Radii::new(r, r, 0.0, 0.0)
    }

    /// Rounded bottom corners only.
    pub const fn bottom(r: f32) -> Radii {
        Radii::new(0.0, 0.0, r, r)
    }

    pub(crate) fn map(self, f: impl Fn(f32) -> f32) -> Radii {
        Radii::new(
            f(self.top_left),
            f(self.top_right),
            f(self.bottom_right),
            f(self.bottom_left),
        )
    }

    pub(crate) fn is_square(self) -> bool {
        !(self.top_left > 0.0
            || self.top_right > 0.0
            || self.bottom_right > 0.0
            || self.bottom_left > 0.0)
    }

    pub(crate) fn largest(self) -> f32 {
        self.top_left
            .max(self.top_right)
            .max(self.bottom_right)
            .max(self.bottom_left)
    }

    /// Radii that are not negative and fit a rectangle of this size.
    pub(crate) fn fitted(self, width: f32, height: f32) -> Radii {
        // Not `clamp`: max turns NaN into 0.
        #[allow(clippy::manual_clamp)]
        let r = self.map(|v| v.max(0.0).min(1.0e7));
        let mut factor = 1.0f32;
        for (side, sum) in [
            (width, r.top_left + r.top_right),
            (width, r.bottom_left + r.bottom_right),
            (height, r.top_left + r.bottom_left),
            (height, r.top_right + r.bottom_right),
        ] {
            if sum > side {
                factor = factor.min(side.max(0.0) / sum);
            }
        }
        r.map(|v| v * factor)
    }
}

impl From<f32> for Radii {
    fn from(r: f32) -> Radii {
        Radii::all(r)
    }
}

/// Subpaths turned into straight lines.
#[derive(Default)]
pub(crate) struct Polylines {
    pub points: Vec<Point>,
    pub parts: Vec<Part>,
}

#[derive(Clone, Copy)]
pub(crate) struct Part {
    pub start: usize,
    pub end: usize,
    /// The subpath ended with a close command.
    pub closed: bool,
}

impl Polylines {
    pub fn clear(&mut self) {
        self.points.clear();
        self.parts.clear();
    }

    /// Appends a point to the part that begins at `start` unless it repeats the
    /// one before.
    pub fn push(&mut self, start: usize, p: Point) {
        if self.points.len() > start
            && let Some(last) = self.points.last()
            && (p.x - last.x).abs() < 1.0e-4
            && (p.y - last.y).abs() < 1.0e-4
        {
            return;
        }
        self.points.push(p);
    }

    /// Ends the part that begins at `start`.
    pub fn finish(&mut self, start: usize, closed: bool) {
        // A closed outline must not repeat its first point at the end.
        if closed
            && self.points.len() > start + 1
            && let (Some(&first), Some(&last)) = (self.points.get(start), self.points.last())
            && (first.x - last.x).abs() < 1.0e-4
            && (first.y - last.y).abs() < 1.0e-4
        {
            self.points.pop();
        }
        self.parts.push(Part {
            start,
            end: self.points.len(),
            closed,
        });
    }
}

/// A sequence of subpaths built from lines, curves and arcs.
///
/// Commands with a coordinate that is NaN or infinite are ignored.
///
/// ```
/// use fe_gfx::Path;
/// let mut tick = Path::new();
/// tick.move_to(5.0, 12.0);
/// tick.line_to(10.0, 17.0);
/// tick.line_to(19.0, 7.0);
/// assert_eq!(Path::from_svg("M5 12l5 5 9-10"), Ok(tick));
/// ```
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Path {
    verbs: Vec<Verb>,
    start: Point,
    current: Point,
    /// False before the first command.
    started: bool,
}

fn finite(values: &[f32]) -> bool {
    values.iter().all(|v| v.is_finite())
}

/// An elliptical arc by its centre.
struct Ellipse {
    cx: f64,
    cy: f64,
    rx: f64,
    ry: f64,
    cos: f64,
    sin: f64,
}

impl Ellipse {
    fn at(&self, x: f64, y: f64) -> Point {
        let (x, y) = (x * self.rx, y * self.ry);
        Point::new(
            (self.cx + x * self.cos - y * self.sin) as f32,
            (self.cy + x * self.sin + y * self.cos) as f32,
        )
    }
}

impl Path {
    /// An empty path.
    pub fn new() -> Path {
        Path::default()
    }

    /// Removes all commands and keeps the memory.
    pub fn clear(&mut self) {
        self.verbs.clear();
        self.started = false;
        self.start = Point::default();
        self.current = Point::default();
    }

    /// True when nothing was added.
    pub fn is_empty(&self) -> bool {
        self.verbs.is_empty()
    }

    /// The commands of the path. Arcs appear as cubic curves.
    pub fn verbs(&self) -> &[Verb] {
        &self.verbs
    }

    /// The end of the last command, if there is one.
    pub fn current_point(&self) -> Option<Point> {
        self.started.then_some(self.current)
    }

    /// Starts a new subpath.
    pub fn move_to(&mut self, x: f32, y: f32) {
        if !finite(&[x, y]) {
            return;
        }
        let p = Point::new(x, y);
        self.verbs.push(Verb::Move(p));
        self.start = p;
        self.current = p;
        self.started = true;
    }

    /// Makes sure a subpath is open before drawing.
    fn open(&mut self, at: Point) {
        if !self.started {
            self.move_to(at.x, at.y);
        } else if matches!(self.verbs.last(), Some(Verb::Close)) {
            self.verbs.push(Verb::Move(self.start));
        }
    }

    /// A straight line. On an empty path this only sets the starting point.
    pub fn line_to(&mut self, x: f32, y: f32) {
        if !finite(&[x, y]) {
            return;
        }
        if !self.started {
            self.move_to(x, y);
            return;
        }
        let p = Point::new(x, y);
        self.open(p);
        self.verbs.push(Verb::Line(p));
        self.current = p;
    }

    /// A quadratic curve through the control point `cx`, `cy` to `x`, `y`.
    pub fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        if !finite(&[cx, cy, x, y]) {
            return;
        }
        let (c, p) = (Point::new(cx, cy), Point::new(x, y));
        self.open(c);
        self.verbs.push(Verb::Quad(c, p));
        self.current = p;
    }

    /// A cubic curve with the control points `c1` and `c2` to `x`, `y`.
    pub fn cubic_to(&mut self, c1x: f32, c1y: f32, c2x: f32, c2y: f32, x: f32, y: f32) {
        if !finite(&[c1x, c1y, c2x, c2y, x, y]) {
            return;
        }
        let (a, b, p) = (Point::new(c1x, c1y), Point::new(c2x, c2y), Point::new(x, y));
        self.open(a);
        self.verbs.push(Verb::Cubic(a, b, p));
        self.current = p;
    }

    /// Closes the current subpath with a straight line.
    pub fn close(&mut self) {
        if self.started && !matches!(self.verbs.last(), Some(Verb::Close)) {
            self.verbs.push(Verb::Close);
            self.current = self.start;
        }
    }

    /// Cubics for the angles `from` to `from + sweep` of an ellipse, assuming
    /// the current point is already at `from`.
    fn curve(&mut self, e: &Ellipse, from: f64, sweep: f64) {
        let pieces = libm::ceil(sweep.abs() / FRAC_PI_4 - 1.0e-9).clamp(1.0, 8.0);
        let step = sweep / pieces;
        let k = 4.0 / 3.0 * libm::tan(step / 4.0);
        let mut a = from;
        for _ in 0..pieces as u32 {
            let b = a + step;
            let (s0, c0) = (libm::sin(a), libm::cos(a));
            let (s1, c1) = (libm::sin(b), libm::cos(b));
            let p1 = e.at(c0 - k * s0, s0 + k * c0);
            let p2 = e.at(c1 + k * s1, s1 - k * c1);
            let p = e.at(c1, s1);
            self.cubic_to(p1.x, p1.y, p2.x, p2.y, p.x, p.y);
            a = b;
        }
    }

    /// A circular arc around `cx`, `cy`. Angles are in radians, 0 points right
    /// and positive angles turn clockwise on screen. A line leads from the
    /// current point to the start of the arc. `sweep` is limited to one turn.
    pub fn arc(&mut self, cx: f32, cy: f32, radius: f32, start: f32, sweep: f32) {
        if !finite(&[cx, cy, radius, start, sweep]) || radius < 0.0 {
            return;
        }
        let e = Ellipse {
            cx: f64::from(cx),
            cy: f64::from(cy),
            rx: f64::from(radius),
            ry: f64::from(radius),
            cos: 1.0,
            sin: 0.0,
        };
        let from = f64::from(start);
        let first = e.at(libm::cos(from), libm::sin(from));
        if self.started {
            self.line_to(first.x, first.y);
        } else {
            self.move_to(first.x, first.y);
        }
        let sweep = f64::from(sweep).clamp(-TAU, TAU);
        if sweep != 0.0 {
            self.curve(&e, from, sweep);
        }
    }

    /// The elliptical arc of the SVG `A` command, from the current point to
    /// `x`, `y`. `rotation` is in degrees. Radii that are too small to reach
    /// the end point are enlarged, a zero radius gives a straight line.
    #[allow(clippy::too_many_arguments)]
    pub fn arc_to(
        &mut self,
        rx: f32,
        ry: f32,
        rotation: f32,
        large: bool,
        sweep: bool,
        x: f32,
        y: f32,
    ) {
        if !finite(&[rx, ry, rotation, x, y]) {
            return;
        }
        let end = Point::new(x, y);
        self.open(self.current_point().unwrap_or(end));
        let from = self.current;
        if from == end {
            return;
        }
        let (mut rx, mut ry) = (f64::from(rx.abs()), f64::from(ry.abs()));
        if rx < 1.0e-6 || ry < 1.0e-6 {
            self.line_to(x, y);
            return;
        }
        // The conversion from end points to centre of the SVG specification,
        // appendix B.2.4.
        let angle = f64::from(rotation % 360.0).to_radians();
        let (sin, cos) = (libm::sin(angle), libm::cos(angle));
        let hx = (f64::from(from.x) - f64::from(x)) / 2.0;
        let hy = (f64::from(from.y) - f64::from(y)) / 2.0;
        let x1 = cos * hx + sin * hy;
        let y1 = -sin * hx + cos * hy;
        let excess = (x1 / rx) * (x1 / rx) + (y1 / ry) * (y1 / ry);
        if excess > 1.0 {
            let s = libm::sqrt(excess);
            rx *= s;
            ry *= s;
        }
        let (ux, uy) = (x1 / rx, y1 / ry);
        let d = ux * ux + uy * uy;
        let mut factor = libm::sqrt(((1.0 - d) / d).max(0.0));
        if large == sweep {
            factor = -factor;
        }
        let cxp = factor * rx * uy;
        let cyp = -factor * ry * ux;
        let e = Ellipse {
            cx: cos * cxp - sin * cyp + (f64::from(from.x) + f64::from(x)) / 2.0,
            cy: sin * cxp + cos * cyp + (f64::from(from.y) + f64::from(y)) / 2.0,
            rx,
            ry,
            cos,
            sin,
        };
        let start = libm::atan2(uy - cyp / ry, ux - cxp / rx);
        let stop = libm::atan2(-uy - cyp / ry, -ux - cxp / rx);
        let mut turn = stop - start;
        if sweep && turn < 0.0 {
            turn += TAU;
        } else if !sweep && turn > 0.0 {
            turn -= TAU;
        }
        if !(turn.is_finite() && e.cx.is_finite() && e.cy.is_finite()) {
            self.line_to(x, y);
            return;
        }
        self.curve(&e, start, turn);
        // End exactly where asked, rounding must not open a gap.
        if let Some(Verb::Cubic(_, _, p)) = self.verbs.last_mut() {
            *p = end;
        }
        self.current = end;
    }

    /// Adds a rectangle as a closed subpath, clockwise.
    pub fn rect(&mut self, r: impl Into<RectF>) {
        self.round_rect(r, Radii::default());
    }

    /// Adds a rounded rectangle as a closed subpath, clockwise.
    pub fn round_rect(&mut self, r: impl Into<RectF>, radii: impl Into<Radii>) {
        let r: RectF = r.into();
        if r.is_empty() || !finite(&[r.x, r.y, r.right(), r.bottom()]) {
            return;
        }
        let c = radii.into().fitted(r.w, r.h);
        let (x0, y0, x1, y1) = (r.x, r.y, r.right(), r.bottom());
        let k = 1.0 - KAPPA;
        self.move_to(x0 + c.top_left, y0);
        self.line_to(x1 - c.top_right, y0);
        let q = c.top_right;
        if q > 0.0 {
            self.cubic_to(x1 - q * k, y0, x1, y0 + q * k, x1, y0 + q);
        }
        self.line_to(x1, y1 - c.bottom_right);
        let q = c.bottom_right;
        if q > 0.0 {
            self.cubic_to(x1, y1 - q * k, x1 - q * k, y1, x1 - q, y1);
        }
        self.line_to(x0 + c.bottom_left, y1);
        let q = c.bottom_left;
        if q > 0.0 {
            self.cubic_to(x0 + q * k, y1, x0, y1 - q * k, x0, y1 - q);
        }
        self.line_to(x0, y0 + c.top_left);
        let q = c.top_left;
        if q > 0.0 {
            self.cubic_to(x0, y0 + q * k, x0 + q * k, y0, x0 + q, y0);
        }
        self.close();
    }

    /// Adds a full ellipse as a closed subpath, clockwise.
    pub fn ellipse(&mut self, cx: f32, cy: f32, rx: f32, ry: f32) {
        if !(finite(&[cx, cy, rx, ry]) && rx > 0.0 && ry > 0.0) {
            return;
        }
        let e = Ellipse {
            cx: f64::from(cx),
            cy: f64::from(cy),
            rx: f64::from(rx),
            ry: f64::from(ry),
            cos: 1.0,
            sin: 0.0,
        };
        let p = e.at(1.0, 0.0);
        self.move_to(p.x, p.y);
        self.curve(&e, 0.0, TAU);
        self.close();
    }

    /// Adds a full circle as a closed subpath, clockwise.
    pub fn circle(&mut self, cx: f32, cy: f32, radius: f32) {
        self.ellipse(cx, cy, radius, radius);
    }

    /// The box around all end and control points, which holds the whole path.
    pub fn bounds(&self) -> Option<RectF> {
        let mut out: Option<(Point, Point)> = None;
        let mut add = |p: Point| {
            let (lo, hi) = out.get_or_insert((p, p));
            *lo = Point::new(lo.x.min(p.x), lo.y.min(p.y));
            *hi = Point::new(hi.x.max(p.x), hi.y.max(p.y));
        };
        for &v in &self.verbs {
            match v {
                Verb::Move(p) | Verb::Line(p) => add(p),
                Verb::Quad(a, b) => [a, b].into_iter().for_each(&mut add),
                Verb::Cubic(a, b, c) => [a, b, c].into_iter().for_each(&mut add),
                Verb::Close => {}
            }
        }
        out.map(|(lo, hi)| RectF::from_edges(lo.x, lo.y, hi.x, hi.y))
    }

    /// Replaces curves by lines no further than `tolerance` from them, after
    /// every point has gone through `map`.
    pub(crate) fn flatten(
        &self,
        map: impl Fn(Point) -> Point,
        tolerance: f32,
        out: &mut Polylines,
    ) {
        out.clear();
        let mut start = 0;
        let mut drawn = false;
        let mut current = Point::default();
        for &v in &self.verbs {
            match v {
                Verb::Move(p) => {
                    if drawn {
                        out.finish(start, false);
                        drawn = false;
                    } else {
                        out.points.truncate(start);
                    }
                    start = out.points.len();
                    current = map(p);
                    out.points.push(current);
                }
                Verb::Line(p) => {
                    current = map(p);
                    out.push(start, current);
                    drawn = true;
                }
                Verb::Quad(c, p) => {
                    let (a, c, p) = (current, map(c), map(p));
                    // Wang's formula for the number of pieces needed.
                    let bend = length(a.x - 2.0 * c.x + p.x, a.y - 2.0 * c.y + p.y);
                    let n = budget(out, pieces(bend / (4.0 * tolerance)));
                    for i in 1..n {
                        let t = i as f32 / n as f32;
                        let u = 1.0 - t;
                        let w = [u * u, 2.0 * u * t, t * t];
                        out.push(
                            start,
                            Point::new(
                                w[0] * a.x + w[1] * c.x + w[2] * p.x,
                                w[0] * a.y + w[1] * c.y + w[2] * p.y,
                            ),
                        );
                    }
                    out.push(start, p);
                    current = p;
                    drawn = true;
                }
                Verb::Cubic(c1, c2, p) => {
                    let (a, b, c, p) = (current, map(c1), map(c2), map(p));
                    let bend = length(a.x - 2.0 * b.x + c.x, a.y - 2.0 * b.y + c.y)
                        .max(length(b.x - 2.0 * c.x + p.x, b.y - 2.0 * c.y + p.y));
                    let n = budget(out, pieces(3.0 * bend / (4.0 * tolerance)));
                    for i in 1..n {
                        let t = i as f32 / n as f32;
                        let u = 1.0 - t;
                        let w = [u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t];
                        out.push(
                            start,
                            Point::new(
                                w[0] * a.x + w[1] * b.x + w[2] * c.x + w[3] * p.x,
                                w[0] * a.y + w[1] * b.y + w[2] * c.y + w[3] * p.y,
                            ),
                        );
                    }
                    out.push(start, p);
                    current = p;
                    drawn = true;
                }
                Verb::Close => {
                    out.finish(start, true);
                    drawn = false;
                    start = out.points.len();
                }
            }
        }
        if drawn {
            out.finish(start, false);
        } else {
            out.points.truncate(start);
        }
    }
}

fn length(x: f32, y: f32) -> f32 {
    libm::sqrtf(x * x + y * y)
}

fn budget(out: &Polylines, pieces: u32) -> u32 {
    if out.points.len() < MAX_CURVE_POINTS {
        pieces
    } else {
        1
    }
}

// Not `clamp`: max turns NaN into one piece.
#[allow(clippy::manual_clamp)]
fn pieces(square: f32) -> u32 {
    libm::ceilf(libm::sqrtf(square)).max(1.0).min(MAX_SEGMENTS) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_of_huge_curves_flattens_into_bounded_memory() {
        let mut path = Path::new();
        path.move_to(0.0, 0.0);
        for _ in 0..4000 {
            path.cubic_to(1.0e7, 0.0, -1.0e7, 0.0, 0.0, 1.0);
        }
        let mut lines = Polylines::default();
        path.flatten(|p| p, 0.05, &mut lines);
        // One last curve may cross the limit, the rest are single lines.
        let most = MAX_CURVE_POINTS + MAX_SEGMENTS as usize + path.verbs().len();
        assert!(lines.points.len() <= most, "{}", lines.points.len());
    }
}
