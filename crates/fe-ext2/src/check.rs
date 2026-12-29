//! Consistency check and repair.
//!
//! The check is the repair running on a private copy of the changed blocks:
//! without `repair` nothing is written, so both report the same problems.
//!
//! The passes are: superblock and descriptors, inodes and their blocks,
//! bitmaps and counters, directory structure, files without a name, link
//! counts.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use fe_abi::{Errno, Result};
use fe_hal::BlockDevice;

use crate::blockmap::Alloc;
use crate::dir::{needed, parse, put_record};
use crate::disk::{Disk, Store};
use crate::fs::read_superblock;
use crate::layout::*;
use crate::mkfs::make_root;
use crate::volume::{Desc, Volume, bit, set_bit};

/// Messages kept in a report. Further problems are only counted.
const MAX_MESSAGES: usize = 100;
/// Blocks claimed twice that are copied. The rest are cut out.
const MAX_COPIES: usize = 4096;
/// Holes filled in one directory before it is cut short.
const MAX_FILLED: u32 = 64;
/// Inode flags that mean something on ext2 without further features.
const KNOWN_FLAGS: u32 = 0x1 | 0x2 | 0x8 | 0x10 | 0x20 | 0x40 | 0x80 | 0x4000 | 0x8000 | 0x30000;

/// What [`check`] found.
#[derive(Clone, Debug, Default)]
pub struct Report {
    /// The first problems, as plain sentences.
    pub problems: Vec<String>,
    /// How many problems there were in all.
    pub problem_count: u64,
    /// The problems were repaired and the changes written.
    pub repaired: bool,
    /// Problems that stayed, because there was no room to fix them.
    pub unfixed: u64,
    /// The volume had been unmounted properly.
    pub was_clean: bool,
    /// The primary superblock was unusable and a copy stood in.
    pub used_backup_superblock: bool,
    /// Blocks that two owners claimed.
    pub shared_blocks: u64,
    /// Files and directories put into `lost+found`.
    pub reconnected: u32,
    /// Files, links and special files in use.
    pub files: u32,
    /// Directories in use.
    pub directories: u32,
    /// Blocks in use, metadata included.
    pub used_blocks: u32,
}

impl Report {
    /// Whether nothing was wrong.
    pub fn is_clean(&self) -> bool {
        self.problem_count == 0
    }

    fn add(&mut self, message: String) {
        self.problem_count += 1;
        if self.problems.len() < MAX_MESSAGES {
            self.problems.push(message);
        }
    }
}

macro_rules! problem {
    ($self:ident, $($arg:tt)*) => {
        $self.report.add(format!($($arg)*))
    };
}

/// Where a block pointer is stored.
#[derive(Clone, Copy)]
enum At {
    Inode(usize),
    Block(u32, usize),
}

struct Node {
    dir: bool,
    kind: u8,
    /// Directory entries that name it.
    refs: u32,
}

/// The walk over the block tree of one inode.
struct Tree {
    ino: u32,
    /// Logical blocks the size allows.
    limit: u64,
    /// Blocks used, indirect ones included.
    blocks: u32,
    data_blocks: u64,
    last: Option<u64>,
}

struct Checker {
    vol: Volume,
    report: Report,
    /// One bit per block of the volume.
    used: Vec<u8>,
    nodes: BTreeMap<u32, Node>,
    /// Extended attribute blocks and how many inodes use each.
    xattrs: BTreeMap<u32, u32>,
    shared: Vec<(u32, At)>,
    holes: BTreeSet<u32>,
    /// Pointer blocks of reserved inodes that were already followed.
    walked: BTreeSet<u32>,
}

/// Superblock and descriptor table, from a copy when the primary is damaged.
fn open(dev: Arc<dyn BlockDevice>, repair: bool, report: &mut Report) -> Result<Volume> {
    let mut disk = Disk::new(dev)?;
    disk.dry_run = !repair;
    let usable = |sb: &Superblock, bytes| Geometry::new(sb, bytes).ok();
    let primary = read_superblock(&disk)?;
    let mut chosen = usable(&primary, disk.bytes()).map(|geo| (primary.clone(), geo));
    if chosen.is_none() {
        for (log, g, at) in backup_places() {
            let mut sb = Superblock::zeroed();
            if disk.read_at(at, &mut sb.0).is_err() || sb.log_block_size() != log {
                continue;
            }
            if let Some(geo) = usable(&sb, disk.bytes()) {
                report.used_backup_superblock = true;
                report.add(format!(
                    "The primary superblock is damaged, using the copy in group {g}"
                ));
                sb.set_block_group_nr(0);
                chosen = Some((sb, geo));
                break;
            }
        }
    }
    let Some((sb, geo)) = chosen else {
        return Err(Errno::EINVAL);
    };
    if sb.incompat() & !INCOMPAT_SUPPORTED != 0 || sb.ro_compat() & !RO_SUPPORTED != 0 {
        return Err(Errno::EOPNOTSUPP);
    }
    disk.block_size = geo.block_size;
    let len = geo.gdt_blocks as usize * geo.block_size;
    let mut gdt = vec![0; len];
    disk.read(geo.first_data_block + 1, &mut gdt)?;
    let backup = (1..geo.groups).find(|&g| geo.has_super(g)).and_then(|g| {
        let mut copy = vec![0; len];
        disk.read(geo.group_first(g) + 1, &mut copy).ok()?;
        Some(copy)
    });

    let place = |d: &Desc| (d.block_bitmap, d.inode_bitmap, d.inode_table);
    for g in 0..geo.groups {
        let mut here = Desc::read(&gdt, g);
        let start = geo.group_first(g) + geo.super_blocks(g);
        let usual = Desc {
            block_bitmap: start,
            inode_bitmap: start + 1,
            inode_table: start + 2,
            ..here
        };
        let copy = backup
            .as_ref()
            .map(|b| Desc::read(b, g))
            .filter(|d| d.fits(&geo, g));
        let other = copy.filter(|c| place(c) != place(&here) && place(c) == place(&usual));
        if here.fits(&geo, g) && (place(&here) == place(&usual) || other.is_none()) {
            continue;
        }
        let new = copy.unwrap_or(usual);
        here.block_bitmap = new.block_bitmap;
        here.inode_bitmap = new.inode_bitmap;
        here.inode_table = new.inode_table;
        report.add(format!("The descriptor of group {g} is damaged"));
        here.write(&mut gdt, g);
    }
    // Flags that say parts of a group were never written, and the count of
    // unused inodes that goes with them, belong to a feature this code
    // refuses. Other tools still act on them. The flag that says the inode
    // table was zeroed is set by mke2fs on every ext2 volume and is harmless.
    for g in 0..geo.groups {
        let o = g as usize * DESC_SIZE;
        let flags = get16(&gdt, o + 18);
        let unused = get16(&gdt, o + 28);
        if flags & !BG_INODE_ZEROED != 0 || unused != 0 {
            put16(&mut gdt, o + 18, flags & BG_INODE_ZEROED);
            put16(&mut gdt, o + 28, 0);
            report.add(format!(
                "The descriptor of group {g} has flags that do not apply"
            ));
        }
    }
    Ok(Volume::new(Store::new(disk, 1024), sb, geo, gdt))
}

