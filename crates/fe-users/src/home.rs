//! Creating and deleting home directories.
//!
//! Both happen with the rights of root on directories that a user controls
//! before or after, so neither follows symbolic links.

use alloc::string::String;
use alloc::vec::Vec;
use fe_ulib::abi::fs::open as oflags;
use fe_ulib::fs::{self, OpenOptions, Permissions};
use fe_ulib::io::{Read, Write};
use fe_ulib::prelude::*;
use fe_ulib::{Errno, path, process, rand};

#[cfg(target_os = "linux")]
use crate::host_fs;
use crate::{Database, Error, Result, User};

/// The folders every home directory starts with.
pub const STANDARD_FOLDERS: [&str; 7] = [
    ".config",
    "Desktop",
    "Documents",
    "Downloads",
    "Music",
    "Pictures",
    "Videos",
];

const SKELETON: &str = "/usr/share/defaults/home";
/// Deeper trees in the skeleton are a mistake, for example a link loop.
const MAX_DEPTH: usize = 16;
/// Maximum directory depth when deleting a user home tree with pinned fds.
#[cfg(target_os = "linux")]
const MAX_REMOVE_DEPTH: usize = 256;

/// What [`Database::add_user`] did about the home directory.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HomeStatus {
    /// It was made and filled.
    Created,
    /// A directory was already there and its ownership and `0700` mode were repaired without overwriting existing files.
    Existed,
}

/// The home directory, if it is a direct child of `/home`. Nothing else is ever
/// created or deleted.
fn location(database: &Database, user: &User) -> Result<(String, String)> {
    let name = user.home.strip_prefix("/home/");
    match name {
        Some(n) if !n.is_empty() && n != "." && n != ".." && !n.contains('/') => {
            Ok((database.path(&user.home), n.into()))
        }
        _ => Err(Error::InvalidField("home directory")),
    }
}

/// Hand a new file to its owner.
fn give(database: &Database, at: &str, user: &User) -> Result<()> {
    match fs::chown(at, Some(user.uid), Some(user.gid)) {
        // Building an image on another machine, without being root there.
        Err(Errno::EPERM) if !database.is_system() => Ok(()),
        other => Ok(other?),
    }
}

#[cfg(target_os = "linux")]
fn fchown_user(database: &Database, file: &fs::File, user: &User) -> Result<()> {
    match host_fs::fchown_fd(file, Some(user.uid), Some(user.gid)) {
        Err(Errno::EPERM) if !database.is_system() => Ok(()),
        other => Ok(other?),
    }
}

#[cfg(target_os = "linux")]
fn fchown_root(is_system: bool, file: &fs::File) -> Result<()> {
    match host_fs::fchown_fd(file, Some(0), Some(0)) {
        Err(Errno::EPERM) if !is_system => Ok(()),
        other => Ok(other?),
    }
}

#[cfg(target_os = "none")]
fn chown_root(is_system: bool, at: &str) -> Result<()> {
    match fs::chown(at, Some(0), Some(0)) {
        Err(Errno::EPERM) if !is_system => Ok(()),
        other => Ok(other?),
    }
}

/// Reject mount-point crossings on directories while permitting regular files
/// whose backing `st_dev` differs from the parent directory (as on overlayfs).
fn crosses_mount(is_dir: bool, child_dev: u32, root_dev: u32) -> bool {
    is_dir && child_dev != root_dev
}

fn sync_dir(dir: &str) {
    if let Ok(file) = open_dir_no_follow(dir) {
        let _ = file.sync_all();
    }
}

/// Copy one regular default file safely via a private temporary file, `sync_all`,
/// and atomic rename into place so a power cut cannot leave a partial file.
fn copy_file_atomic(source: &str, target: &str, mode: u32) -> Result<()> {
    let mut src = OpenOptions::new()
        .read(true)
        .custom_flags(oflags::NOFOLLOW)
        .open(source)?;
    let src_meta = src.metadata()?;
    if !src_meta.is_file() {
        return Err(Error::Insecure);
    }
    let directory = match path::parent(target) {
        Some("") | None => ".",
        Some(d) => d,
    };
    let (temporary, mut dst) = loop {
        let candidate = path::join(directory, &format!(".default-{:016x}.tmp", rand::u64()));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&candidate)
        {
            Ok(file) => break (candidate, file),
            Err(Errno::EEXIST) => {}
            Err(e) => return Err(e.into()),
        }
    };
    let written = (|| -> Result<()> {
        let mut buf = [0u8; 8192];
        loop {
            let n = src.read(&mut buf)?;
            if n == 0 {
                break;
            }
            dst.write_all(&buf[..n])?;
        }
        fs::set_permissions(&temporary, Permissions::from_mode(mode))?;
        dst.sync_all()?;
        drop(dst);
        fs::rename(&temporary, target)?;
        Ok(())
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
        return written;
    }
    sync_dir(directory);
    Ok(())
}

