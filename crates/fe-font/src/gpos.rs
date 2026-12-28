//! The parts of `GPOS` that plain left to right text needs: pair adjustment
//! (lookup type 2, both formats), mark to base attachment (type 4) and
//! extension lookups (type 9) wrapping either of them.

use alloc::vec::Vec;
use core::cmp::Ordering;

use crate::read::{Data, search};

const PAIR: u16 = 2;
const MARK_TO_BASE: u16 = 4;
const EXTENSION: u16 = 9;

/// Limits that keep a hostile table cheap to use.
const MAX_LOOKUPS: usize = 32;
const MAX_SUBTABLES: usize = 256;
const MAX_FEATURES: usize = 256;

/// Lookups chosen at load time. Each holds offsets of its subtables inside the
/// `GPOS` table.
#[derive(Debug, Default)]
pub(crate) struct Gpos {
    kern: Vec<Vec<usize>>,
    mark: Vec<Vec<usize>>,
}

impl Gpos {
    pub(crate) fn parse(table: Data) -> Gpos {
        let mut gpos = Gpos::default();
        if table.u16(0) != Some(1) {
            return gpos;
        }
        let (Some(scripts), Some(features), Some(lookups)) =
            (table.off16(4), table.off16(6), table.off16(8))
        else {
            return gpos;
        };
        let wanted = script_features(table, scripts);
        let mut budget = MAX_SUBTABLES;
        gpos.kern = collect(
            table,
            features,
            lookups,
            wanted.as_deref(),
            b"kern",
            PAIR,
            &mut budget,
        );
        gpos.mark = collect(
            table,
            features,
            lookups,
            wanted.as_deref(),
            b"mark",
            MARK_TO_BASE,
            &mut budget,
        );
        gpos
    }

    /// Whether the table offers any pair adjustment. When it does the old
    /// `kern` table is ignored.
    pub(crate) fn has_kerning(&self) -> bool {
        !self.kern.is_empty()
    }

    /// Change of the advance of `left` when followed by `right`, in font units.
    pub(crate) fn pair(&self, table: Data, left: u16, right: u16) -> i32 {
        let mut total = 0i32;
        for lookup in &self.kern {
            // Within one lookup the first subtable that applies wins.
            let value = lookup
                .iter()
                .find_map(|&at| pair_value(table, at, left, right));
            total = total.saturating_add(i32::from(value.unwrap_or(0)));
        }
        total
    }

    /// Where to move the origin of `mark`, relative to the origin of `base`,
    /// so that their anchors meet.
    pub(crate) fn mark_offset(&self, table: Data, base: u16, mark: u16) -> Option<(i32, i32)> {
        self.mark
            .iter()
            .flatten()
            .find_map(|&at| mark_to_base(table, at, base, mark))
    }
}

/// Feature indices of the default language of the Latin or default script.
/// `None` means the script list could not be used and every feature counts.
fn script_features(table: Data, scripts: usize) -> Option<Vec<u16>> {
    let list = table.from(scripts)?;
    let count = list.off16(0)?;
    let find = |tag: &[u8]| {
        (0..count).find_map(|i| {
            let rec = 2 + i * 6;
            (list.slice(rec, 4)?.0 == tag).then(|| list.off16(rec + 4))?
        })
    };
    let script = find(b"latn")
        .or_else(|| find(b"DFLT"))
        .or_else(|| list.off16(6))?;
    let script = list.from(script)?;
    let mut lang = script.off16(0)?;
    if lang == 0 {
        // No default language system: take the first listed one.
        lang = script.off16(8)?;
    }
    let lang = script.from(lang)?;
    let required = lang.u16(2)?;
    let mut indices = Vec::new();
    if required != 0xFFFF {
        indices.push(required);
    }
    for i in 0..lang.off16(4)?.min(MAX_FEATURES) {
        indices.push(lang.u16(6 + i * 2)?);
    }
    Some(indices)
}

/// Subtables of every lookup of type `kind` that a feature with `tag` uses, in
/// lookup list order.
fn collect(
    table: Data,
    features: usize,
    lookups: usize,
    wanted: Option<&[u16]>,
    tag: &[u8; 4],
    kind: u16,
    budget: &mut usize,
) -> Vec<Vec<usize>> {
    let mut indices: Vec<u16> = Vec::new();
    let Some(list) = table.from(features) else {
        return Vec::new();
    };
    let count = list.off16(0).unwrap_or(0).min(MAX_FEATURES);
    for i in 0..count {
        if wanted.is_some_and(|w| !w.iter().any(|&f| usize::from(f) == i)) {
            continue;
        }
        let rec = 2 + i * 6;
        if list.slice(rec, 4).is_none_or(|t| t.0 != tag) {
            continue;
        }
        let Some(feature) = list.off16(rec + 4).and_then(|o| list.from(o)) else {
            continue;
        };
        for j in 0..feature.off16(2).unwrap_or(0).min(MAX_LOOKUPS) {
            if let Some(index) = feature.u16(4 + j * 2)
                && !indices.contains(&index)
                && indices.len() < MAX_LOOKUPS
            {
                indices.push(index);
            }
        }
    }
    indices.sort_unstable();
    indices
        .into_iter()
        .filter_map(|i| lookup_subtables(table, lookups, i, kind, budget))
        .collect()
}

