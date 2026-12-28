//! MBR and GPT partition tables.
//!
//! All positions and sizes are in blocks of the device.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt;

use fe_abi::{Errno, Result};
use fe_hal::BlockDevice;

use crate::bytes::{put32, u32le, u64le};
use crate::disk::dimensions;
use crate::probe::is_boot_sector;

/// Partitions should start on a multiple of this many bytes.
pub const ALIGNMENT: u64 = 4 << 20;

/// Well known MBR partition types.
pub mod mbr_type {
    pub const EXTENDED: u8 = 0x05;
    pub const NTFS: u8 = 0x07;
    pub const FAT32: u8 = 0x0B;
    /// FAT32 addressed by block number, what the Raspberry Pi boots from.
    pub const FAT32_LBA: u8 = 0x0C;
    pub const FAT16_LBA: u8 = 0x0E;
    pub const EXTENDED_LBA: u8 = 0x0F;
    pub const LINUX_SWAP: u8 = 0x82;
    pub const LINUX: u8 = 0x83;
    pub const LINUX_EXTENDED: u8 = 0x85;
    pub const GPT_PROTECTIVE: u8 = 0xEE;
    pub const EFI: u8 = 0xEF;
}

/// Logical partitions followed in one extended partition.
const MAX_LOGICAL: u32 = 128;
/// Largest GPT entry array read.
const MAX_ENTRY_BYTES: u64 = 1 << 20;
const GPT_SIGNATURE: &[u8; 8] = b"EFI PART";

/// A GUID in the byte order of GPT.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Guid(pub [u8; 16]);

impl fmt::Display for Guid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The first three groups are little endian.
        for i in [3, 2, 1, 0, 5, 4, 7, 6, 8, 9, 10, 11, 12, 13, 14, 15] {
            if matches!(i, 5 | 7 | 8 | 10) {
                f.write_str("-")?;
            }
            write!(f, "{:02X}", self.0[i])?;
        }
        Ok(())
    }
}

/// The type of a partition.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Mbr(u8),
    Gpt(Guid),
}

impl Kind {
    /// Whether this partition only contains logical partitions.
    pub fn is_extended(self) -> bool {
        use mbr_type::*;
        matches!(self, Kind::Mbr(EXTENDED | EXTENDED_LBA | LINUX_EXTENDED))
    }

    /// A description for lists.
    pub fn describe(self) -> &'static str {
        use mbr_type::*;
        match self {
            Kind::Mbr(EXTENDED | EXTENDED_LBA | LINUX_EXTENDED) => "Extended",
            Kind::Mbr(0x01) => "FAT12",
            Kind::Mbr(0x04 | 0x06 | FAT16_LBA) => "FAT16",
            Kind::Mbr(FAT32 | FAT32_LBA) => "FAT32",
            Kind::Mbr(NTFS) => "NTFS or exFAT",
            Kind::Mbr(LINUX_SWAP) => "Linux swap",
            Kind::Mbr(LINUX) => "Linux",
            Kind::Mbr(EFI) => "EFI system",
            Kind::Mbr(_) => "Unknown",
            // The first four bytes tell the common types apart.
            Kind::Gpt(Guid(g)) => match [g[0], g[1], g[2], g[3]] {
                [0x28, 0x73, 0x2A, 0xC1] => "EFI system",
                [0xA2, 0xA0, 0xD0, 0xEB] => "Basic data",
                [0x16, 0xE3, 0xC9, 0xE3] => "Microsoft reserved",
                [0xAF, 0x3D, 0xC6, 0x0F] => "Linux",
                [0x6D, 0xFD, 0x57, 0x06] => "Linux swap",
                [0x48, 0x61, 0x68, 0x21] => "BIOS boot",
                _ => "Unknown",
            },
        }
    }
}

/// One partition.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Entry {
    /// As Linux numbers it: the slot in the table, logical partitions from 5.
    pub number: u32,
    pub start: u64,
    pub blocks: u64,
    pub kind: Kind,
    /// The name stored in a GPT, empty for MBR.
    pub name: String,
    /// The active flag of an MBR.
    pub bootable: bool,
    /// The unique identifier in a GPT.
    pub id: Option<Guid>,
}

