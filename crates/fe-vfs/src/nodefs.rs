//! A file system whose entries are registered while the system runs, the
//! base of `/dev` and `/proc`.

use crate::mount::SpecialFs;
use crate::path::check_name;
use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::ops::Bound;
use fe_abi::{Errno, PAGE_SIZE, Result};
use fe_hal::fs::{DirEntry, FileSystem, FileType, Ino, NewNode, SetAttr, Stat, StatFs};
use fe_hal::{Mutex, RawMutex};

/// Permissions and owner of an entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Perm {
    /// Permission bits.
    pub mode: u32,
    /// Owner.
    pub uid: u32,
    /// Group.
    pub gid: u32,
}

impl Perm {
    /// Owned by root and its group.
    pub const fn new(mode: u32) -> Perm {
        Perm {
            mode,
            uid: 0,
            gid: 0,
        }
    }

    /// Owned by the given user and group.
    pub const fn owned(mode: u32, uid: u32, gid: u32) -> Perm {
        Perm { mode, uid, gid }
    }
}

type TextFn = Arc<dyn Fn() -> Result<Vec<u8>> + Send + Sync>;
type LinkFn = Arc<dyn Fn() -> Result<String> + Send + Sync>;

/// Something that can be registered in a [`NodeFs`].
#[derive(Clone)]
pub enum Entry {
    /// A directory.
    Dir,
    /// A character device, the number means what the kernel says it means.
    CharDevice(u64),
    /// A block device.
    BlockDevice(u64),
    /// A symbolic link with a fixed target.
    Symlink(String),
    /// A symbolic link whose target is asked for each time it is read.
    LinkWith(LinkFn),
    /// A read-only file whose content is made when it is opened.
    File(TextFn),
}

impl Entry {
    /// A file with generated content, for example `/proc/meminfo`.
    ///
    /// The callback runs in the thread that opens the file, without any lock
    /// of the file system held.
    pub fn file(content: impl Fn() -> Result<Vec<u8>> + Send + Sync + 'static) -> Entry {
        Entry::File(Arc::new(content))
    }

    /// A link with a generated target, for example `/proc/self`.
    ///
    /// The callback runs while a path is walked, possibly with the namespace
    /// lock of the Vfs held, so it must not call anything that changes names,
    /// mounts or attributes. [`crate::Node::path`] is safe.
    pub fn link_with(target: impl Fn() -> Result<String> + Send + Sync + 'static) -> Entry {
        Entry::LinkWith(Arc::new(target))
    }
}

/// One file in each directory of a [`Numbered`] set.
#[derive(Clone, Copy, Debug)]
pub struct NumberedFile {
    /// Name inside the directory of the number.
    pub name: &'static str,
    /// Permission bits. The owner is that of the directory.
    pub mode: u32,
    /// A symbolic link, answered by [`Numbered::readlink`], instead of a file.
    pub link: bool,
}

/// Directories named by numbers that come and go, such as the process ids in
/// `/proc`. No method is called with a lock of the file system held.
///
/// `owner`, `files` and `readlink` are called while paths are walked, possibly
/// with the namespace lock of the Vfs held, so they must not call anything
/// that changes names, mounts or attributes.
pub trait Numbered: Send + Sync {
    /// The numbers that exist now, in any order. Numbers of 2^40 and above are
    /// left out.
    fn numbers(&self) -> Vec<u64>;
    /// Owner and group of one number, None when it does not exist.
    fn owner(&self, number: u64) -> Option<(u32, u32)>;
    /// The files in every directory, at most 255.
    fn files(&self) -> &[NumberedFile];
    /// Content of the file `name` of a number.
    fn read(&self, number: u64, name: &str) -> Result<Vec<u8>>;
    /// Target of the link `name` of a number.
    fn readlink(&self, _number: u64, _name: &str) -> Result<String> {
        Err(Errno::EINVAL)
    }
}

