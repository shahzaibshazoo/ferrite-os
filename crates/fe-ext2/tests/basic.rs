//! Behaviour of single operations.

mod common;

use std::sync::Arc;

use common::*;
use fe_abi::Errno;
use fe_ext2::{Ext2, MountOptions, check, mkfs};
use fe_hal::fs::{FileSystem, FileType, SetAttr};
use fe_hal::mock::{RamDisk, TestLock};
use fe_hal::{BlockDevice, BlockError};

#[test]
fn a_new_volume_is_clean_and_empty() {
    for bs in [1024, 2048, 4096] {
        for inode_size in [128, 256] {
            let disk = Arc::new(RamDisk::new(40 * MIB));
            let mut o = options(bs);
            o.inode_size = inode_size;
            mkfs(disk.clone(), &o).unwrap();
            assert_clean(&disk, "new");
            let fs = mount(&disk);
            assert!(fs.was_clean());
            assert!(!fs.read_only());
            assert_eq!(fs.label(), "data");
            assert_eq!(fs.uuid()[0..6], [0x5A; 6]);
            let names: Vec<_> = list(&fs, fs.root()).into_iter().map(|e| e.name).collect();
            assert_eq!(names, ["lost+found"]);
            let s = fs.statfs().unwrap();
            assert_eq!(s.block_size, bs);
            assert!(s.free_bytes > 30 * MIB as u64 && s.free_bytes < s.total_bytes);
            assert_eq!(&s.fs_type[..5], b"ext2\0");
        }
    }
}

#[test]
fn mkfs_refuses_what_cannot_work() {
    let small = Arc::new(RamDisk::new(40 * 1024));
    assert_eq!(mkfs(small, &options(4096)), Err(Errno::ENOSPC));
    let disk = Arc::new(RamDisk::new(MIB));
    for bad in [512, 8192, 3000] {
        assert_eq!(mkfs(disk.clone(), &options(bad)), Err(Errno::EINVAL));
    }
    let mut o = options(1024);
    o.label = "a label that is far too long".into();
    assert_eq!(mkfs(disk.clone(), &o), Err(Errno::EINVAL));
    // Odd sizes, including a tail too small to be a group.
    for blocks in [200, 8193, 8194, 8250, 8500, 16385 + 20, 20000] {
        let disk = Arc::new(RamDisk::new(blocks * 1024));
        mkfs(disk.clone(), &options(1024)).unwrap();
        assert_clean(&disk, "odd");
    }
}

