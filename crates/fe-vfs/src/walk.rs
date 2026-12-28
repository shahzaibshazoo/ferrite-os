//! From a path to a place: names, "..", symbolic links and mount points.

use crate::cred::{Access, Cred, permission};
use crate::dirs::{Dir, DirCache};
use crate::mount::{Mount, MountRef, Table};
use crate::path::{SYMLINK_MAX, check_path, push_components, wants_directory};
use alloc::boxed::Box;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use fe_abi::fs::{FileType, NAME_MAX, PATH_MAX, Stat};
use fe_abi::{Errno, Result};
use fe_hal::fs::Ino;
use fe_hal::{Mutex, RawMutex};

/// Everything the Vfs and its handles share.
pub(crate) struct Shared<L: RawMutex> {
    pub cache: Arc<DirCache<L>>,
    pub table: Mutex<L, Table<L>>,
    /// Held while names are added, moved or removed and while the mount table changes.
    pub namespace: Mutex<L, ()>,
    pub clock: Box<dyn Fn() -> i64 + Send + Sync>,
}

/// An object found by a walk.
pub(crate) struct Loc<L: RawMutex> {
    /// Set for directories. Stays the first field: it is dropped first, so
    /// its `forget` has run before the mount counts as free.
    pub dir: Option<Arc<Dir<L>>>,
    pub mount: MountRef<L>,
    pub ino: Ino,
    /// As it was when the walk passed, with the device number filled in.
    pub stat: Stat,
}

impl<L: RawMutex> Clone for Loc<L> {
    fn clone(&self) -> Self {
        Loc {
            mount: self.mount.clone(),
            ino: self.ino,
            stat: self.stat,
            dir: self.dir.clone(),
        }
    }
}

/// How a path ended.
pub(crate) enum Last {
    Name(String),
    Dot,
    DotDot,
    /// The path was "/" or led there.
    Root,
}

/// What to do with a symbolic link or a mount point in the last place.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Final {
    /// Follow the link.
    Follow,
    /// Take the link itself, unless the path ends in a slash.
    NoFollow,
    /// For calls that change the name itself. Takes the entry as it is in the
    /// directory: no link is followed and no mount is entered.
    Entry,
}

pub(crate) struct Walked<L: RawMutex> {
    /// The directory in which `last` was looked up.
    pub parent: Loc<L>,
    pub last: Last,
    /// None when the last name does not exist.
    pub found: Option<Loc<L>>,
    /// The path ended in a slash.
    pub must_dir: bool,
    /// Change counter from before the walk, see [`DirCache::change`].
    pub seq: u64,
}

/// Attempts before a lookup keeps changes out to get through. Without this a
/// program that renames all the time could keep others from opening files.
pub(crate) const OPTIMISTIC_TRIES: u32 = 8;

impl<L: RawMutex> Shared<L> {
    /// The directory `dir` of `mount` as a place.
    fn dir_loc(&self, mount: MountRef<L>, dir: Arc<Dir<L>>) -> Result<Loc<L>> {
        let mut stat = mount.fs.stat(dir.ino)?;
        stat.dev = mount.dev;
        Ok(Loc {
            ino: dir.ino,
            mount,
            stat,
            dir: Some(dir),
        })
    }

    /// The root of the mount at "/", without looking at what covers it.
    fn root_mount(&self) -> MountRef<L> {
        MountRef::new(&self.table.lock().mounts[0])
    }

    pub fn root_loc(&self) -> Result<Loc<L>> {
        let mount = self.root_mount();
        let dir = mount.root.clone();
        let loc = self.dir_loc(mount, dir)?;
        self.enter_mounts(loc)
    }

    /// Goes to the newest file system mounted on `loc`, if there is one.
    pub fn enter_mounts(&self, mut loc: Loc<L>) -> Result<Loc<L>> {
        while loc.dir.is_some() {
            let above = {
                let table = self.table.lock();
                table.covering(loc.mount.id, loc.ino).map(MountRef::new)
            };
            let Some(mount) = above else { break };
            let dir = mount.root.clone();
            loc = self.dir_loc(mount, dir)?;
        }
        Ok(loc)
    }

    /// The place ".." leads to.
    fn dotdot(&self, loc: &Loc<L>) -> Result<Loc<L>> {
        let mut mount = loc.mount.clone();
        let mut dir = loc.dir.clone().ok_or(Errno::ENOTDIR)?;
        // At the root of a mount ".." means the parent of the mount point.
        while dir.ino == mount.root.ino {
            let Some(point) = &mount.point else { break };
            let (below, at) = (MountRef::new(&point.mount), point.dir.clone());
            (mount, dir) = (below, at);
        }
        if (dir.ino != mount.root.ino)
            && let Some(up) = dir.parent()
        {
            dir = up;
        }
        let up = self.dir_loc(mount, dir)?;
        self.enter_mounts(up)
    }

