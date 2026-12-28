//! The file allocation table, cached in memory.
//!
//! Changes stay in the cache until the volume commits them. A new link from one
//! cluster to the next must not reach the disk before the target is marked as
//! used there, otherwise a power cut leaves a chain that runs into a free
//! cluster, which would later be given to a second file. Such entries are
//! remembered as pending and are first written as "end of chain".

use alloc::collections::{BTreeMap, BTreeSet, VecDeque};
use alloc::vec;
use alloc::vec::Vec;

use fe_abi::{Errno, Result};

use crate::bpb::{FatType, Geometry};
use crate::disk::Disk;

/// Bytes of the table that are loaded together.
const BLOCK: u64 = 4096;
/// Blocks kept in memory, 1 MiB.
const CACHE_BLOCKS: usize = 256;

/// What a table entry says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Link {
    Free,
    Next(u32),
    End,
    /// A bad cluster mark, a reserved value or a number past the volume.
    Broken,
}

struct Block {
    data: Vec<u8>,
    /// One bit per sector of the block that differs from the disk.
    dirty: u8,
}

pub(crate) struct Table {
    kind: FatType,
    /// Byte offsets of the copies that are written. The first one is read.
    copies: Vec<u64>,
    /// Size of one copy in bytes.
    len: u64,
    sector: u64,
    clusters: u32,
    blocks: BTreeMap<u64, Block>,
    /// Load order of the blocks, for eviction.
    order: VecDeque<u64>,
    dirty: BTreeSet<u64>,
    /// Entries holding a link that is not on disk yet.
    pending: BTreeSet<u32>,
    /// Number of free clusters, when known.
    pub free: Option<u32>,
    /// The number was counted here rather than taken from FSInfo.
    counted: bool,
    /// Where the search for a free cluster starts.
    pub next: u32,
    /// Set when `free` or `next` changed and FSInfo is out of date.
    pub info_stale: bool,
}

impl Table {
    pub fn new(geo: &Geometry) -> Table {
        let len = u64::from(geo.fat_sectors) * u64::from(geo.sector_size);
        let base = geo.sector_offset(u64::from(geo.fat_start));
        let copies = match geo.active_fat {
            Some(n) => vec![base + u64::from(n) * len],
            None => (0..geo.num_fats)
                .map(|n| base + u64::from(n) * len)
                .collect(),
        };
        Table {
            kind: geo.fat_type,
            copies,
            len,
            sector: u64::from(geo.sector_size),
            clusters: geo.clusters,
            blocks: BTreeMap::new(),
            order: VecDeque::new(),
            dirty: BTreeSet::new(),
            pending: BTreeSet::new(),
            free: None,
            counted: false,
            next: 2,
            info_stale: false,
        }
    }

    /// Value that ends a chain.
    fn end(&self) -> u32 {
        match self.kind {
            FatType::Fat12 => 0xFFF,
            FatType::Fat16 => 0xFFFF,
            FatType::Fat32 => 0x0FFF_FFFF,
        }
    }

    fn load(&mut self, disk: &Disk, index: u64) -> Result<&mut Block> {
        if !self.blocks.contains_key(&index) {
            let at = index * BLOCK;
            let size = BLOCK.min(self.len.saturating_sub(at));
            if size == 0 {
                return Err(Errno::EIO);
            }
            let mut data = vec![0; size as usize];
            disk.read(self.copies[0] + at, &mut data)?;
            // Changed blocks cannot be dropped, they wait for the next commit.
            let mut tries = self.order.len();
            while self.blocks.len() >= CACHE_BLOCKS && tries > 0 {
                tries -= 1;
                if let Some(old) = self.order.pop_front() {
                    if self.dirty.contains(&old) {
                        self.order.push_back(old);
                    } else {
                        self.blocks.remove(&old);
                    }
                }
            }
            self.blocks.insert(index, Block { data, dirty: 0 });
            self.order.push_back(index);
        }
        self.blocks.get_mut(&index).ok_or(Errno::EIO)
    }

    fn byte(&mut self, disk: &Disk, at: u64) -> Result<u8> {
        let block = self.load(disk, at / BLOCK)?;
        block
            .data
            .get((at % BLOCK) as usize)
            .copied()
            .ok_or(Errno::EIO)
    }

    fn set_byte(&mut self, disk: &Disk, at: u64, value: u8) -> Result<()> {
        let sector = self.sector;
        let index = at / BLOCK;
        let block = self.load(disk, index)?;
        let offset = (at % BLOCK) as usize;
        let byte = block.data.get_mut(offset).ok_or(Errno::EIO)?;
        if *byte != value {
            *byte = value;
            block.dirty |= 1 << (offset as u64 / sector);
            self.dirty.insert(index);
        }
        Ok(())
    }

