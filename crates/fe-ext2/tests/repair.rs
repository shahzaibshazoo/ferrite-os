//! Damaged volumes. After one repair this crate and `e2fsck` find nothing,
//! and everything that is left can be read.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use common::*;
use fe_abi::Errno;
use fe_ext2::{Ext2, MountOptions, check, mkfs};
use fe_hal::fs::{FileSystem, FileType, Ino};
use fe_hal::mock::{RamDisk, TestLock};

const BS: usize = 1024;

fn get32(img: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(img[at..at + 4].try_into().unwrap())
}
fn put32(img: &mut [u8], at: usize, v: u32) {
    img[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

/// A populated volume with two groups, directories and every kind of file.
fn populated() -> Vec<u8> {
    let disk = format(10 * MIB, BS as u32);
    let fs = mount(&disk);
    let root = fs.root();
    for d in 0..4 {
        let dir = fs.mkdir(root, &format!("d{d}"), node(0o755)).unwrap();
        for i in 0..8 {
            let data = bytes(d * 10 + i, (i * i * 700) as usize);
            write_file(&fs, dir, &format!("f{i}"), &data);
        }
        let sub = fs.mkdir(dir, "sub", node(0o755)).unwrap();
        write_file(&fs, sub, "leaf", b"leaf");
        fs.symlink(dir, "short", "f1", node(0o777)).unwrap();
        fs.symlink(dir, "long", &"y".repeat(200), node(0o777))
            .unwrap();
    }
    let big = write_file(&fs, root, "big", &bytes(99, 600_000));
    fs.link(big, fs.lookup(root, "d0").unwrap(), "big2", NOW)
        .unwrap();
    let many = fs.mkdir(root, "many", node(0o755)).unwrap();
    for i in 0..120 {
        write_file(&fs, many, &format!("entry-number-{i:04}"), b"");
    }
    fs.unmount().unwrap();
    disk.snapshot()
}

/// Reads an inode slot out of the image.
fn slot(img: &[u8], ino: u32) -> usize {
    let ipg = get32(img, 1024 + 40);
    let size = 256;
    let group = (ino - 1) / ipg;
    let table = get32(img, 2 * BS + group as usize * 32 + 8) as usize;
    table * BS + ((ino - 1) % ipg) as usize * size
}

/// Byte ranges that hold structure: descriptors, bitmaps, used inodes,
/// directory blocks and indirect blocks.
fn targets(img: &[u8]) -> Vec<(usize, usize)> {
    let mut all = vec![
        (1024 + 12, 8),
        (2 * BS, 18),
        (2 * BS + 32, 18),
        (get32(img, 2 * BS) as usize * BS, BS),
        (get32(img, 2 * BS + 4) as usize * BS, 64),
    ];
    let inodes = get32(img, 1024);
    for ino in 1..=inodes {
        let at = slot(img, ino);
        let mode = get32(img, at) as u16;
        if mode == 0 {
            continue;
        }
        all.push((at, 128));
        all.push((at + 40, 60));
        let block = |i: usize| get32(img, at + 40 + i * 4) as usize;
        if mode & 0xF000 == 0x4000 {
            all.extend(
                (0..12)
                    .map(block)
                    .filter(|&b| b != 0)
                    .map(|b| (b * BS, 200)),
            );
        }
        if mode & 0xF000 == 0x8000 {
            all.extend(
                (12..15)
                    .map(block)
                    .filter(|&b| b != 0)
                    .map(|b| (b * BS, 64)),
            );
        }
    }
    all
}

fn corrupt(img: &mut [u8], targets: &[(usize, usize)], rng: &mut Rng) {
    for _ in 0..1 + rng.below(5) {
        let (start, len) = targets[rng.pick(targets.len())];
        let at = start + rng.pick(len - 4) / 4 * 4;
        match rng.below(7) {
            0 => img[at + rng.pick(4)] ^= 1 << rng.below(8),
            1 => put32(img, at, rng.next() as u32),
            2 => put32(img, at, rng.below(12_000) as u32),
            3 => put32(img, at, 0),
            // Copy from another structure, which duplicates pointers.
            4 => {
                let (from, n) = targets[rng.pick(targets.len())];
                let n = n.min(len).min(128);
                img.copy_within(from..from + n, start);
            }
            5 => put32(img, at, rng.below(300) as u32),
            _ => img[at..at + 4].fill(0xFF),
        }
    }
}

fn read_everything(fs: &Fs, dir: Ino, depth: u32) {
    assert!(depth < 40, "directories loop");
    for e in list(fs, dir) {
        let s = fs.stat(e.ino).expect("stat");
        assert_eq!(s.kind, e.kind);
        match s.kind {
            FileType::Dir => read_everything(fs, e.ino, depth + 1),
            FileType::File if s.size < 4 * MIB as u64 => {
                read_all(fs, e.ino);
            }
            FileType::Symlink => {
                // Targets that are not UTF-8 are refused.
                let _ = fs.readlink(e.ino);
            }
            _ => {}
        }
    }
}

fn repair_and_verify(image: Vec<u8>, context: &str) -> Result<(), String> {
    let disk = Arc::new(RamDisk::from_vec(image));
    let dry = check(disk.clone(), false).map_err(|e| format!("dry run: {e}"))?;
    let report = check(disk.clone(), true).map_err(|e| format!("repair: {e}"))?;
    if report.unfixed != 0 {
        return Err(format!("unfixed: {:?}", report.problems));
    }
    if dry.problem_count != report.problem_count {
        return Err("the dry run disagrees".into());
    }
    let again = check(disk.clone(), false).map_err(|e| format!("second: {e}"))?;
    if !again.is_clean() {
        return Err(format!(
            "second run: {:?}\nfirst: {:?}",
            again.problems, report.problems
        ));
    }
    e2fsck_image(&disk.snapshot(), context)
        .map_err(|e| format!("{e}\nrepaired: {:?}", report.problems))?;
    let fs = mount(&disk);
    read_everything(&fs, fs.root(), 0);
    let dir = fs
        .mkdir(fs.root(), "new-after-repair", node(0o755))
        .map_err(|e| format!("mkdir: {e}"))?;
    write_file(&fs, dir, "new", &[3; 4000]);
    fs.unmount().map_err(|e| format!("unmount: {e}"))?;
    drop(fs);
    e2fsck_image(&disk.snapshot(), context).map_err(|e| format!("after use: {e}"))
}

/// Damaged images tried by each random test. Set the variable for a long run.
fn rounds() -> u64 {
    std::env::var("EXT2_FUZZ_ROUNDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(400)
}

#[test]
fn random_damage_is_repaired() {
    let base = populated();
    let targets = targets(&base);
    let failures = AtomicU64::new(0);
    let next = AtomicU64::new(0);
    let rounds = rounds();
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                loop {
                    let seed = next.fetch_add(1, Ordering::Relaxed);
                    if seed >= rounds || failures.load(Ordering::Relaxed) >= 3 {
                        break;
                    }
                    let mut rng = Rng::new(seed + 1);
                    let mut img = base.clone();
                    corrupt(&mut img, &targets, &mut rng);
                    if let Err(why) = repair_and_verify(img, "fuzz") {
                        failures.fetch_add(1, Ordering::Relaxed);
                        let short: String = why.chars().take(2500).collect();
                        eprintln!("seed {seed}: {short}");
                    }
                }
            });
        }
    });
    assert_eq!(failures.load(Ordering::Relaxed), 0);
}

