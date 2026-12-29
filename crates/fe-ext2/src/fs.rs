//! The mounted file system and its [`FileSystem`] implementation.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use fe_abi::fs::NAME_MAX;
use fe_abi::{Errno, Result};
use fe_hal::fs::{DirEntry, FileSystem, FileType, Ino, NewNode, SetAttr, Stat, StatFs};
use fe_hal::{BlockDevice, Mutex, RawMutex};

use crate::blockmap::Alloc;
use crate::dir::{Found, parse};
use crate::disk::{Disk, Store};
use crate::layout::*;
use crate::volume::Volume;

/// Metadata blocks kept in memory unless the caller asks for another number.
const CACHE_BLOCKS: usize = 512;

/// The part of a directory that one block holds.
struct Listing {
    /// Each entry with the cookie that continues after it.
    entries: Vec<(DirEntry, u64)>,
    /// Cookie of the next block.
    next: u64,
}

/// How to mount.
#[derive(Clone, Copy, Debug)]
pub struct MountOptions {
    /// Never write to the device.
    pub read_only: bool,
    /// Flush the device wherever the order of writes matters. Without this a
    /// device with a write cache can corrupt the file system on a power cut.
    pub barriers: bool,
    /// Current time in nanoseconds since 1970, 0 when the clock is not set.
    pub now: i64,
    /// Blocks of metadata and partly used data to keep in memory.
    pub cache_blocks: usize,
}

impl Default for MountOptions {
    fn default() -> MountOptions {
        MountOptions {
            read_only: false,
            barriers: true,
            now: 0,
            cache_blocks: CACHE_BLOCKS,
        }
    }
}

struct State {
    vol: Volume,
    /// How often the kernel holds each open inode.
    holds: BTreeMap<u32, u32>,
    /// Inodes without a name that are still held.
    orphans: BTreeSet<u32>,
    read_only: bool,
    was_clean: bool,
    mounted: bool,
}

/// A mounted ext2 file system.
///
/// All operations take one lock of type `L`, so the kernel passes a lock that
/// sleeps. See the crate documentation for the guarantees on power loss.
pub struct Ext2<L: RawMutex> {
    state: Mutex<L, State>,
}

/// Reads the superblock at its primary place.
pub(crate) fn read_superblock(disk: &Disk) -> Result<Superblock> {
    let mut sb = Superblock::zeroed();
    disk.read_at(SUPER_OFFSET, &mut sb.0)?;
    Ok(sb)
}

fn check_name(name: &str) -> Result<()> {
    if name.len() > NAME_MAX {
        Err(Errno::ENAMETOOLONG)
    } else if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\0']) {
        Err(Errno::EINVAL)
    } else {
        Ok(())
    }
}

fn ino32(ino: Ino) -> Result<u32> {
    u32::try_from(ino).map_err(|_| Errno::ENOENT)
}

/// Opens the volume on `dev`. Returns it with the answer to whether it must
/// stay read-only.
pub(crate) fn open_volume(
    dev: Arc<dyn BlockDevice>,
    options: &MountOptions,
) -> Result<(Volume, bool)> {
    let mut disk = Disk::new(dev)?;
    disk.barriers = options.barriers;
    let sb = read_superblock(&disk)?;
    if sb.magic() != MAGIC {
        return Err(Errno::EINVAL);
    }
    if sb.incompat() & !INCOMPAT_SUPPORTED != 0 {
        return Err(Errno::EOPNOTSUPP);
    }
    let geo = Geometry::new(&sb, disk.bytes())?;
    disk.block_size = geo.block_size;
    let mut gdt = vec![0; geo.gdt_blocks as usize * geo.block_size];
    disk.read(geo.first_data_block + 1, &mut gdt)?;
    let read_only = options.read_only || disk.read_only() || sb.ro_compat() & !RO_SUPPORTED != 0;
    let store = Store::new(disk, options.cache_blocks);
    let vol = Volume::new(store, sb, geo, gdt);
    for g in 0..vol.geo.groups {
        if !vol.desc(g).fits(&vol.geo, g) {
            return Err(Errno::EINVAL);
        }
    }
    Ok((vol, read_only))
}

