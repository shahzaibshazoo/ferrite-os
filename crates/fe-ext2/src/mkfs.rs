//! Creating an empty file system.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use fe_abi::{Errno, Result};
use fe_hal::BlockDevice;

use crate::disk::{Disk, Store};
use crate::layout::*;
use crate::volume::{Desc, Volume, set_bit};

/// Settings for [`mkfs`].
#[derive(Clone, Debug)]
pub struct MkfsOptions {
    /// 1024, 2048 or 4096.
    pub block_size: u32,
    /// 128 or 256. Only 256 byte inodes hold nanoseconds and times after 2038.
    pub inode_size: u16,
    /// One inode is made for this many bytes of the device.
    pub bytes_per_inode: u32,
    /// Share of the blocks that only the superuser may fill, at most 50.
    pub reserved_percent: u8,
    /// Volume label, at most 16 bytes.
    pub label: String,
    /// Random bytes for the volume identifier.
    pub uuid: [u8; 16],
    /// Current time in nanoseconds since 1970, 0 when the clock is not set.
    pub now: i64,
}

impl Default for MkfsOptions {
    fn default() -> MkfsOptions {
        MkfsOptions {
            block_size: 4096,
            inode_size: 256,
            bytes_per_inode: 16384,
            reserved_percent: 5,
            label: String::new(),
            uuid: [0; 16],
            now: 0,
        }
    }
}

/// The smallest last group worth keeping, in blocks beyond its own metadata.
const MIN_DATA: u32 = 50;

struct Plan {
    blocks: u32,
    groups: u32,
    bpg: u32,
    ipg: u32,
    first: u32,
    gdt_blocks: u32,
    itb: u32,
}

fn plan(bytes: u64, o: &MkfsOptions) -> Result<Plan> {
    let bs = o.block_size;
    let first = u32::from(bs == 1024);
    let bpg = bs * 8;
    let mut blocks = u32::try_from(bytes / u64::from(bs)).unwrap_or(u32::MAX);
    // Inodes per group fill whole table blocks and whole bitmap bytes.
    let step = (bs / u32::from(o.inode_size)).max(8);
    loop {
        if blocks <= first + MIN_DATA {
            return Err(Errno::ENOSPC);
        }
        let groups = (blocks - first).div_ceil(bpg);
        let wanted = u64::from(blocks) * u64::from(bs) / u64::from(o.bytes_per_inode);
        let ipg = u32::try_from(wanted.div_ceil(u64::from(groups)))
            .unwrap_or(u32::MAX)
            .clamp(FIRST_INO + 5, bpg)
            .next_multiple_of(step)
            .min(bpg)
            // The total has to fit into 32 bits.
            .min(u32::MAX / groups / step * step);
        let gdt_blocks = (groups * DESC_SIZE as u32).div_ceil(bs);
        let itb = (ipg * u32::from(o.inode_size)).div_ceil(bs);
        let plan = Plan {
            blocks,
            groups,
            bpg,
            ipg,
            first,
            gdt_blocks,
            itb,
        };
        let last_len = blocks - first - (groups - 1) * bpg;
        // Assume the last group carries a superblock copy, which is the
        // larger of the two cases.
        if last_len >= 3 + gdt_blocks + itb + MIN_DATA {
            return Ok(plan);
        }
        if groups == 1 {
            return Err(Errno::ENOSPC);
        }
        blocks = first + (groups - 1) * bpg;
    }
}

