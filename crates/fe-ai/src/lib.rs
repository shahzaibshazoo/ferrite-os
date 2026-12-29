//! Pure-Rust local AI inference engine for Ferrite OS (`fe-ai`).
//!
//! Provides quantized tensor storage (`F32`, `F16`, `Q8_0`, `Q4_0`), base ARMv8.0-A
//! NEON and multi-threaded matrix multiplication, a GGUF v2/v3 parser and serializer,
//! BPE tokenization, chat templates, a Llama-family decoder transformer with KV cache,
//! top-k/top-p/temperature sampling, and a lightweight 2D CNN image classifier.
#![no_std]

extern crate alloc;

pub mod chat;
pub mod gguf;
pub mod matmul;
pub mod quant;
pub mod sampler;
pub mod tensor;
pub mod tokenizer;
pub mod transformer;
pub mod vision;

use alloc::string::String;
use core::fmt;

/// Errors returned by `fe-ai` loading, parsing, or inference routines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AiError {
    InvalidFormat(&'static str),
    Unsupported(&'static str),
    MissingField(&'static str),
    ShapeMismatch(&'static str),
    OutOfBounds(&'static str),
    Io(String),
}

impl fmt::Display for AiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidFormat(m) => write!(f, "invalid format: {m}"),
            Self::Unsupported(m) => write!(f, "unsupported: {m}"),
            Self::MissingField(m) => write!(f, "missing field: {m}"),
            Self::ShapeMismatch(m) => write!(f, "shape mismatch: {m}"),
            Self::OutOfBounds(m) => write!(f, "out of bounds: {m}"),
            Self::Io(m) => write!(f, "io error: {m}"),
        }
    }
}

pub type Result<T> = core::result::Result<T, AiError>;