impl State {
    /// An inode that exists as far as callers are concerned.
    fn live(&mut self, ino: u32) -> Result<Inode> {
        if ino != ROOT_INO && ino < self.vol.geo.first_ino {
            return Err(Errno::ENOENT);
        }
        let inode = self.vol.load_inode(ino)?;
        if inode.file_type() == 0 || (inode.links == 0 && !self.orphans.contains(&ino)) {
            return Err(Errno::ENOENT);
        }
        Ok(inode)
    }

    /// A directory, for looking names up.
    fn dir(&mut self, ino: u32) -> Result<Inode> {
        let inode = self.live(ino)?;
        if !inode.is_dir() {
            return Err(Errno::ENOTDIR);
        }
        // A removed directory that is still open has nothing in it.
        if inode.links == 0 {
            return Err(Errno::ENOENT);
        }
        Ok(inode)
    }

    fn find(&mut self, dir: u32, name: &str) -> Result<Found> {
        let inode = self.dir(dir)?;
        check_name(name)?;
        self.vol
            .dir_find(&inode, name.as_bytes())?
            .ok_or(Errno::ENOENT)
    }

    fn require_free_name(&mut self, dir: u32, name: &str) -> Result<Inode> {
        let inode = self.dir(dir)?;
        check_name(name)?;
        match self.vol.dir_find(&inode, name.as_bytes())? {
            Some(_) => Err(Errno::EEXIST),
            None => Ok(inode),
        }
    }

    /// New times for a directory whose entries changed, and a new link count.
    fn touch_dir(&mut self, ino: u32, links: i32) -> Result<()> {
        let mut inode = self.vol.load_inode(ino)?;
        inode.mtime = self.vol.now;
        inode.ctime = self.vol.now;
        if links == 0 {
            self.vol.store_inode_lazy(ino, &inode)
        } else {
            inode.links = (i32::from(inode.links) + links).clamp(0, i32::from(u16::MAX)) as u16;
            self.vol.store_inode(ino, &inode)
        }
    }

    /// The last name of an inode is gone.
    fn drop_inode(&mut self, ino: u32) -> Result<()> {
        if self.holds.contains_key(&ino) {
            self.orphans.insert(ino);
            Ok(())
        } else {
            self.vol.release_inode(ino)
        }
    }

    /// Writes the contents of a new inode, the inode and then its name.
    fn fill_node(
        &mut self,
        ino: u32,
        inode: &mut Inode,
        dir: u32,
        name: &str,
        target: &[u8],
    ) -> Result<()> {
        let vol = &mut self.vol;
        let bs = vol.geo.block_size;
        let data = if inode.is_dir() {
            Some(vol.dot_block(ino, dir))
        } else if inode.is_symlink() && target.len() >= FAST_SYMLINK {
            let mut data = vol.zero_block();
            data[..target.len()].copy_from_slice(target);
            Some(data)
        } else {
            None
        };
        if inode.is_symlink() {
            inode.size = target.len() as u64;
            if data.is_none() {
                inode.set_block_bytes(target);
            }
        }
        match data {
            Some(data) => {
                let goal = vol.goal_for(ino, inode, 0)?;
                let mut al = Alloc::new(goal, vol.privileged(inode), 1);
                let (b, _) = vol.bmap_alloc(inode, &mut al, 0)?;
                vol.store.zeroed(b)?.copy_from_slice(&data);
                vol.store.write_back(b)?;
                vol.commit_mapping(&mut al)?;
                if inode.is_dir() {
                    inode.size = bs as u64;
                }
            }
            None => vol.commit_bitmaps()?,
        }
        vol.store_new_inode(ino, inode)?;
        vol.barrier()?;
        vol.dir_insert(dir, name.as_bytes(), ino, inode.file_type())
    }

    fn make(
        &mut self,
        dir: u32,
        name: &str,
        node: NewNode,
        kind: u16,
        target: &[u8],
    ) -> Result<u32> {
        let parent = self.require_free_name(dir, name)?;
        let is_dir = kind == S_IFDIR;
        if is_dir && parent.links >= LINK_MAX {
            return Err(Errno::EMLINK);
        }
        let ino = self.vol.alloc_inode(dir, is_dir)?;
        let mut inode = Inode {
            mode: kind | (node.mode & 0o7777) as u16,
            uid: node.uid,
            gid: node.gid,
            atime: node.now,
            ctime: node.now,
            mtime: node.now,
            crtime: node.now,
            links: if is_dir { 2 } else { 1 },
            ..Inode::default()
        };
        if let Err(e) = self.fill_node(ino, &mut inode, dir, name, target) {
            if !self.vol.store.disk.broken {
                inode.links = 0;
                self.vol.store_new_inode(ino, &inode)?;
                self.vol.release_inode(ino)?;
            }
            return Err(e);
        }
        self.touch_dir(dir, i32::from(is_dir))?;
        Ok(ino)
    }

