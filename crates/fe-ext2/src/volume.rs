//! An opened file system: superblock, group descriptors, bitmaps, inodes and
//! the allocator. The mounted file system, `mkfs` and `check` build on it.
//!
//! Bitmaps and inode table blocks live in the block cache. Free counters are
//! kept in memory and reach the disk on `sync`, a check repairs them after a
//! power cut.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec;
use alloc::vec::Vec;
use fe_abi::{Errno, Result};

use crate::disk::Store;
use crate::layout::*;

/// Lazy inode updates are written out once this many are waiting.
const LAZY_LIMIT: usize = 128;

pub(crate) fn bit(map: &[u8], i: u32) -> bool {
    map[i as usize / 8] & (1 << (i % 8)) != 0
}
pub(crate) fn set_bit(map: &mut [u8], i: u32) {
    map[i as usize / 8] |= 1 << (i % 8);
}
pub(crate) fn clear_bit(map: &mut [u8], i: u32) {
    map[i as usize / 8] &= !(1 << (i % 8));
}

/// First position in `from..to` that starts `len` clear bits.
fn find_clear(map: &[u8], from: u32, to: u32, len: u32) -> Option<u32> {
    let mut run = 0;
    let mut i = from;
    while i < to {
        if i.is_multiple_of(8) && map[i as usize / 8] == 0xFF {
            run = 0;
            i += 8;
            continue;
        }
        if bit(map, i) {
            run = 0;
        } else {
            run += 1;
            if run == len {
                return Some(i + 1 - len);
            }
        }
        i += 1;
    }
    None
}

/// One field set of the group descriptor table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Desc {
    pub(crate) block_bitmap: u32,
    pub(crate) inode_bitmap: u32,
    pub(crate) inode_table: u32,
    pub(crate) free_blocks: u16,
    pub(crate) free_inodes: u16,
    pub(crate) used_dirs: u16,
}

impl Desc {
    pub(crate) fn read(gdt: &[u8], g: u32) -> Desc {
        let o = g as usize * DESC_SIZE;
        Desc {
            block_bitmap: get32(gdt, o),
            inode_bitmap: get32(gdt, o + 4),
            inode_table: get32(gdt, o + 8),
            free_blocks: get16(gdt, o + 12),
            free_inodes: get16(gdt, o + 14),
            used_dirs: get16(gdt, o + 16),
        }
    }

    pub(crate) fn write(&self, gdt: &mut [u8], g: u32) {
        let o = g as usize * DESC_SIZE;
        put32(gdt, o, self.block_bitmap);
        put32(gdt, o + 4, self.inode_bitmap);
        put32(gdt, o + 8, self.inode_table);
        put16(gdt, o + 12, self.free_blocks);
        put16(gdt, o + 14, self.free_inodes);
        put16(gdt, o + 16, self.used_dirs);
    }

    /// Whether the bitmaps and the inode table lie inside group `g`, clear of
    /// the superblock area and of each other.
    pub(crate) fn fits(&self, geo: &Geometry, g: u32) -> bool {
        let start = u64::from(geo.group_first(g));
        let low = start + u64::from(geo.super_blocks(g));
        let end = start + u64::from(geo.group_len(g));
        let itb = u64::from(geo.inode_table_blocks);
        let (bb, ib, it) = (
            u64::from(self.block_bitmap),
            u64::from(self.inode_bitmap),
            u64::from(self.inode_table),
        );
        let inside = |b: u64, n: u64| b >= low && b + n <= end;
        inside(bb, 1)
            && inside(ib, 1)
            && inside(it, itb)
            && bb != ib
            && !(it..it + itb).contains(&bb)
            && !(it..it + itb).contains(&ib)
    }
}

pub(crate) struct Volume {
    pub(crate) store: Store,
    pub(crate) sb: Superblock,
    pub(crate) geo: Geometry,
    /// The primary descriptor table, a whole number of blocks.
    pub(crate) gdt: Vec<u8>,
    dirty_inodes: BTreeMap<u32, Inode>,
    pub(crate) dirty_bitmaps: BTreeSet<u32>,
    /// Something was freed since the last barrier and must not be reused
    /// before one.
    freed: bool,
    /// Time of the running operation, nanoseconds since 1970.
    pub(crate) now: i64,
}

