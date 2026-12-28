//! Contents of regular files. Whole blocks move between the device and the
//! caller in runs, only partial blocks pass through the cache.
//!
//! Bytes of the last block that lie past the end of a file are kept zero, or
//! are zeroed before the file grows over them.

use alloc::vec::Vec;
use fe_abi::{Errno, Result};

use crate::blockmap::Alloc;
use crate::layout::*;
use crate::volume::Volume;

/// Most bytes in one device transfer, and per step of a large write.
const MAX_RUN: usize = 1 << 20;

impl Volume {
    /// Reads from a file, up to its end. Holes read as zeros.
    pub(crate) fn read_data(&mut self, inode: &Inode, off: u64, buf: &mut [u8]) -> Result<usize> {
        let bs = self.geo.block_size as u64;
        let end = inode.size.min(off.saturating_add(buf.len() as u64));
        if off >= end {
            return Ok(0);
        }
        let len = (end - off) as usize;
        let buf = &mut buf[..len];
        let mut done = 0;
        while done < len {
            let pos = off + done as u64;
            let lblk = pos / bs;
            let at = (pos % bs) as usize;
            let b = self.bmap(inode, lblk)?;
            let left = len - done;
            if at != 0 || left < bs as usize {
                let n = left.min(bs as usize - at);
                if b == 0 {
                    buf[done..done + n].fill(0);
                } else {
                    buf[done..done + n].copy_from_slice(&self.store.get(b)?[at..at + n]);
                }
                done += n;
                continue;
            }
            // Extend over blocks that follow each other on the disk.
            let max = (left.min(MAX_RUN) / bs as usize) as u32;
            let mut n = 1;
            while n < max {
                let next = self.bmap(inode, lblk + u64::from(n))?;
                let follows = if b == 0 { Some(0) } else { b.checked_add(n) };
                if Some(next) != follows {
                    break;
                }
                n += 1;
            }
            let bytes = n as usize * bs as usize;
            if b == 0 {
                buf[done..done + bytes].fill(0);
            } else {
                self.store.disk.read(b, &mut buf[done..done + bytes])?;
            }
            done += bytes;
        }
        Ok(len)
    }

    /// Zeroes the rest of the block that byte `size` lies in.
    fn zero_tail(&mut self, inode: &Inode, size: u64) -> Result<()> {
        let bs = self.geo.block_size as u64;
        if size.is_multiple_of(bs) {
            return Ok(());
        }
        let b = self.bmap(inode, size / bs)?;
        if b != 0 {
            let at = (size % bs) as usize;
            if self.store.get(b)?[at..].iter().any(|&c| c != 0) {
                self.store.get_mut(b)?[at..].fill(0);
                self.store.write_back(b)?;
            }
        }
        Ok(())
    }

    /// Where the blocks from `lblk` on would continue a file without a gap.
    pub(crate) fn goal_for(&mut self, ino: u32, inode: &Inode, lblk: u64) -> Result<u32> {
        if lblk > 0 {
            let before = self.bmap(inode, lblk - 1)?;
            if before != 0 {
                return Ok(before + 1);
            }
        }
        let g = self.group_of_inode(ino);
        let d = self.desc(g);
        Ok(d.inode_table + self.geo.inode_table_blocks)
    }

    /// Writes into a regular file and stores its inode. When the disk fills up
    /// part of the data may be written, the count says how much.
    pub(crate) fn write_data(
        &mut self,
        ino: u32,
        inode: &mut Inode,
        off: u64,
        data: &[u8],
    ) -> Result<usize> {
        if data.is_empty() {
            return Ok(0);
        }
        let bs = self.geo.block_size as u64;
        let max = self.geo.max_file_size();
        if off >= max {
            return Err(Errno::EFBIG);
        }
        let end = off.saturating_add(data.len() as u64).min(max);
        if end > i32::MAX as u64 {
            self.require_large_file()?;
        }
        let old_size = inode.size;
        if off > old_size && off / bs > old_size / bs {
            self.zero_tail(inode, old_size)?;
        }

        let batch = (MAX_RUN / bs as usize) as u64;
        let privileged = self.privileged(inode);
        let mut pos = off;
        let mut blocks: Vec<(u32, bool)> = Vec::new();
        let goal = self.goal_for(ino, inode, off / bs)?;
        let mut al = Alloc::new(goal, privileged, 0);
        while pos < end {
            let first = pos / bs;
            let last = ((end - 1) / bs).min(first + batch - 1);
            blocks.clear();
            let mut full = false;
            for lblk in first..=last {
                al.want = u32::try_from((end - 1) / bs - lblk + 1).unwrap_or(u32::MAX);
                match self.bmap_alloc(inode, &mut al, lblk) {
                    Ok(m) => blocks.push(m),
                    Err(Errno::ENOSPC) => {
                        full = true;
                        break;
                    }
                    Err(e) => return Err(e),
                }
            }
            let mapped = blocks.len();
            if mapped == 0 {
                break;
            }
            let stop = end.min((first + mapped as u64) * bs);

            let mut i = 0;
            while i < mapped {
                let (b, new) = blocks[i];
                let start = (first + i as u64) * bs;
                let from = pos.max(start);
                let to = stop.min(start + bs);
                let src = (from - off) as usize;
                if to - from == bs {
                    let mut n = 1;
                    while i + n < mapped
                        && b.checked_add(n as u32) == Some(blocks[i + n].0)
                        && stop >= start + (n as u64 + 1) * bs
                    {
                        n += 1;
                    }
                    self.store.discard_range(b, n as u32);
                    self.store
                        .disk
                        .write(b, &data[src..src + n * bs as usize])?;
                    i += n;
                    continue;
                }
                // A block that was just allocated, or lies past the old end,
                // holds nothing of this file.
                let fresh = new || start >= old_size;
                let block = if fresh {
                    self.store.zeroed(b)?
                } else {
                    self.store.get_mut(b)?
                };
                if !fresh && old_size < start + bs {
                    block[(old_size - start) as usize..].fill(0);
                }
                let at = (from - start) as usize;
                block[at..at + (to - from) as usize]
                    .copy_from_slice(&data[src..src + (to - from) as usize]);
                self.store.write_back(b)?;
                i += 1;
            }

            let grew = stop > inode.size;
            let allocated = al.allocated();
            inode.size = inode.size.max(stop);
            inode.mtime = self.now;
            inode.ctime = self.now;
            self.commit_mapping(&mut al)?;
            if grew || allocated {
                self.store_inode(ino, inode)?;
            } else {
                self.store_inode_lazy(ino, inode)?;
            }
            pos = stop;
            if full {
                break;
            }
        }
        if pos == off {
            return Err(Errno::ENOSPC);
        }
        Ok((pos - off) as usize)
    }

    /// Changes the size of a regular file and stores its inode.
    pub(crate) fn set_size(&mut self, ino: u32, inode: &mut Inode, size: u64) -> Result<()> {
        if size > self.geo.max_file_size() {
            return Err(Errno::EFBIG);
        }
        let old = inode.size;
        inode.mtime = self.now;
        inode.ctime = self.now;
        if size >= old {
            if size > i32::MAX as u64 {
                self.require_large_file()?;
            }
            if size > old {
                self.zero_tail(inode, old)?;
            }
            inode.size = size;
            return self.store_inode(ino, inode);
        }
        inode.size = size;
        self.shrink(ino, inode, size.div_ceil(self.geo.block_size as u64))?;
        self.zero_tail(inode, size)
    }
}
