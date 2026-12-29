//! The mounted file system and its [`FileSystem`] implementation.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use fe_abi::{Errno, Result};
use fe_hal::fs::{DirEntry, FileSystem, FileType, Ino, NewNode, SetAttr, Stat, StatFs};
use fe_hal::{BlockDevice, Mutex, RawMutex};

use crate::bpb::{FatType, Geometry};
use crate::disk::Disk;
use crate::entry::{ATTR_DIR, ATTR_READ_ONLY};
use crate::name;
use crate::time::Stamp;
use crate::volume::{ROOT, Volume};

/// Names handed out by one pass of `readdir` while the lock is held.
const BATCH: usize = 32;

/// How to mount. FAT records neither owners nor permissions, so all files get
/// what is given here.
#[derive(Clone, Copy, Debug)]
pub struct MountOptions {
    /// Never write to the device.
    pub read_only: bool,
    /// Owner of every file and directory.
    pub uid: u32,
    /// Group of every file and directory.
    pub gid: u32,
    /// Permission bits of files. The read only attribute removes the write bits.
    pub file_mode: u32,
    /// Permission bits of directories.
    pub dir_mode: u32,
    /// Minutes that the local time on the volume is ahead of UTC. FAT stores
    /// local time, 0 means that UTC is stored.
    pub utc_offset_minutes: i32,
}

impl Default for MountOptions {
    fn default() -> MountOptions {
        MountOptions {
            read_only: false,
            uid: 0,
            gid: 0,
            file_mode: 0o644,
            dir_mode: 0o755,
            utc_offset_minutes: 0,
        }
    }
}

struct State {
    vol: Volume,
    options: MountOptions,
    was_clean: bool,
    mounted: bool,
}

/// A mounted FAT12, FAT16 or FAT32 volume.
///
/// All operations take one lock of type `L`, so the kernel passes a lock that
/// sleeps. The crate documentation describes what survives a power cut.
pub struct Fat<L: RawMutex> {
    state: Mutex<L, State>,
}

impl State {
    fn stat(&mut self, ino: Ino) -> Result<Stat> {
        let cs = u64::from(self.vol.geo.cluster_size);
        let fixed = self.vol.fixed_root(ino);
        let node = self.vol.node(ino)?;
        let (meta, removed, is_dir) = (node.meta, node.removed, node.is_dir());
        let size = if fixed {
            u64::from(self.vol.geo.root_entries) * 32
        } else if is_dir {
            let most = (crate::entry::MAX_SLOTS * crate::entry::SLOT as u32)
                .div_ceil(self.vol.geo.cluster_size);
            let chain = self.vol.walk(ino, most + 1)?;
            if chain.count() > most {
                return Err(Errno::EIO);
            }
            u64::from(chain.count()) * cs
        } else {
            u64::from(meta.size)
        };
        let mut mode = if is_dir {
            self.options.dir_mode
        } else {
            self.options.file_mode
        } & 0o7777;
        if !is_dir && meta.attr & ATTR_READ_ONLY != 0 {
            mode &= !0o222;
        }
        let offset = self.options.utc_offset_minutes;
        let mtime = meta.written.to_nanos(offset);
        let accessed = Stamp {
            date: meta.accessed,
            ..Stamp::default()
        };
        Ok(Stat {
            ino,
            size,
            allocated: if is_dir { size } else { size.div_ceil(cs) * cs },
            atime: accessed.to_nanos(offset),
            mtime,
            ctime: mtime,
            mode,
            // Directories have no link count here, 1 tells tools not to rely on it.
            nlink: u32::from(!removed),
            uid: self.options.uid,
            gid: self.options.gid,
            dev: 0,
            kind: if is_dir {
                FileType::Dir
            } else {
                FileType::File
            },
            _pad: [0; 3],
        })
    }

