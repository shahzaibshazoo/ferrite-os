//! Creating and deleting home directories.
//!
//! Both happen with the rights of root on directories that a user controls
//! before or after, so neither follows symbolic links.

use alloc::string::String;
use alloc::vec::Vec;
use fe_ulib::fs::{self, Permissions};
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
    /// Something of that name was already there and was not touched.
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
            fs::copy(&source, &target)?;
            // The owner keeps reading and writing, nobody else gets anything.
            let mode = 0o600 | (meta.mode() & 0o100);
            fs::set_permissions(&target, Permissions::from_mode(mode))?;
            made.push(target);
        } else if meta.is_symlink() {
            // The owner of a link does not matter, and changing it could change
            // what the link points to.
            fs::symlink(&fs::read_link(&source)?, &target)?;
        }
    }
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
    give(database, home, user)
}

pub(crate) fn create(database: &Database, user: &User) -> Result<HomeStatus> {
    let home = location(database, user)?;
    fs::create_dir_all(&database.path("/home"))?;
    match fs::create_dir(&home) {
        Ok(()) => {}
        Err(Errno::EEXIST) => return Ok(HomeStatus::Existed),
        Err(e) => return Err(e.into()),
    }
    if let Err(e) = fill(database, &home, user) {
        discard(database, user);
        return Err(e);
    }
    Ok(HomeStatus::Created)
}

/// Take back a directory that [`create`] has just made.
pub(crate) fn discard(database: &Database, user: &User) {
    if let Ok(home) = location(database, user) {
        // What cannot be removed stays as a directory only root can enter, or
        // one that belongs to nobody.
        let _ = fs::remove_dir_all(&home);
    }
}

/// Delete the home directory of a removed user.
pub(crate) fn remove(database: &Database, user: &User) -> Result<()> {
    let home = location(database, user)?;
    let meta = match fs::symlink_metadata(&home) {
        Ok(meta) => meta,
        Err(Errno::ENOENT) => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    let owned = meta.uid() == user.uid
        || (!database.is_system() && meta.uid() == process::getuid());
    if !meta.is_dir() || !owned {
        // A link, or somebody else's directory: not ours to delete.
        return Err(Error::Insecure);
    }
    // Deleting walks the tree by path. Moving it under a directory that only
    // root can enter first means nobody can swap a part of it for a link to
    // somewhere else while that goes on.
    let aside = database.path(&format!("/home/.removed-{:016x}", rand::u64()));
    fs::create_dir(&aside)?;
    fs::set_permissions(&aside, Permissions::from_mode(0o700))?;
    if let Err(e) = fs::rename(&home, &path::join(&aside, "home")) {
        let _ = fs::remove_dir(&aside);
        return Err(e.into());
    }
    Ok(fs::remove_dir_all(&aside)?)
}
