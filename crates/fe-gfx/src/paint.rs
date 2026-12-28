//! What a shape is filled with.

use crate::color::Color;
use crate::geom::{Point, RectF, round};
use crate::image::Image;
use crate::pixel;
use crate::resample::Resampler;
use alloc::boxed::Box;
use alloc::vec::Vec;

/// How painted pixels combine with the pixels already there.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BlendMode {
    /// The paint covers what is below as far as its alpha says.
    #[default]
    SourceOver,
    /// The paint replaces what is below, alpha included. At anti-aliased edges
    /// old and new pixels are mixed by coverage.
    Copy,
}

/// Four tables, one for each position of a 2 x 2 dither pattern. The dither
/// hides the bands a slow gradient would otherwise show with 8 bits.
type Table = [[u32; 256]; 4];

fn table(stops: &[(f32, Color)]) -> Box<Table> {
    // Offsets are limited to 0..1 and may not run backwards.
    let mut list: Vec<(f32, [f32; 4])> = Vec::with_capacity(stops.len());
    let mut last = 0.0f32;
    for &(offset, color) in stops {
        last = offset.clamp(0.0, 1.0).max(last);
        // Whole numbers at the stops, so that equal stops give one flat colour.
        let premultiplied = |c: u8| pixel::mul_div_255(u32::from(c), u32::from(color.a)) as f32;
        list.push((
            last,
            [
                premultiplied(color.b),
                premultiplied(color.g),
                premultiplied(color.r),
                f32::from(color.a),
            ],
        ));
    }
    let mut out = Box::new([[0u32; 256]; 4]);
    let Some(&(first_offset, first)) = list.first() else {
        return out;
    };
    let mut next = 0;
    for i in 0..256 {
        let t = i as f32 / 255.0;
        while next < list.len() && list[next].0 <= t {
            next += 1;
        }
        let value = if t < first_offset {
            first
        } else if next >= list.len() {
            list[list.len() - 1].1
        } else {
            let (t0, a) = list[next - 1];
            let (t1, b) = list[next];
            let f = (t - t0) / (t1 - t0);
            core::array::from_fn(|c| a[c] + (b[c] - a[c]) * f)
        };
        for (entry, threshold) in out.iter_mut().zip([0.125, 0.625, 0.875, 0.375]) {
            entry[i] = value.iter().enumerate().fold(0, |p, (c, &v)| {
                p | ((v + threshold) as u32).min(255) << (8 * c)
            });
        }
    }
    out
}

/// Colours that change along a line. Outside the line the end colours go on.
/// Colours are interpolated with premultiplied alpha.
#[derive(Clone, Debug)]
pub struct LinearGradient {
    start: Point,
    end: Point,
    table: Box<Table>,
}

impl LinearGradient {
    /// A gradient from `start` to `end` with `(offset, colour)` stops, offsets
    /// running from 0 to 1. Without stops it paints nothing. When both points
    /// are equal it paints the last colour.
    pub fn new(start: (f32, f32), end: (f32, f32), stops: &[(f32, Color)]) -> LinearGradient {
        LinearGradient {
            start: Point::new(start.0, start.1),
            end: Point::new(end.0, end.1),
            table: table(stops),
        }
    }
}

/// Colours that change with the distance from a centre.
#[derive(Clone, Debug)]
pub struct RadialGradient {
    center: Point,
    radius: f32,
    table: Box<Table>,
}

impl RadialGradient {
    /// A gradient from the centre (offset 0) to `radius` (offset 1).
    pub fn new(center: (f32, f32), radius: f32, stops: &[(f32, Color)]) -> RadialGradient {
        RadialGradient {
            center: Point::new(center.0, center.1),
            radius,
            table: table(stops),
        }
    }
}

/// An image stretched over a rectangle, for filling any shape with it. Outside
/// the rectangle the edge pixels go on.
#[derive(Clone, Copy, Debug)]
pub struct ImagePaint<'a> {
    /// The pixels to paint with.
    pub image: Image<'a>,
    /// Where the whole image lies, in logical coordinates.
    pub dst: RectF,
}

