//! Characters drawn from geometry: box drawing, blocks, scan lines, braille,
//! arrows, common shapes and marks, and the box for missing glyphs.

use alloc::vec;
use alloc::vec::Vec;

use crate::boxdraw;
use crate::raster::{GlyphImage, Rasterizer};

/// Cells larger than this are not drawn.
const MAX_CELL: u32 = 1024;

/// Characters that must cover a terminal cell from edge to edge. They are
/// drawn from geometry even when a font has them.
pub(crate) fn fills_cell(c: char) -> bool {
    matches!(u32::from(c),
        0x2500..=0x259F | 0x23BA..=0x23BD | 0x2800..=0x28FF | 0xE0B0..=0xE0B3)
}

/// Whether [`cell_image`] has a shape for this character.
pub(crate) fn is_symbol(c: char) -> bool {
    fills_cell(c)
        || matches!(u32::from(c),
            0x2022 | 0x2190..=0x2199 | 0x21B5 | 0x21D0..=0x21D4 | 0x23CE
            | 0x25A0 | 0x25A1 | 0x25AA | 0x25AB | 0x25B2..=0x25C7 | 0x25CB | 0x25CF
            | 0x2605 | 0x2606 | 0x26A0 | 0x2713..=0x2718)
}

/// A pixel buffer of one cell with a few drawing operations.
pub(crate) struct Canvas {
    pub(crate) width: usize,
    pub(crate) height: usize,
    data: Vec<u8>,
    rasterizer: Rasterizer,
}

impl Canvas {
    fn new(width: usize, height: usize) -> Canvas {
        Canvas {
            width,
            height,
            data: vec![0; width * height],
            rasterizer: Rasterizer::new(),
        }
    }

    /// Set the pixels of a rectangle, clipped to the cell.
    pub(crate) fn fill(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, value: u8) {
        let clip = |v: i32, max: usize| (v.max(0) as usize).min(max);
        let (x0, x1) = (clip(x0, self.width), clip(x1, self.width));
        if x0 >= x1 {
            return;
        }
        for y in clip(y0, self.height)..clip(y1, self.height) {
            self.data[y * self.width + x0..y * self.width + x1].fill(value);
        }
    }

    /// Add a filled polygon with smooth edges. Where polygons overlap they
    /// merge, whatever direction their points run in.
    pub(crate) fn polygon(&mut self, points: &[(f32, f32)]) {
        let mut doubled_area = 0.0;
        for (i, a) in points.iter().enumerate() {
            let b = points[(i + 1) % points.len()];
            doubled_area += a.0 * b.1 - b.0 * a.1;
        }
        self.contour(points, doubled_area < 0.0);
    }

    fn contour(&mut self, points: &[(f32, f32)], reverse: bool) {
        if !self.rasterizer.reset(self.width, self.height) {
            return;
        }
        for (i, &a) in points.iter().enumerate() {
            let b = points[(i + 1) % points.len()];
            let (a, b) = if reverse { (b, a) } else { (a, b) };
            self.rasterizer.line(a.0, a.1, b.0, b.1);
        }
        for (pixel, add) in self.data.iter_mut().zip(self.rasterizer.coverage()) {
            *pixel = (*pixel).max(add);
        }
    }