impl Volume {
    pub(crate) fn new(store: Store, sb: Superblock, geo: Geometry, gdt: Vec<u8>) -> Volume {
        Volume {
            store,
            sb,
            geo,
            gdt,
            dirty_inodes: BTreeMap::new(),
            dirty_bitmaps: BTreeSet::new(),
            freed: false,
            now: 0,
        }
    }

    pub(crate) fn desc(&self, g: u32) -> Desc {
        Desc::read(&self.gdt, g)
    }

    pub(crate) fn set_desc(&mut self, g: u32, d: Desc) {
        d.write(&mut self.gdt, g);
    }

    /// Records that the file system is inconsistent, so that a check runs.
    pub(crate) fn mark_error(&mut self) {
        self.sb.set_state(self.sb.state() | STATE_ERROR);
    }

    pub(crate) fn barrier(&mut self) -> Result<()> {
        self.store.disk.barrier()?;
        self.freed = false;
        Ok(())
    }

    fn barrier_before_reuse(&mut self) -> Result<()> {
        if self.freed {
            self.barrier()?;
        }
        Ok(())
    }

    /// Superblock, descriptors, bitmap or inode table.
    pub(crate) fn is_metadata(&self, b: u32) -> bool {
        if b < self.geo.first_data_block {
            return true;
        }
        let g = self.geo.group_of_block(b);
        let d = self.desc(g);
        b - self.geo.group_first(g) < self.geo.super_blocks(g)
            || b == d.block_bitmap
            || b == d.inode_bitmap
            || (b >= d.inode_table && b - d.inode_table < self.geo.inode_table_blocks)
    }

    /// Whether a block pointer read from the disk may be followed and written.
    pub(crate) fn valid_block(&self, b: u32) -> bool {
        b != 0 && b < self.geo.blocks && !self.is_metadata(b)
    }

    pub(crate) fn check_block(&mut self, b: u32) -> Result<u32> {
        if self.valid_block(b) {
            Ok(b)
        } else {
            self.mark_error();
            Err(Errno::EIO)
        }
    }

    /// Blocks that only the reserved user may still take are not counted.
    pub(crate) fn available_blocks(&self, privileged: bool) -> u32 {
        let free = self.sb.free_blocks();
        if privileged {
            free
        } else {
            free.saturating_sub(self.sb.r_blocks_count())
        }
    }

    fn take_block(&mut self, g: u32, off: u32) -> Result<u32> {
        let mut d = self.desc(g);
        set_bit(self.store.get_mut(d.block_bitmap)?, off);
        self.dirty_bitmaps.insert(d.block_bitmap);
        d.free_blocks = d.free_blocks.saturating_sub(1);
        self.set_desc(g, d);
        self.sb
            .set_free_blocks(self.sb.free_blocks().saturating_sub(1));
        let b = self.geo.group_first(g) + off;
        self.store.discard(b);
        Ok(b)
    }