/// Which kind of table a disk has.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scheme {
    /// No table. The disk may hold one file system without partitions.
    None,
    Mbr {
        signature: u32,
    },
    Gpt {
        disk: Guid,
    },
}

/// The partition table of a disk.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Table {
    pub scheme: Scheme,
    /// The partitions that passed the checks.
    pub entries: Vec<Entry>,
    /// What was wrong. Partitions that are out of range or overlap an earlier
    /// one are left out of `entries` and reported here.
    pub problems: Vec<&'static str>,
}

fn read_block(dev: &dyn BlockDevice, block: usize, lba: u64) -> Result<Vec<u8>> {
    let mut data = vec![0; block];
    dev.read_blocks(lba, &mut data)?;
    Ok(data)
}

/// Adds `entry` when it lies in `range` and overlaps nothing before it.
fn admit(table: &mut Table, entry: Entry, range: (u64, u64)) {
    let inside = entry.blocks != 0
        && entry.start >= range.0
        && entry
            .start
            .checked_add(entry.blocks)
            .is_some_and(|end| end <= range.1);
    if !inside {
        table.problems.push("partition outside its range");
        return;
    }
    let overlap = table.entries.iter().any(|e| {
        // Logical partitions lie inside their container.
        let container = e.kind.is_extended() && entry.number > 4;
        !container && entry.start < e.start + e.blocks && e.start < entry.start + entry.blocks
    });
    if overlap {
        table.problems.push("partitions overlap");
    } else {
        table.entries.push(entry);
    }
}

struct MbrSlot {
    status: u8,
    kind: u8,
    start: u64,
    blocks: u64,
}

fn mbr_slot(sector: &[u8], i: usize) -> MbrSlot {
    let e = &sector[446 + i * 16..462 + i * 16];
    MbrSlot {
        status: e[0],
        kind: e[4],
        start: u64::from(u32le(e, 8)),
        blocks: u64::from(u32le(e, 12)),
    }
}

fn signed(sector: &[u8]) -> bool {
    sector[510..512] == [0x55, 0xAA]
}

fn mbr_entry(number: u32, start: u64, s: &MbrSlot) -> Entry {
    Entry {
        number,
        start,
        blocks: s.blocks,
        kind: Kind::Mbr(s.kind),
        name: String::new(),
        bootable: s.status == 0x80,
        id: None,
    }
}

/// Follows the chain of extended boot records in the container `outer`.
fn logical(dev: &dyn BlockDevice, block: usize, table: &mut Table, outer: &Entry) -> Result<()> {
    let range = (outer.start, outer.start + outer.blocks);
    let mut at = outer.start;
    let mut number = 5;
    for _ in 0..MAX_LOGICAL {
        let sector = read_block(dev, block, at)?;
        if !signed(&sector) {
            table.problems.push("damaged extended partition");
            return Ok(());
        }
        let first = mbr_slot(&sector, 0);
        if first.kind != 0 && first.blocks != 0 {
            let entry = mbr_entry(number, at + first.start, &first);
            admit(table, entry, (at + 1, range.1));
            number += 1;
        }
        let link = mbr_slot(&sector, 1);
        if !Kind::Mbr(link.kind).is_extended() || link.start == 0 {
            return Ok(());
        }
        let next = outer.start + link.start;
        // Records only ever lie further on, which also rules out loops.
        if next <= at || next >= range.1 {
            table.problems.push("damaged extended partition");
            return Ok(());
        }
        at = next;
    }
    table.problems.push("too many logical partitions");
    Ok(())
}

fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0u32, |crc, &b| {
        (0..8).fold(crc ^ u32::from(b), |c, _| {
            (c >> 1) ^ (0xEDB8_8320 & (c & 1).wrapping_neg())
        })
    })
}

struct Gpt {
    disk: Guid,
    first_usable: u64,
    last_usable: u64,
    other: u64,
    entry_size: usize,
    entries: Vec<u8>,
}