    /// A line through `points` of the given thickness with square ends.
    pub(crate) fn stroke(&mut self, points: &[(f32, f32)], thickness: f32) {
        let half = thickness * 0.5;
        for pair in points.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            let (dx, dy) = (b.0 - a.0, b.1 - a.1);
            let length = libm::sqrtf(dx * dx + dy * dy);
            if length == 0.0 {
                continue;
            }
            // Unit vector along the line and the normal, both `half` long.
            let (ux, uy) = (dx / length * half, dy / length * half);
            self.polygon(&[
                (a.0 - ux - uy, a.1 - uy + ux),
                (b.0 + ux - uy, b.1 + uy + ux),
                (b.0 + ux + uy, b.1 + uy - ux),
                (a.0 - ux + uy, a.1 - uy - ux),
            ]);
        }
    }

    /// A disc, or a ring when `inner` is above zero.
    fn circle(&mut self, cx: f32, cy: f32, outer: f32, inner: f32) {
        const STEPS: usize = 32;
        let ring = |r: f32| -> [(f32, f32); STEPS] {
            core::array::from_fn(|i| {
                let a = core::f32::consts::TAU * i as f32 / STEPS as f32;
                (cx + r * libm::cosf(a), cy + r * libm::sinf(a))
            })
        };
        if !self.rasterizer.reset(self.width, self.height) {
            return;
        }
        let outside = ring(outer);
        let inside = ring(inner.max(0.0));
        for i in 0..STEPS {
            let j = (i + 1) % STEPS;
            self.rasterizer
                .line(outside[i].0, outside[i].1, outside[j].0, outside[j].1);
            if inner > 0.0 {
                self.rasterizer
                    .line(inside[j].0, inside[j].1, inside[i].0, inside[i].1);
            }
        }
        for (pixel, add) in self.data.iter_mut().zip(self.rasterizer.coverage()) {
            *pixel = (*pixel).max(add);
        }
    }
}

/// Draw `c` into a cell. `None`, or a character without a shape, gives the box
/// that marks a missing glyph. The image covers the whole cell and its `left`
/// and `top` are zero.
pub(crate) fn cell_image(c: Option<char>, width: u32, height: u32, baseline: u32) -> GlyphImage {
    let width = width.min(MAX_CELL);
    let height = height.min(MAX_CELL);
    let mut canvas = Canvas::new(width as usize, height as usize);
    if width > 0 && height > 0 {
        let drawn = c.is_some_and(|c| {
            boxdraw::draw(&mut canvas, c) || draw_symbol(&mut canvas, c, baseline as f32)
        });
        if !drawn {
            missing(&mut canvas, baseline as i32);
        }
    }
    GlyphImage {
        left: 0,
        top: 0,
        width,
        height,
        coverage: canvas.data,
    }
}

/// A hollow box the height of a capital.
fn missing(canvas: &mut Canvas, baseline: i32) {
    let (w, h) = (canvas.width as i32, canvas.height as i32);
    let thick = ((w + 5) / 10).max(1);
    let inset = i32::from(w > 4);
    let bottom = baseline.min(h);
    // Capitals are about 0.54 of a line high in Plex.
    let top = (bottom - (h * 9 / 16).max(3)).max(0);
    let (x0, x1) = (inset, (w - inset).max(inset + 1));
    canvas.fill(x0, top, x1, bottom, 255);
    canvas.fill(x0 + thick, top + thick, x1 - thick, bottom - thick, 0);
}

fn draw_symbol(canvas: &mut Canvas, c: char, baseline: f32) -> bool {
    let code = u32::from(c);
    let (w, h) = (canvas.width as f32, canvas.height as f32);
    match code {
        0x23BA..=0x23BD => scan_line(canvas, code - 0x23BA),
        0x2800..=0x28FF => braille(canvas, (code - 0x2800) as u8),
        0xE0B0..=0xE0B3 => powerline(canvas, code - 0xE0B0),
        _ => {
            // Stroke width of the text around, the axis that dashes and arrows
            // sit on, and the height of capitals.
            let t = libm::roundf(w / 8.0).max(1.0);
            let axis = libm::roundf(baseline - h * 0.26);
            let cap = libm::roundf(h * 0.54);
            let cx = w * 0.5;
            return draw_mark(canvas, code, (t, axis, cap, cx, baseline));
        }
    }
    true
}

fn scan_line(canvas: &mut Canvas, index: u32) {
    let (w, h) = (canvas.width as i32, canvas.height as i32);
    let t = ((w + 4) / 8).max(1);
    // Scan lines 1, 3, 7 and 9 of the old VT100 character cell.
    let y = (h - t) * [0, 1, 3, 4][index as usize] / 4;
    canvas.fill(0, y, w, y + t, 255);
}