#[test]
fn names_and_error_codes() {
    let disk = format(8 * MIB, 1024);
    let fs = mount(&disk);
    let root = fs.root();
    let file = write_file(&fs, root, "file", b"hello");
    let dir = fs.mkdir(root, "dir", node(0o750)).unwrap();
    write_file(&fs, dir, "inner", b"");

    assert_eq!(fs.lookup(root, "file"), Ok(file));
    assert_eq!(fs.lookup(root, "nothing"), Err(Errno::ENOENT));
    assert_eq!(fs.lookup(file, "x"), Err(Errno::ENOTDIR));
    assert_eq!(fs.lookup(9999999, "x"), Err(Errno::ENOENT));
    assert_eq!(fs.stat(5), Err(Errno::ENOENT));
    assert_eq!(fs.stat(0), Err(Errno::ENOENT));
    assert_eq!(fs.stat(u64::MAX), Err(Errno::ENOENT));
    assert_eq!(fs.create(root, "file", node(0o644)), Err(Errno::EEXIST));
    assert_eq!(fs.mkdir(root, "dir", node(0o755)), Err(Errno::EEXIST));
    for bad in ["", ".", "..", "a/b", "a\0b"] {
        assert_eq!(fs.create(root, bad, node(0o644)), Err(Errno::EINVAL));
    }
    let long = "n".repeat(256);
    assert_eq!(
        fs.create(root, &long, node(0o644)),
        Err(Errno::ENAMETOOLONG)
    );
    let exact = "é".repeat(127) + "x";
    write_file(&fs, root, &exact, b"long name");
    assert!(fs.lookup(root, &exact).is_ok());

    assert_eq!(fs.unlink(root, "dir", NOW), Err(Errno::EISDIR));
    assert_eq!(fs.rmdir(root, "file", NOW), Err(Errno::ENOTDIR));
    assert_eq!(fs.rmdir(root, "dir", NOW), Err(Errno::ENOTEMPTY));
    assert_eq!(fs.unlink(root, "nothing", NOW), Err(Errno::ENOENT));
    assert_eq!(fs.read(dir, 0, &mut [0; 4]), Err(Errno::EISDIR));
    assert_eq!(fs.write(dir, 0, b"x", NOW), Err(Errno::EISDIR));
    assert_eq!(fs.truncate(dir, 0, NOW), Err(Errno::EISDIR));
    assert_eq!(fs.readlink(file), Err(Errno::EINVAL));
    assert_eq!(fs.link(dir, root, "d2", NOW), Err(Errno::EPERM));
    assert_eq!(fs.readdir(file, 0, &mut |_, _| true), Err(Errno::ENOTDIR));
    assert_eq!(fs.write(file, u64::MAX - 1, b"ab", NOW), Err(Errno::EFBIG));
    assert_eq!(fs.truncate(file, u64::MAX, NOW), Err(Errno::EFBIG));
    assert_eq!(
        fs.rename(root, "nothing", root, "x", NOW),
        Err(Errno::ENOENT)
    );
    assert_eq!(fs.rename(root, "dir", dir, "x", NOW), Err(Errno::EINVAL));
    assert_eq!(
        fs.rename(root, "file", root, "dir", NOW),
        Err(Errno::EISDIR)
    );
    assert_eq!(
        fs.rename(root, "dir", root, "file", NOW),
        Err(Errno::ENOTDIR)
    );
    fs.mkdir(root, "other", node(0o755)).unwrap();
    assert_eq!(
        fs.rename(root, "other", root, "dir", NOW),
        Err(Errno::ENOTEMPTY)
    );
    fs.sync().unwrap();
    drop(fs);
    assert_clean(&disk, "errors");
}

#[test]
fn attributes_and_times() {
    for inode_size in [128u16, 256] {
        let disk = Arc::new(RamDisk::new(4 * MIB));
        let mut o = options(1024);
        o.inode_size = inode_size;
        mkfs(disk.clone(), &o).unwrap();
        let fs = mount(&disk);
        let f = write_file(&fs, fs.root(), "f", b"abc");
        let s = fs.stat(f).unwrap();
        assert_eq!(
            (s.kind, s.mode, s.uid, s.gid, s.nlink, s.size),
            (FileType::File, 0o644, 1000, 100, 1, 3)
        );
        assert_eq!(s.allocated, 1024);
        assert_eq!(s.ino, f);
        let exact = |t: i64| {
            if inode_size == 256 {
                t
            } else {
                t / 1_000_000_000 * 1_000_000_000
            }
        };
        fs.write(f, 3, b"d", NOW + 1_500_000_007).unwrap();
        fs.sync().unwrap();
        assert_eq!(fs.stat(f).unwrap().mtime, exact(NOW + 1_500_000_007));
        let attr = SetAttr {
            mode: Some(0o104_755),
            uid: Some(100_000),
            gid: Some(7),
            atime: Some(123),
            mtime: Some(4_000_000_000 * 1_000_000_000),
        };
        fs.set_attr(f, attr, NOW + 9_000_000_000).unwrap();
        drop(fs);
        let fs = mount(&disk);
        let s = fs.stat(f).unwrap();
        assert_eq!((s.mode, s.uid, s.gid), (0o4755, 100_000, 7));
        assert_eq!(s.kind, FileType::File);
        assert_eq!(s.ctime, exact(NOW + 9_000_000_000));
        if inode_size == 256 {
            assert_eq!(s.atime, 123);
            assert_eq!(s.mtime, 4_000_000_000 * 1_000_000_000);
        }
        drop(fs);
        assert_clean(&disk, "attr");
    }
}

