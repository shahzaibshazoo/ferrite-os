//! GGUF v2 / v3 binary container parser and writer.
//!
//! Reads metadata key-value pairs and tensor headers with strict bounds checking,
//! returning zero-copy slices into the model byte buffer.

use crate::tensor::{DType, Tensor};
use crate::{AiError, Result};
use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

pub const GGUF_MAGIC: &[u8; 4] = b"GGUF";
pub const DEFAULT_ALIGNMENT: usize = 32;

/// Decoded GGUF metadata value.
#[derive(Clone, Debug, PartialEq)]
pub enum GgufValue {
    U8(u8),
    I8(i8),
    U16(u16),
    I16(i16),
    U32(u32),
    I32(i32),
    F32(f32),
    Bool(bool),
    Str(String),
    Array(Vec<GgufValue>),
    U64(u64),
    I64(i64),
    F64(f64),
}

impl GgufValue {
    pub fn as_u32(&self) -> Option<u32> {
        match *self {
            Self::U32(v) => Some(v),
            Self::I32(v) if v >= 0 => Some(v as u32),
            Self::U64(v) => u32::try_from(v).ok(),
            _ => None,
        }
    }

    pub fn as_f32(&self) -> Option<f32> {
        match *self {
            Self::F32(v) => Some(v),
            Self::F64(v) => Some(v as f32),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_str_array(&self) -> Option<Vec<String>> {
        match self {
            Self::Array(items) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    out.push(item.as_str()?.to_string());
                }
                Some(out)
            }
            _ => None,
        }
    }

    pub fn as_f32_array(&self) -> Option<Vec<f32>> {
        match self {
            Self::Array(items) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    out.push(item.as_f32()?);
                }
                Some(out)
            }
            _ => None,
        }
    }
}

/// Header entry for one tensor stored in a GGUF file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GgufTensorInfo {
    pub name: String,
    /// Row-major dimensions (`[rows, cols]` for 2D, `[n]` for 1D).
    pub shape: Vec<usize>,
    pub dtype: DType,
    /// Offset relative to the start of the GGUF tensor data section.
    pub offset: usize,
    pub byte_size: usize,
}

/// Parsed GGUF file view borrowing the backing byte buffer.
#[derive(Clone, Debug)]
pub struct GgufFile<'a> {
    pub version: u32,
    pub alignment: usize,
    pub metadata: BTreeMap<String, GgufValue>,
    pub tensors: Vec<GgufTensorInfo>,
    pub data_offset: usize,
    raw: &'a [u8],
}

impl<'a> GgufFile<'a> {
    pub fn parse(raw: &'a [u8]) -> Result<Self> {
        let mut r = Reader::new(raw);
        let magic = r.take(4)?;
        if magic != GGUF_MAGIC {
            return Err(AiError::InvalidFormat("bad GGUF magic"));
        }
        let version = r.u32()?;
        if version != 2 && version != 3 {
            return Err(AiError::Unsupported("GGUF version (expected 2 or 3)"));
        }
        let tensor_count = r.u64()? as usize;
        let kv_count = r.u64()? as usize;
        if tensor_count > 65_536 || kv_count > 65_536 {
            return Err(AiError::OutOfBounds("excessive GGUF header counts"));
        }

        let mut metadata = BTreeMap::new();
        for _ in 0..kv_count {
            let key = r.string()?;
            let vtype = r.u32()?;
            let val = r.value(vtype)?;
            metadata.insert(key, val);
        }

        let alignment = metadata
            .get("general.alignment")
            .and_then(GgufValue::as_u32)
            .map(|v| (v as usize).max(1))
            .unwrap_or(DEFAULT_ALIGNMENT);

        let mut tensors = Vec::with_capacity(tensor_count);
        for _ in 0..tensor_count {
            let name = r.string()?;
            let n_dims = r.u32()? as usize;
            if n_dims == 0 || n_dims > 4 {
                return Err(AiError::InvalidFormat("invalid tensor n_dims"));
            }
            // GGUF stores dimensions fastest-varying first (ne0, ne1, ...).
            // Reverse to row-major `[rows, cols]` so ne0 is the contiguous inner dimension.
            let mut ggml_dims = Vec::with_capacity(n_dims);
            for _ in 0..n_dims {
                ggml_dims.push(r.u64()? as usize);
            }
            ggml_dims.reverse();
            let dtype = DType::from_ggml_id(r.u32()?)?;
            let offset = r.u64()? as usize;
            let elems = crate::tensor::shape_elems(&ggml_dims)?;
            let byte_size = dtype.byte_size(elems)?;
            tensors.push(GgufTensorInfo {
                name,
                shape: ggml_dims,
                dtype,
                offset,
                byte_size,
            });
        }

        let data_offset = align_up(r.pos, alignment);
        if data_offset > raw.len() {
            return Err(AiError::OutOfBounds("GGUF data offset beyond EOF"));
        }
        for t in &tensors {
            let start = data_offset
                .checked_add(t.offset)
                .ok_or(AiError::OutOfBounds("tensor offset overflow"))?;
            let end = start
                .checked_add(t.byte_size)
                .ok_or(AiError::OutOfBounds("tensor end overflow"))?;
            if end > raw.len() {
                return Err(AiError::OutOfBounds("tensor payload truncated"));
            }
        }

        Ok(Self {
            version,
            alignment,
            metadata,
            tensors,
            data_offset,
            raw,
        })
    }