const ROOT: Ino = 1;
/// Inode numbers of numbered directories and their files have this bit. The
/// rest is the set (15 bits), the number (40 bits) and the file (8 bits).
const DYNAMIC: Ino = 1 << 63;
const NUMBER_LIMIT: u64 = 1 << 40;
/// Readdir cookies of numbers start here, those of fixed entries stay below.
const NUMBER_COOKIE: u64 = 1 << 62;

fn dynamic_ino(set: usize, number: u64, file: usize) -> Ino {
    DYNAMIC | (set as u64) << 48 | number << 8 | file as u64
}

#[derive(Default)]
struct Directory {
    names: BTreeMap<String, (Ino, u64)>,
    order: BTreeMap<u64, String>,
    last_seq: u64,
    numbered: Option<usize>,
}

enum Kind {
    Dir(Directory),
    /// Anything but a directory.
    Leaf(Entry),
}

struct Inode {
    kind: Kind,
    perm: Perm,
    atime: i64,
    mtime: i64,
    ctime: i64,
    removed: bool,
    holds: u64,
}

impl Inode {
    fn file_type(&self) -> FileType {
        match &self.kind {
            Kind::Dir(_) | Kind::Leaf(Entry::Dir) => FileType::Dir,
            Kind::Leaf(Entry::CharDevice(_)) => FileType::CharDev,
            Kind::Leaf(Entry::BlockDevice(_)) => FileType::BlockDev,
            Kind::Leaf(Entry::Symlink(_) | Entry::LinkWith(_)) => FileType::Symlink,
            Kind::Leaf(Entry::File(_)) => FileType::File,
        }
    }
}

struct Inner {
    inodes: BTreeMap<Ino, Inode>,
    last_ino: Ino,
    /// The directory of each numbered set and the set itself.
    sets: Vec<Option<(Ino, Arc<dyn Numbered>)>>,
}

impl Inner {
    fn get(&self, ino: Ino) -> Result<&Inode> {
        self.inodes.get(&ino).ok_or(Errno::ENOENT)
    }

    fn dir(&self, ino: Ino) -> Result<&Directory> {
        match &self.get(ino)?.kind {
            Kind::Dir(dir) => Ok(dir),
            Kind::Leaf(_) => Err(Errno::ENOTDIR),
        }
    }

    fn dir_mut(&mut self, ino: Ino) -> Result<&mut Directory> {
        match &mut self.inodes.get_mut(&ino).ok_or(Errno::ENOENT)?.kind {
            Kind::Dir(dir) => Ok(dir),
            Kind::Leaf(_) => Err(Errno::ENOTDIR),
        }
    }

    /// The inode at a path below the root, "" being the root.
    fn resolve(&self, path: &str) -> Result<Ino> {
        path.split('/')
            .filter(|p| !p.is_empty())
            .try_fold(ROOT, |dir, name| {
                Ok(self.dir(dir)?.names.get(name).ok_or(Errno::ENOENT)?.0)
            })
    }

    /// Takes an inode and everything below it out of the tree.
    fn discard(&mut self, ino: Ino) {
        let mut todo = vec![ino];
        while let Some(ino) = todo.pop() {
            let Some(inode) = self.inodes.get_mut(&ino) else {
                continue;
            };
            inode.removed = true;
            if let Kind::Dir(dir) = &mut inode.kind {
                todo.extend(dir.names.values().map(|&(child, _)| child));
                dir.names.clear();
                dir.order.clear();
                if let Some(set) = dir.numbered.take() {
                    self.sets[set] = None;
                }
            }
            if self.inodes.get(&ino).is_some_and(|i| i.holds == 0) {
                self.inodes.remove(&ino);
            }
        }
    }
}

/// A part of a numbered set that an inode number stands for.
struct Dynamic {
    set: Arc<dyn Numbered>,
    number: u64,
    /// None for the directory of the number.
    file: Option<NumberedFile>,
    owner: (u32, u32),
}