#[test]
fn symbolic_links_fast_and_slow() {
    let disk = format(8 * MIB, 1024);
    let fs = mount(&disk);
    let root = fs.root();
    let targets = [
        "a".to_string(),
        "b".repeat(59),
        "c".repeat(60),
        "d/".repeat(500),
        "e".repeat(1023),
    ];
    for (i, t) in targets.iter().enumerate() {
        let ino = fs.symlink(root, &format!("l{i}"), t, node(0o777)).unwrap();
        let s = fs.stat(ino).unwrap();
        assert_eq!((s.kind, s.size), (FileType::Symlink, t.len() as u64));
        assert_eq!(s.allocated, if t.len() < 60 { 0 } else { 1024 });
        assert_eq!(fs.read(ino, 0, &mut [0; 4]), Err(Errno::EINVAL));
    }
    assert_eq!(
        fs.symlink(root, "x", &"f".repeat(1024), node(0o777)),
        Err(Errno::ENAMETOOLONG)
    );
    assert_eq!(fs.symlink(root, "x", "", node(0o777)), Err(Errno::ENOENT));
    drop(fs);
    assert_clean(&disk, "links");
    let fs = mount(&disk);
    for (i, t) in targets.iter().enumerate() {
        let ino = fs.lookup(root, &format!("l{i}")).unwrap();
        assert_eq!(&fs.readlink(ino).unwrap(), t);
        fs.unlink(root, &format!("l{i}"), NOW).unwrap();
    }
    drop(fs);
    assert_clean(&disk, "links-gone");
}

#[test]
fn hard_links_share_the_file() {
    let disk = format(8 * MIB, 4096);
    let fs = mount(&disk);
    let root = fs.root();
    let f = write_file(&fs, root, "one", b"shared");
    let dir = fs.mkdir(root, "dir", node(0o755)).unwrap();
    fs.link(f, dir, "two", NOW).unwrap();
    assert_eq!(fs.link(f, dir, "two", NOW), Err(Errno::EEXIST));
    assert_eq!(fs.stat(f).unwrap().nlink, 2);
    // Renaming one name of a file onto another does nothing.
    fs.rename(root, "one", dir, "two", NOW).unwrap();
    assert_eq!(fs.stat(f).unwrap().nlink, 2);
    fs.unlink(root, "one", NOW).unwrap();
    assert_eq!(fs.stat(f).unwrap().nlink, 1);
    assert_eq!(read_all(&fs, fs.lookup(dir, "two").unwrap()), b"shared");
    fs.unlink(dir, "two", NOW).unwrap();
    assert_eq!(fs.stat(f), Err(Errno::ENOENT));
    assert_eq!(fs.link(f, root, "back", NOW), Err(Errno::ENOENT));
    drop(fs);
    assert_clean(&disk, "hard");
}

#[test]
fn deleted_files_stay_while_held() {
    let disk = format(8 * MIB, 1024);
    let fs = mount(&disk);
    let root = fs.root();
    let before = fs.statfs().unwrap();
    let data = bytes(1, 100_000);
    let f = write_file(&fs, root, "temp", &data);
    let d = fs.mkdir(root, "gone", node(0o755)).unwrap();
    fs.hold(f);
    fs.hold(f);
    fs.hold(d);
    fs.unlink(root, "temp", NOW).unwrap();
    fs.rmdir(root, "gone", NOW).unwrap();
    assert_eq!(fs.lookup(root, "temp"), Err(Errno::ENOENT));
    assert_eq!(fs.stat(f).unwrap().nlink, 0);
    assert_eq!(read_all(&fs, f), data);
    fs.write(f, 100_000, b"more", NOW).unwrap();
    assert_eq!(fs.create(d, "x", node(0o644)), Err(Errno::ENOENT));
    assert_eq!(fs.lookup(d, "x"), Err(Errno::ENOENT));
    assert!(list(&fs, d).is_empty());
    fs.forget(f);
    assert_eq!(fs.stat(f).unwrap().size, 100_004);
    fs.forget(f);
    fs.forget(d);
    assert_eq!(fs.stat(f), Err(Errno::ENOENT));
    assert_eq!(fs.stat(d), Err(Errno::ENOENT));
    let after = fs.statfs().unwrap();
    assert_eq!(after.free_bytes, before.free_bytes);
    assert_eq!(after.free_inodes, before.free_inodes);
    // One that is never forgotten goes away at unmount.
    let g = write_file(&fs, root, "left", &data);
    fs.hold(g);
    fs.unlink(root, "left", NOW).unwrap();
    fs.unmount().unwrap();
    assert_eq!(fs.create(root, "late", node(0o644)), Err(Errno::EROFS));
    drop(fs);
    assert_clean(&disk, "held");
    assert_eq!(mount(&disk).statfs().unwrap().free_bytes, before.free_bytes);
}