    pub fn tensor_info(&self, name: &str) -> Option<&GgufTensorInfo> {
        self.tensors.iter().find(|t| t.name == name)
    }

    pub fn tensor_bytes(&self, name: &str) -> Result<&'a [u8]> {
        let info = self
            .tensor_info(name)
            .ok_or(AiError::MissingField("tensor not found"))?;
        let start = self.data_offset + info.offset;
        Ok(&self.raw[start..start + info.byte_size])
    }

    pub fn load_tensor(&self, name: &str) -> Result<Tensor> {
        let info = self
            .tensor_info(name)
            .ok_or(AiError::MissingField("tensor not found"))?;
        let start = self.data_offset + info.offset;
        let data = self.raw[start..start + info.byte_size].to_vec();
        Tensor::from_raw(info.dtype, info.shape.clone(), data)
    }

    pub fn architecture(&self) -> &str {
        self.metadata
            .get("general.architecture")
            .and_then(GgufValue::as_str)
            .unwrap_or("unknown")
    }
}

/// Serialize metadata and named tensors into a valid GGUF v3 binary buffer.
pub fn write_gguf(
    metadata: &[(String, GgufValue)],
    tensors: &[(&str, &Tensor)],
) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    out.extend_from_slice(GGUF_MAGIC);
    out.extend_from_slice(&3u32.to_le_bytes());
    out.extend_from_slice(&(tensors.len() as u64).to_le_bytes());
    out.extend_from_slice(&(metadata.len() as u64).to_le_bytes());

    for (k, v) in metadata {
        write_str(&mut out, k);
        write_typed_val(&mut out, v)?;
    }

    let mut rel_off = 0usize;
    let mut offsets = Vec::with_capacity(tensors.len());
    for (name, t) in tensors {
        write_str(&mut out, name);
        out.extend_from_slice(&(t.shape.len() as u32).to_le_bytes());
        // GGUF stores innermost dimension first.
        for &d in t.shape.iter().rev() {
            out.extend_from_slice(&(d as u64).to_le_bytes());
        }
        out.extend_from_slice(&t.dtype.ggml_id().to_le_bytes());
        out.extend_from_slice(&(rel_off as u64).to_le_bytes());
        offsets.push(rel_off);
        rel_off = align_up(rel_off + t.data.len(), DEFAULT_ALIGNMENT);
    }

    let data_start = align_up(out.len(), DEFAULT_ALIGNMENT);
    out.resize(data_start, 0);

    for ((_, t), off) in tensors.iter().zip(offsets) {
        let target = data_start + off;
        if out.len() < target {
            out.resize(target, 0);
        }
        out.extend_from_slice(&t.data);
    }
    Ok(out)
}

fn align_up(val: usize, align: usize) -> usize {
    let rem = val % align;
    if rem == 0 { val } else { val + (align - rem) }
}

fn write_str(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&(s.len() as u64).to_le_bytes());
    out.extend_from_slice(s.as_bytes());
}

fn gguf_type_id(v: &GgufValue) -> u32 {
    match v {
        GgufValue::U8(_) => 0,
        GgufValue::I8(_) => 1,
        GgufValue::U16(_) => 2,
        GgufValue::I16(_) => 3,
        GgufValue::U32(_) => 4,
        GgufValue::I32(_) => 5,
        GgufValue::F32(_) => 6,
        GgufValue::Bool(_) => 7,
        GgufValue::Str(_) => 8,
        GgufValue::Array(_) => 9,
        GgufValue::U64(_) => 10,
        GgufValue::I64(_) => 11,
        GgufValue::F64(_) => 12,
    }
}

fn write_typed_val(out: &mut Vec<u8>, v: &GgufValue) -> Result<()> {
    out.extend_from_slice(&gguf_type_id(v).to_le_bytes());
    write_raw_val(out, v)
}

