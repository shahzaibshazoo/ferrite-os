//! Llama-family decoder-only transformer loaded from GGUF with per-layer KV cache.

use crate::gguf::GgufFile;
use crate::matmul::{dot_f32, matvec};
use crate::sampler::{SampleParams, Sampler};
use crate::tensor::Tensor;
use crate::tokenizer::Tokenizer;
use crate::{AiError, Result};
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

/// Hyperparameters parsed from GGUF metadata.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ModelConfig {
    pub vocab_size: usize,
    pub dim: usize,
    pub hidden_dim: usize,
    pub n_layers: usize,
    pub n_heads: usize,
    pub n_kv_heads: usize,
    pub context_len: usize,
    pub rms_norm_eps: f32,
    pub rope_theta: f32,
}

impl ModelConfig {
    pub fn head_dim(&self) -> usize {
        self.dim / self.n_heads
    }

    pub fn kv_dim(&self) -> usize {
        self.n_kv_heads * self.head_dim()
    }
}

struct LayerWeights {
    attn_norm: Vec<f32>,
    wq: Tensor,
    wk: Tensor,
    wv: Tensor,
    wo: Tensor,
    ffn_norm: Vec<f32>,
    w_gate: Tensor,
    w_up: Tensor,
    w_down: Tensor,
}

/// Per-session key/value cache for autoregressive decoding.
pub struct KvCache {
    pub pos: usize,
    max_seq: usize,
    keys: Vec<Vec<f32>>,
    values: Vec<Vec<f32>>,
}

impl KvCache {
    pub fn new(cfg: &ModelConfig, max_seq: usize) -> Self {
        let max_seq = max_seq.min(cfg.context_len).max(1);
        let kv_dim = cfg.kv_dim();
        let keys = (0..cfg.n_layers)
            .map(|_| vec![0.0f32; max_seq * kv_dim])
            .collect();
        let values = (0..cfg.n_layers)
            .map(|_| vec![0.0f32; max_seq * kv_dim])
            .collect();
        Self {
            pos: 0,
            max_seq,
            keys,
            values,
        }
    }

    pub fn reset(&mut self) {
        self.pos = 0;
    }
}

/// Complete loaded transformer model + tokenizer.
pub struct TransformerModel {
    pub config: ModelConfig,
    pub tokenizer: Tokenizer,
    token_embd: Tensor,
    layers: Vec<LayerWeights>,
    output_norm: Vec<f32>,
    output_weight: Tensor,
}

impl TransformerModel {
    pub fn from_gguf_bytes(raw: &[u8]) -> Result<Self> {
        let gguf = GgufFile::parse(raw)?;
        Self::from_gguf(&gguf)
    }

