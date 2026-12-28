//! The old style `kern` table, format 0 subtables only.

use alloc::vec::Vec;

use crate::read::{Data, search};

/// More subtables than this are ignored.
const MAX_SUBTABLES: usize = 32;

#[derive(Clone, Copy, Debug)]
struct Subtable {
    /// Offset of the pair array inside the `kern` table.
    pairs: usize,
    count: usize,
    replaces: bool,
}

/// Horizontal pair kerning from a `kern` table.
#[derive(Debug, Default)]
pub(crate) struct Kern {
    subtables: Vec<Subtable>,
}

impl Kern {
    /// Collect the usable subtables. Anything odd is skipped, because kerning
    /// is an improvement and not a reason to reject a font.
    pub(crate) fn parse(table: Data) -> Kern {
        let mut kern = Kern::default();
        // Only version 0 is defined by OpenType.
        if table.u16(0) != Some(0) {
            return kern;
        }
        let count = usize::from(table.u16(2).unwrap_or(0)).min(MAX_SUBTABLES);
        let mut at = 4;
        for _ in 0..count {
            let (Some(length), Some(coverage)) = (table.off16(at + 2), table.u16(at + 4)) else {
                break;
            };
            let horizontal = coverage & 1 != 0;
            let minimum_or_cross = coverage & 0b110 != 0;
            if coverage >> 8 == 0 && horizontal && !minimum_or_cross {
                let pairs = at + 14;
                let stated = table.off16(at + 6).unwrap_or(0);
                // The stated count is trusted only as far as the bytes go.
                let room = table.len().saturating_sub(pairs) / 6;
                kern.subtables.push(Subtable {
                    pairs,
                    count: stated.min(room),
                    replaces: coverage & 8 != 0,
                });
            }
            if length < 6 {
                break;
            }
            at += length;
        }
        kern
    }

    /// Adjustment between two glyphs in font units.
    pub(crate) fn pair(&self, table: Data, left: u16, right: u16) -> i32 {
        let key = u32::from(left) << 16 | u32::from(right);
        let mut total = 0i32;
        for sub in &self.subtables {
            let found = search(sub.count, |i| {
                table.u32(sub.pairs + i * 6).map(|k| k.cmp(&key))
            });
            let Some(i) = found else { continue };
            let Some(value) = table.i16(sub.pairs + i * 6 + 4) else {
                continue;
            };
            if sub.replaces {
                total = i32::from(value);
            } else {
                total = total.saturating_add(i32::from(value));
            }
        }
        total
    }
}
