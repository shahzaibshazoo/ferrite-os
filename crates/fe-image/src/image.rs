//! The pixel buffer all decoders produce and all encoders take.

use crate::error::{Error, Result};
use crate::limits::{Budget, try_vec};
use alloc::vec::Vec;

/// Combines straight (not premultiplied) colour and alpha into one
/// premultiplied `0xAARRGGBB` pixel.
#[inline]
pub fn premultiply(r: u8, g: u8, b: u8, a: u8) -> u32 {
    if a == 255 {
        return opaque(r, g, b);
    }
    let a32 = u32::from(a);
    // Rounded division by 255, exact for all products of two bytes.
    let mul = |c: u8| {
        let t = u32::from(c) * a32 + 128;
        (t + (t >> 8)) >> 8
    };
    a32 << 24 | mul(r) << 16 | mul(g) << 8 | mul(b)
}

/// An opaque pixel.
#[inline]
pub(crate) fn opaque(r: u8, g: u8, b: u8) -> u32 {
    0xFF00_0000 | u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b)
}

/// Splits a premultiplied `0xAARRGGBB` pixel into straight `[r, g, b, a]`.
///
/// A fully transparent pixel has no colour and comes back as `[0, 0, 0, 0]`.
/// Premultiplying the result gives the same pixel again.
#[inline]
pub fn unpremultiply(pixel: u32) -> [u8; 4] {
    let [a, r, g, b] = pixel.to_be_bytes();
    match a {
        0 => [0; 4],
        255 => [r, g, b, a],
        _ => {
            let a32 = u32::from(a);
            let div = |c: u8| ((u32::from(c) * 255 + a32 / 2) / a32).min(255) as u8;
            [div(r), div(g), div(b), a]
        }
    }
}

/// A picture: `width * height` pixels in rows from the top, without padding.
///
/// Each pixel is `0xAARRGGBB` with premultiplied alpha, the layout of the
/// display system. The fields are public so that the buffer can be drawn into
/// directly. Encoders reject an image whose buffer does not have the right
/// length.
#[derive(Clone, PartialEq, Eq)]
pub struct Image {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Exactly `width * height` pixels.
    pub pixels: Vec<u32>,
}

impl core::fmt::Debug for Image {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "Image({}x{})", self.width, self.height)
    }
}

fn pixel_count(width: u32, height: u32) -> Result<usize> {
    usize::try_from(u64::from(width) * u64::from(height)).map_err(|_| Error::TooLarge)
}

impl Image {
    /// A fully transparent image.
    pub fn new(width: u32, height: u32) -> Result<Image> {
        Image::filled(width, height, 0)
    }

    /// An image of one premultiplied colour.
    pub fn filled(width: u32, height: u32, pixel: u32) -> Result<Image> {
        Ok(Image {
            width,
            height,
            pixels: try_vec(pixel_count(width, height)?, pixel)?,
        })
    }

    /// Wraps premultiplied pixels. Fails when the length does not match.
    pub fn from_pixels(width: u32, height: u32, pixels: Vec<u32>) -> Result<Image> {
        let image = Image {
            width,
            height,
            pixels,
        };
        image.check()?;
        Ok(image)
    }

    /// Converts straight `r, g, b, a` bytes, four for each pixel.
    pub fn from_straight_rgba(width: u32, height: u32, data: &[u8]) -> Result<Image> {
        let n = pixel_count(width, height)?;
        if Some(data.len()) != n.checked_mul(4) {
            return Err(Error::InvalidArgument("buffer length does not match size"));
        }
        let mut image = Image::new(width, height)?;
        for (out, p) in image.pixels.iter_mut().zip(data.as_chunks::<4>().0) {
            *out = premultiply(p[0], p[1], p[2], p[3]);
        }
        Ok(image)
    }

    /// The pixels as straight `r, g, b, a` bytes, four for each pixel.
    pub fn to_straight_rgba(&self) -> Result<Vec<u8>> {
        let len = self.pixels.len().checked_mul(4).ok_or(Error::TooLarge)?;
        let mut out = try_vec(len, 0u8)?;
        for (chunk, &p) in out.as_chunks_mut::<4>().0.iter_mut().zip(&self.pixels) {
            chunk.copy_from_slice(&unpremultiply(p));
        }
        Ok(out)
    }

    /// The pixel at `x`, `y`, or `None` outside of the image.
    pub fn pixel(&self, x: u32, y: u32) -> Option<u32> {
        if x >= self.width || y >= self.height {
            return None;
        }
        self.pixels
            .get(y as usize * self.width as usize + x as usize)
            .copied()
    }