    /// Takes a free block, at `goal` or as close after it as possible. `want`
    /// is how many blocks the caller is going to ask for in a row.
    pub(crate) fn alloc_block(&mut self, goal: u32, privileged: bool, want: u32) -> Result<u32> {
        if self.available_blocks(privileged) == 0 {
            return Err(Errno::ENOSPC);
        }
        self.barrier_before_reuse()?;
        let geo_blocks = self.geo.blocks;
        let goal = goal.clamp(self.geo.first_data_block, geo_blocks - 1);
        let goal_group = self.geo.group_of_block(goal);
        let goal_off = goal - self.geo.group_first(goal_group);
        let run = want.clamp(1, 16);
        // One round more than there are groups, to search the part of the goal
        // group before the goal.
        for i in 0..=self.geo.groups {
            let g = (goal_group + i) % self.geo.groups;
            let d = self.desc(g);
            if d.free_blocks == 0 {
                continue;
            }
            let len = self.geo.group_len(g);
            let from = if i == 0 { goal_off } else { 0 };
            let map = self.store.get(d.block_bitmap)?.to_vec();
            let mut pick = None;
            if i == 0 && !bit(&map, goal_off) && !self.is_metadata(goal) {
                pick = Some(goal_off);
            }
            for len_wanted in [run, 1] {
                let mut at = from;
                while pick.is_none() {
                    let Some(found) = find_clear(&map, at, len, len_wanted) else {
                        break;
                    };
                    if self.is_metadata(self.geo.group_first(g) + found) {
                        // The bitmap lies about a metadata block.
                        self.mark_error();
                        at = found + 1;
                    } else {
                        pick = Some(found);
                    }
                }
            }
            if let Some(off) = pick {
                return self.take_block(g, off);
            }
        }
        self.mark_error();
        Err(Errno::ENOSPC)
    }

    /// Returns a run of blocks to the bitmaps. The caller has already removed
    /// every reference to them from the disk.
    pub(crate) fn free_blocks(&mut self, start: u32, count: u32) -> Result<()> {
        for b in start..start.saturating_add(count) {
            if !self.valid_block(b) {
                self.mark_error();
                continue;
            }
            let g = self.geo.group_of_block(b);
            let off = b - self.geo.group_first(g);
            let mut d = self.desc(g);
            if !bit(self.store.get(d.block_bitmap)?, off) {
                self.mark_error();
                continue;
            }
            clear_bit(self.store.get_mut(d.block_bitmap)?, off);
            self.dirty_bitmaps.insert(d.block_bitmap);
            d.free_blocks = d.free_blocks.saturating_add(1);
            self.set_desc(g, d);
            self.sb
                .set_free_blocks(self.sb.free_blocks().saturating_add(1));
            self.freed = true;
        }
        self.store.discard_range(start, count);
        Ok(())
    }

    pub(crate) fn commit_bitmaps(&mut self) -> Result<()> {
        while let Some(&b) = self.dirty_bitmaps.first() {
            self.store.write_back(b)?;
            self.dirty_bitmaps.remove(&b);
        }
        Ok(())
    }

    pub(crate) fn group_of_inode(&self, ino: u32) -> u32 {
        (ino.saturating_sub(1)) / self.geo.inodes_per_group
    }

    /// Directories directly under the root spread over the groups. Deeper ones
    /// stay with their parent while that group has room.
    fn dir_group(&self, parent: u32) -> u32 {
        let groups = self.geo.groups;
        let avg_inodes = (self.sb.free_inodes() / groups).max(1);
        let avg_blocks = self.sb.free_blocks() / groups;
        let pg = self.group_of_inode(parent);
        let d = self.desc(pg);
        if parent != ROOT_INO
            && u32::from(d.free_inodes) >= avg_inodes.div_ceil(2)
            && u32::from(d.free_blocks) >= avg_blocks.div_ceil(2)
        {
            return pg;
        }
        (0..groups)
            .filter(|&g| {
                let d = self.desc(g);
                u32::from(d.free_inodes) >= avg_inodes && u32::from(d.free_blocks) >= avg_blocks
            })
            .min_by_key(|&g| {
                let d = self.desc(g);
                (d.used_dirs, u16::MAX - d.free_blocks)
            })
            .unwrap_or(pg)
    }

    /// Files go with their directory, or into a nearby group when it is full.
    fn file_group(&self, parent: u32) -> u32 {
        let groups = self.geo.groups;
        let pg = self.group_of_inode(parent).min(groups - 1);
        let roomy = |g: &u32| {
            let d = self.desc(*g);
            d.free_inodes > 0 && d.free_blocks > 0
        };
        // Doubling steps jump away from a crowded area quickly.
        let near = core::iter::successors(Some(1u32), |s| s.checked_mul(2))
            .take_while(|&s| s < groups)
            .map(|s| (pg + s) % groups);
        core::iter::once(pg).chain(near).find(roomy).unwrap_or(pg)
    }

