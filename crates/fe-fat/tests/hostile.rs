//! Damaged and malicious volumes give errors, never a panic or a hang.

mod common;

use std::sync::Arc;

use common::*;
use fe_abi::Errno;
use fe_fat::{FatType, MountOptions};
use fe_hal::fs::{FileSystem, FileType, Ino};
use fe_hal::mock::RamDisk;

/// A FAT16 volume with clusters of 512 bytes and a few files.
struct Victim {
    disk: Arc<RamDisk>,
    fat: usize,
    first: u32,
    /// Offset of the entry of FILE and of DIR.
    file_entry: usize,
    dir_entry: usize,
    dir_cluster: u32,
}

fn find(data: &[u8], name: &[u8; 11]) -> usize {
    data.windows(11).position(|w| w == name).unwrap()
}

fn victim() -> Victim {
    let disk = formatted(4 * MIB, FatType::Fat16, 1);
    let fs = mount(&disk);
    put(&fs, fs.root(), "FILE", &[0x11; 5 * 512]);
    put(&fs, fs.root(), "OTHER", &[0x22; 512]);
    let dir = fs.mkdir(fs.root(), "DIR", node()).unwrap();
    for i in 0..40 {
        put(&fs, dir, &format!("F{i}"), b"inside");
    }
    drop(fs);
    let data = disk.snapshot();
    let reserved = usize::from(u16::from_le_bytes([data[14], data[15]]));
    let file_entry = find(&data, b"FILE       ");
    let dir_entry = find(&data, b"DIR        ");
    let cluster = |at: usize| u32::from(u16::from_le_bytes([data[at + 26], data[at + 27]]));
    let (first, dir_cluster) = (cluster(file_entry), cluster(dir_entry));
    Victim {
        disk,
        fat: reserved * 512,
        first,
        file_entry,
        dir_entry,
        dir_cluster,
    }
}

impl Victim {
    fn set_link(&self, cluster: u32, value: u16) {
        patch(
            &self.disk,
            self.fat + 2 * cluster as usize,
            &value.to_le_bytes(),
        );
    }

    /// Everything that can be done with a file whose chain is wrong.
    fn abuse_file(&self, what: &str) {
        let disk = copy(&self.disk);
        let fs = mount(&disk);
        let root = fs.root();
        let file = fs.lookup(root, "FILE").unwrap();
        let other = fs.lookup(root, "OTHER").unwrap();
        let mut buf = [0; 5 * 512];
        assert_eq!(fs.read(file, 0, &mut buf), Err(Errno::EIO), "{what}: read");
        assert_eq!(
            fs.write(file, 5 * 512, b"more", NOW),
            Err(Errno::EIO),
            "{what}: append"
        );
        assert!(fs.truncate(file, 4 * 512, NOW).is_err(), "{what}: shrink");
        assert_eq!(fs.truncate(file, 0, NOW), Ok(()), "{what}: empty");
        fs.unlink(root, "FILE", NOW).unwrap();
        fs.sync().unwrap();
        assert_eq!(contents(&fs, other), [0x22; 512], "{what}");
        put(&fs, root, "new", &[0x33; 4096]);
        fs.unmount().unwrap();
    }
}

#[test]
fn a_loop_in_a_chain_is_an_error() {
    let v = victim();
    v.set_link(v.first + 1, v.first as u16);
    v.abuse_file("loop");
    let v = victim();
    v.set_link(v.first + 1, v.first as u16 + 1);
    v.abuse_file("self loop");
}

#[test]
fn links_to_nowhere_are_errors() {
    for (value, what) in [
        (0x0000, "free"),
        (0x0001, "reserved"),
        (0xFFF7, "bad cluster"),
        (0xFFF0, "past the volume"),
        (0x7000, "out of range"),
    ] {
        let v = victim();
        v.set_link(v.first + 1, value);
        v.abuse_file(what);
    }
}

#[test]
fn a_bad_first_cluster_or_size_is_an_error() {
    for cluster in [1u16, 0xFFF0, 0x7000] {
        let v = victim();
        patch(&v.disk, v.file_entry + 26, &cluster.to_le_bytes());
        let fs = mount(&v.disk);
        let file = fs.lookup(fs.root(), "FILE").unwrap();
        assert_eq!(fs.read(file, 0, &mut [0; 16]), Err(Errno::EIO));
        assert_eq!(fs.write(file, 0, b"x", NOW), Err(Errno::EIO));
        fs.unlink(fs.root(), "FILE", NOW).unwrap();
    }
    // The size claims more than the chain holds.
    let v = victim();
    patch(&v.disk, v.file_entry + 28, &u32::MAX.to_le_bytes());
    let fs = mount(&v.disk);
    let file = fs.lookup(fs.root(), "FILE").unwrap();
    assert_eq!(fs.read(file, 0, &mut [0; 512]), Ok(512));
    assert_eq!(fs.read(file, 6 * 512, &mut [0; 512]), Err(Errno::EIO));
    assert_eq!(fs.write(file, 0, b"x", NOW), Err(Errno::EIO));
    fs.truncate(file, 512, NOW).unwrap();
    assert_eq!(contents(&fs, file), [0x11; 512]);
}