    fn unlink(&mut self, dir: u32, name: &str) -> Result<()> {
        let f = self.find(dir, name)?;
        let mut inode = self.live(f.ino)?;
        if inode.is_dir() {
            return Err(Errno::EISDIR);
        }
        self.vol.dir_delete(dir, f)?;
        self.vol.barrier()?;
        inode.links = inode.links.saturating_sub(1);
        inode.ctime = self.vol.now;
        self.vol.store_inode(f.ino, &inode)?;
        self.touch_dir(dir, 0)?;
        if inode.links == 0 {
            self.drop_inode(f.ino)?;
        }
        Ok(())
    }

    fn rmdir(&mut self, dir: u32, name: &str) -> Result<()> {
        let f = self.find(dir, name)?;
        if f.ino == ROOT_INO || f.ino == dir {
            return Err(Errno::EBUSY);
        }
        let mut inode = self.live(f.ino)?;
        if !inode.is_dir() {
            return Err(Errno::ENOTDIR);
        }
        if !self.vol.dir_is_empty(&inode)? {
            return Err(Errno::ENOTEMPTY);
        }
        self.vol.dir_delete(dir, f)?;
        self.vol.barrier()?;
        inode.links = 0;
        inode.ctime = self.vol.now;
        self.vol.store_inode(f.ino, &inode)?;
        self.touch_dir(dir, -1)?;
        self.drop_inode(f.ino)
    }

    /// Fails when `dir` is `ancestor` or lies below it.
    fn require_outside(&mut self, mut dir: u32, ancestor: u32) -> Result<()> {
        for _ in 0..self.vol.geo.inodes {
            if dir == ancestor {
                return Err(Errno::EINVAL);
            }
            if dir == ROOT_INO {
                return Ok(());
            }
            let inode = self.dir(dir)?;
            dir = self.vol.dir_find(&inode, b"..")?.ok_or(Errno::EIO)?.ino;
        }
        self.vol.mark_error();
        Err(Errno::EIO)
    }

    fn rename(&mut self, dir: u32, name: &str, new_dir: u32, new_name: &str) -> Result<()> {
        let src = self.find(dir, name)?;
        let new_parent = self.dir(new_dir)?;
        check_name(new_name)?;
        if dir == new_dir && name == new_name {
            return Ok(());
        }
        if src.ino == ROOT_INO {
            return Err(Errno::EBUSY);
        }
        let mut inode = self.live(src.ino)?;
        let moves_dir = inode.is_dir();
        let changes_parent = moves_dir && dir != new_dir;
        if moves_dir {
            self.require_outside(new_dir, src.ino)?;
        }
        let target = self.vol.dir_find(&new_parent, new_name.as_bytes())?;
        match target {
            Some(t) => {
                if t.ino == src.ino {
                    return Ok(());
                }
                if t.ino == ROOT_INO {
                    return Err(Errno::EBUSY);
                }
                let old = self.live(t.ino)?;
                match (moves_dir, old.is_dir()) {
                    (true, false) => return Err(Errno::ENOTDIR),
                    (false, true) => return Err(Errno::EISDIR),
                    (true, true) if !self.vol.dir_is_empty(&old)? => return Err(Errno::ENOTEMPTY),
                    _ => {}
                }
            }
            None if changes_parent && new_parent.links >= LINK_MAX => return Err(Errno::EMLINK),
            None => {}
        }

        // The inode counts both names while both exist.
        inode.links = inode.links.saturating_add(1);
        inode.ctime = self.vol.now;
        self.vol.store_inode(src.ino, &inode)?;
        self.vol.barrier()?;
        let kind = inode.file_type();
        let placed = match target {
            Some(t) => self.vol.dir_retarget(new_dir, t, src.ino, kind),
            None => self
                .vol
                .dir_insert(new_dir, new_name.as_bytes(), src.ino, kind),
        };
        if let Err(e) = placed {
            if !self.vol.store.disk.broken {
                inode.links -= 1;
                self.vol.store_inode(src.ino, &inode)?;
            }
            return Err(e);
        }
        self.vol.barrier()?;
        // For a directory this is what decides which of the two names a check
        // keeps after a power cut.
        if changes_parent {
            let moved = self.vol.load_inode(src.ino)?;
            let dotdot = self.vol.dir_find(&moved, b"..")?.ok_or(Errno::EIO)?;
            self.vol.dir_retarget(src.ino, dotdot, new_dir, 2)?;
            self.vol.barrier()?;
        }
        let old_name = self.find(dir, name)?;
        self.vol.dir_delete(dir, old_name)?;
        self.vol.barrier()?;
        let mut inode = self.vol.load_inode(src.ino)?;
        inode.links = inode.links.saturating_sub(1);
        self.vol.store_inode(src.ino, &inode)?;

        let replaced_dir = moves_dir && target.is_some();
        let lost = i32::from(changes_parent);
        let gained = i32::from(changes_parent) - i32::from(replaced_dir);
        if dir == new_dir {
            self.touch_dir(dir, gained - lost)?;
        } else {
            self.touch_dir(dir, -lost)?;
            self.touch_dir(new_dir, gained)?;
        }

        if let Some(t) = target {
            let mut old = self.vol.load_inode(t.ino)?;
            old.links = if old.is_dir() {
                0
            } else {
                old.links.saturating_sub(1)
            };
            old.ctime = self.vol.now;
            self.vol.store_inode(t.ino, &old)?;
            if old.links == 0 {
                self.drop_inode(t.ino)?;
            }
        }
        Ok(())
    }