impl Checker {
    fn is_used(&self, b: u32) -> bool {
        bit(&self.used, b)
    }

    fn mark(&mut self, b: u32) {
        set_bit(&mut self.used, b);
    }

    fn mark_metadata(&mut self) {
        for g in 0..self.vol.geo.groups {
            let d = self.vol.desc(g);
            let start = self.vol.geo.group_first(g);
            (start..start + self.vol.geo.super_blocks(g))
                .chain([d.block_bitmap, d.inode_bitmap])
                .chain(d.inode_table..d.inode_table + self.vol.geo.inode_table_blocks)
                .for_each(|b| self.mark(b));
        }
    }

    // Pass 1: inodes.

    fn scan_inodes(&mut self) -> Result<()> {
        let bs = self.vol.geo.block_size;
        let size = self.vol.geo.inode_size;
        let per_chunk = (64 * 1024 / bs) as u32;
        let mut chunk = vec![0; per_chunk as usize * bs];
        for g in 0..self.vol.geo.groups {
            let table = self.vol.desc(g).inode_table;
            let mut index = 0;
            for first in (0..self.vol.geo.inode_table_blocks).step_by(per_chunk as usize) {
                let n = per_chunk.min(self.vol.geo.inode_table_blocks - first) as usize;
                self.vol
                    .store
                    .disk
                    .read(table + first, &mut chunk[..n * bs])?;
                for raw in chunk[..n * bs].chunks_exact(size) {
                    if index == self.vol.geo.inodes_per_group {
                        break;
                    }
                    let ino = g * self.vol.geo.inodes_per_group + index + 1;
                    index += 1;
                    // Empty slots are by far the most common.
                    if raw.iter().all(|&c| c == 0) && ino >= self.vol.geo.first_ino {
                        continue;
                    }
                    self.scan_inode(ino, raw)?;
                }
            }
        }
        Ok(())
    }

    /// Zeroes bytes of an inode slot that have no meaning here.
    fn clear_raw(&mut self, ino: u32, range: core::ops::Range<usize>, value: &[u8]) -> Result<()> {
        let geo = &self.vol.geo;
        let g = (ino - 1) / geo.inodes_per_group;
        let byte = (ino - 1) as usize % geo.inodes_per_group as usize * geo.inode_size;
        let (bs, table) = (geo.block_size, self.vol.desc(g).inode_table);
        let block = table + (byte / bs) as u32;
        let data = self.vol.store.get_mut(block)?;
        let at = byte % bs;
        data[at + range.start..at + range.end].copy_from_slice(value);
        self.vol.store.write_back(block)
    }

    /// Marks the blocks of an inode that the file system itself owns, such as
    /// the one that reserves room for more descriptors.
    fn mark_reserved(&mut self, block: u32, depth: u32) -> Result<()> {
        if block == 0 || block >= self.vol.geo.blocks || block < self.vol.geo.first_data_block {
            return Ok(());
        }
        let seen = self.is_used(block);
        self.mark(block);
        // Reserved descriptor blocks count as metadata already and still hold
        // pointers. No block is followed twice, so a damaged tree cannot make
        // the walk grow without end.
        if depth > 0 && (!seen || self.vol.is_metadata(block)) && self.walked.insert(block) {
            let data = self.vol.store.get(block)?.to_vec();
            for i in 0..data.len() / 4 {
                self.mark_reserved(get32(&data, i * 4), depth - 1)?;
            }
        }
        Ok(())
    }

    fn scan_reserved(&mut self, ino: u32, inode: &Inode) -> Result<()> {
        let compat = self.vol.sb.compat();
        let kept = ino == BAD_INO
            || (ino == RESIZE_INO && compat & COMPAT_RESIZE_INODE != 0)
            // The journal of an ext3 volume.
            || (ino == 8 && compat & 0x4 != 0);
        if kept {
            for (i, &b) in inode.block.iter().enumerate() {
                self.mark_reserved(b, (i + 1).saturating_sub(NDIR) as u32)?;
            }
        } else if inode.mode != 0 || inode.links != 0 || inode.block.iter().any(|&b| b != 0) {
            problem!(self, "Reserved inode {ino} is not empty");
            self.vol.store_new_inode(ino, &Inode::default())?;
        }
        Ok(())
    }