#[test]
fn a_damaged_directory_is_an_error() {
    // Its chain loops.
    let v = victim();
    v.set_link(v.dir_cluster, v.dir_cluster as u16);
    let fs = mount(&v.disk);
    let dir = fs.lookup(fs.root(), "DIR").unwrap();
    assert_eq!(fs.lookup(dir, "F1"), Err(Errno::EIO));
    assert_eq!(fs.readdir(dir, 0, &mut |_, _| true), Err(Errno::EIO));
    assert_eq!(fs.stat(dir), Err(Errno::EIO));
    assert_eq!(fs.create(dir, "x", node()), Err(Errno::EIO));
    assert_eq!(fs.rmdir(fs.root(), "DIR", NOW), Err(Errno::EIO));

    // It claims to be the root directory or to start nowhere.
    for cluster in [0u16, 0x7000] {
        let v = victim();
        patch(&v.disk, v.dir_entry + 26, &cluster.to_le_bytes());
        let fs = mount(&v.disk);
        let dir = fs.lookup(fs.root(), "DIR").unwrap();
        assert_eq!(fs.readdir(dir, 0, &mut |_, _| true), Err(Errno::EIO));
        assert_eq!(fs.create(dir, "x", node()), Err(Errno::EIO));
    }
}

#[test]
fn a_directory_inside_itself_cannot_be_entered() {
    let v = victim();
    // F0 in DIR becomes a directory with the clusters of DIR.
    let data = v.disk.snapshot();
    let at = find(&data, b"F0         ");
    patch(&v.disk, at + 11, &[0x10]);
    patch(&v.disk, at + 26, &(v.dir_cluster as u16).to_le_bytes());
    let fs = mount(&v.disk);
    let dir = fs.lookup(fs.root(), "DIR").unwrap();
    let inner = fs.lookup(dir, "F0").unwrap();
    assert_eq!(list(&fs, dir).len(), 40);
    assert_eq!(fs.lookup(inner, "F0"), Err(Errno::EIO));
    assert_eq!(fs.readdir(inner, 0, &mut |_, _| true), Err(Errno::EIO));
    assert_eq!(fs.create(inner, "x", node()), Err(Errno::EIO));
    assert_eq!(fs.rmdir(dir, "F0", NOW), Err(Errno::EIO));
}

#[test]
fn the_fat32_root_directory_cannot_be_taken_over() {
    let disk = formatted(34 * MIB, FatType::Fat32, 1);
    let fs = mount(&disk);
    put(&fs, fs.root(), "FILE", &[1; 512]);
    fs.mkdir(fs.root(), "DIR", node()).unwrap();
    drop(fs);
    let data = disk.snapshot();
    let root_cluster = 2u16;
    for name in [b"FILE       ", b"DIR        "] {
        patch(&disk, find(&data, name) + 26, &root_cluster.to_le_bytes());
    }
    let fs = mount(&disk);
    let root = fs.root();
    let file = fs.lookup(root, "FILE").unwrap();
    assert_eq!(fs.write(file, 0, b"x", NOW), Err(Errno::EIO));
    assert_eq!(fs.rmdir(root, "DIR", NOW), Err(Errno::EIO));
    assert_eq!(fs.rename(root, "DIR", root, "D2", NOW), Err(Errno::EIO));
    fs.unlink(root, "FILE", NOW).unwrap();
    fs.sync().unwrap();
    // The root directory is still there.
    assert_eq!(list(&fs, root).len(), 1);
    drop(fs);

    // A root chain that loops is refused at mount.
    let reserved = usize::from(u16::from_le_bytes([data[14], data[15]]));
    let disk = Arc::new(RamDisk::from_vec(data));
    patch(&disk, reserved * 512 + 8, &2u32.to_le_bytes());
    assert_eq!(
        Fs::mount(disk, MountOptions::default()).err(),
        Some(Errno::EIO)
    );
}

#[test]
fn bad_boot_sectors_are_refused() {
    let v = victim();
    let good = v.disk.snapshot();
    let cases: [(usize, &[u8]); 9] = [
        (11, &[0, 0]),
        (11, &[0, 3]),
        (13, &[0]),
        (13, &[3]),
        (14, &[0, 0]),
        (16, &[0]),
        (19, &[0xFF, 0xFF]),
        (21, &[0x12]),
        (22, &[0xFF, 0xFF]),
    ];
    for (at, bytes) in cases {
        let disk = Arc::new(RamDisk::from_vec(good.clone()));
        patch(&disk, at, bytes);
        assert_eq!(
            Fs::mount(disk, MountOptions::default()).err(),
            Some(Errno::EINVAL),
            "offset {at}: {bytes:?}"
        );
    }
    // A volume cut short.
    let disk = Arc::new(RamDisk::from_vec(good[..good.len() / 2].to_vec()));
    assert_eq!(
        Fs::mount(disk, MountOptions::default()).err(),
        Some(Errno::EINVAL)
    );
    for len in [0, 512] {
        let disk = Arc::new(RamDisk::new(len));
        assert!(Fs::mount(disk, MountOptions::default()).is_err());
    }
}