    fn link(&mut self, ino: u32, dir: u32, name: &str) -> Result<()> {
        let mut inode = self.live(ino)?;
        if inode.is_dir() {
            return Err(Errno::EPERM);
        }
        if inode.links == 0 {
            return Err(Errno::ENOENT);
        }
        if inode.links >= LINK_MAX {
            return Err(Errno::EMLINK);
        }
        self.require_free_name(dir, name)?;
        inode.links += 1;
        inode.ctime = self.vol.now;
        self.vol.store_inode(ino, &inode)?;
        self.vol.barrier()?;
        if let Err(e) = self
            .vol
            .dir_insert(dir, name.as_bytes(), ino, inode.file_type())
        {
            if !self.vol.store.disk.broken {
                inode.links -= 1;
                self.vol.store_inode(ino, &inode)?;
            }
            return Err(e);
        }
        self.touch_dir(dir, 0)
    }

    /// Entries of the directory block that `cookie` points into. `None` after
    /// the last block.
    fn list_block(&mut self, dir: u32, cookie: u64) -> Result<Option<Listing>> {
        let inode = self.live(dir)?;
        if !inode.is_dir() {
            return Err(Errno::ENOTDIR);
        }
        let bs = self.vol.geo.block_size as u64;
        let lblk = cookie / bs;
        if inode.links == 0 || lblk >= self.vol.dir_blocks(&inode)? {
            return Ok(None);
        }
        let b = self.vol.dir_block(&inode, lblk)?;
        let data = self.vol.store.get(b)?.to_vec();
        let mut list = Vec::new();
        let mut off = 0;
        while off < data.len() {
            let Some(r) = parse(&data, off, self.vol.geo.filetype) else {
                self.vol.mark_error();
                return Err(Errno::EIO);
            };
            off += r.len;
            let name = if r.ino == 0 { &[][..] } else { r.name(&data) };
            if (r.off as u64) < cookie % bs || name.is_empty() || name == b"." || name == b".." {
                continue;
            }
            // Callers rely on names without separators and on numbers that
            // name an inode. A damaged record is left for the check.
            if name.contains(&b'/')
                || name.contains(&0)
                || r.ino > self.vol.geo.inodes
                || (r.ino != ROOT_INO && r.ino < self.vol.geo.first_ino)
            {
                self.vol.mark_error();
                continue;
            }
            let kind = match FileType::from_raw(r.kind) {
                Some(k) => k,
                // Without the file type in the record the inode has to say.
                None => match self.live(r.ino).map(|i| i.file_type()) {
                    Ok(t) => FileType::from_raw(t).unwrap_or_default(),
                    Err(_) => continue,
                },
            };
            list.push((
                DirEntry {
                    ino: u64::from(r.ino),
                    kind,
                    name: String::from_utf8_lossy(name).into_owned(),
                },
                lblk * bs + off as u64,
            ));
        }
        Ok(Some(Listing {
            entries: list,
            next: (lblk + 1) * bs,
        }))
    }