    fn scan_inode(&mut self, ino: u32, raw: &[u8]) -> Result<()> {
        let original = Inode::decode(raw);
        if ino < self.vol.geo.first_ino && ino != ROOT_INO {
            return self.scan_reserved(ino, &original);
        }
        let mut inode = original.clone();
        if inode.links == 0 {
            // A deletion time below the inode count reads as a list of
            // orphans to other tools.
            let low = inode.dtime != 0 && inode.dtime < self.vol.geo.inodes;
            if low {
                problem!(self, "Inode {ino} has an impossible deletion time");
                inode.dtime = self.vol.dtime();
                self.vol.store_inode(ino, &inode)?;
            }
            if inode.mode != 0 && inode.dtime == 0 {
                problem!(self, "Inode {ino} was deleted but not released");
                inode.block = [0; N_BLOCKS];
                inode.size = 0;
                inode.sectors = 0;
                inode.file_acl = 0;
                inode.dtime = self.vol.dtime();
                self.vol.store_inode(ino, &inode)?;
            }
            return Ok(());
        }
        if inode.file_type() == 0 || (ino == ROOT_INO && !inode.is_dir()) {
            problem!(self, "Inode {ino} has an impossible type");
            return self.vol.store_new_inode(ino, &Inode::default());
        }
        if inode.dtime != 0 {
            problem!(self, "Inode {ino} is in use but has a deletion time");
            inode.dtime = 0;
        }
        self.scan_fields(ino, raw, &mut inode)?;

        if inode.file_acl != 0 {
            self.scan_xattr(ino, &mut inode)?;
        }
        let bs = self.vol.geo.block_size;
        let keep = match inode.kind_bits() {
            S_IFREG | S_IFDIR => self.scan_file(ino, &mut inode)?,
            S_IFLNK => self.scan_symlink(ino, &mut inode)?,
            _ => {
                let acl = inode.acl_sectors(bs);
                // The first two pointers of a device hold its number. A pipe
                // or socket has none. A number that leads to a directory block
                // shows that the type of a directory was damaged, and other
                // tools notice that too.
                let device = matches!(inode.kind_bits(), S_IFCHR | S_IFBLK);
                let words = if device && !self.holds_records(inode.block[0])? {
                    2
                } else {
                    0
                };
                if inode.size != 0
                    || inode.sectors != acl
                    || inode.block[words..].iter().any(|&b| b != 0)
                {
                    problem!(self, "Special file in inode {ino} has a size or blocks");
                    inode.size = 0;
                    inode.sectors = acl;
                    inode.block[words..].fill(0);
                }
                true
            }
        };
        if !keep {
            if let Some(n) = self.xattrs.get_mut(&inode.file_acl) {
                *n -= 1;
            }
            inode = Inode {
                links: 0,
                size: 0,
                sectors: 0,
                file_acl: 0,
                block: [0; N_BLOCKS],
                dtime: self.vol.dtime(),
                ..inode
            };
            return self.vol.store_inode(ino, &inode);
        }
        if inode != original {
            self.vol.store_inode(ino, &inode)?;
        }
        self.nodes.insert(
            ino,
            Node {
                dir: inode.is_dir(),
                kind: inode.file_type(),
                refs: 0,
            },
        );
        Ok(())
    }

    /// Whether `b` is a data block that reads as a chain of directory records.
    fn holds_records(&mut self, b: u32) -> Result<bool> {
        if !self.vol.valid_block(b) {
            return Ok(false);
        }
        let filetype = self.vol.geo.filetype;
        let data = self.vol.store.get(b)?;
        let mut off = 0;
        while off < data.len() {
            match parse(data, off, filetype) {
                Some(r) => off += r.len,
                None => return Ok(false),
            }
        }
        Ok(true)
    }

    /// Flags and fields that have to be zero or small.
    fn scan_fields(&mut self, ino: u32, raw: &[u8], inode: &mut Inode) -> Result<()> {
        let index = inode.is_dir() && self.vol.sb.compat() & COMPAT_DIR_INDEX != 0;
        let allowed = KNOWN_FLAGS | if index { INDEX_FL } else { 0 };
        // Immutable and append only mean nothing for links and special files.
        let allowed = if inode.is_reg() || inode.is_dir() {
            allowed
        } else {
            allowed & !(IMMUTABLE_FL | APPEND_FL)
        };
        if inode.flags & !allowed != 0 {
            problem!(self, "Inode {ino} has flags that do not apply");
            inode.flags &= allowed;
        }
        // Only a regular file has the upper half of a size at 108.
        let high_size = if inode.is_reg() { 112 } else { 108 };
        if raw[high_size..120].iter().any(|&c| c != 0) {
            problem!(self, "Inode {ino} has values in unused fields");
            let zeros = [0; 12];
            self.clear_raw(ino, high_size..120, &zeros[..120 - high_size])?;
        }
        if raw.len() > 128 {
            let extra = usize::from(get16(raw, 128));
            if extra > raw.len() - 128 || !extra.is_multiple_of(4) {
                problem!(self, "Inode {ino} has a bad extra size");
                self.clear_raw(ino, 128..130, &EXTRA_ISIZE.to_le_bytes())?;
            }
        }
        Ok(())
    }

    fn scan_xattr(&mut self, ino: u32, inode: &mut Inode) -> Result<()> {
        let b = inode.file_acl;
        let known = self.xattrs.contains_key(&b);
        let mut good = self.vol.sb.compat() & COMPAT_EXT_ATTR != 0
            && self.vol.valid_block(b)
            && (known || !self.is_used(b));
        if good && !known {
            // The header names the format and says the block stands alone.
            let data = self.vol.store.get(b)?;
            good = get32(data, 0) == XATTR_MAGIC && get32(data, 8) == 1;
        }
        if good {
            self.mark(b);
            *self.xattrs.entry(b).or_insert(0) += 1;
        } else {
            problem!(self, "Inode {ino} has a bad attribute block");
            let sectors = self.vol.geo.sectors_per_block();
            inode.sectors = inode.sectors.saturating_sub(sectors);
            inode.file_acl = 0;
        }
        Ok(())
    }