/// Writes a new file system with an empty root and `lost+found` over whatever
/// is on the device.
///
/// Fails with `EINVAL` for bad options and `ENOSPC` when the device is too
/// small.
pub fn mkfs(dev: Arc<dyn BlockDevice>, options: &MkfsOptions) -> Result<()> {
    let bs = options.block_size;
    if !matches!(bs, 1024 | 2048 | 4096)
        || !matches!(options.inode_size, 128 | 256)
        || options.bytes_per_inode < 1024
        || options.reserved_percent > 50
        || options.label.len() > 16
    {
        return Err(Errno::EINVAL);
    }
    if dev.read_only() {
        return Err(Errno::EROFS);
    }
    let mut disk = Disk::new(dev)?;
    let p = plan(disk.bytes(), options)?;
    let secs = (options.now / 1_000_000_000).clamp(0, i64::from(u32::MAX)) as u32;

    // An old superblock must not describe a half written volume, and no copy
    // of an old one may be left for a later repair to pick up.
    disk.write_at(0, &[0; 2048])?;
    for (_, _, at) in backup_places() {
        if at + SUPER_SIZE as u64 <= disk.bytes() {
            disk.write_at(at, &[0; SUPER_SIZE])?;
        }
    }
    disk.flush()?;
    disk.block_size = bs as usize;

    let mut sb = Superblock::zeroed();
    sb.set_magic(MAGIC);
    sb.set_rev_level(1);
    sb.set_log_block_size(bs.trailing_zeros() - 10);
    sb.set_log_frag_size(bs.trailing_zeros() - 10);
    sb.set_blocks_count(p.blocks);
    sb.set_inodes_count(p.ipg * p.groups);
    sb.set_r_blocks_count((u64::from(p.blocks) * u64::from(options.reserved_percent) / 100) as u32);
    sb.set_first_data_block(p.first);
    sb.set_blocks_per_group(p.bpg);
    sb.set_frags_per_group(p.bpg);
    sb.set_inodes_per_group(p.ipg);
    sb.set_wtime(secs);
    sb.set_lastcheck(secs);
    sb.set_max_mnt_count(u16::MAX);
    // On errors: continue.
    sb.set_errors(1);
    put32(&mut sb.0, 84, FIRST_INO);
    put16(&mut sb.0, 88, options.inode_size);
    put32(&mut sb.0, 96, INCOMPAT_FILETYPE);
    sb.set_ro_compat(RO_SPARSE_SUPER | RO_LARGE_FILE);
    let mut uuid = options.uuid;
    uuid[6] = uuid[6] & 0x0F | 0x40;
    uuid[8] = uuid[8] & 0x3F | 0x80;
    sb.0[104..120].copy_from_slice(&uuid);
    sb.0[120..120 + options.label.len()].copy_from_slice(options.label.as_bytes());
    sb.0[236..252].copy_from_slice(&uuid);
    sb.0[252] = 1;
    put32(&mut sb.0, 264, secs);
    if options.inode_size > 128 {
        put16(&mut sb.0, 348, EXTRA_ISIZE);
        put16(&mut sb.0, 350, EXTRA_ISIZE);
    }

    let geo = Geometry::new(&sb, disk.bytes())?;
    let bs = bs as usize;
    let mut gdt = vec![0; p.gdt_blocks as usize * bs];
    let mut free_blocks = 0;
    let mut free_inodes = 0;
    let zeros: Vec<u8> = vec![0; 1 << 20];
    for g in 0..geo.groups {
        let start = geo.group_first(g);
        let len = geo.group_len(g);
        let meta = geo.super_blocks(g);
        let desc_at = Desc {
            block_bitmap: start + meta,
            inode_bitmap: start + meta + 1,
            inode_table: start + meta + 2,
            ..Desc::default()
        };
        let used = meta + 2 + p.itb;
        let reserved = if g == 0 { FIRST_INO - 1 } else { 0 };
        let desc = Desc {
            free_blocks: (len - used) as u16,
            free_inodes: (p.ipg - reserved) as u16,
            used_dirs: 0,
            ..desc_at
        };
        desc.write(&mut gdt, g);
        free_blocks += len - used;
        free_inodes += p.ipg - reserved;

        let mut map = vec![0; bs];
        (0..used)
            .chain(len..bs as u32 * 8)
            .for_each(|i| set_bit(&mut map, i));
        disk.write(desc.block_bitmap, &map)?;
        map.fill(0);
        (0..reserved)
            .chain(p.ipg..bs as u32 * 8)
            .for_each(|i| set_bit(&mut map, i));
        disk.write(desc.inode_bitmap, &map)?;

        let mut at = desc.inode_table;
        let mut left = p.itb as usize;
        while left > 0 {
            let n = left.min(zeros.len() / bs);
            disk.write(at, &zeros[..n * bs])?;
            at += n as u32;
            left -= n;
        }
    }
    sb.set_free_blocks(free_blocks);
    sb.set_free_inodes(free_inodes);

    for g in (1..geo.groups).filter(|&g| geo.has_super(g)) {
        let mut copy = sb.clone();
        copy.set_block_group_nr(g as u16);
        copy.set_state(STATE_VALID);
        let mut block = vec![0; bs];
        block[..SUPER_SIZE].copy_from_slice(&copy.0);
        disk.write(geo.group_first(g), &block)?;
        disk.write(geo.group_first(g) + 1, &gdt)?;
    }
    disk.write(p.first + 1, &gdt)?;
    disk.flush()?;
    // Not marked clean until the root directory exists.
    disk.write_at(SUPER_OFFSET, &sb.0)?;
    disk.flush()?;

    let mut vol = Volume::new(Store::new(disk, 64), sb, geo, gdt);
    vol.now = options.now;
    make_root(&mut vol)?;
    make_lost_found(&mut vol)?;
    vol.sync_all()?;
    vol.sb.set_state(STATE_VALID);
    vol.write_superblock()?;
    vol.store.disk.flush()
}