/// Copy the tree below `from` into `to` and note what was made.
fn copy_tree(from: &str, to: &str, depth: usize, made: &mut Vec<String>) -> Result<()> {
    if depth >= MAX_DEPTH {
        return Err(Errno::ELOOP.into());
    }
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let source = entry.path();
        let target = path::join(to, &entry.file_name());
        let meta = fs::symlink_metadata(&source)?;
        if meta.is_dir() {
            fs::create_dir(&target)?;
            fs::set_permissions(&target, Permissions::from_mode(0o700))?;
            copy_tree(&source, &target, depth + 1, made)?;
            made.push(target);
        } else if meta.is_file() {
            // The owner keeps reading and writing, nobody else gets anything.
            let mode = 0o600 | (meta.mode() & 0o100);
            copy_file_atomic(&source, &target, mode)?;
            made.push(target);
        } else if meta.is_symlink() {
            // The owner of a link does not matter, and changing it could change
            // what the link points to.
            fs::symlink(&fs::read_link(&source)?, &target)?;
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn repair_owned_children_fd(
    database: &Database,
    home_fd: &fs::File,
    root_dev: u32,
    expected_owner: u32,
    user: &User,
    apply_chown: bool,
) -> Result<()> {
    let mut stack: Vec<(fs::File, usize)> = Vec::new();
    stack.push((home_fd.try_clone()?, 0));
    while let Some((dir_fd, depth)) = stack.pop() {
        if depth >= MAX_DEPTH {
            continue;
        }
        let dir_meta = dir_fd.metadata()?;
        if !dir_meta.is_dir() || dir_meta.dev() != root_dev {
            return Err(Error::Insecure);
        }
        let names = host_fs::read_dir_names(&dir_fd)?;
        for name in names {
            if name.is_empty() || name == b"." || name == b".." || name.contains(&b'/') {
                continue;
            }
            let child_fd = match host_fs::openat_entry(&dir_fd, &name) {
                Ok(fd) => fd,
                Err(Errno::ENOENT | Errno::ELOOP | Errno::ENXIO) => continue,
                Err(e) => return Err(e.into()),
            };
            let cmeta = child_fd.metadata()?;
            if cmeta.is_symlink() || crosses_mount(cmeta.is_dir(), cmeta.dev(), root_dev) {
                continue;
            }
            if cmeta.is_dir() {
                if apply_chown && cmeta.uid() == expected_owner {
                    fchown_user(database, &child_fd, user)?;
                }
                stack.push((child_fd, depth + 1));
            } else if cmeta.is_file() && cmeta.uid() == expected_owner {
                // Refuse hardlinks cleanly so repairing an existing home can
                // never hand an outside inode to the new user.
                if cmeta.nlink() != 1 {
                    return Err(Error::Insecure);
                }
                if apply_chown {
                    fchown_user(database, &child_fd, user)?;
                }
            }
        }
    }
    Ok(())
}

#[cfg(target_os = "none")]
fn repair_owned_children_path(
    database: &Database,
    home: &str,
    root_dev: u32,
    expected_owner: u32,
    user: &User,
    apply_chown: bool,
) -> Result<()> {
    let mut stack: Vec<(String, usize)> = Vec::new();
    stack.push((home.into(), 0));
    while let Some((dir, depth)) = stack.pop() {
        if depth >= MAX_DEPTH {
            continue;
        }
        let dir_fd = open_dir_no_follow(&dir)?;
        let dir_meta = dir_fd.metadata()?;
        if !dir_meta.is_dir() || dir_meta.dev() != root_dev {
            return Err(Error::Insecure);
        }
        let entries: Vec<fs::DirEntry> = fs::read_dir(&dir)?.collect::<fe_ulib::Result<_>>()?;
        for entry in entries {
            let name = entry.file_name();
            if name.is_empty() || name == "." || name == ".." || name.contains('/') {
                continue;
            }
            let child = path::join(&dir, &name);
            let child_fd = match OpenOptions::new()
                .read(true)
                .custom_flags(oflags::NOFOLLOW | oflags::NONBLOCK)
                .open(&child)
            {
                Ok(fd) => fd,
                Err(Errno::ENOENT | Errno::ELOOP | Errno::ENXIO) => continue,
                Err(e) => return Err(e.into()),
            };
            let cmeta = child_fd.metadata()?;
            if cmeta.is_symlink() || crosses_mount(cmeta.is_dir(), cmeta.dev(), root_dev) {
                continue;
            }
            if cmeta.is_dir() {
                if apply_chown && cmeta.uid() == expected_owner {
                    let cur = fs::symlink_metadata(&child)?;
                    if cur.is_symlink() || cur.dev() != cmeta.dev() || cur.ino() != cmeta.ino() {
                        return Err(Error::Insecure);
                    }
                    give(database, &child, user)?;
                }
                stack.push((child, depth + 1));
            } else if cmeta.is_file() && cmeta.uid() == expected_owner {
                if cmeta.nlink() != 1 {
                    return Err(Error::Insecure);
                }
                if apply_chown {
                    let cur = fs::symlink_metadata(&child)?;
                    if cur.is_symlink()
                        || !cur.is_file()
                        || cur.nlink() != 1
                        || cur.dev() != cmeta.dev()
                        || cur.ino() != cmeta.ino()
                    {
                        return Err(Error::Insecure);
                    }
                    give(database, &child, user)?;
                }
            }
        }
        drop(dir_fd);
    }
    Ok(())
}

/// Verify an already-present home directory is a real directory (never a
/// symlink) and repair its `uid:gid` ownership and `0700` permissions using
/// descriptor-pinned operations so no symlink swap can redirect the repair.
fn repair_existing(
    database: &Database,
    home_parent: &str,
    home_name: &str,
    home: &str,
    parent_dev: u32,
    user: &User,
) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        let parent_fd = open_dir_no_follow(home_parent)?;
        let parent_meta = parent_fd.metadata()?;
        if !parent_meta.is_dir() || parent_meta.dev() != parent_dev {
            return Err(Error::Insecure);
        }
        let home_fd = match host_fs::openat_dir(&parent_fd, home_name) {
            Ok(fd) => fd,
            Err(Errno::ELOOP | Errno::ENOTDIR) => return Err(Error::Insecure),
            Err(e) => return Err(e.into()),
        };
        let fd_meta = home_fd.metadata()?;
        if !fd_meta.is_dir() || fd_meta.dev() != parent_dev {
            return Err(Error::Insecure);
        }
        let repairable = fd_meta.uid() == 0
            || fd_meta.uid() == user.uid
            || (!database.is_system() && fd_meta.uid() == process::getuid());
        if !repairable {
            return Err(Error::Insecure);
        }
        let repair_owner = if fd_meta.uid() == 0 {
            Some(0)
        } else if !database.is_system()
            && fd_meta.uid() == process::getuid()
            && fd_meta.uid() != user.uid
        {
            Some(fd_meta.uid())
        } else {
            None
        };
        if let Some(owner) = repair_owner {
            // Reject any hardlinked file before modifying ownership anywhere.
            repair_owned_children_fd(database, &home_fd, fd_meta.dev(), owner, user, false)?;
            repair_owned_children_fd(database, &home_fd, fd_meta.dev(), owner, user, true)?;
        }
        host_fs::fchmod_fd(&home_fd, 0o700)?;
        fchown_user(database, &home_fd, user)?;
        let _ = home_fd.sync_all();
        let _ = home;
        Ok(())
    }
    #[cfg(target_os = "none")]
    {
        let _ = (home_parent, home_name);
        let home_fd = open_dir_no_follow(home)?;
        let fd_meta = home_fd.metadata()?;
        if !fd_meta.is_dir() || fd_meta.dev() != parent_dev {
            return Err(Error::Insecure);
        }
        let repairable = fd_meta.uid() == 0
            || fd_meta.uid() == user.uid
            || (!database.is_system() && fd_meta.uid() == process::getuid());
        if !repairable {
            return Err(Error::Insecure);
        }
        let repair_owner = if fd_meta.uid() == 0 {
            Some(0)
        } else if !database.is_system()
            && fd_meta.uid() == process::getuid()
            && fd_meta.uid() != user.uid
        {
            Some(fd_meta.uid())
        } else {
            None
        };
        if let Some(owner) = repair_owner {
            repair_owned_children_path(database, home, fd_meta.dev(), owner, user, false)?;
            repair_owned_children_path(database, home, fd_meta.dev(), owner, user, true)?;
        }
        let cur = fs::symlink_metadata(home)?;
        if cur.is_symlink()
            || !cur.is_dir()
            || cur.dev() != fd_meta.dev()
            || cur.ino() != fd_meta.ino()
        {
            return Err(Error::Insecure);
        }
        fs::set_permissions(home, Permissions::from_mode(0o700))?;
        give(database, home, user)?;
        let _ = home_fd.sync_all();
        Ok(())
    }
}

