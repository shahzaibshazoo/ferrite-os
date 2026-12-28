//! The 32 byte records of a directory.

use alloc::vec::Vec;

use crate::bytes::{put16, put32, u16le, u32le};
use crate::name::checksum;
use crate::time::Stamp;

pub(crate) const SLOT: usize = 32;
pub(crate) type Slot = [u8; SLOT];

/// Most entries a directory may have.
pub(crate) const MAX_SLOTS: u32 = 65_536;

/// First byte of a deleted entry.
pub(crate) const DELETED: u8 = 0xE5;

pub(crate) const ATTR_READ_ONLY: u8 = 0x01;
pub(crate) const ATTR_VOLUME: u8 = 0x08;
pub(crate) const ATTR_DIR: u8 = 0x10;
pub(crate) const ATTR_ARCHIVE: u8 = 0x20;
/// Read only, hidden, system and volume together mark a long name entry.
pub(crate) const ATTR_LONG: u8 = 0x0F;

/// Set in the number of the long name entry that comes first on disk.
const LAST: u8 = 0x40;
/// Where the 13 characters of a long name entry are.
const UNIT_AT: [usize; 13] = [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];

/// The contents of a short entry without its name.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Meta {
    pub attr: u8,
    pub cluster: u32,
    pub size: u32,
    pub created: Stamp,
    pub accessed: u16,
    pub written: Stamp,
}

impl Meta {
    /// `wide` is set on FAT32, where the cluster number has a high half.
    pub fn read(s: &Slot, wide: bool) -> Meta {
        let high = if wide {
            u32::from(u16le(s, 20)) << 16
        } else {
            0
        };
        Meta {
            attr: s[11],
            cluster: high | u32::from(u16le(s, 26)),
            size: u32le(s, 28),
            created: Stamp {
                tenth: s[13],
                time: u16le(s, 14),
                date: u16le(s, 16),
            },
            accessed: u16le(s, 18),
            written: Stamp {
                tenth: 0,
                time: u16le(s, 22),
                date: u16le(s, 24),
            },
        }
    }

    /// Stores everything but the name and its case flags.
    pub fn write(&self, s: &mut Slot, wide: bool) {
        s[11] = self.attr;
        s[13] = self.created.tenth;
        put16(s, 14, self.created.time);
        put16(s, 16, self.created.date);
        put16(s, 18, self.accessed);
        if wide {
            put16(s, 20, (self.cluster >> 16) as u16);
        }
        put16(s, 22, self.written.time);
        put16(s, 24, self.written.date);
        put16(s, 26, self.cluster as u16);
        // Directories have no size on disk.
        put32(
            s,
            28,
            if self.attr & ATTR_DIR != 0 {
                0
            } else {
                self.size
            },
        );
    }
}

/// A short entry.
pub(crate) fn short_slot(name: &[u8; 11], case: u8, meta: &Meta, wide: bool) -> Slot {
    let mut s = [0; SLOT];
    s[..11].copy_from_slice(name);
    s[12] = case;
    meta.write(&mut s, wide);
    s
}

pub(crate) fn short_name(s: &Slot) -> [u8; 11] {
    let mut name = [0; 11];
    name.copy_from_slice(&s[..11]);
    name
}

/// Number of long name entries for a name of `units` UTF-16 units.
pub(crate) fn long_count(units: usize) -> u32 {
    units.div_ceil(UNIT_AT.len()) as u32
}

/// The long name entries in the order they are stored in.
pub(crate) fn long_slots(units: &[u16], short: &[u8; 11]) -> Vec<Slot> {
    let sum = checksum(short);
    let count = long_count(units.len()) as usize;
    (0..count)
        .rev()
        .map(|i| {
            let mut s = [0; SLOT];
            s[0] = (i + 1) as u8 | if i + 1 == count { LAST } else { 0 };
            s[11] = ATTR_LONG;
            s[13] = sum;
            for (j, &at) in UNIT_AT.iter().enumerate() {
                // One terminator, then filler.
                let index = i * UNIT_AT.len() + j;
                let unit = match units.get(index) {
                    Some(&u) => u,
                    None if index == units.len() => 0,
                    None => 0xFFFF,
                };
                put16(&mut s, at, unit);
            }
            s
        })
        .collect()
}

/// Collects long name entries while a directory is read in order.
#[derive(Default)]
pub(crate) struct LongName {
    units: Vec<u16>,
    /// Number expected next, 0 when the name is complete.
    expect: u8,
    sum: u8,
    start: u32,
    active: bool,
}

impl LongName {
    pub fn reset(&mut self) {
        self.active = false;
    }

    pub fn add(&mut self, index: u32, s: &Slot) {
        let number = s[0] & !LAST;
        if s[0] & LAST != 0 && (1..=20).contains(&number) {
            self.units.clear();
            self.units.resize(usize::from(number) * UNIT_AT.len(), 0);
            self.expect = number;
            self.sum = s[13];
            self.start = index;
            self.active = true;
        }
        if !self.active || number == 0 || number != self.expect || s[13] != self.sum {
            self.active = false;
            return;
        }
        let base = usize::from(number - 1) * UNIT_AT.len();
        for (j, &at) in UNIT_AT.iter().enumerate() {
            self.units[base + j] = u16le(s, at);
        }
        self.expect -= 1;
    }

    /// The name and the index of its first entry, when it is complete and
    /// belongs to the short entry `short`.
    pub fn take(&mut self, short: &[u8; 11]) -> Option<(u32, &[u16])> {
        let ok =
            core::mem::take(&mut self.active) && self.expect == 0 && self.sum == checksum(short);
        if !ok {
            return None;
        }
        let len = self
            .units
            .iter()
            .position(|&u| u == 0)
            .unwrap_or(self.units.len());
        Some((self.start, &self.units[..len]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_names_survive_their_entries() {
        for len in [1usize, 12, 13, 14, 26, 254, 255] {
            let units: Vec<u16> = (0..len).map(|i| 0x41 + (i % 50) as u16).collect();
            let slots = long_slots(&units, b"NAME~1  TXT");
            assert_eq!(slots.len(), len.div_ceil(13));
            let mut long = LongName::default();
            for (i, s) in slots.iter().enumerate() {
                long.add(7 + i as u32, s);
            }
            assert_eq!(long.take(b"NAME~1  TXT"), Some((7, &units[..])));
        }
    }

    #[test]
    fn wrong_checksum_or_gap_drops_the_long_name() {
        let units: Vec<u16> = "a name that needs three entries, at least"
            .encode_utf16()
            .collect();
        let slots = long_slots(&units, b"ANAME~1    ");
        let mut long = LongName::default();
        slots.iter().for_each(|s| long.add(0, s));
        assert_eq!(long.take(b"OTHER      "), None);
        long.add(0, &slots[0]);
        long.add(2, &slots[2]);
        assert_eq!(long.take(b"ANAME~1    "), None);
    }
}
