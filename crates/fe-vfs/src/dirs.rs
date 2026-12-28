//! Where each directory that is in use hangs in its file system.
//!
//! A file system only knows names inside one directory, it cannot answer "..".
//! So every directory that the walk passes gets a [`Dir`] that remembers its
//! parent and name. A `Dir` lives as long as somebody needs it: an open
//! handle, a working directory, a mount, or a `Dir` below it. All users of one
//! directory share the same `Dir`, so a rename updates them all at once.
//!
//! A `Dir` holds its inode in the file system, so the number cannot be given
//! to something else while the `Dir` exists.
//!
//! Lock order: the table of the cache before the link of a `Dir`. A `Dir` is
//! never dropped while either lock is held, because dropping takes the table.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::{Arc, Weak};
use core::sync::atomic::{AtomicU64, Ordering};
use fe_abi::{Errno, Result};
use fe_hal::fs::{FileSystem, Ino};
use fe_hal::{Mutex, RawMutex};

/// Guards against a damaged file system that would make a chain without end.
const DEPTH_LIMIT: usize = 1 << 20;
/// Maximum number of live cached directories across the VFS so deep trees cannot
/// exhaust the kernel heap.
const MAX_CACHED_DIRS: usize = 8192;

pub(crate) fn try_string(s: &str) -> Result<String> {
    let mut out = String::new();
    out.try_reserve_exact(s.len()).map_err(|_| Errno::ENOMEM)?;
    out.push_str(s);
    Ok(out)
}

pub(crate) struct Dir<L: RawMutex> {
    pub dev: u32,
    pub ino: Ino,
    fs: Arc<dyn FileSystem>,
    cache: Arc<DirCache<L>>,
    link: Mutex<L, Link<L>>,
}

pub(crate) struct Link<L: RawMutex> {
    /// None for the root of a file system.
    pub parent: Option<Arc<Dir<L>>>,
    pub name: String,
    pub removed: bool,
}

/// Every `Dir` that is alive, by file system number and inode.
type Table<L> = BTreeMap<(u32, Ino), Weak<Dir<L>>>;

pub(crate) struct DirCache<L: RawMutex> {
    map: Mutex<L, Table<L>>,
    /// Counts changes that move or remove names. Odd while one is running.
    seq: AtomicU64,
}

impl<L: RawMutex> Dir<L> {
    fn new(
        cache: &Arc<DirCache<L>>,
        fs: &Arc<dyn FileSystem>,
        key: (u32, Ino),
        parent: Option<Arc<Dir<L>>>,
        name: &str,
    ) -> Result<Arc<Dir<L>>> {
        let name = try_string(name)?;
        fs.hold(key.1);
        Ok(Arc::new(Dir {
            dev: key.0,
            ino: key.1,
            fs: fs.clone(),
            cache: cache.clone(),
            link: Mutex::new(Link {
                parent,
                name,
                removed: false,
            }),
        }))
    }

    pub fn parent(&self) -> Option<Arc<Dir<L>>> {
        self.link.lock().parent.clone()
    }

    pub fn is_removed(&self) -> bool {
        self.link.lock().removed
    }

    /// Parent, name and removed flag, read in one step.
    pub fn snapshot(&self) -> (Option<Arc<Dir<L>>>, String, bool) {
        let link = self.link.lock();
        (link.parent.clone(), link.name.clone(), link.removed)
    }

    /// True when the directory `ino` is `from` or one of its parents.
    pub fn contains(ino: Ino, from: &Arc<Dir<L>>) -> bool {
        let mut at = from.clone();
        for _ in 0..DEPTH_LIMIT {
            if at.ino == ino {
                return true;
            }
            match at.parent() {
                Some(up) => at = up,
                None => return false,
            }
        }
        true
    }
}