    fn set_attr(&mut self, ino: Ino, attr: SetAttr) -> Result<()> {
        self.vol.writable()?;
        // Owners cannot be stored.
        if attr.uid.is_some_and(|u| u != self.options.uid)
            || attr.gid.is_some_and(|g| g != self.options.gid)
        {
            return Err(Errno::EPERM);
        }
        let offset = self.options.utc_offset_minutes;
        let node = self.vol.node_mut(ino)?;
        if let Some(mode) = attr.mode
            && node.meta.attr & ATTR_DIR == 0
        {
            if mode & 0o200 == 0 {
                node.meta.attr |= ATTR_READ_ONLY;
            } else {
                node.meta.attr &= !ATTR_READ_ONLY;
            }
        }
        if let Some(atime) = attr.atime {
            node.meta.accessed = Stamp::from_nanos(atime, offset).date;
        }
        if let Some(mtime) = attr.mtime {
            node.meta.written = Stamp {
                tenth: 0,
                ..Stamp::from_nanos(mtime, offset)
            };
        }
        if node.loc.is_some() {
            self.vol.dirty.insert(ino);
        }
        Ok(())
    }

    /// The next names of a directory from entry `cookie` on.
    fn list(&mut self, dir: Ino, cookie: u64) -> Result<Vec<(DirEntry, u64)>> {
        let node = self.vol.node(dir)?;
        if !node.is_dir() {
            return Err(Errno::ENOTDIR);
        }
        let Ok(from) = u32::try_from(cookie) else {
            return Ok(Vec::new());
        };
        // A removed directory that is still open has nothing in it.
        if node.removed {
            return Ok(Vec::new());
        }
        let items: Vec<_> = self
            .vol
            .index(dir)?
            .items
            .range(from..)
            .take(BATCH)
            .map(|(_, item)| item.clone())
            .collect();
        items
            .into_iter()
            .map(|item| {
                let ino = self.vol.node_for(dir, &item)?;
                let kind = if item.is_dir {
                    FileType::Dir
                } else {
                    FileType::File
                };
                Ok((
                    DirEntry {
                        ino,
                        kind,
                        name: item.name,
                    },
                    u64::from(item.slot) + 1,
                ))
            })
            .collect()
    }

    fn statfs(&mut self) -> Result<StatFs> {
        let free = self
            .vol
            .fat
            .free_count(&self.vol.disk)?
            .saturating_add(self.vol.deferred_count)
            .min(self.vol.geo.clusters);
        let cs = self.vol.geo.cluster_size;
        let mut fs_type = [0; 16];
        fs_type[..3].copy_from_slice(b"fat");
        Ok(StatFs {
            total_bytes: u64::from(self.vol.geo.clusters) * u64::from(cs),
            free_bytes: u64::from(free) * u64::from(cs),
            total_inodes: 0,
            free_inodes: 0,
            block_size: cs,
            flags: u32::from(self.vol.writable().is_err()),
            fs_type,
        })
    }

    fn hold(&mut self, ino: Ino) {
        if let Ok(node) = self.vol.node_mut(ino) {
            node.holds += 1;
        }
    }

    fn forget(&mut self, ino: Ino) {
        let Ok(node) = self.vol.node_mut(ino) else {
            return;
        };
        node.holds = node.holds.saturating_sub(1);
        if node.holds > 0 {
            return;
        }
        if node.removed {
            self.vol.destroy(ino);
            return;
        }
        // Directories keep their chain, their entries are reached through it.
        if !node.is_dir() {
            node.chain = None;
        }
        // A closed file should be on the disk, as users of removable media expect.
        // A failure shows at the next operation and in `sync`.
        let is_dir = node.is_dir();
        if node.written && !self.vol.read_only {
            let _ = self.vol.commit();
        }
        // Reclaim unreferenced clean non-directory leaf nodes so traversing large
        // trees does not grow `nodes` and `by_pos` without bound.
        if !is_dir {
            self.vol.evict_unused_leaves();
        }
    }

    fn unmount(&mut self) -> Result<()> {
        if !self.mounted {
            return Ok(());
        }
        self.mounted = false;
        if self.vol.read_only {
            return Ok(());
        }
        let result = self.finish();
        self.vol.read_only = true;
        result
    }

