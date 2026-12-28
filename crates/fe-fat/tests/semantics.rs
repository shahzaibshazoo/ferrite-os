//! The behaviour that the trait and the callers rely on.

mod common;

use std::sync::Arc;

use common::*;
use fe_abi::Errno;
use fe_fat::{Fat, FatType, MkfsOptions, MountOptions};
use fe_hal::BlockDevice;
use fe_hal::fs::{FileSystem, FileType, NewNode, SetAttr};
use fe_hal::mock::{RamDisk, TestLock};

fn small() -> (Arc<RamDisk>, Fs) {
    let disk = formatted(8 * MIB, FatType::Fat16, 2);
    let fs = mount(&disk);
    (disk, fs)
}

#[test]
fn names_are_checked_and_compared_without_case() {
    let (disk, fs) = small();
    let root = fs.root();
    let ino = put(&fs, root, "Read Me.TXT", b"x");
    for other in ["read me.txt", "READ ME.TXT", "Read Me.TXT"] {
        assert_eq!(fs.lookup(root, other), Ok(ino));
        assert_eq!(fs.create(root, other, node()), Err(Errno::EEXIST));
        assert_eq!(fs.mkdir(root, other, node()), Err(Errno::EEXIST));
    }
    // The short alias leads to the same file and cannot be taken.
    assert_eq!(fs.lookup(root, "readme~1.txt"), Ok(ino));
    assert_eq!(fs.create(root, "README~1.TXT", node()), Err(Errno::EEXIST));
    for bad in [
        "a.", "a ", "...", "a:b", "a*", "a?b", "a\"b", "<", ">", "|", "a\\b", "\u{1}",
    ] {
        assert_eq!(fs.create(root, bad, node()), Err(Errno::EINVAL), "{bad:?}");
        assert_eq!(fs.mkdir(root, bad, node()), Err(Errno::EINVAL), "{bad:?}");
        assert_eq!(
            fs.rename(root, "Read Me.TXT", root, bad, NOW),
            Err(Errno::EINVAL),
            "{bad:?}"
        );
        assert_eq!(fs.lookup(root, bad), Err(Errno::ENOENT), "{bad:?}");
    }
    for never in ["", ".", "..", "a/b"] {
        assert_eq!(fs.lookup(root, never), Err(Errno::EINVAL));
        assert_eq!(fs.create(root, never, node()), Err(Errno::EINVAL));
    }
    let long = "n".repeat(255);
    put(&fs, root, &long, b"long");
    assert_eq!(
        fs.create(root, &"n".repeat(256), node()),
        Err(Errno::ENAMETOOLONG)
    );
    assert_eq!(list(&fs, root).len(), 2);
    drop(fs);
    assert_clean(&disk, "names.img");
}

#[test]
fn names_outside_the_basic_plane_use_surrogates() {
    let (disk, fs) = small();
    let name = "clef 𝄞 and face 😀.txt";
    put(&fs, fs.root(), name, b"notes");
    fs.unmount().unwrap();
    // The stored entries hold the surrogate pairs.
    let data = disk.snapshot();
    let pair: Vec<u8> = "𝄞".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    assert!(data.windows(4).any(|w| w == pair));
    assert_clean(&disk, "surrogates.img");
    let fs = mount(&disk);
    let entries = list(&fs, fs.root());
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].0, name);
    let again = fs.lookup(fs.root(), name).unwrap();
    assert_eq!(contents(&fs, again), b"notes");
}

#[test]
fn a_name_too_long_for_utf8_is_listed_by_its_short_name() {
    let (disk, fs) = small();
    put(&fs, fs.root(), "placeholder name.txt", b"x");
    fs.unmount().unwrap();
    drop(fs);
    // 100 characters of 3 bytes each, as another system may write them.
    let image = TempFile::new("longutf8.img", &disk.snapshot());
    let name = "語".repeat(100);
    let source = TempFile::new("longutf8.src", b"payload");
    run_ok(
        mtool("mcopy", &image.0)
            .arg(&source.0)
            .arg(format!("::{name}")),
    );
    let disk = image.load();
    let fs = mount(&disk);
    let names: Vec<String> = list(&fs, fs.root()).into_iter().map(|e| e.0).collect();
    assert_eq!(names.len(), 2);
    assert!(names.iter().all(|n| n.len() <= 255), "{names:?}");
    let short = names.iter().find(|n| *n != "placeholder name.txt").unwrap();
    let ino = fs.lookup(fs.root(), short).unwrap();
    assert_eq!(contents(&fs, ino), b"payload");
    fs.unlink(fs.root(), short, NOW).unwrap();
}