impl<'a> ImagePaint<'a> {
    /// Stretches `image` over `dst`.
    pub fn new(image: Image<'a>, dst: impl Into<RectF>) -> ImagePaint<'a> {
        ImagePaint {
            image,
            dst: dst.into(),
        }
    }
}

/// A source of colour. A [`Color`], a reference to a gradient or an
/// [`ImagePaint`] converts into it, so drawing calls accept any of them.
#[derive(Clone, Copy, Debug)]
pub enum Paint<'a> {
    /// One colour.
    Solid(Color),
    /// A linear gradient.
    Linear(&'a LinearGradient),
    /// A radial gradient.
    Radial(&'a RadialGradient),
    /// A stretched image.
    Image(ImagePaint<'a>),
}

impl From<Color> for Paint<'_> {
    fn from(c: Color) -> Self {
        Paint::Solid(c)
    }
}

impl<'a> From<&'a LinearGradient> for Paint<'a> {
    fn from(g: &'a LinearGradient) -> Self {
        Paint::Linear(g)
    }
}

impl<'a> From<&'a RadialGradient> for Paint<'a> {
    fn from(g: &'a RadialGradient) -> Self {
        Paint::Radial(g)
    }
}

impl<'a> From<ImagePaint<'a>> for Paint<'a> {
    fn from(p: ImagePaint<'a>) -> Self {
        Paint::Image(p)
    }
}

/// The mapping from logical to device coordinates.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Transform {
    pub scale: f32,
    pub tx: f32,
    pub ty: f32,
}

/// Device coordinates are kept within this distance so that later arithmetic
/// stays finite.
pub(crate) const LIMIT: f32 = 1.0e7;

impl Transform {
    pub const IDENTITY: Transform = Transform {
        scale: 1.0,
        tx: 0.0,
        ty: 0.0,
    };

    pub fn point(&self, p: Point) -> Point {
        let limit = |v: f32| {
            if v.is_nan() {
                0.0
            } else {
                v.clamp(-LIMIT, LIMIT)
            }
        };
        Point::new(
            limit(p.x * self.scale + self.tx),
            limit(p.y * self.scale + self.ty),
        )
    }

    pub fn rect(&self, r: RectF) -> RectF {
        if r.is_empty() {
            return RectF::default();
        }
        let a = self.point(Point::new(r.x, r.y));
        let b = self.point(Point::new(r.right(), r.bottom()));
        RectF::from_edges(a.x, a.y, b.x, b.y)
    }
}

/// A paint prepared for one drawing call, in device coordinates. It lives on
/// the stack for the duration of the call, so the large variant costs nothing.
#[allow(clippy::large_enum_variant)]
pub(crate) enum Shader<'a> {
    Solid(u32),
    /// `t = a * x + b * y + c` at pixel centres.
    Linear {
        table: &'a Table,
        a: f32,
        b: f32,
        c: f32,
    },
    Radial {
        table: &'a Table,
        cx: f32,
        cy: f32,
        inverse: f32,
    },
    /// An image shown at its own size, with its corner at `x`, `y`.
    Copy {
        image: Image<'a>,
        x: i32,
        y: i32,
    },
    Image {
        image: Image<'a>,
        sampler: Resampler,
        /// First line of the stretched image.
        y: i32,
        /// First device column the sampler produces.
        left: i32,
        line: Vec<u32>,
        /// Which row `line` holds.
        row: Option<i32>,
    },
}