/// Reads and checks the header at `lba` and its entries.
fn gpt_at(dev: &dyn BlockDevice, block: usize, lba: u64) -> Result<Option<Gpt>> {
    let blocks = dev.block_count();
    if lba >= blocks {
        return Ok(None);
    }
    let mut header = read_block(dev, block, lba)?;
    let size = u32le(&header, 12) as usize;
    if &header[..8] != GPT_SIGNATURE || u32le(&header, 8) != 0x0001_0000 {
        return Ok(None);
    }
    if !(92..=block).contains(&size) {
        return Ok(None);
    }
    let sum = u32le(&header, 16);
    put32(&mut header, 16, 0);
    if crc32(&header[..size]) != sum || u64le(&header, 24) != lba {
        return Ok(None);
    }
    let first_usable = u64le(&header, 40);
    let last_usable = u64le(&header, 48);
    let array = u64le(&header, 72);
    let count = u32le(&header, 80);
    let entry_size = u32le(&header, 84);
    let bytes = u64::from(count) * u64::from(entry_size);
    if !(128..=4096).contains(&entry_size)
        || !entry_size.is_multiple_of(128)
        || bytes > MAX_ENTRY_BYTES
        || first_usable > last_usable
        || last_usable >= blocks
        || array < 2
        || array
            .checked_add(bytes.div_ceil(block as u64))
            .is_none_or(|end| end > blocks)
    {
        return Ok(None);
    }
    let mut entries = vec![0; (bytes as usize).next_multiple_of(block)];
    dev.read_blocks(array, &mut entries)?;
    entries.truncate(bytes as usize);
    if crc32(&entries) != u32le(&header, 88) {
        return Ok(None);
    }
    let mut disk = [0; 16];
    disk.copy_from_slice(&header[56..72]);
    Ok(Some(Gpt {
        disk: Guid(disk),
        first_usable,
        last_usable,
        other: u64le(&header, 32),
        entry_size: entry_size as usize,
        entries,
    }))
}

fn gpt(dev: &dyn BlockDevice, block: usize) -> Result<Table> {
    let last = dev.block_count().saturating_sub(1);
    let primary = gpt_at(dev, block, 1)?;
    // On a disk that was copied to a larger one the backup is not at the end.
    let other = primary.as_ref().map_or(last, |g| g.other);
    let backup = gpt_at(dev, block, other)?;
    let mut problems = Vec::new();
    if primary.is_none() {
        problems.push("the primary GPT is damaged, using the backup");
    } else if backup.is_none() {
        problems.push("the backup GPT is damaged");
    }
    let gpt = primary.or(backup).ok_or(Errno::EINVAL)?;
    let mut table = Table {
        scheme: Scheme::Gpt { disk: gpt.disk },
        entries: Vec::new(),
        problems,
    };
    let range = (gpt.first_usable, gpt.last_usable + 1);
    for (i, e) in gpt.entries.chunks_exact(gpt.entry_size).enumerate() {
        let (mut kind, mut id) = ([0; 16], [0; 16]);
        kind.copy_from_slice(&e[..16]);
        id.copy_from_slice(&e[16..32]);
        if kind == [0; 16] {
            continue;
        }
        let (start, end) = (u64le(e, 32), u64le(e, 40));
        let units: Vec<u16> = e[56..128]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .take_while(|&u| u != 0)
            .collect();
        let entry = Entry {
            number: i as u32 + 1,
            start,
            blocks: end.checked_sub(start).map_or(0, |n| n.saturating_add(1)),
            kind: Kind::Gpt(Guid(kind)),
            name: String::from_utf16_lossy(&units),
            bootable: false,
            id: Some(Guid(id)),
        };
        admit(&mut table, entry, range);
    }
    Ok(table)
}

/// Reads the partition table of `dev`.
///
/// A disk without one, such as a stick formatted as a whole, gives
/// [`Scheme::None`]. `EINVAL` when the disk says it has a GPT and both copies
/// are damaged.
pub fn read_table(dev: &dyn BlockDevice) -> Result<Table> {
    let (block, _) = dimensions(dev)?;
    let blocks = dev.block_count();
    let mut table = Table {
        scheme: Scheme::None,
        entries: Vec::new(),
        problems: Vec::new(),
    };
    if blocks == 0 {
        return Ok(table);
    }
    let sector = read_block(dev, block, 0)?;
    let slots: Vec<MbrSlot> = (0..4).map(|i| mbr_slot(&sector, i)).collect();
    if !signed(&sector) || is_boot_sector(&sector) || slots.iter().any(|s| s.status & 0x7F != 0) {
        return Ok(table);
    }
    if slots.iter().any(|s| s.kind == mbr_type::GPT_PROTECTIVE) {
        return gpt(dev, block);
    }
    table.scheme = Scheme::Mbr {
        signature: u32le(&sector, 440),
    };
    for (i, s) in slots.iter().enumerate() {
        if s.kind != 0 && s.blocks != 0 {
            let entry = mbr_entry(i as u32 + 1, s.start, s);
            admit(&mut table, entry, (1, blocks));
        }
    }
    let outer = table.entries.iter().find(|e| e.kind.is_extended()).cloned();
    if let Some(outer) = outer {
        logical(dev, block, &mut table, &outer)?;
    }
    Ok(table)
}

