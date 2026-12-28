//! Directory contents. A directory block is a chain of records of inode
//! number, record length, name length, file type and name. Records never cross
//! a block border and never move.

use fe_abi::{Errno, Result};

use crate::blockmap::Alloc;
use crate::layout::*;
use crate::volume::Volume;

/// Space a record with a name of `len` bytes needs.
pub(crate) fn needed(len: usize) -> usize {
    8 + len.next_multiple_of(4)
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Record {
    pub(crate) off: usize,
    pub(crate) ino: u32,
    pub(crate) len: usize,
    pub(crate) name_len: usize,
    /// 0 without the filetype feature.
    pub(crate) kind: u8,
}

impl Record {
    pub(crate) fn name<'a>(&self, block: &'a [u8]) -> &'a [u8] {
        &block[self.off + 8..self.off + 8 + self.name_len]
    }
}

/// Reads the record at `off`, rejecting anything that does not stay inside the
/// block.
pub(crate) fn parse(block: &[u8], off: usize, filetype: bool) -> Option<Record> {
    if off + 8 > block.len() {
        return None;
    }
    let len = usize::from(get16(block, off + 4));
    let (name_len, kind) = if filetype {
        (usize::from(block[off + 6]), block[off + 7])
    } else {
        (usize::from(get16(block, off + 6)), 0)
    };
    let ino = get32(block, off);
    if len < 8 || !len.is_multiple_of(4) || off + len > block.len() {
        return None;
    }
    if ino != 0 && (needed(name_len) > len || name_len > 255) {
        return None;
    }
    Some(Record {
        off,
        ino,
        len,
        name_len: name_len.min(len - 8),
        kind,
    })
}

pub(crate) fn put_record(
    block: &mut [u8],
    off: usize,
    ino: u32,
    len: usize,
    name: &[u8],
    kind: u8,
    filetype: bool,
) {
    put32(block, off, ino);
    put16(block, off + 4, len as u16);
    block[off + 6] = name.len() as u8;
    block[off + 7] = if filetype { kind } else { 0 };
    // Other tools expect zeros between the name and the next record.
    block[off + 8..off + needed(name.len())].fill(0);
    block[off + 8..off + 8 + name.len()].copy_from_slice(name);
}

/// Calls `each` with every record of a block and the offset of the record
/// before it, until it returns something. `Err` when a record is broken.
fn scan<T>(
    block: &[u8],
    filetype: bool,
    mut each: impl FnMut(Record, Option<usize>) -> Option<T>,
) -> core::result::Result<Option<T>, ()> {
    let mut off = 0;
    let mut prev = None;
    while off < block.len() {
        let r = parse(block, off, filetype).ok_or(())?;
        if let Some(found) = each(r, prev) {
            return Ok(Some(found));
        }
        prev = Some(off);
        off += r.len;
    }
    Ok(None)
}

/// A name found in a directory.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Found {
    /// Block of the directory that holds the record.
    block: u32,
    off: usize,
    prev: Option<usize>,
    pub(crate) ino: u32,
}

impl Volume {
    /// Number of blocks of a directory.
    pub(crate) fn dir_blocks(&mut self, dir: &Inode) -> Result<u64> {
        let blocks = dir.size / self.geo.block_size as u64;
        if blocks > u64::from(self.geo.blocks) {
            self.mark_error();
            return Err(Errno::EIO);
        }
        Ok(blocks)
    }

    /// Physical block of a directory block. Directories have no holes.
    pub(crate) fn dir_block(&mut self, dir: &Inode, lblk: u64) -> Result<u32> {
        match self.bmap(dir, lblk)? {
            0 => {
                self.mark_error();
                Err(Errno::EIO)
            }
            b => Ok(b),
        }
    }

    fn record(&mut self, block: u32, off: usize) -> Result<Record> {
        let filetype = self.geo.filetype;
        match parse(self.store.get(block)?, off, filetype) {
            Some(r) => Ok(r),
            None => {
                self.mark_error();
                Err(Errno::EIO)
            }
        }
    }

    /// [`scan`] over one directory block on the disk.
    fn scan_block<T>(
        &mut self,
        block: u32,
        each: impl FnMut(&[u8], Record, Option<usize>) -> Option<T>,
    ) -> Result<Option<T>> {
        let filetype = self.geo.filetype;
        let data = self.store.get(block)?;
        let mut each = each;
        match scan(data, filetype, |r, prev| each(data, r, prev)) {
            Ok(found) => Ok(found),
            Err(()) => {
                self.mark_error();
                Err(Errno::EIO)
            }
        }
    }

    /// Looks a name up. An entry whose name is not valid UTF-8 is also found
    /// under the name it is listed with.
    pub(crate) fn dir_find(&mut self, dir: &Inode, name: &[u8]) -> Result<Option<Found>> {
        let lossy = name.windows(3).any(|w| {
            w == char::REPLACEMENT_CHARACTER
                .encode_utf8(&mut [0; 4])
                .as_bytes()
        });
        for lblk in 0..self.dir_blocks(dir)? {
            let block = self.dir_block(dir, lblk)?;
            let found = self.scan_block(block, |data, r, prev| {
                if r.ino == 0 {
                    return None;
                }
                let held = r.name(data);
                let same = held == name
                    || (lossy && alloc::string::String::from_utf8_lossy(held).as_bytes() == name);
                same.then_some(Found {
                    block,
                    off: r.off,
                    prev,
                    ino: r.ino,
                })
            })?;
            if found.is_some() {
                return Ok(found);
            }
        }
        Ok(None)
    }

