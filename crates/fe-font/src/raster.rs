//! Scan conversion with exact area coverage.
//!
//! Every edge adds to each pixel it crosses the signed area it cuts from that
//! pixel. A running sum along the row then gives the covered fraction of every
//! pixel, without supersampling. Filling is non-zero.

use alloc::vec::Vec;

use crate::outline::{Outline, Point, Segment};

/// Largest glyph image in either direction, and in total.
const MAX_SIDE: usize = 2048;
const MAX_AREA: usize = 1 << 20;

/// An 8 bit coverage mask of a glyph or symbol.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GlyphImage {
    /// Column of the left edge relative to the drawing origin.
    pub left: i32,
    /// Row of the top edge relative to the baseline, negative is above it.
    /// Cell images measure from the top of the cell instead.
    pub top: i32,
    /// Width in pixels. Zero for glyphs without ink.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// `width * height` coverage values, row by row, 255 is fully covered.
    pub coverage: Vec<u8>,
}

impl GlyphImage {
    /// Coverage of one pixel of the image, 0 outside it.
    pub fn get(&self, x: u32, y: u32) -> u8 {
        if x >= self.width || y >= self.height {
            return 0;
        }
        self.coverage[(y * self.width + x) as usize]
    }
}

/// A reusable accumulation buffer for drawing straight and curved edges.
/// Coordinates are pixels with y growing downwards.
#[derive(Debug, Default)]
pub struct Rasterizer {
    /// `width + 2` cells per row, so that edges on the right border have
    /// somewhere to put their remainder.
    cells: Vec<f32>,
    width: usize,
    height: usize,
}

impl Rasterizer {
    /// A rasteriser without a buffer yet.
    pub fn new() -> Rasterizer {
        Rasterizer::default()
    }

    /// Start a new image. Returns false, leaving an empty image, when the size
    /// is above the limits.
    pub fn reset(&mut self, width: usize, height: usize) -> bool {
        let fits = width <= MAX_SIDE
            && height <= MAX_SIDE
            && width.checked_mul(height).is_some_and(|a| a <= MAX_AREA);
        (self.width, self.height) = if fits { (width, height) } else { (0, 0) };
        self.cells.clear();
        self.cells.resize((self.width + 2) * self.height, 0.0);
        fits
    }

