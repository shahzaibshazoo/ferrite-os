//! Creating a FAT32 or FAT16 volume.

use alloc::sync::Arc;
use alloc::vec;

use fe_abi::{Errno, Result};
use fe_hal::BlockDevice;

use crate::bpb::FatType;
use crate::bytes::{put16, put32};
use crate::disk::Disk;
use crate::entry::ATTR_VOLUME;
use crate::name;

/// Volumes from this size on get FAT32 unless asked otherwise.
const FAT32_FROM: u64 = 64 << 20;
const GIB: u64 = 1 << 30;
const MEDIA: u8 = 0xF8;
const FATS: u64 = 2;
/// Root directory entries of FAT16.
const ROOT_ENTRIES: u64 = 512;
const FAT32_RESERVED: u64 = 32;
const FSINFO: u64 = 1;
const BACKUP: u64 = 6;

/// How to create a volume.
#[derive(Clone, Copy, Debug, Default)]
pub struct MkfsOptions<'a> {
    /// Up to 11 characters that a short name may hold, or spaces. Stored in
    /// upper case. Empty for none.
    pub label: &'a str,
    /// Serial number. The caller picks one, a time or a random number.
    pub volume_id: u32,
    /// FAT32 from 64 MiB and FAT16 below when not given. FAT12 is not created.
    pub fat_type: Option<FatType>,
    /// A power of two up to 128. Chosen from the size when not given.
    pub sectors_per_cluster: Option<u32>,
    /// Block of the disk where the partition starts, 0 for a whole disk.
    pub hidden_sectors: u32,
}

#[derive(Clone, Copy, Debug)]
struct Layout {
    fat_type: FatType,
    sector: u64,
    total: u64,
    spc: u64,
    reserved: u64,
    fat_sectors: u64,
    clusters: u64,
}

impl Layout {
    fn root_sectors(&self) -> u64 {
        match self.fat_type {
            FatType::Fat32 => 0,
            _ => (ROOT_ENTRIES * 32).div_ceil(self.sector),
        }
    }

    /// Finds the table size for a cluster size. `least` reserved sectors at
    /// least, with the data area starting on a multiple of `align`.
    fn solve(fat_type: FatType, sector: u64, total: u64, spc: u64, align: u64) -> Option<Layout> {
        let (least, width) = match fat_type {
            FatType::Fat32 => (FAT32_RESERVED, 4),
            _ => (1, 2),
        };
        let mut l = Layout {
            fat_type,
            sector,
            total,
            spc,
            reserved: least,
            fat_sectors: 1,
            clusters: 0,
        };
        loop {
            let before = FATS * l.fat_sectors + l.root_sectors();
            let data = (least + before).next_multiple_of(align);
            l.reserved = data - before;
            l.clusters = total.checked_sub(data)? / spc;
            let need = ((l.clusters + 2) * width).div_ceil(sector);
            // A larger table only takes clusters away, so this settles.
            if need <= l.fat_sectors {
                return Some(l);
            }
            l.fat_sectors = need;
        }
    }
}

fn plan(sector: u64, total: u64, options: &MkfsOptions) -> Result<Layout> {
    let bytes = total * sector;
    let fat_type = options.fat_type.unwrap_or(if bytes >= FAT32_FROM {
        FatType::Fat32
    } else {
        FatType::Fat16
    });
    let spc = match options.sectors_per_cluster {
        Some(n) if n.is_power_of_two() && n <= 128 => Some(u64::from(n)),
        Some(_) => return Err(Errno::EINVAL),
        None => None,
    };
    // Aligned data helps flash memory, small volumes cannot spare much for it.
    let align = |spc: u64| spc.max(if bytes >= GIB { 1 << 20 } else { 4096 } / sector);
    let solve = |spc| Layout::solve(fat_type, sector, total, spc, align(spc));
    let layout = match fat_type {
        FatType::Fat12 => return Err(Errno::EOPNOTSUPP),
        FatType::Fat32 => {
            let spc = spc.unwrap_or_else(|| {
                let cluster = match bytes {
                    b if b > 32 * GIB => 32768,
                    b if b > 16 * GIB => 16384,
                    b if b > 8 * GIB => 8192,
                    // 4 KiB where that still gives enough clusters for FAT32.
                    b => [4096, 2048, 1024]
                        .into_iter()
                        .find(|c| b / c >= 66_000)
                        .unwrap_or(512),
                };
                (cluster / sector).max(1)
            });
            solve(spc).filter(|l| (65_525..=0x0FFF_FFF4).contains(&l.clusters))
        }
        FatType::Fat16 => match spc {
            Some(spc) => solve(spc),
            None => (0..8)
                .map(|shift| 1 << shift)
                .find(|spc| total / spc <= 0xFFF4)
                .and_then(solve),
        }
        .filter(|l| (4085..=0xFFF4).contains(&l.clusters)),
    };
    // The volume is too small or too large for this kind of FAT.
    layout.ok_or(Errno::EINVAL)
}

