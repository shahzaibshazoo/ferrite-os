//! The boot sector of a FAT volume and the layout that follows from it.

use crate::bytes::{u16le, u32le};

/// Width of the entries in the file allocation table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FatType {
    Fat12,
    Fat16,
    Fat32,
}

/// Where things are on a volume. Sector numbers count from the start of the volume.
#[derive(Clone, Debug)]
pub(crate) struct Geometry {
    pub fat_type: FatType,
    pub sector_size: u32,
    pub cluster_size: u32,
    pub num_fats: u32,
    pub fat_sectors: u32,
    pub fat_start: u32,
    /// Entries of the fixed root directory, 0 on FAT32.
    pub root_entries: u32,
    pub root_start: u64,
    pub data_start: u64,
    pub total_sectors: u64,
    /// Number of data clusters. They are numbered from 2.
    pub clusters: u32,
    /// First cluster of the root directory on FAT32.
    pub root_cluster: u32,
    /// Sector of the FSInfo structure, 0 when there is none.
    pub fsinfo: u32,
    /// Sector of the backup boot sector, 0 when there is none.
    pub backup: u32,
    /// The only table in use when mirroring is off.
    pub active_fat: Option<u32>,
    /// Offset of the byte in the boot sector whose lowest bit marks a volume in use.
    pub state_offset: usize,
    pub volume_id: u32,
    pub label: [u8; 11],
}

impl Geometry {
    /// Reads the boot sector. `None` when this is not a FAT volume.
    pub fn parse(s: &[u8]) -> Option<Geometry> {
        if s.len() < 512 {
            return None;
        }
        let signature = s[510] == 0x55 && s[511] == 0xAA;
        if !(signature || s[0] == 0xE9 || (s[0] == 0xEB && s[2] == 0x90)) {
            return None;
        }
        let sector_size = u32::from(u16le(s, 11));
        if !sector_size.is_power_of_two() || !(512..=4096).contains(&sector_size) {
            return None;
        }
        let spc = u32::from(s[13]);
        let reserved = u32::from(u16le(s, 14));
        let num_fats = u32::from(s[16]);
        let root_entries = u32::from(u16le(s, 17));
        let media = s[21];
        let fat16_size = u32::from(u16le(s, 22));
        let total16 = u32::from(u16le(s, 19));
        let total = u64::from(if total16 != 0 { total16 } else { u32le(s, 32) });
        if !spc.is_power_of_two()
            || reserved == 0
            || !(1..=4).contains(&num_fats)
            || !(media == 0xF0 || media >= 0xF8)
        {
            return None;
        }
        let fat32 = fat16_size == 0;
        let fat_sectors = if fat32 { u32le(s, 36) } else { fat16_size };
        if fat_sectors == 0 || fat32 != (root_entries == 0) {
            return None;
        }
        let root_sectors = (root_entries * 32).div_ceil(sector_size);
        let root_start = u64::from(reserved) + u64::from(num_fats) * u64::from(fat_sectors);
        let data_start = root_start + u64::from(root_sectors);
        if data_start >= total {
            return None;
        }
        let mut clusters = (total - data_start) / u64::from(spc);
        let fat_type = if fat32 {
            FatType::Fat32
        } else if clusters < 4085 {
            FatType::Fat12
        } else {
            FatType::Fat16
        };
        // A table that is too small limits the clusters that can be used.
        let fat_bytes = u64::from(fat_sectors) * u64::from(sector_size);
        let (entries, most) = match fat_type {
            FatType::Fat12 => (fat_bytes * 2 / 3, 0xFF4),
            FatType::Fat16 => (fat_bytes / 2, 0xFFF4),
            FatType::Fat32 => (fat_bytes / 4, 0x0FFF_FFF4),
        };
        clusters = clusters.min(entries.saturating_sub(2)).min(most);
        if clusters == 0 {
            return None;
        }
        let ext = if fat32 { 64 } else { 36 };
        let (volume_id, label) = if s[ext + 2] == 0x29 {
            let mut label = [0; 11];
            label.copy_from_slice(&s[ext + 7..ext + 18]);
            (u32le(s, ext + 3), label)
        } else {
            (0, [b' '; 11])
        };
        let (mut root_cluster, mut fsinfo, mut backup, mut active_fat) = (0, 0, 0, None);
        if fat32 {
            // Only version 0.0 is defined.
            if u16le(s, 42) != 0 {
                return None;
            }
            let flags = u16le(s, 40);
            if flags & 0x80 != 0 {
                let n = u32::from(flags & 0x0F);
                if n >= num_fats {
                    return None;
                }
                active_fat = Some(n);
            }
            root_cluster = u32le(s, 44);
            if root_cluster < 2 || u64::from(root_cluster) >= clusters + 2 {
                return None;
            }
            let info = u32::from(u16le(s, 48));
            if info != 0 && info < reserved {
                fsinfo = info;
            }
            let copy = u32::from(u16le(s, 50));
            if copy != 0 && copy < reserved {
                backup = copy;
            }
        }
        Some(Geometry {
            fat_type,
            sector_size,
            cluster_size: spc * sector_size,
            num_fats,
            fat_sectors,
            fat_start: reserved,
            root_entries,
            root_start,
            data_start,
            total_sectors: total,
            clusters: clusters as u32,
            root_cluster,
            fsinfo,
            backup,
            active_fat,
            state_offset: if fat32 { 65 } else { 37 },
            volume_id,
            label,
        })
    }

    pub fn valid_cluster(&self, c: u32) -> bool {
        c >= 2 && c - 2 < self.clusters
    }

    /// Byte offset of a sector on the volume.
    pub fn sector_offset(&self, sector: u64) -> u64 {
        sector * u64::from(self.sector_size)
    }

    /// Byte offset of a valid cluster on the volume.
    pub fn cluster_offset(&self, c: u32) -> u64 {
        self.sector_offset(self.data_start) + u64::from(c - 2) * u64::from(self.cluster_size)
    }
}