    /// Leaves no half written change behind after an operation. A read error
    /// in the middle of one stops all writing.
    fn settle<T>(&mut self, result: Result<T>) -> Result<T> {
        let pending = self.vol.store.has_dirty() || !self.vol.dirty_bitmaps.is_empty();
        if pending && !self.vol.store.disk.broken {
            let failed = matches!(result, Err(Errno::EIO));
            let written = !failed
                && self.vol.commit_bitmaps().is_ok()
                && self.vol.store.flush_dirty().is_ok();
            if !written {
                self.vol.store.disk.broken = true;
            }
        }
        result
    }

    fn writable(&self) -> Result<()> {
        if self.read_only || self.vol.store.disk.broken {
            Err(Errno::EROFS)
        } else {
            Ok(())
        }
    }

    fn unmount(&mut self) -> Result<()> {
        if !self.mounted {
            return Ok(());
        }
        self.mounted = false;
        if self.read_only {
            return Ok(());
        }
        self.read_only = true;
        if self.vol.store.disk.broken {
            return Err(Errno::EIO);
        }
        self.holds.clear();
        while let Some(ino) = self.orphans.pop_first() {
            let r = self.vol.release_inode(ino);
            self.settle(r)?;
        }
        self.vol.sync_all()?;
        // A volume that was not clean before stays so until a check.
        if self.was_clean && self.vol.sb.state() & STATE_ERROR == 0 {
            self.vol.sb.set_state(self.vol.sb.state() | STATE_VALID);
        }
        self.vol.write_superblock()?;
        self.vol.store.disk.flush()
    }
}

impl<L: RawMutex> Ext2<L> {
    /// Mounts the file system on `dev`.
    ///
    /// Fails with `EINVAL` when there is no usable ext2 file system and with
    /// `EOPNOTSUPP` when it has incompatible features. It is mounted read-only
    /// when the options or the device say so, or when it has read-only
    /// compatible features this code does not know. A volume that was not
    /// clean is mounted all the same, the caller should check it first.
    pub fn mount(dev: Arc<dyn BlockDevice>, options: MountOptions) -> Result<Ext2<L>> {
        let (mut vol, read_only) = open_volume(dev, &options)?;
        vol.now = options.now;
        let state = vol.sb.state();
        let was_clean = state & STATE_VALID != 0 && state & STATE_ERROR == 0;
        let root = vol.load_inode(ROOT_INO)?;
        if !root.is_dir() || root.links == 0 {
            return Err(Errno::EINVAL);
        }
        if !read_only {
            vol.sb.set_state(state & !STATE_VALID);
            vol.sb.set_mnt_count(vol.sb.mnt_count().wrapping_add(1));
            let secs = (options.now / 1_000_000_000).clamp(0, i64::from(u32::MAX)) as u32;
            vol.sb.set_mtime(secs);
            vol.write_superblock()?;
            vol.store.disk.flush()?;
        }
        Ok(Ext2 {
            state: Mutex::new(State {
                vol,
                holds: BTreeMap::new(),
                orphans: BTreeSet::new(),
                read_only,
                was_clean,
                mounted: true,
            }),
        })
    }

    /// Whether the volume had been unmounted properly and had no recorded
    /// errors when it was mounted.
    pub fn was_clean(&self) -> bool {
        self.state.lock().was_clean
    }

    /// True when nothing can be written, also after a write to the device
    /// failed.
    pub fn read_only(&self) -> bool {
        self.state.lock().writable().is_err()
    }

    /// The volume label.
    pub fn label(&self) -> String {
        String::from_utf8_lossy(self.state.lock().vol.sb.label()).into_owned()
    }

    /// The volume identifier.
    pub fn uuid(&self) -> [u8; 16] {
        self.state.lock().vol.sb.uuid()
    }

    /// Frees files that were deleted while open, writes everything back and
    /// marks the volume clean. Afterwards the file system can only be read.
    /// Dropping the value does the same, but cannot report failures.
    pub fn unmount(&self) -> Result<()> {
        self.state.lock().unmount()
    }

    fn with<T>(&self, op: impl FnOnce(&mut State) -> Result<T>) -> Result<T> {
        op(&mut self.state.lock())
    }

