//! One TrueType font: table directory, metrics, names and glyph access.

use alloc::borrow::Cow;
use alloc::string::String;
use core::ops::Range;

use crate::cmap::Cmap;
use crate::error::FontError;
use crate::glyf::Glyf;
use crate::gpos::Gpos;
use crate::hint::Zones;
use crate::kern::Kern;
use crate::outline::Outline;
use crate::read::Data;

/// Measurements of a font in font units. Multiply by `size / units_per_em`
/// to get pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Metrics {
    /// Size of the em square, from 16 to 16384.
    pub units_per_em: u16,
    /// Distance from the baseline to the top of a line.
    pub ascender: i32,
    /// Distance from the baseline down to the bottom of a line, positive.
    pub descender: i32,
    /// Extra space between lines.
    pub line_gap: i32,
    /// Height of lower case letters such as x.
    pub x_height: i32,
    /// Height of capital letters.
    pub cap_height: i32,
    /// Top of the underline relative to the baseline, negative is below.
    pub underline_position: i32,
    /// Thickness of the underline.
    pub underline_thickness: i32,
    /// Top of the strike through line above the baseline.
    pub strikeout_position: i32,
    /// Thickness of the strike through line.
    pub strikeout_thickness: i32,
    /// Weight class, 400 is regular and 700 is bold.
    pub weight: u16,
    /// Whether the font is italic.
    pub italic: bool,
    /// Whether the font says all its glyphs are equally wide.
    pub monospaced: bool,
}

#[derive(Clone, Debug)]
struct Tables {
    cmap: Range<usize>,
    glyf: Range<usize>,
    loca: Range<usize>,
    hmtx: Range<usize>,
    kern: Range<usize>,
    gpos: Range<usize>,
}

/// A parsed TrueType font. It keeps the file bytes and reads glyphs on demand.
pub struct Font {
    data: Cow<'static, [u8]>,
    tables: Tables,
    cmap: Cmap,
    kern: Kern,
    gpos: Gpos,
    glyph_count: u16,
    long_loca: bool,
    metric_count: u16,
    metrics: Metrics,
    pub(crate) zones: Zones,
    family: String,
    subfamily: String,
}

