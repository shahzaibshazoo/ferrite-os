//! TrueType fonts, glyph cache and text layout for Ferrite.
//!
//! * [`Font`] reads a TrueType file with full bounds checking.
//! * [`FontSet`] holds the families and decides which font draws a character.
//! * [`layout`] turns styled text into positioned glyphs.
//! * [`GlyphCache`] renders glyphs to 8 bit masks and remembers them.
//! * [`MaskTarget`] is where the masks go.
//!
//! ```
//! use fe_font::{Family, FontSet, GlyphCache, LayoutOptions, MaskTarget, TextStyle, layout_text};
//!
//! struct Count(usize);
//! impl MaskTarget for Count {
//!     fn mask(&mut self, _: i32, _: i32, _: u32, _: u32, _: usize, _: &[u8], _: u32) {
//!         self.0 += 1;
//!     }
//! }
//!
//! let mut fonts = FontSet::new();
//! let data: &[u8] = include_bytes!("../../../third_party/fonts/plex/IBMPlexSans-Regular.ttf");
//! fonts.add(Family::Sans, data).unwrap();
//! let mut cache = GlyphCache::default();
//!
//! let label = layout_text(&fonts, "Hello", TextStyle::new(13.0), &LayoutOptions::default());
//! assert!(label.width() > 20.0);
//! let mut target = Count(0);
//! label.draw(&fonts, &mut cache, 8.0, 8, &mut target);
//! assert_eq!(target.0, 5);
//! ```
//!
//! Scripts that need reordering or substitution (Arabic, Indic scripts, right
//! to left text) are not supported, and neither are ligatures or CFF fonts.
#![no_std]
#![warn(missing_docs)]

extern crate alloc;

mod boxdraw;
mod cache;
mod cmap;
mod draw;
mod error;
mod font;
mod fontset;
mod gamma;
mod glyf;
mod gpos;
mod hint;
mod kern;
mod layout;
mod outline;
mod raster;
mod read;
mod symbols;
mod unicode;

pub use cache::{DEFAULT_CACHE_BYTES, GlyphCache};
pub use draw::{CellStyle, MaskTarget};
pub use error::FontError;
pub use font::{Font, Metrics};
pub use fontset::{
    CellMetrics, Family, FontId, FontSet, GlyphSource, LineMetrics, MAX_SIZE, MIN_SIZE, Weight,
};
pub use gamma::{Curve, TextGamma, Tone};
pub use layout::{
    Align, Caret, Decoration, Ellipsis, Layout, LayoutOptions, Line, PlacedGlyph, Run, TextStyle,
    Wrap, layout, layout_text, measure,
};
pub use outline::{Outline, Point, Segment};
pub use raster::{GlyphImage, Rasterizer};
