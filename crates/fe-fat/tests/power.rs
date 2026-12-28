//! Power cuts: the device stops taking writes at every possible point of a
//! sequence of operations.

mod common;

use std::sync::{Arc, Mutex};

use common::*;
use fe_fat::{FatType, MountOptions};
use fe_hal::fs::FileSystem;
use fe_hal::mock::RamDisk;
use fe_hal::{BlockDevice, BlockError};

const STABLE: &[u8] = b"written and synced before anything else happens\n";

/// What is synced before the cuts start.
fn prepare(disk: &Arc<RamDisk>) {
    let fs = mount(disk);
    let root = fs.root();
    put(&fs, root, "stable.txt", &STABLE.repeat(100));
    put(&fs, root, "config.txt", &[b'o'; 3000]);
    put(&fs, root, "victim.bin", &[b'v'; 20_000]);
    put(&fs, root, "grows.log", &[b'g'; 1000]);
    put(&fs, root, "shrinks.log", &[b's'; 30_000]);
    put(&fs, root, "an old file with a long name.txt", &[b'a'; 5000]);
    let dir = fs.mkdir(root, "Some Directory", node()).unwrap();
    for i in 0..30 {
        put(&fs, dir, &format!("member number {i}.dat"), &[i as u8; 700]);
    }
    fs.unmount().unwrap();
}

/// A bit of everything that moves clusters around. Stops at the first error.
fn workload(fs: &Fs) -> fe_abi::Result<()> {
    let root = fs.root();
    let dir = fs.lookup(root, "Some Directory")?;
    // The usual way to replace a file.
    let new = fs.create(root, "config.new", node())?;
    fs.hold(new);
    fs.write(new, 0, &[b'n'; 4000], NOW)?;
    fs.forget(new);
    fs.rename(root, "config.new", root, "config.txt", NOW)?;
    fs.unlink(root, "victim.bin", NOW)?;
    // Reuses the clusters just freed.
    let fresh = fs.create(root, "fresh data.bin", node())?;
    fs.write(fresh, 0, &[b'f'; 25_000], NOW)?;
    let grows = fs.lookup(root, "grows.log")?;
    for i in 0..6 {
        fs.write(grows, 1000 + i * 3000, &[b'G'; 3000], NOW)?;
    }
    let shrinks = fs.lookup(root, "shrinks.log")?;
    fs.truncate(shrinks, 700, NOW)?;
    fs.write(shrinks, 700, &[b'S'; 9000], NOW)?;
    fs.sync()?;
    fs.truncate(shrinks, 0, NOW)?;
    fs.write(shrinks, 0, &[b'T'; 12_000], NOW)?;
    fs.rename(
        root,
        "an old file with a long name.txt",
        dir,
        "moved and renamed with another long name.txt",
        NOW,
    )?;
    let sub = fs.mkdir(dir, "nested", node())?;
    fs.rename(root, "fresh data.bin", sub, "fresh.bin", NOW)?;
    // Grows the directory by a cluster or more.
    for i in 0..40 {
        fs.create(sub, &format!("entry that needs room {i}"), node())?;
    }
    for i in 0..30 {
        fs.unlink(dir, &format!("member number {i}.dat"), NOW)?;
    }
    fs.rename(dir, "nested", root, "nested", NOW)?;
    let last = fs.create(root, "last", node())?;
    fs.write(last, 0, &[b'l'; 2000], NOW)?;
    fs.sync()
}

/// Every version a file may show after a cut: its size is unchecked, but the
/// bytes it has must be its own.
fn only_bytes(data: &[u8], allowed: &[u8]) -> bool {
    data.iter().all(|b| allowed.contains(b))
}

fn cut_everywhere(fat_type: FatType, mib: usize, stride: usize) {
    let base = formatted(mib * MIB, fat_type, 1);
    prepare(&base);
    let clean = copy(&base);
    let fs = mount(&clean);
    let start = writes(&clean);
    workload(&fs).unwrap();
    let total = writes(&clean) - start;
    drop(fs);
    assert!(total > 100);
    assert_clean(&clean, &format!("power-full-{fat_type:?}.img"));

    for cut in (0..total).step_by(stride) {
        let disk = copy(&base);
        let fs = mount(&disk);
        fail_after(&disk, writes(&disk) + cut);
        assert!(workload(&fs).is_err(), "cut {cut} of {total}");
        drop(fs);
        let image = disk.snapshot();

        let report = check(&image);
        assert!(
            report.cross_links.is_empty() && report.broken.is_empty(),
            "cut {cut}: {report:?}"
        );
        let file = TempFile::new(&format!("power-{fat_type:?}.img"), &image);
        let (code, text) = fsck(&file.0);
        for never in [
            "share clusters",
            "Circular",
            "Contains a free cluster",
            "Bad ",
        ] {
            assert!(!text.contains(never), "cut {cut} ({code}):\n{text}");
        }

        // Repaired by the laptop's tool and mounted again.
        run(std::process::Command::new("/usr/sbin/fsck.vfat")
            .args(["-a"])
            .arg(&file.0));
        let (code, text) = fsck(&file.0);
        assert_eq!(code, 0, "cut {cut}, after repair:\n{text}");
        let repaired = file.load();
        let fs = mount(&repaired);
        let root = fs.root();
        let read = |p: &str| path(&fs, p).ok().map(|i| contents(&fs, i));
        assert_eq!(read("stable.txt"), Some(STABLE.repeat(100)), "cut {cut}");
        // The replaced file always exists with its old or new contents.
        let config = read("config.txt").unwrap_or_else(|| panic!("cut {cut}: config.txt lost"));
        assert!(
            config == [b'o'; 3000] || config == [b'n'; 4000],
            "cut {cut}: config.txt is {} bytes of {:?}",
            config.len(),
            config.first()
        );
        // No file ever shows what belongs to another one.
        for (name, allowed) in [
            ("victim.bin", &b"v"[..]),
            ("grows.log", b"gG\0"),
            ("shrinks.log", b"sST\0"),
            ("last", b"l\0"),
        ] {
            if let Some(data) = read(name) {
                assert!(only_bytes(&data, allowed), "cut {cut}: {name}");
            }
        }
        for p in [
            "fresh data.bin",
            "Some Directory/nested/fresh.bin",
            "nested/fresh.bin",
        ] {
            if let Some(data) = read(p) {
                assert!(only_bytes(&data, b"f\0"), "cut {cut}: {p}");
            }
        }
        for i in 0..30 {
            if let Some(data) = read(&format!("Some Directory/member number {i}.dat")) {
                assert!(data == [i as u8; 700], "cut {cut}: member {i}");
            }
        }
        // And the volume takes new files.
        put(&fs, root, "after the cut", b"ok");
    }
}