#[test]
fn inode_numbers_stay_through_writes_and_renames() {
    let (disk, fs) = small();
    let root = fs.root();
    let empty = fs.create(root, "empty", node()).unwrap();
    let other = fs.create(root, "other", node()).unwrap();
    assert_ne!(empty, other);
    let dir = fs.mkdir(root, "dir", node()).unwrap();
    let sub = fs.mkdir(dir, "sub", node()).unwrap();
    let file = put(&fs, sub, "file", b"data");

    fs.rename(root, "empty", dir, "now a much longer name.bin", NOW)
        .unwrap();
    assert_eq!(fs.lookup(dir, "now a much longer name.bin"), Ok(empty));
    assert_eq!(fs.write(empty, 0, b"filled", NOW), Ok(6));
    assert_eq!(fs.lookup(dir, "now a much longer name.bin"), Ok(empty));

    fs.rename(root, "dir", root, "Moved directory", NOW)
        .unwrap();
    assert_eq!(fs.lookup(root, "Moved directory"), Ok(dir));
    assert_eq!(fs.lookup(dir, "sub"), Ok(sub));
    assert_eq!(fs.lookup(sub, "file"), Ok(file));
    assert_eq!(contents(&fs, file), b"data");

    // A change of case only.
    fs.rename(root, "other", root, "OTHER", NOW).unwrap();
    assert_eq!(fs.lookup(root, "other"), Ok(other));
    assert!(list(&fs, root).iter().any(|e| e.0 == "OTHER"));
    fs.rename(sub, "file", sub, "File", NOW).unwrap();
    assert_eq!(list(&fs, sub), [("File".into(), file, FileType::File)]);

    // A new file in an old place gets a new number.
    let second = fs.create(root, "empty", node()).unwrap();
    assert!(![empty, other, dir, sub, file].contains(&second));
    drop(fs);
    assert_clean(&disk, "inodes.img");
}

#[test]
fn rename_replaces_and_refuses_as_posix_does() {
    let (disk, fs) = small();
    let root = fs.root();
    let a = put(&fs, root, "new contents.tmp", &[7; 5000]);
    let b = put(&fs, root, "Settings.conf", &[1; 9000]);
    let free = fs.statfs().unwrap().free_bytes;
    fs.rename(root, "new contents.tmp", root, "settings.CONF", NOW)
        .unwrap();
    // The number of the source now answers to the name, which keeps its spelling.
    assert_eq!(fs.lookup(root, "settings.conf"), Ok(a));
    assert_eq!(
        list(&fs, root),
        [("Settings.conf".into(), a, FileType::File)]
    );
    assert_eq!(contents(&fs, a), [7; 5000]);
    assert_eq!(fs.stat(b), Err(Errno::ENOENT));
    fs.sync().unwrap();
    assert!(fs.statfs().unwrap().free_bytes >= free + 9000);

    let dir = fs.mkdir(root, "dir", node()).unwrap();
    let inner = fs.mkdir(dir, "inner", node()).unwrap();
    fs.mkdir(root, "empty", node()).unwrap();
    assert_eq!(
        fs.rename(root, "Settings.conf", root, "dir", NOW),
        Err(Errno::EISDIR)
    );
    assert_eq!(
        fs.rename(root, "dir", root, "Settings.conf", NOW),
        Err(Errno::ENOTDIR)
    );
    assert_eq!(
        fs.rename(root, "empty", root, "dir", NOW),
        Err(Errno::ENOTEMPTY)
    );
    assert_eq!(fs.rename(root, "dir", inner, "x", NOW), Err(Errno::EINVAL));
    assert_eq!(fs.rename(root, "dir", dir, "x", NOW), Err(Errno::EINVAL));
    assert_eq!(
        fs.rename(root, "nothing", root, "x", NOW),
        Err(Errno::ENOENT)
    );
    fs.rename(root, "dir", root, "empty", NOW).unwrap();
    assert_eq!(fs.lookup(root, "empty"), Ok(dir));
    assert_eq!(fs.lookup(dir, "inner"), Ok(inner));
    assert_eq!(fs.lookup(root, "dir"), Err(Errno::ENOENT));
    drop(fs);
    assert_clean(&disk, "rename.img");
}

