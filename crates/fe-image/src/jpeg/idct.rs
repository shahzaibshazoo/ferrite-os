//! Integer inverse cosine transform with the factorisation of Loeffler,
//! Ligtenberg and Moschytz, 11 multiplications for each line of eight.

use core::num::Wrapping;

/// Fraction bits of the constants.
const BITS: usize = 13;
/// Extra precision kept between the two passes.
const PASS: usize = 2;

type W = Wrapping<i32>;

/// `round(x * 2^13)` for the constants of the factorisation.
const C0_298: W = Wrapping(2446);
const C0_390: W = Wrapping(3196);
const C0_541: W = Wrapping(4433);
const C0_765: W = Wrapping(6270);
const C0_899: W = Wrapping(7373);
const C1_175: W = Wrapping(9633);
const C1_501: W = Wrapping(12299);
const C1_847: W = Wrapping(15137);
const C1_961: W = Wrapping(16069);
const C2_053: W = Wrapping(16819);
const C2_562: W = Wrapping(20995);
const C3_072: W = Wrapping(25172);

/// One line of eight. The results are scaled by `2^13`.
#[inline(always)]
fn line(v: [W; 8]) -> [W; 8] {
    // Even half.
    let z1 = (v[2] + v[6]) * C0_541;
    let t2 = z1 - v[6] * C1_847;
    let t3 = z1 + v[2] * C0_765;
    let t0 = (v[0] + v[4]) << BITS;
    let t1 = (v[0] - v[4]) << BITS;
    let e = [t0 + t3, t1 + t2, t1 - t2, t0 - t3];

    // Odd half.
    let z1 = v[7] + v[1];
    let z2 = v[5] + v[3];
    let z3 = v[7] + v[3];
    let z4 = v[5] + v[1];
    let z5 = (z3 + z4) * C1_175;
    let z1 = -z1 * C0_899;
    let z2 = -z2 * C2_562;
    let z3 = z5 - z3 * C1_961;
    let z4 = z5 - z4 * C0_390;
    let o0 = v[7] * C0_298 + z1 + z3;
    let o1 = v[5] * C2_053 + z2 + z4;
    let o2 = v[3] * C3_072 + z2 + z3;
    let o3 = v[1] * C1_501 + z1 + z4;

    [
        e[0] + o3,
        e[1] + o2,
        e[2] + o1,
        e[3] + o0,
        e[3] - o0,
        e[2] - o1,
        e[1] - o2,
        e[0] - o3,
    ]
}

/// Dequantized coefficients are clamped to this. Valid files stay far inside.
/// The arithmetic wraps, so damaged files give noise and never a panic.
const RANGE: i32 = 1 << 13;

/// Transforms a block of dequantized coefficients into samples and writes them
/// as 8 rows of `stride` bytes into `out`.
pub(super) fn idct(block: &[i32; 64], out: &mut [u8], stride: usize) {
    // Smooth areas have nothing but the average of the block.
    if block[1..].iter().fold(0, |any, &c| any | c) == 0 {
        let v = block[0].clamp(-RANGE, RANGE);
        let sample = (((v + 4) >> 3) + 128).clamp(0, 255) as u8;
        for row in 0..8 {
            out[row * stride..row * stride + 8].fill(sample);
        }
        return;
    }
    // Columns first. Most columns of a photograph only have their first value.
    let mut tmp = [Wrapping(0i32); 64];
    for x in 0..8 {
        let v: [i32; 8] = core::array::from_fn(|y| block[y * 8 + x].clamp(-RANGE, RANGE));
        if v[1..].iter().all(|&c| c == 0) {
            let dc = Wrapping(v[0]) << PASS;
            for y in 0..8 {
                tmp[y * 8 + x] = dc;
            }
            continue;
        }
        let r = line(v.map(Wrapping));
        let round = Wrapping(1 << (BITS - PASS - 1));
        for y in 0..8 {
            tmp[y * 8 + x] = (r[y] + round) >> (BITS - PASS);
        }
    }
    // Then rows, with the shift of both passes, the division by 8 of the
    // transform and the level shift of 128.
    let shift = BITS + PASS + 3;
    let bias = Wrapping((1 << (shift - 1)) + (128 << shift));
    for (y, row) in tmp.as_chunks::<8>().0.iter().enumerate() {
        let r = line(core::array::from_fn(|x| row[x]));
        let dest = &mut out[y * stride..y * stride + 8];
        for (d, v) in dest.iter_mut().zip(r) {
            *d = ((v + bias) >> shift).0.clamp(0, 255) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The transform as the standard defines it, in floating point.
    fn reference(block: &[i32; 64]) -> [f64; 64] {
        core::array::from_fn(|i| {
            let (x, y) = (i % 8, i / 8);
            let mut sum = 0.0;
            for v in 0..8 {
                for u in 0..8 {
                    let cu = if u == 0 { 0.5f64.sqrt() } else { 1.0 };
                    let cv = if v == 0 { 0.5f64.sqrt() } else { 1.0 };
                    sum += cu
                        * cv
                        * f64::from(block[v * 8 + u])
                        * cos((2 * x + 1) * u)
                        * cos((2 * y + 1) * v);
                }
            }
            (sum / 4.0 + 128.0).clamp(0.0, 255.0)
        })
    }

    fn cos(n: usize) -> f64 {
        (std::f64::consts::PI * n as f64 / 16.0).cos()
    }

    extern crate std;

    #[test]
    fn matches_the_exact_transform_within_one_step() {
        let mut seed = 1u32;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        for round in 0..2000 {
            let mut block = [0i32; 64];
            let filled = 1 + round % 64;
            for _ in 0..filled {
                let i = (next() % 64) as usize;
                block[i] = (next() % 401) as i32 - 200;
            }
            let mut out = [0u8; 64];
            idct(&block, &mut out, 8);
            for (i, (&got, want)) in out.iter().zip(reference(&block)).enumerate() {
                assert!(
                    (f64::from(got) - want).abs() <= 1.0,
                    "round {round} sample {i}: {got} instead of {want}"
                );
            }
        }
    }

    #[test]
    fn a_flat_block_is_its_average() {
        for dc in [-9000, -1025, -12, -5, -4, 0, 3, 4, 11, 12, 800, 9000] {
            let mut block = [0i32; 64];
            block[0] = dc;
            let mut out = [0u8; 64];
            idct(&block, &mut out, 8);
            let want = (f64::from(dc.clamp(-RANGE, RANGE)) / 8.0 + 128.0).clamp(0.0, 255.0);
            for v in out {
                assert!((f64::from(v) - want).abs() <= 0.5, "{dc}: {v} not {want}");
            }
        }
    }

    #[test]
    fn extreme_input_does_not_overflow() {
        for value in [i32::MIN, -RANGE, RANGE, i32::MAX] {
            let mut out = [0u8; 64];
            idct(&[value; 64], &mut out, 8);
        }
    }
}