    pub fn from_gguf(file: &GgufFile<'_>) -> Result<Self> {
        let arch = file.architecture();
        let get_u32 = |suffix: &str| -> Option<u32> {
            file.metadata
                .get(&format!("{arch}.{suffix}"))
                .or_else(|| file.metadata.get(&format!("llama.{suffix}")))
                .and_then(|v| v.as_u32())
        };
        let get_f32 = |suffix: &str| -> Option<f32> {
            file.metadata
                .get(&format!("{arch}.{suffix}"))
                .or_else(|| file.metadata.get(&format!("llama.{suffix}")))
                .and_then(|v| v.as_f32())
        };

        let tokenizer = Tokenizer::from_gguf(file)?;
        let token_embd = file.load_tensor("token_embd.weight")?;
        if token_embd.shape.len() != 2 {
            return Err(AiError::ShapeMismatch("token_embd must be 2D"));
        }
        let vocab_size = token_embd.shape[0];
        let dim = get_u32("embedding_length")
            .map(|v| v as usize)
            .unwrap_or(token_embd.shape[1]);
        let n_layers = get_u32("block_count").ok_or(AiError::MissingField("block_count"))? as usize;
        let n_heads = get_u32("attention.head_count")
            .ok_or(AiError::MissingField("attention.head_count"))? as usize;
        let n_kv_heads = get_u32("attention.head_count_kv")
            .map(|v| v as usize)
            .unwrap_or(n_heads);
        let hidden_dim = get_u32("feed_forward_length")
            .ok_or(AiError::MissingField("feed_forward_length"))? as usize;
        let context_len = get_u32("context_length").unwrap_or(2048) as usize;
        let rms_norm_eps = get_f32("attention.layer_norm_rms_epsilon").unwrap_or(1e-5);
        let rope_theta = get_f32("rope.freq_base").unwrap_or(10_000.0);

        if n_heads == 0
            || n_kv_heads == 0
            || !dim.is_multiple_of(n_heads)
            || !n_heads.is_multiple_of(n_kv_heads)
        {
            return Err(AiError::InvalidFormat("invalid head dimensions"));
        }

        let mut layers = Vec::with_capacity(n_layers);
        for l in 0..n_layers {
            layers.push(LayerWeights {
                attn_norm: file
                    .load_tensor(&format!("blk.{l}.attn_norm.weight"))?
                    .to_f32_vec()?,
                wq: file.load_tensor(&format!("blk.{l}.attn_q.weight"))?,
                wk: file.load_tensor(&format!("blk.{l}.attn_k.weight"))?,
                wv: file.load_tensor(&format!("blk.{l}.attn_v.weight"))?,
                wo: file.load_tensor(&format!("blk.{l}.attn_output.weight"))?,
                ffn_norm: file
                    .load_tensor(&format!("blk.{l}.ffn_norm.weight"))?
                    .to_f32_vec()?,
                w_gate: file.load_tensor(&format!("blk.{l}.ffn_gate.weight"))?,
                w_up: file.load_tensor(&format!("blk.{l}.ffn_up.weight"))?,
                w_down: file.load_tensor(&format!("blk.{l}.ffn_down.weight"))?,
            });
        }

        let output_norm = file.load_tensor("output_norm.weight")?.to_f32_vec()?;
        let output_weight = match file.load_tensor("output.weight") {
            Ok(w) => w,
            Err(_) => token_embd.clone(), // Tied embeddings fallback
        };

        Ok(Self {
            config: ModelConfig {
                vocab_size,
                dim,
                hidden_dim,
                n_layers,
                n_heads,
                n_kv_heads,
                context_len,
                rms_norm_eps,
                rope_theta,
            },
            tokenizer,
            token_embd,
            layers,
            output_norm,
            output_weight,
        })
    }