    /// Clears the hash tree flag, this code only keeps linear directories.
    fn drop_index(&mut self, ino: u32) -> Result<()> {
        let mut dir = self.load_inode(ino)?;
        if dir.flags & INDEX_FL != 0 {
            dir.flags &= !INDEX_FL;
            self.store_inode(ino, &dir)?;
        }
        Ok(())
    }

    /// Adds a name, which must not exist yet. The inode it points to must be
    /// on the disk already. Stores the directory inode when it grows, which
    /// may take reserved blocks when the named inode belongs to the superuser.
    pub(crate) fn dir_insert(
        &mut self,
        dir_ino: u32,
        name: &[u8],
        ino: u32,
        kind: u8,
    ) -> Result<()> {
        let filetype = self.geo.filetype;
        let bs = self.geo.block_size;
        let want = needed(name.len());
        self.drop_index(dir_ino)?;
        let mut dir = self.load_inode(dir_ino)?;
        let blocks = self.dir_blocks(&dir)?;
        for lblk in 0..blocks {
            let block = self.dir_block(&dir, lblk)?;
            // Room is an unused record, or the slack after a used one.
            let room = self.scan_block(block, |_, r, _| {
                let used = if r.ino == 0 { 0 } else { needed(r.name_len) };
                (r.len - used >= want).then_some((r.off, used, r.len - used))
            })?;
            if let Some((off, used, free)) = room {
                let data = self.store.get_mut(block)?;
                if used != 0 {
                    put16(data, off + 4, used as u16);
                }
                put_record(data, off + used, ino, free, name, kind, filetype);
                return self.store.write_back(block);
            }
        }
        let named = self.load_inode(ino)?;
        let privileged = self.privileged(&named);
        let goal = self.goal_for(dir_ino, &dir, blocks)?;
        let mut al = Alloc::new(goal, privileged, 1);
        let (block, _) = self.bmap_alloc(&mut dir, &mut al, blocks)?;
        put_record(self.store.zeroed(block)?, 0, ino, bs, name, kind, filetype);
        self.store.write_back(block)?;
        self.commit_mapping(&mut al)?;
        dir.size += bs as u64;
        self.store_inode(dir_ino, &dir)
    }

    /// Removes the record found by `dir_find`.
    pub(crate) fn dir_delete(&mut self, dir_ino: u32, f: Found) -> Result<()> {
        self.drop_index(dir_ino)?;
        let len = self.record(f.block, f.off)?.len;
        match f.prev {
            Some(prev) => {
                let grown = self.record(f.block, prev)?.len + len;
                put16(self.store.get_mut(f.block)?, prev + 4, grown as u16);
            }
            None => put32(self.store.get_mut(f.block)?, f.off, 0),
        }
        self.store.write_back(f.block)
    }

    /// Points an existing record at another inode.
    pub(crate) fn dir_retarget(
        &mut self,
        dir_ino: u32,
        f: Found,
        ino: u32,
        kind: u8,
    ) -> Result<()> {
        self.drop_index(dir_ino)?;
        let filetype = self.geo.filetype;
        let data = self.store.get_mut(f.block)?;
        put32(data, f.off, ino);
        if filetype {
            data[f.off + 7] = kind;
        }
        self.store.write_back(f.block)
    }

    /// Whether a directory holds nothing but "." and "..".
    pub(crate) fn dir_is_empty(&mut self, dir: &Inode) -> Result<bool> {
        for lblk in 0..self.dir_blocks(dir)? {
            let block = self.dir_block(dir, lblk)?;
            let other = self.scan_block(block, |data, r, _| {
                (r.ino != 0 && r.name(data) != b"." && r.name(data) != b"..").then_some(())
            })?;
            if other.is_some() {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// The contents of the first block of a new directory.
    pub(crate) fn dot_block(&self, ino: u32, parent: u32) -> alloc::vec::Vec<u8> {
        let mut data = self.zero_block();
        let bs = data.len();
        let filetype = self.geo.filetype;
        put_record(&mut data, 0, ino, 12, b".", 2, filetype);
        put_record(&mut data, 12, parent, bs - 12, b"..", 2, filetype);
        data
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_must_stay_inside_the_block() {
        let mut b = [0u8; 64];
        put_record(&mut b, 0, 12, 64, b"name", 1, true);
        let r = parse(&b, 0, true).unwrap();
        assert_eq!(
            (r.ino, r.len, r.kind, r.name(&b)),
            (12, 64, 1, &b"name"[..])
        );
        for bad in [0u16, 4, 10, 68] {
            put16(&mut b, 4, bad);
            assert!(parse(&b, 0, true).is_none(), "length {bad}");
        }
        put16(&mut b, 4, 12);
        b[6] = 200;
        assert!(parse(&b, 0, true).is_none());
        assert!(parse(&b, 60, true).is_none());
    }
}