    /// The entry of `cluster`, without the reserved top bits of FAT32.
    pub fn raw(&mut self, disk: &Disk, cluster: u32) -> Result<u32> {
        let c = u64::from(cluster);
        Ok(match self.kind {
            FatType::Fat12 => {
                let at = c + c / 2;
                let v = u16::from_le_bytes([self.byte(disk, at)?, self.byte(disk, at + 1)?]);
                u32::from(if cluster & 1 == 0 { v & 0xFFF } else { v >> 4 })
            }
            FatType::Fat16 => {
                let at = c * 2;
                u32::from(u16::from_le_bytes([
                    self.byte(disk, at)?,
                    self.byte(disk, at + 1)?,
                ]))
            }
            FatType::Fat32 => {
                let at = c * 4;
                let block = self.load(disk, at / BLOCK)?;
                let o = (at % BLOCK) as usize;
                let b = block.data.get(o..o + 4).ok_or(Errno::EIO)?;
                u32::from_le_bytes([b[0], b[1], b[2], b[3]]) & 0x0FFF_FFFF
            }
        })
    }

    /// Stores an entry without any bookkeeping.
    pub fn set_raw(&mut self, disk: &Disk, cluster: u32, value: u32) -> Result<()> {
        let c = u64::from(cluster);
        match self.kind {
            FatType::Fat12 => {
                let at = c + c / 2;
                let old = u16::from_le_bytes([self.byte(disk, at)?, self.byte(disk, at + 1)?]);
                let v = value as u16 & 0xFFF;
                let new = if cluster & 1 == 0 {
                    old & 0xF000 | v
                } else {
                    old & 0x000F | v << 4
                };
                self.set_byte(disk, at, new as u8)?;
                self.set_byte(disk, at + 1, (new >> 8) as u8)?;
            }
            FatType::Fat16 => {
                let b = (value as u16).to_le_bytes();
                self.set_byte(disk, c * 2, b[0])?;
                self.set_byte(disk, c * 2 + 1, b[1])?;
            }
            FatType::Fat32 => {
                let at = c * 4;
                let top = u32::from(self.byte(disk, at + 3)? & 0xF0) << 24;
                let b = (value & 0x0FFF_FFFF | top).to_le_bytes();
                for (i, b) in b.into_iter().enumerate() {
                    self.set_byte(disk, at + i as u64, b)?;
                }
            }
        }
        Ok(())
    }

    pub fn get(&mut self, disk: &Disk, cluster: u32) -> Result<Link> {
        let v = self.raw(disk, cluster)?;
        Ok(if v == 0 {
            Link::Free
        } else if v >= self.end() - 7 {
            Link::End
        } else if v >= 2 && v - 2 < self.clusters {
            Link::Next(v)
        } else {
            Link::Broken
        })
    }

    fn account(&mut self, old: u32, new: u32) {
        if (old == 0) != (new == 0) {
            if let Some(free) = self.free {
                self.free = if new == 0 {
                    Some((free + 1).min(self.clusters))
                } else {
                    // A count of zero that still finds space was wrong.
                    free.checked_sub(1)
                };
            }
            self.info_stale = true;
        }
    }

    fn put(&mut self, disk: &Disk, cluster: u32, value: u32) -> Result<()> {
        let old = self.raw(disk, cluster)?;
        self.set_raw(disk, cluster, value)?;
        self.account(old, value);
        Ok(())
    }

    pub fn set_free(&mut self, disk: &Disk, cluster: u32) -> Result<()> {
        self.pending.remove(&cluster);
        self.put(disk, cluster, 0)
    }

    pub fn set_end(&mut self, disk: &Disk, cluster: u32) -> Result<()> {
        self.pending.remove(&cluster);
        let end = self.end();
        self.put(disk, cluster, end)
    }

    pub fn set_next(&mut self, disk: &Disk, cluster: u32, next: u32) -> Result<()> {
        self.put(disk, cluster, next)?;
        self.pending.insert(cluster);
        Ok(())
    }

    /// Whether a commit has something to write.
    pub fn is_dirty(&self) -> bool {
        !self.dirty.is_empty()
    }

    /// Blocks waiting to be written.
    pub fn dirty_blocks(&self) -> usize {
        self.dirty.len()
    }

