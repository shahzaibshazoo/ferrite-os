//! Telling what a partition holds from its content.

use alloc::vec;

use fe_abi::{Errno, Result};
use fe_hal::BlockDevice;

use crate::bpb::{FatType, Geometry};
use crate::bytes::{u16le, u32le};
use crate::disk::dimensions;

/// Enough for every signature, the last is at the end of a 64 KiB page.
const HEAD: u64 = 64 * 1024;

/// What was found on a partition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Content {
    Fat12,
    Fat16,
    Fat32,
    Ext2,
    Ext3,
    Ext4,
    ExFat,
    Ntfs,
    Swap,
    Unknown,
}

impl Content {
    /// The usual short name, as a mount table shows it.
    pub fn name(self) -> &'static str {
        match self {
            Content::Fat12 => "fat12",
            Content::Fat16 => "fat16",
            Content::Fat32 => "fat32",
            Content::Ext2 => "ext2",
            Content::Ext3 => "ext3",
            Content::Ext4 => "ext4",
            Content::ExFat => "exfat",
            Content::Ntfs => "ntfs",
            Content::Swap => "swap",
            Content::Unknown => "unknown",
        }
    }

    /// Whether [`crate::Fat`] can mount it.
    pub fn is_fat(self) -> bool {
        matches!(self, Content::Fat12 | Content::Fat16 | Content::Fat32)
    }
}

/// Whether this is the first sector of a file system rather than of a disk.
pub(crate) fn is_boot_sector(s: &[u8]) -> bool {
    Geometry::parse(s).is_some()
        || (s.len() >= 512
            && s[510..512] == [0x55, 0xAA]
            && (&s[3..11] == b"EXFAT   " || &s[3..11] == b"NTFS    "))
}

fn ext(head: &[u8]) -> Option<Content> {
    const HAS_JOURNAL: u32 = 0x4;
    // Extents, 64 bit, mount protection, flexible groups, inline data.
    const EXT4_INCOMPAT: u32 = 0x40 | 0x80 | 0x100 | 0x200 | 0x8000;
    // Huge files, group checksums, many links, large inodes, metadata checksums.
    const EXT4_RO: u32 = 0x8 | 0x10 | 0x20 | 0x40 | 0x400;
    const JOURNAL_DEVICE: u32 = 0x8;
    let sb = head.get(1024..2048)?;
    let sound = u16le(sb, 56) == 0xEF53
        && u32le(sb, 0) != 0
        && u32le(sb, 4) != 0
        && u32le(sb, 24) <= 6
        && u32le(sb, 76) <= 1;
    let (compat, incompat, ro) = (u32le(sb, 92), u32le(sb, 96), u32le(sb, 100));
    if !sound || incompat & JOURNAL_DEVICE != 0 {
        return None;
    }
    Some(if incompat & EXT4_INCOMPAT != 0 || ro & EXT4_RO != 0 {
        Content::Ext4
    } else if compat & HAS_JOURNAL != 0 {
        Content::Ext3
    } else {
        Content::Ext2
    })
}

fn swap(head: &[u8]) -> bool {
    [4096, 8192, 16384, 65536].into_iter().any(|page| {
        head.get(page - 10..page)
            .is_some_and(|m| m == b"SWAPSPACE2" || m == b"SWAP-SPACE")
    })
}

/// Looks at the partition of `blocks` blocks from block `start` of `dev`.
/// For a whole device pass 0 and its block count.
pub fn detect(dev: &dyn BlockDevice, start: u64, blocks: u64) -> Result<Content> {
    let (block, _) = dimensions(dev)?;
    if start
        .checked_add(blocks)
        .is_none_or(|end| end > dev.block_count())
    {
        return Err(Errno::EINVAL);
    }
    let size = blocks * block as u64;
    let want = (HEAD / block as u64).max(1).min(blocks);
    let mut head = vec![0; want as usize * block];
    if head.len() < 512 {
        return Ok(Content::Unknown);
    }
    dev.read_blocks(start, &mut head)?;
    let signed = head[510..512] == [0x55, 0xAA];
    Ok(if signed && &head[3..11] == b"EXFAT   " {
        Content::ExFat
    } else if signed && &head[3..11] == b"NTFS    " {
        Content::Ntfs
    } else if let Some(found) = ext(&head) {
        // Before FAT: making ext2 leaves an old boot sector in place.
        found
    } else if swap(&head) {
        Content::Swap
    } else {
        match Geometry::parse(&head) {
            Some(g) if g.sector_offset(g.total_sectors) <= size => match g.fat_type {
                FatType::Fat12 => Content::Fat12,
                FatType::Fat16 => Content::Fat16,
                FatType::Fat32 => Content::Fat32,
            },
            _ => Content::Unknown,
        }
    })
}
