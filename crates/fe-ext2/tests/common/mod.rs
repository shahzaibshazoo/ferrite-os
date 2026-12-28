//! Helpers shared by the tests.
#![allow(dead_code)]

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use fe_abi::Errno;
use fe_ext2::{Ext2, MkfsOptions, MountOptions, check, mkfs};
use fe_hal::BlockDevice;
use fe_hal::fs::{DirEntry, FileSystem, Ino, NewNode};
use fe_hal::mock::{RamDisk, TestLock};

pub type Fs = Ext2<TestLock>;

pub const MIB: usize = 1 << 20;
/// A time in 2026, nanoseconds.
pub const NOW: i64 = 1_790_000_000_000_000_000;

pub fn options(block_size: u32) -> MkfsOptions {
    MkfsOptions {
        block_size,
        bytes_per_inode: 8192,
        label: "data".into(),
        uuid: [0x5A; 16],
        now: NOW,
        ..MkfsOptions::default()
    }
}

pub fn format(bytes: usize, block_size: u32) -> Arc<RamDisk> {
    let disk = Arc::new(RamDisk::new(bytes));
    mkfs(disk.clone(), &options(block_size)).expect("mkfs");
    disk
}

pub fn mount_dev(dev: Arc<dyn BlockDevice>) -> Fs {
    Ext2::mount(
        dev,
        MountOptions {
            now: NOW,
            ..MountOptions::default()
        },
    )
    .expect("mount")
}

pub fn mount(disk: &Arc<RamDisk>) -> Fs {
    mount_dev(disk.clone())
}

pub fn node(mode: u32) -> NewNode {
    NewNode {
        mode,
        uid: 1000,
        gid: 100,
        now: NOW + 5,
    }
}

pub fn list(fs: &Fs, dir: Ino) -> Vec<DirEntry> {
    let mut all = Vec::new();
    fs.readdir(dir, 0, &mut |e, _| {
        all.push(e);
        true
    })
    .expect("readdir");
    all
}

pub fn read_all(fs: &Fs, ino: Ino) -> Vec<u8> {
    let size = fs.stat(ino).expect("stat").size as usize;
    let mut data = vec![0xEE; size + 10];
    let n = fs.read(ino, 0, &mut data).expect("read");
    assert_eq!(n, size);
    data.truncate(n);
    data
}

pub fn write_file(fs: &Fs, dir: Ino, name: &str, data: &[u8]) -> Ino {
    let ino = fs.create(dir, name, node(0o644)).expect("create");
    if !data.is_empty() {
        assert_eq!(fs.write(ino, 0, data, NOW).expect("write"), data.len());
    }
    ino
}

pub fn lookup_path(fs: &Fs, path: &str) -> Result<Ino, Errno> {
    path.split('/')
        .filter(|p| !p.is_empty())
        .try_fold(fs.root(), |dir, name| fs.lookup(dir, name))
}

pub fn bytes(seed: u64, len: usize) -> Vec<u8> {
    let mut rng = Rng::new(seed);
    (0..len).map(|_| rng.next() as u8).collect()
}

/// A small xorshift generator, so that failures repeat.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    pub fn pick(&mut self, n: usize) -> usize {
        self.below(n as u64) as usize
    }
}

pub fn tmp(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(&dir).expect("tmp dir");
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    dir.join(format!("ext2-{}-{n}-{name}", std::process::id()))
}

/// Writes an image, leaving holes where it is all zeros.
pub fn write_sparse(path: &std::path::Path, image: &[u8]) {
    use std::os::unix::fs::FileExt;
    let file = std::fs::File::create(path).expect("create image");
    file.set_len(image.len() as u64).expect("size image");
    for (i, chunk) in image.chunks(16 * 1024).enumerate() {
        if chunk.iter().any(|&c| c != 0) {
            file.write_all_at(chunk, i as u64 * 16 * 1024)
                .expect("write image");
        }
    }
}

/// Runs `e2fsck -fn` on the image and returns its complaint, if any.
pub fn e2fsck_image(image: &[u8], name: &str) -> Result<(), String> {
    let path = tmp(&format!("{name}.img"));
    write_sparse(&path, image);
    let out = Command::new("/usr/sbin/e2fsck")
        .arg("-fn")
        .arg(&path)
        .output()
        .expect("run e2fsck");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::remove_file(&path).expect("remove image");
    if out.status.success() && !text.contains("? no") {
        Ok(())
    } else {
        Err(format!("exit {:?}\n{text}", out.status.code()))
    }
}

pub fn e2fsck(disk: &RamDisk, name: &str) {
    if let Err(text) = e2fsck_image(&disk.snapshot(), name) {
        panic!("e2fsck of {name}: {text}");
    }
}

/// Both this crate and e2fsck find nothing wrong.
pub fn assert_clean(disk: &Arc<RamDisk>, name: &str) {
    let report = check(disk.clone(), false).expect("check");
    assert!(report.is_clean(), "{name}: {:?}", report.problems);
    e2fsck(disk, name);
}