#[test]
fn rename_replaces_and_moves() {
    let disk = format(8 * MIB, 1024);
    let fs = mount(&disk);
    let root = fs.root();
    let a = fs.mkdir(root, "a", node(0o755)).unwrap();
    let b = fs.mkdir(root, "b", node(0o755)).unwrap();
    let inner = fs.mkdir(a, "inner", node(0o755)).unwrap();
    write_file(&fs, inner, "f", b"deep");
    let empty = fs.mkdir(b, "empty", node(0o755)).unwrap();
    assert_eq!(fs.rename(root, "a", inner, "x", NOW), Err(Errno::EINVAL));

    // Onto an empty directory in another parent.
    fs.rename(a, "inner", b, "empty", NOW).unwrap();
    assert_eq!(fs.stat(empty), Err(Errno::ENOENT));
    assert_eq!(fs.stat(a).unwrap().nlink, 2);
    assert_eq!(fs.stat(b).unwrap().nlink, 3);
    assert_eq!(
        read_all(&fs, lookup_path(&fs, "b/empty/f").unwrap()),
        b"deep"
    );

    // Onto a file.
    let new = write_file(&fs, root, "new", b"new contents");
    let old = write_file(&fs, a, "conf", b"old");
    fs.rename(root, "new", a, "conf", NOW).unwrap();
    assert_eq!(fs.lookup(a, "conf"), Ok(new));
    assert_eq!(fs.stat(old), Err(Errno::ENOENT));
    assert_eq!(fs.lookup(root, "new"), Err(Errno::ENOENT));

    // Within one directory, onto an empty directory.
    fs.mkdir(root, "c", node(0o755)).unwrap();
    fs.rename(root, "a", root, "c", NOW).unwrap();
    assert_eq!(fs.stat(root).unwrap().nlink, 5);
    drop(fs);
    assert_clean(&disk, "rename");
}

#[test]
fn large_directories_and_listing_from_a_cookie() {
    let disk = format(32 * MIB, 1024);
    let fs = mount(&disk);
    let root = fs.root();
    let dir = fs.mkdir(root, "many", node(0o755)).unwrap();
    let names: Vec<String> = (0..700).map(|i| format!("entry-{i:04}")).collect();
    for n in &names {
        fs.create(dir, n, node(0o644)).unwrap();
    }
    assert!(
        fs.stat(dir).unwrap().size > 12 * 1024,
        "uses indirect blocks"
    );
    // Read in small steps while removing what was already seen.
    let mut seen = Vec::new();
    let mut cookie = 0;
    loop {
        let mut step = Vec::new();
        fs.readdir(dir, cookie, &mut |e, next| {
            // The callback may call back into the file system.
            assert!(fs.stat(e.ino).is_ok());
            step.push(e.name);
            cookie = next;
            step.len() < 7
        })
        .unwrap();
        if step.is_empty() {
            break;
        }
        for n in &step {
            fs.unlink(dir, n, NOW).unwrap();
        }
        seen.extend(step);
    }
    seen.sort();
    assert_eq!(seen, names);
    assert!(list(&fs, dir).is_empty());
    fs.rmdir(root, "many", NOW).unwrap();
    drop(fs);
    assert_clean(&disk, "many");
}