    /// Checks one block pointer and everything below it. Returns what the
    /// pointer should hold.
    fn walk(&mut self, t: &mut Tree, at: At, b: u32, depth: u32, base: u64) -> Result<u32> {
        if b == 0 {
            return Ok(0);
        }
        let ino = t.ino;
        if base >= t.limit {
            problem!(self, "Inode {ino} has blocks past its end");
            return Ok(0);
        }
        if !self.vol.valid_block(b) {
            problem!(self, "Inode {ino} points outside the data area");
            return Ok(0);
        }
        if self.is_used(b) {
            self.report.shared_blocks += 1;
            problem!(self, "Block {b} is used twice, again by inode {ino}");
            if depth > 0 || self.shared.len() >= MAX_COPIES {
                return Ok(0);
            }
            self.shared.push((ino, at));
        }
        self.mark(b);
        t.blocks += 1;
        if depth == 0 {
            t.data_blocks += 1;
            t.last = t.last.max(Some(base));
            return Ok(b);
        }
        let p = self.vol.geo.pointers();
        let span = p.pow(depth - 1);
        let data = self.vol.store.get(b)?.to_vec();
        for i in 0..p {
            let child = get32(&data, i as usize * 4);
            let slot = At::Block(b, i as usize);
            let new = self.walk(t, slot, child, depth - 1, base + i * span)?;
            if new != child {
                put32(self.vol.store.get_mut(b)?, i as usize * 4, new);
                self.vol.store.write_back(b)?;
            }
        }
        Ok(b)
    }

    fn walk_inode(&mut self, ino: u32, inode: &mut Inode, limit: u64) -> Result<Tree> {
        let mut t = Tree {
            ino,
            limit,
            blocks: 0,
            data_blocks: 0,
            last: None,
        };
        let p = self.vol.geo.pointers();
        let mut base = 0;
        for (slot, held) in inode.block.iter_mut().enumerate() {
            let depth = (slot + 1).saturating_sub(NDIR) as u32;
            *held = self.walk(&mut t, At::Inode(slot), *held, depth, base)?;
            base += p.pow(depth);
        }
        Ok(t)
    }

    fn fix_sectors(&mut self, ino: u32, inode: &mut Inode, blocks: u32) {
        let sectors = blocks
            .saturating_mul(self.vol.geo.sectors_per_block())
            .saturating_add(inode.acl_sectors(self.vol.geo.block_size));
        if inode.sectors != sectors {
            problem!(self, "Inode {ino} has a wrong block count");
            inode.sectors = sectors;
        }
    }

    /// Regular files and directories. False when the inode has to go.
    fn scan_file(&mut self, ino: u32, inode: &mut Inode) -> Result<bool> {
        let bs = self.vol.geo.block_size as u64;
        let limit = if inode.is_dir() {
            u64::from(self.vol.geo.blocks)
        } else {
            let max = self.vol.geo.max_file_size();
            if inode.size > max {
                problem!(self, "Inode {ino} is larger than a file can be");
                inode.size = max;
            }
            if inode.size > i32::MAX as u64 && self.vol.sb.ro_compat() & RO_LARGE_FILE == 0 {
                problem!(self, "Inode {ino} needs the large file feature");
                self.vol
                    .sb
                    .set_ro_compat(self.vol.sb.ro_compat() | RO_LARGE_FILE);
            }
            inode.size.div_ceil(bs)
        };
        let t = self.walk_inode(ino, inode, limit)?;
        self.fix_sectors(ino, inode, t.blocks);
        if inode.is_dir() {
            let Some(last) = t.last else {
                problem!(self, "Directory in inode {ino} has no blocks");
                return Ok(false);
            };
            if inode.size != (last + 1) * bs {
                problem!(self, "Directory in inode {ino} has a wrong size");
                inode.size = (last + 1) * bs;
            }
            if t.data_blocks != last + 1 {
                problem!(self, "Directory in inode {ino} has holes");
                self.holes.insert(ino);
            }
        }
        Ok(true)
    }

    fn scan_symlink(&mut self, ino: u32, inode: &mut Inode) -> Result<bool> {
        let bs = self.vol.geo.block_size;
        let len = inode.size as usize;
        let ends_at = |data: &[u8]| data.iter().position(|&c| c == 0).unwrap_or(data.len());
        let good = if inode.size == 0 || inode.size >= bs as u64 {
            false
        } else if inode.is_fast_symlink(bs) {
            ends_at(&inode.block_bytes()) == len
        } else {
            let b = inode.block[0];
            let good = inode.block[1..] == [0; N_BLOCKS - 1]
                && self.vol.valid_block(b)
                && !self.is_used(b)
                && ends_at(self.vol.store.get(b)?) == len;
            if good {
                self.mark(b);
                self.fix_sectors(ino, inode, 1);
            }
            good
        };
        if !good {
            problem!(self, "Symbolic link in inode {ino} is damaged");
        }
        Ok(good)
    }

    fn check_xattr_counts(&mut self) -> Result<()> {
        let all: Vec<(u32, u32)> = self.xattrs.iter().map(|(&b, &n)| (b, n)).collect();
        for (b, n) in all {
            if n == 0 {
                // Its only user was cleared.
                let at = b as usize / 8;
                self.used[at] &= !(1 << (b % 8));
            } else if get32(self.vol.store.get(b)?, 4) != n {
                problem!(self, "Attribute block {b} has a wrong user count");
                put32(self.vol.store.get_mut(b)?, 4, n);
                self.vol.store.write_back(b)?;
            }
        }
        Ok(())
    }