    fn take_inode(&mut self, g: u32, off: u32, dir: bool) -> Result<u32> {
        let mut d = self.desc(g);
        set_bit(self.store.get_mut(d.inode_bitmap)?, off);
        self.dirty_bitmaps.insert(d.inode_bitmap);
        d.free_inodes = d.free_inodes.saturating_sub(1);
        if dir {
            d.used_dirs = d.used_dirs.saturating_add(1);
        }
        self.set_desc(g, d);
        self.sb
            .set_free_inodes(self.sb.free_inodes().saturating_sub(1));
        Ok(g * self.geo.inodes_per_group + off + 1)
    }

    pub(crate) fn alloc_inode(&mut self, parent: u32, dir: bool) -> Result<u32> {
        if self.sb.free_inodes() == 0 {
            return Err(Errno::ENOSPC);
        }
        self.barrier_before_reuse()?;
        let first = if dir {
            self.dir_group(parent)
        } else {
            self.file_group(parent)
        };
        for i in 0..self.geo.groups {
            let g = (first + i) % self.geo.groups;
            let d = self.desc(g);
            if d.free_inodes == 0 {
                continue;
            }
            let mut from = if g == 0 { self.geo.first_ino - 1 } else { 0 };
            let ipg = self.geo.inodes_per_group;
            while let Some(off) = find_clear(self.store.get(d.inode_bitmap)?, from, ipg, 1) {
                if self.load_inode(g * ipg + off + 1)?.links == 0 {
                    return self.take_inode(g, off, dir);
                }
                // The bitmap lies about an inode that is in use.
                self.mark_error();
                from = off + 1;
            }
        }
        Err(Errno::ENOSPC)
    }

    /// Marks one particular inode as used.
    pub(crate) fn claim_inode(&mut self, ino: u32, dir: bool) -> Result<()> {
        let g = self.group_of_inode(ino);
        let off = (ino - 1) % self.geo.inodes_per_group;
        let d = self.desc(g);
        if !bit(self.store.get(d.inode_bitmap)?, off) {
            self.take_inode(g, off, dir)?;
        }
        Ok(())
    }

    pub(crate) fn free_inode(&mut self, ino: u32, dir: bool) -> Result<()> {
        let g = self.group_of_inode(ino);
        let off = (ino - 1) % self.geo.inodes_per_group;
        let mut d = self.desc(g);
        if !bit(self.store.get(d.inode_bitmap)?, off) {
            self.mark_error();
            return Ok(());
        }
        clear_bit(self.store.get_mut(d.inode_bitmap)?, off);
        self.dirty_bitmaps.insert(d.inode_bitmap);
        d.free_inodes = d.free_inodes.saturating_add(1);
        if dir {
            d.used_dirs = d.used_dirs.saturating_sub(1);
        }
        self.set_desc(g, d);
        self.sb
            .set_free_inodes(self.sb.free_inodes().saturating_add(1));
        self.freed = true;
        Ok(())
    }

    /// Block of the inode table and byte offset inside it.
    fn inode_slot(&self, ino: u32) -> Result<(u32, usize)> {
        if ino == 0 || ino > self.geo.inodes {
            return Err(Errno::ENOENT);
        }
        let g = self.group_of_inode(ino);
        let byte = u64::from((ino - 1) % self.geo.inodes_per_group) * self.geo.inode_size as u64;
        let bs = self.geo.block_size as u64;
        Ok((
            self.desc(g).inode_table + (byte / bs) as u32,
            (byte % bs) as usize,
        ))
    }

    pub(crate) fn load_inode(&mut self, ino: u32) -> Result<Inode> {
        if let Some(i) = self.dirty_inodes.get(&ino) {
            return Ok(i.clone());
        }
        let (block, off) = self.inode_slot(ino)?;
        let size = self.geo.inode_size;
        Ok(Inode::decode(&self.store.get(block)?[off..off + size]))
    }

