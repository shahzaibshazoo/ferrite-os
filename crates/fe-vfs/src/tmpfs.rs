//! A file system in memory, for `/tmp`, `/run` and `/data` without a disk.

use crate::path::check_name;
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ops::Bound;
use core::ptr::NonNull;
use fe_abi::{Errno, PAGE_SIZE, Result};
use fe_hal::fs::{DirEntry, FileSystem, FileType, Ino, NewNode, SetAttr, Stat, StatFs};
use fe_hal::{Mutex, RawMutex};

const PAGE: u64 = PAGE_SIZE as u64;
const ROOT: Ino = 1;
const MAX_FILE: u64 = i64::MAX as u64;
const MAX_LINKS: u32 = 65000;
/// Size a directory reports for each entry.
const ENTRY_SIZE: u64 = 32;
/// Fixed budget charge per non-root inode.
const INODE_BYTES: u64 = 128;
/// Fixed budget charge per directory entry in addition to the stored name copies.
const ENTRY_BYTES: u64 = 64;

/// Source of zero-filled 4 KiB pages for [`TmpFs`].
///
/// The kernel provides an implementation backed by user-allocatable frames so
/// that files in `/tmp` cannot exhaust the pages reserved for the kernel.
pub trait PageSource: Send + Sync {
    /// Allocates one zero-filled page of [`PAGE_SIZE`] bytes.
    fn alloc(&self) -> Result<*mut u8>;

    /// Frees a page previously returned by [`PageSource::alloc`].
    ///
    /// # Safety
    /// `ptr` must have come from [`PageSource::alloc`] on this source and must
    /// not be accessed afterwards.
    unsafe fn free(&self, ptr: *mut u8);

    /// Whether enough user memory remains for metadata allocations.
    fn has_room(&self) -> bool {
        true
    }
}

/// Default page source backed by the global allocator.
struct HeapPages;

impl PageSource for HeapPages {
    fn alloc(&self) -> Result<*mut u8> {
        let mut page = Vec::new();
        page.try_reserve_exact(PAGE_SIZE)
            .map_err(|_| Errno::ENOMEM)?;
        page.resize(PAGE_SIZE, 0);
        let boxed = page.into_boxed_slice();
        Ok(Box::into_raw(boxed) as *mut u8)
    }

    unsafe fn free(&self, ptr: *mut u8) {
        // SAFETY: `ptr` came from `Box::into_raw` on a boxed slice of length `PAGE_SIZE`.
        unsafe {
            drop(Box::from_raw(core::ptr::slice_from_raw_parts_mut(
                ptr, PAGE_SIZE,
            )))
        };
    }
}

/// One owned 4 KiB page drawn from a [`PageSource`].
struct Page {
    ptr: NonNull<u8>,
    source: Arc<dyn PageSource>,
}

// SAFETY: each `Page` exclusively owns its `PAGE_SIZE` buffer until `Drop`.
unsafe impl Send for Page {}
// SAFETY: shared references only allow reading the exclusively owned buffer.
unsafe impl Sync for Page {}

impl Page {
    fn as_slice(&self) -> &[u8] {
        // SAFETY: `ptr` points to `PAGE_SIZE` initialized bytes owned by `self`.
        unsafe { core::slice::from_raw_parts(self.ptr.as_ptr(), PAGE_SIZE) }
    }

    fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: `ptr` points to `PAGE_SIZE` initialized bytes exclusively owned by `self`.
        unsafe { core::slice::from_raw_parts_mut(self.ptr.as_ptr(), PAGE_SIZE) }
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        // SAFETY: `ptr` was allocated by `self.source` and is never used again.
        unsafe { self.source.free(self.ptr.as_ptr()) };
    }
}

fn try_string(s: &str) -> Result<String> {
    let mut out = String::new();
    out.try_reserve_exact(s.len()).map_err(|_| Errno::ENOMEM)?;
    out.push_str(s);
    Ok(out)
}

