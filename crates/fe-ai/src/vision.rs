//! Lightweight pure-Rust 2D CNN image classifier (`Conv2D -> ReLU6 -> GAP -> Linear`).

use crate::{AiError, Result};
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

/// Top-k classification prediction.
#[derive(Clone, Debug, PartialEq)]
pub struct Prediction {
    pub class_id: usize,
    pub label: String,
    pub probability: f32,
}

/// Compact 1-conv + global-average-pool + linear image classifier.
#[derive(Clone, Debug)]
pub struct VisionModel {
    pub input_w: usize,
    pub input_h: usize,
    pub conv_out: usize,
    /// `[conv_out, 3, 3, 3]` RGB 3x3 convolution kernels.
    pub conv_w: Vec<f32>,
    pub conv_b: Vec<f32>,
    /// `[num_classes, conv_out]` classification head.
    pub fc_w: Vec<f32>,
    pub fc_b: Vec<f32>,
    pub labels: Vec<String>,
}

impl VisionModel {
    pub fn validate(&self) -> Result<()> {
        if self.input_w == 0 || self.input_h == 0 || self.conv_out == 0 || self.labels.is_empty() {
            return Err(AiError::InvalidFormat("empty vision model dimensions"));
        }
        if self.conv_w.len() != self.conv_out * 3 * 3 * 3 || self.conv_b.len() != self.conv_out {
            return Err(AiError::ShapeMismatch("vision conv weights"));
        }
        if self.fc_w.len() != self.labels.len() * self.conv_out
            || self.fc_b.len() != self.labels.len()
        {
            return Err(AiError::ShapeMismatch("vision fc weights"));
        }
        Ok(())
    }

    /// Classify an RGB8 image (`width * height * 3` bytes) and return top-k predictions.
    pub fn classify_rgb(
        &self,
        rgb: &[u8],
        width: usize,
        height: usize,
        top_k: usize,
    ) -> Result<Vec<Prediction>> {
        self.validate()?;
        if width == 0 || height == 0 || rgb.len() != width * height * 3 {
            return Err(AiError::ShapeMismatch("RGB buffer size mismatch"));
        }

        // Nearest/bilinear resize to `[3, input_h, input_w]` normalized to `[0.0, 1.0]`.
        let iw = self.input_w;
        let ih = self.input_h;
        let mut img = vec![0.0f32; 3 * ih * iw];
        for y in 0..ih {
            let sy = (y * height) / ih;
            for x in 0..iw {
                let sx = (x * width) / iw;
                let src_idx = (sy * width + sx) * 3;
                for c in 0..3 {
                    img[c * ih * iw + y * iw + x] = f32::from(rgb[src_idx + c]) / 255.0;
                }
            }
        }

        // 3x3 same-padded Conv2D + ReLU6 + Global Average Pool.
        let mut gap = vec![0.0f32; self.conv_out];
        let area = (iw * ih) as f32;
        for oc in 0..self.conv_out {
            let mut acc_spatial = 0.0f32;
            let k_base = oc * 27;
            let bias = self.conv_b[oc];
            for y in 0..ih {
                for x in 0..iw {
                    let mut sum = bias;
                    for ic in 0..3 {
                        for ky in 0..3usize {
                            let iy = y as isize + ky as isize - 1;
                            if iy < 0 || iy >= ih as isize {
                                continue;
                            }
                            for kx in 0..3usize {
                                let ix = x as isize + kx as isize - 1;
                                if ix < 0 || ix >= iw as isize {
                                    continue;
                                }
                                let px = img[ic * ih * iw + (iy as usize) * iw + (ix as usize)];
                                let w = self.conv_w[k_base + ic * 9 + ky * 3 + kx];
                                sum += px * w;
                            }
                        }
                    }
                    acc_spatial += sum.clamp(0.0, 6.0);
                }
            }
            gap[oc] = acc_spatial / area;
        }

        // Linear head + softmax.
        let n_cls = self.labels.len();
        let mut logits = vec![0.0f32; n_cls];
        let mut max_l = f32::NEG_INFINITY;
        for c in 0..n_cls {
            let mut s = self.fc_b[c];
            for oc in 0..self.conv_out {
                s += self.fc_w[c * self.conv_out + oc] * gap[oc];
            }
            logits[c] = s;
            if s > max_l {
                max_l = s;
            }
        }
        let mut exp_sum = 0.0f32;
        for l in &mut logits {
            *l = libm::expf(*l - max_l);
            exp_sum += *l;
        }

        let mut preds: Vec<Prediction> = logits
            .into_iter()
            .enumerate()
            .map(|(i, p)| Prediction {
                class_id: i,
                label: self.labels[i].clone(),
                probability: if exp_sum > 0.0 { p / exp_sum } else { 0.0 },
            })
            .collect();
        preds.sort_by(|a, b| b.probability.total_cmp(&a.probability));
        preds.truncate(top_k.max(1));
        Ok(preds)
    }

    /// Built-in color-dominant 3-class CNN (`red`, `green`, `blue`) for testing and smoke checks.
    pub fn rgb_detector_builtin() -> Self {
        let mut conv_w = vec![0.0f32; 3 * 27];
        // Channel 0 detects R center pixel, channel 1 detects G, channel 2 detects B.
        conv_w[4] = 4.0;
        conv_w[27 + 9 + 4] = 4.0;
        conv_w[2 * 27 + 18 + 4] = 4.0;
        Self {
            input_w: 8,
            input_h: 8,
            conv_out: 3,
            conv_w,
            conv_b: vec![0.0; 3],
            fc_w: vec![
                1.0, 0.0, 0.0, // red
                0.0, 1.0, 0.0, // green
                0.0, 0.0, 1.0, // blue
            ],
            fc_b: vec![0.0; 3],
            labels: vec![
                String::from("red"),
                String::from("green"),
                String::from("blue"),
            ],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vision_model_classifies_dominant_color() {
        let model = VisionModel::rgb_detector_builtin();
        let mut green_img = Vec::with_capacity(16 * 16 * 3);
        for _ in 0..(16 * 16) {
            green_img.extend_from_slice(&[10, 240, 20]);
        }
        let preds = model.classify_rgb(&green_img, 16, 16, 2).unwrap();
        assert_eq!(preds[0].label, "green");
        assert!(preds[0].probability > 0.8);
    }
}
