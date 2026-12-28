//! The `glyf` and `loca` tables: simple and composite glyphs.

use alloc::vec::Vec;

use crate::error::FontError;
use crate::outline::Outline;
use crate::read::Data;

/// Limits for one glyph. Real fonts stay far below them.
const MAX_POINTS: usize = 20_000;
const MAX_CONTOURS: usize = 2_000;
const MAX_COMPONENTS: usize = 128;
const MAX_DEPTH: usize = 8;

const BAD: FontError = FontError::Malformed("glyph data");

/// Component flags.
const ARGS_ARE_WORDS: u16 = 0x0001;
const ARGS_ARE_XY: u16 = 0x0002;
const ROUND_XY: u16 = 0x0004;
const HAVE_SCALE: u16 = 0x0008;
const MORE_COMPONENTS: u16 = 0x0020;
const HAVE_XY_SCALE: u16 = 0x0040;
const HAVE_TWO_BY_TWO: u16 = 0x0080;
const USE_MY_METRICS: u16 = 0x0200;
const SCALED_OFFSET: u16 = 0x0800;
const UNSCALED_OFFSET: u16 = 0x1000;
// WE_HAVE_INSTRUCTIONS (0x0100) needs no handling because bytecode is not run,
// and OVERLAP_COMPOUND (0x0400) because filling is non-zero anyway.

/// Simple glyph point flags.
const ON_CURVE: u8 = 0x01;
const X_SHORT: u8 = 0x02;
const Y_SHORT: u8 = 0x04;
const REPEAT: u8 = 0x08;
const X_SAME_OR_POSITIVE: u8 = 0x10;
const Y_SAME_OR_POSITIVE: u8 = 0x20;

#[derive(Clone, Copy)]
pub(crate) struct Glyf<'a> {
    pub(crate) glyf: Data<'a>,
    pub(crate) loca: Data<'a>,
    pub(crate) long_loca: bool,
    pub(crate) glyph_count: u16,
}

/// One entry of a composite glyph.
struct Component {
    glyph: u16,
    flags: u16,
    args: (i32, i32),
    /// xx, yx, xy, yy: x' = xx*x + xy*y and y' = yx*x + yy*y.
    matrix: [f32; 4],
}

struct Budget {
    components: usize,
}

impl<'a> Glyf<'a> {
    /// The bytes of one glyph. Glyphs without an outline give an empty slice.
    pub(crate) fn data(self, glyph: u16) -> Result<Data<'a>, FontError> {
        if glyph >= self.glyph_count {
            return Err(BAD);
        }
        let i = usize::from(glyph);
        let (start, end) = if self.long_loca {
            (self.loca.off32(i * 4), self.loca.off32(i * 4 + 4))
        } else {
            (
                self.loca.off16(i * 2).map(|v| v * 2),
                self.loca.off16(i * 2 + 2).map(|v| v * 2),
            )
        };
        let (start, end) = (start.ok_or(BAD)?, end.ok_or(BAD)?);
        let len = end.checked_sub(start).ok_or(BAD)?;
        self.glyf.slice(start, len).ok_or(BAD)
    }

    /// Bounding box stored in the glyph header: x min, y min, x max, y max.
    pub(crate) fn bounds(self, glyph: u16) -> Option<[i16; 4]> {
        let data = self.data(glyph).ok()?;
        Some([data.i16(2)?, data.i16(4)?, data.i16(6)?, data.i16(8)?])
    }

    /// The component that asks for its metrics to be used by the composite.
    pub(crate) fn metrics_component(self, glyph: u16) -> Option<u16> {
        let data = self.data(glyph).ok()?;
        if data.i16(0)? >= 0 {
            return None;
        }
        let mut at = 10;
        for _ in 0..MAX_COMPONENTS {
            let (component, next) = read_component(data, at)?;
            if component.flags & USE_MY_METRICS != 0 {
                return Some(component.glyph);
            }
            if component.flags & MORE_COMPONENTS == 0 {
                break;
            }
            at = next;
        }
        None
    }

    /// Replace `out` with the outline of a glyph in font units.
    pub(crate) fn outline(self, glyph: u16, out: &mut Outline) -> Result<(), FontError> {
        out.clear();
        let mut budget = Budget {
            components: MAX_COMPONENTS,
        };
        let result = self.append(glyph, out, 0, &mut budget);
        if result.is_err() {
            out.clear();
        }
        result
    }

    fn append(
        self,
        glyph: u16,
        out: &mut Outline,
        depth: usize,
        budget: &mut Budget,
    ) -> Result<(), FontError> {
        let data = self.data(glyph)?;
        if data.len() == 0 {
            return Ok(());
        }
        let contours = data.i16(0).ok_or(BAD)?;
        match usize::try_from(contours) {
            Ok(n) => append_simple(data, n, out),
            Err(_) => self.append_composite(data, out, depth, budget),
        }
    }

    fn append_composite(
        self,
        data: Data,
        out: &mut Outline,
        depth: usize,
        budget: &mut Budget,
    ) -> Result<(), FontError> {
        // Depth stops reference cycles, the component budget stops glyphs that
        // fan out exponentially.
        if depth >= MAX_DEPTH {
            return Err(FontError::TooComplex);
        }
        let first_point = out.points().len();
        let mut at = 10;
        loop {
            budget.components = budget
                .components
                .checked_sub(1)
                .ok_or(FontError::TooComplex)?;
            let (c, next) = read_component(data, at).ok_or(BAD)?;
            let child_start = out.points().len();
            self.append(c.glyph, out, depth + 1, budget)?;

            let [xx, yx, xy, yy] = c.matrix;
            for p in &mut out.points_mut()[child_start..] {
                (p.x, p.y) = (xx * p.x + xy * p.y, yx * p.x + yy * p.y);
            }

            let (dx, dy) = if c.flags & ARGS_ARE_XY != 0 {
                let (mut dx, mut dy) = (c.args.0 as f32, c.args.1 as f32);
                if c.flags & SCALED_OFFSET != 0 && c.flags & UNSCALED_OFFSET == 0 {
                    (dx, dy) = (xx * dx + xy * dy, yx * dx + yy * dy);
                }
                if c.flags & ROUND_XY != 0 {
                    (dx, dy) = (libm::roundf(dx), libm::roundf(dy));
                }
                (dx, dy)
            } else {
                // Point matching: put a point of the new component on a point
                // of what has been assembled so far.
                let parent = usize::try_from(c.args.0).map_err(|_| BAD)?;
                let child = usize::try_from(c.args.1).map_err(|_| BAD)?;
                let points = out.points();
                if parent >= child_start - first_point || child >= points.len() - child_start {
                    return Err(BAD);
                }
                let (a, b) = (points[first_point + parent], points[child_start + child]);
                (a.x - b.x, a.y - b.y)
            };
            for p in &mut out.points_mut()[child_start..] {
                p.x += dx;
                p.y += dy;
            }

            if c.flags & MORE_COMPONENTS == 0 {
                return Ok(());
            }
            at = next;
        }
    }
}

