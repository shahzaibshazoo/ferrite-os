//! The calls the kernel builds its system calls on.

use crate::cred::{Access, Cred, permission};
use crate::dirs::{Dir, DirCache};
use crate::mount::{Mount, MountInfo, MountOptions, MountRef, Point, SpecialFs, Table};
use crate::node::{Content, Node};
use crate::path::check_path;
use crate::walk::{Final, Last, Loc, OPTIMISTIC_TRIES, Shared, Walked};
use alloc::boxed::Box;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt::Write as _;
use core::sync::atomic::{AtomicUsize, Ordering};
use fe_abi::fs::{FileType, STAT_NOFOLLOW, Stat, StatFs, open};
use fe_abi::{Errno, Result};
use fe_hal::fs::{FileSystem, NewNode, SetAttr};
use fe_hal::{Mutex, RawMutex};

/// Passed to [`Vfs::chown`] for an id that stays as it is.
pub const KEEP_ID: u32 = fe_abi::process::KEEP_ID;

const S_ISUID: u32 = 0o4000;
const S_ISGID: u32 = 0o2000;
const S_ISVTX: u32 = 0o1000;
const S_IXGRP: u32 = 0o010;

const OPEN_FLAGS: u32 = open::READ
    | open::WRITE
    | open::APPEND
    | open::CREATE
    | open::EXCL
    | open::TRUNC
    | open::DIRECTORY
    | open::NONBLOCK
    | open::CLOEXEC
    | open::NOFOLLOW;

/// The tree of mounted file systems.
///
/// Every call that takes a path also takes the identity of the caller and a
/// directory handle that relative paths start from. Errors are the ones the
/// same call has on Unix.
pub struct Vfs<L: RawMutex> {
    shared: Arc<Shared<L>>,
}

impl<L: RawMutex> Clone for Vfs<L> {
    fn clone(&self) -> Self {
        Vfs {
            shared: self.shared.clone(),
        }
    }
}

/// What a new mount shows.
struct Source<L: RawMutex> {
    fs: Arc<dyn FileSystem>,
    special: Option<Arc<dyn SpecialFs>>,
    dev: Option<u32>,
    root: Option<Arc<Dir<L>>>,
}

impl<L: RawMutex> Vfs<L> {
    /// Starts the tree with `root` mounted at "/".
    ///
    /// `clock` returns the wall clock in nanoseconds since 1970 and is used
    /// for the times of everything that changes.
    pub fn new(
        root: Arc<dyn FileSystem>,
        options: MountOptions,
        clock: impl Fn() -> i64 + Send + Sync + 'static,
    ) -> Result<Vfs<L>> {
        if root.stat(root.root())?.kind != FileType::Dir {
            return Err(Errno::ENOTDIR);
        }
        let cache = DirCache::new();
        let dir = cache.root(&root, 1)?;
        let mount = Arc::new(Mount {
            id: 1,
            dev: 1,
            fs: root,
            special: None,
            read_only: options.read_only,
            nosuid: options.nosuid,
            source: options.source.to_string(),
            root: dir,
            point: None,
            users: AtomicUsize::new(0),
            append: Arc::new(Mutex::new(())),
        });
        Ok(Vfs {
            shared: Arc::new(Shared {
                cache,
                table: Mutex::new(Table {
                    mounts: vec![mount],
                    next_id: 2,
                    next_dev: 2,
                }),
                namespace: Mutex::new(()),
                clock: Box::new(clock),
            }),
        })
    }

    fn now(&self) -> i64 {
        (self.shared.clock)()
    }

    /// A handle to "/", the first working directory. Like every handle of a
    /// working directory it has no read flag, so it cannot be listed.
    pub fn root_dir(&self) -> Result<Node<L>> {
        let loc = self.shared.root_loc()?;
        Ok(Node::new(&self.shared, loc, 0))
    }

    fn walk(&self, cred: &Cred, cwd: &Node<L>, path: &str, last: Final) -> Result<Walked<L>> {
        self.shared.walk(cred, &cwd.loc, path, last)
    }