fn boot_sector(l: &Layout, options: &MkfsOptions, label: &[u8; 11]) -> [u8; 512] {
    let mut b = [0; 512];
    let wide = l.fat_type == FatType::Fat32;
    let ext = if wide { 64 } else { 36 };
    // The jump lands behind the fields, on a loop that halts.
    let code = ext + 26;
    b[..3].copy_from_slice(&[0xEB, code as u8 - 2, 0x90]);
    b[code..code + 3].copy_from_slice(&[0xF4, 0xEB, 0xFD]);
    b[3..11].copy_from_slice(b"MSWIN4.1");
    put16(&mut b, 11, l.sector as u16);
    b[13] = l.spc as u8;
    put16(&mut b, 14, l.reserved as u16);
    b[16] = FATS as u8;
    b[21] = MEDIA;
    // A geometry for firmware that asks, block numbers are what counts.
    put16(&mut b, 24, 63);
    put16(&mut b, 26, 255);
    put32(&mut b, 28, options.hidden_sectors);
    if !wide && l.total < 0x1_0000 {
        put16(&mut b, 19, l.total as u16);
    } else {
        put32(&mut b, 32, l.total as u32);
    }
    if wide {
        put32(&mut b, 36, l.fat_sectors as u32);
        put32(&mut b, 44, 2);
        put16(&mut b, 48, FSINFO as u16);
        put16(&mut b, 50, BACKUP as u16);
    } else {
        put16(&mut b, 17, ROOT_ENTRIES as u16);
        put16(&mut b, 22, l.fat_sectors as u16);
    }
    b[ext] = 0x80;
    b[ext + 2] = 0x29;
    put32(&mut b, ext + 3, options.volume_id);
    b[ext + 7..ext + 18].copy_from_slice(label);
    b[ext + 18..ext + 26].copy_from_slice(if wide { b"FAT32   " } else { b"FAT16   " });
    put16(&mut b, 510, 0xAA55);
    b
}

/// Writes an empty volume over the whole of `dev` and returns its kind.
///
/// `EINVAL` when the label cannot be stored or the size does not suit the kind
/// of FAT, `EROFS` for a read only device.
pub fn mkfs(dev: Arc<dyn BlockDevice>, options: &MkfsOptions) -> Result<FatType> {
    let mut disk = Disk::new(dev.clone())?;
    let sector = dev.block_size().max(512) as u64;
    if sector > 4096 {
        return Err(Errno::EINVAL);
    }
    if disk.device_read_only() {
        return Err(Errno::EROFS);
    }
    let label = name::label_field(options.label).ok_or(Errno::EINVAL)?;
    let total = (disk.bytes() / sector).min(u64::from(u32::MAX));
    let l = plan(sector, total, options)?;
    let at = |sectors: u64| sectors * sector;

    // Without a boot sector a half made volume is not mistaken for one.
    disk.zero(0, sector)?;
    disk.flush()?;
    let fats = l.reserved;
    let data = fats + FATS * l.fat_sectors + l.root_sectors();
    let root_end = match l.fat_type {
        FatType::Fat32 => data + l.spc,
        _ => data,
    };
    disk.zero(at(1), at(root_end - 1))?;
    let mut head = [0; 12];
    let head = match l.fat_type {
        FatType::Fat32 => {
            put32(&mut head, 0, 0x0FFF_FF00 | u32::from(MEDIA));
            put32(&mut head, 4, 0x0FFF_FFFF);
            // The root directory, one cluster.
            put32(&mut head, 8, 0x0FFF_FFFF);
            &head[..12]
        }
        _ => {
            put16(&mut head, 0, 0xFF00 | u16::from(MEDIA));
            put16(&mut head, 2, 0xFFFF);
            &head[..4]
        }
    };
    for n in 0..FATS {
        disk.write(at(fats + n * l.fat_sectors), head)?;
    }
    let has_label = !options.label.is_empty();
    if has_label {
        let mut entry = [0; 32];
        entry[..11].copy_from_slice(&label);
        entry[11] = ATTR_VOLUME;
        let root = match l.fat_type {
            FatType::Fat32 => data,
            _ => data - l.root_sectors(),
        };
        disk.write(at(root), &entry)?;
    }
    let boot = boot_sector(&l, options, if has_label { &label } else { b"NO NAME    " });
    if l.fat_type == FatType::Fat32 {
        let mut info = vec![0; 512];
        put32(&mut info, 0, 0x4161_5252);
        put32(&mut info, 484, 0x6141_7272);
        put32(&mut info, 488, l.clusters as u32 - 1);
        put32(&mut info, 492, 2);
        put32(&mut info, 508, 0xAA55_0000);
        disk.write(at(FSINFO), &info)?;
        disk.write(at(BACKUP + FSINFO), &info)?;
        disk.write(at(BACKUP), &boot)?;
    }
    disk.flush()?;
    disk.write(0, &boot)?;
    disk.flush()?;
    Ok(l.fat_type)
}