impl Font {
    /// Read a TrueType font. Both borrowed `'static` data, such as from
    /// `include_bytes!`, and an owned `Vec<u8>` work.
    pub fn parse(data: impl Into<Cow<'static, [u8]>>) -> Result<Font, FontError> {
        let data = data.into();
        let file = Data(&data);
        match file.u32(0) {
            // Version 1.0 and the Apple tag "true".
            Some(0x0001_0000 | 0x7472_7565) => {}
            // "OTTO" has CFF outlines, "ttcf" is a collection.
            Some(0x4F54_544F | 0x7474_6366) => return Err(FontError::Unsupported),
            _ => return Err(FontError::NotAFont),
        }
        let count = file.u16(4).ok_or(FontError::NotAFont)?;

        // The first record of a tag that lies inside the file.
        let find = |tag: &[u8; 4]| -> Option<Range<usize>> {
            (0..usize::from(count)).find_map(|i| {
                let rec = 12 + i * 16;
                if file.slice(rec, 4)?.0 != tag {
                    return None;
                }
                let offset = file.off32(rec + 8)?;
                let len = file.off32(rec + 12)?;
                file.slice(offset, len)?;
                Some(offset..offset + len)
            })
        };
        let require = |tag: &[u8; 4]| find(tag).ok_or(FontError::MissingTable(*tag));
        let bytes = |range: Range<usize>| Data(&data[range]);

        let head = bytes(require(b"head")?);
        let hhea = bytes(require(b"hhea")?);
        let maxp = bytes(require(b"maxp")?);
        let tables = Tables {
            cmap: require(b"cmap")?,
            glyf: require(b"glyf")?,
            loca: require(b"loca")?,
            hmtx: require(b"hmtx")?,
            kern: find(b"kern").unwrap_or(0..0),
            gpos: find(b"GPOS").unwrap_or(0..0),
        };
        let os2 = bytes(find(b"OS/2").unwrap_or(0..0));
        let post = bytes(find(b"post").unwrap_or(0..0));
        let name = bytes(find(b"name").unwrap_or(0..0));

        const HEAD: FontError = FontError::Malformed("head table");
        let units_per_em = head.u16(18).ok_or(HEAD)?;
        if !(16..=16384).contains(&units_per_em) {
            return Err(HEAD);
        }
        let long_loca = match head.i16(50).ok_or(HEAD)? {
            0 => false,
            1 => true,
            _ => return Err(HEAD),
        };

        let glyph_count = maxp
            .u16(4)
            .filter(|&n| n > 0)
            .ok_or(FontError::Malformed("maxp table"))?;

        const HHEA: FontError = FontError::Malformed("hhea table");
        let metric_count = hhea.u16(34).ok_or(HHEA)?.min(glyph_count);
        if metric_count == 0 || tables.hmtx.len() < usize::from(metric_count) * 4 {
            return Err(HHEA);
        }

        let cmap = Cmap::parse(bytes(tables.cmap.clone()))?;
        let kern = Kern::parse(bytes(tables.kern.clone()));
        let gpos = Gpos::parse(bytes(tables.gpos.clone()));

        let em = i32::from(units_per_em);
        // Vertical values are kept within a few em so that layout arithmetic
        // cannot blow up.
        let bound = |v: Option<i16>| v.map(|v| i32::from(v).clamp(-4 * em, 4 * em));

        let selection = os2.u16(62).unwrap_or(0);
        let typographic = selection & 0x80 != 0 && os2.i16(68).is_some();
        let (mut ascender, mut descender, mut line_gap) = if typographic {
            (bound(os2.i16(68)), bound(os2.i16(70)), bound(os2.i16(72)))
        } else {
            (bound(hhea.i16(4)), bound(hhea.i16(6)), bound(hhea.i16(8)))
        };
        if ascender.unwrap_or(0) == 0 && descender.unwrap_or(0) == 0 {
            (ascender, descender, line_gap) = (Some(em * 4 / 5), Some(-em / 5), Some(0));
        }

        let glyf = Glyf {
            glyf: bytes(tables.glyf.clone()),
            loca: bytes(tables.loca.clone()),
            long_loca,
            glyph_count,
        };
        // Top and bottom of a reference letter, if the font has it.
        let extent = |c: char| -> Option<(i32, i32)> {
            let glyph = cmap.lookup(bytes(tables.cmap.clone()), c.into());
            if glyph == 0 || glyph >= glyph_count {
                return None;
            }
            let [_, y_min, _, y_max] = glyf.bounds(glyph)?;
            Some((bound(Some(y_min))?, bound(Some(y_max))?))
        };
        // OS/2 version 2 added x height and cap height.
        let os2_height = |at: usize| {
            (os2.u16(0).unwrap_or(0) >= 2)
                .then(|| bound(os2.i16(at)))
                .flatten()
                .filter(|&v| v > 0)
        };
        let x_height = os2_height(86)
            .or_else(|| extent('x').map(|e| e.1))
            .unwrap_or(em / 2);
        let cap_height = os2_height(88)
            .or_else(|| extent('H').map(|e| e.1))
            .unwrap_or(em * 7 / 10);

        let monospaced = post.u32(12).is_some_and(|v| v != 0);
        let metrics = Metrics {
            units_per_em,
            ascender: ascender.unwrap_or(0).max(0),
            descender: descender.unwrap_or(0).saturating_neg().max(0),
            line_gap: line_gap.unwrap_or(0).max(0),
            x_height,
            cap_height,
            underline_position: bound(post.i16(8)).unwrap_or(-em / 10),
            underline_thickness: bound(post.i16(10)).filter(|&v| v > 0).unwrap_or(em / 20),
            strikeout_position: bound(os2.i16(28))
                .filter(|&v| v > 0)
                .unwrap_or(x_height / 2),
            strikeout_thickness: bound(os2.i16(26)).filter(|&v| v > 0).unwrap_or(em / 20),
            weight: os2.u16(4).filter(|w| (1..=1000).contains(w)).unwrap_or(400),
            italic: selection & 1 != 0,
            monospaced,
        };

        let overshoot = |c: char, height: i32, below: bool| {
            extent(c).map_or(0, |(low, high)| {
                let over = if below { -low } else { high - height };
                over.clamp(0, em / 25)
            })
        };
        let zones = Zones {
            units_per_em: f32::from(units_per_em),
            descender: extent('p').map_or(-metrics.descender, |e| e.0).min(0) as f32,
            x_height: x_height as f32,
            cap_height: cap_height as f32,
            ascender: extent('d').map_or(cap_height, |e| e.1) as f32,
            base_overshoot: overshoot('o', 0, true) as f32,
            x_overshoot: overshoot('o', x_height, false) as f32,
            cap_overshoot: overshoot('O', cap_height, false) as f32,
        };

        let family = read_name(name, &[16, 1]);
        let subfamily = read_name(name, &[17, 2]);

        Ok(Font {
            tables,
            cmap,
            kern,
            gpos,
            glyph_count,
            long_loca,
            metric_count,
            metrics,
            zones,
            family,
            subfamily,
            data,
        })
    }