    /// The object a path names, held so that it cannot be replaced meanwhile.
    fn resolve(&self, cred: &Cred, cwd: &Node<L>, path: &str, last: Final) -> Result<Node<L>> {
        let mut tries = 0;
        loop {
            // Only reached by callers that do not hold the lock already: for
            // those nothing changes and the first try succeeds.
            let _kept_out = (tries >= OPTIMISTIC_TRIES).then(|| self.shared.namespace.lock());
            tries += 1;
            let walked = self.walk(cred, cwd, path, last)?;
            let loc = walked.found.ok_or(Errno::ENOENT)?;
            let node = Node::new(&self.shared, loc, 0);
            if self.shared.cache.seq() == walked.seq {
                return Ok(node);
            }
        }
    }

    /// Checks that a new name can be made and gives the directory and name.
    fn place_for_new(cred: &Cred, walked: &Walked<L>) -> Result<String> {
        let (None, Last::Name(name)) = (&walked.found, &walked.last) else {
            return Err(Errno::EEXIST);
        };
        if walked.parent.dir.as_ref().is_some_and(|d| d.is_removed()) {
            return Err(Errno::ENOENT);
        }
        Self::may_change(cred, &walked.parent)?;
        Ok(name.clone())
    }

    /// Entries can be added to or taken from this directory.
    fn may_change(cred: &Cred, dir: &Loc<L>) -> Result<()> {
        if dir.mount.read_only {
            return Err(Errno::EROFS);
        }
        permission(&dir.stat, cred, Access::WRITE | Access::EXEC)
    }

    /// `victim` can be removed from `dir` or replaced there.
    fn may_remove(cred: &Cred, dir: &Loc<L>, victim: &Loc<L>) -> Result<()> {
        Self::may_change(cred, dir)?;
        let sticky = dir.stat.mode & S_ISVTX != 0;
        if sticky && !cred.is_root() && cred.uid != dir.stat.uid && cred.uid != victim.stat.uid {
            return Err(Errno::EPERM);
        }
        Ok(())
    }

    /// Owner, group and mode of something new inside `parent`.
    fn new_node(&self, cred: &Cred, parent: &Stat, mode: u32, is_dir: bool) -> NewNode {
        let mut mode = mode;
        let mut gid = cred.gid;
        // A set-group-id directory passes its group on.
        if parent.mode & S_ISGID != 0 {
            gid = parent.gid;
            if is_dir {
                mode |= S_ISGID;
            }
        }
        if !is_dir && !cred.is_root() && !cred.in_group(gid) {
            mode &= !S_ISGID;
        }
        NewNode {
            mode,
            uid: cred.uid,
            gid,
            now: self.now(),
        }
    }

    /// Opens a file, directory or device, see [`fe_abi::fs::open`] for the flags.
    ///
    /// `mode` is used when CREATE makes a new file. EINVAL for unknown flags,
    /// for TRUNC without WRITE and for CREATE with DIRECTORY. CREATE with
    /// EXCL never follows a link in the last place. A new file can be opened
    /// for writing even when its mode forbids it.
    pub fn open(
        &self,
        cred: &Cred,
        cwd: &Node<L>,
        path: &str,
        flags: u32,
        mode: u32,
    ) -> Result<Node<L>> {
        let has = |flag: u32| flags & flag != 0;
        if flags & !OPEN_FLAGS != 0
            || (has(open::TRUNC) && !has(open::WRITE))
            || (has(open::CREATE) && has(open::DIRECTORY))
        {
            return Err(Errno::EINVAL);
        }
        let (mut node, created) = self.open_name(cred, cwd, path, flags, mode)?;

        if let Some(special) = node.loc.mount.special.clone() {
            match node.kind() {
                FileType::CharDev | FileType::BlockDev => {
                    if let Some(number) = special.device(node.ino()) {
                        node.content = Content::Device(number);
                    }
                }
                FileType::File => {
                    if let Some(data) = special.open_data(node.ino()) {
                        if has(open::WRITE) {
                            return Err(Errno::EACCES);
                        }
                        node.content = Content::Generated(data?.into());
                    }
                }
                _ => {}
            }
        }
        if has(open::TRUNC) && !created && node.kind() == FileType::File {
            node.resize(0)?;
        }
        Ok(node)
    }