fn new_dir(vol: &Volume, mode: u16, links: u16) -> Inode {
    Inode {
        mode: S_IFDIR | mode,
        atime: vol.now,
        ctime: vol.now,
        mtime: vol.now,
        crtime: vol.now,
        links,
        ..Inode::default()
    }
}

/// Appends `count` blocks to a new directory and fills them.
fn dir_blocks(
    vol: &mut Volume,
    ino: u32,
    inode: &mut Inode,
    parent: u32,
    count: u32,
) -> Result<()> {
    let bs = vol.geo.block_size;
    let goal = vol.goal_for(ino, inode, 0)?;
    for i in 0..count {
        let b = vol.alloc_block(goal, true, count - i)?;
        let data = if i == 0 {
            vol.dot_block(ino, parent)
        } else {
            let mut data = vol.zero_block();
            put16(&mut data, 4, bs as u16);
            data
        };
        vol.store.zeroed(b)?.copy_from_slice(&data);
        vol.store.write_back(b)?;
        inode.block[i as usize] = b;
        inode.size += bs as u64;
        inode.sectors += vol.geo.sectors_per_block();
    }
    vol.commit_bitmaps()
}

/// Makes an empty root directory in inode 2, which is already marked as used.
pub(crate) fn make_root(vol: &mut Volume) -> Result<()> {
    let mut root = new_dir(vol, 0o755, 2);
    dir_blocks(vol, ROOT_INO, &mut root, ROOT_INO, 1)?;
    vol.store_new_inode(ROOT_INO, &root)?;
    let mut d = vol.desc(0);
    d.used_dirs = d.used_dirs.saturating_add(1);
    vol.set_desc(0, d);
    Ok(())
}

/// Makes `lost+found` with several blocks, so that a check can reconnect files
/// on a full volume.
fn make_lost_found(vol: &mut Volume) -> Result<()> {
    let count = (16384 / vol.geo.block_size as u32).clamp(1, NDIR as u32);
    vol.claim_inode(FIRST_INO, true)?;
    let mut dir = new_dir(vol, 0o700, 2);
    dir_blocks(vol, FIRST_INO, &mut dir, ROOT_INO, count)?;
    vol.store_new_inode(FIRST_INO, &dir)?;
    vol.dir_insert(ROOT_INO, b"lost+found", FIRST_INO, 2)?;
    let mut root = vol.load_inode(ROOT_INO)?;
    root.links += 1;
    vol.store_inode(ROOT_INO, &root)
}
