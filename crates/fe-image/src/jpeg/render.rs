//! Chroma upsampling and colour conversion.
//!
//! Samples of a subsampled component sit in the middle of the pixels they
//! cover. Values in between are interpolated linearly in both directions.

use crate::error::Result;
use crate::image::{Image, opaque};
use crate::limits::Budget;
use alloc::vec::Vec;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ColorSpace {
    Gray,
    YCbCr,
    Rgb,
    /// 0 means no ink.
    Cmyk,
    /// As written by Adobe software: 255 means no ink.
    CmykInverted,
    /// The inverted form with the three colours transformed like YCbCr.
    Ycck,
}

pub(super) struct Plane<'a> {
    pub samples: &'a [u8],
    pub stride: usize,
    /// The part of the plane that carries picture.
    pub width: usize,
    pub height: usize,
    /// Sampling factors.
    pub h: usize,
    pub v: usize,
}

/// Working memory to bring one plane to the full size.
struct Upsampler {
    /// Two source rows blended, scaled by `2 * v_max`.
    mix: Vec<u16>,
    line: Vec<u8>,
}

/// Fills `out` from `mix` at twice the horizontal resolution: each output is
/// three parts the nearer and one part the farther source sample. `out` holds
/// `2 * mix.len()` samples, or one less.
#[inline]
fn double(mix: &[u16], out: &mut [u8], half: u32, scale: impl Fn(u32) -> u8) {
    let value = |near: u16, far: u16| scale(3 * u32::from(near) + u32::from(far) + half);
    let n = mix.len();
    // The ends repeat the outermost sample. Between them every source has both
    // neighbours, and that loop is worth keeping free of index checks.
    for (pair, w) in out
        .as_chunks_mut::<2>()
        .0
        .iter_mut()
        .skip(1)
        .zip(mix.windows(3))
    {
        pair[0] = value(w[1], w[0]);
        pair[1] = value(w[1], w[2]);
    }
    let edges = [0, n - 1];
    for i in edges {
        let left = value(mix[i], mix[i.saturating_sub(1)]);
        let right = value(mix[i], mix[(i + 1).min(n - 1)]);
        for (slot, v) in out.iter_mut().skip(2 * i).zip([left, right]) {
            *slot = v;
        }
    }
}

/// Source index and weight of the second sample for output position `i`, with
/// the weights adding up to `2 * max`.
#[inline]
fn position(i: usize, factor: usize, max: usize, size: usize) -> (usize, usize, u32) {
    let num = ((2 * i + 1) * factor) as isize - max as isize;
    let den = 2 * max as isize;
    let first = num.div_euclid(den);
    let clamp = |v: isize| v.clamp(0, size as isize - 1) as usize;
    (clamp(first), clamp(first + 1), num.rem_euclid(den) as u32)
}

impl Upsampler {
    /// Row `y` of the plane at full resolution, `width` samples.
    fn row<'s>(
        &'s mut self,
        p: &Plane<'s>,
        h_max: usize,
        v_max: usize,
        y: usize,
        width: usize,
    ) -> &'s [u8] {
        if p.h == h_max && p.v == v_max {
            return &p.samples[y * p.stride..][..width];
        }
        let (y0, y1, frac) = position(y, p.v, v_max, p.height);
        let den = 2 * v_max as u32;
        let top = &p.samples[y0 * p.stride..][..p.width];
        let bottom = &p.samples[y1 * p.stride..][..p.width];
        for ((m, &a), &b) in self.mix.iter_mut().zip(top).zip(bottom) {
            *m = (u32::from(a) * (den - frac) + u32::from(b) * frac) as u16;
        }

        let line = &mut self.line[..width];
        let mix = &self.mix[..p.width];
        if p.h == h_max {
            for (out, &m) in line.iter_mut().zip(mix) {
                *out = ((u32::from(m) + den / 2) / den) as u8;
            }
        } else if p.h * 2 == h_max {
            let total = 4 * den;
            if total.is_power_of_two() {
                let shift = total.trailing_zeros();
                double(mix, line, total / 2, |v| (v >> shift) as u8);
            } else {
                double(mix, line, total / 2, |v| (v / total) as u8);
            }
        } else {
            let den_h = 2 * h_max as u32;
            let total = den * den_h;
            for (x, out) in line.iter_mut().enumerate() {
                let (x0, x1, f) = position(x, p.h, h_max, p.width);
                let v = u32::from(mix[x0]) * (den_h - f) + u32::from(mix[x1]) * f;
                *out = ((v + total / 2) / total) as u8;
            }
        }
        line
    }
}

