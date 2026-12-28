//! Byte level access to a block device.

use alloc::sync::Arc;
use alloc::vec;

use fe_abi::{Errno, Result};
use fe_hal::BlockDevice;

/// Largest single request handed to a device.
const MAX_REQUEST: usize = 1 << 20;

pub(crate) struct Disk {
    dev: Arc<dyn BlockDevice>,
    block: usize,
    bytes: u64,
    /// Set after a failed write. Memory and disk may disagree from then on,
    /// so nothing more is written.
    pub broken: bool,
    /// Writes since the last flush.
    unflushed: bool,
}

/// The block size of a device and its size in bytes, checked.
pub(crate) fn dimensions(dev: &dyn BlockDevice) -> Result<(usize, u64)> {
    let block = dev.block_size();
    if !block.is_power_of_two() || !(512..=65536).contains(&block) {
        return Err(Errno::EINVAL);
    }
    let bytes = dev
        .block_count()
        .checked_mul(block as u64)
        .ok_or(Errno::EINVAL)?;
    Ok((block, bytes))
}

impl Disk {
    pub fn new(dev: Arc<dyn BlockDevice>) -> Result<Disk> {
        let (block, bytes) = dimensions(dev.as_ref())?;
        Ok(Disk {
            dev,
            block,
            bytes,
            broken: false,
            unflushed: false,
        })
    }

    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    pub fn device_read_only(&self) -> bool {
        self.dev.read_only()
    }

    fn check(&self, offset: u64, len: usize) -> Result<()> {
        match offset.checked_add(len as u64) {
            Some(end) if end <= self.bytes => Ok(()),
            _ => Err(Errno::EIO),
        }
    }

    pub fn read(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        self.check(offset, buf.len())?;
        let block = self.block as u64;
        let mut lba = offset / block;
        let mut head = (offset % block) as usize;
        let mut buf = buf;
        let mut bounce = None;
        while !buf.is_empty() {
            let n = if head == 0 && buf.len() >= self.block {
                let n = buf.len().min(MAX_REQUEST) / self.block * self.block;
                self.dev.read_blocks(lba, &mut buf[..n])?;
                lba += (n / self.block) as u64;
                n
            } else {
                let tmp = bounce.get_or_insert_with(|| vec![0u8; self.block]);
                self.dev.read_blocks(lba, tmp)?;
                let n = buf.len().min(self.block - head);
                buf[..n].copy_from_slice(&tmp[head..head + n]);
                head = 0;
                lba += 1;
                n
            };
            buf = &mut buf[n..];
        }
        Ok(())
    }

    pub fn write(&mut self, offset: u64, data: &[u8]) -> Result<()> {
        if self.broken {
            return Err(Errno::EROFS);
        }
        self.check(offset, data.len())?;
        self.unflushed = true;
        let result = self.write_inner(offset, data);
        if result.is_err() {
            self.broken = true;
        }
        result
    }

    fn write_inner(&self, offset: u64, data: &[u8]) -> Result<()> {
        let block = self.block as u64;
        let mut lba = offset / block;
        let mut head = (offset % block) as usize;
        let mut data = data;
        let mut bounce = None;
        while !data.is_empty() {
            let n = if head == 0 && data.len() >= self.block {
                let n = data.len().min(MAX_REQUEST) / self.block * self.block;
                self.dev.write_blocks(lba, &data[..n])?;
                lba += (n / self.block) as u64;
                n
            } else {
                let tmp = bounce.get_or_insert_with(|| vec![0u8; self.block]);
                self.dev.read_blocks(lba, tmp)?;
                let n = data.len().min(self.block - head);
                tmp[head..head + n].copy_from_slice(&data[..n]);
                self.dev.write_blocks(lba, tmp)?;
                head = 0;
                lba += 1;
                n
            };
            data = &data[n..];
        }
        Ok(())
    }

    /// Writes `len` zero bytes.
    pub fn zero(&mut self, offset: u64, len: u64) -> Result<()> {
        let zeros = vec![0u8; len.min(64 * 1024) as usize];
        let mut done = 0;
        while done < len {
            let n = (len - done).min(zeros.len() as u64);
            self.write(offset + done, &zeros[..n as usize])?;
            done += n;
        }
        Ok(())
    }

    /// Makes everything written so far durable. Does nothing when nothing was written.
    pub fn flush(&mut self) -> Result<()> {
        if self.broken {
            return Err(Errno::EIO);
        }
        if self.unflushed {
            if let Err(e) = self.dev.flush() {
                self.broken = true;
                return Err(e.into());
            }
            self.unflushed = false;
        }
        Ok(())
    }
}