fn name_bytes(name: &str) -> u64 {
    ENTRY_BYTES + name.len() as u64 * 2
}

struct File {
    size: u64,
    /// Only pages that have been written. Bytes behind `size` are zero.
    pages: BTreeMap<u64, Page>,
}

#[derive(Clone, Copy)]
struct Slot {
    ino: Ino,
    /// Position in `order`, the readdir cookie.
    seq: u64,
}

#[derive(Default)]
struct Directory {
    names: BTreeMap<String, Slot>,
    /// The entries in the order they appeared, so that a listing can continue
    /// after names were added or removed.
    order: BTreeMap<u64, String>,
    last_seq: u64,
    parent: Ino,
}

impl Directory {
    fn insert_owned(&mut self, key: String, ordered: String, ino: Ino, seq: Option<u64>) {
        let seq = seq.unwrap_or_else(|| {
            self.last_seq += 1;
            self.last_seq
        });
        self.names.insert(key, Slot { ino, seq });
        self.order.insert(seq, ordered);
    }

    fn remove(&mut self, name: &str) -> Option<Slot> {
        let slot = self.names.remove(name)?;
        self.order.remove(&slot.seq);
        Some(slot)
    }
}

enum Data {
    File(File),
    Dir(Directory),
    Symlink(String),
}

struct Inode {
    mode: u32,
    uid: u32,
    gid: u32,
    atime: i64,
    mtime: i64,
    ctime: i64,
    nlink: u32,
    holds: u64,
    data: Data,
}

impl Inode {
    /// Budget bytes accounted to this inode (excluding directory entry names).
    fn bytes(&self) -> u64 {
        let content = match &self.data {
            Data::File(file) => file.pages.len() as u64 * PAGE,
            Data::Dir(_) => 0,
            Data::Symlink(target) => target.len() as u64,
        };
        INODE_BYTES + content
    }

    fn kind(&self) -> FileType {
        match self.data {
            Data::File(_) => FileType::File,
            Data::Dir(_) => FileType::Dir,
            Data::Symlink(_) => FileType::Symlink,
        }
    }

    fn touch(&mut self, now: i64) {
        self.mtime = now;
        self.ctime = now;
    }
}

struct Inner {
    inodes: BTreeMap<Ino, Inode>,
    /// Numbers are never used twice.
    last_ino: Ino,
    max_bytes: u64,
    used_bytes: u64,
    max_inodes: u64,
    /// Hard links beyond the first name. They count against `max_inodes`.
    extra_names: u64,
    pages: Arc<dyn PageSource>,
}

impl Inner {
    fn get(&self, ino: Ino) -> Result<&Inode> {
        self.inodes.get(&ino).ok_or(Errno::ENOENT)
    }

    fn get_mut(&mut self, ino: Ino) -> Result<&mut Inode> {
        self.inodes.get_mut(&ino).ok_or(Errno::ENOENT)
    }

    fn dir(&self, ino: Ino) -> Result<&Directory> {
        match &self.get(ino)?.data {
            Data::Dir(dir) => Ok(dir),
            _ => Err(Errno::ENOTDIR),
        }
    }

    fn dir_mut(&mut self, ino: Ino) -> Result<&mut Directory> {
        match &mut self.get_mut(ino)?.data {
            Data::Dir(dir) => Ok(dir),
            _ => Err(Errno::ENOTDIR),
        }
    }

    fn child(&self, dir: Ino, name: &str) -> Result<Slot> {
        self.dir(dir)?.names.get(name).copied().ok_or(Errno::ENOENT)
    }

    fn inode_count(&self) -> u64 {
        self.inodes.len() as u64 + self.extra_names
    }