#[test]
fn a_deleted_file_lives_until_the_last_forget() {
    let (disk, fs) = small();
    let root = fs.root();
    let data = Rng(1).bytes(100_000);
    let ino = put(&fs, root, "open.bin", &data);
    fs.hold(ino);
    fs.hold(ino);
    fs.unlink(root, "open.bin", NOW).unwrap();
    assert_eq!(fs.lookup(root, "open.bin"), Err(Errno::ENOENT));
    assert_eq!(fs.stat(ino).unwrap().nlink, 0);
    // Its clusters are not handed to others.
    let free = fs.statfs().unwrap().free_bytes;
    put(&fs, root, "open.bin", &[0xAA; 50_000]);
    assert_eq!(contents(&fs, ino), data);
    assert_eq!(fs.write(ino, 100_000, &[9; 100], NOW), Ok(100));
    assert_eq!(fs.stat(ino).unwrap().size, 100_100);
    fs.forget(ino);
    assert_eq!(fs.stat(ino).unwrap().size, 100_100);
    fs.forget(ino);
    assert_eq!(fs.stat(ino), Err(Errno::ENOENT));
    fs.sync().unwrap();
    assert!(fs.statfs().unwrap().free_bytes > free + 40_000);

    let dir = fs.mkdir(root, "gone", node()).unwrap();
    fs.hold(dir);
    fs.rmdir(root, "gone", NOW).unwrap();
    assert!(list(&fs, dir).is_empty());
    assert_eq!(fs.lookup(dir, "x"), Err(Errno::ENOENT));
    assert_eq!(fs.create(dir, "x", node()), Err(Errno::ENOENT));

    // Still held at unmount: freed then.
    let held = put(&fs, root, "held", &[1; 20_000]);
    fs.hold(held);
    fs.unlink(root, "held", NOW).unwrap();
    fs.unmount().unwrap();
    let report = check(&disk.snapshot());
    assert_eq!(report.lost, 0, "{report:?}");
    assert_clean(&disk, "orphans.img");
}

#[test]
fn time_stamps_have_two_second_resolution() {
    let disk = formatted(8 * MIB, FatType::Fat16, 2);
    let options = MountOptions {
        utc_offset_minutes: 300,
        uid: 1000,
        gid: 100,
        file_mode: 0o640,
        dir_mode: 0o750,
        ..MountOptions::default()
    };
    let fs = Fs::mount(disk.clone(), options).unwrap();
    let root = fs.root();
    let at = |t: i64| NewNode { now: t, ..node() };
    let ino = fs.create(root, "t", at(NOW + 3 * SECOND)).unwrap();
    let stat = fs.stat(ino).unwrap();
    assert_eq!(stat.mtime, NOW + 2 * SECOND);
    assert_eq!(stat.ctime, stat.mtime);
    // Only the date of the last access is kept, in local time.
    assert_eq!(stat.atime % (3600 * SECOND), 0);
    assert_eq!((stat.uid, stat.gid, stat.mode), (1000, 100, 0o640));
    assert_eq!(stat.nlink, 1);
    fs.write(ino, 0, b"1", NOW + 101 * SECOND).unwrap();
    assert_eq!(fs.stat(ino).unwrap().mtime, NOW + 100 * SECOND);
    fs.set_attr(
        ino,
        SetAttr {
            mtime: Some(NOW - 500 * SECOND),
            ..SetAttr::default()
        },
        NOW,
    )
    .unwrap();
    fs.unmount().unwrap();
    drop(fs);
    let fs = Fs::mount(disk.clone(), options).unwrap();
    let ino = fs.lookup(fs.root(), "t").unwrap();
    assert_eq!(fs.stat(ino).unwrap().mtime, NOW - 500 * SECOND);
    let dir = fs.mkdir(fs.root(), "d", at(NOW + 8 * SECOND)).unwrap();
    assert_eq!(fs.stat(dir).unwrap().mode, 0o750);
    assert_eq!(fs.stat(dir).unwrap().mtime, NOW + 8 * SECOND);
    // New names change the time of their directory.
    fs.create(dir, "f", at(NOW + 20 * SECOND)).unwrap();
    assert_eq!(fs.stat(dir).unwrap().mtime, NOW + 20 * SECOND);
}

