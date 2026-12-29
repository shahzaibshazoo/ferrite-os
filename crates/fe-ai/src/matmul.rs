//! Vector dot products and multi-threaded quantized matrix-vector multiplication.
//!
//! Uses base ARMv8.0-A NEON (`vfmaq_f32`, `vaddvq_f32`) on `aarch64` targets
//! without `aes`, `sha2`, `dotprod`, or `fp16` instructions so the same binary
//! runs on Cortex-A72 (Pi 4) and Cortex-A53 (Pi 3B+).

use crate::quant::{
    Q4_0_BLOCK_BYTES, Q8_0_BLOCK_BYTES, QK4_0, QK8_0, dequantize_q4_0_block, dequantize_q8_0_block,
    f16_to_f32,
};
use crate::tensor::{DType, Tensor};
use crate::{AiError, Result};
use alloc::vec::Vec;
use fe_ulib::thread;

/// Dot product of two equal-length `f32` slices, using base ARMv8.0-A NEON on AArch64.
#[inline]
pub fn dot_f32(a: &[f32], b: &[f32]) -> f32 {
    debug_assert_eq!(a.len(), b.len());
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    {
        // SAFETY: base ARMv8.0-A NEON is guaranteed when `target_feature = "neon"`.
        unsafe { dot_f32_neon(a, b) }
    }
    #[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
    {
        dot_f32_scalar(a, b)
    }
}