/// A file system for `/dev` and `/proc`.
///
/// The kernel adds and removes entries with [`NodeFs::add`] and
/// [`NodeFs::remove`]. Programs cannot create or remove anything. Mount it with
/// [`crate::Vfs::mount_special`], so that devices and generated files work.
pub struct NodeFs<L: RawMutex> {
    fs_type: &'static str,
    created: i64,
    inner: Mutex<L, Inner>,
}

impl<L: RawMutex> NodeFs<L> {
    /// An empty file system. `fs_type` is what `statfs` and the mount table
    /// show, `now` the time of the root directory and of numbered entries.
    pub fn new(fs_type: &'static str, now: i64) -> NodeFs<L> {
        let mut inodes = BTreeMap::new();
        inodes.insert(
            ROOT,
            Inode {
                kind: Kind::Dir(Directory::default()),
                perm: Perm::new(0o755),
                atime: now,
                mtime: now,
                ctime: now,
                removed: false,
                holds: 0,
            },
        );
        NodeFs {
            fs_type,
            created: now,
            inner: Mutex::new(Inner {
                inodes,
                last_ino: ROOT,
                sets: Vec::new(),
            }),
        }
    }

    /// Registers `entry` at `path`, relative to the root, such as "pts/0".
    ///
    /// The directories above must be there. EEXIST when the name is taken.
    pub fn add(&self, path: &str, perm: Perm, entry: Entry) -> Result<Ino> {
        let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
        check_name(name)?;
        let mut inner = self.inner.lock();
        let parent = inner.resolve(parent)?;
        if inner.dir(parent)?.names.contains_key(name) {
            return Err(Errno::EEXIST);
        }
        inner.last_ino += 1;
        let ino = inner.last_ino;
        let kind = match entry {
            Entry::Dir => Kind::Dir(Directory::default()),
            leaf => Kind::Leaf(leaf),
        };
        inner.inodes.insert(
            ino,
            Inode {
                kind,
                perm,
                atime: self.created,
                mtime: self.created,
                ctime: self.created,
                removed: false,
                holds: 0,
            },
        );
        let dir = inner.dir_mut(parent)?;
        dir.last_seq += 1;
        let seq = dir.last_seq;
        dir.names.insert(name.to_string(), (ino, seq));
        dir.order.insert(seq, name.to_string());
        Ok(ino)
    }

    /// Removes the entry at `path`, a directory with everything in it.
    /// Open handles stay usable.
    pub fn remove(&self, path: &str) -> Result<()> {
        let path = path.trim_matches('/');
        let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
        let mut inner = self.inner.lock();
        let parent = inner.resolve(parent)?;
        let dir = inner.dir_mut(parent)?;
        let (ino, seq) = dir.names.remove(name).ok_or(Errno::ENOENT)?;
        dir.order.remove(&seq);
        inner.discard(ino);
        Ok(())
    }

    /// Lets the directory at `path` ("" for the root) also list numbers.
    ///
    /// Fixed entries win over a number of the same name.
    pub fn set_numbered(&self, path: &str, set: Arc<dyn Numbered>) -> Result<()> {
        let mut inner = self.inner.lock();
        let ino = inner.resolve(path)?;
        if inner.dir(ino)?.numbered.is_some() {
            return Err(Errno::EEXIST);
        }
        let index = match inner.sets.iter().position(Option::is_none) {
            Some(free) => free,
            None if inner.sets.len() < 1 << 15 => {
                inner.sets.push(None);
                inner.sets.len() - 1
            }
            None => return Err(Errno::ENOSPC),
        };
        inner.sets[index] = Some((ino, set));
        inner.dir_mut(ino)?.numbered = Some(index);
        Ok(())
    }