    /// `name` can be added to `dir`.
    fn check_free(&self, dir: Ino, name: &str) -> Result<()> {
        check_name(name)?;
        let entries = self.dir(dir)?;
        // Nothing can be made in a removed directory that is still open.
        if self.get(dir)?.nlink == 0 {
            return Err(Errno::ENOENT);
        }
        if entries.names.contains_key(name) {
            return Err(Errno::EEXIST);
        }
        Ok(())
    }

    fn add(&mut self, dir: Ino, name: &str, node: NewNode, data: Data) -> Result<Ino> {
        self.check_free(dir, name)?;
        if self.inode_count() >= self.max_inodes {
            return Err(Errno::ENOSPC);
        }
        let is_dir = matches!(data, Data::Dir(_));
        let inode = Inode {
            mode: node.mode & 0o7777,
            uid: node.uid,
            gid: node.gid,
            atime: node.now,
            mtime: node.now,
            ctime: node.now,
            nlink: if is_dir { 2 } else { 1 },
            holds: 0,
            data,
        };
        let need = inode.bytes() + name_bytes(name);
        if need > self.max_bytes - self.used_bytes {
            return Err(Errno::ENOSPC);
        }
        if !self.pages.has_room() {
            return Err(Errno::ENOMEM);
        }
        let key = try_string(name)?;
        let ordered = try_string(name)?;
        self.used_bytes += need;
        self.last_ino += 1;
        let ino = self.last_ino;
        self.inodes.insert(ino, inode);
        self.dir_mut(dir)?.insert_owned(key, ordered, ino, None);
        let parent = self.get_mut(dir)?;
        parent.touch(node.now);
        if is_dir {
            parent.nlink += 1;
        }
        Ok(ino)
    }

    /// Frees an inode that has neither a name nor a user.
    fn reap(&mut self, ino: Ino) {
        let dead = self
            .inodes
            .get(&ino)
            .is_some_and(|i| i.nlink == 0 && i.holds == 0);
        if dead && let Some(inode) = self.inodes.remove(&ino) {
            self.used_bytes -= inode.bytes();
        }
    }

    /// One name of a file or the only name of an empty directory is gone.
    fn drop_name(&mut self, ino: Ino, parent: Ino, now: i64) -> Result<()> {
        let inode = self.get_mut(ino)?;
        inode.ctime = now;
        if inode.kind() == FileType::Dir {
            inode.nlink = 0;
            self.get_mut(parent)?.nlink -= 1;
        } else {
            inode.nlink -= 1;
            if inode.nlink > 0 {
                self.extra_names -= 1;
            }
        }
        self.reap(ino);
        Ok(())
    }

    /// True when `dir` is `ancestor` or lies below it.
    fn is_within(&self, mut dir: Ino, ancestor: Ino) -> bool {
        loop {
            if dir == ancestor {
                return true;
            }
            match self.dir(dir) {
                Ok(d) if dir != ROOT => dir = d.parent,
                _ => return false,
            }
        }
    }
}

/// A file system that lives in memory and is gone after a restart.
///
/// Files are kept as separate 4 KiB pages, so holes take no space. The limit
/// given to [`TmpFs::new`] or [`TmpFs::with_pages`] covers file contents,
/// inodes, directory entry names and all link targets. The number of files is
/// limited to one for every page of that size, with at least 1024, and each
/// further hard link counts as a file.
pub struct TmpFs<L: RawMutex> {
    inner: Mutex<L, Inner>,
}

impl<L: RawMutex> TmpFs<L> {
    /// An empty file system of at most `max_bytes`, backed by the global heap,
    /// with the owner, mode and time of its root directory from `root`.
    pub fn new(max_bytes: u64, root: NewNode) -> TmpFs<L> {
        Self::with_pages(max_bytes, root, Arc::new(HeapPages))
    }