fn braille(canvas: &mut Canvas, bits: u8) {
    let (w, h) = (canvas.width as i32, canvas.height as i32);
    let dot = (w / 4).min(h / 8).max(1);
    // Column and row of each bit.
    const DOTS: [(i32, i32); 8] = [
        (0, 0),
        (0, 1),
        (0, 2),
        (1, 0),
        (1, 1),
        (1, 2),
        (0, 3),
        (1, 3),
    ];
    for (bit, &(column, row)) in DOTS.iter().enumerate() {
        if bits & (1 << bit) != 0 {
            let x = w * (2 * column + 1) / 4 - dot / 2;
            let y = h * (2 * row + 1) / 8 - dot / 2;
            canvas.fill(x, y, x + dot, y + dot, 255);
        }
    }
}

/// The separators used by shell prompts.
fn powerline(canvas: &mut Canvas, index: u32) {
    let (w, h) = (canvas.width as f32, canvas.height as f32);
    let t = libm::roundf(w / 8.0).max(1.0);
    let (near, far) = if index < 2 { (0.0, w) } else { (w, 0.0) };
    let points = [(near, 0.0), (far, h * 0.5), (near, h)];
    if index.is_multiple_of(2) {
        canvas.polygon(&points);
    } else {
        canvas.stroke(&points, t);
    }
}