#[test]
fn a_destroyed_superblock_comes_from_a_copy() {
    let base = populated();
    let mut img = base.clone();
    img[1024..2048].fill(0);
    img[2 * BS..3 * BS].fill(0xA5);
    let disk = Arc::new(RamDisk::from_vec(img));
    assert_eq!(
        Ext2::<TestLock>::mount(disk.clone(), MountOptions::default()).err(),
        Some(Errno::EINVAL)
    );
    let report = check(disk.clone(), true).unwrap();
    assert!(report.used_backup_superblock);
    assert_clean(&disk, "backup");
    let fs = mount(&disk);
    let f = lookup_path(&fs, "big").unwrap();
    assert_eq!(read_all(&fs, f), bytes(99, 600_000));
    assert_eq!(
        read_all(&fs, lookup_path(&fs, "d3/f7").unwrap()),
        bytes(37, 49 * 700)
    );
}

#[test]
fn lost_names_end_up_in_lost_and_found() {
    let base = populated();
    let disk = Arc::new(RamDisk::from_vec(base.clone()));
    let fs = mount(&disk);
    let d1 = fs.lookup(fs.root(), "d1").unwrap();
    let file = fs.lookup(d1, "f5").unwrap();
    let many = fs.lookup(fs.root(), "many").unwrap();
    drop(fs);
    // Remove the names of d1 and of one of its files behind our back.
    let mut img = disk.snapshot();
    for (dir, name) in [(2, &b"d1"[..]), (d1 as u32, b"f5")] {
        let block = get32(&img, slot(&img, dir) + 40) as usize * BS;
        let at = (block..block + BS - 8)
            .step_by(4)
            .find(|&at| img[at + 6] as usize == name.len() && img[at + 8..].starts_with(name))
            .unwrap();
        put32(&mut img, at, 0);
    }
    // Lose a directory block of "many" as well.
    let at = slot(&img, many as u32) + 40 + 4;
    put32(&mut img, at, 0);

    let disk = Arc::new(RamDisk::from_vec(img));
    let report = check(disk.clone(), true).unwrap();
    assert!(report.reconnected >= 2, "{:?}", report.problems);
    assert_clean(&disk, "lost");
    let fs = mount(&disk);
    let lost = fs.lookup(fs.root(), "lost+found").unwrap();
    let back = fs.lookup(lost, &format!("#{d1}")).unwrap();
    assert_eq!(back, d1);
    assert!(fs.lookup(back, "f1").is_ok());
    let found = fs.lookup(lost, &format!("#{file}")).unwrap();
    assert_eq!(read_all(&fs, found), bytes(15, 25 * 700));
    // The files of the lost directory block are back under their numbers.
    let kept = list(&fs, many).len();
    let orphans = list(&fs, lost).len();
    assert!(kept < 120 && orphans == 2, "{kept} {orphans}");
}