    /// Add an edge. Parts outside the image are clipped in a way that keeps
    /// the inside of the shape correct.
    pub fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32) {
        if ![x0, y0, x1, y1].iter().all(|v| v.is_finite()) || y0 == y1 {
            return;
        }
        let (w, h) = (self.width as f32, self.height as f32);
        // Work from top to bottom and remember the direction in the sign.
        let (sign, x0, y0, x1, y1) = if y0 < y1 {
            (1.0, x0, y0, x1, y1)
        } else {
            (-1.0, x1, y1, x0, y0)
        };
        if y1 <= 0.0 || y0 >= h || w == 0.0 {
            return;
        }
        let slope = (x1 - x0) / (y1 - y0);
        let x_at = |y: f32| x0 + slope * (y - y0);
        let (top, bottom) = (y0.max(0.0), y1.min(h));
        let (xt, xb) = (
            if top == y0 { x0 } else { x_at(top) },
            if bottom == y1 { x1 } else { x_at(bottom) },
        );

        // Cut where the edge crosses the left and right borders. A piece that
        // lies outside becomes vertical on the border, which covers the same
        // pixels inside the image.
        let mut cuts = [1.0f32; 3];
        let mut count = 0;
        for border in [0.0, w] {
            if (xt < border) != (xb < border) && xt != xb {
                cuts[count] = ((border - xt) / (xb - xt)).clamp(0.0, 1.0);
                count += 1;
            }
        }
        if count == 2 && cuts[0] > cuts[1] {
            cuts.swap(0, 1);
        }
        let mut from = (xt, top);
        for &t in &cuts[..=count] {
            let to = if t >= 1.0 {
                (xb, bottom)
            } else {
                (xt + (xb - xt) * t, top + (bottom - top) * t)
            };
            self.clipped(sign, from.0.clamp(0.0, w), from.1, to.0.clamp(0.0, w), to.1);
            from = to;
        }
    }

    /// An edge already inside the image, running downwards.
    fn clipped(&mut self, sign: f32, x0: f32, y0: f32, x1: f32, y1: f32) {
        if y1 <= y0 {
            return;
        }
        let stride = self.width + 2;
        let slope = (x1 - x0) / (y1 - y0);
        let (x_min, x_max) = if x0 < x1 { (x0, x1) } else { (x1, x0) };
        let first = y0 as usize;
        let last = (libm::ceilf(y1) as usize).min(self.height);
        let mut x = x0;
        for row in first..last {
            let next_y = (row as f32 + 1.0).min(y1);
            let dy = next_y - (row as f32).max(y0);
            let next_x = (x0 + slope * (next_y - y0)).clamp(x_min, x_max);
            let cells = &mut self.cells[row * stride..][..stride];
            accumulate(cells, x.min(next_x), x.max(next_x), dy * sign);
            x = next_x;
        }
    }

    /// Add a quadratic curve with control point `(cx, cy)`.
    #[allow(clippy::too_many_arguments)]
    pub fn quad(&mut self, x0: f32, y0: f32, cx: f32, cy: f32, x1: f32, y1: f32) {
        // The distance between the curve and its chords shrinks with the
        // square of the number of pieces.
        const TOLERANCE: f32 = 0.03;
        let (dx, dy) = (x0 - 2.0 * cx + x1, y0 - 2.0 * cy + y1);
        let bend = libm::sqrtf(dx * dx + dy * dy);
        let pieces = libm::ceilf(libm::sqrtf(bend / (4.0 * TOLERANCE))).clamp(1.0, 100.0) as u32;
        let (mut px, mut py) = (x0, y0);
        for i in 1..=pieces {
            let (x, y) = if i == pieces {
                (x1, y1)
            } else {
                let t = i as f32 / pieces as f32;
                let u = 1.0 - t;
                (
                    u * u * x0 + 2.0 * u * t * cx + t * t * x1,
                    u * u * y0 + 2.0 * u * t * cy + t * t * y1,
                )
            };
            self.line(px, py, x, y);
            (px, py) = (x, y);
        }
    }

    /// Add all edges of an outline, placing each point with `map`.
    pub fn outline(&mut self, outline: &Outline, map: impl Fn(Point) -> (f32, f32)) {
        outline.for_each_segment(|segment| match segment {
            Segment::Line(a, b) => {
                let (a, b) = (map(a), map(b));
                self.line(a.0, a.1, b.0, b.1);
            }
            Segment::Quad(a, c, b) => {
                let (a, c, b) = (map(a), map(c), map(b));
                self.quad(a.0, a.1, c.0, c.1, b.0, b.1);
            }
        });
    }

    /// The finished mask, `width * height` bytes.
    pub fn coverage(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.width * self.height);
        if self.width == 0 {
            return out;
        }
        for row in self.cells.chunks_exact(self.width + 2) {
            let mut sum = 0.0f32;
            out.extend(row[..self.width].iter().map(|&cell| {
                sum += cell;
                (sum.abs().min(1.0) * 255.0 + 0.5) as u8
            }));
        }
        out
    }
}

/// Spread the area of one edge piece within one row. `height` is the signed
/// vertical extent, `x0 <= x1` the horizontal one.
fn accumulate(cells: &mut [f32], x0: f32, x1: f32, height: f32) {
    let x0_floor = libm::floorf(x0);
    let x1_ceil = libm::ceilf(x1);
    let first = x0_floor as usize;
    let end = x1_ceil as usize;
    if end <= first + 1 {
        // Within one pixel: a trapezoid, the rest spills into the next cell.
        let middle = 0.5 * (x0 + x1) - x0_floor;
        cells[first] += height - height * middle;
        cells[first + 1] += height * middle;
        return;
    }
    let per_pixel = 1.0 / (x1 - x0);
    let start_frac = x0 - x0_floor;
    let end_frac = x1 - x1_ceil + 1.0;
    let first_area = 0.5 * per_pixel * (1.0 - start_frac) * (1.0 - start_frac);
    let last_area = 0.5 * per_pixel * end_frac * end_frac;
    cells[first] += height * first_area;
    if end == first + 2 {
        cells[first + 1] += height * (1.0 - first_area - last_area);
    } else {
        let second = per_pixel * (1.5 - start_frac);
        cells[first + 1] += height * (second - first_area);
        for cell in &mut cells[first + 2..end - 1] {
            *cell += height * per_pixel;
        }
        let before_last = second + (end - first - 3) as f32 * per_pixel;
        cells[end - 1] += height * (1.0 - before_last - last_area);
    }
    cells[end] += height * last_area;
}
