//! Helpers shared by the tests: disks in memory, the tools of the laptop and
//! an independent reader of the on disk format.

#![allow(dead_code)]

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use fe_fat::{Fat, FatType, MkfsOptions, MountOptions};
use fe_hal::BlockDevice;
use fe_hal::fs::{FileSystem, FileType, Ino, NewNode};
use fe_hal::mock::{RamDisk, TestLock};

pub type Fs = Fat<TestLock>;

pub const SECOND: i64 = 1_000_000_000;
/// 2026-12-28 13:45:30 UTC.
pub const NOW: i64 = 1_798_465_530 * SECOND;
pub const MIB: usize = 1 << 20;

pub fn node() -> NewNode {
    NewNode {
        mode: 0o644,
        uid: 0,
        gid: 0,
        now: NOW,
    }
}

pub fn mount(disk: &Arc<RamDisk>) -> Fs {
    Fs::mount(disk.clone(), MountOptions::default()).expect("mount")
}

/// A volume made by this crate.
pub fn formatted(bytes: usize, fat_type: FatType, spc: u32) -> Arc<RamDisk> {
    let disk = Arc::new(RamDisk::new(bytes));
    let options = MkfsOptions {
        label: "FERRITE",
        volume_id: 0x1234_5678,
        fat_type: Some(fat_type),
        sectors_per_cluster: Some(spc),
        hidden_sectors: 0,
    };
    assert_eq!(fe_fat::mkfs(disk.clone(), &options), Ok(fat_type));
    disk
}

pub fn copy(disk: &RamDisk) -> Arc<RamDisk> {
    Arc::new(RamDisk::from_vec(disk.snapshot()))
}

pub fn writes(disk: &RamDisk) -> u64 {
    disk.writes.load(Ordering::Relaxed)
}

pub fn fail_after(disk: &RamDisk, n: u64) {
    disk.fail_after.store(n, Ordering::Relaxed);
}

/// Changes bytes of a disk behind the back of any file system.
pub fn patch(disk: &RamDisk, offset: usize, data: &[u8]) {
    let first = offset / 512;
    let last = (offset + data.len()).div_ceil(512);
    let mut buf = vec![0; (last - first) * 512];
    disk.read_blocks(first as u64, &mut buf).unwrap();
    let at = offset - first * 512;
    buf[at..at + data.len()].copy_from_slice(data);
    disk.write_blocks(first as u64, &buf).unwrap();
}

/// Pseudo random numbers that are the same in every run.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    pub fn bytes(&mut self, len: usize) -> Vec<u8> {
        let seed = self.next();
        (0..len)
            .map(|i| (seed.wrapping_add(i as u64).wrapping_mul(0x9E37_79B9) >> 24) as u8)
            .collect()
    }
}

// File system helpers.

pub fn list(fs: &Fs, dir: Ino) -> Vec<(String, Ino, FileType)> {
    let mut out = Vec::new();
    fs.readdir(dir, 0, &mut |e, _| {
        out.push((e.name, e.ino, e.kind));
        true
    })
    .expect("readdir");
    out
}

pub fn contents(fs: &Fs, ino: Ino) -> Vec<u8> {
    let size = fs.stat(ino).expect("stat").size as usize;
    let mut data = vec![0; size];
    let mut done = 0;
    while done < size {
        let n = fs.read(ino, done as u64, &mut data[done..]).expect("read");
        assert!(n > 0);
        done += n;
    }
    data
}

pub fn path(fs: &Fs, p: &str) -> fe_abi::Result<Ino> {
    p.split('/')
        .filter(|s| !s.is_empty())
        .try_fold(fs.root(), |dir, name| fs.lookup(dir, name))
}

pub fn put(fs: &Fs, dir: Ino, name: &str, data: &[u8]) -> Ino {
    let ino = fs.create(dir, name, node()).expect("create");
    assert_eq!(fs.write(ino, 0, data, NOW), Ok(data.len()));
    ino
}

