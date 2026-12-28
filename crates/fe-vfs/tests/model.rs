//! Random calls on the Vfs, compared with a simple model of a Unix tree.
//!
//! The model knows nothing about mounts, caches or handles: a directory is a
//! map from names to numbers, and the mounted file system is just a directory
//! with a different file system number.

mod common;

use common::*;
use fe_abi::Errno;
use fe_abi::fs::{FileType, STAT_NOFOLLOW, open};
use fe_hal::mock::TestLock;
use fe_vfs::Node;
use std::collections::BTreeMap;

enum Body {
    Dir(BTreeMap<String, usize>),
    File(Vec<u8>),
    Link(String),
}

struct Item {
    body: Body,
    parent: usize,
    fs: u32,
    mount_root: bool,
    removed: bool,
}

struct Model {
    items: Vec<Item>,
    cwd: usize,
}

#[derive(Clone, Copy, PartialEq)]
enum Policy {
    Follow,
    NoFollow,
    Entry,
}

enum End {
    Name(String),
    Dot,
    DotDot,
    Root,
}

struct Walked {
    parent: usize,
    end: End,
    found: Option<usize>,
    slash: bool,
}

impl Model {
    fn new() -> Model {
        let mut model = Model {
            items: vec![Item {
                body: Body::Dir(BTreeMap::new()),
                parent: 0,
                fs: 1,
                mount_root: false,
                removed: false,
            }],
            cwd: 0,
        };
        let m = model.add(0, "m", Body::Dir(BTreeMap::new()));
        model.items[m].fs = 2;
        model.items[m].mount_root = true;
        model
    }

    fn entries(&mut self, dir: usize) -> &mut BTreeMap<String, usize> {
        match &mut self.items[dir].body {
            Body::Dir(entries) => entries,
            _ => panic!("not a directory"),
        }
    }

    fn is_dir(&self, item: usize) -> bool {
        matches!(self.items[item].body, Body::Dir(_))
    }

    fn add(&mut self, dir: usize, name: &str, body: Body) -> usize {
        let item = self.items.len();
        let fs = self.items[dir].fs;
        self.items.push(Item {
            body,
            parent: dir,
            fs,
            mount_root: false,
            removed: false,
        });
        self.entries(dir).insert(name.to_string(), item);
        item
    }

    fn links(&self, item: usize) -> u32 {
        self.items
            .iter()
            .filter_map(|i| match &i.body {
                Body::Dir(e) if !i.removed => Some(e.values().filter(|&&c| c == item).count()),
                _ => None,
            })
            .sum::<usize>() as u32
    }

    fn within(&self, mut dir: usize, ancestor: usize) -> bool {
        loop {
            if dir == ancestor {
                return true;
            }
            if dir == 0 {
                return false;
            }
            dir = self.items[dir].parent;
        }
    }

    fn walk(&self, path: &str, policy: Policy) -> Result<Walked, Errno> {
        let parts = |p: &str| -> Vec<String> {
            p.split('/')
                .filter(|c| !c.is_empty())
                .map(String::from)
                .collect()
        };
        let mut slash = path.ends_with('/') && path != "/";
        let mut todo = parts(path);
        let mut at = if path.starts_with('/') { 0 } else { self.cwd };
        let mut links = 0;
        let mut walked = None;
        while walked.is_none() {
            if todo.is_empty() {
                walked = Some(Walked {
                    parent: at,
                    end: End::Root,
                    found: Some(at),
                    slash,
                });
                break;
            }
            let name = todo.remove(0);
            let last = todo.is_empty();
            let Body::Dir(entries) = &self.items[at].body else {
                return Err(Errno::ENOTDIR);
            };
            if name == "." || name == ".." {
                if name == ".." {
                    at = self.items[at].parent;
                }
                if last {
                    walked = Some(Walked {
                        parent: at,
                        end: if name == "." { End::Dot } else { End::DotDot },
                        found: Some(at),
                        slash,
                    });
                }
                continue;
            }
            let found = if self.items[at].removed {
                None
            } else {
                entries.get(&name).copied()
            };
            if let Some(item) = found
                && let Body::Link(target) = &self.items[item].body
                && (!last || policy == Policy::Follow || (policy == Policy::NoFollow && slash))
            {
                links += 1;
                if links > 16 {
                    return Err(Errno::ELOOP);
                }
                slash |= last && target.ends_with('/') && target != "/";
                if target.starts_with('/') {
                    at = 0;
                }
                let mut next = parts(target);
                next.append(&mut todo);
                todo = next;
                continue;
            }
            if last {
                walked = Some(Walked {
                    parent: at,
                    end: End::Name(name),
                    found,
                    slash,
                });
            } else {
                at = found.ok_or(Errno::ENOENT)?;
            }
        }
        let walked = walked.ok_or(Errno::EIO)?;
        if walked.slash && policy != Policy::Entry && walked.found.is_some_and(|f| !self.is_dir(f))
        {
            return Err(Errno::ENOTDIR);
        }
        Ok(walked)
    }

