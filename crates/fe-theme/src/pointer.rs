//! Mouse pointer images: dark shapes with a white edge and a small shadow,
//! visible on any background.

use alloc::vec::Vec;
use fe_gfx::{Canvas, Color, FillRule, Join, Path, Stroke, Surface, Verb};

/// Width and height of a pointer image at scale 1.
pub const POINTER_SIZE: i32 = 32;

/// The pointer shapes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PointerShape {
    /// The usual arrow.
    #[default]
    Arrow,
    /// Over text.
    Text,
    /// Over links and buttons that open something.
    Hand,
    /// Moving a window or an object.
    Move,
    /// Resizing left and right.
    ResizeHorizontal,
    /// Resizing up and down.
    ResizeVertical,
    /// Resizing along the diagonal from the top left to the bottom right.
    ResizeNwse,
    /// Resizing along the diagonal from the bottom left to the top right.
    ResizeNesw,
    /// Busy. The only animated shape.
    Wait,
    /// Precise picking and drawing.
    Crosshair,
    /// Dropping or clicking is not possible here.
    NotAllowed,
}

impl PointerShape {
    /// Every shape.
    pub const ALL: [PointerShape; 11] = [
        PointerShape::Arrow,
        PointerShape::Text,
        PointerShape::Hand,
        PointerShape::Move,
        PointerShape::ResizeHorizontal,
        PointerShape::ResizeVertical,
        PointerShape::ResizeNwse,
        PointerShape::ResizeNesw,
        PointerShape::Wait,
        PointerShape::Crosshair,
        PointerShape::NotAllowed,
    ];

    /// A short name such as `resize-ew`.
    pub const fn name(self) -> &'static str {
        match self {
            PointerShape::Arrow => "arrow",
            PointerShape::Text => "text",
            PointerShape::Hand => "hand",
            PointerShape::Move => "move",
            PointerShape::ResizeHorizontal => "resize-ew",
            PointerShape::ResizeVertical => "resize-ns",
            PointerShape::ResizeNwse => "resize-nwse",
            PointerShape::ResizeNesw => "resize-nesw",
            PointerShape::Wait => "wait",
            PointerShape::Crosshair => "crosshair",
            PointerShape::NotAllowed => "not-allowed",
        }
    }

    /// The shape of that name.
    pub fn from_name(name: &str) -> Option<PointerShape> {
        PointerShape::ALL.into_iter().find(|s| s.name() == name)
    }
}

/// A rendered pointer.
#[derive(Debug)]
pub struct Pointer {
    /// Premultiplied pixels, `POINTER_SIZE` times the scale on each side.
    pub image: Surface<'static>,
    /// Column of the pixel that does the pointing.
    pub hot_x: i32,
    /// Line of that pixel.
    pub hot_y: i32,
}

/// Outline and marks of one shape, in logical units around its hot spot.
#[derive(Default)]
struct Art {
    /// Areas, drawn dark.
    body: Path,
    /// Lines, drawn dark, with one width.
    lines: Path,
    width: f32,
    /// Light lines on top of the body, such as the gaps between fingers.
    light: Path,
    /// A coloured arc, for the busy shapes.
    spark: Path,
}

const DARK: Color = Color::hex(0x14181D);
const EDGE: Color = Color::hex(0xFFFFFF);
const SPARK: Color = Color::hex(0xE08A5E);
/// How far the white edge reaches beyond the shape.
const EDGE_WIDTH: f32 = 1.3;

fn svg(data: &str) -> Path {
    // Constant data, checked by the tests below.
    Path::from_svg(data).unwrap_or_default()
}