    // Pass 2: bitmaps and counters.

    fn write_map(&mut self, block: u32, map: &[u8]) -> Result<bool> {
        if self.vol.store.get(block)? == map {
            return Ok(false);
        }
        self.vol.store.get_mut(block)?.copy_from_slice(map);
        self.vol.store.write_back(block)?;
        Ok(true)
    }

    fn rebuild_bitmaps(&mut self) -> Result<()> {
        let geo = self.vol.geo.clone();
        let bits = geo.block_size as u32 * 8;
        let (mut free_blocks, mut free_inodes) = (0, 0);
        for g in 0..geo.groups {
            let old = self.vol.desc(g);
            let mut map = self.vol.zero_block();
            let len = geo.group_len(g);
            let mut used = 0;
            for i in 0..bits {
                if i >= len {
                    set_bit(&mut map, i);
                } else if self.is_used(geo.group_first(g) + i) {
                    set_bit(&mut map, i);
                    used += 1;
                }
            }
            if self.write_map(old.block_bitmap, &map)? {
                problem!(self, "The block bitmap of group {g} is wrong");
            }
            map.fill(0);
            let (mut inodes, mut dirs) = (0, 0);
            for i in 0..bits {
                if i >= geo.inodes_per_group {
                    set_bit(&mut map, i);
                    continue;
                }
                let Some(ino) = g
                    .checked_mul(geo.inodes_per_group)
                    .and_then(|base| base.checked_add(i))
                    .and_then(|v| v.checked_add(1))
                else {
                    set_bit(&mut map, i);
                    continue;
                };
                let node = self.nodes.get(&ino);
                if ino < geo.first_ino || node.is_some() {
                    set_bit(&mut map, i);
                    inodes += 1;
                    dirs += u32::from(node.is_some_and(|n| n.dir));
                }
            }
            if self.write_map(old.inode_bitmap, &map)? {
                problem!(self, "The inode bitmap of group {g} is wrong");
            }
            let new = Desc {
                free_blocks: (len - used) as u16,
                free_inodes: (geo.inodes_per_group - inodes) as u16,
                used_dirs: dirs as u16,
                ..old
            };
            if new != old {
                problem!(self, "The counters of group {g} are wrong");
                self.vol.set_desc(g, new);
            }
            free_blocks += len - used;
            free_inodes += geo.inodes_per_group - inodes;
        }
        let sb = &mut self.vol.sb;
        if sb.free_blocks() != free_blocks || sb.free_inodes() != free_inodes {
            sb.set_free_blocks(free_blocks);
            sb.set_free_inodes(free_inodes);
            problem!(self, "The free counts in the superblock are wrong");
        }
        if self.vol.sb.r_blocks_count() > geo.blocks / 2 {
            problem!(self, "Too many blocks are reserved");
            self.vol.sb.set_r_blocks_count(geo.blocks / 20);
        }
        Ok(())
    }

    /// Gives every second owner of a block its own copy.
    fn copy_shared(&mut self) -> Result<()> {
        for (ino, at) in core::mem::take(&mut self.shared) {
            let mut inode = self.vol.load_inode(ino)?;
            let old = match at {
                At::Inode(i) => inode.block[i],
                At::Block(b, i) => get32(self.vol.store.get(b)?, i * 4),
            };
            if old == 0 {
                continue;
            }
            let new = match self.vol.alloc_block(old, true, 1) {
                Ok(new) => {
                    let data = self.vol.store.get(old)?.to_vec();
                    self.vol.store.zeroed(new)?.copy_from_slice(&data);
                    self.vol.store.write_back(new)?;
                    self.mark(new);
                    new
                }
                Err(Errno::ENOSPC) => {
                    let sectors = self.vol.geo.sectors_per_block();
                    inode.sectors = inode.sectors.saturating_sub(sectors);
                    if inode.is_dir() {
                        self.holes.insert(ino);
                    }
                    0
                }
                Err(e) => return Err(e),
            };
            match at {
                At::Inode(i) => inode.block[i] = new,
                At::Block(b, i) => {
                    put32(self.vol.store.get_mut(b)?, i * 4, new);
                    self.vol.store.write_back(b)?;
                }
            }
            self.vol.store_inode(ino, &inode)?;
            self.vol.commit_bitmaps()?;
        }
        Ok(())
    }

    /// Gives every hole in a directory an empty block. A directory with more
    /// holes than damage can explain is cut at that point instead, or a bad
    /// pointer far out would fill the volume with empty blocks.
    fn fill_holes(&mut self) -> Result<()> {
        let bs = self.vol.geo.block_size as u64;
        for ino in core::mem::take(&mut self.holes) {
            let mut inode = self.vol.load_inode(ino)?;
            let mut filled = 0;
            for lblk in 0..inode.size / bs {
                if self.vol.bmap(&inode, lblk)? != 0 {
                    continue;
                }
                if filled < MAX_FILLED && self.fill_hole(ino, &mut inode, lblk)? {
                    filled += 1;
                    continue;
                }
                // What follows the hole cannot stay. Cutting it also makes room.
                let from = lblk.max(1);
                inode.size = from * bs;
                self.vol.shrink(ino, &mut inode, from)?;
                if lblk == 0 && !self.fill_hole(ino, &mut inode, 0)? {
                    if ino == ROOT_INO {
                        return Err(Errno::ENOSPC);
                    }
                    self.release(ino)?;
                }
                break;
            }
        }
        Ok(())
    }

