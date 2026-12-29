//! Access to the device and a cache of metadata blocks.
//!
//! The first failed write or flush stops all further writes. The order of the
//! writes before it is then still what a later check relies on.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use fe_abi::{Errno, Result};
use fe_hal::BlockDevice;

pub(crate) struct Disk {
    dev: Arc<dyn BlockDevice>,
    sector: usize,
    bytes: u64,
    /// File system block size. 1024 until the superblock has been read.
    pub(crate) block_size: usize,
    /// Flush the device at points where the order of writes matters.
    pub(crate) barriers: bool,
    /// Nothing reaches the device. Changes stay in the cache.
    pub(crate) dry_run: bool,
    /// Something was written since the last flush.
    unflushed: bool,
    /// A write failed, nothing more is written.
    pub(crate) broken: bool,
}

impl Disk {
    pub(crate) fn new(dev: Arc<dyn BlockDevice>) -> Result<Disk> {
        let sector = dev.block_size();
        if !sector.is_power_of_two() || !(512..=65536).contains(&sector) {
            return Err(Errno::EINVAL);
        }
        let s = sector as u64;
        let bytes = dev
            .block_count()
            .checked_mul(s)
            .unwrap_or(u64::MAX - (u64::MAX % s));
        Ok(Disk {
            dev,
            sector,
            bytes,
            block_size: 1024,
            barriers: true,
            dry_run: false,
            unflushed: false,
            broken: false,
        })
    }

    pub(crate) fn bytes(&self) -> u64 {
        self.bytes
    }

    pub(crate) fn read_only(&self) -> bool {
        self.dev.read_only()
    }

    fn check_range(&self, off: u64, len: usize) -> Result<()> {
        match off.checked_add(len as u64) {
            Some(end) if end <= self.bytes => Ok(()),
            _ => Err(Errno::EIO),
        }
    }

    /// Reads at any byte position.
    pub(crate) fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<()> {
        self.check_range(off, buf.len())?;
        let s = self.sector as u64;
        if off.is_multiple_of(s) && buf.len().is_multiple_of(self.sector) {
            return Ok(self.dev.read_blocks(off / s, buf)?);
        }
        let start = off - off % s;
        let end = off
            .checked_add(buf.len() as u64)
            .and_then(|v| v.checked_next_multiple_of(s))
            .ok_or(Errno::EIO)?;
        let mut tmp = vec![0; (end - start) as usize];
        self.dev.read_blocks(start / s, &mut tmp)?;
        let skip = (off - start) as usize;
        buf.copy_from_slice(&tmp[skip..skip + buf.len()]);
        Ok(())
    }

    /// Writes at any byte position.
    pub(crate) fn write_at(&mut self, off: u64, buf: &[u8]) -> Result<()> {
        if self.dry_run {
            return Ok(());
        }
        if self.broken {
            return Err(Errno::EIO);
        }
        self.check_range(off, buf.len())?;
        let s = self.sector as u64;
        let done = if off.is_multiple_of(s) && buf.len().is_multiple_of(self.sector) {
            self.unflushed = true;
            self.dev.write_blocks(off / s, buf)
        } else {
            let start = off - off % s;
            let end = off
                .checked_add(buf.len() as u64)
                .and_then(|v| v.checked_next_multiple_of(s))
                .ok_or(Errno::EIO)?;
            let mut tmp = vec![0; (end - start) as usize];
            self.dev.read_blocks(start / s, &mut tmp)?;
            let skip = (off - start) as usize;
            tmp[skip..skip + buf.len()].copy_from_slice(buf);
            self.unflushed = true;
            self.dev.write_blocks(start / s, &tmp)
        };
        done.map_err(|e| {
            self.broken = true;
            Errno::from(e)
        })
    }

    /// Reads whole file system blocks starting at `block`.
    pub(crate) fn read(&self, block: u32, buf: &mut [u8]) -> Result<()> {
        self.read_at(u64::from(block) * self.block_size as u64, buf)
    }

    /// Writes whole file system blocks starting at `block`.
    pub(crate) fn write(&mut self, block: u32, buf: &[u8]) -> Result<()> {
        self.write_at(u64::from(block) * self.block_size as u64, buf)
    }

    /// Makes everything written so far durable.
    pub(crate) fn flush(&mut self) -> Result<()> {
        if self.dry_run {
            return Ok(());
        }
        if self.broken {
            return Err(Errno::EIO);
        }
        self.dev.flush().map_err(|e| {
            self.broken = true;
            Errno::from(e)
        })?;
        self.unflushed = false;
        Ok(())
    }

