//! The power fails at every write of a busy workload. Repair must succeed,
//! `e2fsck` must agree, synced files must be intact and no file may show data
//! that is not its own.

mod common;

use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use common::*;
use fe_ext2::{Ext2, MountOptions, Report, check};
use fe_hal::fs::{FileSystem, FileType, Ino};
use fe_hal::mock::RamDisk;
use fe_hal::{BlockDevice, BlockError};

const BYTES: usize = 10 * MIB;

/// Contents that say which file they belong to and where. The file name ends
/// in the tag.
fn stamp(tag: u64, off: u64, len: usize) -> Vec<u8> {
    (off..off + len as u64)
        .map(|at| {
            let word = (tag << 40) | (at / 8 * 8);
            word.to_le_bytes()[(at % 8) as usize]
        })
        .collect()
}

/// Every byte is zero or carries the stamp of `tag` for its position. Each
/// stamp word holds the tag in its sixth byte, so foreign data cannot pass.
fn only_its_own(data: &[u8], tag: u64) -> bool {
    let want = stamp(tag, 0, data.len());
    data.iter().zip(&want).all(|(&d, &w)| d == 0 || d == w)
}

fn tag_of(data: &[u8]) -> Option<u64> {
    let word = data
        .as_chunks::<8>()
        .0
        .iter()
        .find(|w| w.iter().any(|&c| c != 0))?;
    Some(u64::from_le_bytes(*word) >> 40)
}

/// A script of operations. Errors are ignored, the disk may be gone.
struct Work<'a> {
    fs: &'a Fs,
    dirs: BTreeMap<&'static str, Ino>,
}

impl Work<'_> {
    fn dir(&self, name: &str) -> Ino {
        self.dirs.get(name).copied().unwrap_or(0)
    }
    fn mkdir(&mut self, parent: &str, name: &'static str) {
        let at = if parent.is_empty() {
            self.fs.root()
        } else {
            self.dir(parent)
        };
        let ino = self.fs.mkdir(at, name, node(0o755)).unwrap_or(0);
        self.dirs.insert(name, ino);
    }
    fn put(&self, dir: &str, tag: u64, len: usize) {
        let name = format!("f-{tag}");
        if let Ok(ino) = self.fs.create(self.dir(dir), &name, node(0o644)) {
            let _ = self.fs.write(ino, 0, &stamp(tag, 0, len), NOW);
        }
    }
    fn find(&self, dir: &str, tag: u64) -> Ino {
        self.fs
            .lookup(self.dir(dir), &format!("f-{tag}"))
            .unwrap_or(0)
    }
    fn write(&self, dir: &str, tag: u64, off: u64, len: usize) {
        let _ = self
            .fs
            .write(self.find(dir, tag), off, &stamp(tag, off, len), NOW);
    }
    fn truncate(&self, dir: &str, tag: u64, size: u64) {
        let _ = self.fs.truncate(self.find(dir, tag), size, NOW);
    }
    fn remove(&self, dir: &str, tag: u64) {
        let _ = self.fs.unlink(self.dir(dir), &format!("f-{tag}"), NOW);
    }
    fn mv(&self, dir: &str, name: &str, to: &str, new: &str) {
        let _ = self.fs.rename(self.dir(dir), name, self.dir(to), new, NOW);
    }
}

/// Returns the number of device writes done when the first sync returned.
fn workload(fs: &Fs, writes: &dyn Fn() -> u64) -> u64 {
    let mut w = Work {
        fs,
        dirs: BTreeMap::new(),
    };
    w.mkdir("", "a");
    w.mkdir("", "b");
    w.mkdir("a", "sub");
    for tag in 10..18 {
        w.put("a", tag, 3000 + tag as usize * 900);
    }
    w.put("sub", 30, 5000);
    w.put("b", 40, 20_000);
    let synced = if fs.sync().is_ok() {
        writes()
    } else {
        u64::MAX
    };

    // Free blocks and use them again at once.
    for tag in 10..14 {
        w.remove("a", tag);
        w.put("a", tag + 10, 7000 + tag as usize * 500);
    }
    w.truncate("a", 14, 100);
    w.put("b", 41, 9000);
    w.truncate("a", 15, 0);
    w.write("a", 15, 0, 2000);
    w.write("a", 16, 17_000, 30_000);
    // Sparse, through the single and double indirect blocks.
    w.write("a", 17, 270 * 1024, 3000);
    w.write("a", 17, 13 * 1024, 2000);
    w.truncate("a", 17, 20_000);
    w.put("b", 42, 14_000);
    w.mv("a", "f-20", "b", "f-20");
    w.mv("a", "f-21", "a", "g-21");
    // Onto an existing file, and a directory to another parent.
    w.mv("a", "f-22", "b", "f-41");
    w.mv("a", "sub", "b", "sub");
    w.mkdir("a", "gone");
    w.mkdir("b", "empty");
    w.mv("a", "gone", "b", "empty");
    let _ = fs.rmdir(w.dir("b"), "empty", NOW);
    let _ = fs.link(w.find("a", 16), w.dir("b"), "h-16", NOW);
    w.remove("a", 16);
    let _ = fs.symlink(w.dir("a"), "slow", &"x/".repeat(100), node(0o777));
    let _ = fs.symlink(w.dir("a"), "fast", "there", node(0o777));
    // A directory that grows past one block and shrinks again.
    w.mkdir("", "many");
    for tag in 100..130 {
        let name = format!("{}-{tag}", "n".repeat(60));
        let _ = fs.create(w.dir("many"), &name, node(0o644));
    }
    for tag in 100..115 {
        let name = format!("{}-{tag}", "n".repeat(60));
        let _ = fs.unlink(w.dir("many"), &name, NOW);
    }
    // Deleted while open.
    let held = w.find("b", 40);
    fs.hold(held);
    w.remove("b", 40);
    w.put("b", 43, 18_000);
    let _ = fs.write(held, 20_000, &stamp(40, 20_000, 9000), NOW);
    fs.forget(held);
    w.put("b", 44, 25_000);
    let _ = fs.sync();
    w.remove("a", 23);
    w.put("a", 24, 12_000);
    synced
}