#[test]
fn check_repairs_a_missing_lost_and_found_and_root() {
    let disk = Arc::new(RamDisk::new(4 * MIB));
    mkfs(disk.clone(), &options(1024)).unwrap();
    let fs = mount(&disk);
    let keep = fs.mkdir(fs.root(), "keep", node(0o755)).unwrap();
    write_file(&fs, keep, "f", b"data");
    drop(fs);
    let mut img = disk.snapshot();
    let at = slot(&img, 2);
    img[at..at + 256].fill(0);
    let disk = Arc::new(RamDisk::from_vec(img));
    assert!(Ext2::<TestLock>::mount(disk.clone(), MountOptions::default()).is_err());
    check(disk.clone(), true).unwrap();
    assert_clean(&disk, "root");
    let fs = mount(&disk);
    // Everything that hung below the root is in the new lost+found.
    let lost = fs.lookup(fs.root(), "lost+found").unwrap();
    let back = fs.lookup(lost, &format!("#{keep}")).unwrap();
    assert_eq!(read_all(&fs, fs.lookup(back, "f").unwrap()), b"data");
}

/// Runs every kind of operation on whatever can be reached. Errors are fine,
/// panics and hangs are not.
fn poke(fs: &Fs, rng: &mut Rng) {
    let mut dirs = vec![fs.root()];
    let mut files = Vec::new();
    let mut at = 0;
    while at < dirs.len() && dirs.len() < 40 {
        let dir = dirs[at];
        at += 1;
        let mut names = Vec::new();
        let _ = fs.readdir(dir, 0, &mut |e, _| {
            names.push(e);
            names.len() < 200
        });
        for e in names {
            let _ = fs.lookup(dir, &e.name);
            let _ = fs.stat(e.ino);
            match e.kind {
                FileType::Dir => dirs.push(e.ino),
                FileType::Symlink => {
                    let _ = fs.readlink(e.ino);
                }
                _ => files.push((dir, e.name, e.ino)),
            }
        }
    }
    for step in 0..120 {
        let dir = dirs[rng.pick(dirs.len())];
        let name = format!("p{}", rng.below(20));
        let (parent, old, ino) = match files.len() {
            0 => (dir, name.clone(), dir),
            n => files[rng.pick(n)].clone(),
        };
        let at = match rng.below(4) {
            0 => rng.below(1 << 31),
            1 => rng.below(400_000),
            _ => rng.below(5000),
        };
        match rng.below(12) {
            0 => {
                let _ = fs.create(dir, &name, node(0o644));
            }
            1 => {
                if let Ok(d) = fs.mkdir(dir, &name, node(0o755)) {
                    dirs.push(d);
                }
            }
            2 => {
                let _ = fs.write(ino, at, &bytes(step, rng.pick(20_000)), NOW);
            }
            3 => {
                let _ = fs.truncate(ino, at, NOW);
            }
            4 => {
                let mut buf = vec![0; 9000];
                let _ = fs.read(ino, at, &mut buf);
            }
            5 => {
                let _ = fs.unlink(parent, &old, NOW);
            }
            6 => {
                let _ = fs.rmdir(dir, &name, NOW);
            }
            7 => {
                let _ = fs.rename(parent, &old, dir, &name, NOW);
            }
            8 => {
                let _ = fs.rename(dirs[rng.pick(dirs.len())], &name, dir, "moved", NOW);
            }
            9 => {
                let _ = fs.link(ino, dir, &name, NOW);
            }
            10 => {
                let _ = fs.symlink(dir, &name, &"z".repeat(1 + rng.pick(90)), node(0o777));
            }
            _ => {
                fs.hold(ino);
                let _ = fs.unlink(parent, &old, NOW);
                let _ = fs.write(ino, 0, b"held", NOW);
                fs.forget(ino);
            }
        }
    }
    let _ = fs.statfs();
    let _ = fs.sync();
    let _ = fs.unmount();
}

