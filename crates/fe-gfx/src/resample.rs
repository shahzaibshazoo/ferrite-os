//! Resizing with a box filter when shrinking and linear interpolation when
//! growing, chosen for each axis on its own.
//!
//! Weights are fixed point numbers that add up to exactly [`ONE`], so an image
//! of one colour stays that colour and premultiplied pixels stay valid. With 8
//! bits of weight two channels fit one register in 16 bits each, which halves
//! the work. Beyond a reduction of 256 to 1 some source pixels get no weight.

use crate::image::Image;
use alloc::vec::Vec;
use core::ops::Range;

const ONE: u32 = 1 << 8;

/// Red and blue, or alpha and green after a shift by 8.
const HALF_PIXEL: u32 = 0x00FF_00FF;
/// Added to both channels before the final shift.
const ROUNDING: u32 = 0x0080_0080;

/// The source pixels and weights that make up one output pixel.
#[derive(Clone, Copy)]
struct Taps {
    first: u32,
    count: u32,
    weight: u32,
}

struct Axis {
    taps: Vec<Taps>,
    weights: Vec<u16>,
}

impl Axis {
    /// Tables for the output positions in `range`. Positions before 0 or after
    /// `to - 1` repeat the edge.
    fn new(from: i32, to: i32, range: Range<i32>) -> Axis {
        let len = range.end.saturating_sub(range.start).max(0) as usize;
        let mut axis = Axis {
            taps: Vec::with_capacity(len),
            weights: Vec::with_capacity(len * 2),
        };
        let step = f64::from(from) / f64::from(to.max(1));
        let mut previous: Option<(i32, Taps)> = None;
        for i in range {
            let i = i.clamp(0, to - 1);
            // Positions beyond the edge share one set of weights, or a large
            // source and a small target would need a huge table.
            if let Some((last, taps)) = previous
                && last == i
            {
                axis.taps.push(taps);
                continue;
            }
            let position = i;
            let i = f64::from(i);
            let weight = axis.weights.len() as u32;
            let first;
            if from > to {
                // Box filter: the output pixel covers [start, end) of the source.
                let start = i * step;
                let end = (start + step).min(f64::from(from));
                first = start as i32;
                let mut done = 0;
                let mut j = first;
                while j < from && f64::from(j) < end {
                    let covered = (f64::from(j + 1).min(end) - start) / (end - start);
                    // Rounding the running total keeps the sum exact.
                    let total = (covered * f64::from(ONE) + 0.5) as u32;
                    axis.weights.push((total.min(ONE) - done) as u16);
                    done = total.min(ONE);
                    j += 1;
                }
                if let Some(last) = axis.weights.last_mut() {
                    *last += (ONE - done) as u16;
                }
            } else {
                // Linear interpolation between the two nearest pixel centres.
                let u = ((i + 0.5) * step - 0.5).clamp(0.0, f64::from(from - 1));
                first = u as i32;
                let next = ((u - f64::from(first)) * f64::from(ONE) + 0.5) as u32;
                if first + 1 < from && next > 0 {
                    axis.weights.push((ONE - next) as u16);
                    axis.weights.push(next as u16);
                } else {
                    axis.weights.push(ONE as u16);
                }
            }
            let taps = Taps {
                first: first as u32,
                count: axis.weights.len() as u32 - weight,
                weight,
            };
            axis.taps.push(taps);
            previous = Some((position, taps));
        }
        axis
    }

    /// The source positions any tap reads.
    fn extent(&self) -> Range<usize> {
        let start = self.taps.iter().map(|t| t.first).min().unwrap_or(0);
        let end = self
            .taps
            .iter()
            .map(|t| t.first + t.count)
            .max()
            .unwrap_or(0);
        start as usize..end as usize
    }

    fn weights(&self, t: Taps) -> &[u16] {
        &self.weights[t.weight as usize..(t.weight + t.count) as usize]
    }
}

/// Adds the two channel pairs of a pixel, weighted.
#[inline(always)]
fn add(sum: (u32, u32), p: u32, w: u32) -> (u32, u32) {
    (
        sum.0 + (p & HALF_PIXEL) * w,
        sum.1 + ((p >> 8) & HALF_PIXEL) * w,
    )
}

