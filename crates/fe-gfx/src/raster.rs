//! Anti-aliasing by exact area coverage.
//!
//! For every line of pixels each edge adds, column by column, the part of the
//! pixel that lies to its right. A running sum along the line then gives the
//! winding weighted area of every pixel. Sums are kept in fixed point, so a
//! clipped drawing is bit for bit the same as a cropped one.

use crate::geom::{Point, Rect};
use crate::paint::Sink;
use alloc::vec::Vec;

/// Which areas of a path count as inside.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FillRule {
    /// Inside where the path winds around a point a non zero number of times.
    #[default]
    NonZero,
    /// Inside where a ray from the point crosses the path an odd number of
    /// times.
    EvenOdd,
}

/// Full coverage of one pixel in fixed point.
const ONE: i32 = 1 << 16;

#[derive(Clone, Copy)]
struct Edge {
    top: f32,
    bottom: f32,
    x_top: f32,
    x_bottom: f32,
    /// Change of x per line.
    slope: f32,
    /// 1 for an edge going down, -1 for one going up.
    direction: f32,
}

/// Collects the edges of a shape and turns them into coverage. The buffers are
/// kept between shapes.
#[derive(Default)]
pub(crate) struct Rasterizer {
    edges: Vec<Edge>,
    active: Vec<Edge>,
    cells: Vec<i32>,
    /// One bit per column whose cell may differ from zero.
    touched: Vec<u64>,
    coverage: Vec<u8>,
    min: Point,
    max: Point,
}

/// Coverage of a pixel to the right of an edge that crosses from `a` to `b`,
/// both measured from the left side of the pixel.
fn part_right_of(a: f32, b: f32) -> f32 {
    if b - a < 1.0e-3 {
        return (1.0 - (a + b) * 0.5).clamp(0.0, 1.0);
    }
    // The integral of clamp(1 - u, 0, 1) from 0 to u.
    let integral = |u: f32| {
        if u <= 0.0 {
            u
        } else if u >= 1.0 {
            0.5
        } else {
            u - 0.5 * u * u
        }
    };
    (integral(b) - integral(a)) / (b - a)
}

fn coverage_byte(sum: i32, rule: FillRule) -> u8 {
    let mut area = sum.unsigned_abs();
    let one = ONE as u32;
    match rule {
        FillRule::NonZero => area = area.min(one),
        FillRule::EvenOdd => {
            area &= 2 * one - 1;
            if area > one {
                area = 2 * one - area;
            }
        }
    }
    ((area * 255 + one / 2) >> 16) as u8
}

impl Rasterizer {
    /// Forgets all edges.
    pub fn reset(&mut self) {
        self.edges.clear();
        self.min = Point::new(f32::MAX, f32::MAX);
        self.max = Point::new(f32::MIN, f32::MIN);
    }

    /// Adds one edge in device coordinates, which must be finite.
    pub fn line(&mut self, from: Point, to: Point) {
        if !(from.is_finite() && to.is_finite()) {
            return;
        }
        let (a, b, direction) = if from.y <= to.y {
            (from, to, 1.0)
        } else {
            (to, from, -1.0)
        };
        // Level edges cover nothing.
        if b.y - a.y < 1.0e-6 {
            return;
        }
        self.min.x = self.min.x.min(a.x).min(b.x);
        self.max.x = self.max.x.max(a.x).max(b.x);
        self.min.y = self.min.y.min(a.y);
        self.max.y = self.max.y.max(b.y);
        self.edges.push(Edge {
            top: a.y,
            bottom: b.y,
            x_top: a.x,
            x_bottom: b.x,
            slope: (b.x - a.x) / (b.y - a.y),
            direction,
        });
    }

    /// Adds a closed polygon.
    pub fn polygon(&mut self, points: &[Point]) {
        if let (Some(&first), Some(&last)) = (points.first(), points.last()) {
            for pair in points.windows(2) {
                self.line(pair[0], pair[1]);
            }
            self.line(last, first);
        }
    }