    /// The pixel at `x`, `y` as straight `[r, g, b, a]`.
    pub fn straight_pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        self.pixel(x, y).map(unpremultiply)
    }

    /// Row `y`, or `None` below the image.
    pub fn row(&self, y: u32) -> Option<&[u32]> {
        if y >= self.height {
            return None;
        }
        let w = self.width as usize;
        self.pixels.get(y as usize * w..)?.get(..w)
    }

    /// True when no pixel lets the background through.
    pub fn is_opaque(&self) -> bool {
        self.pixels.iter().all(|&p| p >= 0xFF00_0000)
    }

    /// Fails when the buffer does not match the size or the image is empty.
    pub(crate) fn check(&self) -> Result<()> {
        if self.width == 0 || self.height == 0 {
            return Err(Error::InvalidArgument("image is empty"));
        }
        if pixel_count(self.width, self.height)? != self.pixels.len() {
            return Err(Error::InvalidArgument("buffer length does not match size"));
        }
        Ok(())
    }

    pub(crate) fn alloc(width: u32, height: u32, budget: &mut Budget) -> Result<Image> {
        Ok(Image {
            width,
            height,
            pixels: budget.vec(pixel_count(width, height)?, 0u32)?,
        })
    }

    /// Applies an EXIF orientation (1 to 8). Other values change nothing.
    pub(crate) fn oriented(self, orientation: u8, budget: &mut Budget) -> Result<Image> {
        if !(2..=8).contains(&orientation) {
            return Ok(self);
        }
        let (w, h) = (self.width as usize, self.height as usize);
        let (nw, nh) = if orientation >= 5 {
            (self.height, self.width)
        } else {
            (self.width, self.height)
        };
        let mut out = Image::alloc(nw, nh, budget)?;
        // Index of the source pixel for the output origin, and how that index
        // moves with one step right and one step down in the output.
        let (w_i, h_i) = (w as isize, h as isize);
        let (start, step_x, step_y): (isize, isize, isize) = match orientation {
            2 => (w_i - 1, -1, w_i),
            3 => (w_i * h_i - 1, -1, -w_i),
            4 => ((h_i - 1) * w_i, 1, -w_i),
            5 => (0, w_i, 1),
            6 => ((h_i - 1) * w_i, -w_i, 1),
            7 => (w_i * h_i - 1, -w_i, -1),
            _ => (w_i - 1, w_i, -1),
        };
        // In square pieces: a quarter turn reads down a column of the source,
        // and row by row that would miss the cache at every pixel.
        const TILE: usize = 32;
        let (nw, nh) = (nw as usize, nh as usize);
        for top in (0..nh).step_by(TILE) {
            for left in (0..nw).step_by(TILE) {
                for y in top..nh.min(top + TILE) {
                    let mut at = start + y as isize * step_y + left as isize * step_x;
                    for p in &mut out.pixels[y * nw + left..y * nw + nw.min(left + TILE)] {
                        *p = self.pixels[at as usize];
                        at += step_x;
                    }
                }
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limits::Limits;

    /// Sizes around the piece size of the turning loop, every orientation,
    /// compared with the definition of each.
    #[test]
    fn every_orientation_moves_every_pixel_to_its_place() {
        for (w, h) in [(1, 1), (1, 70), (70, 1), (31, 33), (64, 32), (97, 65)] {
            let pixels = (0..w * h).collect();
            let image = Image::from_pixels(w, h, pixels).unwrap();
            for orientation in 1..=8u8 {
                let mut budget = Budget::new(&Limits::default());
                let got = image.clone().oriented(orientation, &mut budget).unwrap();
                let turned = orientation >= 5;
                assert_eq!(
                    (got.width, got.height),
                    if turned { (h, w) } else { (w, h) }
                );
                for y in 0..got.height {
                    for x in 0..got.width {
                        // Where this output pixel comes from in the file.
                        let (sx, sy) = match orientation {
                            1 => (x, y),
                            2 => (w - 1 - x, y),
                            3 => (w - 1 - x, h - 1 - y),
                            4 => (x, h - 1 - y),
                            5 => (y, x),
                            6 => (y, h - 1 - x),
                            7 => (w - 1 - y, h - 1 - x),
                            _ => (w - 1 - y, x),
                        };
                        assert_eq!(
                            got.pixel(x, y),
                            image.pixel(sx, sy),
                            "{w}x{h} orientation {orientation} at {x},{y}"
                        );
                    }
                }
            }
        }
    }
}