    /// Run one token forward step at `cache.pos`, returning logits of length `vocab_size`.
    pub fn forward(&self, token: u32, cache: &mut KvCache, threads: usize) -> Result<Vec<f32>> {
        let pos = cache.pos;
        if pos >= cache.max_seq {
            return Err(AiError::OutOfBounds("KV cache context window full"));
        }
        let cfg = &self.config;
        let dim = cfg.dim;
        let kv_dim = cfg.kv_dim();
        let head_dim = cfg.head_dim();
        let kv_mul = cfg.n_heads / cfg.n_kv_heads;

        let mut x = vec![0.0f32; dim];
        self.token_embd.decode_row(token as usize, &mut x)?;

        let mut xb = vec![0.0f32; dim];
        let mut xb2 = vec![0.0f32; dim];
        let mut q = vec![0.0f32; dim];
        let mut k = vec![0.0f32; kv_dim];
        let mut v = vec![0.0f32; kv_dim];
        let mut att = vec![0.0f32; pos + 1];
        let mut hb = vec![0.0f32; cfg.hidden_dim];
        let mut hb2 = vec![0.0f32; cfg.hidden_dim];

        for (l, layer) in self.layers.iter().enumerate() {
            rmsnorm(&mut xb, &x, &layer.attn_norm, cfg.rms_norm_eps);
            matvec(&layer.wq, &xb, &mut q, threads)?;
            matvec(&layer.wk, &xb, &mut k, threads)?;
            matvec(&layer.wv, &xb, &mut v, threads)?;

            apply_rope(&mut q, cfg.n_heads, head_dim, pos, cfg.rope_theta);
            apply_rope(&mut k, cfg.n_kv_heads, head_dim, pos, cfg.rope_theta);

            // Store K and V into cache at current position.
            let off = pos * kv_dim;
            cache.keys[l][off..off + kv_dim].copy_from_slice(&k);
            cache.values[l][off..off + kv_dim].copy_from_slice(&v);

            // Multi-head / grouped-query scaled dot-product attention.
            let scale = 1.0 / libm::sqrtf(head_dim as f32);
            for h in 0..cfg.n_heads {
                let q_head = &q[h * head_dim..(h + 1) * head_dim];
                let kv_h = h / kv_mul;
                for (t, att_slot) in att.iter_mut().enumerate().take(pos + 1) {
                    let k_off = t * kv_dim + kv_h * head_dim;
                    let k_head = &cache.keys[l][k_off..k_off + head_dim];
                    *att_slot = dot_f32(q_head, k_head) * scale;
                }
                softmax_inplace(&mut att[..=pos]);
                let xb_head = &mut xb[h * head_dim..(h + 1) * head_dim];
                xb_head.fill(0.0);
                for (t, &a) in att.iter().enumerate().take(pos + 1) {
                    let v_off = t * kv_dim + kv_h * head_dim;
                    let v_head = &cache.values[l][v_off..v_off + head_dim];
                    for d in 0..head_dim {
                        xb_head[d] += a * v_head[d];
                    }
                }
            }

            matvec(&layer.wo, &xb, &mut xb2, threads)?;
            for i in 0..dim {
                x[i] += xb2[i];
            }

            // SwiGLU FFN.
            rmsnorm(&mut xb, &x, &layer.ffn_norm, cfg.rms_norm_eps);
            matvec(&layer.w_gate, &xb, &mut hb, threads)?;
            matvec(&layer.w_up, &xb, &mut hb2, threads)?;
            for i in 0..cfg.hidden_dim {
                let g = hb[i];
                let silu = g / (1.0 + libm::expf(-g));
                hb[i] = silu * hb2[i];
            }
            matvec(&layer.w_down, &hb, &mut xb2, threads)?;
            for i in 0..dim {
                x[i] += xb2[i];
            }
        }

        rmsnorm(&mut xb, &x, &self.output_norm, cfg.rms_norm_eps);
        let mut logits = vec![0.0f32; cfg.vocab_size];
        matvec(&self.output_weight, &xb, &mut logits, threads)?;
        cache.pos += 1;
        Ok(logits)
    }

    /// Generate up to `max_tokens` continuation tokens from `prompt`.
    pub fn generate(
        &self,
        prompt: &str,
        max_tokens: usize,
        params: SampleParams,
        threads: usize,
    ) -> Result<(String, Vec<u32>)> {
        let prompt_ids = self.tokenizer.encode(prompt, true);
        if prompt_ids.is_empty() {
            return Err(AiError::InvalidFormat("empty prompt tokens"));
        }
        let max_seq = (prompt_ids.len() + max_tokens + 1).min(self.config.context_len);
        let mut cache = KvCache::new(&self.config, max_seq);
        let mut sampler = Sampler::new(params);
        let mut history = Vec::new();
        let mut logits = Vec::new();

        for &tok in &prompt_ids {
            if cache.pos >= max_seq {
                break;
            }
            logits = self.forward(tok, &mut cache, threads)?;
            history.push(tok);
        }

        let mut generated = Vec::new();
        for _ in 0..max_tokens {
            if cache.pos >= max_seq {
                break;
            }
            let next = sampler.sample(&mut logits, &history);
            if next == self.tokenizer.eos_id {
                break;
            }
            generated.push(next);
            history.push(next);
            logits = self.forward(next, &mut cache, threads)?;
        }

        let text = self.tokenizer.decode(&generated);
        Ok((text, generated))
    }
}

