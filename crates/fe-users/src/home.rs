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

/// What [`Database::add_user`] did about the home directory.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HomeStatus {
    /// It was made and filled.
    Created,
    /// A directory was already there; its ownership and `0700` mode were repaired without overwriting existing files.
    Existed,
}

/// The home directory, if it is a direct child of `/home`. Nothing else is ever
/// created or deleted.
fn location(database: &Database, user: &User) -> Result<String> {
    let name = user.home.strip_prefix("/home/");
    match name {
        Some(n) if !n.is_empty() && n != "." && n != ".." && !n.contains('/') => {
            Ok(database.path(&user.home))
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

/// Repair ownership on any root-owned non-symlink files and subdirectories left
/// behind inside an interrupted first-boot home directory.
fn repair_root_owned_children(
    database: &Database,
    home: &str,
    root_dev: u32,
    user: &User,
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
        drop(dir_fd);
        for entry in entries {
            let name = entry.file_name();
            if name.is_empty() || name == "." || name == ".." || name.contains('/') {
                continue;
            }
            let child = path::join(&dir, &name);
            let cmeta = match fs::symlink_metadata(&child) {
                Ok(m) => m,
                Err(Errno::ENOENT) => continue,
                Err(e) => return Err(e.into()),
            };
            if cmeta.is_symlink() || cmeta.dev() != root_dev {
                continue;
            }
            if cmeta.is_dir() {
                stack.push((child.clone(), depth + 1));
            }
            if cmeta.uid() == 0 {
                give(database, &child, user)?;
            }
        }
    }
    Ok(())
}

/// Verify an already-present home directory is a real directory (never a
/// symlink) and repair its `uid:gid` ownership and `0700` permissions.
fn repair_existing(database: &Database, home: &str, parent_dev: u32, user: &User) -> Result<()> {
    let meta = fs::symlink_metadata(home)?;
    if meta.is_symlink() || !meta.is_dir() || meta.dev() != parent_dev {
        return Err(Error::Insecure);
    }
    let home_fd = open_dir_no_follow(home)?;
    let fd_meta = home_fd.metadata()?;
    if !fd_meta.is_dir() || fd_meta.dev() != meta.dev() || fd_meta.ino() != meta.ino() {
        return Err(Error::Insecure);
    }
    drop(home_fd);

    let repairable = meta.uid() == 0
        || meta.uid() == user.uid
        || (!database.is_system() && meta.uid() == process::getuid());
    if !repairable {
        return Err(Error::Insecure);
    }
    if meta.uid() == 0 {
        repair_root_owned_children(database, home, meta.dev(), user)?;
    }
    fs::set_permissions(home, Permissions::from_mode(0o700))?;
    give(database, home, user)?;
    sync_dir(home);
    Ok(())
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
    let home = location(database, user)?;
    let home_parent = database.path("/home");
    crate::state::ensure_dir_all(&home_parent, 0o755)?;
    let parent_meta = fs::symlink_metadata(&home_parent)?;
    if parent_meta.is_symlink() || !parent_meta.is_dir() {
        return Err(Error::Insecure);
    }
    match fs::create_dir(&home) {
        Ok(()) => {}
        Err(Errno::EEXIST) => {
            repair_existing(database, &home, parent_meta.dev(), user)?;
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

/// Remove a directory tree iteratively without ever following a symbolic link
/// or crossing a filesystem boundary. Symlinks inside the tree are unlinked as
/// symlinks without inspecting or touching their targets.
fn remove_tree_no_follow(root: &str, root_dev: u32) -> Result<()> {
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

        let entries: Vec<fs::DirEntry> = match fs::read_dir(&dir) {
            Ok(iter) => iter.collect::<fe_ulib::Result<_>>()?,
            Err(Errno::ENOENT) => continue,
            Err(e) => return Err(e.into()),
        };
        // Re-verify the path still resolves to the exact directory we opened.
        let after_meta = fs::symlink_metadata(&dir)?;
        if after_meta.is_symlink()
            || !after_meta.is_dir()
            || after_meta.dev() != root_dev
            || after_meta.ino() != expected_ino
        {
            return Err(Error::Insecure);
        }
        drop(dir_fd);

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
    }
    Ok(())
}

/// Take back a directory that [`create`] has just made.
pub(crate) fn discard(database: &Database, user: &User) {
    if let Ok(home) = location(database, user)
        && let Ok(meta) = fs::symlink_metadata(&home)
        && !meta.is_symlink()
        && meta.is_dir()
    {
        // What cannot be removed stays as a directory only root can enter, or
        // one that belongs to nobody.
        let _ = remove_tree_no_follow(&home, meta.dev());
    }
}

/// Delete the home directory of a removed user.
pub(crate) fn remove(database: &Database, user: &User) -> Result<()> {
    if user.uid == 0 {
        return Err(Error::Protected);
    }
    let home = location(database, user)?;
    let home_parent = database.path("/home");
    let parent_meta = match fs::symlink_metadata(&home_parent) {
        Ok(meta) => meta,
        Err(Errno::ENOENT) => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    if parent_meta.is_symlink()
        || !parent_meta.is_dir()
        || (database.is_system() && parent_meta.uid() != 0)
    {
        return Err(Error::Insecure);
    }
    let meta = match fs::symlink_metadata(&home) {
        Ok(meta) => meta,
        Err(Errno::ENOENT) => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    let owned =
        meta.uid() == user.uid || (!database.is_system() && meta.uid() == process::getuid());
    if meta.is_symlink() || !meta.is_dir() || !owned || meta.dev() != parent_meta.dev() {
        // A link, mount point, or somebody else's directory: not ours to delete.
        return Err(Error::Insecure);
    }
    let home_fd = open_dir_no_follow(&home)?;
    let fd_meta = home_fd.metadata()?;
    if !fd_meta.is_dir() || fd_meta.dev() != meta.dev() || fd_meta.ino() != meta.ino() {
        return Err(Error::Insecure);
    }
    drop(home_fd);

    // Move the home directory under a private root-only staging directory
    // before walking it with `O_NOFOLLOW | O_DIRECTORY` and `(dev, ino)`
    // checks so symlinks are only unlinked and never followed.
    let aside = database.path(&format!("/home/.removed-{:016x}", rand::u64()));
    fs::create_dir(&aside)?;
    fs::set_permissions(&aside, Permissions::from_mode(0o700))?;
    let staged = path::join(&aside, "home");
    if let Err(e) = fs::rename(&home, &staged) {
        let _ = fs::remove_dir(&aside);
        return Err(e.into());
    }
    remove_tree_no_follow(&staged, meta.dev())?;
    Ok(fs::remove_dir(&aside)?)
}