impl<L: RawMutex> Drop for Dir<L> {
    fn drop(&mut self) {
        let key = (self.dev, self.ino);
        {
            let mut map = self.cache.map.lock();
            if map.get(&key).is_some_and(|w| w.strong_count() == 0) {
                map.remove(&key);
            }
        }
        self.fs.forget(self.ino);
        // Free the chain of parents in a loop. Letting each drop call the next
        // one could overflow a kernel stack on a deep tree.
        let mut next = self.link.get_mut().parent.take();
        while let Some(parent) = next {
            next = Arc::into_inner(parent).and_then(|mut p| p.link.get_mut().parent.take());
        }
    }
}

impl<L: RawMutex> DirCache<L> {
    pub fn new() -> Arc<DirCache<L>> {
        Arc::new(DirCache {
            map: Mutex::new(BTreeMap::new()),
            seq: AtomicU64::new(0),
        })
    }

    pub fn seq(&self) -> u64 {
        self.seq.load(Ordering::SeqCst)
    }

    /// Runs a change that moves or removes names. The caller holds the
    /// namespace lock, so only one runs at a time.
    pub fn change<R>(&self, f: impl FnOnce() -> R) -> R {
        self.seq.fetch_add(1, Ordering::SeqCst);
        let result = f();
        self.seq.fetch_add(1, Ordering::SeqCst);
        result
    }

    /// The `Dir` of the root of a file system.
    pub fn root(self: &Arc<Self>, fs: &Arc<dyn FileSystem>, dev: u32) -> Result<Arc<Dir<L>>> {
        let key = (dev, fs.root());
        {
            let map = self.map.lock();
            if let Some(dir) = map.get(&key).and_then(Weak::upgrade) {
                return Ok(dir);
            }
            if map.len() >= MAX_CACHED_DIRS {
                return Err(Errno::ENOMEM);
            }
        }
        let fresh = Dir::new(self, fs, key, None, "")?;
        let mut map = self.map.lock();
        match map.get(&key).and_then(Weak::upgrade) {
            Some(dir) => {
                drop(map);
                Ok(dir)
            }
            None => {
                if !map.contains_key(&key) && map.len() >= MAX_CACHED_DIRS {
                    drop(map);
                    drop(fresh);
                    return Err(Errno::ENOMEM);
                }
                map.insert(key, Arc::downgrade(&fresh));
                Ok(fresh)
            }
        }
    }

    /// The `Dir` for the entry `name` of `parent`, which is the directory `ino`.
    ///
    /// None when names changed since `seq` was read: what the caller looked
    /// up may be out of date and it has to look again.
    pub fn child(
        self: &Arc<Self>,
        parent: &Arc<Dir<L>>,
        name: &str,
        ino: Ino,
        seq: u64,
    ) -> Result<Option<Arc<Dir<L>>>> {
        let key = (parent.dev, ino);
        let mut fresh: Option<Arc<Dir<L>>> = None;
        let mut owned_name: Option<String> = None;
        loop {
            let mut found = None;
            let mut held = None;
            let mut old_parent = None;
            let mut stale = false;
            let mut damaged = false;
            let mut need_name = false;
            let mut over_limit = false;
            {
                let mut map = self.map.lock();
                if self.seq() != seq {
                    stale = true;
                } else if let Some(dir) = map.get(&key).and_then(Weak::upgrade) {
                    let same = {
                        let link = dir.link.lock();
                        link.parent.as_ref().is_some_and(|p| Arc::ptr_eq(p, parent))
                            && link.name == name
                    };
                    if !same {
                        // A directory below itself would be a loop.
                        if Dir::contains(ino, parent) {
                            damaged = true;
                            held = Some(dir);
                        } else if let Some(new_name) = owned_name.take() {
                            {
                                let mut link = dir.link.lock();
                                old_parent = link.parent.replace(parent.clone());
                                link.name = new_name;
                            }
                            found = Some(dir);
                        } else {
                            need_name = true;
                            held = Some(dir);
                        }
                    } else {
                        found = Some(dir);
                    }
                } else if !map.contains_key(&key) && map.len() >= MAX_CACHED_DIRS {
                    over_limit = true;
                } else if let Some(dir) = fresh.take() {
                    map.insert(key, Arc::downgrade(&dir));
                    found = Some(dir);
                }
            }
            drop(old_parent);
            drop(held);
            if stale {
                drop(fresh);
                return Ok(None);
            }
            if damaged {
                drop(fresh);
                return Err(Errno::EIO);
            }
            if over_limit {
                drop(fresh);
                return Err(Errno::ENOMEM);
            }
            if need_name {
                owned_name = Some(try_string(name)?);
                continue;
            }
            if found.is_some() {
                drop(fresh);
                return Ok(found);
            }
            // Parents of `parent` are all in the table, so a new entry cannot
            // close a loop and needs no check.
            fresh = Some(Dir::new(self, &parent.fs, key, Some(parent.clone()), name)?);
        }
    }