fn fill(database: &Database, home: &str, user: &User) -> Result<()> {
    // The mode given to mkdir passes through a mask on some systems.
    fs::set_permissions(home, Permissions::from_mode(0o700))?;
    let mut made = Vec::new();
    let skeleton = database.path(SKELETON);
    if fs::metadata(&skeleton).is_ok_and(|m| m.is_dir()) {
        copy_tree(&skeleton, home, 0, &mut made)?;
    }
    for folder in STANDARD_FOLDERS {
        let folder = path::join(home, folder);
        match fs::create_dir(&folder) {
            Ok(()) => {
                fs::set_permissions(&folder, Permissions::from_mode(0o700))?;
                made.push(folder);
            }
            Err(Errno::EEXIST) => {}
            Err(e) => return Err(e.into()),
        }
    }
    for at in &made {
        give(database, at, user)?;
    }
    // Last, so that the user cannot get in while the tree is being made.
    give(database, home, user)?;
    sync_dir(home);
    Ok(())
}

pub(crate) fn create(database: &Database, user: &User) -> Result<HomeStatus> {
    let (home, home_name) = location(database, user)?;
    let home_parent = database.path("/home");
    crate::state::ensure_dir_all(&home_parent, 0o755)?;
    let parent_meta = fs::symlink_metadata(&home_parent)?;
    if parent_meta.is_symlink() || !parent_meta.is_dir() {
        return Err(Error::Insecure);
    }
    match fs::create_dir(&home) {
        Ok(()) => {}
        Err(Errno::EEXIST) => {
            repair_existing(
                database,
                &home_parent,
                &home_name,
                &home,
                parent_meta.dev(),
                user,
            )?;
            return Ok(HomeStatus::Existed);
        }
        Err(e) => return Err(e.into()),
    }
    if let Err(e) = fill(database, &home, user) {
        discard(database, user);
        return Err(e);
    }
    sync_dir(&home_parent);
    Ok(HomeStatus::Created)
}

