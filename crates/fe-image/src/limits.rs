//! Bounds on what a file may ask for, checked before anything is allocated.

use crate::error::{Error, Result};
use alloc::vec::Vec;

/// What a decoder is allowed to allocate.
///
/// Files are untrusted, and a header of a few bytes can ask for gigabytes.
/// Every size taken from a file is checked against these numbers first.
///
/// The defaults allow photographs up to 64 megapixels with sides up to 16384
/// pixels, the largest surface the drawing library takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Largest accepted width in pixels.
    pub max_width: u32,
    /// Largest accepted height in pixels.
    pub max_height: u32,
    /// Largest accepted number of pixels of one picture or animation frame.
    pub max_pixels: u64,
    /// Most bytes one decode may allocate, the result included.
    pub max_memory: usize,
    /// Most frames of an animation that
    /// [`decode_animation`](crate::decode_animation) collects.
    pub max_frames: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_width: 16384,
            max_height: 16384,
            max_pixels: 64 << 20,
            max_memory: 512 << 20,
            max_frames: 4096,
        }
    }
}

impl Limits {
    /// Checks a picture size and returns its number of pixels.
    pub(crate) fn check_size(&self, width: u32, height: u32) -> Result<usize> {
        if width == 0 || height == 0 {
            return Err(Error::Damaged("width or height is zero"));
        }
        let pixels = u64::from(width) * u64::from(height);
        if width > self.max_width || height > self.max_height || pixels > self.max_pixels {
            return Err(Error::TooLarge);
        }
        usize::try_from(pixels).map_err(|_| Error::TooLarge)
    }
}

/// What is left of [`Limits::max_memory`] during one decode.
pub(crate) struct Budget {
    left: usize,
}

impl Budget {
    pub fn new(limits: &Limits) -> Budget {
        Budget {
            left: limits.max_memory,
        }
    }

    /// Gives back what a buffer of `len` items of `T` took, before it is
    /// replaced by a bigger one.
    pub fn release<T>(&mut self, len: usize) {
        self.left = self.left.saturating_add(len.saturating_mul(size_of::<T>()));
    }

    /// A vector of `len` copies of `value`, or an error when it does not fit.
    pub fn vec<T: Clone>(&mut self, len: usize, value: T) -> Result<Vec<T>> {
        let bytes = len.checked_mul(size_of::<T>()).ok_or(Error::TooLarge)?;
        self.left = self.left.checked_sub(bytes).ok_or(Error::TooLarge)?;
        try_vec(len, value)
    }
}

/// A vector of `len` copies of `value` that reports a failed allocation.
pub(crate) fn try_vec<T: Clone>(len: usize, value: T) -> Result<Vec<T>> {
    let mut v = Vec::new();
    v.try_reserve_exact(len).map_err(|_| Error::OutOfMemory)?;
    v.resize(len, value);
    Ok(v)
}

/// Appends bytes to an output file, reporting a failed allocation.
pub(crate) fn try_extend(out: &mut Vec<u8>, bytes: &[u8]) -> Result<()> {
    out.try_reserve(bytes.len())
        .map_err(|_| Error::OutOfMemory)?;
    out.extend_from_slice(bytes);
    Ok(())
}