    /// An empty file system of at most `max_bytes` whose file pages come from `pages`.
    pub fn with_pages(max_bytes: u64, root: NewNode, pages: Arc<dyn PageSource>) -> TmpFs<L> {
        let max_pages = max_bytes / PAGE;
        let max_bytes = max_pages * PAGE;
        let mut inodes = BTreeMap::new();
        inodes.insert(
            ROOT,
            Inode {
                mode: root.mode & 0o7777,
                uid: root.uid,
                gid: root.gid,
                atime: root.now,
                mtime: root.now,
                ctime: root.now,
                nlink: 2,
                holds: 0,
                data: Data::Dir(Directory {
                    parent: ROOT,
                    ..Directory::default()
                }),
            },
        );
        TmpFs {
            inner: Mutex::new(Inner {
                inodes,
                last_ino: ROOT,
                max_bytes,
                used_bytes: 0,
                max_inodes: max_pages.clamp(1024, 1 << 20),
                extra_names: 0,
                pages,
            }),
        }
    }
}

impl<L: RawMutex + Send + Sync> FileSystem for TmpFs<L> {
    fn root(&self) -> Ino {
        ROOT
    }

    fn lookup(&self, dir: Ino, name: &str) -> Result<Ino> {
        Ok(self.inner.lock().child(dir, name)?.ino)
    }

    fn stat(&self, ino: Ino) -> Result<Stat> {
        let inner = self.inner.lock();
        let inode = inner.get(ino)?;
        let (size, allocated) = match &inode.data {
            Data::File(file) => (file.size, file.pages.len() as u64 * PAGE),
            Data::Dir(dir) => (dir.names.len() as u64 * ENTRY_SIZE, 0),
            Data::Symlink(target) => (target.len() as u64, 0),
        };
        Ok(Stat {
            ino,
            size,
            allocated,
            atime: inode.atime,
            mtime: inode.mtime,
            ctime: inode.ctime,
            mode: inode.mode,
            nlink: inode.nlink,
            uid: inode.uid,
            gid: inode.gid,
            kind: inode.kind(),
            ..Stat::default()
        })
    }

    fn read(&self, ino: Ino, offset: u64, buf: &mut [u8]) -> Result<usize> {
        let inner = self.inner.lock();
        let file = match &inner.get(ino)?.data {
            Data::File(file) => file,
            Data::Dir(_) => return Err(Errno::EISDIR),
            Data::Symlink(_) => return Err(Errno::EINVAL),
        };
        let count = file.size.saturating_sub(offset).min(buf.len() as u64) as usize;
        let mut done = 0;
        while done < count {
            let at = offset + done as u64;
            let within = (at % PAGE) as usize;
            let take = (PAGE_SIZE - within).min(count - done);
            let out = &mut buf[done..done + take];
            match file.pages.get(&(at / PAGE)) {
                Some(page) => out.copy_from_slice(&page.as_slice()[within..within + take]),
                None => out.fill(0),
            }
            done += take;
        }
        Ok(count)
    }

    fn write(&self, ino: Ino, offset: u64, buf: &[u8], now: i64) -> Result<usize> {
        let mut guard = self.inner.lock();
        let inner = &mut *guard;
        let pages = inner.pages.clone();
        let max_bytes = inner.max_bytes;
        let used_bytes = &mut inner.used_bytes;
        let inode = inner.inodes.get_mut(&ino).ok_or(Errno::ENOENT)?;
        let file = match &mut inode.data {
            Data::File(file) => file,
            Data::Dir(_) => return Err(Errno::EISDIR),
            Data::Symlink(_) => return Err(Errno::EINVAL),
        };
        if buf.is_empty() {
            return Ok(0);
        }
        if offset
            .checked_add(buf.len() as u64)
            .is_none_or(|end| end > MAX_FILE)
        {
            return Err(Errno::EFBIG);
        }
        let mut done = 0;
        let mut failure = Errno::ENOSPC;
        while done < buf.len() {
            let at = offset + done as u64;
            let within = (at % PAGE) as usize;
            let take = (PAGE_SIZE - within).min(buf.len() - done);
            let page = match file.pages.entry(at / PAGE) {
                alloc::collections::btree_map::Entry::Occupied(page) => page.into_mut(),
                alloc::collections::btree_map::Entry::Vacant(slot) => {
                    if PAGE > max_bytes - *used_bytes {
                        break;
                    }
                    let allocated = pages
                        .alloc()
                        .and_then(|ptr| NonNull::new(ptr).ok_or(Errno::ENOMEM))
                        .map(|ptr| Page {
                            ptr,
                            source: pages.clone(),
                        });
                    match allocated {
                        Ok(page) => {
                            *used_bytes += PAGE;
                            slot.insert(page)
                        }
                        Err(e) => {
                            failure = e;
                            break;
                        }
                    }
                }
            };
            page.as_mut_slice()[within..within + take].copy_from_slice(&buf[done..done + take]);
            done += take;
        }
        if done == 0 {
            return Err(failure);
        }
        file.size = file.size.max(offset + done as u64);
        inode.touch(now);
        Ok(done)
    }