    /// The directory and name for something new.
    fn place(&self, w: &Walked) -> Result<String, Errno> {
        let (None, End::Name(name)) = (w.found, &w.end) else {
            return Err(Errno::EEXIST);
        };
        if self.items[w.parent].removed {
            return Err(Errno::ENOENT);
        }
        Ok(name.clone())
    }

    fn mkdir(&mut self, path: &str) -> Result<(), Errno> {
        let w = self.walk(path, Policy::Entry)?;
        let name = self.place(&w)?;
        self.add(w.parent, &name, Body::Dir(BTreeMap::new()));
        Ok(())
    }

    fn create(&mut self, path: &str, data: &[u8], exclusive: bool) -> Result<(), Errno> {
        let policy = if exclusive {
            Policy::Entry
        } else {
            Policy::Follow
        };
        let w = self.walk(path, policy)?;
        if w.slash {
            return Err(Errno::EISDIR);
        }
        match w.found {
            None => {
                let name = self.place(&w)?;
                self.add(w.parent, &name, Body::File(data.to_vec()));
            }
            Some(_) if exclusive => return Err(Errno::EEXIST),
            Some(item) => match &mut self.items[item].body {
                Body::File(content) => *content = data.to_vec(),
                _ => return Err(Errno::EISDIR),
            },
        }
        Ok(())
    }

    fn unlink(&mut self, path: &str) -> Result<(), Errno> {
        let w = self.walk(path, Policy::Entry)?;
        let End::Name(name) = &w.end else {
            return Err(Errno::EISDIR);
        };
        let item = w.found.ok_or(Errno::ENOENT)?;
        if self.is_dir(item) {
            return Err(Errno::EISDIR);
        }
        if w.slash {
            return Err(Errno::ENOTDIR);
        }
        self.entries(w.parent).remove(name);
        Ok(())
    }

    fn rmdir(&mut self, path: &str) -> Result<(), Errno> {
        let w = self.walk(path, Policy::Entry)?;
        let name = match &w.end {
            End::Name(name) => name,
            End::Dot => return Err(Errno::EINVAL),
            End::DotDot => return Err(Errno::ENOTEMPTY),
            End::Root => return Err(Errno::EBUSY),
        };
        let item = w.found.ok_or(Errno::ENOENT)?;
        if !self.is_dir(item) {
            return Err(Errno::ENOTDIR);
        }
        if self.items[item].mount_root {
            return Err(Errno::EBUSY);
        }
        if !self.entries(item).is_empty() {
            return Err(Errno::ENOTEMPTY);
        }
        self.entries(w.parent).remove(name);
        self.items[item].removed = true;
        Ok(())
    }

    fn rename(&mut self, old: &str, new: &str) -> Result<(), Errno> {
        let from = self.walk(old, Policy::Entry)?;
        let to = self.walk(new, Policy::Entry)?;
        if self.items[from.parent].fs != self.items[to.parent].fs {
            return Err(Errno::EXDEV);
        }
        let (End::Name(old_name), End::Name(new_name)) = (&from.end, &to.end) else {
            return Err(Errno::EBUSY);
        };
        let source = from.found.ok_or(Errno::ENOENT)?;
        let dir = self.is_dir(source);
        if !dir && (from.slash || to.slash) {
            return Err(Errno::ENOTDIR);
        }
        if self.items[to.parent].removed {
            return Err(Errno::ENOENT);
        }
        if to.found == Some(source) {
            return Ok(());
        }
        if dir && self.within(to.parent, source) {
            return Err(Errno::EINVAL);
        }
        if let Some(t) = to.found {
            if self.is_dir(t) && self.within(from.parent, t) {
                return Err(Errno::ENOTEMPTY);
            }
            if dir && !self.is_dir(t) {
                return Err(Errno::ENOTDIR);
            }
            if !dir && self.is_dir(t) {
                return Err(Errno::EISDIR);
            }
        }
        if self.items[source].mount_root || to.found.is_some_and(|t| self.items[t].mount_root) {
            return Err(Errno::EBUSY);
        }
        if let Some(t) = to.found
            && self.is_dir(t)
        {
            if !self.entries(t).is_empty() {
                return Err(Errno::ENOTEMPTY);
            }
            self.items[t].removed = true;
        }
        self.entries(from.parent).remove(old_name);
        self.entries(to.parent).insert(new_name.clone(), source);
        if dir {
            self.items[source].parent = to.parent;
        }
        Ok(())
    }

