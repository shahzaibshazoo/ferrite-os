//! The names in one directory, parsed once and then kept up to date.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

use crate::entry::*;
use crate::name::{fold, presentable, short_display};

/// One name in a directory.
#[derive(Clone, Debug)]
pub(crate) struct Item {
    /// Index of the first long name entry, or of the short entry.
    pub first: u32,
    /// Index of the short entry.
    pub slot: u32,
    pub short: [u8; 11],
    pub case: u8,
    pub name: String,
    pub is_dir: bool,
}

#[derive(Default)]
pub(crate) struct DirIndex {
    /// By the index of the short entry.
    pub items: BTreeMap<u32, Item>,
    /// Folded long and short names. The flag marks long ones, they win.
    names: BTreeMap<String, (u32, bool)>,
    shorts: BTreeMap<[u8; 11], u32>,
    /// Entries that are in use without being names: the volume label, "." and "..".
    fixed: Vec<(u32, [u8; 11])>,
    /// Entries from here on have never been used.
    pub end: u32,
    /// Entries the directory has room for.
    pub capacity: u32,
    /// Two entries share a name, the maps cannot be trusted after a removal.
    pub duplicates: bool,
}

impl DirIndex {
    pub fn parse(bytes: &[u8]) -> DirIndex {
        let mut index = DirIndex {
            capacity: (bytes.len() / SLOT) as u32,
            ..DirIndex::default()
        };
        index.end = index.capacity;
        let mut long = LongName::default();
        let (slots, _) = bytes.as_chunks::<SLOT>();
        for (i, s) in slots.iter().enumerate() {
            let i = i as u32;
            if s[0] == 0 {
                index.end = i;
                break;
            }
            if s[0] == DELETED {
                long.reset();
                continue;
            }
            if s[11] & 0x3F == ATTR_LONG {
                long.add(i, s);
                continue;
            }
            let short = short_name(s);
            if s[11] & ATTR_VOLUME != 0 {
                long.reset();
                index.fixed.push((i, short));
                continue;
            }
            // "." and ".." are never names of their own.
            if short == *b".          " || short == *b"..         " {
                long.reset();
                index.fixed.push((i, short));
                continue;
            }
            let case = s[12];
            let found = long.take(&short).map(|(first, units)| {
                let name = String::from_utf16_lossy(units);
                (first, presentable(&name).then_some(name))
            });
            let (first, name) = match found {
                Some((first, name)) => (first, name),
                None => (i, None),
            };
            index.insert(Item {
                first,
                slot: i,
                short,
                case,
                name: name.unwrap_or_else(|| short_display(&short, case)),
                is_dir: s[11] & ATTR_DIR != 0,
            });
        }
        index
    }

    fn add_name(&mut self, key: String, slot: u32, long: bool) {
        match self.names.get_mut(&key) {
            None => {
                self.names.insert(key, (slot, long));
            }
            Some(old) if old.0 == slot => old.1 |= long,
            Some(old) => {
                self.duplicates = true;
                if long && !old.1 {
                    *old = (slot, long);
                }
            }
        }
    }

    pub fn insert(&mut self, item: Item) {
        self.add_name(fold(&item.name), item.slot, true);
        self.add_name(
            fold(&short_display(&item.short, item.case)),
            item.slot,
            false,
        );
        self.shorts.insert(item.short, item.slot);
        self.items.insert(item.slot, item);
    }

    pub fn remove(&mut self, slot: u32) {
        let Some(item) = self.items.remove(&slot) else {
            return;
        };
        for key in [
            fold(&item.name),
            fold(&short_display(&item.short, item.case)),
        ] {
            if self.names.get(&key).is_some_and(|&(s, _)| s == slot) {
                self.names.remove(&key);
            }
        }
        if self.shorts.get(&item.short) == Some(&slot) {
            self.shorts.remove(&item.short);
        }
    }

    /// Looks a name up without regard to case, long and short names alike.
    pub fn find(&self, name: &str) -> Option<&Item> {
        let &(slot, _) = self.names.get(&fold(name))?;
        self.items.get(&slot)
    }

    /// Whether a short name would clash with an entry other than `ignore`.
    pub fn short_taken(&self, short: &[u8; 11], ignore: Option<u32>) -> bool {
        let other = |slot: u32| Some(slot) != ignore;
        self.shorts.get(short).is_some_and(|&s| other(s))
            || self.fixed.iter().any(|(_, f)| f == short)
            || self
                .names
                .get(&fold(&short_display(short, 0)))
                .is_some_and(|&(s, _)| other(s))
    }

    /// The volume label stored in this directory.
    pub fn label(&self) -> Option<[u8; 11]> {
        self.fixed
            .iter()
            .find(|(_, f)| f[0] != b'.')
            .map(|&(_, l)| l)
    }

    /// The first run of `want` unused entries within the capacity.
    pub fn free_run(&self, want: u32) -> Option<u32> {
        // Both lists are in order and their ranges do not overlap.
        let mut names = self.items.values().map(|i| (i.first, i.slot)).peekable();
        let mut fixed = self.fixed.iter().map(|&(i, _)| (i, i)).peekable();
        let mut start = 0;
        loop {
            let next = match (names.peek(), fixed.peek()) {
                (Some(&n), Some(&f)) if f.0 < n.0 => fixed.next(),
                (Some(_), _) => names.next(),
                (None, _) => fixed.next(),
            };
            let Some((first, last)) = next else {
                break;
            };
            if first >= start && first - start >= want {
                return Some(start);
            }
            start = start.max(last + 1);
        }
        (self.capacity.saturating_sub(start) >= want).then_some(start)
    }
}
