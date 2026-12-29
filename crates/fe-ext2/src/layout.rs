//! The on-disk format: constants, superblock, geometry and inodes.
//!
//! The superblock and the descriptor table are kept as the raw bytes and read
//! through accessors, so that fields this code does not know about survive.

use alloc::vec;
use alloc::vec::Vec;
use fe_abi::{Errno, Result};

pub(crate) const SUPER_OFFSET: u64 = 1024;
pub(crate) const SUPER_SIZE: usize = 1024;
pub(crate) const MAGIC: u16 = 0xEF53;
pub(crate) const DESC_SIZE: usize = 32;
/// Group descriptor flag: the inode table has been filled with zeros.
pub(crate) const BG_INODE_ZEROED: u16 = 0x4;

pub(crate) const BAD_INO: u32 = 1;
pub(crate) const ROOT_INO: u32 = 2;
pub(crate) const RESIZE_INO: u32 = 7;
pub(crate) const FIRST_INO: u32 = 11;

pub(crate) const STATE_VALID: u16 = 1;
pub(crate) const STATE_ERROR: u16 = 2;

pub(crate) const COMPAT_EXT_ATTR: u32 = 0x8;
pub(crate) const COMPAT_RESIZE_INODE: u32 = 0x10;
pub(crate) const COMPAT_DIR_INDEX: u32 = 0x20;
pub(crate) const COMPAT_SPARSE_SUPER2: u32 = 0x200;
pub(crate) const INCOMPAT_FILETYPE: u32 = 0x2;
pub(crate) const RO_SPARSE_SUPER: u32 = 0x1;
pub(crate) const RO_LARGE_FILE: u32 = 0x2;
pub(crate) const RO_EXTRA_ISIZE: u32 = 0x40;
pub(crate) const INCOMPAT_SUPPORTED: u32 = INCOMPAT_FILETYPE;
pub(crate) const RO_SUPPORTED: u32 = RO_SPARSE_SUPER | RO_LARGE_FILE | RO_EXTRA_ISIZE;

pub(crate) const LINK_MAX: u16 = 32000;
pub(crate) const NDIR: usize = 12;
pub(crate) const N_BLOCKS: usize = 15;
/// Symbolic link targets shorter than this live in the inode itself.
pub(crate) const FAST_SYMLINK: usize = N_BLOCKS * 4;
pub(crate) const XATTR_MAGIC: u32 = 0xEA02_0000;

pub(crate) const IMMUTABLE_FL: u32 = 0x10;
pub(crate) const APPEND_FL: u32 = 0x20;
/// Directory is a hash tree. Cleared as soon as the directory is changed.
pub(crate) const INDEX_FL: u32 = 0x1000;

pub(crate) const S_IFMT: u16 = 0xF000;
pub(crate) const S_IFSOCK: u16 = 0xC000;
pub(crate) const S_IFLNK: u16 = 0xA000;
pub(crate) const S_IFREG: u16 = 0x8000;
pub(crate) const S_IFBLK: u16 = 0x6000;
pub(crate) const S_IFDIR: u16 = 0x4000;
pub(crate) const S_IFCHR: u16 = 0x2000;
pub(crate) const S_IFIFO: u16 = 0x1000;

/// Size of the fields after the first 128 bytes that new inodes use.
pub(crate) const EXTRA_ISIZE: u16 = 32;

/// Places where a volume of any block size with the usual group length keeps a
/// copy of its superblock: block size as a power of two above 1024, group
/// number and byte offset.
pub(crate) fn backup_places() -> impl Iterator<Item = (u32, u64, u64)> {
    (0..3u32).flat_map(|log| {
        let bs = 1024u64 << log;
        [1u64, 3, 5, 7, 9]
            .into_iter()
            .map(move |g| (log, g, (u64::from(log == 0) + g * bs * 8) * bs))
    })
}