    /// The pixels the edges can touch.
    pub fn bounds(&self) -> Rect {
        if self.edges.is_empty() {
            return Rect::EMPTY;
        }
        Rect::from_edges(
            libm::floorf(self.min.x) as i32,
            libm::floorf(self.min.y) as i32,
            (libm::ceilf(self.max.x) as i32).saturating_add(1),
            libm::ceilf(self.max.y) as i32,
        )
    }

    /// Sends the covered pixels inside `clip` to `sink`.
    pub fn fill(&mut self, clip: Rect, rule: FillRule, sink: &mut impl Sink) {
        let area = self.bounds().intersect(clip);
        if area.is_empty() {
            return;
        }
        let width = area.w as usize;
        self.cells.clear();
        self.cells.resize(width, 0);
        self.touched.clear();
        self.touched.resize(width.div_ceil(64), 0);
        self.edges.sort_unstable_by(|a, b| a.top.total_cmp(&b.top));
        self.active.clear();
        let mut next = 0;
        for y in area.y..area.bottom() {
            let (top, bottom) = (y as f32, y as f32 + 1.0);
            while next < self.edges.len() && self.edges[next].top < bottom {
                if self.edges[next].bottom > top {
                    self.active.push(self.edges[next]);
                }
                next += 1;
            }
            self.active.retain(|e| e.bottom > top);
            for i in 0..self.active.len() {
                let e = self.active[i];
                let from = e.top.max(top);
                let to = e.bottom.min(bottom);
                if to <= from {
                    continue;
                }
                let (low, high) = (e.x_top.min(e.x_bottom), e.x_top.max(e.x_bottom));
                let at = |y: f32| (e.x_top + (y - e.top) * e.slope).clamp(low, high);
                let (a, b) = (at(from), at(to));
                self.accumulate(area, a.min(b), a.max(b), (to - from) * e.direction);
            }
            self.emit(area, y, rule, sink);
        }
    }

    /// Adds one piece of an edge that stays inside a single line. It runs from
    /// `left` to `right` and covers `height` of the line, signed by direction.
    fn accumulate(&mut self, area: Rect, left: f32, right: f32, height: f32) {
        let low = libm::floorf(left) as i32;
        let high = libm::ceilf(right) as i32;
        if low >= area.right() {
            return;
        }
        let fixed = |v: f32| (v * ONE as f32 + 0.5f32.copysign(v)) as i32;
        if high < area.x {
            self.cells[0] = self.cells[0].wrapping_add(fixed(height));
            self.touched[0] |= 1;
            return;
        }
        let first = low.max(area.x);
        let last = high.min(area.right() - 1);
        let mut before = 0;
        for column in first..=last {
            let x = column as f32;
            let value = fixed(height * part_right_of(left - x, right - x));
            let cell = (column - area.x) as usize;
            self.cells[cell] = self.cells[cell].wrapping_add(value - before);
            self.touched[cell / 64] |= 1 << (cell % 64);
            before = value;
        }
    }

    /// Runs the sum along one line and clears the cells for the next.
    fn emit(&mut self, area: Rect, y: i32, rule: FillRule, sink: &mut impl Sink) {
        let mut sum = 0i32;
        let mut done = 0usize;
        for word in 0..self.touched.len() {
            let mut bits = core::mem::take(&mut self.touched[word]);
            while bits != 0 {
                let start = bits.trailing_zeros();
                let len = (!(bits >> start)).trailing_zeros();
                bits &= !((u64::MAX >> (64 - len)) << start);
                let first = word * 64 + start as usize;
                let end = first + len as usize;
                if first > done {
                    let c = coverage_byte(sum, rule);
                    if c != 0 {
                        sink.run(y, area.x + done as i32, area.x + first as i32, c);
                    }
                }
                self.coverage.clear();
                for cell in &mut self.cells[first..end] {
                    sum = sum.wrapping_add(core::mem::take(cell));
                    self.coverage.push(coverage_byte(sum, rule));
                }
                sink.mask(y, area.x + first as i32, &self.coverage);
                done = end;
            }
        }
        if done < area.w as usize {
            let c = coverage_byte(sum, rule);
            if c != 0 {
                sink.run(y, area.x + done as i32, area.right(), c);
            }
        }
    }
}