    fn table(&self, range: &Range<usize>) -> Data<'_> {
        // The range was checked against the data when the font was parsed.
        Data(&self.data[range.clone()])
    }

    fn glyf(&self) -> Glyf<'_> {
        Glyf {
            glyf: self.table(&self.tables.glyf),
            loca: self.table(&self.tables.loca),
            long_loca: self.long_loca,
            glyph_count: self.glyph_count,
        }
    }

    /// Measurements in font units.
    pub fn metrics(&self) -> &Metrics {
        &self.metrics
    }

    /// Number of glyphs. Valid glyph numbers are below this.
    pub fn glyph_count(&self) -> u16 {
        self.glyph_count
    }

    /// Family name, for example "IBM Plex Sans". Empty when the font has none.
    pub fn family_name(&self) -> &str {
        &self.family
    }

    /// Style name, for example "Regular" or "SemiBold".
    pub fn subfamily_name(&self) -> &str {
        &self.subfamily
    }

    /// Glyph for a character, or 0 when the font does not have it.
    pub fn glyph_index(&self, c: char) -> u16 {
        let glyph = self.cmap.lookup(self.table(&self.tables.cmap), c.into());
        if glyph < self.glyph_count { glyph } else { 0 }
    }

    /// Horizontal advance of a glyph in font units.
    pub fn advance(&self, glyph: u16) -> u16 {
        // A composite may take over the metrics of one component. Only one
        // level is followed, which cannot loop.
        let glyph = match self.glyf().metrics_component(glyph) {
            Some(component) if component < self.glyph_count => component,
            _ => glyph,
        };
        let index = usize::from(glyph.min(self.metric_count - 1));
        self.table(&self.tables.hmtx).u16(index * 4).unwrap_or(0)
    }

    /// Distance from the origin to the left edge of the glyph, in font units.
    pub fn left_side_bearing(&self, glyph: u16) -> i16 {
        let metrics = usize::from(self.metric_count);
        let glyph = usize::from(glyph);
        let at = if glyph < metrics {
            glyph * 4 + 2
        } else {
            metrics * 4 + (glyph - metrics) * 2
        };
        self.table(&self.tables.hmtx).i16(at).unwrap_or(0)
    }

    /// Bounding box from the glyph header: x min, y min, x max, y max.
    /// `None` for glyphs without an outline.
    pub fn glyph_bounds(&self, glyph: u16) -> Option<[i16; 4]> {
        self.glyf().bounds(glyph)
    }

    /// Put the outline of a glyph, in font units, into `out`.
    pub fn outline(&self, glyph: u16, out: &mut Outline) -> Result<(), FontError> {
        self.glyf().outline(glyph, out)
    }

    /// Kerning between two glyphs: how much to add to the advance of `left`
    /// when `right` follows it, in font units.
    pub fn kerning(&self, left: u16, right: u16) -> i32 {
        if self.gpos.has_kerning() {
            self.gpos.pair(self.table(&self.tables.gpos), left, right)
        } else {
            self.kern.pair(self.table(&self.tables.kern), left, right)
        }
    }

    /// Where the origin of a combining mark goes relative to the origin of its
    /// base glyph, in font units, from the anchors in the font.
    pub fn mark_offset(&self, base: u16, mark: u16) -> Option<(i32, i32)> {
        self.gpos
            .mark_offset(self.table(&self.tables.gpos), base, mark)
    }
}

impl core::fmt::Debug for Font {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        // The file bytes are left out, they are large and unreadable.
        f.debug_struct("Font")
            .field("family", &self.family)
            .field("subfamily", &self.subfamily)
            .field("glyph_count", &self.glyph_count)
            .finish_non_exhaustive()
    }
}

/// The first of the wanted name records that the table has.
fn read_name(table: Data, ids: &[u16]) -> String {
    const MAX_BYTES: usize = 512;
    let count = table.u16(2).unwrap_or(0).min(512);
    let storage = table.off16(4).unwrap_or(0);
    for &id in ids {
        let mut best: Option<(u8, Data, bool)> = None;
        for i in 0..usize::from(count) {
            let rec = 6 + i * 12;
            let field = |n: usize| table.u16(rec + n * 2);
            let (Some(platform), Some(encoding), Some(language), Some(name_id)) =
                (field(0), field(1), field(2), field(3))
            else {
                break;
            };
            if name_id != id {
                continue;
            }
            // Windows US English first, then any Unicode record, then Mac Roman.
            let (score, wide) = match (platform, encoding) {
                (3, 0 | 1 | 10) if language == 0x409 => (3, true),
                (0, _) | (3, 0 | 1 | 10) => (2, true),
                (1, 0) => (1, false),
                _ => continue,
            };
            let (Some(len), Some(offset)) = (field(4), field(5)) else {
                break;
            };
            let len = usize::from(len).min(MAX_BYTES);
            let Some(bytes) = table.slice(storage + usize::from(offset), len) else {
                continue;
            };
            if best.is_none_or(|(s, _, _)| score > s) {
                best = Some((score, bytes, wide));
            }
        }
        if let Some((_, bytes, wide)) = best {
            return if wide {
                let pairs = bytes.0.as_chunks::<2>().0;
                let units = pairs.iter().map(|&pair| u16::from_be_bytes(pair));
                char::decode_utf16(units)
                    .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
                    .filter(|c| !c.is_control())
                    .collect()
            } else {
                bytes
                    .0
                    .iter()
                    .filter(|b| b.is_ascii_graphic() || **b == b' ')
                    .map(|&b| b as char)
                    .collect()
            };
        }
    }
    String::new()
}