/// Turns sums of weight [`ONE`] back into a pixel.
#[inline(always)]
fn pack(sum: (u32, u32)) -> u32 {
    (((sum.0 + ROUNDING) >> 8) & HALF_PIXEL) | ((sum.1 + ROUNDING) & !HALF_PIXEL)
}

/// Produces lines of an image resized to another size.
pub(crate) struct Resampler {
    x: Axis,
    y: Axis,
    columns: Range<usize>,
    /// The vertically filtered source line.
    line: Vec<u32>,
    sums: Vec<(u32, u32)>,
    /// What `line` holds, as the taps and first weight of its output line.
    cached: Option<(u32, u32, u16)>,
    first_row: i32,
    target_height: i32,
    source_height: i32,
}

impl Resampler {
    /// Resizes `source` to `width` x `height`, of which only the columns in
    /// `columns` are wanted. `source` must not be empty, `width` and `height`
    /// must be positive.
    pub fn new(source: &Image<'_>, width: i32, height: i32, columns: Range<i32>) -> Resampler {
        let x = Axis::new(source.width(), width, columns);
        let extent = x.extent();
        Resampler {
            line: alloc::vec![0; extent.len()],
            sums: Vec::new(),
            columns: extent,
            x,
            y: Axis {
                taps: Vec::new(),
                weights: Vec::new(),
            },
            cached: None,
            first_row: 0,
            target_height: height,
            source_height: source.height(),
        }
    }

    /// Fills `line` with the source lines of one output line.
    fn filter_lines(&mut self, source: &Image<'_>, taps: Taps) {
        let weights = self.y.weights(taps);
        let pixels = |row: u32| &source.row(row as i32)[self.columns.clone()];
        match *weights {
            [_] => self.line.copy_from_slice(pixels(taps.first)),
            [a, b] => {
                let (a, b) = (u32::from(a), u32::from(b));
                let rows = pixels(taps.first).iter().zip(pixels(taps.first + 1));
                for (o, (&p, &q)) in self.line.iter_mut().zip(rows) {
                    *o = pack(add(add((0, 0), p, a), q, b));
                }
            }
            _ => {
                self.sums.clear();
                self.sums.resize(self.line.len(), (0, 0));
                for (row, &w) in (taps.first..).zip(weights) {
                    for (sum, &p) in self.sums.iter_mut().zip(pixels(row)) {
                        *sum = add(*sum, p, u32::from(w));
                    }
                }
                for (o, &sum) in self.line.iter_mut().zip(&self.sums) {
                    *o = pack(sum);
                }
            }
        }
    }

    /// Writes output line `y` into `out`, which starts at the first wanted
    /// column. `source` is the image given to [`Resampler::new`].
    pub fn row(&mut self, source: &Image<'_>, y: i32, out: &mut [u32]) {
        let y = y.clamp(0, self.target_height - 1);
        let index = i64::from(y) - i64::from(self.first_row);
        if index < 0 || index >= self.y.taps.len() as i64 {
            // Tables are built a block at a time, a target can be very tall.
            self.first_row = y;
            let end = y.saturating_add(256).min(self.target_height);
            self.y = Axis::new(self.source_height, self.target_height, y..end);
            self.cached = None;
        }
        let taps = self.y.taps[(y - self.first_row) as usize];
        // Neighbouring lines of an enlarged image often need the same input.
        let key = (taps.first, taps.count, self.y.weights(taps)[0]);
        if self.cached != Some(key) {
            self.cached = Some(key);
            self.filter_lines(source, taps);
        }
        let base = self.columns.start;
        // The last long filter and its result, repeated beyond the edges.
        let mut long = (u32::MAX, 0);
        for (o, &t) in out.iter_mut().zip(&self.x.taps) {
            let start = t.first as usize - base;
            let w = t.weight as usize;
            *o = match t.count {
                1 => self.line[start],
                2 => {
                    let (a, b) = (self.x.weights[w], self.x.weights[w + 1]);
                    let sum = add((0, 0), self.line[start], u32::from(a));
                    pack(add(sum, self.line[start + 1], u32::from(b)))
                }
                _ if long.0 == t.weight => long.1,
                n => {
                    let n = n as usize;
                    let line = &self.line[start..start + n];
                    let sum = line
                        .iter()
                        .zip(&self.x.weights[w..w + n])
                        .fold((0, 0), |sum, (&p, &w)| add(sum, p, u32::from(w)));
                    long = (t.weight, pack(sum));
                    long.1
                }
            };
        }
    }
}