    /// Puts one empty directory block at `lblk`. False when the volume is full.
    fn fill_hole(&mut self, ino: u32, inode: &mut Inode, lblk: u64) -> Result<bool> {
        let bs = self.vol.geo.block_size;
        let goal = self.vol.goal_for(ino, inode, lblk)?;
        let mut al = Alloc::new(goal, true, 1);
        match self.vol.bmap_alloc(inode, &mut al, lblk) {
            Ok((b, _)) => {
                put16(self.vol.store.zeroed(b)?, 4, bs as u16);
                self.vol.store.write_back(b)?;
                self.vol.commit_mapping(&mut al)?;
                inode.flags &= !INDEX_FL;
                self.vol.store_inode(ino, inode)?;
                Ok(true)
            }
            Err(Errno::ENOSPC) => Ok(false),
            Err(e) => Err(e),
        }
    }

    fn check_root(&mut self) -> Result<()> {
        if self.nodes.contains_key(&ROOT_INO) {
            return Ok(());
        }
        problem!(self, "The root directory is missing");
        make_root(&mut self.vol)?;
        self.nodes.insert(
            ROOT_INO,
            Node {
                dir: true,
                kind: 2,
                refs: 0,
            },
        );
        Ok(())
    }

    // Pass 3: directory structure.

    /// Makes the first block of a directory start with "." and "..".
    fn check_dots(&mut self, ino: u32, data: &mut [u8]) {
        let filetype = self.vol.geo.filetype;
        let dot = parse(data, 0, filetype)
            .filter(|r| r.ino == ino && r.len == 12 && r.name(data) == b".")
            .is_some_and(|_| data[9] == 0);
        let dotdot = dot
            && parse(data, 12, filetype)
                .filter(|r| r.ino != 0 && r.name(data) == b"..")
                .is_some_and(|_| data[12 + 10] == 0);
        if dotdot {
            return;
        }
        problem!(self, "Directory in inode {ino} lacks its dot entries");
        let mut others = Vec::new();
        let mut off = 0;
        while let Some(r) = parse(data, off, filetype) {
            let name = if r.ino == 0 { &[][..] } else { r.name(data) };
            if !name.is_empty() && name != b"." && name != b".." {
                others.push((r.ino, name.to_vec(), r.kind));
            }
            off += r.len;
        }
        data.copy_from_slice(&self.vol.dot_block(ino, ROOT_INO));
        let mut last = 12;
        for (child, name, kind) in others {
            let used = needed(if last == 12 {
                2
            } else {
                usize::from(data[last + 6])
            });
            let room = data.len() - last - used;
            if room < needed(name.len()) {
                break;
            }
            put16(data, last + 4, used as u16);
            last += used;
            put_record(data, last, child, room, &name, kind, filetype);
        }
    }

    /// Repairs the records of one directory block and counts the names.
    fn check_block(
        &mut self,
        dir: u32,
        block: u32,
        first: bool,
        names: &mut BTreeSet<Vec<u8>>,
        parents: &mut BTreeMap<u32, Vec<(u32, u32, usize)>>,
    ) -> Result<()> {
        let filetype = self.vol.geo.filetype;
        let mut data = self.vol.store.get(block)?.to_vec();
        if first {
            self.check_dots(dir, &mut data);
        }
        let mut off = 0;
        let mut previous = None;
        let mut index = 0;
        while off < data.len() {
            let parsed = parse(&data, off, filetype).filter(|r| {
                // An unused record still has to hold its name.
                r.ino != 0 || !filetype || 8 + usize::from(data[off + 6]) <= r.len
            });
            let Some(r) = parsed else {
                problem!(self, "Directory in inode {dir} has a broken record");
                match previous {
                    Some(p) => {
                        let rest = (data.len() - p) as u16;
                        put16(&mut data, p + 4, rest);
                    }
                    None => {
                        let rest = data.len() as u16;
                        data[..8].fill(0);
                        put16(&mut data, 4, rest);
                    }
                }
                break;
            };
            let dot = first && index < 2;
            previous = Some(off);
            off += r.len;
            index += 1;
            if r.ino == 0 || dot {
                continue;
            }
            let name = r.name(&data).to_vec();
            let bad_name = name.is_empty()
                || name == b"."
                || name == b".."
                || name.contains(&b'/')
                || name.contains(&0);
            let node = self.nodes.get(&r.ino);
            let fault = if bad_name {
                Some("a bad name")
            } else if r.ino == ROOT_INO || node.is_none() {
                Some("a name without a file")
            } else if !names.insert(name) {
                Some("a name twice")
            } else {
                None
            };
            if let Some(fault) = fault {
                problem!(self, "Directory in inode {dir} has {fault}");
                put32(&mut data, r.off, 0);
                continue;
            }
            // The node exists, that was checked just above.
            let Some(node) = self.nodes.get_mut(&r.ino) else {
                continue;
            };
            node.refs += 1;
            let (kind, is_dir) = (node.kind, node.dir);
            if filetype && r.kind != kind {
                problem!(self, "Directory in inode {dir} has a wrong file type");
                data[r.off + 7] = kind;
            }
            if is_dir {
                parents.entry(r.ino).or_default().push((dir, block, r.off));
            }
        }
        if self.vol.store.get(block)? != data.as_slice() {
            self.vol.store.get_mut(block)?.copy_from_slice(&data);
            self.vol.store.write_back(block)?;
            // A hash index made by another tool may no longer match.
            let mut inode = self.vol.load_inode(dir)?;
            if inode.flags & INDEX_FL != 0 {
                inode.flags &= !INDEX_FL;
                self.vol.store_inode(dir, &inode)?;
            }
        }
        Ok(())
    }

    /// What ".." of a directory holds now.
    fn dotdot(&mut self, dir: u32) -> Result<u32> {
        let inode = self.vol.load_inode(dir)?;
        let b = self.vol.dir_block(&inode, 0)?;
        Ok(get32(self.vol.store.get(b)?, 12))
    }