fn draw_mark(
    canvas: &mut Canvas,
    code: u32,
    (t, axis, cap, cx, baseline): (f32, f32, f32, f32, f32),
) -> bool {
    let w = canvas.width as f32;
    // Centre of a shape of the height of the text.
    let cy = axis;
    // Snap a stroke centre so that its edges land on pixel borders.
    let snap = |v: f32| libm::floorf(v - t * 0.5) + t * 0.5;
    let (mx, my) = (snap(cx), snap(cy));
    // Half size of full and small shapes. A clear column stays on both sides,
    // so that neighbours in a line of text do not run together.
    let r = (w * 0.5 - 1.0).max(1.5);
    let small = (w * 0.28).max(1.0);
    let head = (w * 0.36).max(2.0);

    match code {
        0x2190..=0x2199 | 0x21D0..=0x21D4 | 0x21B5 | 0x23CE => {
            let x0 = if w >= 6.0 {
                libm::roundf(w * 0.08).max(1.0)
            } else {
                0.0
            };
            let x1 = w - x0;
            let (y0, y1) = (baseline - cap, baseline);
            let d = r * 0.9;
            match code {
                0x2190 => arrow(canvas, (x1, my), (x0, my), t, head),
                0x2192 => arrow(canvas, (x0, my), (x1, my), t, head),
                0x2191 => arrow(canvas, (mx, y1), (mx, y0), t, head),
                0x2193 => arrow(canvas, (mx, y0), (mx, y1), t, head),
                0x2194 => {
                    arrow(canvas, (cx, my), (x0, my), t, head * 0.8);
                    arrow(canvas, (cx, my), (x1, my), t, head * 0.8);
                }
                0x2195 => {
                    let middle = (y0 + y1) * 0.5;
                    arrow(canvas, (mx, middle), (mx, y0 - 1.0), t, head);
                    arrow(canvas, (mx, middle), (mx, y1 + 1.0), t, head);
                }
                0x2196 => arrow(canvas, (cx + d, cy + d), (cx - d, cy - d), t, head),
                0x2197 => arrow(canvas, (cx - d, cy + d), (cx + d, cy - d), t, head),
                0x2198 => arrow(canvas, (cx - d, cy - d), (cx + d, cy + d), t, head),
                0x2199 => arrow(canvas, (cx + d, cy - d), (cx - d, cy + d), t, head),
                0x21B5 | 0x23CE => {
                    let right = x1 - t * 0.5;
                    canvas.stroke(&[(right, baseline - cap), (right, my)], t);
                    arrow(canvas, (right, my), (x0, my), t, head);
                }
                _ => double_arrow(canvas, code, (t, mx, my), (x0, x1, y0, y1)),
            }
        }
        0x2022 => canvas.circle(cx, cy, (w * 0.2).max(1.0), 0.0),
        0x25CF => canvas.circle(cx, cy, r, 0.0),
        0x25CB => canvas.circle(cx, cy, r, r - t),
        0x25A0 | 0x25A1 | 0x25AA | 0x25AB => {
            let half = libm::roundf(if code < 0x25AA { r } else { small });
            let (x, y) = (libm::roundf(cx) as i32, libm::roundf(cy) as i32);
            let half = half as i32;
            canvas.fill(x - half, y - half, x + half, y + half, 255);
            if code == 0x25A1 || code == 0x25AB {
                let t = t as i32;
                canvas.fill(x - half + t, y - half + t, x + half - t, y + half - t, 0);
            }
        }
        0x25B2..=0x25C5 => {
            // Up, right, pointer right, down, left, pointer left. Each has a
            // large filled, large hollow, small filled and small hollow form,
            // except the pointers which have two.
            let (direction, form) = match code {
                0x25B2..=0x25B5 => ((0.0, -1.0), code - 0x25B2),
                0x25B6..=0x25B9 => ((1.0, 0.0), code - 0x25B6),
                0x25BA..=0x25BB => ((1.0, 0.0), code - 0x25BA),
                0x25BC..=0x25BF => ((0.0, 1.0), code - 0x25BC),
                0x25C0..=0x25C3 => ((-1.0, 0.0), code - 0x25C0),
                _ => ((-1.0, 0.0), code - 0x25C4),
            };
            let size = if form < 2 { r } else { small * 1.1 };
            triangle(
                canvas,
                (cx, cy),
                direction,
                size,
                (form % 2 == 1).then_some(t),
            );
        }
        0x25C6 | 0x25C7 => {
            // The stroke of the hollow one reaches beyond its corners.
            let r = if code == 0x25C7 { r - t * 0.5 } else { r };
            let points = [(cx, cy - r), (cx + r, cy), (cx, cy + r), (cx - r, cy)];
            if code == 0x25C6 {
                canvas.polygon(&points);
            } else {
                canvas.stroke(&[points[0], points[1], points[2], points[3], points[0]], t);
            }
        }
        0x2605 | 0x2606 => star(canvas, (cx, cy), r * 1.1, (code == 0x2606).then_some(t)),
        0x2713 | 0x2714 => {
            let t = if code == 0x2714 { t * 1.8 } else { t * 1.2 };
            canvas.stroke(
                &[
                    (w * 0.12, baseline - cap * 0.42),
                    (w * 0.38, baseline - cap * 0.12),
                    (w * 0.9, baseline - cap * 0.85),
                ],
                t,
            );
        }
        0x2715..=0x2718 => {
            let t = if code % 2 == 0 { t * 1.8 } else { t * 1.2 };
            let d = w * 0.36;
            canvas.stroke(&[(cx - d, cy - d), (cx + d, cy + d)], t);
            canvas.stroke(&[(cx - d, cy + d), (cx + d, cy - d)], t);
        }
        0x26A0 => warning(canvas, t as i32, cap, baseline),
        _ => return false,
    }
    true
}

/// A filled triangle with the exclamation mark cut out of it. An outline
/// with the mark inside turns to mud at text sizes.
fn warning(canvas: &mut Canvas, t: i32, cap: f32, baseline: f32) {
    // A triangle whose width has the parity of the cut, so that the cut is in
    // whole columns and exactly in its middle.
    let w = canvas.width as i32 - (canvas.width as i32 - t).rem_euclid(2);
    let x = (w - t) / 2;
    let edge = w as f32 * 0.5;
    let top = baseline - cap - 1.0;
    canvas.polygon(&[
        (edge - 0.5, top),
        (edge + 0.5, top),
        (w as f32, baseline),
        (0.0, baseline),
    ]);
    let height = baseline - top;
    let row = |f: f32| libm::roundf(top + height * f) as i32;
    let foot = row(1.0) - t;
    canvas.fill(x, row(0.3), x + t, foot - 2 * t, 0);
    canvas.fill(x, foot - t, x + t, foot, 0);
}