    fn link(&mut self, old: &str, new: &str) -> Result<(), Errno> {
        let source = self
            .walk(old, Policy::NoFollow)?
            .found
            .ok_or(Errno::ENOENT)?;
        let w = self.walk(new, Policy::Entry)?;
        if w.found.is_some() {
            return Err(Errno::EEXIST);
        }
        if w.slash {
            return Err(Errno::ENOENT);
        }
        if self.items[w.parent].fs != self.items[source].fs {
            return Err(Errno::EXDEV);
        }
        let name = self.place(&w)?;
        if self.is_dir(source) {
            return Err(Errno::EPERM);
        }
        self.entries(w.parent).insert(name, source);
        Ok(())
    }

    fn symlink(&mut self, target: &str, path: &str) -> Result<(), Errno> {
        let w = self.walk(path, Policy::Entry)?;
        if w.found.is_none() && w.slash {
            return Err(Errno::ENOENT);
        }
        let name = self.place(&w)?;
        self.add(w.parent, &name, Body::Link(target.to_string()));
        Ok(())
    }

    fn chdir(&mut self, path: &str) -> Result<(), Errno> {
        let item = self
            .walk(path, Policy::Follow)?
            .found
            .ok_or(Errno::ENOENT)?;
        if !self.is_dir(item) {
            return Err(Errno::ENOTDIR);
        }
        self.cwd = item;
        Ok(())
    }

    fn path(&self, mut dir: usize) -> Result<String, Errno> {
        let mut names = Vec::new();
        while dir != 0 {
            if self.items[dir].removed {
                return Err(Errno::ENOENT);
            }
            let parent = self.items[dir].parent;
            let Body::Dir(entries) = &self.items[parent].body else {
                return Err(Errno::EIO);
            };
            let name = entries.iter().find(|(_, c)| **c == dir);
            names.push(name.ok_or(Errno::EIO)?.0.clone());
            dir = parent;
        }
        names.reverse();
        Ok(format!("/{}", names.join("/")))
    }
}

/// Compares the whole tree below `path` with the model.
fn compare(s: &Sys, model: &Model, path: &str, item: usize, context: &str) {
    let Body::Dir(entries) = &model.items[item].body else {
        unreachable!()
    };
    let expected: Vec<String> = entries.keys().cloned().collect();
    assert_eq!(s.names(path), expected, "{context}: entries of {path}");
    for (name, &child) in entries {
        let full = format!("{}/{name}", path.trim_end_matches('/'));
        let stat = s.vfs.stat(&s.su, &s.root, &full, STAT_NOFOLLOW).unwrap();
        match &model.items[child].body {
            Body::Dir(_) => {
                assert_eq!(stat.kind, FileType::Dir, "{context}: {full}");
                compare(s, model, &full, child, context);
            }
            Body::File(data) => {
                assert_eq!(stat.kind, FileType::File, "{context}: {full}");
                assert_eq!(stat.nlink, model.links(child), "{context}: links of {full}");
                assert_eq!(&s.read(&full).unwrap(), data, "{context}: {full}");
            }
            Body::Link(target) => {
                assert_eq!(stat.kind, FileType::Symlink, "{context}: {full}");
                let read = s.vfs.readlink(&s.su, &s.root, &full).unwrap();
                assert_eq!(&read, target, "{context}: {full}");
            }
        }
    }
}

fn random_path(rng: &mut Rng) -> String {
    const NAMES: [&str; 8] = ["a", "b", "c", "m", "a", "b", "..", "."];
    let mut path = String::new();
    if rng.below(2) == 0 {
        path.push('/');
    }
    let parts = 1 + rng.below(4);
    for i in 0..parts {
        if i > 0 {
            path.push('/');
        }
        path.push_str(NAMES[rng.below(NAMES.len() as u64) as usize]);
    }
    if rng.below(8) == 0 {
        path.push('/');
    }
    if rng.below(60) == 0 {
        path = "/".to_string();
    }
    path
}

