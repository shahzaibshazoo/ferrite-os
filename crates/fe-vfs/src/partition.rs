//! A part of a block device.

use alloc::sync::Arc;
use fe_hal::{BlockDevice, BlockError};

/// A range of another device as a device of its own. Nothing outside the
/// range can be reached through it.
///
/// Put a [`crate::BlockCache`] on the whole disk and the partitions on top of
/// the cache. Two caches over the same blocks would not see each other's writes.
pub struct Partition {
    device: Arc<dyn BlockDevice>,
    start: u64,
    count: u64,
}

impl Partition {
    /// `count` blocks from block `start`, in the block size of the device.
    /// OutOfRange when that does not fit, for example with a damaged partition table.
    pub fn new(
        device: Arc<dyn BlockDevice>,
        start: u64,
        count: u64,
    ) -> Result<Partition, BlockError> {
        if start
            .checked_add(count)
            .is_none_or(|end| end > device.block_count())
        {
            return Err(BlockError::OutOfRange);
        }
        Ok(Partition {
            device,
            start,
            count,
        })
    }

    /// The block of the device for a request of `len` bytes at `lba`.
    fn translate(&self, lba: u64, len: usize) -> Result<u64, BlockError> {
        let size = self.device.block_size();
        // The size comes from the device and could be anything.
        if size == 0 || !len.is_multiple_of(size) {
            return Err(BlockError::OutOfRange);
        }
        if lba
            .checked_add((len / size) as u64)
            .is_none_or(|end| end > self.count)
        {
            return Err(BlockError::OutOfRange);
        }
        Ok(self.start + lba)
    }
}

impl BlockDevice for Partition {
    fn block_size(&self) -> usize {
        self.device.block_size()
    }

    fn block_count(&self) -> u64 {
        self.count
    }

    fn read_blocks(&self, lba: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        let at = self.translate(lba, buf.len())?;
        self.device.read_blocks(at, buf)
    }

    fn write_blocks(&self, lba: u64, buf: &[u8]) -> Result<(), BlockError> {
        let at = self.translate(lba, buf.len())?;
        self.device.write_blocks(at, buf)
    }

    fn flush(&self) -> Result<(), BlockError> {
        self.device.flush()
    }

    fn read_only(&self) -> bool {
        self.device.read_only()
    }
}