/// Files that exist before the workload and are never touched.
fn base_image(block_size: u32) -> Vec<u8> {
    let disk = format(BYTES, block_size);
    let fs = mount(&disk);
    let keep = fs.mkdir(fs.root(), "keep", node(0o755)).unwrap();
    for tag in 1..6 {
        write_file(
            &fs,
            keep,
            &format!("f-{tag}"),
            &stamp(tag, 0, 4000 * tag as usize),
        );
    }
    fs.unmount().unwrap();
    disk.snapshot()
}

/// No name may point at another file's data.
fn walk(fs: &Fs, dir: Ino, seen: &mut BTreeMap<String, Vec<u8>>, path: &str) {
    for e in list(fs, dir) {
        let full = format!("{path}/{}", e.name);
        match e.kind {
            FileType::Dir => walk(fs, e.ino, seen, &full),
            FileType::File => {
                let data = read_all(fs, e.ino);
                let tag = e
                    .name
                    .rsplit_once('-')
                    .and_then(|(_, t)| t.parse().ok())
                    .or_else(|| tag_of(&data));
                if let Some(tag) = tag {
                    // f-22 is renamed over f-41 and then carries its data.
                    let replaced = tag == 41 && only_its_own(&data, 22);
                    assert!(
                        replaced || only_its_own(&data, tag),
                        "{full} shows foreign data"
                    );
                }
                seen.insert(full, data);
            }
            FileType::Symlink => {
                let t = fs.readlink(e.ino).expect("readlink");
                assert!(t == "there" || t == "x/".repeat(100), "{full}: {t}");
            }
            other => panic!("{full} is a {other:?}"),
        }
    }
}

/// Things ordered writes can never cause.
const DAMAGE: [&str; 8] = [
    "used twice",
    "outside the data area",
    "broken record",
    "impossible type",
    "dot entries",
    "without a file",
    "is damaged",
    "has no blocks",
];

fn recover(image: Vec<u8>, synced: bool, context: &str) -> Report {
    let disk = Arc::new(RamDisk::from_vec(image));
    let before = check(disk.clone(), false).expect("dry run");
    let report = check(disk.clone(), true).expect("repair");
    assert_eq!(
        before.problem_count, report.problem_count,
        "{context}: {:?} then {:?}",
        before.problems, report.problems
    );
    assert_eq!(report.unfixed, 0, "{context}");
    assert_eq!(report.shared_blocks, 0, "{context}: {:?}", report.problems);
    for p in &report.problems {
        assert!(
            !DAMAGE.iter().any(|d| p.contains(d)),
            "{context}: {:?}",
            report.problems
        );
    }
    let again = check(disk.clone(), false).expect("second run");
    assert!(
        again.is_clean(),
        "{context}: {:?} after {:?}",
        again.problems,
        report.problems
    );
    e2fsck(&disk, "power");

    let fs = mount(&disk);
    assert!(fs.was_clean(), "{context}");
    let mut seen = BTreeMap::new();
    walk(&fs, fs.root(), &mut seen, "");
    for tag in 1..6u64 {
        let path = format!("/keep/f-{tag}");
        assert_eq!(
            seen.get(&path),
            Some(&stamp(tag, 0, 4000 * tag as usize)),
            "{context}: {path}"
        );
    }
    if synced {
        // Written and synced, and not changed afterwards.
        for (path, tag, len) in [("/b/sub/f-30", 30, 5000), ("/a/sub/f-30", 30, 5000)] {
            if let Some(data) = seen.get(path) {
                assert_eq!(data, &stamp(tag, 0, len), "{context}: {path}");
            }
        }
        assert!(
            seen.contains_key("/b/sub/f-30") || seen.contains_key("/a/sub/f-30"),
            "{context}: a synced file is gone, {:?}",
            seen.keys()
        );
    }
    // The repaired volume is usable.
    write_file(&fs, fs.root(), "after", &[1; 5000]);
    fs.unmount().unwrap();
    drop(fs);
    e2fsck(&disk, "power-after");
    report
}