/// A damaged volume that is mounted without a check must not bring the system
/// down, and must still be repairable afterwards.
#[test]
fn a_damaged_volume_can_be_mounted_and_used() {
    let base = populated();
    let targets = targets(&base);
    let mounted = AtomicU64::new(0);
    let failures = AtomicU64::new(0);
    let next = AtomicU64::new(0);
    let rounds = rounds();
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                loop {
                    let seed = next.fetch_add(1, Ordering::Relaxed);
                    if seed >= rounds || failures.load(Ordering::Relaxed) >= 3 {
                        break;
                    }
                    let mut rng = Rng::new(seed + 7_000_000);
                    let mut img = base.clone();
                    corrupt(&mut img, &targets, &mut rng);
                    let disk = Arc::new(RamDisk::from_vec(img));
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        if let Ok(fs) = Ext2::<TestLock>::mount(disk.clone(), Default::default()) {
                            mounted.fetch_add(1, Ordering::Relaxed);
                            poke(&fs, &mut rng);
                        }
                    }));
                    let why = match result {
                        Err(_) => Err("panic".to_string()),
                        Ok(()) => repair_and_verify(disk.snapshot(), "used-damaged"),
                    };
                    if let Err(why) = why {
                        failures.fetch_add(1, Ordering::Relaxed);
                        let short: String = why.chars().take(2500).collect();
                        eprintln!("seed {seed}: {short}");
                    }
                }
            });
        }
    });
    assert_eq!(failures.load(Ordering::Relaxed), 0);
    // Most kinds of damage do not stop a mount.
    assert!(mounted.load(Ordering::Relaxed) > rounds / 2);
}