#[inline]
pub fn dot_f32_scalar(a: &[f32], b: &[f32]) -> f32 {
    let mut s0 = 0.0f32;
    let mut s1 = 0.0f32;
    let mut s2 = 0.0f32;
    let mut s3 = 0.0f32;
    let mut i = 0usize;
    let n = a.len().min(b.len());
    while i + 4 <= n {
        s0 += a[i] * b[i];
        s1 += a[i + 1] * b[i + 1];
        s2 += a[i + 2] * b[i + 2];
        s3 += a[i + 3] * b[i + 3];
        i += 4;
    }
    let mut sum = (s0 + s1) + (s2 + s3);
    while i < n {
        sum += a[i] * b[i];
        i += 1;
    }
    sum
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
#[inline]
unsafe fn dot_f32_neon(a: &[f32], b: &[f32]) -> f32 {
    use core::arch::aarch64::{vaddq_f32, vaddvq_f32, vdupq_n_f32, vfmaq_f32, vld1q_f32};
    let n = a.len().min(b.len());
    let mut i = 0usize;
    unsafe {
        let mut acc0 = vdupq_n_f32(0.0);
        let mut acc1 = vdupq_n_f32(0.0);
        while i + 8 <= n {
            let va0 = vld1q_f32(a.as_ptr().add(i));
            let vb0 = vld1q_f32(b.as_ptr().add(i));
            let va1 = vld1q_f32(a.as_ptr().add(i + 4));
            let vb1 = vld1q_f32(b.as_ptr().add(i + 4));
            acc0 = vfmaq_f32(acc0, va0, vb0);
            acc1 = vfmaq_f32(acc1, va1, vb1);
            i += 8;
        }
        while i + 4 <= n {
            let va0 = vld1q_f32(a.as_ptr().add(i));
            let vb0 = vld1q_f32(b.as_ptr().add(i));
            acc0 = vfmaq_f32(acc0, va0, vb0);
            i += 4;
        }
        let mut sum = vaddvq_f32(vaddq_f32(acc0, acc1));
        while i < n {
            sum += *a.get_unchecked(i) * *b.get_unchecked(i);
            i += 1;
        }
        sum
    }
}

/// Dot product of one quantized or floating-point row against an `f32` vector `x`.
pub fn dot_row(dtype: DType, row_raw: &[u8], x: &[f32]) -> f32 {
    match dtype {
        DType::F32 => {
            // Avoid alignment assumptions: process in 32-element chunks.
            let mut sum = 0.0f32;
            let mut buf = [0.0f32; 32];
            let mut offset = 0usize;
            for x_chunk in x.chunks(32) {
                let len = x_chunk.len();
                for (j, slot) in buf.iter_mut().enumerate().take(len) {
                    let b = offset + j * 4;
                    *slot = f32::from_le_bytes([
                        row_raw[b],
                        row_raw[b + 1],
                        row_raw[b + 2],
                        row_raw[b + 3],
                    ]);
                }
                sum += dot_f32(&buf[..len], x_chunk);
                offset += len * 4;
            }
            sum
        }
        DType::F16 => {
            let mut sum = 0.0f32;
            let mut buf = [0.0f32; 32];
            let mut offset = 0usize;
            for x_chunk in x.chunks(32) {
                let len = x_chunk.len();
                for (j, slot) in buf.iter_mut().enumerate().take(len) {
                    let b = offset + j * 2;
                    *slot = f16_to_f32(u16::from_le_bytes([row_raw[b], row_raw[b + 1]]));
                }
                sum += dot_f32(&buf[..len], x_chunk);
                offset += len * 2;
            }
            sum
        }
        DType::Q8_0 => {
            let mut sum = 0.0f32;
            let mut buf = [0.0f32; QK8_0];
            for (blk, x_blk) in row_raw
                .as_chunks::<Q8_0_BLOCK_BYTES>()
                .0
                .iter()
                .zip(x.as_chunks::<QK8_0>().0.iter())
            {
                dequantize_q8_0_block(blk, &mut buf);
                sum += dot_f32(&buf, x_blk);
            }
            sum
        }
        DType::Q4_0 => {
            let mut sum = 0.0f32;
            let mut buf = [0.0f32; QK4_0];
            for (blk, x_blk) in row_raw
                .as_chunks::<Q4_0_BLOCK_BYTES>()
                .0
                .iter()
                .zip(x.as_chunks::<QK4_0>().0.iter())
            {
                dequantize_q4_0_block(blk, &mut buf);
                sum += dot_f32(&buf, x_blk);
            }
            sum
        }
    }
}

/// Compute `out = W * x` where `W` has shape `[rows, cols]` and `x` has length `cols`.
///
/// When `threads > 1` and `rows >= 64`, splits rows across worker threads using
/// `fe_ulib::thread::spawn` for multi-core Raspberry Pi execution.
pub fn matvec(w: &Tensor, x: &[f32], out: &mut [f32], threads: usize) -> Result<()> {
    if w.shape.len() != 2 {
        return Err(AiError::ShapeMismatch("matvec expects 2D weight matrix"));
    }
    let rows = w.shape[0];
    let cols = w.shape[1];
    if x.len() != cols || out.len() != rows {
        return Err(AiError::ShapeMismatch("matvec dimension mismatch"));
    }
    let row_bytes = w.dtype.byte_size(cols)?;
    let workers = threads.clamp(1, 8);

    if workers == 1 || rows < 64 {
        for (r, slot) in out.iter_mut().enumerate() {
            let start = r * row_bytes;
            *slot = dot_row(w.dtype, &w.data[start..start + row_bytes], x);
        }
        return Ok(());
    }

    let dtype = w.dtype;
    let w_ptr = w.data.as_ptr() as usize;
    let x_ptr = x.as_ptr() as usize;
    let out_ptr = out.as_mut_ptr() as usize;
    let chunk = rows.div_ceil(workers);
    let mut handles = Vec::new();

    for t in 0..workers {
        let r_start = t * chunk;
        if r_start >= rows {
            break;
        }
        let r_end = (r_start + chunk).min(rows);
        if t + 1 == workers || r_end == rows {
            // Run last slice on calling thread.
            for r in r_start..r_end {
                let start = r * row_bytes;
                // SAFETY: disjoint row slices of immutable `w`/`x` and exclusive `out[r]`.
                unsafe {
                    let row = core::slice::from_raw_parts((w_ptr + start) as *const u8, row_bytes);
                    let xv = core::slice::from_raw_parts(x_ptr as *const f32, cols);
                    *(out_ptr as *mut f32).add(r) = dot_row(dtype, row, xv);
                }
            }
            break;
        }
        let handle = thread::spawn(move || {
            for r in r_start..r_end {
                let start = r * row_bytes;
                // SAFETY: all threads are joined before `matvec` returns; row ranges are disjoint.
                unsafe {
                    let row = core::slice::from_raw_parts((w_ptr + start) as *const u8, row_bytes);
                    let xv = core::slice::from_raw_parts(x_ptr as *const f32, cols);
                    *(out_ptr as *mut f32).add(r) = dot_row(dtype, row, xv);
                }
            }
        });
        handles.push(handle);
    }

    for h in handles {
        let _ = h.join();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quant::{quantize_q4_0, quantize_q8_0};
    use alloc::vec;

    #[test]
    fn matvec_f32_q8_q4_and_multithread_agree() {
        let rows = 96;
        let cols = 64;
        let mut weights = Vec::with_capacity(rows * cols);
        for r in 0..rows {
            for c in 0..cols {
                weights.push(((r * 7 + c * 3) % 19) as f32 * 0.05 - 0.45);
            }
        }
        let x: Vec<f32> = (0..cols).map(|c| (c as f32 - 32.0) * 0.03).collect();

        let w_f32 = Tensor::from_f32(vec![rows, cols], &weights).unwrap();
        let mut out_1 = vec![0.0f32; rows];
        let mut out_4 = vec![0.0f32; rows];
        matvec(&w_f32, &x, &mut out_1, 1).unwrap();
        matvec(&w_f32, &x, &mut out_4, 4).unwrap();
        for i in 0..rows {
            assert!((out_1[i] - out_4[i]).abs() < 1e-5);
        }

        let w_q8 =
            Tensor::from_raw(DType::Q8_0, vec![rows, cols], quantize_q8_0(&weights)).unwrap();
        let mut out_q8 = vec![0.0f32; rows];
        matvec(&w_q8, &x, &mut out_q8, 2).unwrap();
        for i in 0..rows {
            assert!((out_1[i] - out_q8[i]).abs() < 0.08, "row {i}");
        }

        let w_q4 =
            Tensor::from_raw(DType::Q4_0, vec![rows, cols], quantize_q4_0(&weights)).unwrap();
        let mut out_q4 = vec![0.0f32; rows];
        matvec(&w_q4, &x, &mut out_q4, 2).unwrap();
        for i in 0..rows {
            assert!((out_1[i] - out_q4[i]).abs() < 0.8, "row {i}");
        }
    }
}