/// Open `dir` strictly as a real directory without following a symlink,
/// returning `Error::Insecure` if the path was swapped for a link or non-dir.
fn open_dir_no_follow(dir: &str) -> Result<fs::File> {
    match OpenOptions::new()
        .read(true)
        .custom_flags(oflags::NOFOLLOW | oflags::DIRECTORY)
        .open(dir)
    {
        Ok(file) => Ok(file),
        Err(Errno::ELOOP | Errno::ENOTDIR) => Err(Error::Insecure),
        Err(e) => Err(e.into()),
    }
}

/// Remove every entry inside `root_fd` using descriptor-pinned `openat` and
/// `unlinkat` calls so a racing symlink swap can never escape the tree.
#[cfg(target_os = "linux")]
fn remove_tree_fd(root_fd: fs::File, root_dev: u32, is_system: bool) -> Result<()> {
    struct Frame {
        dir: fs::File,
        names: Vec<Vec<u8>>,
        idx: usize,
        depth: usize,
    }

    let root_meta = root_fd.metadata()?;
    if !root_meta.is_dir() || root_meta.dev() != root_dev {
        return Err(Error::Insecure);
    }
    let root_names = host_fs::read_dir_names(&root_fd)?;
    let mut stack = Vec::new();
    stack.push(Frame {
        dir: root_fd,
        names: root_names,
        idx: 0,
        depth: 0,
    });

    while let Some(frame) = stack.last_mut() {
        if frame.idx >= frame.names.len() {
            stack.pop();
            if let Some(parent) = stack.last() {
                let finished_name = &parent.names[parent.idx - 1];
                match host_fs::unlinkat_child(&parent.dir, finished_name, true) {
                    Ok(()) | Err(Errno::ENOENT) => {}
                    Err(e) => return Err(e.into()),
                }
            }
            continue;
        }

        let name = frame.names[frame.idx].clone();
        frame.idx += 1;
        if name.is_empty() || name == b"." || name == b".." || name.contains(&b'/') {
            return Err(Error::Insecure);
        }

        match host_fs::openat_dir(&frame.dir, &name) {
            Ok(child_fd) => {
                if frame.depth + 1 >= MAX_REMOVE_DEPTH {
                    return Err(Errno::ELOOP.into());
                }
                let cmeta = child_fd.metadata()?;
                if !cmeta.is_dir() || cmeta.dev() != root_dev {
                    return Err(Error::Insecure);
                }
                // Lock down each subdirectory before descending so another UID
                // cannot race entries and read-only user subdirs can be emptied.
                fchown_root(is_system, &child_fd)?;
                host_fs::fchmod_fd(&child_fd, 0o700)?;
                let child_names = host_fs::read_dir_names(&child_fd)?;
                let next_depth = frame.depth + 1;
                stack.push(Frame {
                    dir: child_fd,
                    names: child_names,
                    idx: 0,
                    depth: next_depth,
                });
            }
            Err(Errno::ENOTDIR | Errno::ELOOP) => {
                match host_fs::unlinkat_child(&frame.dir, &name, false) {
                    Ok(()) | Err(Errno::ENOENT) => {}
                    Err(e) => return Err(e.into()),
                }
            }
            Err(Errno::ENOENT) => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

/// Remove a directory tree iteratively on the Ferrite target without following
/// symbolic links or crossing a filesystem boundary.
#[cfg(target_os = "none")]
fn remove_tree_no_follow(root: &str, root_dev: u32, is_system: bool) -> Result<()> {
    let root_fd = open_dir_no_follow(root)?;
    let root_meta = root_fd.metadata()?;
    if !root_meta.is_dir() || root_meta.dev() != root_dev {
        return Err(Error::Insecure);
    }
    let mut work: Vec<(String, u64, bool)> = Vec::new();
    work.push((root.into(), root_meta.ino(), false));
    drop(root_fd);

    while let Some((dir, expected_ino, emptied)) = work.pop() {
        if emptied {
            let meta = match fs::symlink_metadata(&dir) {
                Ok(m) => m,
                Err(Errno::ENOENT) => continue,
                Err(e) => return Err(e.into()),
            };
            if meta.is_symlink()
                || !meta.is_dir()
                || meta.dev() != root_dev
                || meta.ino() != expected_ino
            {
                return Err(Error::Insecure);
            }
            match fs::remove_dir(&dir) {
                Ok(()) | Err(Errno::ENOENT) => continue,
                Err(e) => return Err(e.into()),
            }
        }

        let dir_fd = match open_dir_no_follow(&dir) {
            Ok(fd) => fd,
            Err(Error::Io(Errno::ENOENT)) => continue,
            Err(e) => return Err(e),
        };
        let fd_meta = dir_fd.metadata()?;
        if !fd_meta.is_dir() || fd_meta.dev() != root_dev || fd_meta.ino() != expected_ino {
            return Err(Error::Insecure);
        }
        chown_root(is_system, &dir)?;
        fs::set_permissions(&dir, Permissions::from_mode(0o700))?;

        let entries: Vec<fs::DirEntry> = match fs::read_dir(&dir) {
            Ok(iter) => iter.collect::<fe_ulib::Result<_>>()?,
            Err(Errno::ENOENT) => continue,
            Err(e) => return Err(e.into()),
        };
        let after_meta = fs::symlink_metadata(&dir)?;
        if after_meta.is_symlink()
            || !after_meta.is_dir()
            || after_meta.dev() != root_dev
            || after_meta.ino() != expected_ino
        {
            return Err(Error::Insecure);
        }

        work.push((dir.clone(), expected_ino, true));
        for entry in entries {
            let name = entry.file_name();
            if name.is_empty() || name == "." || name == ".." || name.contains('/') {
                return Err(Error::Insecure);
            }
            let child = path::join(&dir, &name);
            let cmeta = match fs::symlink_metadata(&child) {
                Ok(m) => m,
                Err(Errno::ENOENT) => continue,
                Err(e) => return Err(e.into()),
            };
            if cmeta.is_symlink() || !cmeta.is_dir() {
                match fs::remove_file(&child) {
                    Ok(()) | Err(Errno::ENOENT) => {}
                    Err(e) => return Err(e.into()),
                }
            } else {
                if cmeta.dev() != root_dev {
                    return Err(Error::Insecure);
                }
                let child_fd = open_dir_no_follow(&child)?;
                let child_fd_meta = child_fd.metadata()?;
                if !child_fd_meta.is_dir()
                    || child_fd_meta.dev() != root_dev
                    || child_fd_meta.ino() != cmeta.ino()
                {
                    return Err(Error::Insecure);
                }
                drop(child_fd);
                work.push((child, cmeta.ino(), false));
            }
        }
        drop(dir_fd);
    }
    Ok(())
}

/// Take back a directory that [`create`] has just made.
pub(crate) fn discard(database: &Database, user: &User) {
    let Ok((home, home_name)) = location(database, user) else {
        return;
    };
    #[cfg(target_os = "linux")]
    {
        let home_parent = database.path("/home");
        let Ok(parent_fd) = open_dir_no_follow(&home_parent) else {
            return;
        };
        let Ok(home_fd) = host_fs::openat_dir(&parent_fd, &home_name) else {
            return;
        };
        let Ok(meta) = home_fd.metadata() else {
            return;
        };
        if !meta.is_dir() {
            return;
        }
        let _ = fchown_root(database.is_system(), &home_fd);
        let _ = host_fs::fchmod_fd(&home_fd, 0o700);
        if remove_tree_fd(home_fd, meta.dev(), database.is_system()).is_ok() {
            let _ = host_fs::unlinkat_child(&parent_fd, &home_name, true);
        }
        let _ = home;
    }
    #[cfg(target_os = "none")]
    {
        let _ = home_name;
        if let Ok(meta) = fs::symlink_metadata(&home)
            && !meta.is_symlink()
            && meta.is_dir()
        {
            let _ = remove_tree_no_follow(&home, meta.dev(), database.is_system());
        }
    }
}

/// A user home directory moved into a private root-only staging directory,
/// ready either to be restored on abort (`InUse`) or destroyed after database
/// commit.
pub(crate) struct StagedHome {
    #[cfg(target_os = "linux")]
    parent_fd: fs::File,
    #[cfg(target_os = "linux")]
    aside_fd: fs::File,
    #[cfg(target_os = "linux")]
    home_fd: fs::File,
    #[cfg(target_os = "linux")]
    aside_name: String,
    #[cfg(target_os = "linux")]
    home_name: String,
    #[cfg(target_os = "none")]
    aside_path: String,
    #[cfg(target_os = "none")]
    staged_path: String,
    #[cfg(target_os = "none")]
    home_path: String,
    root_dev: u32,
    orig_uid: u32,
    orig_gid: u32,
    orig_mode: u32,
    is_system: bool,
}

impl StagedHome {
    /// Put the staged home directory back in place with its original ownership
    /// and permissions if removal is aborted before committing database files.
    pub(crate) fn restore(self) {
        #[cfg(target_os = "linux")]
        {
            // Restore ownership before mode bits while still inside the root-only
            // staging directory so `fchown` cannot clear special mode bits.
            let _ = host_fs::fchown_fd(&self.home_fd, Some(self.orig_uid), Some(self.orig_gid));
            let _ = host_fs::fchmod_fd(&self.home_fd, self.orig_mode);
            let _ =
                host_fs::renameat_child(&self.aside_fd, "home", &self.parent_fd, &self.home_name);
            drop(self.home_fd);
            drop(self.aside_fd);
            let _ = host_fs::unlinkat_child(&self.parent_fd, &self.aside_name, true);
        }
        #[cfg(target_os = "none")]
        {
            let _ = fs::chown(&self.staged_path, Some(self.orig_uid), Some(self.orig_gid));
            let _ = fs::set_permissions(&self.staged_path, Permissions::from_mode(self.orig_mode));
            let _ = fs::rename(&self.staged_path, &self.home_path);
            let _ = fs::remove_dir(&self.aside_path);
        }
    }

    /// Permanently delete the staged home directory tree without following any
    /// symbolic link or crossing mount points.
    pub(crate) fn destroy(self) -> Result<()> {
        #[cfg(target_os = "linux")]
        {
            remove_tree_fd(self.home_fd, self.root_dev, self.is_system)?;
            host_fs::unlinkat_child(&self.aside_fd, "home", true)?;
            drop(self.aside_fd);
            host_fs::unlinkat_child(&self.parent_fd, &self.aside_name, true)?;
            Ok(())
        }
        #[cfg(target_os = "none")]
        {
            remove_tree_no_follow(&self.staged_path, self.root_dev, self.is_system)?;
            Ok(fs::remove_dir(&self.aside_path)?)
        }
    }
}

/// Return true if `/home` is safe to operate on during home removal.
///
/// On a live system (`is_system`), `/home` must be a real directory owned by
/// root and writable only by root (`mode & 0o022 == 0`).
fn trusted_home_parent(is_system: bool, is_dir: bool, uid: u32, mode: u32) -> bool {
    is_dir && (!is_system || (uid == 0 && mode & 0o022 == 0))
}

#[cfg(target_os = "linux")]
fn verify_staged_home_identity(
    aside_fd: &fs::File,
    expected_dev: u32,
    expected_ino: u64,
) -> Result<()> {
    let staged_fd = match host_fs::openat_dir(aside_fd, "home") {
        Ok(fd) => fd,
        Err(Errno::ELOOP | Errno::ENOTDIR) => return Err(Error::Insecure),
        Err(e) => return Err(e.into()),
    };
    let staged_meta = staged_fd.metadata()?;
    if !staged_meta.is_dir()
        || staged_meta.dev() != expected_dev
        || staged_meta.ino() != expected_ino
    {
        return Err(Error::Insecure);
    }
    Ok(())
}

/// Validate and stage a user's home directory into a private `0700` root-only
/// directory, locking down its ownership and mode via descriptor-pinned calls
/// before any tree traversal or database deletion happens.
pub(crate) fn stage_for_removal(database: &Database, user: &User) -> Result<Option<StagedHome>> {
    if user.uid == 0 {
        return Err(Error::Protected);
    }
    let (home, home_name) = location(database, user)?;
    let home_parent = database.path("/home");

    #[cfg(target_os = "linux")]
    {
        let parent_fd = match open_dir_no_follow(&home_parent) {
            Ok(fd) => fd,
            Err(Error::Io(Errno::ENOENT)) => return Ok(None),
            Err(e) => return Err(e),
        };
        let parent_meta = parent_fd.metadata()?;
        if !trusted_home_parent(
            database.is_system(),
            parent_meta.is_dir(),
            parent_meta.uid(),
            parent_meta.mode(),
        ) {
            return Err(Error::Insecure);
        }
        let home_fd = match host_fs::openat_dir(&parent_fd, &home_name) {
            Ok(fd) => fd,
            Err(Errno::ENOENT) => return Ok(None),
            Err(Errno::ELOOP | Errno::ENOTDIR) => return Err(Error::Insecure),
            Err(e) => return Err(e.into()),
        };
        let meta = home_fd.metadata()?;
        let owned =
            meta.uid() == user.uid || (!database.is_system() && meta.uid() == process::getuid());
        if !meta.is_dir() || !owned || meta.dev() != parent_meta.dev() {
            return Err(Error::Insecure);
        }
        let aside_name = loop {
            let candidate = format!(".removed-{:016x}", rand::u64());
            match host_fs::mkdirat_child(&parent_fd, &candidate, 0o700) {
                Ok(()) => break candidate,
                Err(Errno::EEXIST) => {}
                Err(e) => return Err(e.into()),
            }
        };
        let aside_fd = match host_fs::openat_dir(&parent_fd, &aside_name) {
            Ok(fd) => fd,
            Err(e) => {
                let _ = host_fs::unlinkat_child(&parent_fd, &aside_name, true);
                return Err(e.into());
            }
        };
        if let Err(e) = fchown_root(database.is_system(), &aside_fd)
            .and_then(|()| host_fs::fchmod_fd(&aside_fd, 0o700).map_err(Error::from))
        {
            drop(aside_fd);
            let _ = host_fs::unlinkat_child(&parent_fd, &aside_name, true);
            return Err(e);
        }
        if let Err(e) = host_fs::renameat_child(&parent_fd, &home_name, &aside_fd, "home") {
            drop(aside_fd);
            let _ = host_fs::unlinkat_child(&parent_fd, &aside_name, true);
            return Err(e.into());
        }
        if let Err(e) = verify_staged_home_identity(&aside_fd, meta.dev(), meta.ino()) {
            drop(home_fd);
            drop(aside_fd);
            return Err(e);
        }
        let staged = StagedHome {
            parent_fd,
            aside_fd,
            home_fd,
            aside_name,
            home_name,
            root_dev: meta.dev(),
            orig_uid: meta.uid(),
            orig_gid: meta.gid(),
            orig_mode: meta.mode(),
            is_system: database.is_system(),
        };
        // Immediately restrict the staged directory to root-owned `0700` on
        // the open descriptor before any further work.
        if let Err(e) = fchown_root(staged.is_system, &staged.home_fd)
            .and_then(|()| host_fs::fchmod_fd(&staged.home_fd, 0o700).map_err(Error::from))
        {
            staged.restore();
            return Err(e);
        }
        let _ = home;
        Ok(Some(staged))
    }

    #[cfg(target_os = "none")]
    {
        let _ = home_name;
        let parent_meta = match fs::symlink_metadata(&home_parent) {
            Ok(meta) => meta,
            Err(Errno::ENOENT) => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        if parent_meta.is_symlink()
            || !trusted_home_parent(
                database.is_system(),
                parent_meta.is_dir(),
                parent_meta.uid(),
                parent_meta.mode(),
            )
        {
            return Err(Error::Insecure);
        }
        let meta = match fs::symlink_metadata(&home) {
            Ok(meta) => meta,
            Err(Errno::ENOENT) => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let owned =
            meta.uid() == user.uid || (!database.is_system() && meta.uid() == process::getuid());
        if meta.is_symlink() || !meta.is_dir() || !owned || meta.dev() != parent_meta.dev() {
            return Err(Error::Insecure);
        }
        let home_fd = open_dir_no_follow(&home)?;
        let fd_meta = home_fd.metadata()?;
        if !fd_meta.is_dir() || fd_meta.dev() != meta.dev() || fd_meta.ino() != meta.ino() {
            return Err(Error::Insecure);
        }
        let aside_path = loop {
            let candidate = database.path(&format!("/home/.removed-{:016x}", rand::u64()));
            match fs::create_dir(&candidate) {
                Ok(()) => break candidate,
                Err(Errno::EEXIST) => {}
                Err(e) => return Err(e.into()),
            }
        };
        if let Err(e) = fs::set_permissions(&aside_path, Permissions::from_mode(0o700))
            .map_err(Error::from)
            .and_then(|()| chown_root(database.is_system(), &aside_path))
        {
            let _ = fs::remove_dir(&aside_path);
            return Err(e);
        }
        let staged_path = path::join(&aside_path, "home");
        if let Err(e) = fs::rename(&home, &staged_path) {
            let _ = fs::remove_dir(&aside_path);
            return Err(e.into());
        }
        let cur = fs::symlink_metadata(&staged_path)?;
        if cur.is_symlink()
            || !cur.is_dir()
            || cur.dev() != fd_meta.dev()
            || cur.ino() != fd_meta.ino()
        {
            drop(home_fd);
            return Err(Error::Insecure);
        }
        let staged = StagedHome {
            aside_path,
            staged_path,
            home_path: home,
            root_dev: fd_meta.dev(),
            orig_uid: fd_meta.uid(),
            orig_gid: fd_meta.gid(),
            orig_mode: fd_meta.mode(),
            is_system: database.is_system(),
        };
        if let Err(e) = chown_root(staged.is_system, &staged.staged_path).and_then(|()| {
            fs::set_permissions(&staged.staged_path, Permissions::from_mode(0o700))
                .map_err(Error::from)
        }) {
            drop(home_fd);
            staged.restore();
            return Err(e);
        }
        drop(home_fd);
        Ok(Some(staged))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crosses_mount_rejects_directories_only() {
        // On overlayfs, regular files can report a lower-layer st_dev while
        // directories report the overlay st_dev. Only directories must be
        // rejected for mount-point crossings.
        assert!(crosses_mount(true, 9, 16));
        assert!(!crosses_mount(true, 16, 16));
        assert!(!crosses_mount(false, 9, 16));
        assert!(!crosses_mount(false, 16, 16));
    }

    #[test]
    fn trusted_home_parent_checks_root_ownership_and_no_group_or_other_write() {
        assert!(trusted_home_parent(true, true, 0, 0o755));
        assert!(trusted_home_parent(true, true, 0, 0o700));
        assert!(!trusted_home_parent(true, true, 0, 0o775));
        assert!(!trusted_home_parent(true, true, 0, 0o757));
        assert!(!trusted_home_parent(true, true, 0, 0o1777));
        assert!(!trusted_home_parent(true, true, 1000, 0o755));
        assert!(!trusted_home_parent(true, false, 0, 0o755));
        // Non-system test roots under `/tmp` remain allowed as long as they are directories.
        assert!(trusted_home_parent(false, true, 1000, 0o777));
        assert!(!trusted_home_parent(false, false, 1000, 0o755));
    }

    #[test]
    fn verify_staged_home_identity_rejects_mismatched_inode_and_restore_preserves_mode() {
        let dir = crate::testdir::TestDir::new("home-stage-verify");
        let aside = dir.path("aside");
        let moved = path::join(&aside, "home");
        fs::create_dir_all(&moved).unwrap();
        let aside_fd = open_dir_no_follow(&aside).unwrap();
        let moved_meta = fs::symlink_metadata(&moved).unwrap();

        assert!(verify_staged_home_identity(&aside_fd, moved_meta.dev(), moved_meta.ino()).is_ok());
        assert_eq!(
            verify_staged_home_identity(
                &aside_fd,
                moved_meta.dev(),
                moved_meta.ino().wrapping_add(1)
            ),
            Err(Error::Insecure)
        );

        // Verify StagedHome::restore preserves special mode bits (e.g. setgid 02700)
        // by applying fchown before fchmod.
        let root_path = dir.path("root");
        let db = Database::at(&root_path);
        db.init().unwrap();
        let ada = db.add_user(&crate::NewUser::new("ada")).unwrap().user;
        let ada_home = db.path("/home/ada");
        fs::set_permissions(&ada_home, Permissions::from_mode(0o2700)).unwrap();
        let before_meta = fs::symlink_metadata(&ada_home).unwrap();
        assert_eq!(before_meta.mode() & 0o7777, 0o2700);

        let staged = stage_for_removal(&db, &ada).unwrap().unwrap();
        staged.restore();

        let after_meta = fs::symlink_metadata(&ada_home).unwrap();
        assert_eq!(after_meta.mode() & 0o7777, 0o2700);
        assert_eq!(after_meta.uid(), before_meta.uid());
        assert_eq!(after_meta.gid(), before_meta.gid());
    }
}