    /// Writes before this call reach the medium before writes after it.
    pub(crate) fn barrier(&mut self) -> Result<()> {
        if self.barriers && self.unflushed {
            self.flush()
        } else if self.broken {
            Err(Errno::EIO)
        } else {
            Ok(())
        }
    }
}

struct Entry {
    data: Vec<u8>,
    stamp: u64,
}

/// Disk plus a least recently used cache of blocks. Changed blocks stay in the
/// cache until `write_back` names them, so the caller decides the order.
pub(crate) struct Store {
    pub(crate) disk: Disk,
    map: BTreeMap<u32, Entry>,
    lru: BTreeMap<u64, u32>,
    dirty: BTreeSet<u32>,
    tick: u64,
    capacity: usize,
}

impl Store {
    pub(crate) fn new(disk: Disk, capacity: usize) -> Store {
        Store {
            disk,
            map: BTreeMap::new(),
            lru: BTreeMap::new(),
            dirty: BTreeSet::new(),
            tick: 0,
            capacity: capacity.max(16),
        }
    }

    fn evict(&mut self) {
        while self.map.len() >= self.capacity {
            let victim = if self.disk.dry_run {
                self.lru.iter().next()
            } else {
                self.lru.iter().find(|(_, b)| !self.dirty.contains(b))
            };
            let Some((&stamp, &block)) = victim else {
                return;
            };
            self.lru.remove(&stamp);
            self.map.remove(&block);
            if self.disk.dry_run {
                self.dirty.remove(&block);
            }
        }
    }

    fn entry(&mut self, block: u32, load: bool) -> Result<&mut Vec<u8>> {
        self.tick += 1;
        let tick = self.tick;
        if !self.map.contains_key(&block) {
            let mut data = vec![0; self.disk.block_size];
            if load {
                self.disk.read(block, &mut data)?;
            }
            self.evict();
            self.map.insert(block, Entry { data, stamp: 0 });
        }
        // The entry is present, it was looked up or inserted just above.
        let e = self.map.get_mut(&block).ok_or(Errno::EIO)?;
        self.lru.remove(&e.stamp);
        e.stamp = tick;
        self.lru.insert(tick, block);
        Ok(&mut e.data)
    }

    pub(crate) fn get(&mut self, block: u32) -> Result<&[u8]> {
        Ok(self.entry(block, true)?)
    }

    /// The block for changing. It counts as dirty from now on.
    pub(crate) fn get_mut(&mut self, block: u32) -> Result<&mut [u8]> {
        self.entry(block, true)?;
        self.dirty.insert(block);
        Ok(self.entry(block, true)?)
    }

    /// A block full of zeros whose old contents do not matter, marked dirty.
    pub(crate) fn zeroed(&mut self, block: u32) -> Result<&mut [u8]> {
        self.dirty.insert(block);
        let data = self.entry(block, false)?;
        data.fill(0);
        Ok(data)
    }

    pub(crate) fn write_back(&mut self, block: u32) -> Result<()> {
        if !self.dirty.contains(&block) {
            return Ok(());
        }
        if self.disk.dry_run {
            self.dirty.remove(&block);
            return Ok(());
        }
        let Some(e) = self.map.get(&block) else {
            return Ok(());
        };
        self.disk.write(block, &e.data)?;
        self.dirty.remove(&block);
        Ok(())
    }

    /// Forgets a block without writing it, for blocks that were freed or are
    /// about to be written around the cache.
    pub(crate) fn discard(&mut self, block: u32) {
        if let Some(e) = self.map.remove(&block) {
            self.lru.remove(&e.stamp);
        }
        self.dirty.remove(&block);
    }

    pub(crate) fn discard_range(&mut self, start: u32, count: u32) {
        let inside: Vec<u32> = self
            .map
            .range(start..start.saturating_add(count))
            .map(|(&b, _)| b)
            .collect();
        inside.into_iter().for_each(|b| self.discard(b));
    }

    pub(crate) fn has_dirty(&self) -> bool {
        !self.dirty.is_empty() && !self.disk.dry_run
    }

    pub(crate) fn flush_dirty(&mut self) -> Result<()> {
        let all: Vec<u32> = self.dirty.iter().copied().collect();
        all.into_iter().try_for_each(|b| self.write_back(b))
    }
}
