//! The block tree of an inode: twelve direct pointers and a single, double and
//! triple indirect block.
//!
//! Growing writes, in this order: the data and bitmaps, new indirect blocks, a
//! barrier, changed indirect blocks, the inode. Shrinking removes the pointers
//! from the disk before the bitmaps say the blocks are free.

use alloc::collections::BTreeSet;
use alloc::vec::Vec;
use fe_abi::{Errno, Result};

use crate::layout::*;
use crate::volume::Volume;

/// State of one allocating operation.
#[derive(Default)]
pub(crate) struct Alloc {
    /// Where the next block should go.
    pub(crate) goal: u32,
    pub(crate) privileged: bool,
    /// Blocks still expected, to look for a free run of that size.
    pub(crate) want: u32,
    new_meta: Vec<u32>,
    old_meta: BTreeSet<u32>,
    allocated: bool,
}

impl Alloc {
    pub(crate) fn new(goal: u32, privileged: bool, want: u32) -> Alloc {
        Alloc {
            goal,
            privileged,
            want,
            ..Alloc::default()
        }
    }

    /// Whether any block was taken since the last commit.
    pub(crate) fn allocated(&self) -> bool {
        self.allocated
    }
}

/// Where a pointer is stored.
#[derive(Clone, Copy)]
enum Slot {
    Inode(usize),
    Block(u32, usize),
}

/// Indices to follow for a logical block: the slot in the inode, then one
/// index per level of indirect blocks. Returns them and their number.
fn path(p: u64, mut lblk: u64) -> Result<([usize; 4], usize)> {
    if lblk < NDIR as u64 {
        return Ok(([lblk as usize, 0, 0, 0], 1));
    }
    lblk -= NDIR as u64;
    if lblk < p {
        return Ok(([NDIR, lblk as usize, 0, 0], 2));
    }
    lblk -= p;
    if lblk < p * p {
        return Ok(([NDIR + 1, (lblk / p) as usize, (lblk % p) as usize, 0], 3));
    }
    lblk -= p * p;
    if lblk < p * p * p {
        return Ok((
            [
                NDIR + 2,
                (lblk / (p * p)) as usize,
                (lblk / p % p) as usize,
                (lblk % p) as usize,
            ],
            4,
        ));
    }
    Err(Errno::EFBIG)
}

/// Blocks collected for freeing, as runs.
#[derive(Default)]
pub(crate) struct Runs {
    runs: Vec<(u32, u32)>,
    total: u32,
}

impl Runs {
    pub(crate) fn add(&mut self, b: u32) {
        self.total = self.total.saturating_add(1);
        match self.runs.last_mut() {
            Some((start, n)) if start.checked_add(*n) == Some(b) => *n += 1,
            _ => self.runs.push((b, 1)),
        }
    }
}

struct Prune {
    from: u64,
    runs: Runs,
    /// Pointers looked at, to give up on a tree that loops.
    visited: u64,
}

impl Volume {
    fn pointer(&mut self, inode: &Inode, at: Slot) -> Result<u32> {
        Ok(match at {
            Slot::Inode(i) => inode.block[i],
            Slot::Block(b, i) => get32(self.store.get(b)?, i * 4),
        })
    }

    fn set_pointer(
        &mut self,
        inode: &mut Inode,
        al: &mut Alloc,
        at: Slot,
        value: u32,
    ) -> Result<()> {
        match at {
            Slot::Inode(i) => inode.block[i] = value,
            Slot::Block(b, i) => {
                put32(self.store.get_mut(b)?, i * 4, value);
                if !al.new_meta.contains(&b) {
                    al.old_meta.insert(b);
                }
            }
        }
        Ok(())
    }

    /// Physical block of a logical block, 0 for a hole.
    pub(crate) fn bmap(&mut self, inode: &Inode, lblk: u64) -> Result<u32> {
        let (idx, n) = path(self.geo.pointers(), lblk)?;
        let mut b = inode.block[idx[0]];
        for &i in &idx[1..n] {
            if b == 0 {
                return Ok(0);
            }
            self.check_block(b)?;
            b = get32(self.store.get(b)?, i * 4);
        }
        if b != 0 {
            self.check_block(b)?;
        }
        Ok(b)
    }