#[test]
fn every_cut_on_fat16() {
    cut_everywhere(FatType::Fat16, 6, 1);
}

#[test]
fn cuts_on_fat32() {
    cut_everywhere(FatType::Fat32, 34, 5);
}

/// A disk with a write cache: what was written since the last flush reaches the
/// medium in any order, or not at all.
struct Cached {
    state: Mutex<CacheState>,
}

impl CacheState {
    fn event(&mut self) -> Result<(), BlockError> {
        if self.dead || self.left == 0 {
            self.dead = true;
            return Err(BlockError::Io);
        }
        self.left -= 1;
        self.done += 1;
        Ok(())
    }
}

struct CacheState {
    medium: Vec<u8>,
    seen: Vec<u8>,
    /// Sectors written since the last flush, in order.
    waiting: Vec<(usize, Vec<u8>)>,
    /// Writes and flushes that still work. The power can go before either.
    left: u64,
    done: u64,
    dead: bool,
}

impl Cached {
    fn new(medium: Vec<u8>, left: u64) -> Cached {
        Cached {
            state: Mutex::new(CacheState {
                seen: medium.clone(),
                medium,
                waiting: Vec::new(),
                left,
                done: 0,
                dead: false,
            }),
        }
    }

    /// Calls `judge` with what the medium may hold after the power is gone:
    /// each waiting sector alone, all but each one, and random choices.
    fn after_cut(&self, rng: &mut Rng, judge: &mut dyn FnMut(&[u8], &str)) {
        let s = self.state.lock().unwrap();
        let mut image = s.medium.clone();
        let mut with = |chosen: &[bool], what: &str| {
            let picked = || s.waiting.iter().zip(chosen).filter(|p| *p.1).map(|p| p.0);
            for (at, data) in picked() {
                image[*at..*at + 512].copy_from_slice(data);
            }
            judge(&image, what);
            for (at, _) in picked() {
                image[*at..*at + 512].copy_from_slice(&s.medium[*at..*at + 512]);
            }
        };
        let n = s.waiting.len();
        for i in 0..n {
            let only: Vec<bool> = (0..n).map(|j| j == i).collect();
            with(&only, "one sector arrived");
            let but: Vec<bool> = (0..n).map(|j| j != i).collect();
            with(&but, "one sector lost");
        }
        for percent in [0, 30, 60, 100] {
            let some: Vec<bool> = (0..n).map(|_| rng.below(100) < percent).collect();
            with(&some, "some arrived");
        }
    }
}

impl BlockDevice for Cached {
    fn block_count(&self) -> u64 {
        self.state.lock().unwrap().seen.len() as u64 / 512
    }
    fn read_blocks(&self, lba: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        let at = lba as usize * 512;
        buf.copy_from_slice(&self.state.lock().unwrap().seen[at..at + buf.len()]);
        Ok(())
    }
    fn write_blocks(&self, lba: u64, buf: &[u8]) -> Result<(), BlockError> {
        let mut s = self.state.lock().unwrap();
        s.event()?;
        let at = lba as usize * 512;
        s.seen[at..at + buf.len()].copy_from_slice(buf);
        for (i, sector) in buf.chunks(512).enumerate() {
            s.waiting.push((at + i * 512, sector.to_vec()));
        }
        Ok(())
    }
    fn flush(&self) -> Result<(), BlockError> {
        let mut s = self.state.lock().unwrap();
        s.event()?;
        for (at, data) in std::mem::take(&mut s.waiting) {
            s.medium[at..at + 512].copy_from_slice(&data);
        }
        Ok(())
    }
}

#[test]
fn cuts_with_a_write_cache_never_cross_link() {
    let base = formatted(6 * MIB, FatType::Fat16, 1);
    prepare(&base);
    let run = |limit: u64| {
        let disk = Arc::new(Cached::new(base.snapshot(), limit));
        let fs = Fs::mount(disk.clone(), MountOptions::default());
        let done = fs.is_ok_and(|fs| workload(&fs).is_ok());
        (disk, done)
    };
    let (disk, done) = run(u64::MAX);
    assert!(done);
    let total = disk.state.lock().unwrap().done;
    let mut rng = Rng(0xC07);
    for cut in 0..total {
        let (disk, _) = run(cut);
        disk.after_cut(&mut rng, &mut |image, what| {
            let report = check(image);
            assert!(
                report.cross_links.is_empty() && report.broken.is_empty(),
                "cut {cut}, {what}: {report:?}"
            );
        });
    }
}
