//! IEEE-754 binary16 conversion and GGML `Q8_0` / `Q4_0` block quantization.
//!
//! Matches standard GGUF / GGML block formats:
//! - `Q8_0`: 32 elements per block = `f16` scale (2 bytes) + 32 `i8` values (34 bytes).
//! - `Q4_0`: 32 elements per block = `f16` scale (2 bytes) + 16 packed nibble bytes (18 bytes).

use alloc::vec::Vec;

pub const QK8_0: usize = 32;
pub const Q8_0_BLOCK_BYTES: usize = 2 + QK8_0; // 34

pub const QK4_0: usize = 32;
pub const Q4_0_BLOCK_BYTES: usize = 2 + (QK4_0 / 2); // 18

/// Convert IEEE-754 binary16 bits to `f32` in pure Rust (no hardware fp16 required).
#[inline]
pub fn f16_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits & 0x8000) << 16;
    let exp = u32::from((bits >> 10) & 0x1f);
    let mant = u32::from(bits & 0x03ff);

    if exp == 0 {
        if mant == 0 {
            return f32::from_bits(sign);
        }
        // Subnormal binary16 -> normalize to binary32
        let mut m = mant;
        let mut e: i32 = -14;
        while (m & 0x0400) == 0 {
            m <<= 1;
            e -= 1;
        }
        m &= 0x03ff;
        let f_exp = ((e + 127) as u32) << 23;
        return f32::from_bits(sign | f_exp | (m << 13));
    }
    if exp == 31 {
        let f_exp = 0xffu32 << 23;
        let f_mant = if mant == 0 {
            0
        } else {
            (mant << 13) | 0x0040_0000
        };
        return f32::from_bits(sign | f_exp | f_mant);
    }
    let f_exp = (exp + 112) << 23;
    f32::from_bits(sign | f_exp | (mant << 13))
}

/// Convert `f32` to IEEE-754 binary16 bits (round-to-nearest-even).
#[inline]
pub fn f32_to_f16(val: f32) -> u16 {
    let bits = val.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32;
    let mant = bits & 0x007f_ffff;

    if exp == 255 {
        if mant == 0 {
            return sign | 0x7c00;
        }
        return sign | 0x7e00 | ((mant >> 13) as u16);
    }
    let new_exp = exp - 112;
    if new_exp >= 31 {
        return sign | 0x7c00;
    }
    if new_exp <= 0 {
        if new_exp < -10 {
            return sign;
        }
        let m = (mant | 0x0080_0000) >> (1 - new_exp);
        let rounded = (m + 0x0000_1000) >> 13;
        return sign | (rounded as u16);
    }
    let rounded = (mant + 0x0000_1000) >> 13;
    if rounded >= 0x0400 {
        let e = (new_exp + 1) as u16;
        if e >= 31 {
            return sign | 0x7c00;
        }
        return sign | (e << 10);
    }
    sign | ((new_exp as u16) << 10) | (rounded as u16)
}

/// Quantize a slice of `f32` (length multiple of 32) into GGML `Q8_0` blocks.
pub fn quantize_q8_0(src: &[f32]) -> Vec<u8> {
    assert_eq!(src.len() % QK8_0, 0, "Q8_0 length must be multiple of 32");
    let blocks = src.len() / QK8_0;
    let mut out = Vec::with_capacity(blocks * Q8_0_BLOCK_BYTES);
    for blk in src.as_chunks::<QK8_0>().0 {
        let mut amax = 0.0f32;
        for &v in blk {
            let a = v.abs();
            if a > amax {
                amax = a;
            }
        }
        let d = amax / 127.0;
        let id = if d != 0.0 { 1.0 / d } else { 0.0 };
        out.extend_from_slice(&f32_to_f16(d).to_le_bytes());
        for &v in blk {
            let q = libm::roundf(v * id).clamp(-127.0, 127.0) as i8;
            out.push(q as u8);
        }
    }
    out
}

/// Dequantize a single `Q8_0` block (34 bytes) into 32 `f32` values.
#[inline]
pub fn dequantize_q8_0_block(block: &[u8], dst: &mut [f32; QK8_0]) {
    let d = f16_to_f32(u16::from_le_bytes([block[0], block[1]]));
    for (i, slot) in dst.iter_mut().enumerate() {
        *slot = d * f32::from(block[2 + i] as i8);
    }
}

/// Quantize a slice of `f32` (length multiple of 32) into GGML `Q4_0` blocks.
pub fn quantize_q4_0(src: &[f32]) -> Vec<u8> {
    assert_eq!(src.len() % QK4_0, 0, "Q4_0 length must be multiple of 32");
    let blocks = src.len() / QK4_0;
    let mut out = Vec::with_capacity(blocks * Q4_0_BLOCK_BYTES);
    for blk in src.as_chunks::<QK4_0>().0 {
        let mut amax = 0.0f32;
        let mut max_signed = 0.0f32;
        for &v in blk {
            let a = v.abs();
            if a > amax {
                amax = a;
                max_signed = v;
            }
        }
        let d = max_signed / -8.0;
        let id = if d != 0.0 { 1.0 / d } else { 0.0 };
        out.extend_from_slice(&f32_to_f16(d).to_le_bytes());
        for j in 0..16 {
            let x0 = (blk[j] * id + 8.5) as i32;
            let x1 = (blk[j + 16] * id + 8.5) as i32;
            let q0 = x0.clamp(0, 15) as u8;
            let q1 = x1.clamp(0, 15) as u8;
            out.push(q0 | (q1 << 4));
        }
    }
    out
}

/// Dequantize a single `Q4_0` block (18 bytes) into 32 `f32` values.
#[inline]
pub fn dequantize_q4_0_block(block: &[u8], dst: &mut [f32; QK4_0]) {
    let d = f16_to_f32(u16::from_le_bytes([block[0], block[1]]));
    for j in 0..16 {
        let byte = block[2 + j];
        let lo = i32::from(byte & 0x0f) - 8;
        let hi = i32::from(byte >> 4) - 8;
        dst[j] = d * (lo as f32);
        dst[j + 16] = d * (hi as f32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn f16_round_trip_values() {
        for &v in &[0.0f32, -0.0, 1.0, -1.0, 0.5, 3.5, 65504.0, 0.0001] {
            let h = f32_to_f16(v);
            let back = f16_to_f32(h);
            assert!(
                (back - v).abs() <= v.abs() * 1e-2 + 1e-4,
                "v={v} back={back}"
            );
        }
    }

    #[test]
    fn q8_0_and_q4_0_round_trip() {
        let mut src = [0.0f32; 32];
        for (i, slot) in src.iter_mut().enumerate() {
            *slot = (i as f32 - 16.0) * 0.125;
        }
        let q8 = quantize_q8_0(&src);
        assert_eq!(q8.len(), Q8_0_BLOCK_BYTES);
        let mut out8 = [0.0f32; 32];
        dequantize_q8_0_block(&q8, &mut out8);
        for i in 0..32 {
            assert!((src[i] - out8[i]).abs() < 0.03);
        }

        let q4 = quantize_q4_0(&src);
        assert_eq!(q4.len(), Q4_0_BLOCK_BYTES);
        let mut out4 = [0.0f32; 32];
        dequantize_q4_0_block(&q4, &mut out4);
        for i in 0..32 {
            assert!((src[i] - out4[i]).abs() < 0.35);
        }
    }
}