impl<'a> Shader<'a> {
    /// Prepares `paint`. Only device columns `left..right` will be asked for.
    pub fn new(paint: Paint<'a>, transform: Transform, left: i32, right: i32) -> Shader<'a> {
        match paint {
            Paint::Solid(c) => Shader::Solid(c.premultiplied()),
            Paint::Linear(g) => {
                let p0 = transform.point(g.start);
                let p1 = transform.point(g.end);
                let (vx, vy) = (p1.x - p0.x, p1.y - p0.y);
                let length = vx * vx + vy * vy;
                if !(length > 1.0e-6 && g.start.is_finite() && g.end.is_finite()) {
                    return Shader::Solid(g.table[0][255]);
                }
                let (a, b) = (vx / length, vy / length);
                Shader::Linear {
                    table: &g.table,
                    a,
                    b,
                    c: -(p0.x * a + p0.y * b),
                }
            }
            Paint::Radial(g) => {
                let center = transform.point(g.center);
                let radius = g.radius * transform.scale;
                if !(radius > 1.0e-3 && radius.is_finite()) {
                    return Shader::Solid(g.table[0][255]);
                }
                Shader::Radial {
                    table: &g.table,
                    cx: center.x,
                    cy: center.y,
                    inverse: 1.0 / radius,
                }
            }
            Paint::Image(p) => {
                let dst = transform.rect(p.dst).round();
                let width = right.saturating_sub(left);
                if dst.is_empty() || p.image.is_empty() || width <= 0 {
                    return Shader::Solid(0);
                }
                if dst.w == p.image.width() && dst.h == p.image.height() {
                    return Shader::Copy {
                        image: p.image,
                        x: dst.x,
                        y: dst.y,
                    };
                }
                let columns = left.saturating_sub(dst.x)..right.saturating_sub(dst.x);
                Shader::Image {
                    image: p.image,
                    sampler: Resampler::new(&p.image, dst.w, dst.h, columns),
                    y: dst.y,
                    left,
                    line: alloc::vec![0; width as usize],
                    row: None,
                }
            }
        }
    }

    /// Writes the paint for the pixels starting at `x`, `y`.
    pub fn shade(&mut self, x: i32, y: i32, out: &mut [u32]) {
        match self {
            Shader::Solid(p) => out.fill(*p),
            Shader::Copy {
                image,
                x: left,
                y: top,
            } => {
                let row = image.row(y.saturating_sub(*top).clamp(0, image.height() - 1));
                // Columns of `out` before, on and after the image.
                let start = i64::from(*left) - i64::from(x);
                let before = start.clamp(0, out.len() as i64) as usize;
                let after = (start + row.len() as i64).clamp(0, out.len() as i64) as usize;
                out[..before].fill(row[0]);
                if before < after {
                    let from = (before as i64 - start) as usize;
                    out[before..after].copy_from_slice(&row[from..from + after - before]);
                }
                out[after..].fill(row[row.len() - 1]);
            }
            Shader::Linear { table, a, b, c } => {
                let pair = [
                    &table[((y & 1) * 2) as usize],
                    &table[((y & 1) * 2 + 1) as usize],
                ];
                // The table position in 32.32 fixed point. The float to
                // integer conversion saturates and turns NaN into 0, and the
                // limits leave room to step across the widest surface. The
                // position is counted from column 0, so a pixel gets the same
                // colour wherever the run begins.
                let fixed = |v: f32| (f64::from(v) * 255.0 * 4_294_967_296.0) as i64;
                let limit = 1i64 << 62;
                let step = fixed(*a).clamp(-limit >> 16, limit >> 16);
                let origin = *a * 0.5 + *b * (y as f32 + 0.5) + *c;
                let mut at = fixed(origin).clamp(-limit, limit) + (1 << 31) + step * i64::from(x);
                let index = |at: i64| (at >> 32).clamp(0, 255) as usize;
                let odd = (x & 1) as usize;
                if step == 0 {
                    // A vertical gradient repeats every two pixels.
                    let values = [pair[odd][index(at)], pair[odd ^ 1][index(at)]];
                    for (i, o) in out.iter_mut().enumerate() {
                        *o = values[i & 1];
                    }
                    return;
                }
                for (i, o) in out.iter_mut().enumerate() {
                    *o = pair[(i ^ odd) & 1][index(at)];
                    at += step;
                }
            }
            Shader::Radial {
                table,
                cx,
                cy,
                inverse,
            } => {
                let dy = y as f32 + 0.5 - *cy;
                let pair = [
                    &table[((y & 1) * 2) as usize],
                    &table[((y & 1) * 2 + 1) as usize],
                ];
                for (i, o) in out.iter_mut().enumerate() {
                    let px = x.wrapping_add(i as i32);
                    let dx = px as f32 + 0.5 - *cx;
                    // Not `clamp`: max and min turn NaN into 0.
                    #[allow(clippy::manual_clamp)]
                    let t = (libm::sqrtf(dx * dx + dy * dy) * *inverse)
                        .max(0.0)
                        .min(1.0);
                    *o = pair[(px & 1) as usize][(t * 255.0 + 0.5) as usize & 255];
                }
            }
            Shader::Image {
                image,
                sampler,
                y: top,
                left,
                line,
                row,
            } => {
                // A line of a shape arrives in many pieces, resize it once.
                if *row != Some(y) {
                    sampler.row(image, y.saturating_sub(*top), line);
                    *row = Some(y);
                }
                let start = (x - *left) as usize;
                out.copy_from_slice(&line[start..start + out.len()]);
            }
        }
    }
}

/// Puts rows of coverage on a surface.
///
/// Every call must lie inside the surface. Callers clip first.
pub(crate) struct Painter<'c, 'p> {
    pub data: &'c mut [u32],
    pub stride: usize,
    pub shader: Shader<'p>,
    pub blend: BlendMode,
    pub scratch: &'c mut Vec<u32>,
}

/// Receives the pixels a shape covers, row by row.
pub(crate) trait Sink {
    /// Pixels `x0..x1` of line `y` all have the same coverage.
    fn run(&mut self, y: i32, x0: i32, x1: i32, coverage: u8);
    /// Coverage for the pixels from `x0` on line `y`.
    fn mask(&mut self, y: i32, x0: i32, coverage: &[u8]);
}

impl Painter<'_, '_> {
    fn shaded(&mut self, y: i32, x0: i32, len: usize) {
        self.scratch.resize(len, 0);
        self.shader.shade(x0, y, self.scratch);
    }
}

impl Sink for Painter<'_, '_> {
    fn run(&mut self, y: i32, x0: i32, x1: i32, coverage: u8) {
        if coverage == 0 || x1 <= x0 {
            return;
        }
        let start = y as usize * self.stride + x0 as usize;
        let len = (x1 - x0) as usize;
        if let Shader::Solid(color) = self.shader {
            let dst = &mut self.data[start..start + len];
            match self.blend {
                BlendMode::SourceOver => {
                    pixel::fill_over(dst, pixel::scale(color, u32::from(coverage)));
                }
                BlendMode::Copy => pixel::fill_copy(dst, color, coverage),
            }
            return;
        }
        self.shaded(y, x0, len);
        let dst = &mut self.data[start..start + len];
        match self.blend {
            BlendMode::SourceOver => pixel::blend_row_opacity(dst, self.scratch, coverage),
            BlendMode::Copy => pixel::copy_row(dst, self.scratch, coverage),
        }
    }

