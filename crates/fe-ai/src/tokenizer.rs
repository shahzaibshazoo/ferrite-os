//! BPE / SentencePiece-compatible tokenizer loaded from GGUF vocabulary metadata.

use crate::gguf::GgufFile;
use crate::{AiError, Result};
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// Token vocabulary with merge scores and special token IDs.
#[derive(Clone, Debug)]
pub struct Tokenizer {
    pub vocab: Vec<String>,
    pub scores: Vec<f32>,
    token_to_id: BTreeMap<String, u32>,
    pub bos_id: u32,
    pub eos_id: u32,
}

impl Tokenizer {
    pub fn new(vocab: Vec<String>, scores: Vec<f32>, bos_id: u32, eos_id: u32) -> Result<Self> {
        if vocab.is_empty() {
            return Err(AiError::InvalidFormat("empty tokenizer vocabulary"));
        }
        let mut token_to_id = BTreeMap::new();
        for (idx, tok) in vocab.iter().enumerate() {
            token_to_id.insert(tok.clone(), idx as u32);
        }
        let scores = if scores.len() == vocab.len() {
            scores
        } else {
            alloc::vec![0.0; vocab.len()]
        };
        Ok(Self {
            vocab,
            scores,
            token_to_id,
            bos_id,
            eos_id,
        })
    }

    pub fn from_gguf(file: &GgufFile<'_>) -> Result<Self> {
        let vocab = file
            .metadata
            .get("tokenizer.ggml.tokens")
            .and_then(|v| v.as_str_array())
            .ok_or(AiError::MissingField("tokenizer.ggml.tokens"))?;
        let scores = file
            .metadata
            .get("tokenizer.ggml.scores")
            .and_then(|v| v.as_f32_array())
            .unwrap_or_default();
        let bos_id = file
            .metadata
            .get("tokenizer.ggml.bos_token_id")
            .and_then(|v| v.as_u32())
            .unwrap_or(1.min(vocab.len().saturating_sub(1) as u32));
        let eos_id = file
            .metadata
            .get("tokenizer.ggml.eos_token_id")
            .and_then(|v| v.as_u32())
            .unwrap_or(2.min(vocab.len().saturating_sub(1) as u32));
        Self::new(vocab, scores, bos_id, eos_id)
    }

    pub fn vocab_size(&self) -> usize {
        self.vocab.len()
    }

    /// Encode UTF-8 text into token IDs using character-seeded BPE merge loops
    /// with `<0xXX>` byte fallback for unseen characters.
    pub fn encode(&self, text: &str, add_bos: bool) -> Vec<u32> {
        let mut tokens = Vec::new();
        if add_bos {
            tokens.push(self.bos_id);
        }
        if text.is_empty() {
            return tokens;
        }

        // Seed with individual UTF-8 characters or `<0xXX>` byte fallbacks.
        let mut pieces: Vec<u32> = Vec::new();
        let mut buf = [0u8; 4];
        for ch in text.chars() {
            let s = ch.encode_utf8(&mut buf);
            if let Some(&id) = self.token_to_id.get(s) {
                pieces.push(id);
            } else {
                for &b in s.as_bytes() {
                    let hex = format!("<0x{b:02X}>");
                    if let Some(&id) = self.token_to_id.get(&hex) {
                        pieces.push(id);
                    }
                }
            }
        }

        // Iteratively merge the highest-scoring adjacent token pair present in vocab.
        loop {
            let mut best_score = f32::NEG_INFINITY;
            let mut best_idx = None;
            let mut best_id = 0u32;

            for i in 0..pieces.len().saturating_sub(1) {
                let mut merged = String::new();
                merged.push_str(&self.vocab[pieces[i] as usize]);
                merged.push_str(&self.vocab[pieces[i + 1] as usize]);
                if let Some(&id) = self.token_to_id.get(&merged) {
                    let sc = self.scores[id as usize];
                    if sc > best_score {
                        best_score = sc;
                        best_idx = Some(i);
                        best_id = id;
                    }
                }
            }

            if let Some(idx) = best_idx {
                pieces[idx] = best_id;
                pieces.remove(idx + 1);
            } else {
                break;
            }
        }

        tokens.extend_from_slice(&pieces);
        tokens
    }

    /// Decode a sequence of token IDs back to UTF-8 text (skipping BOS/EOS).
    pub fn decode(&self, ids: &[u32]) -> String {
        let mut bytes = Vec::new();
        for &id in ids {
            if id == self.bos_id || id == self.eos_id {
                continue;
            }
            if let Some(tok) = self.vocab.get(id as usize) {
                if tok.len() == 6
                    && tok.starts_with("<0x")
                    && tok.ends_with('>')
                    && let Ok(b) = u8::from_str_radix(&tok[3..5], 16)
                {
                    bytes.push(b);
                    continue;
                }
                // SentencePiece U+2581 space normalization.
                let normalized = tok.replace('\u{2581}', " ");
                bytes.extend_from_slice(normalized.as_bytes());
            }
        }
        String::from_utf8_lossy(&bytes).to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn bpe_encode_merges_and_decodes() {
        let vocab = vec![
            "<unk>".to_string(),
            "<bos>".to_string(),
            "<eos>".to_string(),
            "h".to_string(),
            "i".to_string(),
            "hi".to_string(),
            " ".to_string(),
            "!".to_string(),
        ];
        let scores = vec![0.0, 0.0, 0.0, 1.0, 1.0, 5.0, 1.0, 1.0];
        let tok = Tokenizer::new(vocab, scores, 1, 2).unwrap();
        let ids = tok.encode("hi!", true);
        assert_eq!(ids, vec![1, 5, 7]);
        assert_eq!(tok.decode(&ids), "hi!");
    }
}
