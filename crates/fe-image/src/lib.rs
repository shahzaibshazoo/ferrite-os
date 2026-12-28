//! Image file formats for Ferrite: PNG, JPEG, GIF, BMP, QOI and PNM.
//!
//! Every decoder gives an [`Image`] of premultiplied `0xAARRGGBB` pixels. The
//! format is recognised from the content, never from the file name.
//!
//! ```
//! use fe_image::{Format, Image, Limits};
//!
//! let picture = Image::filled(4, 3, 0xFF0B_7358)?;
//! let file = fe_image::encode(&picture, Format::Png)?;
//!
//! assert_eq!(fe_image::detect(&file), Some(Format::Png));
//! let decoded = fe_image::decode(&file, &Limits::default())?;
//! assert!(!decoded.truncated);
//! assert_eq!(decoded.image, picture);
//! # Ok::<(), fe_image::Error>(())
//! ```
//!
//! # Incomplete and damaged files
//!
//! A file that is cut off, for example by an interrupted download, decodes to
//! whatever it holds with [`Decoded::truncated`] set. Pixels that are not in
//! the file stay transparent. A file that contradicts the rules of its format
//! gives [`Error::Damaged`]. No input makes a function of this crate panic.
#![no_std]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

extern crate alloc;

mod bmp;
mod error;
mod gif;
mod image;
mod jpeg;
mod limits;
mod png;
mod pnm;
mod qoi;
mod util;

pub use bmp::encode_bmp;
pub use error::{Error, Result};
pub use gif::{Animation, Frame, GifDecoder, decode_animation};
pub use image::{Image, premultiply, unpremultiply};
pub use jpeg::{JpegOptions, Subsampling, encode_jpeg};
pub use limits::Limits;
pub use png::{PngCompression, encode_png};
pub use qoi::encode_qoi;

use alloc::vec::Vec;

/// A file format this crate reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// Portable Network Graphics.
    Png,
    /// JPEG, baseline or progressive.
    Jpeg,
    /// Graphics Interchange Format, possibly animated.
    Gif,
    /// Windows bitmap.
    Bmp,
    /// The "quite OK image" format.
    Qoi,
    /// Portable pixmap or graymap.
    Pnm,
}

impl Format {
    /// Name for people, for example in a file dialog.
    pub fn name(self) -> &'static str {
        match self {
            Format::Png => "PNG",
            Format::Jpeg => "JPEG",
            Format::Gif => "GIF",
            Format::Bmp => "BMP",
            Format::Qoi => "QOI",
            Format::Pnm => "PNM",
        }
    }

    /// Usual file name extension, without the dot.
    pub fn extension(self) -> &'static str {
        match self {
            Format::Png => "png",
            Format::Jpeg => "jpg",
            Format::Gif => "gif",
            Format::Bmp => "bmp",
            Format::Qoi => "qoi",
            Format::Pnm => "ppm",
        }
    }

    /// Media type.
    pub fn mime(self) -> &'static str {
        match self {
            Format::Png => "image/png",
            Format::Jpeg => "image/jpeg",
            Format::Gif => "image/gif",
            Format::Bmp => "image/bmp",
            Format::Qoi => "image/qoi",
            Format::Pnm => "image/x-portable-anymap",
        }
    }

    /// The format a file name suggests. For choosing how to save, and for
    /// listing files. Reading goes by content, see [`detect`].
    pub fn from_file_name(name: &str) -> Option<Format> {
        let (_, ext) = name.rsplit_once('.')?;
        let table = [
            ("png", Format::Png),
            ("jpg", Format::Jpeg),
            ("jpeg", Format::Jpeg),
            ("gif", Format::Gif),
            ("bmp", Format::Bmp),
            ("qoi", Format::Qoi),
            ("ppm", Format::Pnm),
            ("pgm", Format::Pnm),
            ("pnm", Format::Pnm),
        ];
        table
            .iter()
            .find(|(e, _)| ext.eq_ignore_ascii_case(e))
            .map(|&(_, f)| f)
    }

    /// True when [`encode`] can write this format.
    pub fn can_encode(self) -> bool {
        matches!(self, Format::Png | Format::Jpeg | Format::Bmp | Format::Qoi)
    }
}

/// What a file says about itself, see [`probe`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Info {
    /// The recognised format.
    pub format: Format,
    /// Width of the decoded picture, after any EXIF rotation.
    pub width: u32,
    /// Height of the decoded picture, after any EXIF rotation.
    pub height: u32,
}

/// A decoded still picture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decoded {
    /// The pixels.
    pub image: Image,
    /// The format the data was in.
    pub format: Format,
    /// The file is incomplete. `image` holds what could be decoded, the rest
    /// is transparent.
    pub truncated: bool,
}

/// Recognises the format from the first bytes.
pub fn detect(data: &[u8]) -> Option<Format> {
    if data.starts_with(&png::SIGNATURE) {
        Some(Format::Png)
    } else if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(Format::Jpeg)
    } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        Some(Format::Gif)
    } else if bmp::looks_like(data) {
        Some(Format::Bmp)
    } else if data.starts_with(b"qoif") {
        Some(Format::Qoi)
    } else if pnm::looks_like(data) {
        Some(Format::Pnm)
    } else {
        None
    }
}

/// Reads format and size from the header, without decoding any pixels.
///
/// The size is what the file claims. Compare it with your limits before
/// relying on it.
pub fn probe(data: &[u8]) -> Result<Info> {
    let format = detect(data).ok_or(Error::UnknownFormat)?;
    let (width, height) = match format {
        Format::Png => png::probe(data)?,
        Format::Jpeg => jpeg::probe(data)?,
        Format::Gif => gif::probe(data)?,
        Format::Bmp => bmp::probe(data)?,
        Format::Qoi => qoi::probe(data)?,
        Format::Pnm => pnm::probe(data)?,
    };
    if width == 0 || height == 0 {
        return Err(Error::Damaged("width or height is zero"));
    }
    Ok(Info {
        format,
        width,
        height,
    })
}

/// Decodes a still picture. Of an animation this is the first frame, use
/// [`decode_animation`] or [`GifDecoder`] for all of them.
pub fn decode(data: &[u8], limits: &Limits) -> Result<Decoded> {
    let format = detect(data).ok_or(Error::UnknownFormat)?;
    let (image, truncated) = match format {
        Format::Png => png::decode(data, limits)?,
        Format::Jpeg => jpeg::decode(data, limits)?,
        Format::Gif => gif::decode(data, limits)?,
        Format::Bmp => bmp::decode(data, limits)?,
        Format::Qoi => qoi::decode(data, limits)?,
        Format::Pnm => pnm::decode(data, limits)?,
    };
    Ok(Decoded {
        image,
        format,
        truncated,
    })
}

/// Encodes with the default settings of a format. Use [`encode_png`] or
/// [`encode_jpeg`] to choose compression or quality.
pub fn encode(image: &Image, format: Format) -> Result<Vec<u8>> {
    match format {
        Format::Png => encode_png(image, PngCompression::Default),
        Format::Jpeg => encode_jpeg(image, &JpegOptions::default()),
        Format::Bmp => encode_bmp(image),
        Format::Qoi => encode_qoi(image),
        Format::Gif => Err(Error::Unsupported("writing GIF files")),
        Format::Pnm => Err(Error::Unsupported("writing PNM files")),
    }
}