    /// Runs an operation that changes the file system.
    fn change<T>(&self, now: i64, op: impl FnOnce(&mut State) -> Result<T>) -> Result<T> {
        let mut s = self.state.lock();
        s.writable()?;
        s.vol.now = now;
        let result = op(&mut s);
        s.settle(result)
    }
}

impl<L: RawMutex> Drop for Ext2<L> {
    fn drop(&mut self) {
        // Failures leave the volume marked as not clean, which is correct.
        let _ = self.state.get_mut().unmount();
    }
}

impl<L: RawMutex + Send + Sync> FileSystem for Ext2<L> {
    fn root(&self) -> Ino {
        u64::from(ROOT_INO)
    }

    fn lookup(&self, dir: Ino, name: &str) -> Result<Ino> {
        self.with(|s| Ok(u64::from(s.find(ino32(dir)?, name)?.ino)))
    }

    fn stat(&self, ino: Ino) -> Result<Stat> {
        self.with(|s| {
            let i = s.live(ino32(ino)?)?;
            Ok(Stat {
                ino,
                size: i.size,
                allocated: u64::from(i.sectors) * 512,
                atime: i.atime,
                mtime: i.mtime,
                ctime: i.ctime,
                mode: u32::from(i.mode) & 0o7777,
                nlink: u32::from(i.links),
                uid: i.uid,
                gid: i.gid,
                dev: 0,
                kind: FileType::from_raw(i.file_type()).ok_or(Errno::EIO)?,
                _pad: [0; 3],
            })
        })
    }

    fn read(&self, ino: Ino, offset: u64, buf: &mut [u8]) -> Result<usize> {
        self.with(|s| {
            let i = s.live(ino32(ino)?)?;
            if i.is_dir() {
                return Err(Errno::EISDIR);
            }
            if !i.is_reg() {
                return Err(Errno::EINVAL);
            }
            s.vol.read_data(&i, offset, buf)
        })
    }

    fn write(&self, ino: Ino, offset: u64, buf: &[u8], now: i64) -> Result<usize> {
        self.change(now, |s| {
            let ino = ino32(ino)?;
            let mut i = s.live(ino)?;
            if i.is_dir() {
                return Err(Errno::EISDIR);
            }
            if !i.is_reg() {
                return Err(Errno::EINVAL);
            }
            s.vol.write_data(ino, &mut i, offset, buf)
        })
    }

    fn truncate(&self, ino: Ino, size: u64, now: i64) -> Result<()> {
        self.change(now, |s| {
            let ino = ino32(ino)?;
            let mut i = s.live(ino)?;
            if i.is_dir() {
                return Err(Errno::EISDIR);
            }
            if !i.is_reg() {
                return Err(Errno::EINVAL);
            }
            s.vol.set_size(ino, &mut i, size)
        })
    }

    fn create(&self, dir: Ino, name: &str, node: NewNode) -> Result<Ino> {
        self.change(node.now, |s| {
            Ok(u64::from(s.make(ino32(dir)?, name, node, S_IFREG, b"")?))
        })
    }

    fn mkdir(&self, dir: Ino, name: &str, node: NewNode) -> Result<Ino> {
        self.change(node.now, |s| {
            Ok(u64::from(s.make(ino32(dir)?, name, node, S_IFDIR, b"")?))
        })
    }

    fn symlink(&self, dir: Ino, name: &str, target: &str, node: NewNode) -> Result<Ino> {
        self.change(node.now, |s| {
            if target.is_empty() {
                return Err(Errno::ENOENT);
            }
            if target.contains('\0') {
                return Err(Errno::EINVAL);
            }
            if target.len() >= s.vol.geo.block_size {
                return Err(Errno::ENAMETOOLONG);
            }
            let ino = s.make(ino32(dir)?, name, node, S_IFLNK, target.as_bytes())?;
            Ok(u64::from(ino))
        })
    }

    fn readlink(&self, ino: Ino) -> Result<String> {
        self.with(|s| {
            let i = s.live(ino32(ino)?)?;
            if !i.is_symlink() {
                return Err(Errno::EINVAL);
            }
            let bs = s.vol.geo.block_size;
            if i.size >= bs as u64 {
                s.vol.mark_error();
                return Err(Errno::EIO);
            }
            let len = i.size as usize;
            let bytes = if i.is_fast_symlink(bs) {
                i.block_bytes()[..len].to_vec()
            } else {
                let b = s.vol.bmap(&i, 0)?;
                if b == 0 {
                    s.vol.mark_error();
                    return Err(Errno::EIO);
                }
                s.vol.store.get(b)?[..len].to_vec()
            };
            String::from_utf8(bytes).map_err(|_| Errno::EIO)
        })
    }

