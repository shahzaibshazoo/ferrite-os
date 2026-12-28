//! The error type.

use core::fmt;

/// Why an image could not be read or written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The data does not start like any supported format.
    UnknownFormat,
    /// The file breaks the rules of its format. The text says which one.
    Damaged(&'static str),
    /// The file is valid but uses a feature this crate does not handle.
    Unsupported(&'static str),
    /// The image is bigger than the [`Limits`](crate::Limits) allow.
    TooLarge,
    /// The memory for the image could not be allocated.
    OutOfMemory,
    /// The file ends before anything of the picture could be decoded.
    Truncated,
    /// An argument from the caller does not make sense.
    InvalidArgument(&'static str),
}

/// Shorthand for results of this crate.
pub type Result<T> = core::result::Result<T, Error>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::UnknownFormat => f.write_str("Unknown image format"),
            Error::Damaged(why) => write!(f, "Damaged image: {why}"),
            Error::Unsupported(what) => write!(f, "Unsupported image: {what}"),
            Error::TooLarge => f.write_str("Image is too large"),
            Error::OutOfMemory => f.write_str("Not enough memory for the image"),
            Error::Truncated => f.write_str("Image file is incomplete"),
            Error::InvalidArgument(what) => write!(f, "Invalid argument: {what}"),
        }
    }
}

impl core::error::Error for Error {}