    /// The path of a directory as seen from "/".
    pub fn path_of(&self, mount: &Arc<Mount<L>>, dir: &Arc<Dir<L>>) -> Result<String> {
        let mut mount = mount.clone();
        let mut dir = dir.clone();
        let mut names: Vec<String> = Vec::new();
        let mut length = 0;
        loop {
            if dir.ino == mount.root.ino {
                let Some(point) = &mount.point else { break };
                let (below, at) = (point.mount.clone(), point.dir.clone());
                (mount, dir) = (below, at);
                continue;
            }
            let (parent, name, removed) = dir.snapshot();
            let Some(parent) = parent else {
                return Err(Errno::ENOENT);
            };
            if removed {
                return Err(Errno::ENOENT);
            }
            length += name.len() + 1;
            if length > PATH_MAX {
                return Err(Errno::ENAMETOOLONG);
            }
            names.push(name);
            dir = parent;
        }
        if names.is_empty() {
            return Ok(String::from("/"));
        }
        let mut path = String::with_capacity(length);
        for name in names.iter().rev() {
            path.push('/');
            path.push_str(name);
        }
        Ok(path)
    }

    /// Walks `path`, starting at `cwd` when it is relative.
    ///
    /// Every directory on the way needs search permission. Errors of the last
    /// name not existing are left to the caller: `found` is None then.
    pub fn walk(&self, cred: &Cred, cwd: &Loc<L>, path: &str, last: Final) -> Result<Walked<L>> {
        check_path(path)?;
        let mut tries = 0;
        loop {
            // A caller that holds the namespace lock never gets here twice,
            // because nothing can change the names meanwhile.
            let guard = (tries >= OPTIMISTIC_TRIES).then(|| self.namespace.lock());
            let seq = self.cache.seq();
            if seq % 2 == 1 {
                // Wait until the change is over.
                drop(guard);
                drop(self.namespace.lock());
                tries += 1;
                continue;
            }
            let walked = self.walk_once(cred, cwd, path, last, seq)?;
            drop(guard);
            match walked {
                Some(w) => return Ok(w),
                None => tries += 1,
            }
        }
    }

    /// None when names changed under the walk and it has to start again.
    fn walk_once(
        &self,
        cred: &Cred,
        cwd: &Loc<L>,
        path: &str,
        policy: Final,
        seq: u64,
    ) -> Result<Option<Walked<L>>> {
        let mut at = if path.starts_with('/') {
            self.root_loc()?
        } else {
            let mut start = cwd.clone();
            // The handle may be old, permissions are those of now.
            start.stat = start.mount.fs.stat(start.ino)?;
            start.stat.dev = start.mount.dev;
            start
        };
        let mut todo = Vec::new();
        push_components(&mut todo, path);
        let mut must_dir = wants_directory(path);
        let mut links = 0;

        let (parent, last, found) = loop {
            let Some(name) = todo.pop() else {
                break (at.clone(), Last::Root, Some(at));
            };
            let is_last = todo.is_empty();
            let Some(dir) = at.dir.clone() else {
                return Err(Errno::ENOTDIR);
            };
            permission(&at.stat, cred, Access::EXEC)?;
            if name.len() > NAME_MAX {
                return Err(Errno::ENAMETOOLONG);
            }
            match name.as_str() {
                "." => {
                    if is_last {
                        break (at.clone(), Last::Dot, Some(at));
                    }
                    continue;
                }
                ".." => {
                    at = self.dotdot(&at)?;
                    if is_last {
                        break (at.clone(), Last::DotDot, Some(at));
                    }
                    continue;
                }
                _ => {}
            }

            let entry = if dir.is_removed() {
                None
            } else {
                match at.mount.fs.lookup(at.ino, &name) {
                    Ok(ino) => Some(ino),
                    Err(Errno::ENOENT) => None,
                    Err(e) => return Err(e),
                }
            };
            let Some(ino) = entry else {
                if is_last {
                    break (at, Last::Name(name), None);
                }
                return Err(Errno::ENOENT);
            };
            let mut stat = match at.mount.fs.stat(ino) {
                Ok(stat) => stat,
                // Removed between the two calls.
                Err(Errno::ENOENT) if self.cache.seq() != seq => return Ok(None),
                Err(e) => return Err(e),
            };
            stat.dev = at.mount.dev;
            let child = if stat.kind == FileType::Dir {
                match self.cache.child(&dir, &name, ino, seq)? {
                    Some(child) => Some(child),
                    None => return Ok(None),
                }
            } else {
                None
            };
            let mut next = Loc {
                mount: at.mount.clone(),
                ino,
                stat,
                dir: child,
            };
            if !(is_last && policy == Final::Entry) {
                next = self.enter_mounts(next)?;
            }

            if next.stat.kind == FileType::Symlink {
                let follow =
                    !is_last || policy == Final::Follow || (policy == Final::NoFollow && must_dir);
                if follow {
                    links += 1;
                    if links > SYMLINK_MAX {
                        return Err(Errno::ELOOP);
                    }
                    let target = match next.mount.fs.readlink(next.ino) {
                        Ok(target) => target,
                        // The link was replaced and is gone already.
                        Err(Errno::ENOENT) if self.cache.seq() != seq => return Ok(None),
                        Err(e) => return Err(e),
                    };
                    check_path(&target)?;
                    if is_last && wants_directory(&target) {
                        must_dir = true;
                    }
                    if target.starts_with('/') {
                        at = self.root_loc()?;
                    }
                    push_components(&mut todo, &target);
                    continue;
                }
            }
            if is_last {
                break (at, Last::Name(name), Some(next));
            }
            at = next;
        };

        if must_dir && policy != Final::Entry && found.as_ref().is_some_and(|f| f.dir.is_none()) {
            return Err(Errno::ENOTDIR);
        }
        Ok(Some(Walked {
            parent,
            last,
            found,
            must_dir,
            seq,
        }))
    }
}