    fn remove_entry(&mut self, block: u32, off: usize, child: u32) -> Result<()> {
        put32(self.vol.store.get_mut(block)?, off, 0);
        if let Some(n) = self.nodes.get_mut(&child) {
            n.refs -= 1;
        }
        self.vol.store.write_back(block)
    }

    /// Reads all directories. Returns the parent of every directory that has a
    /// name, after removing extra names and breaking loops.
    fn check_directories(&mut self) -> Result<BTreeMap<u32, u32>> {
        let dirs: Vec<u32> = self
            .nodes
            .iter()
            .filter(|(_, n)| n.dir)
            .map(|(&i, _)| i)
            .collect();
        let mut names_of = BTreeMap::new();
        for &dir in &dirs {
            let inode = self.vol.load_inode(dir)?;
            let mut names = BTreeSet::new();
            for lblk in 0..self.vol.dir_blocks(&inode)? {
                let b = self.vol.dir_block(&inode, lblk)?;
                self.check_block(dir, b, lblk == 0, &mut names, &mut names_of)?;
            }
        }

        let mut parent = BTreeMap::new();
        let mut entry = BTreeMap::new();
        for (child, list) in names_of {
            let dotdot = self.dotdot(child)?;
            let keep = list.iter().position(|e| e.0 == dotdot).unwrap_or(0);
            for (i, &(dir, block, off)) in list.iter().enumerate() {
                if i == keep {
                    parent.insert(child, dir);
                    entry.insert(child, (block, off));
                } else {
                    problem!(self, "Directory in inode {child} has two names");
                    self.remove_entry(block, off, child)?;
                }
            }
        }

        // Directories that cannot be reached from the root either hang below
        // one without a name, or form a loop.
        let mut settled = BTreeSet::from([ROOT_INO]);
        for &dir in &dirs {
            let mut chain = BTreeSet::new();
            let mut at = dir;
            while !settled.contains(&at) {
                if !chain.insert(at) {
                    problem!(self, "Directory in inode {at} is part of a loop");
                    if let (Some(_), Some(&(block, off))) = (parent.remove(&at), entry.get(&at)) {
                        self.remove_entry(block, off, at)?;
                    }
                    break;
                }
                match parent.get(&at) {
                    Some(&up) => at = up,
                    None => break,
                }
            }
            settled.extend(chain);
        }
        Ok(parent)
    }

    // Pass 4: files without a name.

    fn release(&mut self, ino: u32) -> Result<()> {
        self.vol.release_inode(ino)?;
        self.nodes.remove(&ino);
        Ok(())
    }

    fn make_lost_found(&mut self) -> Result<u32> {
        let ino = self.vol.alloc_inode(ROOT_INO, true)?;
        let mut inode = Inode {
            mode: S_IFDIR | 0o700,
            atime: self.vol.now,
            ctime: self.vol.now,
            mtime: self.vol.now,
            crtime: self.vol.now,
            links: 2,
            size: self.vol.geo.block_size as u64,
            ..Inode::default()
        };
        let goal = self.vol.goal_for(ino, &inode, 0)?;
        let mut al = Alloc::new(goal, true, 1);
        let made = self
            .vol
            .bmap_alloc(&mut inode, &mut al, 0)
            .and_then(|(b, _)| {
                let data = self.vol.dot_block(ino, ROOT_INO);
                self.vol.store.zeroed(b)?.copy_from_slice(&data);
                self.vol.store.write_back(b)?;
                self.vol.commit_mapping(&mut al)?;
                self.vol.store_new_inode(ino, &inode)?;
                self.vol.dir_insert(ROOT_INO, b"lost+found", ino, 2)
            });
        if let Err(e) = made {
            self.vol.store_new_inode(ino, &inode)?;
            self.vol.release_inode(ino)?;
            return Err(e);
        }
        self.nodes.insert(
            ino,
            Node {
                dir: true,
                kind: 2,
                refs: 1,
            },
        );
        Ok(ino)
    }

    /// Removes a `lost+found` that is not a directory. What it named is then
    /// reconnected like any other file without a name.
    fn clear_lost_found_name(&mut self) -> Result<()> {
        let root = self.vol.load_inode(ROOT_INO)?;
        if let Some(f) = self.vol.dir_find(&root, b"lost+found")?
            && self.nodes.get(&f.ino).is_none_or(|n| !n.dir)
        {
            problem!(self, "The name lost+found is not a directory");
            self.vol.dir_delete(ROOT_INO, f)?;
            if let Some(n) = self.nodes.get_mut(&f.ino) {
                n.refs = n.refs.saturating_sub(1);
            }
        }
        Ok(())
    }