/// Number of a block that the bitmap of group 0 has as free, counted from the
/// end of the group.
fn free_block(img: &[u8], skip: usize) -> u32 {
    let map = get32(img, 2 * BS) as usize * BS;
    let blocks = get32(img, 1024 + 4).min(8192 + 1);
    (1..blocks)
        .rev()
        .filter(|&b| img[map + (b as usize - 1) / 8] & (1 << ((b - 1) % 8)) == 0)
        .nth(skip)
        .expect("a free block")
}

/// One bad pointer far out in a directory must not make the repair fill the
/// volume with empty directory blocks.
#[test]
fn a_far_pointer_in_a_directory_does_not_fill_the_volume() {
    let disk = format(10 * MIB, BS as u32);
    let fs = mount(&disk);
    let dir = fs.mkdir(fs.root(), "dir", node(0o755)).unwrap();
    write_file(&fs, dir, "kept", b"kept");
    let free = fs.statfs().unwrap().free_bytes;
    drop(fs);
    let mut img = disk.snapshot();
    // A double indirect block whose only pointer is far into its range.
    let (top, middle, leaf) = (
        free_block(&img, 0),
        free_block(&img, 1),
        free_block(&img, 2),
    );
    put32(&mut img, top as usize * BS + 200 * 4, middle);
    put32(&mut img, middle as usize * BS + 200 * 4, leaf);
    let at = slot(&img, dir as u32);
    put32(&mut img, at + 40 + 13 * 4, top);

    let disk = Arc::new(RamDisk::from_vec(img));
    check(disk.clone(), true).unwrap();
    assert_clean(&disk, "far");
    let fs = mount(&disk);
    assert!(free - fs.statfs().unwrap().free_bytes <= 80 * BS as u64);
    assert_eq!(
        read_all(&fs, lookup_path(&fs, "dir/kept").unwrap()),
        b"kept"
    );
}

#[test]
fn an_inode_bitmap_that_lies_does_not_overwrite_a_file() {
    let disk = format(8 * MIB, BS as u32);
    let fs = mount(&disk);
    let victim = write_file(&fs, fs.root(), "victim", b"precious");
    drop(fs);
    let mut img = disk.snapshot();
    let map = get32(&img, 2 * BS + 4) as usize * BS;
    img[map + (victim as usize - 1) / 8] &= !(1 << ((victim - 1) % 8));

    let disk = Arc::new(RamDisk::from_vec(img));
    let fs = mount(&disk);
    for i in 0..20 {
        let ino = write_file(&fs, fs.root(), &format!("n{i}"), b"new");
        assert_ne!(ino, victim);
    }
    assert_eq!(read_all(&fs, victim), b"precious");
    drop(fs);
    check(disk.clone(), true).unwrap();
    assert_clean(&disk, "bitmap");
}

#[test]
fn a_file_named_lost_and_found_is_replaced_in_one_run() {
    let disk = format(8 * MIB, BS as u32);
    let fs = mount(&disk);
    let root = fs.root();
    fs.rmdir(root, "lost+found", NOW).unwrap();
    let file = write_file(&fs, root, "lost+found", b"a file of the user");
    drop(fs);
    let report = check(disk.clone(), true).unwrap();
    assert_eq!(report.reconnected, 1, "{:?}", report.problems);
    assert_clean(&disk, "lf-file");
    let fs = mount(&disk);
    let lost = fs.lookup(fs.root(), "lost+found").unwrap();
    let back = fs.lookup(lost, &format!("#{file}")).unwrap();
    assert_eq!(read_all(&fs, back), b"a file of the user");
}

#[test]
fn a_new_file_system_leaves_no_old_superblock_behind() {
    let disk = format(40 * MIB, 1024);
    mkfs(disk.clone(), &options(4096)).unwrap();
    let mut img = disk.snapshot();
    img[1024..2048].fill(0);
    // The new volume has one group and so no copy. The copies of the old one
    // must not be taken for it.
    let disk = Arc::new(RamDisk::from_vec(img));
    assert_eq!(check(disk, true).err(), Some(Errno::EINVAL));
}