    fn truncate(&self, ino: Ino, size: u64, now: i64) -> Result<()> {
        let mut guard = self.inner.lock();
        let inner = &mut *guard;
        let inode = inner.inodes.get_mut(&ino).ok_or(Errno::ENOENT)?;
        let file = match &mut inode.data {
            Data::File(file) => file,
            Data::Dir(_) => return Err(Errno::EISDIR),
            Data::Symlink(_) => return Err(Errno::EINVAL),
        };
        if size > MAX_FILE {
            return Err(Errno::EFBIG);
        }
        if size < file.size {
            let gone = file.pages.split_off(&size.div_ceil(PAGE));
            inner.used_bytes -= gone.len() as u64 * PAGE;
            let within = (size % PAGE) as usize;
            if within != 0
                && let Some(page) = file.pages.get_mut(&(size / PAGE))
            {
                page.as_mut_slice()[within..].fill(0);
            }
        }
        file.size = size;
        inode.touch(now);
        Ok(())
    }

    fn create(&self, dir: Ino, name: &str, node: NewNode) -> Result<Ino> {
        let file = File {
            size: 0,
            pages: BTreeMap::new(),
        };
        self.inner.lock().add(dir, name, node, Data::File(file))
    }

    fn mkdir(&self, dir: Ino, name: &str, node: NewNode) -> Result<Ino> {
        let data = Data::Dir(Directory {
            parent: dir,
            ..Directory::default()
        });
        self.inner.lock().add(dir, name, node, data)
    }

    fn symlink(&self, dir: Ino, name: &str, target: &str, node: NewNode) -> Result<Ino> {
        if target.is_empty() {
            return Err(Errno::ENOENT);
        }
        if target.len() > fe_abi::fs::PATH_MAX {
            return Err(Errno::ENAMETOOLONG);
        }
        let mut inner = self.inner.lock();
        // Validate name and directory before budget or page-room checks so EEXIST,
        // ENAMETOOLONG, EINVAL and ENOTDIR take precedence over ENOSPC and ENOMEM.
        inner.check_free(dir, name)?;
        if inner.inode_count() >= inner.max_inodes {
            return Err(Errno::ENOSPC);
        }
        // Check budget before allocating the target copy.
        let need = INODE_BYTES + target.len() as u64 + name_bytes(name);
        if need > inner.max_bytes - inner.used_bytes {
            return Err(Errno::ENOSPC);
        }
        if !inner.pages.has_room() {
            return Err(Errno::ENOMEM);
        }
        let owned = try_string(target)?;
        inner.add(dir, name, node, Data::Symlink(owned))
    }

    fn readlink(&self, ino: Ino) -> Result<String> {
        match &self.inner.lock().get(ino)?.data {
            Data::Symlink(target) => try_string(target),
            _ => Err(Errno::EINVAL),
        }
    }