#[test]
fn every_level_of_indirect_blocks() {
    for bs in [1024u64, 4096] {
        let disk = format(16 * MIB, bs as u32);
        let fs = mount(&disk);
        let f = write_file(&fs, fs.root(), "sparse", b"");
        let p = bs / 4;
        // One block in the direct, single, double and triple range, and the
        // borders between them.
        let spots = [
            0,
            11,
            12,
            12 + p - 1,
            12 + p,
            12 + p + p * p - 1,
            12 + p + p * p,
            12 + p + p * p + p * p + p + 1,
        ];
        for (i, &lblk) in spots.iter().enumerate() {
            let data = bytes(i as u64, bs as usize + 100);
            fs.write(f, lblk * bs + 50, &data, NOW).unwrap();
        }
        drop(fs);
        assert_clean(&disk, "sparse");
        let fs = mount(&disk);
        for (i, &lblk) in spots.iter().enumerate().rev() {
            let next = spots.get(i + 1).copied();
            let want = bytes(i as u64, bs as usize + 100);
            let mut got = vec![1; want.len()];
            fs.read(f, lblk * bs + 50, &mut got).unwrap();
            // A following write may have overlapped the end.
            let keep = next.map_or(want.len(), |n| (((n - lblk) * bs) as usize).min(want.len()));
            assert_eq!(got[..keep], want[..keep], "block {lblk}");
        }
        let mut hole = vec![1; 5000];
        fs.read(f, 500 * bs, &mut hole).unwrap();
        assert!(hole.iter().all(|&c| c == 0));
        let s = fs.stat(f).unwrap();
        assert!(s.allocated < 60 * bs && s.size > (12 + p + p * p) * bs);
        // Shrink through each level.
        for &lblk in spots.iter().rev() {
            fs.truncate(f, lblk * bs + 7, NOW).unwrap();
            fs.sync().unwrap();
            assert_clean(&disk, "shrunk");
        }
        fs.truncate(f, 0, NOW).unwrap();
        assert_eq!(fs.stat(f).unwrap().allocated, 0);
        drop(fs);
        assert_clean(&disk, "emptied");
    }
}

#[test]
fn files_over_two_gigabytes_set_the_feature() {
    let disk = format(8 * MIB, 4096);
    let fs = mount(&disk);
    let f = write_file(&fs, fs.root(), "big", b"x");
    fs.write(f, 5 << 30, b"end", NOW).unwrap();
    assert_eq!(fs.stat(f).unwrap().size, (5 << 30) + 3);
    let mut got = [0; 3];
    fs.read(f, 5 << 30, &mut got).unwrap();
    assert_eq!(&got, b"end");
    drop(fs);
    assert_clean(&disk, "big");
}

#[test]
fn gaps_and_truncated_bytes_read_as_zeros() {
    let disk = format(8 * MIB, 1024);
    let fs = mount(&disk);
    let f = write_file(&fs, fs.root(), "f", &[7; 3000]);
    fs.truncate(f, 100, NOW).unwrap();
    fs.truncate(f, 2000, NOW).unwrap();
    let mut want = vec![7; 100];
    want.resize(2000, 0);
    assert_eq!(read_all(&fs, f), want);
    fs.truncate(f, 150, NOW).unwrap();
    fs.write(f, 500, &[9; 10], NOW).unwrap();
    want.truncate(150);
    want.resize(500, 0);
    want.extend([9; 10]);
    assert_eq!(read_all(&fs, f), want);
    fs.write(f, 5000, &[1], NOW).unwrap();
    want.resize(5000, 0);
    want.push(1);
    assert_eq!(read_all(&fs, f), want);
    let mut past = [0; 8];
    assert_eq!(fs.read(f, 5001, &mut past), Ok(0));
    assert_eq!(fs.read(f, u64::MAX, &mut past), Ok(0));
    drop(fs);
    assert_clean(&disk, "gaps");
}

