//! Helpers shared by the tests.
#![allow(dead_code)]

use fe_abi::fs::{DirentHeader, open};
use fe_abi::{Errno, Result};
use fe_hal::fs::{FileSystem, NewNode};
use fe_hal::mock::TestLock;
use fe_vfs::{Cred, MountOptions, Node, TmpFs, Vfs};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

pub type Tmp = TmpFs<TestLock>;

pub fn tmpfs(bytes: u64) -> Arc<Tmp> {
    Arc::new(TmpFs::new(
        bytes,
        NewNode {
            mode: 0o755,
            uid: 0,
            gid: 0,
            now: 1,
        },
    ))
}

/// A tree with a tmpfs as root and a clock that counts.
pub struct Sys {
    pub vfs: Vfs<TestLock>,
    pub root: Node<TestLock>,
    pub rootfs: Arc<Tmp>,
    pub su: Cred,
}

pub fn sys() -> Sys {
    let rootfs = tmpfs(16 << 20);
    let clock = AtomicI64::new(1000);
    let vfs = Vfs::new(rootfs.clone(), MountOptions::new("root"), move || {
        clock.fetch_add(1, Ordering::Relaxed)
    })
    .unwrap();
    let root = vfs.root_dir().unwrap();
    Sys {
        vfs,
        root,
        rootfs,
        su: Cred::root(),
    }
}

impl Sys {
    pub fn open(&self, path: &str, flags: u32) -> Result<Node<TestLock>> {
        self.vfs.open(&self.su, &self.root, path, flags, 0o644)
    }

    pub fn write(&self, path: &str, data: &[u8]) -> Result<()> {
        let node = self.open(path, open::WRITE | open::CREATE | open::TRUNC)?;
        assert_eq!(node.write(0, data)?.0, data.len());
        Ok(())
    }

    pub fn read(&self, path: &str) -> Result<Vec<u8>> {
        read_all(&self.open(path, open::READ)?)
    }

    pub fn mkdir(&self, path: &str) -> Result<()> {
        self.vfs.mkdir(&self.su, &self.root, path, 0o755)
    }

    pub fn exists(&self, path: &str) -> bool {
        match self.vfs.stat(&self.su, &self.root, path, 1) {
            Ok(_) => true,
            Err(Errno::ENOENT) => false,
            Err(e) => panic!("stat {path}: {e}"),
        }
    }

    pub fn names(&self, path: &str) -> Vec<String> {
        let dir = self.open(path, open::READ | open::DIRECTORY).unwrap();
        let mut names: Vec<String> = list(&dir, 4096).into_iter().map(|e| e.0).collect();
        names.sort();
        names
    }

    pub fn chdir(&self, path: &str) -> Node<TestLock> {
        self.vfs.chdir(&self.su, &self.root, path).unwrap()
    }

    pub fn mount_tmpfs(&self, path: &str) -> Arc<Tmp> {
        let fs = tmpfs(1 << 20);
        self.vfs
            .mount(
                &self.su,
                &self.root,
                path,
                fs.clone(),
                MountOptions::new(""),
            )
            .unwrap();
        fs
    }
}

pub fn read_all(node: &Node<TestLock>) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf = [0; 1000];
    loop {
        match node.read(out.len() as u64, &mut buf)? {
            0 => return Ok(out),
            n => out.extend_from_slice(&buf[..n]),
        }
    }
}

/// Unpacks the records of one `readdir` call: name, inode and kind.
pub fn records(buf: &[u8]) -> Vec<(String, u64, u8)> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < buf.len() {
        let ino = u64::from_ne_bytes(buf[at..at + 8].try_into().unwrap());
        let length = u16::from_ne_bytes(buf[at + 8..at + 10].try_into().unwrap()) as usize;
        let name = u16::from_ne_bytes(buf[at + 10..at + 12].try_into().unwrap()) as usize;
        let kind = buf[at + 12];
        let head = size_of::<DirentHeader>();
        assert!(length.is_multiple_of(8) && length >= head + name && at + length <= buf.len());
        let text = std::str::from_utf8(&buf[at + head..at + head + name]).unwrap();
        out.push((text.to_string(), ino, kind));
        at += length;
    }
    out
}

/// A whole directory, read with a buffer of `size` bytes.
pub fn list(dir: &Node<TestLock>, size: usize) -> Vec<(String, u64, u8)> {
    let mut buf = vec![0; size];
    let mut cookie = 0;
    let mut out = Vec::new();
    loop {
        let (used, next) = dir.readdir(cookie, &mut buf).unwrap();
        if used == 0 {
            return out;
        }
        out.extend(records(&buf[..used]));
        cookie = next;
    }
}

/// Inode numbers that exist, to find leaks: tmpfs never reuses numbers.
pub fn alive(fs: &Tmp, up_to: u64) -> Vec<u64> {
    (1..=up_to).filter(|&i| fs.stat(i).is_ok()).collect()
}

/// A small deterministic random number generator (xorshift).
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}