fn write_raw_val(out: &mut Vec<u8>, v: &GgufValue) -> Result<()> {
    match v {
        GgufValue::U8(x) => out.push(*x),
        GgufValue::I8(x) => out.push(*x as u8),
        GgufValue::U16(x) => out.extend_from_slice(&x.to_le_bytes()),
        GgufValue::I16(x) => out.extend_from_slice(&x.to_le_bytes()),
        GgufValue::U32(x) => out.extend_from_slice(&x.to_le_bytes()),
        GgufValue::I32(x) => out.extend_from_slice(&x.to_le_bytes()),
        GgufValue::F32(x) => out.extend_from_slice(&x.to_le_bytes()),
        GgufValue::Bool(x) => out.push(u8::from(*x)),
        GgufValue::Str(s) => write_str(out, s),
        GgufValue::Array(items) => {
            let elem_type = items.first().map(gguf_type_id).unwrap_or(8);
            out.extend_from_slice(&elem_type.to_le_bytes());
            out.extend_from_slice(&(items.len() as u64).to_le_bytes());
            for item in items {
                if gguf_type_id(item) != elem_type {
                    return Err(AiError::InvalidFormat("heterogeneous GGUF array"));
                }
                write_raw_val(out, item)?;
            }
        }
        GgufValue::U64(x) => out.extend_from_slice(&x.to_le_bytes()),
        GgufValue::I64(x) => out.extend_from_slice(&x.to_le_bytes()),
        GgufValue::F64(x) => out.extend_from_slice(&x.to_le_bytes()),
    }
    Ok(())
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or(AiError::OutOfBounds("reader overflow"))?;
        if end > self.buf.len() {
            return Err(AiError::OutOfBounds("unexpected EOF in GGUF"));
        }
        let s = &self.buf[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn u32(&mut self) -> Result<u32> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u64(&mut self) -> Result<u64> {
        let b = self.take(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn string(&mut self) -> Result<String> {
        let len = self.u64()? as usize;
        if len > 16 * 1024 * 1024 {
            return Err(AiError::OutOfBounds("GGUF string too large"));
        }
        let bytes = self.take(len)?;
        let s = core::str::from_utf8(bytes)
            .map_err(|_| AiError::InvalidFormat("non-UTF8 GGUF string"))?;
        Ok(s.to_string())
    }

    fn value(&mut self, vtype: u32) -> Result<GgufValue> {
        match vtype {
            0 => Ok(GgufValue::U8(self.u8()?)),
            1 => Ok(GgufValue::I8(self.u8()? as i8)),
            2 => Ok(GgufValue::U16(self.u16()?)),
            3 => Ok(GgufValue::I16(self.u16()? as i16)),
            4 => Ok(GgufValue::U32(self.u32()?)),
            5 => Ok(GgufValue::I32(self.u32()? as i32)),
            6 => Ok(GgufValue::F32(f32::from_bits(self.u32()?))),
            7 => Ok(GgufValue::Bool(self.u8()? != 0)),
            8 => Ok(GgufValue::Str(self.string()?)),
            9 => {
                let elem_type = self.u32()?;
                let count = self.u64()? as usize;
                if count > 2_000_000 {
                    return Err(AiError::OutOfBounds("GGUF array too large"));
                }
                let mut items = Vec::with_capacity(count);
                for _ in 0..count {
                    items.push(self.value(elem_type)?);
                }
                Ok(GgufValue::Array(items))
            }
            10 => Ok(GgufValue::U64(self.u64()?)),
            11 => Ok(GgufValue::I64(self.u64()? as i64)),
            12 => Ok(GgufValue::F64(f64::from_bits(self.u64()?))),
            _ => Err(AiError::Unsupported("GGUF metadata value type")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn gguf_write_and_parse_round_trip() {
        let t =
            Tensor::from_f32(vec![2, 4], &[1.0, 2.0, 3.0, 4.0, -1.0, -2.0, -3.0, -4.0]).unwrap();
        let meta = vec![
            (
                "general.architecture".to_string(),
                GgufValue::Str("llama".to_string()),
            ),
            ("llama.embedding_length".to_string(), GgufValue::U32(4)),
            (
                "tokenizer.ggml.tokens".to_string(),
                GgufValue::Array(vec![
                    GgufValue::Str("<bos>".to_string()),
                    GgufValue::Str("hello".to_string()),
                ]),
            ),
        ];
        let bytes = write_gguf(&meta, &[("token_embd.weight", &t)]).unwrap();
        let parsed = GgufFile::parse(&bytes).unwrap();
        assert_eq!(parsed.version, 3);
        assert_eq!(parsed.architecture(), "llama");
        let loaded = parsed.load_tensor("token_embd.weight").unwrap();
        assert_eq!(loaded.shape, vec![2, 4]);
        assert_eq!(loaded.to_f32_vec().unwrap(), t.to_f32_vec().unwrap());
    }
}