pub(crate) fn get16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}
pub(crate) fn get32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}
pub(crate) fn put16(b: &mut [u8], off: usize, v: u16) {
    b[off..off + 2].copy_from_slice(&v.to_le_bytes());
}
pub(crate) fn put32(b: &mut [u8], off: usize, v: u32) {
    b[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

macro_rules! field32 {
    ($get:ident, $set:ident, $off:expr) => {
        #[allow(dead_code)]
        pub(crate) fn $get(&self) -> u32 {
            get32(&self.0, $off)
        }
        #[allow(dead_code)]
        pub(crate) fn $set(&mut self, v: u32) {
            put32(&mut self.0, $off, v)
        }
    };
}
macro_rules! field16 {
    ($get:ident, $set:ident, $off:expr) => {
        #[allow(dead_code)]
        pub(crate) fn $get(&self) -> u16 {
            get16(&self.0, $off)
        }
        #[allow(dead_code)]
        pub(crate) fn $set(&mut self, v: u16) {
            put16(&mut self.0, $off, v)
        }
    };
}

/// The 1024 bytes of a superblock.
#[derive(Clone)]
pub(crate) struct Superblock(pub(crate) Vec<u8>);

impl Superblock {
    pub(crate) fn zeroed() -> Superblock {
        Superblock(vec![0; SUPER_SIZE])
    }

    field32!(inodes_count, set_inodes_count, 0);
    field32!(blocks_count, set_blocks_count, 4);
    field32!(r_blocks_count, set_r_blocks_count, 8);
    field32!(free_blocks, set_free_blocks, 12);
    field32!(free_inodes, set_free_inodes, 16);
    field32!(first_data_block, set_first_data_block, 20);
    field32!(log_block_size, set_log_block_size, 24);
    field32!(log_frag_size, set_log_frag_size, 28);
    field32!(blocks_per_group, set_blocks_per_group, 32);
    field32!(frags_per_group, set_frags_per_group, 36);
    field32!(inodes_per_group, set_inodes_per_group, 40);
    field32!(mtime, set_mtime, 44);
    field32!(wtime, set_wtime, 48);
    field16!(mnt_count, set_mnt_count, 52);
    field16!(max_mnt_count, set_max_mnt_count, 54);
    field16!(magic, set_magic, 56);
    field16!(state, set_state, 58);
    field16!(errors, set_errors, 60);
    field32!(lastcheck, set_lastcheck, 64);
    field32!(rev_level, set_rev_level, 76);
    field16!(def_resuid, set_def_resuid, 80);
    field16!(block_group_nr, set_block_group_nr, 90);
    field32!(last_orphan, set_last_orphan, 232);

    pub(crate) fn first_ino(&self) -> u32 {
        if self.rev_level() == 0 {
            FIRST_INO
        } else {
            get32(&self.0, 84)
        }
    }
    pub(crate) fn inode_size(&self) -> u16 {
        if self.rev_level() == 0 {
            128
        } else {
            get16(&self.0, 88)
        }
    }
    pub(crate) fn compat(&self) -> u32 {
        if self.rev_level() == 0 {
            0
        } else {
            get32(&self.0, 92)
        }
    }
    pub(crate) fn incompat(&self) -> u32 {
        if self.rev_level() == 0 {
            0
        } else {
            get32(&self.0, 96)
        }
    }
    pub(crate) fn ro_compat(&self) -> u32 {
        if self.rev_level() == 0 {
            0
        } else {
            get32(&self.0, 100)
        }
    }
    pub(crate) fn set_ro_compat(&mut self, v: u32) {
        put32(&mut self.0, 100, v)
    }
    pub(crate) fn reserved_gdt_blocks(&self) -> u16 {
        if self.compat() & COMPAT_RESIZE_INODE != 0 {
            get16(&self.0, 206)
        } else {
            0
        }
    }
    pub(crate) fn uuid(&self) -> [u8; 16] {
        let mut u = [0; 16];
        u.copy_from_slice(&self.0[104..120]);
        u
    }
    pub(crate) fn label(&self) -> &[u8] {
        let l = &self.0[120..136];
        &l[..l.iter().position(|&c| c == 0).unwrap_or(16)]
    }
}

/// Sizes and positions derived from a superblock that passed validation.
#[derive(Clone, Debug)]
pub(crate) struct Geometry {
    pub(crate) block_size: usize,
    pub(crate) blocks: u32,
    pub(crate) inodes: u32,
    pub(crate) first_data_block: u32,
    pub(crate) blocks_per_group: u32,
    pub(crate) inodes_per_group: u32,
    pub(crate) inode_size: usize,
    pub(crate) groups: u32,
    pub(crate) gdt_blocks: u32,
    pub(crate) reserved_gdt: u32,
    pub(crate) inode_table_blocks: u32,
    pub(crate) first_ino: u32,
    pub(crate) filetype: bool,
    sparse_super: bool,
    sparse2: Option<[u32; 2]>,
}

impl Geometry {
    /// Checks every number that later arithmetic relies on. `bytes` is the
    /// size of the device.
    pub(crate) fn new(sb: &Superblock, bytes: u64) -> Result<Geometry> {
        const BAD: Errno = Errno::EINVAL;
        if sb.magic() != MAGIC || sb.log_block_size() > 2 || sb.rev_level() > 1 {
            return Err(BAD);
        }
        let block_size = 1024usize << sb.log_block_size();
        let bits = block_size as u32 * 8;
        let blocks = sb.blocks_count();
        let first_data_block = sb.first_data_block();
        let bpg = sb.blocks_per_group();
        let ipg = sb.inodes_per_group();
        let inode_size = sb.inode_size() as usize;
        if first_data_block != u32::from(block_size == 1024)
            || blocks <= first_data_block
            || u64::from(blocks) * block_size as u64 > bytes
            // Fewer blocks per group than any tool makes would let a damaged
            // superblock ask for a huge descriptor table.
            || bpg < 256
            || bpg > bits
            || !bpg.is_multiple_of(8)
            || ipg < 8
            || ipg > bits
            || !inode_size.is_power_of_two()
            || inode_size < 128
            || inode_size > block_size
        {
            return Err(BAD);
        }
        let groups = (blocks - first_data_block).div_ceil(bpg);
        if u64::from(groups) * u64::from(ipg) != u64::from(sb.inodes_count()) {
            return Err(BAD);
        }
        let first_ino = sb.first_ino();
        if !(FIRST_INO..=ipg).contains(&first_ino) {
            return Err(BAD);
        }
        let gdt_blocks = (u64::from(groups) * DESC_SIZE as u64).div_ceil(block_size as u64) as u32;
        let reserved_gdt = u32::from(sb.reserved_gdt_blocks());
        let inode_table_blocks =
            (u64::from(ipg) * inode_size as u64).div_ceil(block_size as u64) as u32;
        let sparse2 = (sb.compat() & COMPAT_SPARSE_SUPER2 != 0)
            .then(|| [get32(&sb.0, 588), get32(&sb.0, 592)]);
        let geo = Geometry {
            block_size,
            blocks,
            inodes: sb.inodes_count(),
            first_data_block,
            blocks_per_group: bpg,
            inodes_per_group: ipg,
            inode_size,
            groups,
            gdt_blocks,
            reserved_gdt,
            inode_table_blocks,
            first_ino,
            filetype: sb.incompat() & INCOMPAT_FILETYPE != 0,
            sparse_super: sb.ro_compat() & RO_SPARSE_SUPER != 0,
            sparse2,
        };
        // Every group has to hold its own bitmaps and inode table.
        let meta = |g: u32| geo.super_blocks(g) as u64 + 2 + u64::from(inode_table_blocks);
        let full = meta(0);
        let last = groups - 1;
        if full >= u64::from(bpg) || meta(last) > u64::from(geo.group_len(last)) {
            return Err(BAD);
        }
        Ok(geo)
    }

    pub(crate) fn group_first(&self, g: u32) -> u32 {
        self.first_data_block + g * self.blocks_per_group
    }

    pub(crate) fn group_len(&self, g: u32) -> u32 {
        (self.blocks - self.group_first(g)).min(self.blocks_per_group)
    }

    /// Group of a block at or after the first data block.
    pub(crate) fn group_of_block(&self, b: u32) -> u32 {
        (b.saturating_sub(self.first_data_block) / self.blocks_per_group).min(self.groups - 1)
    }

    /// Whether a group starts with a copy of the superblock and descriptors.
    pub(crate) fn has_super(&self, g: u32) -> bool {
        if g == 0 {
            return true;
        }
        if let Some(list) = self.sparse2 {
            return list.contains(&g);
        }
        if !self.sparse_super || g == 1 {
            return true;
        }
        [3u64, 5, 7].iter().any(|&n| {
            let mut p = n;
            while p < u64::from(g) {
                p *= n;
            }
            p == u64::from(g)
        })
    }

    /// Blocks taken at the start of a group by the superblock and descriptors.
    pub(crate) fn super_blocks(&self, g: u32) -> u32 {
        if self.has_super(g) {
            1 + self.gdt_blocks + self.reserved_gdt
        } else {
            0
        }
    }

    pub(crate) fn pointers(&self) -> u64 {
        self.block_size as u64 / 4
    }

    pub(crate) fn sectors_per_block(&self) -> u32 {
        self.block_size as u32 / 512
    }

    /// Largest file that the block tree and the 32 bit sector count can hold.
    pub(crate) fn max_file_size(&self) -> u64 {
        let p = self.pointers();
        let tree = NDIR as u64 + p + p * p + p * p * p;
        let sectors = u64::from(u32::MAX / self.sectors_per_block());
        let counted = sectors - sectors / (p - 1) - 8;
        tree.min(counted) * self.block_size as u64
    }
}

/// An inode with the fields this code uses. Times are nanoseconds since 1970.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Inode {
    pub(crate) mode: u16,
    pub(crate) uid: u32,
    pub(crate) gid: u32,
    pub(crate) size: u64,
    pub(crate) atime: i64,
    pub(crate) ctime: i64,
    pub(crate) mtime: i64,
    pub(crate) crtime: i64,
    pub(crate) dtime: u32,
    pub(crate) links: u16,
    /// Space used, in units of 512 bytes.
    pub(crate) sectors: u32,
    pub(crate) flags: u32,
    pub(crate) block: [u32; N_BLOCKS],
    pub(crate) file_acl: u32,
}

const NS: i64 = 1_000_000_000;

/// Splits a time into the classic field and the ext4 extension field.
fn split_time(ns: i64) -> (u32, u32) {
    let secs = ns
        .div_euclid(NS)
        .clamp(i64::from(i32::MIN), i64::from(i32::MAX) + 3 * (1 << 32));
    let nanos = ns.rem_euclid(NS) as u32;
    let lo = secs as u32;
    let epoch = ((secs - i64::from(lo as i32)) >> 32) as u32 & 3;
    (lo, (nanos << 2) | epoch)
}

fn join_time(lo: u32, extra: u32) -> i64 {
    let secs = i64::from(lo as i32) + (i64::from(extra & 3) << 32);
    let nanos = i64::from(extra >> 2).min(NS - 1);
    secs.saturating_mul(NS).saturating_add(nanos)
}

impl Inode {
    pub(crate) fn kind_bits(&self) -> u16 {
        self.mode & S_IFMT
    }
    pub(crate) fn is_dir(&self) -> bool {
        self.kind_bits() == S_IFDIR
    }
    pub(crate) fn is_reg(&self) -> bool {
        self.kind_bits() == S_IFREG
    }
    pub(crate) fn is_symlink(&self) -> bool {
        self.kind_bits() == S_IFLNK
    }

    /// The file type code used in directory entries, 0 for an unknown mode.
    pub(crate) fn file_type(&self) -> u8 {
        match self.kind_bits() {
            S_IFREG => 1,
            S_IFDIR => 2,
            S_IFCHR => 3,
            S_IFBLK => 4,
            S_IFIFO => 5,
            S_IFSOCK => 6,
            S_IFLNK => 7,
            _ => 0,
        }
    }

    /// Sectors that belong to the extended attribute block.
    pub(crate) fn acl_sectors(&self, block_size: usize) -> u32 {
        if self.file_acl != 0 {
            block_size as u32 / 512
        } else {
            0
        }
    }

    /// A symbolic link whose target is stored in place of the block pointers.
    pub(crate) fn is_fast_symlink(&self, block_size: usize) -> bool {
        self.is_symlink()
            && self.size <= FAST_SYMLINK as u64
            && self.sectors.saturating_sub(self.acl_sectors(block_size)) == 0
    }

    /// Whether `block` holds block numbers, and not a device number or a target.
    pub(crate) fn has_block_tree(&self, block_size: usize) -> bool {
        self.is_reg() || self.is_dir() || (self.is_symlink() && !self.is_fast_symlink(block_size))
    }

    /// The bytes of the block pointer area, as a fast symbolic link uses them.
    pub(crate) fn block_bytes(&self) -> [u8; FAST_SYMLINK] {
        let mut out = [0; FAST_SYMLINK];
        for (i, b) in self.block.iter().enumerate() {
            put32(&mut out, i * 4, *b);
        }
        out
    }

    pub(crate) fn set_block_bytes(&mut self, data: &[u8]) {
        let mut all = [0; FAST_SYMLINK];
        let n = data.len().min(FAST_SYMLINK);
        all[..n].copy_from_slice(&data[..n]);
        for (i, b) in self.block.iter_mut().enumerate() {
            *b = get32(&all, i * 4);
        }
    }

    /// `raw` is one slot of an inode table.
    pub(crate) fn decode(raw: &[u8]) -> Inode {
        let mode = get16(raw, 0);
        let extra = if raw.len() > 128 {
            usize::from(get16(raw, 128)).min(raw.len() - 128)
        } else {
            0
        };
        // An extension field exists when `extra_isize` reaches past it.
        let ext = |off: usize| {
            if off + 4 <= 128 + extra {
                get32(raw, off)
            } else {
                0
            }
        };
        let mut size = u64::from(get32(raw, 4));
        if mode & S_IFMT == S_IFREG {
            size |= u64::from(get32(raw, 108)) << 32;
        }
        let mut block = [0; N_BLOCKS];
        for (i, b) in block.iter_mut().enumerate() {
            *b = get32(raw, 40 + i * 4);
        }
        Inode {
            mode,
            uid: u32::from(get16(raw, 2)) | u32::from(get16(raw, 120)) << 16,
            gid: u32::from(get16(raw, 24)) | u32::from(get16(raw, 122)) << 16,
            size,
            atime: join_time(get32(raw, 8), ext(140)),
            ctime: join_time(get32(raw, 12), ext(132)),
            mtime: join_time(get32(raw, 16), ext(136)),
            crtime: if 148 <= 128 + extra {
                join_time(get32(raw, 144), ext(148))
            } else {
                0
            },
            dtime: get32(raw, 20),
            links: get16(raw, 26),
            sectors: get32(raw, 28),
            flags: get32(raw, 32),
            block,
            file_acl: get32(raw, 104),
        }
    }

    /// Updates a slot in place. Fields without a place in `Inode` stay.
    pub(crate) fn encode(&self, raw: &mut [u8]) {
        put16(raw, 0, self.mode);
        put16(raw, 2, self.uid as u16);
        put16(raw, 120, (self.uid >> 16) as u16);
        put16(raw, 24, self.gid as u16);
        put16(raw, 122, (self.gid >> 16) as u16);
        put32(raw, 4, self.size as u32);
        if self.is_reg() {
            put32(raw, 108, (self.size >> 32) as u32);
        }
        put32(raw, 20, self.dtime);
        put16(raw, 26, self.links);
        put32(raw, 28, self.sectors);
        put32(raw, 32, self.flags);
        for (i, b) in self.block.iter().enumerate() {
            put32(raw, 40 + i * 4, *b);
        }
        put32(raw, 104, self.file_acl);

        let extra = if raw.len() > 128 {
            usize::from(get16(raw, 128)).min(raw.len() - 128)
        } else {
            0
        };
        for (time, lo_at, ext_at) in [
            (self.atime, 8, 140),
            (self.ctime, 12, 132),
            (self.mtime, 16, 136),
        ] {
            let (lo, ext) = split_time(time);
            if ext_at + 4 <= 128 + extra {
                put32(raw, lo_at, lo);
                put32(raw, ext_at, ext);
            } else {
                let secs = time
                    .div_euclid(NS)
                    .clamp(i64::from(i32::MIN), i64::from(i32::MAX));
                put32(raw, lo_at, secs as u32);
            }
        }
        if 152 <= 128 + extra {
            let (lo, ext) = split_time(self.crtime);
            put32(raw, 144, lo);
            put32(raw, 148, ext);
        }
    }

    /// Fills an empty slot for a new inode.
    pub(crate) fn encode_new(&self, raw: &mut [u8]) {
        raw.fill(0);
        if raw.len() >= 128 + usize::from(EXTRA_ISIZE) {
            put16(raw, 128, EXTRA_ISIZE);
        }
        self.encode(raw);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_survive_both_inode_sizes() {
        let after_2038 = 5_000_000_000i64 * NS + 123_456_789;
        let before_1970 = -5 * NS + 7;
        for size in [128usize, 256] {
            let mut raw = vec![0; size];
            let ino = Inode {
                mode: S_IFREG | 0o644,
                mtime: after_2038,
                atime: before_1970,
                ctime: 1_700_000_000 * NS + 42,
                uid: 70_000,
                gid: 80_000,
                size: 1 << 33,
                links: 3,
                ..Inode::default()
            };
            ino.encode_new(&mut raw);
            let back = Inode::decode(&raw);
            assert_eq!((back.uid, back.gid, back.size), (70_000, 80_000, 1 << 33));
            if size == 256 {
                assert_eq!(back.mtime, after_2038);
                assert_eq!(back.atime, before_1970);
                assert_eq!(back.ctime, ino.ctime);
            } else {
                assert_eq!(back.mtime, i64::from(i32::MAX) * NS);
                assert_eq!(back.atime, -5 * NS);
                assert_eq!(back.ctime, 1_700_000_000 * NS);
            }
        }
    }

    #[test]
    fn sparse_super_groups() {
        let mut sb = Superblock::zeroed();
        sb.set_magic(MAGIC);
        sb.set_rev_level(1);
        put32(&mut sb.0, 84, FIRST_INO);
        put16(&mut sb.0, 88, 128);
        sb.set_ro_compat(RO_SPARSE_SUPER);
        sb.set_log_block_size(0);
        sb.set_first_data_block(1);
        sb.set_blocks_per_group(8192);
        sb.set_blocks_count(1 + 8192 * 50);
        sb.set_inodes_per_group(128);
        sb.set_inodes_count(128 * 50);
        let geo = Geometry::new(&sb, u64::MAX).unwrap();
        let with: Vec<u32> = (0..50).filter(|&g| geo.has_super(g)).collect();
        assert_eq!(with, [0, 1, 3, 5, 7, 9, 25, 27, 49]);
        sb.set_inodes_count(128 * 49);
        assert!(Geometry::new(&sb, u64::MAX).is_err());
        sb.set_inodes_count(128 * 50);
        assert!(Geometry::new(&sb, 8192 * 1024).is_err());
    }
}