#[test]
fn large_transfers_use_long_runs() {
    let disk = format(32 * MIB, 4096);
    let fs = mount(&disk);
    let f = write_file(&fs, fs.root(), "big", b"");
    let data = bytes(3, 8 * MIB);
    let before = disk.writes.load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!(fs.write(f, 0, &data, NOW), Ok(data.len()));
    let writes = disk.writes.load(std::sync::atomic::Ordering::Relaxed) - before;
    assert!(writes < 80, "{writes} writes for 8 MiB");
    let before = disk.reads.load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!(read_all(&fs, f), data);
    let reads = disk.reads.load(std::sync::atomic::Ordering::Relaxed) - before;
    assert!(reads < 30, "{reads} reads for 8 MiB");
}

#[test]
fn small_appends_do_not_read_again() {
    let disk = format(8 * MIB, 4096);
    let fs = mount(&disk);
    let f = write_file(&fs, fs.root(), "log", b"start\n");
    fs.write(f, 6, b"warm\n", NOW).unwrap();
    let before = disk.reads.load(std::sync::atomic::Ordering::Relaxed);
    for i in 0..500u64 {
        fs.write(f, 11 + i * 20, &[b'x'; 20], NOW).unwrap();
    }
    let reads = disk.reads.load(std::sync::atomic::Ordering::Relaxed) - before;
    assert!(reads < 5, "{reads} reads for 500 appends");
}

#[test]
fn a_full_volume_stays_consistent() {
    for bs in [1024, 4096] {
        let disk = format(4 * MIB, bs);
        let fs = mount(&disk);
        let root = fs.root();
        // A new volume, the reserved blocks are not for this user.
        let free = fs.statfs().unwrap().free_bytes;
        let f = write_file(&fs, root, "hog", b"");
        let chunk = bytes(9, 100_000);
        let mut size = 0u64;
        let error = loop {
            match fs.write(f, size, &chunk, NOW) {
                Ok(n) => size += n as u64,
                Err(e) => break e,
            }
        };
        assert_eq!(error, Errno::ENOSPC);
        assert_eq!(fs.statfs().unwrap().free_bytes, 0);
        assert_eq!(fs.stat(f).unwrap().size, size);
        assert!(size > free * 9 / 10);
        assert_eq!(fs.mkdir(root, "d", node(0o755)), Err(Errno::ENOSPC));
        assert_eq!(
            fs.symlink(root, "s", &"t".repeat(100), node(0o777)),
            Err(Errno::ENOSPC)
        );
        assert_eq!(
            fs.write(f, size + 10 * bs as u64, b"x", NOW),
            Err(Errno::ENOSPC)
        );
        // Empty files still fit until the directory needs another block.
        let mut n = 0;
        let error = loop {
            match fs.create(root, &format!("{n:0>200}"), node(0o644)) {
                Ok(_) => n += 1,
                Err(e) => break e,
            }
        };
        assert_eq!(error, Errno::ENOSPC);
        assert!(n > 0);
        // So do other names, and a failed attempt takes its link count back.
        let first = fs.lookup(root, &format!("{:0>200}", 0)).unwrap();
        let other = "o".repeat(255);
        assert_eq!(fs.link(first, root, &other, NOW), Err(Errno::ENOSPC));
        assert_eq!(
            fs.rename(root, &format!("{:0>200}", 0), root, &other, NOW),
            Err(Errno::ENOSPC)
        );
        assert_eq!(fs.stat(first).unwrap().nlink, 1);
        fs.sync().unwrap();
        assert_clean(&disk, "full");
        let back = read_all(&fs, f);
        assert!(back.chunks(chunk.len()).all(|c| c == &chunk[..c.len()]));
        // The superuser may use what is reserved.
        fs.unlink(root, &format!("{:0>200}", 0), NOW).unwrap();
        let mut boss = node(0o600);
        boss.uid = 0;
        let r = fs.create(root, "r", boss).unwrap();
        assert_eq!(fs.write(r, 0, &chunk, NOW), Ok(chunk.len()));
        fs.unlink(root, "r", NOW).unwrap();
        fs.unlink(root, "hog", NOW).unwrap();
        for i in 1..n {
            fs.unlink(root, &format!("{i:0>200}"), NOW).unwrap();
        }
        // The root directory keeps the blocks it grew by.
        assert!(free - fs.statfs().unwrap().free_bytes < free / 20);
        drop(fs);
        assert_clean(&disk, "freed");
    }
}