    /// The directory for reconnected files, made when it is missing.
    fn lost_found(&mut self, parent: &mut BTreeMap<u32, u32>) -> Result<Option<u32>> {
        let root = self.vol.load_inode(ROOT_INO)?;
        if let Some(f) = self.vol.dir_find(&root, b"lost+found")? {
            return Ok(Some(f.ino));
        }
        problem!(self, "The directory lost+found is missing");
        match self.make_lost_found() {
            Ok(ino) => {
                parent.insert(ino, ROOT_INO);
                Ok(Some(ino))
            }
            Err(Errno::ENOSPC) => {
                self.report.unfixed += 1;
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    /// Releases empty files without a name and names the others.
    fn reconnect(&mut self, parent: &mut BTreeMap<u32, u32>) -> Result<()> {
        self.clear_lost_found_name()?;
        let lonely: Vec<u32> = self
            .nodes
            .iter()
            .filter(|&(&i, n)| i != ROOT_INO && n.refs == 0)
            .map(|(&i, _)| i)
            .collect();
        let mut keep = Vec::new();
        for ino in lonely {
            let inode = self.vol.load_inode(ino)?;
            let bs = self.vol.geo.block_size;
            let empty = if inode.is_dir() {
                self.vol.dir_is_empty(&inode)?
            } else {
                inode.size == 0 && inode.sectors == inode.acl_sectors(bs)
            };
            if empty {
                problem!(self, "Inode {ino} was empty and had no name");
                self.release(ino)?;
            } else {
                keep.push(ino);
            }
        }
        // Looked for even when nothing is lost, other tools expect it.
        let target = self.lost_found(parent)?;
        for ino in keep {
            problem!(self, "Inode {ino} has no name");
            // It may be the lost+found that was just found again.
            if self.nodes.get(&ino).is_none_or(|n| n.refs != 0) {
                continue;
            }
            let Some(target) = target else {
                self.report.unfixed += 1;
                continue;
            };
            let dir = self.vol.load_inode(target)?;
            let mut name = format!("#{ino}");
            let mut n = 0;
            while self.vol.dir_find(&dir, name.as_bytes())?.is_some() {
                n += 1;
                name = format!("#{ino}.{n}");
            }
            let kind = self.nodes.get(&ino).map_or(0, |n| n.kind);
            match self.vol.dir_insert(target, name.as_bytes(), ino, kind) {
                Ok(()) => {
                    self.report.reconnected += 1;
                    if let Some(node) = self.nodes.get_mut(&ino) {
                        node.refs += 1;
                        if node.dir {
                            parent.insert(ino, target);
                        }
                    }
                }
                Err(Errno::ENOSPC) => {
                    self.report.unfixed += 1;
                    self.vol.commit_bitmaps()?;
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    // Pass 5: ".." and link counts.

    fn check_links(&mut self, parent: &BTreeMap<u32, u32>) -> Result<()> {
        let dirs: Vec<u32> = self
            .nodes
            .iter()
            .filter(|(_, n)| n.dir)
            .map(|(&i, _)| i)
            .collect();
        for dir in dirs {
            // "." names the directory itself.
            if let Some(n) = self.nodes.get_mut(&dir) {
                n.refs += 1;
            }
            let held = self.dotdot(dir)?;
            let want = if dir == ROOT_INO {
                Some(ROOT_INO)
            } else {
                parent.get(&dir).copied()
            };
            let up = match want {
                Some(up) => {
                    if held != up {
                        problem!(self, "Directory in inode {dir} has a wrong parent entry");
                        let inode = self.vol.load_inode(dir)?;
                        let b = self.vol.dir_block(&inode, 0)?;
                        put32(self.vol.store.get_mut(b)?, 12, up);
                        self.vol.store.write_back(b)?;
                    }
                    up
                }
                None => held,
            };
            if let Some(n) = self.nodes.get_mut(&up) {
                n.refs += 1;
            }
        }
        let counts: Vec<(u32, u32)> = self.nodes.iter().map(|(&i, n)| (i, n.refs)).collect();
        for (ino, refs) in counts {
            let mut inode = self.vol.load_inode(ino)?;
            let refs = refs.min(u32::from(u16::MAX)) as u16;
            if refs != 0 && inode.links != refs {
                problem!(self, "Inode {ino} has a wrong link count");
                inode.links = refs;
                self.vol.store_inode(ino, &inode)?;
            }
        }
        Ok(())
    }

    fn run(&mut self) -> Result<()> {
        self.mark_metadata();
        self.scan_inodes()?;
        self.check_xattr_counts()?;
        self.rebuild_bitmaps()?;
        self.copy_shared()?;
        self.check_root()?;
        self.fill_holes()?;
        let mut parent = self.check_directories()?;
        self.reconnect(&mut parent)?;
        self.check_links(&parent)?;
        self.vol.commit_bitmaps()?;
        self.vol.flush_inodes()?;
        self.vol.store.flush_dirty()
    }
}

/// Checks the file system on `dev`, which must not be mounted. With `repair`
/// every problem in the report is fixed, apart from those counted in
/// [`Report::unfixed`].
///
/// Fails with `EINVAL` when there is no superblock to start from and with
/// `EOPNOTSUPP` for features this code does not know.
pub fn check(dev: Arc<dyn BlockDevice>, repair: bool) -> Result<Report> {
    if repair && dev.read_only() {
        return Err(Errno::EROFS);
    }
    let mut report = Report::default();
    let mut vol = open(dev, repair, &mut report)?;
    let state = vol.sb.state();
    report.was_clean = state & STATE_VALID != 0 && state & STATE_ERROR == 0;
    vol.now = i64::from(vol.sb.wtime()) * 1_000_000_000;
    let used_len = (vol.geo.blocks as usize / 8)
        .checked_add(1)
        .ok_or(Errno::ENOMEM)?;
    let mut used = Vec::new();
    used.try_reserve_exact(used_len)
        .map_err(|_| Errno::ENOMEM)?;
    used.resize(used_len, 0);
    let mut checker = Checker {
        vol,
        report,
        used,
        nodes: BTreeMap::new(),
        xattrs: BTreeMap::new(),
        shared: Vec::new(),
        holes: BTreeSet::new(),
        walked: BTreeSet::new(),
    };
    checker.run()?;

    let Checker {
        mut vol,
        mut report,
        nodes,
        ..
    } = checker;
    report.directories = nodes.values().filter(|n| n.dir).count() as u32;
    report.files = nodes.len() as u32 - report.directories;
    report.used_blocks = vol.geo.blocks - vol.geo.first_data_block - vol.sb.free_blocks();
    if repair {
        vol.write_descriptors()?;
        vol.store.disk.flush()?;
        let state = if report.unfixed == 0 {
            STATE_VALID
        } else {
            STATE_ERROR
        };
        vol.sb.set_state(state);
        vol.sb.set_last_orphan(0);
        vol.write_superblock()?;
        vol.store.disk.flush()?;
        report.repaired = report.problem_count > 0;
    }
    Ok(report)
}