    fn link(&self, ino: Ino, dir: Ino, name: &str, now: i64) -> Result<()> {
        self.change(now, |s| s.link(ino32(ino)?, ino32(dir)?, name))
    }

    fn unlink(&self, dir: Ino, name: &str, now: i64) -> Result<()> {
        self.change(now, |s| s.unlink(ino32(dir)?, name))
    }

    fn rmdir(&self, dir: Ino, name: &str, now: i64) -> Result<()> {
        self.change(now, |s| s.rmdir(ino32(dir)?, name))
    }

    fn rename(&self, dir: Ino, name: &str, new_dir: Ino, new_name: &str, now: i64) -> Result<()> {
        self.change(now, |s| {
            s.rename(ino32(dir)?, name, ino32(new_dir)?, new_name)
        })
    }

    fn readdir(
        &self,
        dir: Ino,
        cookie: u64,
        each: &mut dyn FnMut(DirEntry, u64) -> bool,
    ) -> Result<()> {
        let mut cookie = cookie;
        loop {
            // The lock is not held while `each` runs, it may call back in.
            let Some(listing) = self.with(|s| s.list_block(ino32(dir)?, cookie))? else {
                return Ok(());
            };
            for (entry, after) in listing.entries {
                if !each(entry, after) {
                    return Ok(());
                }
            }
            cookie = listing.next;
        }
    }

    fn set_attr(&self, ino: Ino, attr: SetAttr, now: i64) -> Result<()> {
        self.change(now, |s| {
            let ino = ino32(ino)?;
            let mut i = s.live(ino)?;
            if let Some(mode) = attr.mode {
                i.mode = i.kind_bits() | (mode & 0o7777) as u16;
            }
            i.uid = attr.uid.unwrap_or(i.uid);
            i.gid = attr.gid.unwrap_or(i.gid);
            i.atime = attr.atime.unwrap_or(i.atime);
            i.mtime = attr.mtime.unwrap_or(i.mtime);
            i.ctime = now;
            s.vol.store_inode(ino, &i)
        })
    }

    /// Free space does not include the blocks reserved for the superuser.
    fn statfs(&self) -> Result<StatFs> {
        self.with(|s| {
            let geo = &s.vol.geo;
            let overhead: u64 = (0..geo.groups)
                .map(|g| u64::from(geo.super_blocks(g) + 2 + geo.inode_table_blocks))
                .sum();
            let bs = geo.block_size as u64;
            let mut fs_type = [0; 16];
            fs_type[..4].copy_from_slice(b"ext2");
            Ok(StatFs {
                total_bytes: (u64::from(geo.blocks - geo.first_data_block))
                    .saturating_sub(overhead)
                    * bs,
                free_bytes: u64::from(s.vol.available_blocks(false)) * bs,
                total_inodes: u64::from(geo.inodes),
                free_inodes: u64::from(s.vol.sb.free_inodes()),
                block_size: geo.block_size as u32,
                flags: u32::from(s.writable().is_err()),
                fs_type,
            })
        })
    }

    fn sync(&self) -> Result<()> {
        self.with(|s| {
            if s.vol.store.disk.broken {
                return Err(Errno::EIO);
            }
            if s.read_only {
                return Ok(());
            }
            let result = s.vol.sync_all();
            s.settle(result)
        })
    }

    fn hold(&self, ino: Ino) {
        if let Ok(ino) = ino32(ino) {
            let mut s = self.state.lock();
            let count = s.holds.entry(ino).or_insert(0);
            *count = count.saturating_add(1);
        }
    }

    fn forget(&self, ino: Ino) {
        let Ok(ino) = ino32(ino) else { return };
        let mut s = self.state.lock();
        let Some(count) = s.holds.get_mut(&ino) else {
            return;
        };
        *count -= 1;
        if *count > 0 {
            return;
        }
        s.holds.remove(&ino);
        if s.orphans.remove(&ino) && s.writable().is_ok() {
            let result = s.vol.release_inode(ino);
            if s.settle(result).is_err() {
                // The check after the next start frees what is left.
                s.vol.mark_error();
            }
        }
    }
}
