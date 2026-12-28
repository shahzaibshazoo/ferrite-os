//! PNG.

mod decode;
mod encode;

pub(crate) use decode::{decode, probe};
pub use encode::{PngCompression, encode_png};

pub(crate) const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

/// The predictor of filter 4: whichever of left, up and upper left is closest
/// to `left + up - upper left`.
#[inline]
pub(crate) fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let (a_, b_, c_) = (i16::from(a), i16::from(b), i16::from(c));
    let pa = (b_ - c_).abs();
    let pb = (a_ - c_).abs();
    let pc = (a_ + b_ - 2 * c_).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}
