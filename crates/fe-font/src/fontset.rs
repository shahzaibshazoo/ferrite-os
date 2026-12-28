//! The fonts of the system: families, weights and fallback.

use alloc::borrow::Cow;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};

use crate::error::FontError;
use crate::font::Font;
use crate::hint::VerticalMap;
use crate::symbols;

/// Text sizes are kept inside this range, in pixels.
pub const MIN_SIZE: f32 = 1.0;
/// The largest text size that is drawn.
pub const MAX_SIZE: f32 = 512.0;

const MAX_FONTS: usize = 64;

/// The two typefaces of the interface.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Family {
    /// Proportional, for the interface.
    #[default]
    Sans,
    /// Fixed width, for code and terminals.
    Mono,
}

/// Stroke weight on the usual 100 to 900 scale.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Weight(pub u16);

impl Weight {
    /// Body text.
    pub const REGULAR: Weight = Weight(400);
    /// Slight emphasis.
    pub const MEDIUM: Weight = Weight(500);
    /// Titles and strong emphasis.
    pub const SEMIBOLD: Weight = Weight(600);
    /// Terminal bold. Plex answers it with its SemiBold.
    pub const BOLD: Weight = Weight(700);
}

impl Default for Weight {
    fn default() -> Weight {
        Weight::REGULAR
    }
}

/// A font inside a [`FontSet`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct FontId(u16);

/// Where the picture of a character comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum GlyphSource {
    /// A glyph of one of the loaded fonts.
    Glyph {
        /// Which font.
        font: FontId,
        /// Glyph number inside that font.
        glyph: u16,
    },
    /// Drawn from geometry, because no font has it.
    Symbol(char),
    /// Nothing can draw it. It shows as a box.
    Missing,
}

/// Vertical measurements of one style, in whole pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineMetrics {
    /// Rows above the baseline.
    pub ascent: i32,
    /// Rows below the baseline.
    pub descent: i32,
    /// Default distance from one baseline to the next.
    pub line_height: i32,
    /// Height of capitals. Useful to centre a label in a control.
    pub cap_height: i32,
    /// Height of lower case letters.
    pub x_height: i32,
    /// Rows from the baseline down to the top of the underline.
    pub underline_offset: i32,
    /// Underline thickness.
    pub underline_thickness: i32,
    /// Rows from the baseline up to the top of the strike through line.
    pub strikeout_offset: i32,
    /// Strike through thickness.
    pub strikeout_thickness: i32,
}

/// The fixed grid of a terminal, in whole pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct CellMetrics {
    /// Width of a column.
    pub width: u32,
    /// Height of a row.
    pub height: u32,
    /// Rows from the top of a cell to the baseline.
    pub baseline: u32,
    /// Row of the top of the underline, from the top of the cell.
    pub underline_row: u32,
    /// Row of the top of the strike through line.
    pub strikeout_row: u32,
    /// Thickness of both lines.
    pub line_thickness: u32,
}

#[derive(Debug)]
struct Entry {
    family: Option<Family>,
    font: Font,
}

/// All loaded fonts. Fonts are only ever added, so ids stay valid.
///
/// A character is looked up in the wanted family and weight, then in the other
/// weights of that family, then in the other family, then in the fallback
/// fonts, then among the symbols drawn from geometry.
#[derive(Debug)]
pub struct FontSet {
    fonts: Vec<Entry>,
    /// Tells glyph caches apart font sets.
    id: u32,
}

impl Default for FontSet {
    fn default() -> FontSet {
        FontSet::new()
    }
}