fn rmsnorm(out: &mut [f32], x: &[f32], weight: &[f32], eps: f32) {
    let ss = dot_f32(x, x) / (x.len() as f32);
    let inv = 1.0 / libm::sqrtf(ss + eps);
    for i in 0..x.len() {
        out[i] = x[i] * inv * weight[i];
    }
}

fn apply_rope(vec: &mut [f32], n_heads: usize, head_dim: usize, pos: usize, theta: f32) {
    for h in 0..n_heads {
        let base = h * head_dim;
        let mut i = 0usize;
        while i + 1 < head_dim {
            let freq = 1.0 / libm::powf(theta, (i as f32) / (head_dim as f32));
            let angle = (pos as f32) * freq;
            let cos = libm::cosf(angle);
            let sin = libm::sinf(angle);
            let v0 = vec[base + i];
            let v1 = vec[base + i + 1];
            vec[base + i] = v0 * cos - v1 * sin;
            vec[base + i + 1] = v0 * sin + v1 * cos;
            i += 2;
        }
    }
}

fn softmax_inplace(x: &mut [f32]) {
    let mut max_v = x[0];
    for &v in x.iter().skip(1) {
        if v > max_v {
            max_v = v;
        }
    }
    let mut sum = 0.0f32;
    for v in x.iter_mut() {
        *v = libm::expf(*v - max_v);
        sum += *v;
    }
    if sum > 0.0 {
        for v in x.iter_mut() {
            *v /= sum;
        }
    }
}