/// Every path below the root with the contents of files.
pub fn tree(fs: &Fs) -> BTreeMap<String, Option<Vec<u8>>> {
    fn walk(fs: &Fs, dir: Ino, at: &str, out: &mut BTreeMap<String, Option<Vec<u8>>>) {
        for (name, ino, kind) in list(fs, dir) {
            let p = format!("{at}/{name}");
            if kind == FileType::Dir {
                out.insert(p.clone(), None);
                walk(fs, ino, &p, out);
            } else {
                out.insert(p, Some(contents(fs, ino)));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(fs, fs.root(), "", &mut out);
    out
}

// Tools of the laptop.

pub fn tmp(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("fe-fat");
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

/// A file that is removed when the test is done with it.
pub struct TempFile(pub PathBuf);

impl TempFile {
    pub fn new(name: &str, data: &[u8]) -> TempFile {
        let path = tmp(name);
        std::fs::write(&path, data).unwrap();
        TempFile(path)
    }
    pub fn load(&self) -> Arc<RamDisk> {
        Arc::new(RamDisk::from_vec(std::fs::read(&self.0).unwrap()))
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// The private copy next to the toolchain if there is one, else the tool of the system.
fn mtools_path(tool: &str) -> PathBuf {
    std::env::var("FERRITE_BUILD")
        .map(|build| Path::new(&build).join("bin").join(tool))
        .ok()
        .filter(|path| path.exists())
        .unwrap_or_else(|| tool.into())
}

/// Runs a tool and returns its status and everything it printed.
pub fn run(command: &mut Command) -> (i32, String) {
    command
        .env("LC_ALL", "C.UTF-8")
        .env("MTOOLS_SKIP_CHECK", "1");
    let out = command
        .output()
        .unwrap_or_else(|e| panic!("cannot run {command:?}: {e}"));
    let text =
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    (out.status.code().unwrap_or(-1), text)
}

pub fn run_ok(command: &mut Command) -> String {
    let (code, text) = run(command);
    assert_eq!(code, 0, "{command:?} failed:\n{text}");
    text
}

pub fn mtool(tool: &str, image: &Path) -> Command {
    let mut c = Command::new(mtools_path(tool));
    c.arg("-i").arg(image);
    c
}

/// What `fsck.vfat -n` says about an image.
pub fn fsck(image: &Path) -> (i32, String) {
    run(Command::new("/usr/sbin/fsck.vfat").arg("-n").arg(image))
}

/// The disk must pass `fsck.vfat -n` without any remark.
pub fn assert_clean(disk: &RamDisk, name: &str) {
    let image = TempFile::new(name, &disk.snapshot());
    let (code, text) = fsck(&image.0);
    let remarks = text.lines().count();
    // The version line and the summary.
    assert!(
        code == 0 && remarks <= 2,
        "fsck.vfat found problems in {name} ({code}):\n{text}"
    );
}

/// The whole tree of an image as `mcopy` reads it.
pub fn mtools_tree(image: &Path, name: &str) -> BTreeMap<String, Option<Vec<u8>>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Option<Vec<u8>>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let p = entry.unwrap().path();
            let key = format!("/{}", p.strip_prefix(root).unwrap().to_str().unwrap());
            if p.is_dir() {
                out.insert(key, None);
                walk(root, &p, out);
            } else {
                out.insert(key, Some(std::fs::read(&p).unwrap()));
            }
        }
    }
    let out_dir = tmp(&format!("{name}.out"));
    let _ = std::fs::remove_dir_all(&out_dir);
    std::fs::create_dir_all(&out_dir).unwrap();
    run_ok(
        mtool("mcopy", image)
            .args(["-s", "-n", "-Q", "::/"])
            .arg(&out_dir),
    );
    let mut out = BTreeMap::new();
    walk(&out_dir, &out_dir, &mut out);
    std::fs::remove_dir_all(&out_dir).unwrap();
    out
}

// An independent reader of the format, to judge images after a power cut.

#[derive(Debug, Default)]
pub struct Report {
    /// Clusters that two files or directories claim.
    pub cross_links: Vec<String>,
    /// Chains that run into free, bad or impossible entries, and loops.
    pub broken: Vec<String>,
    /// Files whose size does not fit their chain.
    pub sizes: Vec<String>,
    /// Clusters in use that nothing refers to.
    pub lost: u32,
}

fn le(b: &[u8], at: usize, n: usize) -> u64 {
    (0..n).fold(0, |v, i| v | u64::from(b[at + i]) << (8 * i))
}

struct Image<'a> {
    data: &'a [u8],
    bits: u32,
    fat: usize,
    data_start: usize,
    cluster: usize,
    clusters: u32,
}

impl Image<'_> {
    fn entry(&self, c: u32) -> u32 {
        let c = c as usize;
        match self.bits {
            12 => {
                let v = le(self.data, self.fat + c * 3 / 2, 2) as u32;
                if c & 1 == 0 { v & 0xFFF } else { v >> 4 }
            }
            16 => le(self.data, self.fat + c * 2, 2) as u32,
            _ => le(self.data, self.fat + c * 4, 4) as u32 & 0x0FFF_FFFF,
        }
    }

    fn chain(
        &self,
        first: u32,
        owner: &str,
        used: &mut HashMap<u32, String>,
        report: &mut Report,
    ) -> Vec<u32> {
        let eoc = match self.bits {
            12 => 0xFF8,
            16 => 0xFFF8,
            _ => 0x0FFF_FFF8,
        };
        let mut out = Vec::new();
        let mut c = first;
        loop {
            if c < 2 || c >= self.clusters + 2 || self.entry(c) == 0 {
                report.broken.push(format!("{owner}: bad cluster {c}"));
                break;
            }
            if let Some(other) = used.insert(c, owner.to_string()) {
                report
                    .cross_links
                    .push(format!("{owner} and {other} share {c}"));
                break;
            }
            out.push(c);
            c = self.entry(c);
            if c >= eoc {
                break;
            }
        }
        out
    }

    fn cluster_bytes(&self, c: u32) -> &[u8] {
        let at = self.data_start + (c as usize - 2) * self.cluster;
        &self.data[at..at + self.cluster]
    }

    fn directory(
        &self,
        bytes: &[u8],
        at: &str,
        used: &mut HashMap<u32, String>,
        report: &mut Report,
    ) {
        for e in bytes.as_chunks::<32>().0 {
            if e[0] == 0 {
                break;
            }
            if e[0] == 0xE5 || e[11] & 0x08 != 0 || e[0] == b'.' {
                continue;
            }
            let name = format!("{at}/{}", String::from_utf8_lossy(&e[..11]));
            let mut first = le(e, 26, 2) as u32;
            if self.bits == 32 {
                first |= (le(e, 20, 2) as u32) << 16;
            }
            let size = le(e, 28, 4) as usize;
            let chain = if first == 0 {
                Vec::new()
            } else {
                self.chain(first, &name, used, report)
            };
            if e[11] & 0x10 != 0 {
                let bytes: Vec<u8> = chain
                    .iter()
                    .flat_map(|&c| self.cluster_bytes(c).to_vec())
                    .collect();
                if first == 0 {
                    report
                        .broken
                        .push(format!("{name}: directory without clusters"));
                } else if bytes.get(..11) != Some(b".          ")
                    || bytes.get(32..43) != Some(b"..         ")
                {
                    report.broken.push(format!("{name}: no dot entries"));
                }
                self.directory(&bytes, &name, used, report);
            } else if size.div_ceil(self.cluster) != chain.len() {
                report
                    .sizes
                    .push(format!("{name}: {size} bytes in {} clusters", chain.len()));
            }
        }
    }
}

pub fn check(data: &[u8]) -> Report {
    let sector = le(data, 11, 2) as usize;
    let spc = data[13] as usize;
    let reserved = le(data, 14, 2) as usize;
    let fats = data[16] as usize;
    let roots = le(data, 17, 2) as usize;
    let mut total = le(data, 19, 2) as usize;
    if total == 0 {
        total = le(data, 32, 4) as usize;
    }
    let mut fat_size = le(data, 22, 2) as usize;
    let wide = fat_size == 0;
    if wide {
        fat_size = le(data, 36, 4) as usize;
    }
    let root_start = (reserved + fats * fat_size) * sector;
    let data_start = root_start + (roots * 32).div_ceil(sector) * sector;
    let clusters = ((total * sector - data_start) / (spc * sector)) as u32;
    let image = Image {
        data,
        bits: if wide {
            32
        } else if clusters < 4085 {
            12
        } else {
            16
        },
        fat: reserved * sector,
        data_start,
        cluster: spc * sector,
        clusters,
    };
    let mut report = Report::default();
    let mut used = HashMap::new();
    let root: Vec<u8> = if wide {
        let chain = image.chain(le(data, 44, 4) as u32, "/", &mut used, &mut report);
        chain
            .iter()
            .flat_map(|&c| image.cluster_bytes(c).to_vec())
            .collect()
    } else {
        data[root_start..root_start + roots * 32].to_vec()
    };
    image.directory(&root, "", &mut used, &mut report);
    report.lost = (2..clusters + 2)
        .filter(|&c| image.entry(c) != 0 && !used.contains_key(&c))
        .count() as u32;
    report
}