    fn link(&self, ino: Ino, dir: Ino, name: &str, now: i64) -> Result<()> {
        let mut inner = self.inner.lock();
        let inode = inner.get(ino)?;
        if inode.kind() == FileType::Dir {
            return Err(Errno::EPERM);
        }
        // A file that lost its last name does not get a new one.
        if inode.nlink == 0 {
            return Err(Errno::ENOENT);
        }
        if inode.nlink >= MAX_LINKS {
            return Err(Errno::EMLINK);
        }
        inner.check_free(dir, name)?;
        if inner.inode_count() >= inner.max_inodes {
            return Err(Errno::ENOSPC);
        }
        let need = name_bytes(name);
        if need > inner.max_bytes - inner.used_bytes {
            return Err(Errno::ENOSPC);
        }
        if !inner.pages.has_room() {
            return Err(Errno::ENOMEM);
        }
        let key = try_string(name)?;
        let ordered = try_string(name)?;
        inner.used_bytes += need;
        inner.dir_mut(dir)?.insert_owned(key, ordered, ino, None);
        inner.get_mut(dir)?.touch(now);
        let inode = inner.get_mut(ino)?;
        inode.nlink += 1;
        inode.ctime = now;
        inner.extra_names += 1;
        Ok(())
    }

    fn unlink(&self, dir: Ino, name: &str, now: i64) -> Result<()> {
        let mut inner = self.inner.lock();
        let ino = inner.child(dir, name)?.ino;
        if inner.get(ino)?.kind() == FileType::Dir {
            return Err(Errno::EISDIR);
        }
        inner.dir_mut(dir)?.remove(name);
        inner.used_bytes -= name_bytes(name);
        inner.get_mut(dir)?.touch(now);
        inner.drop_name(ino, dir, now)
    }

    fn rmdir(&self, dir: Ino, name: &str, now: i64) -> Result<()> {
        let mut inner = self.inner.lock();
        let ino = inner.child(dir, name)?.ino;
        if !inner.dir(ino)?.names.is_empty() {
            return Err(Errno::ENOTEMPTY);
        }
        inner.dir_mut(dir)?.remove(name);
        inner.used_bytes -= name_bytes(name);
        inner.get_mut(dir)?.touch(now);
        inner.drop_name(ino, dir, now)
    }

    fn rename(&self, dir: Ino, name: &str, new_dir: Ino, new_name: &str, now: i64) -> Result<()> {
        check_name(new_name)?;
        let mut inner = self.inner.lock();
        let source = inner.child(dir, name)?;
        inner.dir(new_dir)?;
        if inner.get(new_dir)?.nlink == 0 {
            return Err(Errno::ENOENT);
        }
        let is_dir = inner.get(source.ino)?.kind() == FileType::Dir;
        let target = match inner.child(new_dir, new_name) {
            Ok(slot) => Some(slot),
            Err(Errno::ENOENT) => None,
            Err(e) => return Err(e),
        };
        // Two names of one file, or the same name: nothing changes.
        if target.is_some_and(|t| t.ino == source.ino) {
            return Ok(());
        }
        if is_dir && inner.is_within(new_dir, source.ino) {
            return Err(Errno::EINVAL);
        }
        if let Some(target) = target {
            let target_is_dir = inner.get(target.ino)?.kind() == FileType::Dir;
            match (is_dir, target_is_dir) {
                (true, false) => return Err(Errno::ENOTDIR),
                (false, true) => return Err(Errno::EISDIR),
                (true, true) if !inner.dir(target.ino)?.names.is_empty() => {
                    return Err(Errno::ENOTEMPTY);
                }
                _ => {}
            }
        }
        let added = name_bytes(new_name);
        let freed = name_bytes(name) + if target.is_some() { added } else { 0 };
        let extra = added.saturating_sub(freed);
        if extra > inner.max_bytes - inner.used_bytes {
            return Err(Errno::ENOSPC);
        }
        // Even when extra == 0, inserting into a destination directory can allocate
        // fresh BTreeMap nodes and name strings on the kernel heap.
        if !inner.pages.has_room() {
            return Err(Errno::ENOMEM);
        }
        let key = try_string(new_name)?;
        let ordered = try_string(new_name)?;
        if let Some(target) = target {
            inner.dir_mut(new_dir)?.remove(new_name);
            inner.used_bytes -= added;
            inner.drop_name(target.ino, new_dir, now)?;
        }
        inner.dir_mut(dir)?.remove(name);
        inner.used_bytes -= name_bytes(name);
        // Keep the listing position where possible, so that a listing that is
        // under way does not show the entry a second time.
        let seq = target
            .map(|t| t.seq)
            .or((dir == new_dir).then_some(source.seq));
        inner
            .dir_mut(new_dir)?
            .insert_owned(key, ordered, source.ino, seq);
        inner.used_bytes += added;
        inner.get_mut(dir)?.touch(now);
        inner.get_mut(new_dir)?.touch(now);
        if is_dir {
            inner.dir_mut(source.ino)?.parent = new_dir;
            inner.get_mut(dir)?.nlink -= 1;
            inner.get_mut(new_dir)?.nlink += 1;
        }
        inner.get_mut(source.ino)?.ctime = now;
        Ok(())
    }