#[test]
fn the_read_only_attribute_shows_in_the_mode() {
    let (disk, fs) = small();
    let root = fs.root();
    let locked = fs
        .create(
            root,
            "locked",
            NewNode {
                mode: 0o444,
                ..node()
            },
        )
        .unwrap();
    assert_eq!(fs.stat(locked).unwrap().mode, 0o444);
    let chmod = |ino, mode| {
        fs.set_attr(
            ino,
            SetAttr {
                mode: Some(mode),
                ..SetAttr::default()
            },
            NOW,
        )
    };
    chmod(locked, 0o600).unwrap();
    assert_eq!(fs.stat(locked).unwrap().mode, 0o644);
    chmod(locked, 0o400).unwrap();
    let other_owner = SetAttr {
        uid: Some(5),
        ..SetAttr::default()
    };
    assert_eq!(fs.set_attr(locked, other_owner, NOW), Err(Errno::EPERM));
    fs.unmount().unwrap();
    // The attribute byte of the entry on disk.
    let data = disk.snapshot();
    let at = data.windows(11).position(|w| w == b"LOCKED     ").unwrap();
    assert_eq!(data[at + 11] & 0x01, 0x01);
    drop(fs);
    let fs = mount(&disk);
    let locked = fs.lookup(fs.root(), "locked").unwrap();
    assert_eq!(fs.stat(locked).unwrap().mode, 0o444);
}

#[test]
fn directories_refuse_what_they_should() {
    let (_disk, fs) = small();
    let root = fs.root();
    let dir = fs.mkdir(root, "d", node()).unwrap();
    let file = put(&fs, dir, "f", b"abc");
    assert_eq!(fs.rmdir(root, "d", NOW), Err(Errno::ENOTEMPTY));
    assert_eq!(fs.unlink(root, "d", NOW), Err(Errno::EISDIR));
    assert_eq!(fs.rmdir(dir, "f", NOW), Err(Errno::ENOTDIR));
    assert_eq!(fs.lookup(file, "x"), Err(Errno::ENOTDIR));
    assert_eq!(fs.create(file, "x", node()), Err(Errno::ENOTDIR));
    assert_eq!(fs.read(dir, 0, &mut [0; 4]), Err(Errno::EISDIR));
    assert_eq!(fs.write(dir, 0, b"x", NOW), Err(Errno::EISDIR));
    assert_eq!(fs.truncate(dir, 0, NOW), Err(Errno::EISDIR));
    assert_eq!(fs.lookup(dir, "missing"), Err(Errno::ENOENT));
    assert_eq!(fs.unlink(dir, "missing", NOW), Err(Errno::ENOENT));
    assert_eq!(fs.stat(9999), Err(Errno::ENOENT));
    assert_eq!(fs.symlink(root, "l", "d", node()), Err(Errno::EOPNOTSUPP));
    assert_eq!(fs.link(file, root, "l", NOW), Err(Errno::EOPNOTSUPP));
    assert_eq!(fs.read(file, 3, &mut [0; 4]), Ok(0));
    assert_eq!(fs.read(file, 1, &mut [0; 4]), Ok(2));
}

#[test]
fn listing_continues_from_a_cookie_while_names_change() {
    let (disk, fs) = small();
    let root = fs.root();
    let dir = fs.mkdir(root, "many", node()).unwrap();
    // Enough to grow over several clusters.
    for i in 0..200 {
        fs.create(dir, &format!("file number {i:03}.txt"), node())
            .unwrap();
    }
    let mut cookie = 0;
    let mut seen = Vec::new();
    fs.readdir(dir, cookie, &mut |e, next| {
        seen.push(e.name);
        cookie = next;
        seen.len() < 70
    })
    .unwrap();
    // Remove names before and after the cursor and add new ones.
    for i in (0..200).filter(|i| i % 3 == 0) {
        fs.unlink(dir, &format!("file number {i:03}.txt"), NOW)
            .unwrap();
    }
    fs.create(dir, "new", node()).unwrap();
    // The callback may use the file system again.
    fs.readdir(dir, cookie, &mut |e, _| {
        assert!(fs.stat(e.ino).is_ok());
        seen.push(e.name);
        true
    })
    .unwrap();
    for i in (0..200).filter(|i| i % 3 != 0) {
        let name = format!("file number {i:03}.txt");
        assert_eq!(seen.iter().filter(|n| **n == name).count(), 1, "{name}");
    }
    assert_eq!(fs.stat(dir).unwrap().size % 1024, 0);
    assert!(fs.stat(dir).unwrap().size >= 200 * 96);
    drop(fs);
    assert_clean(&disk, "listing.img");
}

