//! Logit sampling: repetition penalty, temperature, top-k, top-p, and argmax.

use alloc::vec::Vec;

#[derive(Clone, Copy, Debug)]
pub struct SampleParams {
    pub temperature: f32,
    pub top_k: usize,
    pub top_p: f32,
    pub repeat_penalty: f32,
    pub seed: u64,
}

impl Default for SampleParams {
    fn default() -> Self {
        Self {
            temperature: 0.7,
            top_k: 40,
            top_p: 0.9,
            repeat_penalty: 1.1,
            seed: 0x5EED_F311_A100_0001,
        }
    }
}

/// Deterministic xorshift64* token sampler.
pub struct Sampler {
    params: SampleParams,
    rng_state: u64,
}

impl Sampler {
    pub fn new(params: SampleParams) -> Self {
        let seed = if params.seed == 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            params.seed
        };
        Self {
            params,
            rng_state: seed,
        }
    }

    fn next_f32(&mut self) -> f32 {
        let mut x = self.rng_state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng_state = x;
        let bits = (x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 40) as u32;
        (bits as f32) / ((1u32 << 24) as f32)
    }

    pub fn sample(&mut self, logits: &mut [f32], history: &[u32]) -> u32 {
        if logits.is_empty() {
            return 0;
        }
        // Repetition penalty on previously seen tokens.
        if self.params.repeat_penalty > 1.0 {
            let p = self.params.repeat_penalty;
            for &tok in history {
                if let Some(l) = logits.get_mut(tok as usize) {
                    if *l > 0.0 {
                        *l /= p;
                    } else {
                        *l *= p;
                    }
                }
            }
        }

        // Greedy argmax when temperature <= 0.
        if self.params.temperature <= 0.0 {
            let mut best_i = 0usize;
            let mut best_v = logits[0];
            for (i, &v) in logits.iter().enumerate().skip(1) {
                if v > best_v {
                    best_v = v;
                    best_i = i;
                }
            }
            return best_i as u32;
        }

        let inv_t = 1.0 / self.params.temperature;
        let mut pairs: Vec<(u32, f32)> = logits
            .iter()
            .enumerate()
            .map(|(i, &l)| (i as u32, l * inv_t))
            .collect();

        // Sort descending by logit.
        pairs.sort_by(|a, b| b.1.total_cmp(&a.1));
        if self.params.top_k > 0 && self.params.top_k < pairs.len() {
            pairs.truncate(self.params.top_k);
        }

        // Softmax over retained candidates.
        let max_l = pairs[0].1;
        let mut sum = 0.0f32;
        for (_, v) in &mut pairs {
            *v = libm::expf(*v - max_l);
            sum += *v;
        }
        if sum <= 0.0 {
            return pairs[0].0;
        }
        for (_, v) in &mut pairs {
            *v /= sum;
        }

        // Nucleus (top-p) truncation.
        if self.params.top_p > 0.0 && self.params.top_p < 1.0 {
            let mut cum = 0.0f32;
            let mut keep = pairs.len();
            for (idx, (_, p)) in pairs.iter().enumerate() {
                cum += *p;
                if cum >= self.params.top_p {
                    keep = idx + 1;
                    break;
                }
            }
            pairs.truncate(keep.max(1));
            let re_sum: f32 = pairs.iter().map(|(_, p)| *p).sum();
            if re_sum > 0.0 {
                for (_, p) in &mut pairs {
                    *p /= re_sum;
                }
            }
        }

        let r = self.next_f32();
        let mut cdf = 0.0f32;
        for &(tok, p) in &pairs {
            cdf += p;
            if r <= cdf {
                return tok;
            }
        }
        pairs[pairs.len() - 1].0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn greedy_and_top_p_sampling_work() {
        let mut s = Sampler::new(SampleParams {
            temperature: 0.0,
            ..SampleParams::default()
        });
        let mut logits = [0.1, 2.5, -1.0, 1.2];
        assert_eq!(s.sample(&mut logits, &[]), 1);

        let mut s2 = Sampler::new(SampleParams {
            temperature: 0.8,
            top_k: 2,
            top_p: 0.9,
            repeat_penalty: 1.0,
            seed: 1234,
        });
        let mut logits2 = [0.0, 5.0, 4.9, -10.0];
        let picked = s2.sample(&mut logits2, &[]);
        assert!(picked == 1 || picked == 2);
    }
}