/// Absolute offsets of the subtables of one lookup, with extensions resolved.
fn lookup_subtables(
    table: Data,
    lookups: usize,
    index: u16,
    kind: u16,
    budget: &mut usize,
) -> Option<Vec<usize>> {
    let list = table.from(lookups)?;
    if usize::from(index) >= list.off16(0)? {
        return None;
    }
    let lookup_at = lookups.checked_add(list.off16(2 + usize::from(index) * 2)?)?;
    let lookup = table.from(lookup_at)?;
    let lookup_type = lookup.u16(0)?;
    let count = lookup.off16(4)?;
    let mut subtables = Vec::new();
    for i in 0..count {
        if *budget == 0 {
            break;
        }
        let mut at = lookup_at.checked_add(lookup.off16(6 + i * 2)?)?;
        let mut actual = lookup_type;
        if lookup_type == EXTENSION {
            let ext = table.from(at)?;
            if ext.u16(0)? != 1 {
                continue;
            }
            actual = ext.u16(2)?;
            at = at.checked_add(ext.off32(4)?)?;
        }
        if actual == kind {
            *budget -= 1;
            subtables.push(at);
        }
    }
    (!subtables.is_empty()).then_some(subtables)
}

/// Position of a glyph in a coverage table.
fn coverage(table: Data, glyph: u16) -> Option<usize> {
    match table.u16(0)? {
        1 => {
            let count = table.off16(2)?;
            search(count, |i| table.u16(4 + i * 2).map(|g| g.cmp(&glyph)))
        }
        2 => {
            let count = table.off16(2)?;
            let i = search(count, |i| range_cmp(table, 4 + i * 6, glyph))?;
            let rec = 4 + i * 6;
            Some(table.off16(rec + 4)? + usize::from(glyph - table.u16(rec)?))
        }
        _ => None,
    }
}

/// Compare a `start, end` range record with a glyph.
fn range_cmp(table: Data, rec: usize, glyph: u16) -> Option<Ordering> {
    Some(if table.u16(rec + 2)? < glyph {
        Ordering::Less
    } else if table.u16(rec)? > glyph {
        Ordering::Greater
    } else {
        Ordering::Equal
    })
}

/// Class of a glyph in a class definition table. Unlisted glyphs are class 0.
fn class_of(table: Data, glyph: u16) -> u16 {
    let found = (|| match table.u16(0)? {
        1 => {
            let index = usize::from(glyph.checked_sub(table.u16(2)?)?);
            if index >= table.off16(4)? {
                return None;
            }
            table.u16(6 + index * 2)
        }
        2 => {
            let count = table.off16(2)?;
            let i = search(count, |i| range_cmp(table, 4 + i * 6, glyph))?;
            table.u16(4 + i * 6 + 4)
        }
        _ => None,
    })();
    found.unwrap_or(0)
}

/// Size in bytes of a value record with this format.
fn value_size(format: u16) -> usize {
    2 * (format & 0xFF).count_ones() as usize
}

/// The horizontal advance adjustment stored in a value record.
fn x_advance(table: Data, at: usize, format: u16) -> i16 {
    const X_ADVANCE: u16 = 4;
    if format & X_ADVANCE == 0 {
        return 0;
    }
    table
        .i16(at + value_size(format & (X_ADVANCE - 1)))
        .unwrap_or(0)
}

/// `Some` when the subtable applies to the pair, even if the value is zero.
fn pair_value(table: Data, at: usize, left: u16, right: u16) -> Option<i16> {
    let sub = table.from(at)?;
    let format = sub.u16(0)?;
    let index = coverage(sub.from(sub.off16(2)?)?, left)?;
    let (format1, format2) = (sub.u16(4)?, sub.u16(6)?);
    let record = value_size(format1) + value_size(format2);
    match format {
        1 => {
            if index >= sub.off16(8)? {
                return None;
            }
            let set = sub.from(sub.off16(10 + index * 2)?)?;
            let stride = 2 + record;
            let i = search(set.off16(0)?, |i| {
                set.u16(2 + i * stride).map(|g| g.cmp(&right))
            })?;
            Some(x_advance(set, 2 + i * stride + 2, format1))
        }
        2 => {
            let class1 = class_of(sub.from(sub.off16(8)?)?, left);
            let class2 = class_of(sub.from(sub.off16(10)?)?, right);
            let (count1, count2) = (sub.u16(12)?, sub.u16(14)?);
            if class1 >= count1 || class2 >= count2 {
                return None;
            }
            let cell = usize::from(class1) * usize::from(count2) + usize::from(class2);
            let at = cell.checked_mul(record)?.checked_add(16)?;
            Some(x_advance(sub, at, format1))
        }
        _ => None,
    }
}

fn anchor(table: Data, at: usize) -> Option<(i32, i32)> {
    Some((i32::from(table.i16(at + 2)?), i32::from(table.i16(at + 4)?)))
}

fn mark_to_base(table: Data, at: usize, base: u16, mark: u16) -> Option<(i32, i32)> {
    let sub = table.from(at)?;
    if sub.u16(0)? != 1 {
        return None;
    }
    let mark_index = coverage(sub.from(sub.off16(2)?)?, mark)?;
    let base_index = coverage(sub.from(sub.off16(4)?)?, base)?;
    let classes = sub.off16(6)?;
    let marks = sub.from(sub.off16(8)?)?;
    let bases = sub.from(sub.off16(10)?)?;

    if mark_index >= marks.off16(0)? || base_index >= bases.off16(0)? {
        return None;
    }
    let rec = 2 + mark_index * 4;
    let class = marks.off16(rec)?;
    if class >= classes {
        return None;
    }
    let mark_anchor = anchor(marks, marks.off16(rec + 2)?)?;
    let slot = base_index.checked_mul(classes)?.checked_add(class)?;
    let offset = bases.off16(slot.checked_mul(2)?.checked_add(2)?)?;
    if offset == 0 {
        return None;
    }
    let base_anchor = anchor(bases, offset)?;
    Some((base_anchor.0 - mark_anchor.0, base_anchor.1 - mark_anchor.1))
}