fn run(seed: u64, steps: usize) -> BTreeMap<&'static str, usize> {
    let s = sys();
    s.mkdir("/m").unwrap();
    s.mount_tmpfs("/m");
    let mut model = Model::new();
    let mut cwd: Node<TestLock> = s.chdir("/");
    let mut rng = Rng(seed);
    let mut outcomes = BTreeMap::new();

    for step in 0..steps {
        let p = random_path(&mut rng);
        let q = random_path(&mut rng);
        let data = vec![step as u8; rng.below(20) as usize];
        let operation = rng.below(12);
        let context = format!(
            "seed {seed} step {step} op {operation} {p:?} {q:?} in {:?}",
            model.path(model.cwd)
        );
        let (v, su) = (&s.vfs, &s.su);
        let write = |flags| -> Result<(), Errno> {
            let node = v.open(su, &cwd, &p, flags, 0o644)?;
            node.write(0, &data)?;
            Ok(())
        };
        let (real, expected) = match operation {
            0 => (v.mkdir(su, &cwd, &p, 0o755), model.mkdir(&p)),
            1 => (
                write(open::WRITE | open::CREATE | open::EXCL),
                model.create(&p, &data, true),
            ),
            2 => (
                write(open::WRITE | open::CREATE | open::TRUNC),
                model.create(&p, &data, false),
            ),
            3 => (v.unlink(su, &cwd, &p), model.unlink(&p)),
            4 => (v.rmdir(su, &cwd, &p), model.rmdir(&p)),
            5 | 6 => (v.rename(su, &cwd, &p, &q), model.rename(&p, &q)),
            7 => (v.link(su, &cwd, &p, &q), model.link(&p, &q)),
            8 => (v.symlink(su, &cwd, &p, &q), model.symlink(&p, &q)),
            9 => {
                let real = v.chdir(su, &cwd, &p).map(|node| cwd = node);
                (real, model.chdir(&p))
            }
            10 => {
                let real = v.stat(su, &cwd, &p, 0).map(|_| ());
                let expected = model
                    .walk(&p, Policy::Follow)
                    .and_then(|w| w.found.ok_or(Errno::ENOENT))
                    .map(|_| ());
                (real, expected)
            }
            _ => {
                let real = v.stat(su, &cwd, &p, STAT_NOFOLLOW).map(|_| ());
                let expected = model
                    .walk(&p, Policy::NoFollow)
                    .and_then(|w| w.found.ok_or(Errno::ENOENT))
                    .map(|_| ());
                (real, expected)
            }
        };
        assert_eq!(real, expected, "{context}");
        assert_eq!(cwd.path(), model.path(model.cwd), "{context}: getcwd");
        if real.is_ok() {
            *outcomes
                .entry(NAMES_OF_OPS[operation as usize])
                .or_default() += 1;
        }
        if step % 25 == 24 {
            compare(&s, &model, "/", 0, &context);
        }
    }
    compare(&s, &model, "/", 0, &format!("seed {seed} end"));

    // Take everything down again: nothing may stay allocated.
    drop(cwd);
    remove_all(&s, "/");
    s.vfs.umount(&s.su, &s.root, "/m").unwrap();
    s.vfs.rmdir(&s.su, &s.root, "/m").unwrap();
    assert_eq!(alive(&s.rootfs, 10_000), [1], "seed {seed}: leaked inodes");
    outcomes
}

const NAMES_OF_OPS: [&str; 12] = [
    "mkdir", "excl", "write", "unlink", "rmdir", "rename", "rename", "link", "symlink", "chdir",
    "stat", "lstat",
];

fn remove_all(s: &Sys, path: &str) {
    for name in s.names(path) {
        let full = format!("{}/{name}", path.trim_end_matches('/'));
        let kind = s
            .vfs
            .stat(&s.su, &s.root, &full, STAT_NOFOLLOW)
            .unwrap()
            .kind;
        if kind == FileType::Dir {
            remove_all(s, &full);
            if full != "/m" {
                s.vfs.rmdir(&s.su, &s.root, &full).unwrap();
            }
        } else {
            s.vfs.unlink(&s.su, &s.root, &full).unwrap();
        }
    }
}

#[test]
fn random_calls_agree_with_the_model() {
    let mut total: BTreeMap<&str, usize> = BTreeMap::new();
    for seed in 1..=300 {
        for (name, count) in run(seed * 0x9E37_79B9, 600) {
            *total.entry(name).or_default() += count;
        }
    }
    // The test is only worth something if every operation also succeeds often.
    assert_eq!(total.len(), 11, "{total:?}");
    assert!(total.values().all(|&n| n > 50), "{total:?}");
    println!("successful calls: {total:?}");
}