#[test]
fn a_full_volume_gives_enospc_and_keeps_working() {
    for fat_type in [FatType::Fat16, FatType::Fat32] {
        let disk = formatted(
            if fat_type == FatType::Fat32 {
                34 * MIB
            } else {
                4 * MIB
            },
            fat_type,
            1,
        );
        let fs = mount(&disk);
        let root = fs.root();
        let free = fs.statfs().unwrap().free_bytes;
        let file = fs.create(root, "big", node()).unwrap();
        let chunk = vec![0x5A; MIB];
        let mut size = 0;
        let error = loop {
            match fs.write(file, size, &chunk, NOW) {
                Ok(n) => size += n as u64,
                Err(e) => break e,
            }
        };
        assert_eq!(error, Errno::ENOSPC);
        assert_eq!(size, free, "every free byte can be used");
        assert_eq!(fs.statfs().unwrap().free_bytes, 0);
        assert_eq!(fs.truncate(file, size + 1, NOW), Err(Errno::ENOSPC));
        assert_eq!(fs.stat(file).unwrap().size, size);
        let second = fs.create(root, "second", node()).unwrap();
        assert_eq!(fs.write(second, 0, b"x", NOW), Err(Errno::ENOSPC));
        assert_eq!(fs.write(second, 1 << 30, b"x", NOW), Err(Errno::ENOSPC));
        assert_eq!(fs.mkdir(root, "d", node()), Err(Errno::ENOSPC));
        // Space freed but not yet committed can be taken at once.
        fs.truncate(file, size - 4096, NOW).unwrap();
        assert_eq!(fs.write(second, 0, &[1; 4096], NOW), Ok(4096));
        fs.unlink(root, "big", NOW).unwrap();
        assert_eq!(fs.statfs().unwrap().free_bytes, free - 4096);
        drop(fs);
        let report = check(&disk.snapshot());
        assert_eq!(report.lost, 0, "{report:?}");
        assert_clean(&disk, &format!("full-{fat_type:?}.img"));
    }
}

#[test]
fn the_fixed_root_of_fat16_fills_up() {
    let (disk, fs) = small();
    let root = fs.root();
    let mut made = 0;
    let error = loop {
        match fs.create(root, &format!("F{made}"), node()) {
            Ok(_) => made += 1,
            Err(e) => break e,
        }
    };
    // 512 entries, one of them the label.
    assert_eq!((error, made), (Errno::ENOSPC, 511));
    fs.unlink(root, "F100", NOW).unwrap();
    fs.create(root, "again", node()).unwrap();
    drop(fs);
    assert_clean(&disk, "fullroot.img");
}

#[test]
fn file_size_ends_at_4_gib() {
    let (_disk, fs) = small();
    let file = fs.create(fs.root(), "f", node()).unwrap();
    let limit = u64::from(u32::MAX);
    assert_eq!(fs.write(file, limit, b"x", NOW), Err(Errno::EFBIG));
    assert_eq!(fs.write(file, u64::MAX, b"x", NOW), Err(Errno::EFBIG));
    assert_eq!(fs.truncate(file, limit + 1, NOW), Err(Errno::EFBIG));
    assert_eq!(fs.write(file, limit - 1, b"xy", NOW), Err(Errno::ENOSPC));
    assert_eq!(fs.stat(file).unwrap().size, 0);
}

fn boot_state(disk: &RamDisk) -> (u8, u32) {
    let data = disk.snapshot();
    // FAT32: the state byte of the boot sector and the second table entry.
    let reserved = usize::from(u16::from_le_bytes([data[14], data[15]]));
    let at = reserved * 512 + 4;
    (
        data[65],
        u32::from_le_bytes(data[at..at + 4].try_into().unwrap()),
    )
}

#[test]
fn the_volume_is_marked_while_mounted_for_writing() {
    let disk = formatted(34 * MIB, FatType::Fat32, 1);
    assert_eq!(boot_state(&disk), (0, 0x0FFF_FFFF));
    let fs = mount(&disk);
    assert!(fs.was_clean());
    assert_eq!(boot_state(&disk), (1, 0x07FF_FFFF));
    put(&fs, fs.root(), "f", b"data");
    fs.sync().unwrap();
    assert_eq!(boot_state(&disk).0, 1);

    // The image as a power cut leaves it: marked, nothing else wrong.
    let crashed = copy(&disk);
    let image = TempFile::new("dirty.img", &crashed.snapshot());
    let (code, text) = fsck(&image.0);
    assert!(code == 1 && text.contains("Dirty bit is set"), "{text}");
    assert!(!text.contains("differences"), "{text}");

    fs.unmount().unwrap();
    assert!(fs.read_only());
    assert_eq!(fs.create(fs.root(), "x", node()), Err(Errno::EROFS));
    assert_eq!(boot_state(&disk), (0, 0x0FFF_FFFF));
    assert_clean(&disk, "clean.img");

    // A volume that was not clean stays marked until it is checked.
    let fs = mount(&crashed);
    assert!(!fs.was_clean());
    fs.unmount().unwrap();
    drop(fs);
    assert_eq!(boot_state(&crashed).0, 1);
}