    fn finish(&mut self) -> Result<()> {
        if self.vol.disk.broken {
            return Err(Errno::EIO);
        }
        let orphans: Vec<Ino> = self
            .vol
            .nodes
            .iter()
            .filter(|(_, n)| n.removed)
            .map(|(&ino, _)| ino)
            .collect();
        for ino in orphans {
            self.vol.destroy(ino);
        }
        self.vol.commit()?;
        if self.vol.geo.fsinfo != 0 && self.vol.fat.free.is_none() {
            self.vol.fat.free_count(&self.vol.disk)?;
            self.vol.commit()?;
        }
        // A volume that was not clean before stays so until a check.
        if self.was_clean {
            self.vol.set_in_use(false)?;
        }
        self.vol.disk.flush()
    }
}

impl<L: RawMutex> Fat<L> {
    /// Mounts the volume on `dev`, which is a whole disk or a partition.
    ///
    /// Fails with `EINVAL` when there is no FAT volume or it is larger than the
    /// device. It is mounted read-only when the options or the device say so.
    /// A volume that was not clean is mounted all the same.
    ///
    /// Unless read-only, the volume is marked as in use until [`Fat::unmount`].
    pub fn mount(dev: Arc<dyn BlockDevice>, options: MountOptions) -> Result<Fat<L>> {
        let disk = Disk::new(dev)?;
        let mut boot = vec![0; 512];
        disk.read(0, &mut boot)?;
        let geo = Geometry::parse(&boot).ok_or(Errno::EINVAL)?;
        if geo.sector_offset(geo.total_sectors) > disk.bytes() {
            return Err(Errno::EINVAL);
        }
        let read_only = options.read_only || disk.device_read_only();
        let mut vol = Volume::new(disk, geo, read_only);
        let info = vol.read_fsinfo()?;
        let was_clean = vol.is_clean()?;
        if let Some((free, next)) = info {
            if vol.geo.valid_cluster(next) {
                vol.fat.next = next;
            }
            // After a crash the count may be anything.
            if was_clean && free <= vol.geo.clusters {
                vol.fat.free = Some(free);
            }
        }
        // Fails here rather than on first use when the root directory is damaged.
        vol.index(ROOT)?;
        if !read_only {
            vol.set_in_use(true)?;
        }
        Ok(Fat {
            state: Mutex::new(State {
                vol,
                options,
                was_clean,
                mounted: true,
            }),
        })
    }

    /// Whether the volume had been unmounted properly when it was mounted. When
    /// not, it should be checked with a tool such as `fsck.vfat`.
    pub fn was_clean(&self) -> bool {
        self.state.lock().was_clean
    }

    /// True when nothing can be written, also after a write to the device failed.
    pub fn read_only(&self) -> bool {
        self.state.lock().vol.writable().is_err()
    }

    /// Which kind of FAT this is.
    pub fn fat_type(&self) -> FatType {
        self.state.lock().vol.geo.fat_type
    }

    /// The volume label, empty when there is none.
    pub fn label(&self) -> String {
        let mut s = self.state.lock();
        let in_root = s.vol.index(ROOT).ok().and_then(|i| i.label());
        name::label_text(&in_root.unwrap_or(s.vol.geo.label))
    }

    /// The volume serial number.
    pub fn volume_id(&self) -> u32 {
        self.state.lock().vol.geo.volume_id
    }

    /// Frees files that were deleted while open, writes everything back and
    /// marks the volume clean. Afterwards the file system can only be read.
    /// Dropping the value does the same, but cannot report failures.
    pub fn unmount(&self) -> Result<()> {
        self.state.lock().unmount()
    }
}

impl<L: RawMutex> Drop for Fat<L> {
    fn drop(&mut self) {
        // Failures leave the volume marked as in use, which is correct.
        let _ = self.state.get_mut().unmount();
    }
}