    /// Writes the changed sectors to every copy.
    fn write_sectors(&mut self, disk: &mut Disk) -> Result<()> {
        let sector = self.sector as usize;
        for &index in &self.dirty {
            let Some(block) = self.blocks.get(&index) else {
                continue;
            };
            for &copy in &self.copies {
                let mut start = 0;
                while start < block.data.len() {
                    if block.dirty & (1 << (start / sector)) == 0 {
                        start += sector;
                        continue;
                    }
                    let mut end = start + sector;
                    while end < block.data.len() && block.dirty & (1 << (end / sector)) != 0 {
                        end += sector;
                    }
                    let end = end.min(block.data.len());
                    disk.write(copy + index * BLOCK + start as u64, &block.data[start..end])?;
                    start = end;
                }
            }
        }
        for index in core::mem::take(&mut self.dirty) {
            if let Some(block) = self.blocks.get_mut(&index) {
                block.dirty = 0;
            }
        }
        Ok(())
    }

    /// First half of a commit: everything, with pending links shown as chain ends.
    pub fn write_unlinked(&mut self, disk: &mut Disk) -> Result<()> {
        let mut links = Vec::with_capacity(self.pending.len());
        let end = self.end();
        for c in core::mem::take(&mut self.pending) {
            links.push((c, self.raw(disk, c)?));
            self.set_raw(disk, c, end)?;
        }
        let result = self.write_sectors(disk);
        for (c, next) in links {
            self.set_raw(disk, c, next)?;
            self.pending.insert(c);
        }
        result
    }

    /// Writes all changes, including pending links. The caller has made sure
    /// that their targets are durable.
    pub fn write_all(&mut self, disk: &mut Disk) -> Result<()> {
        self.write_sectors(disk)?;
        self.pending.clear();
        Ok(())
    }

    /// Counts the free clusters when the number is not known.
    pub fn free_count(&mut self, disk: &Disk) -> Result<u32> {
        if let Some(free) = self.free {
            return Ok(free);
        }
        let mut free = 0;
        let width = match self.kind {
            FatType::Fat12 => 0,
            FatType::Fat16 => 2,
            FatType::Fat32 => 4,
        };
        let last = u64::from(self.clusters) + 2;
        if width == 0 {
            for c in 2..self.clusters + 2 {
                free += u32::from(self.raw(disk, c)? == 0);
            }
        } else {
            // Large reads, without pushing other blocks out of the cache.
            let mut chunk = vec![0; 16 * BLOCK as usize];
            let mut at = 0;
            while at < last * width {
                let n = (chunk.len() as u64).min(self.len - at) as usize;
                disk.read(self.copies[0] + at, &mut chunk[..n])?;
                for (&index, block) in self
                    .blocks
                    .range(at / BLOCK..(at + n as u64).div_ceil(BLOCK))
                {
                    let o = (index * BLOCK - at) as usize;
                    chunk[o..o + block.data.len()].copy_from_slice(&block.data);
                }
                for (i, e) in chunk[..n].chunks_exact(width as usize).enumerate() {
                    let c = at / width + i as u64;
                    let empty = if width == 2 {
                        e == [0, 0]
                    } else {
                        u32::from_le_bytes([e[0], e[1], e[2], e[3]]) & 0x0FFF_FFFF == 0
                    };
                    free += u32::from(c >= 2 && c < last && empty);
                }
                at += n as u64;
            }
        }
        self.free = Some(free);
        self.counted = true;
        self.info_stale = true;
        Ok(free)
    }

    /// Whether fewer than `want` clusters are free. A number from FSInfo may
    /// be wrong, so it is checked before it turns a request down.
    pub fn lacks(&mut self, disk: &Disk, want: u32) -> Result<bool> {
        if self.free_count(disk)? >= want {
            return Ok(false);
        }
        if !self.counted {
            self.free = None;
        }
        Ok(self.free_count(disk)? < want)
    }

    /// Looks for free clusters in a row: the first run of `want`, or the
    /// longest one seen when a good while passes without such a run.
    /// Returns the start and the length, at most `want`.
    pub fn find_free(&mut self, disk: &Disk, want: u32) -> Result<Option<(u32, u32)>> {
        const PATIENCE: u32 = 1 << 16;
        let total = self.clusters;
        let first = if self.next >= 2 && self.next - 2 < total {
            self.next - 2
        } else {
            0
        };
        let mut best: Option<(u32, u32)> = None;
        let mut run = 0;
        for step in 0..total {
            let i = (first + step) % total;
            // A run does not wrap from the last cluster to the first.
            if i == 0 {
                run = 0;
            }
            if self.raw(disk, i + 2)? == 0 {
                run += 1;
                if best.is_none_or(|(_, len)| run > len) {
                    best = Some((i + 2 + 1 - run, run));
                }
                if run >= want {
                    break;
                }
            } else {
                run = 0;
                if step > PATIENCE && best.is_some() {
                    break;
                }
            }
        }
        Ok(best)
    }
}