    fn readdir(
        &self,
        dir: Ino,
        cookie: u64,
        each: &mut dyn FnMut(DirEntry, u64) -> bool,
    ) -> Result<()> {
        let mut after = cookie;
        loop {
            // The lock is not held during `each`, which may call back in here.
            let (entry, seq) = {
                let inner = self.inner.lock();
                let entries = inner.dir(dir)?;
                let range = (Bound::Excluded(after), Bound::Unbounded);
                let Some((&seq, name)) = entries.order.range(range).next() else {
                    return Ok(());
                };
                let ino = entries.names.get(name).ok_or(Errno::EIO)?.ino;
                let entry = DirEntry {
                    ino,
                    kind: inner.get(ino)?.kind(),
                    name: try_string(name)?,
                };
                (entry, seq)
            };
            if !each(entry, seq) {
                return Ok(());
            }
            after = seq;
        }
    }

    fn set_attr(&self, ino: Ino, attr: SetAttr, now: i64) -> Result<()> {
        let mut inner = self.inner.lock();
        let inode = inner.get_mut(ino)?;
        if let Some(mode) = attr.mode {
            inode.mode = mode & 0o7777;
        }
        inode.uid = attr.uid.unwrap_or(inode.uid);
        inode.gid = attr.gid.unwrap_or(inode.gid);
        inode.atime = attr.atime.unwrap_or(inode.atime);
        inode.mtime = attr.mtime.unwrap_or(inode.mtime);
        inode.ctime = now;
        Ok(())
    }

    fn statfs(&self) -> Result<StatFs> {
        let inner = self.inner.lock();
        let mut info = StatFs {
            total_bytes: inner.max_bytes,
            free_bytes: inner.max_bytes - inner.used_bytes,
            total_inodes: inner.max_inodes,
            free_inodes: inner.max_inodes.saturating_sub(inner.inode_count()),
            block_size: PAGE_SIZE as u32,
            ..StatFs::default()
        };
        fe_abi::sys::set_text(&mut info.fs_type, "tmpfs");
        Ok(info)
    }

    fn sync(&self) -> Result<()> {
        Ok(())
    }

    fn hold(&self, ino: Ino) {
        if let Some(inode) = self.inner.lock().inodes.get_mut(&ino) {
            inode.holds += 1;
        }
    }

    fn forget(&self, ino: Ino) {
        let mut inner = self.inner.lock();
        if let Some(inode) = inner.inodes.get_mut(&ino) {
            inode.holds = inode.holds.saturating_sub(1);
            inner.reap(ino);
        }
    }
}