    /// The part of `open` that finds or makes the name. The flag in the result
    /// says whether the file is new.
    fn open_name(
        &self,
        cred: &Cred,
        cwd: &Node<L>,
        path: &str,
        flags: u32,
        mode: u32,
    ) -> Result<(Node<L>, bool)> {
        let has = |flag: u32| flags & flag != 0;
        let create = has(open::CREATE);
        let policy = if create && has(open::EXCL) {
            Final::Entry
        } else if has(open::NOFOLLOW) {
            Final::NoFollow
        } else {
            Final::Follow
        };
        let _names = create.then(|| self.shared.namespace.lock());
        let mut tries = 0;
        loop {
            let _kept_out =
                (!create && tries >= OPTIMISTIC_TRIES).then(|| self.shared.namespace.lock());
            tries += 1;
            let walked = self.walk(cred, cwd, path, policy)?;
            if create && walked.must_dir {
                return Err(Errno::EISDIR);
            }
            let Some(loc) = &walked.found else {
                if !create {
                    return Err(Errno::ENOENT);
                }
                let name = Self::place_for_new(cred, &walked)?;
                let parent = walked.parent;
                let new = self.new_node(cred, &parent.stat, mode & 0o7777, false);
                let ino = parent.mount.fs.create(parent.ino, &name, new)?;
                let mut stat = parent.mount.fs.stat(ino)?;
                stat.dev = parent.mount.dev;
                let loc = Loc {
                    mount: parent.mount.clone(),
                    ino,
                    stat,
                    dir: None,
                };
                return Ok((Node::new(&self.shared, loc, flags), true));
            };

            if create && has(open::EXCL) {
                return Err(Errno::EEXIST);
            }
            match loc.stat.kind {
                // Only reachable with NOFOLLOW.
                FileType::Symlink if has(open::DIRECTORY) => return Err(Errno::ENOTDIR),
                FileType::Symlink => return Err(Errno::ELOOP),
                FileType::Dir if has(open::WRITE) || create => return Err(Errno::EISDIR),
                FileType::Dir => {}
                _ if has(open::DIRECTORY) => return Err(Errno::ENOTDIR),
                FileType::File if has(open::WRITE) && loc.mount.read_only => {
                    return Err(Errno::EROFS);
                }
                _ => {}
            }
            let mut want = Access::NONE;
            if has(open::READ) {
                want = want | Access::READ;
            }
            if has(open::WRITE) {
                want = want | Access::WRITE;
            }
            permission(&loc.stat, cred, want)?;
            let node = Node::new(&self.shared, loc.clone(), flags);
            if self.shared.cache.seq() == walked.seq {
                return Ok((node, false));
            }
        }
    }

    /// Opens a program for loading. It needs to be a regular file with execute
    /// permission, read permission is not required.
    ///
    /// Look at [`Node::nosuid`] before honouring a set-user-id bit.
    pub fn open_exec(&self, cred: &Cred, cwd: &Node<L>, path: &str) -> Result<Node<L>> {
        let mut node = self.resolve(cred, cwd, path, Final::Follow)?;
        let stat = node.stat()?;
        if stat.kind != FileType::File {
            return Err(Errno::EACCES);
        }
        permission(&stat, cred, Access::EXEC)?;
        node.flags = open::READ;
        Ok(node)
    }

    /// A handle for a new working directory, for `chdir`.
    pub fn chdir(&self, cred: &Cred, cwd: &Node<L>, path: &str) -> Result<Node<L>> {
        let mut node = self.resolve(cred, cwd, path, Final::Follow)?;
        if node.kind() != FileType::Dir {
            return Err(Errno::ENOTDIR);
        }
        permission(&node.stat()?, cred, Access::EXEC)?;
        node.flags = 0;
        Ok(node)
    }

    /// Checks that the object exists and that `cred` has all of `want`.
    pub fn access(&self, cred: &Cred, cwd: &Node<L>, path: &str, want: Access) -> Result<()> {
        let node = self.resolve(cred, cwd, path, Final::Follow)?;
        let device = matches!(node.kind(), FileType::CharDev | FileType::BlockDev);
        if want.contains(Access::WRITE) && node.read_only() && !device {
            return Err(Errno::EROFS);
        }
        permission(&node.stat()?, cred, want)
    }

    /// Attributes of an object. With `STAT_NOFOLLOW` a symbolic link describes itself.
    pub fn stat(&self, cred: &Cred, cwd: &Node<L>, path: &str, flags: u32) -> Result<Stat> {
        if flags & !STAT_NOFOLLOW != 0 {
            return Err(Errno::EINVAL);
        }
        let last = if flags & STAT_NOFOLLOW != 0 {
            Final::NoFollow
        } else {
            Final::Follow
        };
        let walked = self.walk(cred, cwd, path, last)?;
        Ok(walked.found.ok_or(Errno::ENOENT)?.stat)
    }