    /// What a dynamic inode number stands for, if that still exists.
    fn dynamic(&self, ino: Ino) -> Result<Dynamic> {
        let index = ((ino & !DYNAMIC) >> 48) as usize;
        let number = (ino >> 8) % NUMBER_LIMIT;
        let file = (ino & 0xFF) as usize;
        let set = {
            let inner = self.inner.lock();
            inner
                .sets
                .get(index)
                .and_then(Option::as_ref)
                .ok_or(Errno::ENOENT)?
                .1
                .clone()
        };
        let owner = set.owner(number).ok_or(Errno::ENOENT)?;
        let file = match file.checked_sub(1) {
            Some(i) => Some(*set.files().get(i).ok_or(Errno::ENOENT)?),
            None => None,
        };
        Ok(Dynamic {
            set,
            number,
            file,
            owner,
        })
    }

    /// The registered entry behind a fixed inode number.
    fn leaf(&self, ino: Ino) -> Result<Entry> {
        match &self.inner.lock().get(ino)?.kind {
            Kind::Leaf(entry) => Ok(entry.clone()),
            Kind::Dir(_) => Ok(Entry::Dir),
        }
    }

    /// The content of a generated file, None for other objects.
    fn content(&self, ino: Ino) -> Result<Option<Result<Vec<u8>>>> {
        if ino & DYNAMIC != 0 {
            let found = self.dynamic(ino)?;
            return Ok(found
                .file
                .filter(|f| !f.link)
                .map(|f| found.set.read(found.number, f.name)));
        }
        Ok(match self.leaf(ino)? {
            Entry::File(make) => Some(make()),
            _ => None,
        })
    }

    fn list_fixed(
        &self,
        dir: Ino,
        cookie: u64,
        each: &mut dyn FnMut(DirEntry, u64) -> bool,
    ) -> Result<bool> {
        let mut after = cookie;
        while after < NUMBER_COOKIE {
            let (entry, seq) = {
                let inner = self.inner.lock();
                let entries = inner.dir(dir)?;
                let range = (Bound::Excluded(after), Bound::Unbounded);
                let Some((&seq, name)) = entries.order.range(range).next() else {
                    break;
                };
                let ino = entries.names.get(name).ok_or(Errno::EIO)?.0;
                let entry = DirEntry {
                    ino,
                    kind: inner.get(ino)?.file_type(),
                    name: name.clone(),
                };
                (entry, seq)
            };
            if !each(entry, seq) {
                return Ok(false);
            }
            after = seq;
        }
        Ok(true)
    }
}

impl<L: RawMutex + Send + Sync> FileSystem for NodeFs<L> {
    fn root(&self) -> Ino {
        ROOT
    }

    fn lookup(&self, dir: Ino, name: &str) -> Result<Ino> {
        if dir & DYNAMIC != 0 {
            let found = self.dynamic(dir)?;
            if found.file.is_some() {
                return Err(Errno::ENOTDIR);
            }
            let index = found
                .set
                .files()
                .iter()
                .take(255)
                .position(|f| f.name == name)
                .ok_or(Errno::ENOENT)?;
            return Ok(dir + index as u64 + 1);
        }
        let (index, set) = {
            let inner = self.inner.lock();
            let entries = inner.dir(dir)?;
            if let Some(&(ino, _)) = entries.names.get(name) {
                return Ok(ino);
            }
            let index = entries.numbered.ok_or(Errno::ENOENT)?;
            let set = inner
                .sets
                .get(index)
                .and_then(Option::as_ref)
                .ok_or(Errno::ENOENT)?;
            (index, set.1.clone())
        };
        // Only the usual spelling, so that one directory has one name.
        let number: u64 = name.parse().map_err(|_| Errno::ENOENT)?;
        if number >= NUMBER_LIMIT || number.to_string() != name || set.owner(number).is_none() {
            return Err(Errno::ENOENT);
        }
        Ok(dynamic_ino(index, number, 0))
    }

