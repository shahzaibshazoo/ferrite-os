//! Errors reported while loading fonts.

use core::fmt;

/// Why a font or one of its glyphs could not be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontError {
    /// The data does not start like a TrueType font.
    NotAFont,
    /// A valid kind of font that this reader does not handle, such as CFF
    /// outlines or a font collection.
    Unsupported,
    /// A required table is absent. The payload is its four letter tag.
    MissingTable([u8; 4]),
    /// A table points outside itself or holds values that cannot be right.
    Malformed(&'static str),
    /// A glyph needs more points, contours or components than the limits allow.
    TooComplex,
    /// The font set already holds as many fonts as it can address.
    TooManyFonts,
}

impl fmt::Display for FontError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FontError::NotAFont => f.write_str("not a TrueType font"),
            FontError::Unsupported => f.write_str("this kind of font is not supported"),
            FontError::MissingTable(tag) => {
                f.write_str("the font has no ")?;
                for &b in tag {
                    let c = if b.is_ascii_graphic() { b as char } else { ' ' };
                    fmt::Write::write_char(f, c)?;
                }
                f.write_str(" table")
            }
            FontError::Malformed(what) => write!(f, "the font is damaged: {what}"),
            FontError::TooComplex => f.write_str("a glyph is too complex to draw"),
            FontError::TooManyFonts => f.write_str("too many fonts are loaded"),
        }
    }
}

impl core::error::Error for FontError {}