    /// The absolute path of an object with every link, "." and ".." resolved.
    pub fn realpath(&self, cred: &Cred, cwd: &Node<L>, path: &str) -> Result<String> {
        let walked = self.walk(cred, cwd, path, Final::Follow)?;
        let found = walked.found.ok_or(Errno::ENOENT)?;
        if let Some(dir) = &found.dir {
            return self.shared.path_of(found.mount.mount(), dir);
        }
        let (Some(dir), Last::Name(name)) = (&walked.parent.dir, &walked.last) else {
            return Err(Errno::ENOENT);
        };
        let mut full = self.shared.path_of(walked.parent.mount.mount(), dir)?;
        if full != "/" {
            full.push('/');
        }
        full.push_str(name);
        Ok(full)
    }

    /// Makes a directory. Only the permission and sticky bits of `mode` count.
    pub fn mkdir(&self, cred: &Cred, cwd: &Node<L>, path: &str, mode: u32) -> Result<()> {
        let _names = self.shared.namespace.lock();
        let walked = self.walk(cred, cwd, path, Final::Entry)?;
        let name = Self::place_for_new(cred, &walked)?;
        let parent = walked.parent;
        let new = self.new_node(cred, &parent.stat, mode & 0o1777, true);
        parent.mount.fs.mkdir(parent.ino, &name, new)?;
        Ok(())
    }

    /// Makes `path` a symbolic link to `target`. The target need not exist.
    pub fn symlink(&self, cred: &Cred, cwd: &Node<L>, target: &str, path: &str) -> Result<()> {
        check_path(target)?;
        let _names = self.shared.namespace.lock();
        let walked = self.walk(cred, cwd, path, Final::Entry)?;
        if walked.found.is_none() && walked.must_dir {
            return Err(Errno::ENOENT);
        }
        let name = Self::place_for_new(cred, &walked)?;
        let parent = walked.parent;
        let new = self.new_node(cred, &parent.stat, 0o777, false);
        parent.mount.fs.symlink(parent.ino, &name, target, new)?;
        Ok(())
    }

    /// The target of a symbolic link. EINVAL for anything else.
    pub fn readlink(&self, cred: &Cred, cwd: &Node<L>, path: &str) -> Result<String> {
        let node = self.resolve(cred, cwd, path, Final::NoFollow)?;
        if node.kind() != FileType::Symlink {
            return Err(Errno::EINVAL);
        }
        node.fs().readlink(node.ino())
    }

    /// Gives the file at `old` the second name `new`. A link at `old` is not
    /// followed. EPERM for directories, EXDEV across mounts.
    pub fn link(&self, cred: &Cred, cwd: &Node<L>, old: &str, new: &str) -> Result<()> {
        let _names = self.shared.namespace.lock();
        let source = self
            .walk(cred, cwd, old, Final::NoFollow)?
            .found
            .ok_or(Errno::ENOENT)?;
        let walked = self.walk(cred, cwd, new, Final::Entry)?;
        if walked.found.is_some() {
            return Err(Errno::EEXIST);
        }
        if walked.must_dir {
            return Err(Errno::ENOENT);
        }
        if walked.parent.mount.id != source.mount.id {
            return Err(Errno::EXDEV);
        }
        let name = Self::place_for_new(cred, &walked)?;
        if source.stat.kind == FileType::Dir {
            return Err(Errno::EPERM);
        }
        let parent = walked.parent;
        parent
            .mount
            .fs
            .link(source.ino, parent.ino, &name, self.now())
    }

    /// Removes a name that is not a directory.
    pub fn unlink(&self, cred: &Cred, cwd: &Node<L>, path: &str) -> Result<()> {
        let _names = self.shared.namespace.lock();
        let walked = self.walk(cred, cwd, path, Final::Entry)?;
        let Last::Name(name) = &walked.last else {
            return Err(Errno::EISDIR);
        };
        let victim = walked.found.as_ref().ok_or(Errno::ENOENT)?;
        let parent = &walked.parent;
        Self::may_remove(cred, parent, victim)?;
        if victim.stat.kind == FileType::Dir {
            return Err(Errno::EISDIR);
        }
        if walked.must_dir {
            return Err(Errno::ENOTDIR);
        }
        self.shared
            .cache
            .change(|| parent.mount.fs.unlink(parent.ino, name, self.now()))
    }

