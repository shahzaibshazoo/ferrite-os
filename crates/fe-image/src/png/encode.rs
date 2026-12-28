//! PNG encoder: 8 bit RGB, or RGBA when the image has transparency.

use super::SIGNATURE;
use crate::error::{Error, Result};
use crate::image::{Image, unpremultiply};
use crate::limits::{try_extend, try_vec};
use crate::util::crc32;
use alloc::boxed::Box;
use alloc::vec::Vec;
use miniz_oxide::deflate::core::CompressorOxide;
use miniz_oxide::deflate::stream::deflate;
use miniz_oxide::{DataFormat, MZError, MZFlush, MZStatus};

/// How hard [`encode_png`] works to make the file small. All settings are
/// lossless.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PngCompression {
    /// For screenshots: one fixed filter and the fastest compression.
    Fast,
    /// Chooses the filter for every row and compresses well.
    #[default]
    Default,
    /// The same filters with the slowest, smallest compression.
    Best,
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) -> Result<()> {
    let len = u32::try_from(data.len()).map_err(|_| Error::TooLarge)?;
    try_extend(out, &len.to_be_bytes())?;
    try_extend(out, kind)?;
    try_extend(out, data)?;
    try_extend(out, &crc32(&[kind, data]).to_be_bytes())
}

/// Writes the filtered form of `row` to `out`. `prev` is the row above. The
/// first `bpp` bytes have no neighbour to the left.
fn apply(kind: u8, row: &[u8], prev: &[u8], bpp: usize, out: &mut [u8]) {
    let n = row.len();
    let (prev, out) = (&prev[..n], &mut out[..n]);
    let (head, tail) = out.split_at_mut(bpp);
    // Each byte of the tail with its left, upper and upper left neighbours.
    let near = tail
        .iter_mut()
        .zip(&row[bpp..])
        .zip(&row[..n - bpp])
        .zip(&prev[bpp..])
        .zip(&prev[..n - bpp]);
    match kind {
        0 => {
            head.copy_from_slice(&row[..bpp]);
            tail.copy_from_slice(&row[bpp..]);
        }
        1 => {
            head.copy_from_slice(&row[..bpp]);
            for ((((o, &x), &a), _), _) in near {
                *o = x.wrapping_sub(a);
            }
        }
        2 => {
            for ((o, &x), &b) in head.iter_mut().chain(tail).zip(row).zip(prev) {
                *o = x.wrapping_sub(b);
            }
        }
        3 => {
            for ((o, &x), &b) in head.iter_mut().zip(row).zip(prev) {
                *o = x.wrapping_sub(b / 2);
            }
            for ((((o, &x), &a), &b), _) in near {
                *o = x.wrapping_sub(((u16::from(a) + u16::from(b)) / 2) as u8);
            }
        }
        _ => {
            for ((o, &x), &b) in head.iter_mut().zip(row).zip(prev) {
                *o = x.wrapping_sub(b);
            }
            for ((((o, &x), &a), &b), &c) in near {
                *o = x.wrapping_sub(super::paeth(a, b, c));
            }
        }
    }
}

/// How badly a filtered row will compress: the sum of the distances from zero.
fn cost(filtered: &[u8]) -> u64 {
    filtered
        .iter()
        .map(|&v| u64::from((v as i8).unsigned_abs()))
        .sum()
}

struct Zlib {
    compressor: Box<CompressorOxide>,
    buffer: Vec<u8>,
    out: Vec<u8>,
}

impl Zlib {
    fn push(&mut self, mut input: &[u8], flush: MZFlush) -> Result<()> {
        loop {
            let r = deflate(&mut self.compressor, input, &mut self.buffer, flush);
            input = &input[r.bytes_consumed..];
            try_extend(&mut self.out, &self.buffer[..r.bytes_written])?;
            match r.status {
                Ok(MZStatus::StreamEnd) => return Ok(()),
                Ok(_) => {}
                // Nothing left to do. This comes up when the output of the
                // call before just filled the buffer.
                Err(MZError::Buf) if flush != MZFlush::Finish && input.is_empty() => return Ok(()),
                Err(_) => return Err(Error::InvalidArgument("compressor failed")),
            }
            let drained = r.bytes_written < self.buffer.len();
            if flush != MZFlush::Finish && input.is_empty() && drained {
                return Ok(());
            }
        }
    }
}