    /// Physical block of a logical block, taking new blocks as needed. The
    /// flag says that the data block is new and holds nothing useful. On
    /// failure nothing stays allocated.
    pub(crate) fn bmap_alloc(
        &mut self,
        inode: &mut Inode,
        al: &mut Alloc,
        lblk: u64,
    ) -> Result<(u32, bool)> {
        let (idx, n) = path(self.geo.pointers(), lblk)?;
        let mut taken: Vec<(Slot, u32)> = Vec::new();
        let mut at = Slot::Inode(idx[0]);
        let mut result = (0, false);
        for level in 0..n {
            let mut b = self.pointer(inode, at)?;
            let leaf = level + 1 == n;
            if b == 0 {
                let goal = if al.goal != 0 { al.goal } else { 1 };
                b = match self.alloc_block(goal, al.privileged, al.want) {
                    Ok(b) => b,
                    Err(e) => {
                        self.undo(inode, al, &taken)?;
                        return Err(e);
                    }
                };
                taken.push((at, b));
                al.allocated = true;
                inode.sectors = inode.sectors.saturating_add(self.geo.sectors_per_block());
                if !leaf {
                    self.store.zeroed(b)?;
                    al.new_meta.push(b);
                }
                self.set_pointer(inode, al, at, b)?;
                result.1 = leaf;
                al.goal = b.saturating_add(1);
            } else {
                self.check_block(b)?;
                // An indirect block that exists says nothing about where the
                // file ends now.
                if leaf {
                    al.goal = b.saturating_add(1);
                }
            }
            result.0 = b;
            if !leaf {
                at = Slot::Block(b, idx[level + 1]);
            }
        }
        Ok(result)
    }

    fn undo(&mut self, inode: &mut Inode, al: &mut Alloc, taken: &[(Slot, u32)]) -> Result<()> {
        for &(at, b) in taken.iter().rev() {
            self.set_pointer(inode, al, at, 0)?;
            al.new_meta.retain(|&m| m != b);
            al.old_meta.remove(&b);
            self.free_blocks(b, 1)?;
            inode.sectors = inode.sectors.saturating_sub(self.geo.sectors_per_block());
        }
        Ok(())
    }

    /// Writes what `bmap_alloc` changed, apart from the inode, which the
    /// caller stores next. The data blocks must have been written already.
    pub(crate) fn commit_mapping(&mut self, al: &mut Alloc) -> Result<()> {
        self.commit_bitmaps()?;
        for b in core::mem::take(&mut al.new_meta) {
            self.store.write_back(b)?;
        }
        if al.allocated {
            self.barrier()?;
        }
        for b in core::mem::take(&mut al.old_meta) {
            self.store.write_back(b)?;
        }
        al.allocated = false;
        Ok(())
    }

    /// Returns true when the whole subtree at `block` went away.
    fn prune(&mut self, block: u32, depth: u32, base: u64, job: &mut Prune) -> Result<bool> {
        if !self.valid_block(block) {
            self.mark_error();
            return Ok(true);
        }
        let p = self.geo.pointers();
        let span = p.pow(depth - 1);
        let mut data = self.store.get(block)?.to_vec();
        let first = job.from.saturating_sub(base) / span;
        let mut keep = false;
        let mut changed = false;
        for i in 0..p {
            let child = get32(&data, i as usize * 4);
            if child == 0 {
                continue;
            }
            if i < first {
                keep = true;
                continue;
            }
            job.visited += 1;
            if job.visited > u64::from(self.geo.blocks) {
                self.mark_error();
                return Err(Errno::EIO);
            }
            let gone = if depth > 1 {
                self.prune(child, depth - 1, base + i * span, job)?
            } else {
                if self.valid_block(child) {
                    job.runs.add(child);
                } else {
                    self.mark_error();
                }
                true
            };
            if gone {
                put32(&mut data, i as usize * 4, 0);
                changed = true;
            } else {
                keep = true;
            }
        }
        if !keep {
            job.runs.add(block);
        } else if changed {
            self.store.get_mut(block)?.copy_from_slice(&data);
        }
        Ok(!keep)
    }