    /// Removes an empty directory. EBUSY for a mount point.
    pub fn rmdir(&self, cred: &Cred, cwd: &Node<L>, path: &str) -> Result<()> {
        let _names = self.shared.namespace.lock();
        let walked = self.walk(cred, cwd, path, Final::Entry)?;
        let name = match &walked.last {
            Last::Name(name) => name,
            Last::Dot => return Err(Errno::EINVAL),
            Last::DotDot => return Err(Errno::ENOTEMPTY),
            Last::Root => return Err(Errno::EBUSY),
        };
        let victim = walked.found.as_ref().ok_or(Errno::ENOENT)?;
        let parent = &walked.parent;
        Self::may_remove(cred, parent, victim)?;
        if victim.stat.kind != FileType::Dir {
            return Err(Errno::ENOTDIR);
        }
        let dev = parent.mount.dev;
        if self.shared.table.lock().is_mount_point(dev, victim.ino) {
            return Err(Errno::EBUSY);
        }
        self.shared.cache.change(|| {
            parent.mount.fs.rmdir(parent.ino, name, self.now())?;
            self.shared.cache.removed(dev, victim.ino);
            Ok(())
        })
    }

    /// Moves `old` to `new`, replacing what is there when that is allowed.
    ///
    /// EXDEV across mounts, EINVAL for a directory moved into itself, EBUSY
    /// for mount points and for paths that end in "." or "..".
    pub fn rename(&self, cred: &Cred, cwd: &Node<L>, old: &str, new: &str) -> Result<()> {
        // Holding this across both walks and the move means that the chain of
        // parents checked below cannot change under our feet.
        let _names = self.shared.namespace.lock();
        let from = self.walk(cred, cwd, old, Final::Entry)?;
        let to = self.walk(cred, cwd, new, Final::Entry)?;
        if from.parent.mount.id != to.parent.mount.id {
            return Err(Errno::EXDEV);
        }
        let (Last::Name(old_name), Last::Name(new_name)) = (&from.last, &to.last) else {
            return Err(Errno::EBUSY);
        };
        let source = from.found.as_ref().ok_or(Errno::ENOENT)?;
        let target = to.found.as_ref();
        let (Some(old_dir), Some(new_dir)) = (&from.parent.dir, &to.parent.dir) else {
            return Err(Errno::ENOTDIR);
        };
        if from.parent.mount.read_only {
            return Err(Errno::EROFS);
        }
        let moves_dir = source.stat.kind == FileType::Dir;
        if !moves_dir && (from.must_dir || to.must_dir) {
            return Err(Errno::ENOTDIR);
        }
        if new_dir.is_removed() {
            return Err(Errno::ENOENT);
        }
        // Two names of one file: nothing to do.
        if target.is_some_and(|t| t.ino == source.ino) {
            return Ok(());
        }
        if moves_dir && Dir::contains(source.ino, new_dir) {
            return Err(Errno::EINVAL);
        }
        // Replacing a parent of the source would need it to be empty.
        if target.is_some_and(|t| t.dir.is_some() && Dir::contains(t.ino, old_dir)) {
            return Err(Errno::ENOTEMPTY);
        }
        Self::may_remove(cred, &from.parent, source)?;
        match target {
            Some(t) => {
                Self::may_remove(cred, &to.parent, t)?;
                if moves_dir && t.stat.kind != FileType::Dir {
                    return Err(Errno::ENOTDIR);
                }
                if !moves_dir && t.stat.kind == FileType::Dir {
                    return Err(Errno::EISDIR);
                }
            }
            None => Self::may_change(cred, &to.parent)?,
        }
        // Its ".." changes, which counts as writing to it.
        if moves_dir && old_dir.ino != new_dir.ino {
            permission(&source.stat, cred, Access::WRITE)?;
        }
        let dev = from.parent.mount.dev;
        {
            let table = self.shared.table.lock();
            if table.is_mount_point(dev, source.ino)
                || target.is_some_and(|t| table.is_mount_point(dev, t.ino))
            {
                return Err(Errno::EBUSY);
            }
        }
        let renamed_name = if moves_dir {
            Some(crate::dirs::try_string(new_name)?)
        } else {
            None
        };
        self.shared.cache.change(|| {
            from.parent.mount.fs.rename(
                from.parent.ino,
                old_name,
                to.parent.ino,
                new_name,
                self.now(),
            )?;
            if let Some(t) = target.filter(|t| t.dir.is_some()) {
                self.shared.cache.removed(dev, t.ino);
            }
            if let Some(renamed_name) = renamed_name {
                self.shared.cache.renamed(source.ino, new_dir, renamed_name);
            }
            Ok(())
        })
    }