/// Touches everything that can be reached, with a limit because a damaged
/// tree may lead back into itself.
fn explore(fs: &Fs, dir: Ino, depth: usize, budget: &mut usize, rng: &mut Rng) {
    let mut entries = Vec::new();
    let _ = fs.readdir(dir, 0, &mut |e, _| {
        entries.push(e);
        entries.len() < 80
    });
    for e in entries {
        if *budget == 0 {
            return;
        }
        *budget -= 1;
        let _ = fs.lookup(dir, &e.name);
        let _ = fs.stat(e.ino);
        if e.kind == FileType::Dir {
            if depth < 3 {
                explore(fs, e.ino, depth + 1, budget, rng);
            }
            let _ = fs.create(e.ino, "new file in here.txt", node());
            if rng.below(3) == 0 {
                let _ = fs.rmdir(dir, &e.name, NOW);
            }
        } else {
            let mut buf = [0; 3000];
            let _ = fs.read(e.ino, rng.below(4000) as u64, &mut buf);
            match rng.below(6) {
                0 => {
                    let _ = fs.write(e.ino, rng.below(9000) as u64, &buf[..700], NOW);
                }
                1 => {
                    let _ = fs.truncate(e.ino, rng.below(5000) as u64, NOW);
                }
                2 => {
                    let _ = fs.unlink(dir, &e.name, NOW);
                }
                3 => {
                    let _ = fs.rename(dir, &e.name, dir, "renamed to this name", NOW);
                }
                4 => {
                    let root = fs.root();
                    let _ = fs.rename(dir, &e.name, root, &e.name, NOW);
                }
                _ => {}
            }
        }
    }
}

fn fuzz(fat_type: FatType, mib: usize, rounds: usize, seed: u64) {
    let base = formatted(mib * MIB, fat_type, 1);
    let fs = mount(&base);
    let root = fs.root();
    put(&fs, root, "a file with a long name.txt", &[1; 3000]);
    put(&fs, root, "B.BIN", &[2; 700]);
    let dir = fs
        .mkdir(root, "a directory with a long name", node())
        .unwrap();
    let sub = fs.mkdir(dir, "sub", node()).unwrap();
    for i in 0..20 {
        put(&fs, dir, &format!("numbered file {i}"), &[3; 100]);
        put(&fs, sub, &format!("N{i}"), &[4; 600]);
    }
    drop(fs);
    let good = base.snapshot();
    // Damage goes into the parts that matter: boot sector, tables, directories.
    let used = good
        .chunks(512)
        .enumerate()
        .filter(|(_, c)| c.iter().any(|&b| b != 0))
        .map(|(i, _)| i * 512)
        .collect::<Vec<_>>();
    let mut rng = Rng(seed);
    let mut mounted = 0;
    for _ in 0..rounds {
        let mut data = good.clone();
        for _ in 0..1 + rng.below(12) {
            let at = used[rng.below(used.len())] + rng.below(512);
            // Leave the boot sector alone most of the time, so that it mounts.
            if at < 512 && rng.below(8) != 0 {
                continue;
            }
            match rng.below(4) {
                0 => data[at] ^= 1 << rng.below(8),
                1 => data[at] = rng.next() as u8,
                2 => data[at] = 0xFF,
                _ => {
                    // Copy a piece from elsewhere: plausible but wrong entries.
                    let from = used[rng.below(used.len())];
                    let to = at / 32 * 32;
                    let piece = data[from..from + 32].to_vec();
                    data[to..to + 32].copy_from_slice(&piece);
                }
            }
        }
        let disk = Arc::new(RamDisk::from_vec(data));
        let Ok(fs) = Fs::mount(disk, MountOptions::default()) else {
            continue;
        };
        mounted += 1;
        let mut budget = 200;
        explore(&fs, fs.root(), 0, &mut budget, &mut rng);
        put_if_possible(&fs);
        let _ = fs.statfs();
        let _ = fs.label();
        let _ = fs.sync();
        let _ = fs.unmount();
    }
    assert!(mounted > rounds / 3, "{mounted} of {rounds} mounted");
}

fn put_if_possible(fs: &Fs) {
    for i in 0..30 {
        if let Ok(ino) = fs.create(fs.root(), &format!("fill the root {i}"), node()) {
            let _ = fs.write(ino, 0, &[9; 2000], NOW);
        }
        let _ = fs.mkdir(fs.root(), &format!("dir {i}"), node());
    }
}

#[test]
fn random_damage_on_fat16() {
    fuzz(FatType::Fat16, 3, 1500, 0xFA11);
}

#[test]
fn random_damage_on_fat32() {
    fuzz(FatType::Fat32, 34, 60, 0xFA22);
}