/// A primary partition to be written.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct MbrPartition {
    pub bootable: bool,
    /// See [`mbr_type`].
    pub kind: u8,
    pub start: u64,
    pub blocks: u64,
}

/// Cylinder, head and sector of a block for the old fields of an MBR.
fn chs(lba: u64) -> [u8; 3] {
    let (cylinder, head, sector) = (lba / (255 * 63), lba / 63 % 255, lba % 63 + 1);
    if cylinder > 1023 {
        return [0xFE, 0xFF, 0xFF];
    }
    [
        head as u8,
        sector as u8 | ((cylinder >> 2) & 0xC0) as u8,
        cylinder as u8,
    ]
}

/// Writes an MBR with up to four primary partitions, replacing any table.
///
/// Boot code and the disk signature are kept, unless the first block was the
/// start of a file system, whose code is cleared. `signature` replaces the disk
/// signature. Headers of an old GPT are erased. `EINVAL` when the partitions
/// overlap, do not fit the disk or the format, or are of an extended type.
pub fn write_mbr(
    dev: &dyn BlockDevice,
    partitions: &[MbrPartition],
    signature: Option<u32>,
) -> Result<()> {
    let (block, _) = dimensions(dev)?;
    let blocks = dev.block_count();
    if partitions.len() > 4 || blocks == 0 {
        return Err(Errno::EINVAL);
    }
    for (i, p) in partitions.iter().enumerate() {
        let end = p.start.checked_add(p.blocks).ok_or(Errno::EINVAL)?;
        let fits = p.start >= 1
            && p.blocks >= 1
            && end <= blocks
            && u32::try_from(p.start).is_ok()
            && u32::try_from(p.blocks).is_ok();
        let overlaps = partitions[..i]
            .iter()
            .any(|q| p.start < q.start + q.blocks && q.start < end);
        if !fits || overlaps || p.kind == 0 || Kind::Mbr(p.kind).is_extended() {
            return Err(Errno::EINVAL);
        }
    }
    let mut sector = read_block(dev, block, 0)?;
    if is_boot_sector(&sector) {
        sector[..446].fill(0);
    }
    if let Some(s) = signature {
        put32(&mut sector, 440, s);
    }
    sector[446..510].fill(0);
    for (i, p) in partitions.iter().enumerate() {
        let e = &mut sector[446 + i * 16..462 + i * 16];
        e[0] = if p.bootable { 0x80 } else { 0 };
        e[1..4].copy_from_slice(&chs(p.start));
        e[4] = p.kind;
        e[5..8].copy_from_slice(&chs(p.start + p.blocks - 1));
        put32(e, 8, p.start as u32);
        put32(e, 12, p.blocks as u32);
    }
    sector[510..512].copy_from_slice(&[0x55, 0xAA]);
    dev.write_blocks(0, &sector)?;
    for lba in [1, blocks - 1] {
        if lba != 0 && lba < blocks && read_block(dev, block, lba)?.starts_with(GPT_SIGNATURE) {
            dev.write_blocks(lba, &vec![0; block])?;
        }
    }
    dev.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_of_the_check_string() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn guids_read_as_usual() {
        let efi = Guid([
            0x28, 0x73, 0x2A, 0xC1, 0x1F, 0xF8, 0xD2, 0x11, 0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E,
            0xC9, 0x3B,
        ]);
        assert_eq!(
            alloc::format!("{efi}"),
            "C12A7328-F81F-11D2-BA4B-00A0C93EC93B"
        );
        assert_eq!(Kind::Gpt(efi).describe(), "EFI system");
    }
}
