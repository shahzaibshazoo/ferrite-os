//! Dense and block-quantized tensor representations.

use crate::quant::{
    Q4_0_BLOCK_BYTES, Q8_0_BLOCK_BYTES, QK4_0, QK8_0, dequantize_q4_0_block, dequantize_q8_0_block,
    f16_to_f32,
};
use crate::{AiError, Result};
use alloc::vec;
use alloc::vec::Vec;

/// Supported GGML / Ferrite tensor element types.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DType {
    F32,
    F16,
    Q4_0,
    Q8_0,
}

impl DType {
    /// Map GGML type ID from a GGUF file header.
    pub fn from_ggml_id(id: u32) -> Result<Self> {
        match id {
            0 => Ok(Self::F32),
            1 => Ok(Self::F16),
            2 => Ok(Self::Q4_0),
            8 => Ok(Self::Q8_0),
            _ => Err(AiError::Unsupported("tensor dtype")),
        }
    }

    pub fn ggml_id(self) -> u32 {
        match self {
            Self::F32 => 0,
            Self::F16 => 1,
            Self::Q4_0 => 2,
            Self::Q8_0 => 8,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::F32 => "F32",
            Self::F16 => "F16",
            Self::Q4_0 => "Q4_0",
            Self::Q8_0 => "Q8_0",
        }
    }

    /// Byte size required to store `elems` elements of this dtype.
    pub fn byte_size(self, elems: usize) -> Result<usize> {
        match self {
            Self::F32 => elems.checked_mul(4).ok_or(AiError::OutOfBounds("f32 size")),
            Self::F16 => elems.checked_mul(2).ok_or(AiError::OutOfBounds("f16 size")),
            Self::Q4_0 => {
                if !elems.is_multiple_of(QK4_0) {
                    return Err(AiError::ShapeMismatch("Q4_0 requires multiple of 32"));
                }
                (elems / QK4_0)
                    .checked_mul(Q4_0_BLOCK_BYTES)
                    .ok_or(AiError::OutOfBounds("q4_0 size"))
            }
            Self::Q8_0 => {
                if !elems.is_multiple_of(QK8_0) {
                    return Err(AiError::ShapeMismatch("Q8_0 requires multiple of 32"));
                }
                (elems / QK8_0)
                    .checked_mul(Q8_0_BLOCK_BYTES)
                    .ok_or(AiError::OutOfBounds("q8_0 size"))
            }
        }
    }
}

/// Owned tensor storing raw bytes in row-major order.
#[derive(Clone, Debug)]
pub struct Tensor {
    pub dtype: DType,
    /// Dimensions in row-major order: `[rows, cols]` for 2D matrices, `[len]` for 1D vectors.
    pub shape: Vec<usize>,
    pub data: Vec<u8>,
}

impl Tensor {
    pub fn from_f32(shape: Vec<usize>, values: &[f32]) -> Result<Self> {
        let total = shape_elems(&shape)?;
        if values.len() != total {
            return Err(AiError::ShapeMismatch("f32 element count mismatch"));
        }
        let mut data = Vec::with_capacity(total * 4);
        for &v in values {
            data.extend_from_slice(&v.to_le_bytes());
        }
        Ok(Self {
            dtype: DType::F32,
            shape,
            data,
        })
    }

    pub fn from_raw(dtype: DType, shape: Vec<usize>, data: Vec<u8>) -> Result<Self> {
        let total = shape_elems(&shape)?;
        let expected = dtype.byte_size(total)?;
        if data.len() != expected {
            return Err(AiError::ShapeMismatch("raw tensor byte length mismatch"));
        }
        Ok(Self { dtype, shape, data })
    }

    pub fn numel(&self) -> usize {
        self.shape.iter().copied().product()
    }

    /// Return bytes of row `row` for a 2D `[rows, cols]` tensor.
    pub fn row_bytes(&self, row: usize) -> Result<&[u8]> {
        if self.shape.len() != 2 || row >= self.shape[0] {
            return Err(AiError::OutOfBounds("row index"));
        }
        let row_bytes = self.dtype.byte_size(self.shape[1])?;
        let start = row * row_bytes;
        Ok(&self.data[start..start + row_bytes])
    }

    /// Decode an entire 1D or 2D tensor into `Vec<f32>`.
    pub fn to_f32_vec(&self) -> Result<Vec<f32>> {
        let n = self.numel();
        let mut out = vec![0.0f32; n];
        decode_slice(self.dtype, &self.data, &mut out)?;
        Ok(out)
    }

    /// Decode row `row` of a 2D tensor into `dst`.
    pub fn decode_row(&self, row: usize, dst: &mut [f32]) -> Result<()> {
        if self.shape.len() != 2 || dst.len() != self.shape[1] {
            return Err(AiError::ShapeMismatch("row length"));
        }
        let raw = self.row_bytes(row)?;
        decode_slice(self.dtype, raw, dst)
    }
}

pub fn shape_elems(shape: &[usize]) -> Result<usize> {
    let mut total = 1usize;
    for &d in shape {
        if d == 0 {
            return Err(AiError::ShapeMismatch("zero dimension"));
        }
        total = total
            .checked_mul(d)
            .ok_or(AiError::OutOfBounds("shape overflow"))?;
    }
    Ok(total)
}

pub fn decode_slice(dtype: DType, raw: &[u8], dst: &mut [f32]) -> Result<()> {
    match dtype {
        DType::F32 => {
            if raw.len() != dst.len() * 4 {
                return Err(AiError::ShapeMismatch("f32 decode length"));
            }
            for (chunk, slot) in raw.as_chunks::<4>().0.iter().zip(dst.iter_mut()) {
                *slot = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            }
        }
        DType::F16 => {
            if raw.len() != dst.len() * 2 {
                return Err(AiError::ShapeMismatch("f16 decode length"));
            }
            for (chunk, slot) in raw.as_chunks::<2>().0.iter().zip(dst.iter_mut()) {
                *slot = f16_to_f32(u16::from_le_bytes([chunk[0], chunk[1]]));
            }
        }
        DType::Q8_0 => {
            if !dst.len().is_multiple_of(QK8_0) {
                return Err(AiError::ShapeMismatch("q8_0 decode length"));
            }
            let mut tmp = [0.0f32; QK8_0];
            for (blk, out_blk) in raw
                .as_chunks::<Q8_0_BLOCK_BYTES>()
                .0
                .iter()
                .zip(dst.as_chunks_mut::<QK8_0>().0.iter_mut())
            {
                dequantize_q8_0_block(blk, &mut tmp);
                out_blk.copy_from_slice(&tmp);
            }
        }
        DType::Q4_0 => {
            if !dst.len().is_multiple_of(QK4_0) {
                return Err(AiError::ShapeMismatch("q4_0 decode length"));
            }
            let mut tmp = [0.0f32; QK4_0];
            for (blk, out_blk) in raw
                .as_chunks::<Q4_0_BLOCK_BYTES>()
                .0
                .iter()
                .zip(dst.as_chunks_mut::<QK4_0>().0.iter_mut())
            {
                dequantize_q4_0_block(blk, &mut tmp);
                out_blk.copy_from_slice(&tmp);
            }
        }
    }
    Ok(())
}