/// Turns a path around the origin and moves it to `x`, `y`.
fn place(path: &Path, turn: f32, x: f32, y: f32) -> Path {
    let (sin, cos) = (libm::sinf(turn), libm::cosf(turn));
    let at = |p: fe_gfx::Point| (x + p.x * cos - p.y * sin, y + p.x * sin + p.y * cos);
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

/// The art of a shape and where its hot spot lies in the image.
fn art(shape: PointerShape, phase: f32) -> (Art, f32, f32) {
    let mut a = Art {
        width: 1.5,
        ..Art::default()
    };
    // Shapes that point with their middle centre on a pixel.
    let middle = (15.5, 15.5);
    const DOUBLE: &str = "M-10 0l4.500-4.500v3.300h11v-3.300L10 0L5.500 4.500V1.200h-11v3.300z";
    let turn = core::f32::consts::FRAC_PI_4;
    let hot = match shape {
        PointerShape::Arrow => {
            a.body = svg("M0 0v17l4.200-4 2.700 6.400 3.300-1.400-2.700-6.200h5.800z");
            (8.0, 6.0)
        }
        PointerShape::Text => {
            a.lines = svg(
                "M-3.500-8c2 0 3.500.8 3.500 2.500v11c0 1.7-1.500 2.500-3.500 2.500M3.500-8C1.500-8 0-7.200 0-5.500M3.500 8C1.500 8 0 7.200 0 5.500M-1.800 0h3.600",
            );
            a.width = 1.4;
            middle
        }
        PointerShape::Hand => {
            a.body = svg(
                "M-1.800 1.800a1.800 1.800 0 0 1 3.600 0V8a1.600 1.600 0 0 1 3.200.200V9a1.600 1.600 0 0 1 3.100.300V10a1.500 1.500 0 0 1 3 .200V14c0 4-2.500 6.800-6.300 6.800H3c-2.400 0-3.800-1-5.200-3L-5.600 12.800a1.700 1.700 0 0 1 2.600-2.200l1.200 1.200z",
            );
            a.light = svg("M1.800 8.500v3M5 9.500v2.500M8.100 10.500v2");
            (13.0, 5.0)
        }
        PointerShape::Move => {
            a.body = svg(
                "M0-10.500L3.800-6.200H1.100V-1.100H6.200V-3.800L10.500 0L6.200 3.800V1.100H1.100V6.200H3.800L0 10.500L-3.800 6.200H-1.100V1.100H-6.200V3.800L-10.500 0L-6.200-3.800V-1.100H-1.100V-6.200H-3.800z",
            );
            (16.0, 16.0)
        }
        PointerShape::ResizeHorizontal => {
            a.body = svg(DOUBLE);
            (16.0, 16.0)
        }
        PointerShape::ResizeVertical => {
            a.body = place(&svg(DOUBLE), 2.0 * turn, 0.0, 0.0);
            (16.0, 16.0)
        }
        PointerShape::ResizeNwse => {
            a.body = place(&svg(DOUBLE), turn, 0.0, 0.0);
            (16.0, 16.0)
        }
        PointerShape::ResizeNesw => {
            a.body = place(&svg(DOUBLE), -turn, 0.0, 0.0);
            (16.0, 16.0)
        }
        PointerShape::Wait => {
            a.lines.circle(0.0, 0.0, 7.5);
            a.width = 3.2;
            let start = phase * core::f32::consts::TAU;
            a.spark.arc(0.0, 0.0, 7.5, start, 1.9);
            (16.0, 16.0)
        }
        PointerShape::Crosshair => {
            a.lines = svg("M0-9.500V-3M0 3v6.500M-9.500 0H-3M3 0h6.500M0 0h.01");
            a.width = 1.4;
            middle
        }
        PointerShape::NotAllowed => {
            a.lines.circle(0.0, 0.0, 7.5);
            let cut = svg("M-5.300-5.300L5.300 5.300");
            for &verb in cut.verbs() {
                match verb {
                    Verb::Move(p) => a.lines.move_to(p.x, p.y),
                    Verb::Line(p) => a.lines.line_to(p.x, p.y),
                    _ => {}
                }
            }
            a.width = 2.4;
            (16.0, 16.0)
        }
    };
    (a, hot.0, hot.1)
}

/// Draws the whole silhouette, shape and edge, in one colour.
fn silhouette(canvas: &mut Canvas<'_>, a: &Art, color: Color) {
    if !a.body.is_empty() {
        let pen = Stroke::new(EDGE_WIDTH * 2.0).join(Join::Round);
        canvas.stroke_path(&a.body, &pen, color);
        canvas.fill_path(&a.body, FillRule::NonZero, color);
    }
    if !a.lines.is_empty() {
        canvas.stroke_path(&a.lines, &Stroke::round(a.width + EDGE_WIDTH * 2.0), color);
    }
}

/// Blurs a black silhouette: two passes of a box over the alpha channel.
/// Pixels outside the image count as empty.
fn soften(image: &mut Surface<'_>, radius: usize) {
    let (w, h, stride) = (
        image.width() as usize,
        image.height() as usize,
        image.stride(),
    );
    let mut alpha: Vec<u32> = (0..w * h)
        .map(|i| image.pixels()[(i / w) * stride + i % w] >> 24)
        .collect();
    let mut line = alloc::vec![0u32; w.max(h)];
    let window = 2 * radius as u32 + 1;
    for _ in 0..2 {
        // First along the lines, then down the columns.
        for (count, length, step, next) in [(h, w, 1, w), (w, h, w, 1)] {
            for n in 0..count {
                let start = n * next;
                for (i, v) in line.iter_mut().take(length).enumerate() {
                    *v = alpha[start + i * step];
                }
                for i in 0..length {
                    let from = i.saturating_sub(radius);
                    let to = (i + radius + 1).min(length);
                    let sum: u32 = line[from..to].iter().sum();
                    alpha[start + i * step] = (sum + window / 2) / window;
                }
            }
        }
    }
    for (i, &a) in alpha.iter().enumerate() {
        image.pixels_mut()[(i / w) * stride + i % w] = a << 24;
    }
}

/// Renders a pointer at a display scale from 1 to 4.
///
/// `phase` turns the arc of [`PointerShape::Wait`], one whole turn for each
/// step of 1. Pass 0 for the other shapes and when motion is reduced.
pub fn pointer(shape: PointerShape, scale: f32, phase: f32) -> Pointer {
    let scale = if scale.is_finite() {
        scale.clamp(1.0, 4.0)
    } else {
        1.0
    };
    let phase = if phase.is_finite() {
        phase - libm::floorf(phase)
    } else {
        0.0
    };
    let side = libm::roundf(POINTER_SIZE as f32 * scale) as i32;
    let (mut a, hot_x, hot_y) = art(shape, phase);
    a.body = place(&a.body, 0.0, hot_x, hot_y);
    a.lines = place(&a.lines, 0.0, hot_x, hot_y);
    a.light = place(&a.light, 0.0, hot_x, hot_y);
    a.spark = place(&a.spark, 0.0, hot_x, hot_y);

    // The shadow is the silhouette, blurred and a little lower.
    let mut image = Surface::new(side, side);
    {
        let mut canvas = image.canvas();
        canvas.scale(scale);
        canvas.translate(0.0, 1.2);
        silhouette(&mut canvas, &a, Color::rgba(0, 0, 0, 90));
    }
    soften(&mut image, libm::roundf(1.1 * scale).max(1.0) as usize);

    let mut canvas = image.canvas();
    canvas.scale(scale);
    silhouette(&mut canvas, &a, EDGE);
    if !a.body.is_empty() {
        canvas.fill_path(&a.body, FillRule::NonZero, DARK);
    }
    if !a.lines.is_empty() {
        canvas.stroke_path(&a.lines, &Stroke::round(a.width), DARK);
    }
    if !a.light.is_empty() {
        canvas.stroke_path(&a.light, &Stroke::round(0.9), EDGE);
    }
    if !a.spark.is_empty() {
        canvas.stroke_path(&a.spark, &Stroke::round(a.width), SPARK);
    }
    drop(canvas);

    Pointer {
        image,
        hot_x: libm::floorf(hot_x * scale) as i32,
        hot_y: libm::floorf(hot_y * scale) as i32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_shape_renders_with_its_hot_spot_inside() {
        for shape in PointerShape::ALL {
            for scale in [1.0, 1.25, 2.0] {
                let p = pointer(shape, scale, 0.0);
                let side = libm::roundf(POINTER_SIZE as f32 * scale) as i32;
                assert_eq!(p.image.width(), side);
                assert!(p.hot_x >= 0 && p.hot_x < side && p.hot_y >= 0 && p.hot_y < side);
                assert!(p.image.pixels().iter().any(|&v| v >> 24 == 255));
                // Nothing is cut off at the sides of the image.
                for i in 0..side {
                    for (x, y) in [(i, 0), (i, side - 1), (0, i), (side - 1, i)] {
                        let alpha = p.image.get(x, y).unwrap_or(0) >> 24;
                        assert!(alpha < 8, "{} touches the border", shape.name());
                    }
                }
            }
        }
    }

    #[test]
    fn the_arrow_points_with_its_tip() {
        let p = pointer(PointerShape::Arrow, 1.0, 0.0);
        let dark_or_edge = p.image.get(p.hot_x, p.hot_y).unwrap_or(0) >> 24;
        assert!(dark_or_edge > 200);
        // Nothing solid above and left of the tip.
        assert!(p.image.get(p.hot_x - 3, p.hot_y - 3).unwrap_or(0) >> 24 < 40);
    }

    #[test]
    fn only_the_busy_shape_moves() {
        let a = pointer(PointerShape::Wait, 1.0, 0.0);
        let b = pointer(PointerShape::Wait, 1.0, 0.5);
        let c = pointer(PointerShape::Wait, 1.0, 1.0);
        assert_ne!(a.image.pixels(), b.image.pixels());
        assert_eq!(a.image.pixels(), c.image.pixels());
        pointer(PointerShape::Wait, f32::NAN, f32::INFINITY);
    }

    #[test]
    fn names_round_trip() {
        for shape in PointerShape::ALL {
            assert_eq!(PointerShape::from_name(shape.name()), Some(shape));
        }
        assert_eq!(PointerShape::from_name("nothing"), None);
    }
}