    fn stat(&self, ino: Ino) -> Result<Stat> {
        let mut stat = Stat {
            ino,
            atime: self.created,
            mtime: self.created,
            ctime: self.created,
            nlink: 1,
            ..Stat::default()
        };
        if ino & DYNAMIC != 0 {
            let found = self.dynamic(ino)?;
            (stat.uid, stat.gid) = found.owner;
            match found.file {
                None => {
                    stat.kind = FileType::Dir;
                    stat.mode = 0o555;
                    stat.nlink = 2;
                }
                Some(file) => {
                    stat.kind = if file.link {
                        FileType::Symlink
                    } else {
                        FileType::File
                    };
                    stat.mode = file.mode & 0o7777;
                }
            }
            return Ok(stat);
        }
        let inner = self.inner.lock();
        let inode = inner.get(ino)?;
        stat.kind = inode.file_type();
        stat.mode = inode.perm.mode & 0o7777;
        stat.uid = inode.perm.uid;
        stat.gid = inode.perm.gid;
        stat.atime = inode.atime;
        stat.mtime = inode.mtime;
        stat.ctime = inode.ctime;
        match &inode.kind {
            Kind::Dir(dir) => {
                let subdirs = dir
                    .names
                    .values()
                    .filter(|&&(child, _)| {
                        inner
                            .get(child)
                            .is_ok_and(|c| c.file_type() == FileType::Dir)
                    })
                    .count();
                stat.nlink = 2 + subdirs as u32;
            }
            Kind::Leaf(Entry::Symlink(target)) => stat.size = target.len() as u64,
            Kind::Leaf(_) => {}
        }
        if inode.removed {
            stat.nlink = 0;
        }
        Ok(stat)
    }

    /// Generates the content on every call. A [`crate::Node`] keeps the
    /// content of the moment it was opened.
    fn read(&self, ino: Ino, offset: u64, buf: &mut [u8]) -> Result<usize> {
        let Some(data) = self.content(ino)? else {
            return Err(match self.stat(ino)?.kind {
                FileType::Dir => Errno::EISDIR,
                FileType::Symlink => Errno::EINVAL,
                _ => Errno::ENXIO,
            });
        };
        let data = data?;
        let from = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(data.len());
        let count = buf.len().min(data.len() - from);
        buf[..count].copy_from_slice(&data[from..from + count]);
        Ok(count)
    }

    fn write(&self, _ino: Ino, _offset: u64, _buf: &[u8], _now: i64) -> Result<usize> {
        Err(Errno::EPERM)
    }

    fn truncate(&self, _ino: Ino, _size: u64, _now: i64) -> Result<()> {
        Err(Errno::EPERM)
    }

    fn create(&self, _dir: Ino, _name: &str, _node: NewNode) -> Result<Ino> {
        Err(Errno::EPERM)
    }

    fn mkdir(&self, _dir: Ino, _name: &str, _node: NewNode) -> Result<Ino> {
        Err(Errno::EPERM)
    }

    fn unlink(&self, _dir: Ino, _name: &str, _now: i64) -> Result<()> {
        Err(Errno::EPERM)
    }

    fn rmdir(&self, _dir: Ino, _name: &str, _now: i64) -> Result<()> {
        Err(Errno::EPERM)
    }

    fn rename(&self, _: Ino, _: &str, _: Ino, _: &str, _: i64) -> Result<()> {
        Err(Errno::EPERM)
    }

    fn symlink(&self, _: Ino, _: &str, _: &str, _: NewNode) -> Result<Ino> {
        Err(Errno::EPERM)
    }

    fn link(&self, _: Ino, _: Ino, _: &str, _: i64) -> Result<()> {
        Err(Errno::EPERM)
    }

    fn readlink(&self, ino: Ino) -> Result<String> {
        if ino & DYNAMIC != 0 {
            let found = self.dynamic(ino)?;
            return match found.file {
                Some(file) if file.link => found.set.readlink(found.number, file.name),
                _ => Err(Errno::EINVAL),
            };
        }
        match self.leaf(ino)? {
            Entry::Symlink(target) => Ok(target),
            Entry::LinkWith(target) => target(),
            _ => Err(Errno::EINVAL),
        }
    }