    fn mask(&mut self, y: i32, x0: i32, coverage: &[u8]) {
        let start = y as usize * self.stride + x0 as usize;
        let len = coverage.len();
        if let Shader::Solid(color) = self.shader {
            let dst = &mut self.data[start..start + len];
            match self.blend {
                BlendMode::SourceOver => pixel::fill_over_mask(dst, color, coverage),
                BlendMode::Copy => pixel::fill_copy_mask(dst, color, coverage),
            }
            return;
        }
        self.shaded(y, x0, len);
        let dst = &mut self.data[start..start + len];
        match self.blend {
            BlendMode::SourceOver => pixel::blend_row_mask(dst, self.scratch, coverage),
            BlendMode::Copy => pixel::copy_row_mask(dst, self.scratch, coverage),
        }
    }
}

/// Snaps the edges of a device rectangle to whole pixels. A rectangle that is
/// not empty stays at least one pixel wide and high, so hairlines survive.
pub(crate) fn snap(r: RectF) -> RectF {
    if r.is_empty() {
        return RectF::default();
    }
    let x0 = round(r.x);
    let y0 = round(r.y);
    let x1 = round(r.right()).max(x0.saturating_add(1));
    let y1 = round(r.bottom()).max(y0.saturating_add(1));
    RectF::from_edges(x0 as f32, y0 as f32, x1 as f32, y1 as f32)
}