/// A line with a filled head at `to`.
fn arrow(canvas: &mut Canvas, from: (f32, f32), to: (f32, f32), t: f32, head: f32) {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let length = libm::sqrtf(dx * dx + dy * dy);
    if length == 0.0 {
        return;
    }
    let (ux, uy) = (dx / length, dy / length);
    let head = head.min(length);
    let back = (to.0 - ux * head, to.1 - uy * head);
    let side = head * 0.8;
    canvas.polygon(&[
        to,
        (back.0 - uy * side, back.1 + ux * side),
        (back.0 + uy * side, back.1 - ux * side),
    ]);
    let end = (to.0 - ux * head * 0.8, to.1 - uy * head * 0.8);
    // The stroke extends by half a thickness at both ends.
    let start = (from.0 + ux * t * 0.5, from.1 + uy * t * 0.5);
    canvas.stroke(&[start, end], t);
}

/// U+21D0 to U+21D4: two parallel lines and an open head.
fn double_arrow(
    canvas: &mut Canvas,
    code: u32,
    (t, mx, my): (f32, f32, f32),
    (x0, x1, y0, y1): (f32, f32, f32, f32),
) {
    // Half the distance between the two lines: one empty row stays between
    // them and both sit on whole pixels.
    let gap = t;
    let width = canvas.width as f32;
    let reach = (gap + (width * 0.25).max(2.0)).min((width * 0.5 - t).max(2.0));
    let chevron = |canvas: &mut Canvas, tip: (f32, f32), (dx, dy): (f32, f32)| {
        // `(dx, dy)` points from the tip back along the arrow.
        let back = (tip.0 + dx * reach, tip.1 + dy * reach);
        canvas.stroke(
            &[
                (back.0 - dy * reach, back.1 + dx * reach),
                tip,
                (back.0 + dy * reach, back.1 - dx * reach),
            ],
            t,
        );
    };
    match code {
        0x21D1 | 0x21D3 => {
            let (tip, tail, back) = if code == 0x21D1 {
                (y0, y1, 1.0)
            } else {
                (y1, y0, -1.0)
            };
            for side in [-gap, gap] {
                canvas.stroke(&[(mx + side, tail), (mx + side, tip + back * gap)], t);
            }
            chevron(canvas, (mx, tip), (0.0, back));
        }
        _ => {
            let left = matches!(code, 0x21D0 | 0x21D4);
            let right = matches!(code, 0x21D2 | 0x21D4);
            let from = if left { x0 + gap } else { x0 };
            let to = if right { x1 - gap } else { x1 };
            for side in [-gap, gap] {
                canvas.stroke(&[(from, my + side), (to, my + side)], t);
            }
            if left {
                chevron(canvas, (x0, my), (1.0, 0.0));
            }
            if right {
                chevron(canvas, (x1, my), (-1.0, 0.0));
            }
        }
    }
}

/// An isosceles triangle pointing in `direction`, filled or with an outline of
/// the given width.
fn triangle(
    canvas: &mut Canvas,
    (cx, cy): (f32, f32),
    (dx, dy): (f32, f32),
    size: f32,
    outline: Option<f32>,
) {
    let tip = (cx + dx * size, cy + dy * size);
    let back = (cx - dx * size * 0.8, cy - dy * size * 0.8);
    let points = [
        tip,
        (back.0 - dy * size, back.1 + dx * size),
        (back.0 + dy * size, back.1 - dx * size),
    ];
    match outline {
        None => canvas.polygon(&points),
        Some(t) => canvas.stroke(&[points[0], points[1], points[2], points[0]], t),
    }
}

fn star(canvas: &mut Canvas, (cx, cy): (f32, f32), r: f32, outline: Option<f32>) {
    let points: [(f32, f32); 11] = core::array::from_fn(|i| {
        let radius = if i % 2 == 0 { r } else { r * 0.45 };
        let a = core::f32::consts::PI * (i % 10) as f32 / 5.0;
        (cx + radius * libm::sinf(a), cy - radius * libm::cosf(a))
    });
    match outline {
        None => canvas.polygon(&points[..10]),
        Some(t) => canvas.stroke(&points, t),
    }
}