#[test]
fn a_wrong_free_count_in_fsinfo_does_not_turn_writes_down() {
    let disk = formatted(34 * MIB, FatType::Fat32, 1);
    // Another system left nonsense behind: no free cluster at all.
    patch(&disk, 512 + 488, &0u32.to_le_bytes());
    let fs = mount(&disk);
    assert_eq!(fs.statfs().unwrap().free_bytes, 0);
    let file = fs.create(fs.root(), "f", node()).unwrap();
    assert_eq!(fs.write(file, 0, &[1; 5000], NOW), Ok(5000));
    assert!(fs.statfs().unwrap().free_bytes > 30 * MIB as u64);
    fs.unmount().unwrap();
    assert_clean(&disk, "fsinfo.img");
}

#[test]
fn a_read_only_mount_writes_nothing() {
    let (disk, fs) = small();
    put(&fs, fs.root(), "f", b"data");
    drop(fs);
    let before = writes(&disk);
    let options = MountOptions {
        read_only: true,
        ..MountOptions::default()
    };
    let fs = Fs::mount(disk.clone(), options).unwrap();
    let root = fs.root();
    let f = fs.lookup(root, "f").unwrap();
    assert!(fs.read_only());
    assert_eq!(fs.statfs().unwrap().flags, 1);
    assert_eq!(contents(&fs, f), b"data");
    assert_eq!(fs.write(f, 0, b"x", NOW), Err(Errno::EROFS));
    assert_eq!(fs.truncate(f, 0, NOW), Err(Errno::EROFS));
    assert_eq!(fs.create(root, "g", node()), Err(Errno::EROFS));
    assert_eq!(fs.unlink(root, "f", NOW), Err(Errno::EROFS));
    assert_eq!(fs.rename(root, "f", root, "g", NOW), Err(Errno::EROFS));
    assert_eq!(fs.set_attr(f, SetAttr::default(), NOW), Err(Errno::EROFS));
    fs.sync().unwrap();
    drop(fs);
    assert_eq!(writes(&disk), before);
}

#[test]
fn a_failing_device_stops_all_writing() {
    let (disk, fs) = small();
    let root = fs.root();
    let f = put(&fs, root, "f", b"data");
    fail_after(&disk, 0);
    assert_eq!(fs.write(f, 0, b"x", NOW), Err(Errno::EIO));
    fail_after(&disk, u64::MAX);
    assert_eq!(fs.write(f, 0, b"x", NOW), Err(Errno::EROFS));
    assert_eq!(fs.create(root, "g", node()), Err(Errno::EROFS));
    assert_eq!(fs.sync(), Err(Errno::EIO));
    assert!(fs.read_only());
    assert_eq!(contents(&fs, f), b"data");
    assert_eq!(fs.unmount(), Err(Errno::EIO));
}

#[test]
fn a_long_file_is_written_in_one_piece_and_read_with_few_requests() {
    let disk = formatted(48 * MIB, FatType::Fat32, 1);
    let fs = mount(&disk);
    let data = Rng(3).bytes(8 * MIB);
    let start = writes(&disk);
    let ino = fs.create(fs.root(), "big.bin", node()).unwrap();
    for (i, chunk) in data.chunks(64 * 1024).enumerate() {
        fs.write(ino, (i * 64 * 1024) as u64, chunk, NOW).unwrap();
    }
    // One request per chunk, a few for the table.
    let used = writes(&disk) - start;
    assert!(used < 200, "{used} writes");
    fs.sync().unwrap();
    let before = disk.reads.load(std::sync::atomic::Ordering::Relaxed);
    let mut back = vec![0; data.len()];
    assert_eq!(fs.read(ino, 0, &mut back), Ok(data.len()));
    assert!(back == data);
    let reads = disk.reads.load(std::sync::atomic::Ordering::Relaxed) - before;
    assert!(reads < 16, "{reads} reads");
    // Contiguous: one entry after the other in the table.
    let image = disk.snapshot();
    let reserved = usize::from(u16::from_le_bytes([image[14], image[15]]));
    let entry =
        |c: usize| u32::from_le_bytes(image[reserved * 512 + 4 * c..][..4].try_into().unwrap());
    let clusters = data.len() / 512;
    assert!((3..3 + clusters - 1).all(|c| entry(c) == c as u32 + 1));
}

