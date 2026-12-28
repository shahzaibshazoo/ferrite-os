//! Storage devices.

use fe_abi::Errno;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BlockError {
    /// The device reported an error or stopped answering.
    Io,
    /// Block number past the end, or the buffer is not a whole number of blocks.
    OutOfRange,
    ReadOnly,
    /// The device was removed.
    Gone,
}

impl From<BlockError> for Errno {
    fn from(e: BlockError) -> Errno {
        match e {
            BlockError::Io => Errno::EIO,
            BlockError::OutOfRange => Errno::EINVAL,
            BlockError::ReadOnly => Errno::EROFS,
            BlockError::Gone => Errno::ENODEV,
        }
    }
}

/// A device made of equally sized blocks. Calls block until the work is done.
pub trait BlockDevice: Send + Sync {
    fn block_size(&self) -> usize {
        512
    }
    fn block_count(&self) -> u64;
    /// `buf` must be a multiple of the block size.
    fn read_blocks(&self, lba: u64, buf: &mut [u8]) -> Result<(), BlockError>;
    fn write_blocks(&self, lba: u64, buf: &[u8]) -> Result<(), BlockError>;
    /// Returns once everything written so far would survive a power cut.
    fn flush(&self) -> Result<(), BlockError>;
    fn read_only(&self) -> bool {
        false
    }
}
