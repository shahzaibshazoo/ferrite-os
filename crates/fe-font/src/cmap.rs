//! Character to glyph mapping, `cmap` formats 4 and 12.

use core::cmp::Ordering;

use crate::error::FontError;
use crate::read::{Data, search};

/// The subtable chosen from a font, as an offset into the `cmap` table.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Cmap {
    /// Segment mapping for the basic multilingual plane.
    Format4 { offset: usize, symbol: bool },
    /// Segmented coverage for all of Unicode.
    Format12 { offset: usize },
}

impl Cmap {
    /// Pick the best Unicode subtable.
    pub(crate) fn parse(table: Data) -> Result<Cmap, FontError> {
        const BAD: FontError = FontError::Malformed("cmap table");
        let count = table.u16(2).ok_or(BAD)?;
        let mut best: Option<(u8, Cmap)> = None;
        for i in 0..usize::from(count) {
            let rec = 4 + i * 8;
            let Some((platform, encoding, offset)) =
                (|| Some((table.u16(rec)?, table.u16(rec + 2)?, table.off32(rec + 4)?)))()
            else {
                break;
            };
            let Some(format) = table.u16(offset) else {
                continue;
            };
            let unicode = platform == 0 || (platform == 3 && (encoding == 1 || encoding == 10));
            let symbol = platform == 3 && encoding == 0;
            let candidate = match format {
                12 if unicode => (3, Cmap::Format12 { offset }),
                4 if unicode => (
                    2,
                    Cmap::Format4 {
                        offset,
                        symbol: false,
                    },
                ),
                4 if symbol => (
                    1,
                    Cmap::Format4 {
                        offset,
                        symbol: true,
                    },
                ),
                _ => continue,
            };
            if best.is_none_or(|(score, _)| candidate.0 > score) {
                best = Some(candidate);
            }
        }
        best.map(|(_, cmap)| cmap).ok_or(FontError::Unsupported)
    }

    /// Glyph for a code point, 0 when the font has none.
    pub(crate) fn lookup(self, table: Data, code: u32) -> u16 {
        match self {
            Cmap::Format4 { offset, symbol } => {
                let found = format4(table, offset, code).unwrap_or(0);
                // Symbol fonts place their glyphs in a private use block.
                if found == 0 && symbol && code < 0x100 {
                    format4(table, offset, code + 0xF000).unwrap_or(0)
                } else {
                    found
                }
            }
            Cmap::Format12 { offset } => format12(table, offset, code).unwrap_or(0),
        }
    }
}

fn format4(table: Data, offset: usize, code: u32) -> Option<u16> {
    let code = u16::try_from(code).ok()?;
    // The length field of large format 4 tables often overflows, so the end of
    // the cmap table is the real limit.
    let t = table.from(offset)?;
    let seg_x2 = t.off16(6)?;
    let segments = seg_x2 / 2;
    let ends = 14;
    let starts = ends + seg_x2 + 2;
    let deltas = starts + seg_x2;
    let ranges = deltas + seg_x2;

    // First segment whose end is not below the code.
    let (mut low, mut high) = (0, segments);
    while low < high {
        let mid = low + (high - low) / 2;
        if t.u16(ends + mid * 2)? < code {
            low = mid + 1;
        } else {
            high = mid;
        }
    }
    if low >= segments {
        return None;
    }
    let start = t.u16(starts + low * 2)?;
    if code < start {
        return None;
    }
    let delta = t.u16(deltas + low * 2)?;
    let range_at = ranges + low * 2;
    let range = t.off16(range_at)?;
    if range == 0 {
        return Some(code.wrapping_add(delta));
    }
    let glyph = t.u16(range_at + range + usize::from(code - start) * 2)?;
    Some(if glyph == 0 {
        0
    } else {
        glyph.wrapping_add(delta)
    })
}

fn format12(table: Data, offset: usize, code: u32) -> Option<u16> {
    let t = table.from(offset)?;
    let groups = t.off32(12)?.min(t.len().saturating_sub(16) / 12);
    let found = search(groups, |i| {
        let rec = 16 + i * 12;
        Some(if t.u32(rec + 4)? < code {
            Ordering::Less
        } else if t.u32(rec)? > code {
            Ordering::Greater
        } else {
            Ordering::Equal
        })
    })?;
    let rec = 16 + found * 12;
    let glyph = t.u32(rec + 8)?.checked_add(code - t.u32(rec)?)?;
    u16::try_from(glyph).ok()
}