    /// The object for a call that changes attributes, with the mount writable.
    fn resolve_writable(&self, cred: &Cred, cwd: &Node<L>, path: &str) -> Result<(Node<L>, Stat)> {
        let node = self.resolve(cred, cwd, path, Final::Follow)?;
        if node.read_only() {
            return Err(Errno::EROFS);
        }
        let stat = node.stat()?;
        Ok((node, stat))
    }

    /// Sets the permission bits. Only the owner and root may do that.
    pub fn chmod(&self, cred: &Cred, cwd: &Node<L>, path: &str, mode: u32) -> Result<()> {
        // The owner must not change between the check and the write.
        let _attributes = self.shared.namespace.lock();
        let (node, stat) = self.resolve_writable(cred, cwd, path)?;
        if !cred.is_root() && cred.uid != stat.uid {
            return Err(Errno::EPERM);
        }
        let mut mode = mode & 0o7777;
        if !cred.is_root() && !cred.in_group(stat.gid) {
            mode &= !S_ISGID;
        }
        let attr = SetAttr {
            mode: Some(mode),
            ..SetAttr::default()
        };
        node.fs().set_attr(node.ino(), attr, self.now())
    }

    /// Changes owner and group, [`KEEP_ID`] keeps one of them.
    ///
    /// Only root can change the owner. An owner can give a file to a group he
    /// belongs to. Set-user-id and set-group-id bits of files are removed.
    pub fn chown(&self, cred: &Cred, cwd: &Node<L>, path: &str, uid: u32, gid: u32) -> Result<()> {
        let _attributes = self.shared.namespace.lock();
        let (node, stat) = self.resolve_writable(cred, cwd, path)?;
        let uid = (uid != KEEP_ID).then_some(uid);
        let gid = (gid != KEEP_ID).then_some(gid);
        if uid.is_none() && gid.is_none() {
            return Ok(());
        }
        if !cred.is_root()
            && (cred.uid != stat.uid
                || uid.is_some_and(|u| u != stat.uid)
                || gid.is_some_and(|g| g != stat.gid && !cred.in_group(g)))
        {
            return Err(Errno::EPERM);
        }
        let mut mode = stat.mode;
        if stat.kind != FileType::Dir {
            mode &= !S_ISUID;
            if mode & S_IXGRP != 0 {
                mode &= !S_ISGID;
            }
        }
        let attr = SetAttr {
            uid,
            gid,
            mode: (mode != stat.mode).then_some(mode),
            ..SetAttr::default()
        };
        node.fs().set_attr(node.ino(), attr, self.now())
    }

    /// Sets access and modification time in nanoseconds since 1970, None
    /// leaves one as it is. Only the owner and root may do that.
    pub fn utimens(
        &self,
        cred: &Cred,
        cwd: &Node<L>,
        path: &str,
        atime: Option<i64>,
        mtime: Option<i64>,
    ) -> Result<()> {
        let _attributes = self.shared.namespace.lock();
        let (node, stat) = self.resolve_writable(cred, cwd, path)?;
        if !cred.is_root() && cred.uid != stat.uid {
            return Err(Errno::EPERM);
        }
        let attr = SetAttr {
            atime,
            mtime,
            ..SetAttr::default()
        };
        node.fs().set_attr(node.ino(), attr, self.now())
    }

    /// Sets the size of a file by name.
    pub fn truncate(&self, cred: &Cred, cwd: &Node<L>, path: &str, size: u64) -> Result<()> {
        let node = self.resolve(cred, cwd, path, Final::Follow)?;
        match node.kind() {
            FileType::File => {}
            FileType::Dir => return Err(Errno::EISDIR),
            _ => return Err(Errno::EINVAL),
        }
        if node.read_only() {
            return Err(Errno::EROFS);
        }
        permission(&node.stat()?, cred, Access::WRITE)?;
        node.resize(size)
    }

