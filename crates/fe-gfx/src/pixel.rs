//! Premultiplied `0xAARRGGBB` pixels and the span loops that blend them.
//!
//! The loops take whole slices and have no bounds checks inside, so the
//! compiler turns them into vector code. No function divides per pixel.
//!
//! A valid premultiplied pixel has no channel larger than its alpha. Invalid
//! pixels, for example from an untrusted client, give wrong colours but never
//! a panic.

/// `a * b / 255`, rounded to nearest. Exact for both factors up to 255.
#[inline(always)]
pub const fn mul_div_255(a: u32, b: u32) -> u32 {
    let t = a * b + 128;
    (t + (t >> 8)) >> 8
}

/// Builds a premultiplied pixel from straight colour channels.
#[inline]
pub const fn premultiply(r: u8, g: u8, b: u8, a: u8) -> u32 {
    let a = a as u32;
    a << 24
        | mul_div_255(r as u32, a) << 16
        | mul_div_255(g as u32, a) << 8
        | mul_div_255(b as u32, a)
}

/// Splits a premultiplied pixel into straight `(r, g, b, a)`.
pub fn unpremultiply(p: u32) -> (u8, u8, u8, u8) {
    let a = p >> 24;
    if a == 0 {
        return (0, 0, 0, 0);
    }
    let straight = |c: u32| ((c * 255 + a / 2) / a).min(255) as u8;
    (
        straight((p >> 16) & 255),
        straight((p >> 8) & 255),
        straight(p & 255),
        a as u8,
    )
}

/// Multiplies all four channels by `a / 255`, with `a` from 0 to 255.
#[inline(always)]
pub const fn scale(p: u32, a: u32) -> u32 {
    // Two channels share one register, each in its own 16 bits.
    let rb = (p & 0x00FF_00FF).wrapping_mul(a).wrapping_add(0x0080_0080);
    let ag = ((p >> 8) & 0x00FF_00FF)
        .wrapping_mul(a)
        .wrapping_add(0x0080_0080);
    let rb = (rb.wrapping_add((rb >> 8) & 0x00FF_00FF) >> 8) & 0x00FF_00FF;
    let ag = ag.wrapping_add((ag >> 8) & 0x00FF_00FF) & 0xFF00_FF00;
    rb | ag
}

/// Source over destination.
#[inline(always)]
pub const fn over(src: u32, dst: u32) -> u32 {
    src.wrapping_add(scale(dst, 255 - (src >> 24)))
}

/// Interpolates from `dst` to `src` by `t / 255`.
#[inline(always)]
pub const fn lerp(dst: u32, src: u32, t: u32) -> u32 {
    scale(src, t).wrapping_add(scale(dst, 255 - t))
}

/// Paints one colour over every pixel of `dst`.
pub fn fill_over(dst: &mut [u32], src: u32) {
    match src >> 24 {
        255 => dst.fill(src),
        _ if src == 0 => {}
        a => {
            let inverse = 255 - a;
            for d in dst {
                *d = src.wrapping_add(scale(*d, inverse));
            }
        }
    }
}

/// Paints one colour through a coverage mask. Stops at the shorter slice.
pub fn fill_over_mask(dst: &mut [u32], src: u32, mask: &[u8]) {
    for (d, &m) in dst.iter_mut().zip(mask) {
        *d = over(scale(src, u32::from(m)), *d);
    }
}

/// Replaces `dst` with one colour as far as the coverage mask says.
pub fn fill_copy_mask(dst: &mut [u32], src: u32, mask: &[u8]) {
    for (d, &m) in dst.iter_mut().zip(mask) {
        *d = lerp(*d, src, u32::from(m));
    }
}

/// Replaces `dst` with one colour as far as a constant coverage says.
pub fn fill_copy(dst: &mut [u32], src: u32, coverage: u8) {
    match coverage {
        255 => dst.fill(src),
        0 => {}
        c => {
            let part = scale(src, u32::from(c));
            let inverse = 255 - u32::from(c);
            for d in dst {
                *d = part.wrapping_add(scale(*d, inverse));
            }
        }
    }
}

/// Paints a row of source pixels over a row of destination pixels. Runs of
/// opaque pixels are copied and runs of empty pixels are skipped, which makes
/// drawing window contents and icons cheap.
pub fn blend_row(dst: &mut [u32], src: &[u32]) {
    let n = dst.len().min(src.len());
    let (dst_chunks, dst_rest) = dst[..n].as_chunks_mut::<8>();
    let (src_chunks, src_rest) = src[..n].as_chunks::<8>();
    for (d, s) in dst_chunks.iter_mut().zip(src_chunks) {
        let mut all = u32::MAX;
        let mut any = 0;
        for &p in s {
            all &= p;
            any |= p;
        }
        if all >= 0xFF00_0000 {
            *d = *s;
        } else if any != 0 {
            for (d, &s) in d.iter_mut().zip(s) {
                *d = over(s, *d);
            }
        }
    }
    for (d, &s) in dst_rest.iter_mut().zip(src_rest) {
        *d = over(s, *d);
    }
}

/// Like [`blend_row`] with the source faded to `opacity / 255`.
pub fn blend_row_opacity(dst: &mut [u32], src: &[u32], opacity: u8) {
    match opacity {
        255 => blend_row(dst, src),
        0 => {}
        o => {
            for (d, &s) in dst.iter_mut().zip(src) {
                *d = over(scale(s, u32::from(o)), *d);
            }
        }
    }
}

/// Paints a row of source pixels through a coverage mask.
pub fn blend_row_mask(dst: &mut [u32], src: &[u32], mask: &[u8]) {
    for ((d, &s), &m) in dst.iter_mut().zip(src).zip(mask) {
        *d = over(scale(s, u32::from(m)), *d);
    }
}

/// Copies a source row with a constant coverage, without looking at its alpha.
pub fn copy_row(dst: &mut [u32], src: &[u32], coverage: u8) {
    let n = dst.len().min(src.len());
    match coverage {
        255 => dst[..n].copy_from_slice(&src[..n]),
        0 => {}
        c => {
            for (d, &s) in dst.iter_mut().zip(src) {
                *d = lerp(*d, s, u32::from(c));
            }
        }
    }
}

/// Copies a source row through a coverage mask, without looking at its alpha.
pub fn copy_row_mask(dst: &mut [u32], src: &[u32], mask: &[u8]) {
    for ((d, &s), &m) in dst.iter_mut().zip(src).zip(mask) {
        *d = lerp(*d, s, u32::from(m));
    }
}