#[test]
fn power_cut_at_every_write() {
    cut_at_every_write(1024, 1);
}

#[test]
fn power_cut_with_4k_blocks() {
    cut_at_every_write(4096, 3);
}

/// Cuts the power at every `step`-th write of the workload.
fn cut_at_every_write(block_size: u32, step: usize) {
    let base = base_image(block_size);
    let whole = Arc::new(RamDisk::from_vec(base.clone()));
    let fs = mount(&whole);
    let synced_at = workload(&fs, &|| whole.writes.load(Ordering::Relaxed));
    fs.unmount().unwrap();
    drop(fs);
    assert_clean(&whole, "workload");
    let total = whole.writes.load(Ordering::Relaxed);
    assert!(total > 250 && synced_at < total, "{total} {synced_at}");

    let mut problems = 0;
    // The very first write is the one of the mount.
    for n in (1..total).step_by(step) {
        let disk = Arc::new(RamDisk::from_vec(base.clone()));
        disk.fail_after.store(n, Ordering::Relaxed);
        let fs = mount(&disk);
        workload(&fs, &|| 0);
        drop(fs);
        let report = recover(disk.snapshot(), n >= synced_at, &format!("cut at {n}"));
        problems += report.problem_count;
    }
    // Cuts in the middle of operations do leave work for the check.
    assert!(problems > total / step as u64);
}

/// A disk with a write cache that loses a random part of what was not flushed.
struct CachedDisk {
    state: Mutex<Cached>,
}

struct Cached {
    medium: Vec<u8>,
    pending: Vec<(usize, Vec<u8>)>,
    writes: u64,
    cut_after: u64,
}

impl CachedDisk {
    fn new(medium: Vec<u8>, cut_after: u64) -> CachedDisk {
        CachedDisk {
            state: Mutex::new(Cached {
                medium,
                pending: Vec::new(),
                writes: 0,
                cut_after,
            }),
        }
    }

    /// What is on the medium after the cut.
    fn after_cut(&self, rng: &mut Rng, keep_percent: u64) -> Vec<u8> {
        let s = self.state.lock().unwrap();
        let mut image = s.medium.clone();
        for (at, data) in &s.pending {
            if rng.below(100) < keep_percent {
                image[*at..*at + data.len()].copy_from_slice(data);
            }
        }
        image
    }
}

impl BlockDevice for CachedDisk {
    fn block_count(&self) -> u64 {
        self.state.lock().unwrap().medium.len() as u64 / 512
    }
    fn read_blocks(&self, lba: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        let s = self.state.lock().unwrap();
        let start = lba as usize * 512;
        buf.copy_from_slice(&s.medium[start..start + buf.len()]);
        for (at, data) in &s.pending {
            let from = start.max(*at);
            let to = (start + buf.len()).min(at + data.len());
            if from < to {
                buf[from - start..to - start].copy_from_slice(&data[from - at..to - at]);
            }
        }
        Ok(())
    }
    fn write_blocks(&self, lba: u64, buf: &[u8]) -> Result<(), BlockError> {
        let mut s = self.state.lock().unwrap();
        if s.writes >= s.cut_after {
            return Err(BlockError::Io);
        }
        s.writes += 1;
        s.pending.push((lba as usize * 512, buf.to_vec()));
        Ok(())
    }
    fn flush(&self) -> Result<(), BlockError> {
        let mut s = self.state.lock().unwrap();
        if s.writes >= s.cut_after {
            return Err(BlockError::Io);
        }
        for (at, data) in std::mem::take(&mut s.pending) {
            s.medium[at..at + data.len()].copy_from_slice(&data);
        }
        Ok(())
    }
}

#[test]
fn power_cut_with_a_write_cache() {
    let base = base_image(1024);
    let whole = Arc::new(CachedDisk::new(base.clone(), u64::MAX));
    let fs: Fs = mount_dev(whole.clone());
    let count = || whole.state.lock().unwrap().writes;
    let synced_at = workload(&fs, &count);
    fs.unmount().unwrap();
    drop(fs);
    let total = count();

    let mut rng = Rng::new(77);
    for n in (1..total).step_by(3) {
        let dev = Arc::new(CachedDisk::new(base.clone(), n));
        // The cut may already hit the mount.
        if let Ok(fs) = Ext2::mount(dev.clone(), MountOptions::default()) {
            workload(&fs, &|| 0);
        }
        for keep in [20, 50, 80] {
            let image = dev.after_cut(&mut rng, keep);
            recover(
                image,
                n > synced_at,
                &format!("cached cut at {n}, keeping {keep}"),
            );
        }
    }
}