    /// Space and type of the file system that holds `path`.
    pub fn statfs(&self, cred: &Cred, cwd: &Node<L>, path: &str) -> Result<StatFs> {
        let node = self.resolve(cred, cwd, path, Final::Follow)?;
        let mut info = node.fs().statfs()?;
        if node.read_only() {
            info.flags |= 1;
        }
        Ok(info)
    }

    /// Mounts `fs` on the directory `target`. Root only.
    pub fn mount(
        &self,
        cred: &Cred,
        cwd: &Node<L>,
        target: &str,
        fs: Arc<dyn FileSystem>,
        options: MountOptions,
    ) -> Result<()> {
        let source = Source {
            fs,
            special: None,
            dev: None,
            root: None,
        };
        self.attach(cred, cwd, target, source, options)
    }

    /// Like [`Vfs::mount`] for a file system with device nodes or generated files.
    pub fn mount_special<S: SpecialFs + 'static>(
        &self,
        cred: &Cred,
        cwd: &Node<L>,
        target: &str,
        fs: Arc<S>,
        options: MountOptions,
    ) -> Result<()> {
        let source = Source {
            fs: fs.clone(),
            special: Some(fs),
            dev: None,
            root: None,
        };
        self.attach(cred, cwd, target, source, options)
    }

    /// Shows the directory `source` a second time at `target`. Root only.
    ///
    /// File systems mounted below `source` are not repeated. The new mount is
    /// read-only or nosuid when either the options or the source say so.
    pub fn bind(
        &self,
        cred: &Cred,
        cwd: &Node<L>,
        source: &str,
        target: &str,
        options: MountOptions,
    ) -> Result<()> {
        if !cred.is_root() {
            return Err(Errno::EPERM);
        }
        let from = self.resolve(cred, cwd, source, Final::Follow)?;
        let Some(dir) = from.loc.dir.clone() else {
            return Err(Errno::ENOTDIR);
        };
        let path = from.path()?;
        let mount = &from.loc.mount;
        let options = MountOptions {
            source: if options.source.is_empty() {
                &path
            } else {
                options.source
            },
            read_only: options.read_only || mount.read_only,
            nosuid: options.nosuid || mount.nosuid,
        };
        let source = Source {
            fs: mount.fs.clone(),
            special: mount.special.clone(),
            dev: Some(mount.dev),
            root: Some(dir),
        };
        self.attach(cred, cwd, target, source, options)
    }

    fn attach(
        &self,
        cred: &Cred,
        cwd: &Node<L>,
        target: &str,
        source: Source<L>,
        options: MountOptions,
    ) -> Result<()> {
        if !cred.is_root() {
            return Err(Errno::EPERM);
        }
        if source.root.is_none() && source.fs.stat(source.fs.root())?.kind != FileType::Dir {
            return Err(Errno::ENOTDIR);
        }
        let _names = self.shared.namespace.lock();
        let at = self
            .walk(cred, cwd, target, Final::Follow)?
            .found
            .ok_or(Errno::ENOENT)?;
        let Some(dir) = at.dir.clone() else {
            return Err(Errno::ENOTDIR);
        };
        // Covering "/" would hide the whole tree from every walk.
        if at.mount.point.is_none() && at.ino == at.mount.root.ino {
            return Err(Errno::EBUSY);
        }
        if dir.is_removed() {
            return Err(Errno::ENOENT);
        }

        // The same file system keeps its number and append lock.
        let same = self
            .shared
            .table
            .lock()
            .mounts
            .iter()
            .find(|m| core::ptr::addr_eq(Arc::as_ptr(&m.fs), Arc::as_ptr(&source.fs)))
            .map(|m| (m.dev, m.append.clone()));
        let (dev, append) = match same {
            Some((dev, append)) => (Some(dev), append),
            None => (source.dev, Arc::new(Mutex::new(()))),
        };
        let dev = dev.unwrap_or_else(|| {
            let mut table = self.shared.table.lock();
            table.next_dev += 1;
            table.next_dev - 1
        });
        let root = match source.root {
            Some(root) => root,
            None => self.shared.cache.root(&source.fs, dev)?,
        };
        let point = Point {
            mount: at.mount.mount().clone(),
            dir,
        };
        let mut table = self.shared.table.lock();
        let id = table.next_id;
        table.next_id += 1;
        table.mounts.push(Arc::new(Mount {
            id,
            dev,
            fs: source.fs,
            special: source.special,
            read_only: options.read_only,
            nosuid: options.nosuid,
            source: options.source.to_string(),
            root,
            point: Some(point),
            users: AtomicUsize::new(0),
            append,
        }));
        Ok(())
    }

    /// Removes the newest mount at `target` after writing it back. Root only.
    ///
    /// EBUSY while there are open handles, working directories or other mounts
    /// inside, EINVAL when `target` is not a mount point. When writing back
    /// fails the mount is removed all the same and the error is returned, so
    /// that a pulled USB stick can still be unmounted.
    pub fn umount(&self, cred: &Cred, cwd: &Node<L>, target: &str) -> Result<()> {
        if !cred.is_root() {
            return Err(Errno::EPERM);
        }
        let mount: MountRef<L> = {
            let found = self
                .walk(cred, cwd, target, Final::Follow)?
                .found
                .ok_or(Errno::ENOENT)?;
            if found.dir.is_none() || found.ino != found.mount.root.ino {
                return Err(Errno::EINVAL);
            }
            found.mount.clone()
        };
        if mount.point.is_none() {
            return Err(Errno::EBUSY);
        }
        let first = mount.fs.sync();
        let _names = self.shared.namespace.lock();
        let removed = {
            let mut table = self.shared.table.lock();
            let index = table
                .mounts
                .iter()
                .position(|m| m.id == mount.id)
                .ok_or(Errno::EINVAL)?;
            let covered = table
                .mounts
                .iter()
                .any(|m| m.point.as_ref().is_some_and(|p| p.mount.id == mount.id));
            // The one reference left is ours.
            if covered || mount.users.load(Ordering::SeqCst) != 1 {
                return Err(Errno::EBUSY);
            }
            table.mounts.remove(index)
        };
        // Dropped outside the table lock: the last references call the file system.
        let fs = mount.fs.clone();
        drop(removed);
        drop(mount);
        // Something may have been written and closed since the first sync, and
        // letting go of a removed directory frees it.
        let second = fs.sync();
        first.and(second)
    }

    fn all_mounts(&self) -> Vec<Arc<Mount<L>>> {
        self.shared.table.lock().mounts.clone()
    }

    /// Writes every mounted file system back. All are tried, the first error
    /// is returned.
    pub fn sync(&self) -> Result<()> {
        let mut done = Vec::new();
        let mut result = Ok(());
        for mount in self.all_mounts() {
            if !done.contains(&mount.dev) {
                done.push(mount.dev);
                result = result.and(mount.fs.sync());
            }
        }
        result
    }

    /// The mount table in the order of mounting.
    pub fn mounts(&self) -> Vec<MountInfo> {
        self.all_mounts()
            .iter()
            .map(|mount| {
                let fs_type = mount.fs.statfs().map_or_else(
                    |_| String::from("unknown"),
                    |s| String::from(fe_abi::sys::text(&s.fs_type)),
                );
                let target = match &mount.point {
                    None => Ok(String::from("/")),
                    Some(p) => self.shared.path_of(&p.mount, &p.dir),
                };
                MountInfo {
                    source: if mount.source.is_empty() {
                        fs_type.clone()
                    } else {
                        mount.source.clone()
                    },
                    target: target.unwrap_or_else(|_| String::from("?")),
                    fs_type,
                    read_only: mount.read_only,
                    nosuid: mount.nosuid,
                    dev: mount.dev,
                }
            })
            .collect()
    }

    /// The mount table as the text of `/proc/mounts`: source, target, type and
    /// options on each line. Spaces and line breaks in names are written as
    /// octal escapes such as `\040`.
    pub fn proc_mounts(&self) -> String {
        fn escape(out: &mut String, field: &str) {
            for c in field.chars() {
                if matches!(c, ' ' | '\t' | '\n' | '\\') {
                    // Writing to a String cannot fail.
                    let _ = write!(out, "\\{:03o}", c as u32);
                } else {
                    out.push(c);
                }
            }
        }
        let mut out = String::new();
        for m in self.mounts() {
            escape(&mut out, &m.source);
            out.push(' ');
            escape(&mut out, &m.target);
            out.push(' ');
            escape(&mut out, &m.fs_type);
            out.push_str(if m.read_only { " ro" } else { " rw" });
            if m.nosuid {
                out.push_str(",nosuid");
            }
            out.push_str(" 0 0\n");
        }
        out
    }
}