/// Encodes an image as PNG.
///
/// The file stores straight alpha, so colours of nearly transparent pixels are
/// rounded the way premultiplied alpha already rounded them.
pub fn encode_png(image: &Image, compression: PngCompression) -> Result<Vec<u8>> {
    image.check()?;
    if image.width > 0x7FFF_FFFF || image.height > 0x7FFF_FFFF {
        return Err(Error::TooLarge);
    }
    let alpha = !image.is_opaque();
    let bpp = if alpha { 4 } else { 3 };
    let row_len = (image.width as usize)
        .checked_mul(bpp)
        .ok_or(Error::TooLarge)?;

    let level = match compression {
        PngCompression::Fast => 1,
        // Level 6 takes more than twice as long for a few percent.
        PngCompression::Default => 5,
        PngCompression::Best => 9,
    };
    let mut compressor = Box::<CompressorOxide>::default();
    compressor.set_format_and_level(DataFormat::Zlib, level);
    let mut zlib = Zlib {
        compressor,
        buffer: try_vec(32 * 1024, 0)?,
        out: Vec::new(),
    };

    let mut row = try_vec(row_len, 0u8)?;
    let mut prev = try_vec(row_len, 0u8)?;
    // Filter type byte followed by the filtered row.
    let mut best = try_vec(row_len + 1, 0u8)?;
    let mut trial = try_vec(row_len + 1, 0u8)?;

    for line in image.pixels.chunks_exact(image.width as usize) {
        // The two loops have fixed pixel sizes, which is much faster than one
        // with a variable size.
        if alpha {
            for (out, &p) in row.as_chunks_mut::<4>().0.iter_mut().zip(line) {
                out.copy_from_slice(&unpremultiply(p));
            }
        } else {
            for (out, &p) in row.as_chunks_mut::<3>().0.iter_mut().zip(line) {
                let [_, r, g, b] = p.to_be_bytes();
                out.copy_from_slice(&[r, g, b]);
            }
        }
        if compression == PngCompression::Fast {
            best[0] = 2;
            apply(2, &row, &prev, bpp, &mut best[1..]);
        } else {
            let mut best_cost = u64::MAX;
            for kind in 0..5 {
                trial[0] = kind;
                apply(kind, &row, &prev, bpp, &mut trial[1..]);
                let c = cost(&trial[1..]);
                if c < best_cost {
                    best_cost = c;
                    core::mem::swap(&mut best, &mut trial);
                }
            }
        }
        zlib.push(&best, MZFlush::None)?;
        core::mem::swap(&mut row, &mut prev);
    }
    zlib.push(&[], MZFlush::Finish)?;

    let mut out = Vec::new();
    try_extend(&mut out, &SIGNATURE)?;
    let mut header = [0u8; 13];
    header[..4].copy_from_slice(&image.width.to_be_bytes());
    header[4..8].copy_from_slice(&image.height.to_be_bytes());
    header[8] = 8;
    header[9] = if alpha { 6 } else { 2 };
    chunk(&mut out, b"IHDR", &header)?;
    for part in zlib.out.chunks(1 << 20) {
        chunk(&mut out, b"IDAT", part)?;
    }
    chunk(&mut out, b"IEND", &[])?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The compressor reports an error when it is asked to go on although there
    /// is nothing left, which happens when its output just fills the buffer. A
    /// tiny buffer makes that happen all the time.
    #[test]
    fn output_that_exactly_fills_the_buffer_is_not_an_error() {
        // Noise, so that the compressor has many blocks to give out.
        let mut seed = 0x2545_F491u32;
        let data: Vec<u8> = (0..200_000)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                (seed >> 24) as u8
            })
            .collect();
        for size in [1, 2, 3, 7, 64] {
            let mut compressor = Box::<CompressorOxide>::default();
            compressor.set_format_and_level(DataFormat::Zlib, 5);
            let mut zlib = Zlib {
                compressor,
                buffer: alloc::vec![0; size],
                out: Vec::new(),
            };
            // One byte at a time, so that a block ends with the input used up.
            for part in data.chunks(1) {
                zlib.push(part, MZFlush::None).unwrap();
            }
            zlib.push(&[], MZFlush::Finish).unwrap();
            let back = miniz_oxide::inflate::decompress_to_vec_zlib(&zlib.out).unwrap();
            assert_eq!(back, data, "buffer of {size}");
        }
    }
}