#[test]
fn directories_spread_over_groups_and_files_stay_with_them() {
    let disk = format(32 * MIB, 1024);
    let fs = mount(&disk);
    let groups = 4;
    let per_group = fs.statfs().unwrap().total_inodes / groups;
    let group = |ino: u64| (ino - 1) / per_group;
    let mut used = std::collections::BTreeSet::new();
    for i in 0..4 {
        let dir = fs.mkdir(fs.root(), &format!("d{i}"), node(0o755)).unwrap();
        used.insert(group(dir));
        for j in 0..20 {
            let f = write_file(&fs, dir, &format!("f{j}"), &bytes(j, 5000));
            assert_eq!(group(f), group(dir));
        }
    }
    assert_eq!(used.len(), 4, "{used:?}");
}

#[test]
fn running_out_of_inodes() {
    let disk = Arc::new(RamDisk::new(2 * MIB));
    let mut o = options(1024);
    o.bytes_per_inode = 65536;
    mkfs(disk.clone(), &o).unwrap();
    let fs = mount(&disk);
    let mut n = 0;
    let error = loop {
        match fs.mkdir(fs.root(), &n.to_string(), node(0o755)) {
            Ok(_) => n += 1,
            Err(e) => break e,
        }
    };
    assert_eq!(error, Errno::ENOSPC);
    assert_eq!(fs.statfs().unwrap().free_inodes, 0);
    drop(fs);
    assert_clean(&disk, "inodes");
}

#[test]
fn features_and_state_on_mount() {
    let disk = format(4 * MIB, 1024);
    let image = disk.snapshot();
    let patched = |off: usize, value: u32| {
        let mut img = image.clone();
        img[1024 + off..1024 + off + 4].copy_from_slice(&value.to_le_bytes());
        Arc::new(RamDisk::from_vec(img))
    };
    let try_mount = |d: Arc<RamDisk>| Ext2::<TestLock>::mount(d, MountOptions::default());

    // Extents, an unknown incompatible feature.
    let d = patched(96, 0x2 | 0x40);
    assert_eq!(try_mount(d.clone()).err(), Some(Errno::EOPNOTSUPP));
    assert_eq!(check(d, true).err(), Some(Errno::EOPNOTSUPP));
    // Huge files, an unknown read-only compatible feature.
    let d = patched(100, 0x3 | 0x8);
    let before = d.snapshot();
    let fs = try_mount(d.clone()).unwrap();
    assert!(fs.read_only());
    assert_eq!(fs.create(fs.root(), "x", node(0o644)), Err(Errno::EROFS));
    assert_eq!(fs.statfs().unwrap().flags, 1);
    assert_eq!(list(&fs, fs.root()).len(), 1);
    fs.sync().unwrap();
    drop(fs);
    assert_eq!(d.snapshot(), before);
    // Not ext2 at all.
    let d = patched(56, 0);
    assert_eq!(try_mount(d).err(), Some(Errno::EINVAL));
    let d = Arc::new(RamDisk::new(MIB));
    assert_eq!(try_mount(d.clone()).err(), Some(Errno::EINVAL));
    assert_eq!(check(d, true).err(), Some(Errno::EINVAL));

    // Asking for read-only writes nothing.
    let d = Arc::new(RamDisk::from_vec(image.clone()));
    let o = MountOptions {
        read_only: true,
        ..MountOptions::default()
    };
    drop(Ext2::<TestLock>::mount(d.clone(), o).unwrap());
    assert_eq!(d.snapshot(), image);
}