    /// Takes every block at or after logical block `from` out of the tree.
    /// Changed indirect blocks are dirty in the cache, nothing is freed yet.
    fn cut_tree(&mut self, inode: &mut Inode, from: u64) -> Result<Runs> {
        let p = self.geo.pointers();
        let mut job = Prune {
            from,
            runs: Runs::default(),
            visited: 0,
        };
        for slot in &mut inode.block[from.min(NDIR as u64) as usize..NDIR] {
            let b = core::mem::take(slot);
            if b != 0 {
                if self.valid_block(b) {
                    job.runs.add(b);
                } else {
                    self.mark_error();
                }
            }
        }
        let mut base = NDIR as u64;
        for depth in 1..=3 {
            let slot = NDIR + depth as usize - 1;
            let span = p.pow(depth);
            let b = inode.block[slot];
            if b != 0 && from < base + span && self.prune(b, depth, base, &mut job)? {
                inode.block[slot] = 0;
            }
            base += span;
        }
        inode.sectors = inode
            .sectors
            .saturating_sub(job.runs.total.saturating_mul(self.geo.sectors_per_block()));
        Ok(job.runs)
    }

    /// Frees the blocks from logical block `from` on and stores the inode. The
    /// caller has already set the new size.
    pub(crate) fn shrink(&mut self, ino: u32, inode: &mut Inode, from: u64) -> Result<()> {
        let runs = if inode.has_block_tree(self.geo.block_size) {
            self.cut_tree(inode, from)?
        } else {
            Runs::default()
        };
        self.store.flush_dirty()?;
        self.store_inode(ino, inode)?;
        if !runs.runs.is_empty() {
            self.barrier()?;
            for (start, n) in runs.runs {
                self.free_blocks(start, n)?;
            }
            self.commit_bitmaps()?;
        }
        Ok(())
    }

    /// Drops the extended attribute block of a deleted inode. Other inodes may
    /// share it, then only its reference count goes down.
    fn drop_xattr(&mut self, block: u32, runs: &mut Runs) -> Result<()> {
        if !self.valid_block(block) {
            self.mark_error();
            return Ok(());
        }
        let data = self.store.get(block)?;
        if get32(data, 0) != XATTR_MAGIC {
            self.mark_error();
            return Ok(());
        }
        let refs = get32(data, 4);
        if refs > 1 {
            put32(self.store.get_mut(block)?, 4, refs - 1);
            self.store.write_back(block)?;
        } else {
            runs.add(block);
        }
        Ok(())
    }

    /// Frees an inode that no directory names any more, with all it owns.
    pub(crate) fn release_inode(&mut self, ino: u32) -> Result<()> {
        let mut inode = self.load_inode(ino)?;
        let dir = inode.is_dir();
        let tree = inode.has_block_tree(self.geo.block_size);
        let mut runs = if tree {
            self.cut_tree(&mut inode, 0)?
        } else {
            Runs::default()
        };
        if !tree {
            inode.block = [0; N_BLOCKS];
        }
        if inode.file_acl != 0 {
            let acl = core::mem::take(&mut inode.file_acl);
            self.drop_xattr(acl, &mut runs)?;
        }
        inode.size = 0;
        inode.sectors = 0;
        inode.links = 0;
        inode.dtime = self.dtime();
        inode.ctime = self.now;
        self.store_inode(ino, &inode)?;
        self.barrier()?;
        for (start, n) in runs.runs {
            self.free_blocks(start, n)?;
        }
        self.free_inode(ino, dir)?;
        self.commit_bitmaps()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_at_the_level_borders() {
        let p = 256;
        assert_eq!(path(p, 11).unwrap(), ([11, 0, 0, 0], 1));
        assert_eq!(path(p, 12).unwrap(), ([12, 0, 0, 0], 2));
        assert_eq!(path(p, 12 + 255).unwrap(), ([12, 255, 0, 0], 2));
        assert_eq!(path(p, 12 + 256).unwrap(), ([13, 0, 0, 0], 3));
        assert_eq!(path(p, 12 + 256 + 65535).unwrap(), ([13, 255, 255, 0], 3));
        assert_eq!(path(p, 12 + 256 + 65536).unwrap(), ([14, 0, 0, 0], 4));
        let last = 12 + 256 + 65536 + 256 * 256 * 256 - 1;
        assert_eq!(path(p, last).unwrap(), ([14, 255, 255, 255], 4));
        assert_eq!(path(p, last + 1), Err(Errno::EFBIG));
    }
}
