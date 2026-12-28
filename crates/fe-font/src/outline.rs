//! Glyph outlines: closed contours of straight lines and quadratic curves.

use alloc::vec::Vec;

/// A contour point. Off curve points are quadratic control points, and two of
/// them in a row imply an on curve point half way between, as in TrueType.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    /// Horizontal position, growing to the right.
    pub x: f32,
    /// Vertical position, growing upwards in font units.
    pub y: f32,
    /// Whether the contour passes through this point.
    pub on_curve: bool,
}

/// One piece of a contour.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Segment {
    /// A straight line.
    Line(Point, Point),
    /// A quadratic curve: start, control point, end.
    Quad(Point, Point, Point),
}

/// The shape of a glyph.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Outline {
    points: Vec<Point>,
    /// Index one past the last point of each contour.
    ends: Vec<usize>,
}

impl Outline {
    /// An empty outline.
    pub fn new() -> Outline {
        Outline::default()
    }

    /// Remove everything but keep the memory.
    pub fn clear(&mut self) {
        self.points.clear();
        self.ends.clear();
    }

    /// Add a point to the contour that is being built.
    pub fn push(&mut self, x: f32, y: f32, on_curve: bool) {
        self.points.push(Point { x, y, on_curve });
    }

    /// Finish the contour that is being built. Does nothing when no point was
    /// added since the last call.
    pub fn close(&mut self) {
        let start = self.ends.last().copied().unwrap_or(0);
        if self.points.len() > start {
            self.ends.push(self.points.len());
        }
    }

    /// All points of all contours.
    pub fn points(&self) -> &[Point] {
        &self.points
    }

    pub(crate) fn points_mut(&mut self) -> &mut [Point] {
        &mut self.points
    }

    /// Number of finished contours.
    pub fn contour_count(&self) -> usize {
        self.ends.len()
    }

    /// The finished contours.
    pub fn contours(&self) -> impl Iterator<Item = &[Point]> {
        let mut start = 0;
        self.ends.iter().map(move |&end| {
            let contour = &self.points[start..end];
            start = end;
            contour
        })
    }

    /// Call `emit` for every line and curve, with the implied points filled in
    /// and each contour closed.
    pub fn for_each_segment(&self, mut emit: impl FnMut(Segment)) {
        for contour in self.contours() {
            contour_segments(contour, &mut emit);
        }
    }
}

fn midpoint(a: Point, b: Point) -> Point {
    Point {
        x: (a.x + b.x) * 0.5,
        y: (a.y + b.y) * 0.5,
        on_curve: true,
    }
}

fn contour_segments(contour: &[Point], emit: &mut impl FnMut(Segment)) {
    let n = contour.len();
    if n < 2 {
        return;
    }
    // Start on a point of the curve. A contour made only of control points
    // starts half way between the first two.
    let (start, first, count) = match contour.iter().position(|p| p.on_curve) {
        Some(i) => (contour[i], i + 1, n - 1),
        None => (midpoint(contour[0], contour[1]), 1, n),
    };
    let mut current = start;
    let mut control: Option<Point> = None;
    for k in 0..count {
        let p = contour[(first + k) % n];
        match (control, p.on_curve) {
            (None, true) => {
                emit(Segment::Line(current, p));
                current = p;
            }
            (None, false) => control = Some(p),
            (Some(c), true) => {
                emit(Segment::Quad(current, c, p));
                current = p;
                control = None;
            }
            (Some(c), false) => {
                let mid = midpoint(c, p);
                emit(Segment::Quad(current, c, mid));
                current = mid;
                control = Some(p);
            }
        }
    }
    match control {
        Some(c) => emit(Segment::Quad(current, c, start)),
        None => emit(Segment::Line(current, start)),
    }
}