/// Build a tiny valid GGUF v3 transformer model in memory (for tests and smoke runs).
pub fn build_tiny_test_gguf() -> Result<Vec<u8>> {
    use crate::gguf::{GgufValue, write_gguf};
    use crate::quant::quantize_q8_0;
    use crate::tensor::DType;
    use alloc::string::ToString;

    let dim = 32usize;
    let hidden = 64usize;
    let vocab = [
        "<unk>", "<bos>", "<eos>", "h", "i", "o", "k", " ", "hi", "ok",
    ];
    let vocab_size = vocab.len();

    let meta = vec![
        (
            "general.architecture".to_string(),
            GgufValue::Str("llama".to_string()),
        ),
        (
            "general.name".to_string(),
            GgufValue::Str("ferrite-tiny-test".to_string()),
        ),
        (
            "llama.embedding_length".to_string(),
            GgufValue::U32(dim as u32),
        ),
        ("llama.block_count".to_string(), GgufValue::U32(1)),
        ("llama.attention.head_count".to_string(), GgufValue::U32(4)),
        (
            "llama.attention.head_count_kv".to_string(),
            GgufValue::U32(2),
        ),
        (
            "llama.feed_forward_length".to_string(),
            GgufValue::U32(hidden as u32),
        ),
        ("llama.context_length".to_string(), GgufValue::U32(64)),
        (
            "llama.attention.layer_norm_rms_epsilon".to_string(),
            GgufValue::F32(1e-5),
        ),
        ("llama.rope.freq_base".to_string(), GgufValue::F32(10_000.0)),
        (
            "tokenizer.ggml.tokens".to_string(),
            GgufValue::Array(
                vocab
                    .iter()
                    .map(|s| GgufValue::Str((*s).to_string()))
                    .collect(),
            ),
        ),
        (
            "tokenizer.ggml.scores".to_string(),
            GgufValue::Array(
                [0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 1.0, 5.0, 5.0]
                    .into_iter()
                    .map(GgufValue::F32)
                    .collect(),
            ),
        ),
        ("tokenizer.ggml.bos_token_id".to_string(), GgufValue::U32(1)),
        ("tokenizer.ggml.eos_token_id".to_string(), GgufValue::U32(2)),
    ];

    let det_mat = |r: usize, c: usize, seed: usize| -> Vec<f32> {
        let mut v = Vec::with_capacity(r * c);
        for i in 0..(r * c) {
            let x = ((i * 31 + seed * 17) % 23) as f32 * 0.02 - 0.22;
            v.push(x);
        }
        v
    };

    let token_embd = Tensor::from_f32(vec![vocab_size, dim], &det_mat(vocab_size, dim, 1))?;
    let ones = Tensor::from_f32(vec![dim], &vec![1.0; dim])?;
    let wq = Tensor::from_raw(
        DType::Q8_0,
        vec![dim, dim],
        quantize_q8_0(&det_mat(dim, dim, 2)),
    )?;
    let wk = Tensor::from_raw(
        DType::Q8_0,
        vec![dim / 2, dim],
        quantize_q8_0(&det_mat(dim / 2, dim, 3)),
    )?;
    let wv = Tensor::from_raw(
        DType::Q8_0,
        vec![dim / 2, dim],
        quantize_q8_0(&det_mat(dim / 2, dim, 4)),
    )?;
    let wo = Tensor::from_raw(
        DType::Q8_0,
        vec![dim, dim],
        quantize_q8_0(&det_mat(dim, dim, 5)),
    )?;
    let w_gate = Tensor::from_raw(
        DType::Q8_0,
        vec![hidden, dim],
        quantize_q8_0(&det_mat(hidden, dim, 6)),
    )?;
    let w_up = Tensor::from_raw(
        DType::Q8_0,
        vec![hidden, dim],
        quantize_q8_0(&det_mat(hidden, dim, 7)),
    )?;
    let w_down = Tensor::from_raw(
        DType::Q8_0,
        vec![dim, hidden],
        quantize_q8_0(&det_mat(dim, hidden, 8)),
    )?;
    let mut out_vals = det_mat(vocab_size, dim, 9);
    // Zero <eos> (id 2) logits so synthetic test model always generates non-EOS tokens.
    for v in &mut out_vals[2 * dim..3 * dim] {
        *v = 0.0;
    }
    // Give token 9 ("ok") strong positive weights matching the RMSNorm scale.
    for v in &mut out_vals[9 * dim..10 * dim] {
        *v = 1.0;
    }
    let output_w = Tensor::from_f32(vec![vocab_size, dim], &out_vals)?;

    write_gguf(
        &meta,
        &[
            ("token_embd.weight", &token_embd),
            ("blk.0.attn_norm.weight", &ones),
            ("blk.0.attn_q.weight", &wq),
            ("blk.0.attn_k.weight", &wk),
            ("blk.0.attn_v.weight", &wv),
            ("blk.0.attn_output.weight", &wo),
            ("blk.0.ffn_norm.weight", &ones),
            ("blk.0.ffn_gate.weight", &w_gate),
            ("blk.0.ffn_up.weight", &w_up),
            ("blk.0.ffn_down.weight", &w_down),
            ("output_norm.weight", &ones),
            ("output.weight", &output_w),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiny_gguf_model_loads_and_generates_tokens() {
        let bytes = build_tiny_test_gguf().unwrap();
        let model = TransformerModel::from_gguf_bytes(&bytes).unwrap();
        assert_eq!(model.config.dim, 32);
        assert_eq!(model.config.n_layers, 1);
        assert_eq!(model.config.n_heads, 4);
        assert_eq!(model.config.n_kv_heads, 2);

        let params = SampleParams {
            temperature: 0.0,
            ..SampleParams::default()
        };
        let (text1, ids1) = model.generate("hi", 4, params, 1).unwrap();
        let (text2, ids2) = model.generate("hi", 4, params, 2).unwrap();
        assert_eq!(ids1, ids2);
        assert_eq!(text1, text2);
        assert!(!ids1.is_empty());
    }
}