    /// Records that the directory `ino` now is `name` inside `parent`.
    pub fn renamed(&self, ino: Ino, parent: &Arc<Dir<L>>, name: String) {
        let found;
        let mut old_parent = None;
        {
            let map = self.map.lock();
            found = map.get(&(parent.dev, ino)).and_then(Weak::upgrade);
            if let Some(dir) = &found {
                let mut link = dir.link.lock();
                old_parent = link.parent.replace(parent.clone());
                link.name = name;
            }
        }
        drop(old_parent);
        drop(found);
    }

    /// Records that the directory `ino` no longer has a name.
    pub fn removed(&self, dev: u32, ino: Ino) {
        let found;
        {
            let mut map = self.map.lock();
            found = map.remove(&(dev, ino)).and_then(|w| w.upgrade());
            if let Some(dir) = &found {
                dir.link.lock().removed = true;
            }
        }
        drop(found);
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use crate::TmpFs;
    use fe_hal::fs::NewNode;
    use fe_hal::mock::TestLock;
    use std::sync::Barrier;

    #[test]
    fn child_rename_drop_does_not_deadlock() {
        let root_node = NewNode {
            mode: 0o755,
            uid: 0,
            gid: 0,
            now: 0,
        };
        let fs: Arc<dyn FileSystem> = Arc::new(TmpFs::<TestLock>::new(1 << 20, root_node));
        let root_ino = fs.root();
        let p1_ino = fs.mkdir(root_ino, "p1", root_node).unwrap();
        let p2_ino = fs.mkdir(root_ino, "p2", root_node).unwrap();
        let c_ino = fs.mkdir(p1_ino, "c", root_node).unwrap();
        let sub_ino = fs.mkdir(c_ino, "sub", root_node).unwrap();

        let cache = DirCache::<TestLock>::new();
        let root = cache.root(&fs, 1).unwrap();
        let seq = cache.seq();
        let p1 = cache.child(&root, "p1", p1_ino, seq).unwrap().unwrap();
        let p2 = cache.child(&root, "p2", p2_ino, seq).unwrap().unwrap();

        // Race a lookup of an already-cached inode under a new parent and name
        // (hitting the need_name branch in child) against dropping the last
        // external Arc<Dir> on another thread.
        for _ in 0..4000 {
            let dir = cache.child(&p1, "a", c_ino, seq).unwrap().unwrap();
            let barrier = Barrier::new(2);
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    barrier.wait();
                    drop(dir);
                });
                barrier.wait();
                let res = cache.child(&p2, "b", c_ino, seq).unwrap().unwrap();
                drop(res);
            });
        }

        // Exercise the damaged loop-detection branch concurrently with drops.
        for _ in 0..500 {
            let dir = cache.child(&p1, "a", c_ino, seq).unwrap().unwrap();
            let sub = cache.child(&dir, "sub", sub_ino, seq).unwrap().unwrap();
            let barrier = Barrier::new(2);
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    barrier.wait();
                    drop(dir);
                });
                barrier.wait();
                let err = cache.child(&sub, "loop", c_ino, seq).err();
                assert_eq!(err, Some(Errno::EIO));
            });
            drop(sub);
        }
    }
}
