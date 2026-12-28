//! Cached directory sectors. Writes go to the device at once, so that the
//! order of writes is the order the callers chose.

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::vec::Vec;

use fe_abi::Result;

use crate::disk::Disk;

/// Sectors kept in memory.
const SECTORS: usize = 1024;

pub(crate) struct Cache {
    size: usize,
    map: BTreeMap<u64, Box<[u8]>>,
    order: VecDeque<u64>,
}

impl Cache {
    pub fn new(sector_size: u32) -> Cache {
        Cache {
            size: sector_size as usize,
            map: BTreeMap::new(),
            order: VecDeque::new(),
        }
    }

    fn keep(&mut self, sector: u64, data: &[u8]) {
        if self.map.insert(sector, data.into()).is_none() {
            self.order.push_back(sector);
        }
        while self.map.len() > SECTORS {
            match self.order.pop_front() {
                Some(old) => {
                    self.map.remove(&old);
                }
                None => break,
            }
        }
        // Forgotten sectors leave their numbers behind.
        if self.order.len() > 2 * SECTORS {
            self.order = self.map.keys().copied().collect::<Vec<_>>().into();
        }
    }

    /// Appends `count` sectors from `first` to `out`.
    pub fn read(&mut self, disk: &Disk, first: u64, count: u32, out: &mut Vec<u8>) -> Result<()> {
        let start = out.len();
        let range = first..first + u64::from(count);
        if range.clone().all(|s| self.map.contains_key(&s)) {
            for s in range {
                if let Some(data) = self.map.get(&s) {
                    out.extend_from_slice(data);
                }
            }
            return Ok(());
        }
        out.resize(start + count as usize * self.size, 0);
        disk.read(first * self.size as u64, &mut out[start..])?;
        for (i, data) in out[start..].chunks_exact(self.size).enumerate() {
            self.keep(first + i as u64, data);
        }
        Ok(())
    }

    /// Writes whole sectors through to the device.
    pub fn write(&mut self, disk: &mut Disk, first: u64, data: &[u8]) -> Result<()> {
        disk.write(first * self.size as u64, data)?;
        for (i, data) in data.chunks_exact(self.size).enumerate() {
            self.keep(first + i as u64, data);
        }
        Ok(())
    }

    /// Drops sectors that are about to be written without the cache.
    pub fn forget(&mut self, first: u64, count: u64) {
        while let Some((&s, _)) = self.map.range(first..first + count).next() {
            self.map.remove(&s);
        }
    }
}