/// `a * b / 255`, rounded.
#[inline]
fn scale255(a: u8, b: u8) -> u8 {
    let t = u32::from(a) * u32::from(b) + 128;
    ((t + (t >> 8)) >> 8) as u8
}

#[inline]
fn ycbcr(y: u8, cb: u8, cr: u8) -> [u8; 3] {
    let y = (i32::from(y) << 16) + (1 << 15);
    let cb = i32::from(cb) - 128;
    let cr = i32::from(cr) - 128;
    let clamp = |v: i32| (v >> 16).clamp(0, 255) as u8;
    [
        clamp(y + 91881 * cr),
        clamp(y - 22554 * cb - 46802 * cr),
        clamp(y + 116130 * cb),
    ]
}

/// Converts a row. Blocks of a fixed size let the compiler use vector
/// instructions.
fn ycbcr_row(out: &mut [u32], y: &[u8], cb: &[u8], cr: &[u8]) {
    const N: usize = 16;
    let (blocks, rest) = out.as_chunks_mut::<N>();
    let ys = y.as_chunks::<N>().0;
    let (cbs, crs) = (cb.as_chunks::<N>().0, cr.as_chunks::<N>().0);
    for (((px, y), cb), cr) in blocks.iter_mut().zip(ys).zip(cbs).zip(crs) {
        for i in 0..N {
            let [r, g, b] = ycbcr(y[i], cb[i], cr[i]);
            px[i] = opaque(r, g, b);
        }
    }
    let done = y.len() - rest.len();
    for (((px, &y), &cb), &cr) in rest
        .iter_mut()
        .zip(&y[done..])
        .zip(&cb[done..])
        .zip(&cr[done..])
    {
        let [r, g, b] = ycbcr(y, cb, cr);
        *px = opaque(r, g, b);
    }
}

/// Combines the planes into the pixels of `image`.
pub(super) fn render(
    planes: &[Plane],
    h_max: usize,
    v_max: usize,
    space: ColorSpace,
    image: &mut Image,
    budget: &mut Budget,
) -> Result<()> {
    let width = image.width as usize;
    let mut samplers: [Upsampler; 4] = core::array::from_fn(|_| Upsampler {
        mix: Vec::new(),
        line: Vec::new(),
    });
    for (s, p) in samplers.iter_mut().zip(planes) {
        if p.h != h_max || p.v != v_max {
            s.mix = budget.vec(p.width, 0)?;
            s.line = budget.vec(width, 0)?;
        }
    }

    for (y, out) in image.pixels.chunks_exact_mut(width).enumerate() {
        let mut rows: [&[u8]; 4] = [&[]; 4];
        for ((row, s), p) in rows.iter_mut().zip(&mut samplers).zip(planes) {
            *row = s.row(p, h_max, v_max, y, width);
        }
        let [a, b, c, k] = rows;
        match space {
            ColorSpace::Gray => {
                for (px, &v) in out.iter_mut().zip(a) {
                    *px = opaque(v, v, v);
                }
            }
            ColorSpace::YCbCr => ycbcr_row(out, a, b, c),
            ColorSpace::Rgb => {
                for (((px, &r), &g), &b) in out.iter_mut().zip(a).zip(b).zip(c) {
                    *px = opaque(r, g, b);
                }
            }
            ColorSpace::Cmyk | ColorSpace::CmykInverted | ColorSpace::Ycck => {
                for (x, px) in out.iter_mut().enumerate() {
                    // Reduce everything to "255 means no ink".
                    let ([cyan, magenta, yellow], black) = match space {
                        ColorSpace::Cmyk => ([255 - a[x], 255 - b[x], 255 - c[x]], 255 - k[x]),
                        ColorSpace::Ycck => {
                            let [r, g, bl] = ycbcr(a[x], b[x], c[x]);
                            ([255 - r, 255 - g, 255 - bl], k[x])
                        }
                        _ => ([a[x], b[x], c[x]], k[x]),
                    };
                    *px = opaque(
                        scale255(cyan, black),
                        scale255(magenta, black),
                        scale255(yellow, black),
                    );
                }
            }
        }
    }
    Ok(())
}
