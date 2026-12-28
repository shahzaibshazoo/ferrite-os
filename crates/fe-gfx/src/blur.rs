//! Box blur of opaque pixels.

use crate::geom::Rect;
use crate::surface::Surface;
use alloc::vec::Vec;

/// Radii above this are reduced to it.
pub const MAX_BLUR_RADIUS: u32 = 127;

/// Blurs the colour channels inside `area` with a box of `2 * radius + 1`
/// pixels, `passes` times (at most 3, which looks like a Gaussian blur). Only
/// pixels inside `area` are read, its edge pixels repeat beyond it. The result
/// is opaque. Translucent input counts as painted over black.
///
/// The time does not depend on the radius. Meant for small images such as a
/// shrunken wallpaper behind the lock screen.
pub fn box_blur_opaque(surface: &mut Surface<'_>, area: Rect, radius: u32, passes: u32) {
    let area = area.intersect(surface.bounds());
    let radius = radius.min(MAX_BLUR_RADIUS) as usize;
    let passes = passes.min(3);
    if area.is_empty() || passes == 0 {
        return;
    }
    let (w, h) = (area.w as usize, area.h as usize);
    let stride = surface.stride();
    let origin = area.y as usize * stride + area.x as usize;
    let data = surface.pixels_mut();
    let size = 2 * radius as u32 + 1;
    // Multiplying by this and shifting by 24 divides by `size`.
    // A sum is at most 255 * size, so the product and the rounding stay below
    // 2^32 and the vector units can work on four pixels at once.
    let reciprocal = ((1u32 << 24) + size / 2) / size;
    let average = |sum: u32| (sum * reciprocal + (1 << 23)) >> 24;
    // Red and blue share one register and green has the other. A sum of at
    // most 255 values of 255 fits 16 bits, so the two never touch.
    let split = |p: u32| (p & 0x00FF_00FF, (p >> 8) & 0xFF);
    let pack = |(rb, g): (u32, u32)| {
        0xFF00_0000 | average(rb >> 16) << 16 | average(g) << 8 | average(rb & 0xFFFF)
    };
    let add = |sum: (u32, u32), p: u32| {
        let c = split(p);
        (sum.0.wrapping_add(c.0), sum.1.wrapping_add(c.1))
    };
    // Subtracting what was added before leaves both halves positive again.
    let step = |sum: (u32, u32), add: u32, drop: u32| {
        let (a, d) = (split(add), split(drop));
        (
            sum.0.wrapping_add(a.0).wrapping_sub(d.0),
            sum.1.wrapping_add(a.1).wrapping_sub(d.1),
        )
    };

    let mut line: Vec<u32> = alloc::vec![0; w];
    let mut work: Vec<u32> = alloc::vec![0; w * h];
    let mut sums: Vec<(u32, u32)> = alloc::vec![(0, 0); w];
    for _ in 0..passes {
        // Along the lines, into `work`.
        for (y, out) in work.chunks_exact_mut(w).enumerate() {
            line.copy_from_slice(&data[origin + y * stride..origin + y * stride + w]);
            let at = |i: isize| line[i.clamp(0, w as isize - 1) as usize];
            let mut sum = (0, 0);
            for i in -(radius as isize)..=radius as isize {
                sum = add(sum, at(i));
            }
            for (x, o) in out.iter_mut().enumerate() {
                *o = pack(sum);
                sum = step(
                    sum,
                    at((x + radius + 1) as isize),
                    at(x as isize - radius as isize),
                );
            }
        }
        // Down the columns, back into the surface, one running sum per column.
        let row = |i: isize| {
            let y = i.clamp(0, h as isize - 1) as usize;
            &work[y * w..(y + 1) * w]
        };
        sums.fill((0, 0));
        for i in -(radius as isize)..=radius as isize {
            for (sum, &p) in sums.iter_mut().zip(row(i)) {
                *sum = add(*sum, p);
            }
        }
        for y in 0..h {
            let out = &mut data[origin + y * stride..origin + y * stride + w];
            for (o, &sum) in out.iter_mut().zip(&sums) {
                *o = pack(sum);
            }
            let entering = row((y + radius + 1) as isize);
            let leaving = row(y as isize - radius as isize);
            for ((sum, &a), &d) in sums.iter_mut().zip(entering).zip(leaving) {
                *sum = step(*sum, a, d);
            }
        }
    }
}