#[test]
fn label_and_serial_number_come_back() {
    let (_disk, fs) = small();
    assert_eq!(fs.label(), "FERRITE");
    assert_eq!(fs.volume_id(), 0x1234_5678);
    assert_eq!(fs.fat_type(), FatType::Fat16);
    let stat = fs.statfs().unwrap();
    assert_eq!(&stat.fs_type[..4], b"fat\0");
    assert_eq!(stat.block_size, 1024);
    assert!(stat.free_bytes <= stat.total_bytes && stat.total_bytes > 7 * MIB as u64);
}

#[test]
fn mkfs_makes_volumes_that_pass_the_check() {
    let cases = [
        (3, None, FatType::Fat16),
        (16, None, FatType::Fat16),
        (63, None, FatType::Fat16),
        (64, None, FatType::Fat32),
        (260, None, FatType::Fat32),
        (600, None, FatType::Fat32),
        (40, Some(FatType::Fat32), FatType::Fat32),
    ];
    for (mib, ask, want) in cases {
        // A sparse file, only the written parts take space.
        let path = tmp(&format!("mkfs-{mib}.img"));
        let file = FileDisk::create(&path, mib * MIB as u64);
        let options = MkfsOptions {
            label: "Boot Disk",
            volume_id: 7,
            fat_type: ask,
            sectors_per_cluster: None,
            hidden_sectors: 8192,
        };
        let dev = Arc::new(file);
        assert_eq!(fe_fat::mkfs(dev.clone(), &options), Ok(want), "{mib} MiB");
        let (code, text) = fsck(&path);
        assert!(code == 0 && text.lines().count() <= 2, "{mib} MiB: {text}");
        let fs = Fat::<TestLock>::mount(dev.clone(), MountOptions::default()).unwrap();
        assert_eq!(fs.fat_type(), want);
        assert_eq!(fs.label(), "BOOT DISK");
        put(&fs, fs.root(), "kernel8.img", &[1; 100_000]);
        fs.unmount().unwrap();
        let (code, text) = fsck(&path);
        assert!(code == 0 && text.lines().count() <= 2, "{mib} MiB: {text}");
        let mdir = run_ok(&mut mtool("mdir", &path));
        assert!(
            mdir.contains("BOOT DISK") && mdir.contains("kernel8"),
            "{mdir}"
        );
        std::fs::remove_file(&path).unwrap();
    }
}

#[test]
fn mkfs_refuses_what_it_cannot_do() {
    let disk: Arc<RamDisk> = Arc::new(RamDisk::new(8 * MIB));
    let ok = MkfsOptions::default();
    let cases = [
        MkfsOptions {
            label: "a label too long",
            ..ok
        },
        MkfsOptions { label: "a.b", ..ok },
        MkfsOptions {
            fat_type: Some(FatType::Fat32),
            ..ok
        },
        MkfsOptions {
            sectors_per_cluster: Some(3),
            ..ok
        },
    ];
    for options in cases {
        assert_eq!(
            fe_fat::mkfs(disk.clone(), &options),
            Err(Errno::EINVAL),
            "{options:?}"
        );
    }
    let twelve = MkfsOptions {
        fat_type: Some(FatType::Fat12),
        ..ok
    };
    assert_eq!(fe_fat::mkfs(disk, &twelve), Err(Errno::EOPNOTSUPP));
    let tiny = Arc::new(RamDisk::new(MIB));
    assert_eq!(fe_fat::mkfs(tiny, &ok), Err(Errno::EINVAL));
}

/// A device in a sparse file, for volumes too large to keep in memory.
struct FileDisk {
    file: std::fs::File,
    blocks: u64,
}

impl FileDisk {
    fn create(path: &std::path::Path, bytes: u64) -> FileDisk {
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)
            .unwrap();
        file.set_len(bytes).unwrap();
        FileDisk {
            file,
            blocks: bytes / 512,
        }
    }
}

impl BlockDevice for FileDisk {
    fn block_count(&self) -> u64 {
        self.blocks
    }
    fn read_blocks(&self, lba: u64, buf: &mut [u8]) -> Result<(), fe_hal::BlockError> {
        use std::os::unix::fs::FileExt;
        self.file
            .read_exact_at(buf, lba * 512)
            .map_err(|_| fe_hal::BlockError::Io)
    }
    fn write_blocks(&self, lba: u64, buf: &[u8]) -> Result<(), fe_hal::BlockError> {
        use std::os::unix::fs::FileExt;
        self.file
            .write_all_at(buf, lba * 512)
            .map_err(|_| fe_hal::BlockError::Io)
    }
    fn flush(&self) -> Result<(), fe_hal::BlockError> {
        Ok(())
    }
}