impl<L: RawMutex + Send + Sync> FileSystem for Fat<L> {
    fn root(&self) -> Ino {
        ROOT
    }

    fn lookup(&self, dir: Ino, name: &str) -> Result<Ino> {
        let mut s = self.state.lock();
        let item = s.vol.find(dir, name)?.ok_or(Errno::ENOENT)?;
        s.vol.node_for(dir, &item)
    }

    fn stat(&self, ino: Ino) -> Result<Stat> {
        self.state.lock().stat(ino)
    }

    fn read(&self, ino: Ino, offset: u64, buf: &mut [u8]) -> Result<usize> {
        self.state.lock().vol.read(ino, offset, buf)
    }

    fn write(&self, ino: Ino, offset: u64, buf: &[u8], now: i64) -> Result<usize> {
        let mut s = self.state.lock();
        s.vol.writable()?;
        let tz = s.options.utc_offset_minutes;
        s.vol.write(ino, offset, buf, now, tz)
    }

    fn truncate(&self, ino: Ino, size: u64, now: i64) -> Result<()> {
        let mut s = self.state.lock();
        s.vol.writable()?;
        let tz = s.options.utc_offset_minutes;
        s.vol.truncate(ino, size, now, tz)
    }

    /// Owner and group of `node` are not stored. A mode without the write bit
    /// of the owner sets the read only attribute.
    fn create(&self, dir: Ino, name: &str, node: NewNode) -> Result<Ino> {
        let mut s = self.state.lock();
        s.vol.writable()?;
        let tz = s.options.utc_offset_minutes;
        s.vol.make(dir, name, node.mode, false, node.now, tz)
    }

    fn mkdir(&self, dir: Ino, name: &str, node: NewNode) -> Result<Ino> {
        let mut s = self.state.lock();
        s.vol.writable()?;
        let tz = s.options.utc_offset_minutes;
        s.vol.make(dir, name, node.mode, true, node.now, tz)
    }

    fn unlink(&self, dir: Ino, name: &str, now: i64) -> Result<()> {
        let mut s = self.state.lock();
        s.vol.writable()?;
        let tz = s.options.utc_offset_minutes;
        s.vol.remove(dir, name, false, now, tz)
    }

    fn rmdir(&self, dir: Ino, name: &str, now: i64) -> Result<()> {
        let mut s = self.state.lock();
        s.vol.writable()?;
        let tz = s.options.utc_offset_minutes;
        s.vol.remove(dir, name, true, now, tz)
    }

    /// Unlike the trait asks for POSIX file systems, a power cut during a
    /// rename can lose the moved file to a check, see the crate documentation.
    /// A replaced name always exists with its old or its new contents.
    fn rename(&self, dir: Ino, name: &str, new_dir: Ino, new_name: &str, now: i64) -> Result<()> {
        let mut s = self.state.lock();
        s.vol.writable()?;
        let tz = s.options.utc_offset_minutes;
        s.vol.rename(dir, name, new_dir, new_name, now, tz)
    }

    fn readdir(
        &self,
        dir: Ino,
        mut cookie: u64,
        each: &mut dyn FnMut(DirEntry, u64) -> bool,
    ) -> Result<()> {
        loop {
            // The lock is not held while the caller looks at the names.
            let batch = self.state.lock().list(dir, cookie)?;
            if batch.is_empty() {
                return Ok(());
            }
            for (entry, after) in batch {
                cookie = after;
                if !each(entry, after) {
                    return Ok(());
                }
            }
        }
    }

    fn set_attr(&self, ino: Ino, attr: SetAttr, _now: i64) -> Result<()> {
        self.state.lock().set_attr(ino, attr)
    }

    fn statfs(&self) -> Result<StatFs> {
        self.state.lock().statfs()
    }

    fn sync(&self) -> Result<()> {
        self.state.lock().vol.commit()
    }

    fn hold(&self, ino: Ino) {
        self.state.lock().hold(ino);
    }

    fn forget(&self, ino: Ino) {
        self.state.lock().forget(ino);
    }
}