    fn readdir(
        &self,
        dir: Ino,
        cookie: u64,
        each: &mut dyn FnMut(DirEntry, u64) -> bool,
    ) -> Result<()> {
        if dir & DYNAMIC != 0 {
            let found = self.dynamic(dir)?;
            if found.file.is_some() {
                return Err(Errno::ENOTDIR);
            }
            let skip = usize::try_from(cookie).unwrap_or(usize::MAX);
            for (i, file) in found.set.files().iter().take(255).enumerate().skip(skip) {
                let entry = DirEntry {
                    ino: dir + i as u64 + 1,
                    kind: if file.link {
                        FileType::Symlink
                    } else {
                        FileType::File
                    },
                    name: file.name.to_string(),
                };
                if !each(entry, i as u64 + 1) {
                    break;
                }
            }
            return Ok(());
        }
        if !self.list_fixed(dir, cookie, each)? {
            return Ok(());
        }
        let (index, set) = {
            let inner = self.inner.lock();
            let Some(index) = inner.dir(dir)?.numbered else {
                return Ok(());
            };
            let Some((_, set)) = inner.sets.get(index).and_then(Option::as_ref) else {
                return Ok(());
            };
            (index, set.clone())
        };
        let mut numbers = set.numbers();
        numbers.sort_unstable();
        numbers.dedup();
        for number in numbers.into_iter().filter(|&n| n < NUMBER_LIMIT) {
            let after = NUMBER_COOKIE + number + 1;
            if after <= cookie {
                continue;
            }
            let entry = DirEntry {
                ino: dynamic_ino(index, number, 0),
                kind: FileType::Dir,
                name: number.to_string(),
            };
            // A fixed entry of the same name has been listed already.
            if self.inner.lock().dir(dir)?.names.contains_key(&entry.name) {
                continue;
            }
            if !each(entry, after) {
                break;
            }
        }
        Ok(())
    }

    fn set_attr(&self, ino: Ino, attr: SetAttr, now: i64) -> Result<()> {
        if ino & DYNAMIC != 0 {
            return Err(Errno::EPERM);
        }
        let mut inner = self.inner.lock();
        let inode = inner.inodes.get_mut(&ino).ok_or(Errno::ENOENT)?;
        if let Some(mode) = attr.mode {
            inode.perm.mode = mode & 0o7777;
        }
        inode.perm.uid = attr.uid.unwrap_or(inode.perm.uid);
        inode.perm.gid = attr.gid.unwrap_or(inode.perm.gid);
        inode.atime = attr.atime.unwrap_or(inode.atime);
        inode.mtime = attr.mtime.unwrap_or(inode.mtime);
        inode.ctime = now;
        Ok(())
    }

    fn statfs(&self) -> Result<StatFs> {
        let mut info = StatFs {
            total_inodes: self.inner.lock().inodes.len() as u64,
            block_size: PAGE_SIZE as u32,
            ..StatFs::default()
        };
        fe_abi::sys::set_text(&mut info.fs_type, self.fs_type);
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
            if inode.removed && inode.holds == 0 {
                inner.inodes.remove(&ino);
            }
        }
    }
}

impl<L: RawMutex + Send + Sync> SpecialFs for NodeFs<L> {
    fn open_data(&self, ino: Ino) -> Option<Result<Vec<u8>>> {
        match self.content(ino) {
            Ok(content) => content,
            Err(e) => Some(Err(e)),
        }
    }

    fn device(&self, ino: Ino) -> Option<u64> {
        match self.leaf(ino) {
            Ok(Entry::CharDevice(number) | Entry::BlockDevice(number)) => Some(number),
            _ => None,
        }
    }
}