/// The same memory seen as a device of 4 KiB blocks, optionally protected.
struct Big {
    disk: Arc<RamDisk>,
    read_only: bool,
}

impl BlockDevice for Big {
    fn block_size(&self) -> usize {
        4096
    }
    fn block_count(&self) -> u64 {
        self.disk.block_count() / 8
    }
    fn read_blocks(&self, lba: u64, buf: &mut [u8]) -> Result<(), fe_hal::BlockError> {
        assert_eq!(buf.len() % 4096, 0);
        self.disk.read_blocks(lba * 8, buf)
    }
    fn write_blocks(&self, lba: u64, buf: &[u8]) -> Result<(), fe_hal::BlockError> {
        assert_eq!(buf.len() % 4096, 0);
        assert!(!self.read_only);
        self.disk.write_blocks(lba * 8, buf)
    }
    fn flush(&self) -> Result<(), fe_hal::BlockError> {
        self.disk.flush()
    }
    fn read_only(&self) -> bool {
        self.read_only
    }
}

#[test]
fn devices_with_4k_blocks_work_with_both_sector_sizes() {
    // Sectors of 512 bytes on 4 KiB blocks, and volumes made for 4 KiB.
    let small_sectors = formatted(8 * MIB, FatType::Fat16, 2);
    let large_sectors = Arc::new(RamDisk::new(24 * MIB));
    let protected = |disk: &Arc<RamDisk>| Big {
        disk: disk.clone(),
        read_only: false,
    };
    fe_fat::mkfs(Arc::new(protected(&large_sectors)), &MkfsOptions::default()).unwrap();
    for disk in [small_sectors, large_sectors] {
        let data = Rng(9).bytes(70_000);
        let fs = Fs::mount(Arc::new(protected(&disk)), MountOptions::default()).unwrap();
        let dir = fs.mkdir(fs.root(), "dir", node()).unwrap();
        let file = put(&fs, dir, "file", &data);
        fs.write(file, 1234, &[5; 100], NOW).unwrap();
        drop(fs);
        assert_clean(&disk, "big-blocks.img");
        let dev = Big {
            disk: disk.clone(),
            read_only: true,
        };
        let fs = Fs::mount(Arc::new(dev), MountOptions::default()).unwrap();
        assert!(fs.read_only());
        let file = path(&fs, "dir/file").unwrap();
        let mut want = data.clone();
        want[1234..1334].fill(5);
        assert_eq!(contents(&fs, file), want);
    }
}

#[test]
fn partition_tables_count_in_blocks_of_the_device() {
    let disk = Arc::new(RamDisk::new(32 * MIB));
    let dev = Big {
        disk: disk.clone(),
        read_only: false,
    };
    let part = fe_fat::MbrPartition {
        bootable: true,
        kind: fe_fat::mbr_type::FAT32_LBA,
        start: 1024,
        blocks: 7000,
    };
    fe_fat::write_mbr(&dev, &[part], None).unwrap();
    let table = fe_fat::read_table(&dev).unwrap();
    assert_eq!(table.entries[0].start, 1024);
    assert_eq!(table.entries[0].blocks, 7000);
    assert_eq!(
        fe_fat::detect(&dev, 1024, 7000),
        Ok(fe_fat::Content::Unknown)
    );
}

#[test]
fn a_volume_without_mirroring_uses_its_active_table() {
    let disk = formatted(34 * MIB, FatType::Fat32, 1);
    // Extended flags: no mirroring, the second table is the active one.
    patch(&disk, 40, &[0x81, 0]);
    let data = disk.snapshot();
    let reserved = usize::from(u16::from_le_bytes([data[14], data[15]])) * 512;
    let size = u32::from_le_bytes(data[36..40].try_into().unwrap()) as usize * 512;
    let first = data[reserved..reserved + size].to_vec();
    let fs = mount(&disk);
    let contents_in = Rng(4).bytes(10_000);
    put(&fs, fs.root(), "f", &contents_in);
    drop(fs);
    let data = disk.snapshot();
    assert_eq!(data[reserved..reserved + size], first[..]);
    assert_ne!(data[reserved + size..reserved + 2 * size], first[..]);
    let fs = mount(&disk);
    let f = fs.lookup(fs.root(), "f").unwrap();
    assert_eq!(contents(&fs, f), contents_in);
}