/// Parse the component record at `at` and return the offset of the next one.
fn read_component(data: Data, at: usize) -> Option<(Component, usize)> {
    let flags = data.u16(at)?;
    let glyph = data.u16(at + 2)?;
    let mut at = at + 4;
    let xy = flags & ARGS_ARE_XY != 0;
    let args = if flags & ARGS_ARE_WORDS != 0 {
        let args = if xy {
            (data.i16(at)?.into(), data.i16(at + 2)?.into())
        } else {
            (data.u16(at)?.into(), data.u16(at + 2)?.into())
        };
        at += 4;
        args
    } else {
        let (a, b) = (data.u8(at)?, data.u8(at + 1)?);
        at += 2;
        if xy {
            (i32::from(a as i8), i32::from(b as i8))
        } else {
            (i32::from(a), i32::from(b))
        }
    };
    let fixed = |at: usize| data.i16(at).map(|v| f32::from(v) / 16384.0);
    let mut matrix = [1.0, 0.0, 0.0, 1.0];
    if flags & HAVE_SCALE != 0 {
        let s = fixed(at)?;
        matrix = [s, 0.0, 0.0, s];
        at += 2;
    } else if flags & HAVE_XY_SCALE != 0 {
        matrix = [fixed(at)?, 0.0, 0.0, fixed(at + 2)?];
        at += 4;
    } else if flags & HAVE_TWO_BY_TWO != 0 {
        matrix = [fixed(at)?, fixed(at + 2)?, fixed(at + 4)?, fixed(at + 6)?];
        at += 8;
    }
    Some((
        Component {
            glyph,
            flags,
            args,
            matrix,
        },
        at,
    ))
}

fn append_simple(data: Data, contours: usize, out: &mut Outline) -> Result<(), FontError> {
    if contours == 0 {
        return Ok(());
    }
    if out.contour_count() + contours > MAX_CONTOURS {
        return Err(FontError::TooComplex);
    }
    let mut ends = Vec::with_capacity(contours);
    let mut point_count = 0usize;
    for i in 0..contours {
        let end = data.off16(10 + i * 2).ok_or(BAD)? + 1;
        if end <= point_count {
            return Err(BAD);
        }
        point_count = end;
        ends.push(end);
    }
    if out.points().len() + point_count > MAX_POINTS {
        return Err(FontError::TooComplex);
    }

    let instructions_at = 10 + contours * 2;
    let mut at = instructions_at + 2 + data.off16(instructions_at).ok_or(BAD)?;

    let mut flags = Vec::with_capacity(point_count);
    while flags.len() < point_count {
        let flag = data.u8(at).ok_or(BAD)?;
        at += 1;
        let mut times = 1;
        if flag & REPEAT != 0 {
            times += usize::from(data.u8(at).ok_or(BAD)?);
            at += 1;
        }
        if flags.len() + times > point_count {
            return Err(BAD);
        }
        flags.extend(core::iter::repeat_n(flag, times));
    }

    let mut axis = |short: u8, same_or_positive: u8| -> Result<Vec<i32>, FontError> {
        let mut value = 0i32;
        let mut values = Vec::with_capacity(point_count);
        for &flag in &flags {
            if flag & short != 0 {
                let d = i32::from(data.u8(at).ok_or(BAD)?);
                at += 1;
                value += if flag & same_or_positive != 0 { d } else { -d };
            } else if flag & same_or_positive == 0 {
                value = value.saturating_add(i32::from(data.i16(at).ok_or(BAD)?));
                at += 2;
            }
            // Coordinates of a real glyph fit in 16 bits. Clamping keeps the
            // running sum of a hostile one finite and small.
            value = value.clamp(-0x10000, 0x10000);
            values.push(value);
        }
        Ok(values)
    };
    let xs = axis(X_SHORT, X_SAME_OR_POSITIVE)?;
    let ys = axis(Y_SHORT, Y_SAME_OR_POSITIVE)?;

    let mut start = 0;
    for end in ends {
        for i in start..end {
            out.push(xs[i] as f32, ys[i] as f32, flags[i] & ON_CURVE != 0);
        }
        out.close();
        start = end;
    }
    Ok(())
}