    fn put_inode(&mut self, ino: u32, inode: &Inode, new: bool) -> Result<()> {
        self.dirty_inodes.remove(&ino);
        let (block, off) = self.inode_slot(ino)?;
        let size = self.geo.inode_size;
        let raw = &mut self.store.get_mut(block)?[off..off + size];
        if new {
            inode.encode_new(raw);
        } else {
            inode.encode(raw);
        }
        self.store.write_back(block)
    }

    /// Writes an inode through to the disk.
    pub(crate) fn store_inode(&mut self, ino: u32, inode: &Inode) -> Result<()> {
        self.put_inode(ino, inode, false)
    }

    /// Like `store_inode` for a slot whose old contents are dropped.
    pub(crate) fn store_new_inode(&mut self, ino: u32, inode: &Inode) -> Result<()> {
        self.put_inode(ino, inode, true)
    }

    /// For changes of time stamps only, which may wait until the next sync.
    pub(crate) fn store_inode_lazy(&mut self, ino: u32, inode: &Inode) -> Result<()> {
        self.dirty_inodes.insert(ino, inode.clone());
        if self.dirty_inodes.len() >= LAZY_LIMIT {
            self.flush_inodes()?;
        }
        Ok(())
    }

    pub(crate) fn flush_inodes(&mut self) -> Result<()> {
        while let Some((ino, inode)) = self.dirty_inodes.pop_first() {
            self.store_inode(ino, &inode)?;
        }
        Ok(())
    }

    pub(crate) fn privileged(&self, inode: &Inode) -> bool {
        inode.uid == u32::from(self.sb.def_resuid())
    }

    /// The deletion time to store. Values below the inode count would be read
    /// as a link in the orphan list by other tools, and the clock may not be
    /// set yet.
    pub(crate) fn dtime(&self) -> u32 {
        let secs = (self.now / 1_000_000_000).clamp(0, i64::from(u32::MAX)) as u32;
        secs.max(self.geo.inodes.saturating_add(1))
    }

    pub(crate) fn require_large_file(&mut self) -> Result<()> {
        if self.sb.ro_compat() & RO_LARGE_FILE != 0 {
            return Ok(());
        }
        if self.sb.rev_level() == 0 {
            return Err(Errno::EFBIG);
        }
        self.sb.set_ro_compat(self.sb.ro_compat() | RO_LARGE_FILE);
        self.write_superblock()?;
        self.barrier()
    }

    pub(crate) fn write_superblock(&mut self) -> Result<()> {
        let secs = (self.now / 1_000_000_000).clamp(0, i64::from(u32::MAX)) as u32;
        if secs > self.sb.wtime() {
            self.sb.set_wtime(secs);
        }
        self.store.disk.write_at(SUPER_OFFSET, &self.sb.0)
    }

    pub(crate) fn write_descriptors(&mut self) -> Result<()> {
        self.store
            .disk
            .write(self.geo.first_data_block + 1, &self.gdt)
    }

    /// Writes everything that is still only in memory and flushes the device.
    pub(crate) fn sync_all(&mut self) -> Result<()> {
        self.flush_inodes()?;
        self.commit_bitmaps()?;
        self.store.flush_dirty()?;
        self.write_descriptors()?;
        self.write_superblock()?;
        self.store.disk.flush()
    }

    /// An empty block image of `block_size` bytes.
    pub(crate) fn zero_block(&self) -> Vec<u8> {
        vec![0; self.geo.block_size]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_runs_of_clear_bits() {
        let map = [0xFF, 0b0000_1101, 0x00, 0xFF];
        assert_eq!(find_clear(&map, 0, 32, 1), Some(9));
        assert_eq!(find_clear(&map, 0, 32, 3), Some(12));
        assert_eq!(find_clear(&map, 13, 32, 11), Some(13));
        assert_eq!(find_clear(&map, 0, 32, 13), None);
        assert_eq!(find_clear(&map, 0, 9, 1), None);
    }
}