#[test]
fn a_volume_is_not_clean_while_mounted() {
    let disk = format(4 * MIB, 1024);
    let fs = mount(&disk);
    assert!(fs.was_clean());
    fs.sync().unwrap();
    let during = Arc::new(RamDisk::from_vec(disk.snapshot()));
    let report = check(during.clone(), false).unwrap();
    assert!(!report.was_clean && report.is_clean(), "{report:?}");
    // Still not clean after another mount and unmount without a check.
    let again = mount(&during);
    assert!(!again.was_clean());
    drop(again);
    assert!(!check(during.clone(), false).unwrap().was_clean);
    assert!(check(during.clone(), true).unwrap().is_clean());
    assert!(mount(&during).was_clean());
    drop(fs);
    assert!(mount(&disk).was_clean());
}

#[test]
fn a_failed_write_makes_the_volume_read_only() {
    let disk = format(8 * MIB, 1024);
    let fs = mount(&disk);
    let f = write_file(&fs, fs.root(), "kept", b"kept");
    fs.sync().unwrap();
    disk.fail_after.store(
        disk.writes.load(std::sync::atomic::Ordering::Relaxed),
        std::sync::atomic::Ordering::Relaxed,
    );
    assert_eq!(fs.create(fs.root(), "no", node(0o644)), Err(Errno::EIO));
    assert!(fs.read_only());
    assert_eq!(fs.create(fs.root(), "no2", node(0o644)), Err(Errno::EROFS));
    assert_eq!(fs.sync(), Err(Errno::EIO));
    assert_eq!(read_all(&fs, f), b"kept");
    assert_eq!(fs.unmount(), Err(Errno::EIO));
}

/// A disk with 4096 byte sectors.
struct Coarse(RamDisk);

impl BlockDevice for Coarse {
    fn block_size(&self) -> usize {
        4096
    }
    fn block_count(&self) -> u64 {
        self.0.block_count() / 8
    }
    fn read_blocks(&self, lba: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        assert!(buf.len().is_multiple_of(4096));
        self.0.read_blocks(lba * 8, buf)
    }
    fn write_blocks(&self, lba: u64, buf: &[u8]) -> Result<(), BlockError> {
        assert!(buf.len().is_multiple_of(4096));
        self.0.write_blocks(lba * 8, buf)
    }
    fn flush(&self) -> Result<(), BlockError> {
        Ok(())
    }
}

#[test]
fn sectors_larger_than_blocks() {
    for bs in [1024, 4096] {
        let dev = Arc::new(Coarse(RamDisk::new(8 * MIB)));
        mkfs(dev.clone(), &options(bs)).unwrap();
        let fs = mount_dev(dev.clone());
        let data = bytes(4, 50_000);
        let dir = fs.mkdir(fs.root(), "d", node(0o755)).unwrap();
        write_file(&fs, dir, "f", &data);
        drop(fs);
        assert!(check(dev.clone(), false).unwrap().is_clean());
        assert_eq!(e2fsck_image(&dev.0.snapshot(), "coarse"), Ok(()));
        let fs = mount_dev(dev);
        assert_eq!(read_all(&fs, lookup_path(&fs, "d/f").unwrap()), data);
    }
}

#[test]
fn threads_share_a_volume() {
    let disk = format(32 * MIB, 1024);
    let fs = mount(&disk);
    std::thread::scope(|s| {
        for t in 0..4u64 {
            let fs = &fs;
            s.spawn(move || {
                let dir = fs.mkdir(fs.root(), &format!("t{t}"), node(0o755)).unwrap();
                for i in 0..40u64 {
                    let data = bytes(t * 100 + i, (i * 317) as usize);
                    let f = write_file(fs, dir, &format!("f{i}"), &data);
                    assert_eq!(read_all(fs, f), data);
                    if i % 3 == 0 {
                        fs.unlink(dir, &format!("f{i}"), NOW).unwrap();
                    }
                }
            });
        }
    });
    drop(fs);
    assert_clean(&disk, "threads");
}