/// A number no font set has had before.
fn next_id() -> u32 {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Bring a size into the drawable range. Nonsense becomes the body size.
pub(crate) fn clamp_size(size: f32) -> f32 {
    if size.is_finite() {
        size.clamp(MIN_SIZE, MAX_SIZE)
    } else {
        13.0
    }
}

impl FontSet {
    /// A set without fonts. Every character shows as a box or a symbol until
    /// fonts are added.
    pub fn new() -> FontSet {
        FontSet {
            fonts: Vec::new(),
            id: next_id(),
        }
    }

    pub(crate) fn id(&self) -> u32 {
        self.id
    }

    /// Load a font as a member of a family. Its weight comes from the font.
    pub fn add(
        &mut self,
        family: Family,
        data: impl Into<Cow<'static, [u8]>>,
    ) -> Result<FontId, FontError> {
        self.push(Some(family), Font::parse(data)?)
    }

    /// Load a font that is only used for characters the families lack.
    pub fn add_fallback(
        &mut self,
        data: impl Into<Cow<'static, [u8]>>,
    ) -> Result<FontId, FontError> {
        self.push(None, Font::parse(data)?)
    }

    fn push(&mut self, family: Option<Family>, font: Font) -> Result<FontId, FontError> {
        if self.fonts.len() >= MAX_FONTS {
            return Err(FontError::TooManyFonts);
        }
        self.fonts.push(Entry { family, font });
        // Caches made for the old contents must not be trusted any more.
        self.id = next_id();
        Ok(FontId(self.fonts.len() as u16 - 1))
    }

    pub(crate) fn is_family(&self, id: FontId, family: Family) -> bool {
        self.fonts
            .get(usize::from(id.0))
            .is_some_and(|e| e.family == Some(family))
    }

    /// The font behind an id of this set.
    pub fn font(&self, id: FontId) -> Option<&Font> {
        self.fonts.get(usize::from(id.0)).map(|e| &e.font)
    }

    /// The loaded font of a family whose weight is closest to the wanted one.
    /// Falls back to any font when the family is empty.
    pub fn select(&self, family: Family, weight: Weight) -> Option<FontId> {
        (0..self.fonts.len())
            .min_by_key(|&i| self.rank(i, family, weight))
            .map(|i| FontId(i as u16))
    }

    /// Place of a font in the search order for a style, smallest first.
    fn rank(&self, index: usize, family: Family, weight: Weight) -> (u8, u16, bool) {
        let entry = &self.fonts[index];
        let group = match entry.family {
            Some(f) if f == family => 0,
            Some(_) => 1,
            None => 2,
        };
        let have = entry.font.metrics().weight;
        // On a tie the heavier font serves medium and above.
        let tie = (have < weight.0) == (weight.0 >= 500);
        (group, have.abs_diff(weight.0), tie)
    }

    /// Where the picture of `c` comes from in the wanted style.
    pub fn resolve(&self, c: char, family: Family, weight: Weight) -> GlyphSource {
        let mut best: Option<((u8, u16, bool), GlyphSource)> = None;
        for (i, entry) in self.fonts.iter().enumerate() {
            let rank = self.rank(i, family, weight);
            if best.is_some_and(|(b, _)| b <= rank) {
                continue;
            }
            let glyph = entry.font.glyph_index(c);
            if glyph != 0 {
                let font = FontId(i as u16);
                best = Some((rank, GlyphSource::Glyph { font, glyph }));
            }
        }
        match best {
            Some((_, source)) => source,
            None if symbols::is_symbol(c) => GlyphSource::Symbol(c),
            None => GlyphSource::Missing,
        }
    }

    /// Unhinted horizontal advance in pixels.
    pub fn advance(&self, source: GlyphSource, size: f32) -> f32 {
        let size = clamp_size(size);
        if let GlyphSource::Glyph { font, glyph } = source
            && let Some(f) = self.font(font)
        {
            return f32::from(f.advance(glyph)) * size / f32::from(f.metrics().units_per_em);
        }
        // Symbols and the missing box are as wide as a column of Plex Mono.
        libm::roundf(size * 0.6).max(1.0)
    }

    /// Kerning between two glyphs in pixels. Zero unless both come from the
    /// same font.
    pub fn kerning(&self, left: GlyphSource, right: GlyphSource, size: f32) -> f32 {
        if let (
            GlyphSource::Glyph { font, glyph: a },
            GlyphSource::Glyph {
                font: other,
                glyph: b,
            },
        ) = (left, right)
            && font == other
            && let Some(f) = self.font(font)
        {
            let units = f.kerning(a, b) as f32;
            return units * clamp_size(size) / f32::from(f.metrics().units_per_em);
        }
        0.0
    }

    /// Vertical measurements of a style at a size in pixels.
    pub fn line_metrics(&self, family: Family, weight: Weight, size: f32) -> LineMetrics {
        let size = clamp_size(size);
        let round = |v: f32| libm::roundf(v) as i32;
        let thick = |v: f32| round(v).max(1);
        let font = self.select(family, weight).and_then(|id| self.font(id));
        let Some(font) = font else {
            // Plex proportions, so that an empty set still lays out sensibly.
            let ascent = round(size * 1.025);
            let descent = round(size * 0.275);
            return LineMetrics {
                ascent,
                descent,
                line_height: ascent + descent,
                cap_height: round(size * 0.7),
                x_height: round(size * 0.52),
                underline_offset: thick(size * 0.1),
                underline_thickness: thick(size * 0.06),
                strikeout_offset: round(size * 0.3),
                strikeout_thickness: thick(size * 0.06),
            };
        };
        let m = font.metrics();
        let scale = size / f32::from(m.units_per_em);
        let px = |units: i32| units as f32 * scale;
        let map = VerticalMap::zones(&font.zones, size);
        let ascent = round(px(m.ascender));
        // Rounding the sum keeps the line height at its true size.
        let descent = (round(px(m.ascender + m.descender)) - ascent).max(0);
        LineMetrics {
            ascent,
            descent,
            line_height: round(px(m.ascender + m.descender + m.line_gap)).max(ascent + descent),
            cap_height: round(map.map(m.cap_height as f32)),
            x_height: round(map.map(m.x_height as f32)),
            underline_offset: thick(px(-m.underline_position)),
            underline_thickness: thick(px(m.underline_thickness)),
            strikeout_offset: round(px(m.strikeout_position)),
            strikeout_thickness: thick(px(m.strikeout_thickness)),
        }
    }

    /// The terminal grid for the monospaced family at a size in pixels.
    pub fn cell_metrics(&self, size: f32) -> CellMetrics {
        let size = clamp_size(size);
        let line = self.line_metrics(Family::Mono, Weight::REGULAR, size);
        let column = self.resolve('0', Family::Mono, Weight::REGULAR);
        let width = libm::roundf(self.advance(column, size)).max(1.0) as u32;
        let height = line.line_height.max(1) as u32;
        let spare = line.line_height - line.ascent - line.descent;
        let baseline = (line.ascent + spare / 2).clamp(0, height as i32) as u32;
        let thickness = line.underline_thickness.max(1) as u32;
        let inside = |row: i32| row.clamp(0, height.saturating_sub(thickness) as i32) as u32;
        CellMetrics {
            width,
            height,
            baseline,
            underline_row: inside(baseline as i32 + line.underline_offset),
            strikeout_row: inside(baseline as i32 - line.strikeout_offset),
            line_thickness: thickness,
        }
    }
}
