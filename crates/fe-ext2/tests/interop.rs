//! Images from mke2fs are read and changed, and debugfs reads what this crate
//! wrote.

mod common;

use std::io::{Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use common::*;
use fe_ext2::check;
use fe_hal::fs::{FileSystem, FileType, Ino};
use fe_hal::mock::RamDisk;

fn run(cmd: &mut Command) {
    let out = cmd.output().expect("run tool");
    assert!(
        out.status.success(),
        "{cmd:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A tree with the shapes that matter.
fn build_tree(dir: &Path, bs: usize) {
    std::fs::create_dir_all(dir.join("sub/deeper")).unwrap();
    for (i, size) in [0, 1, bs - 1, bs, bs + 1, 12 * bs, 13 * bs + 5, 600_000]
        .into_iter()
        .enumerate()
    {
        std::fs::write(dir.join(format!("sub/size{i}")), bytes(i as u64, size)).unwrap();
    }
    // Holes through the single and double indirect range.
    let mut sparse = std::fs::File::create(dir.join("sparse")).unwrap();
    for at in [0, 300 * bs, (12 + bs / 4 + 40) * bs] {
        sparse.seek(SeekFrom::Start(at as u64)).unwrap();
        sparse.write_all(&bytes(at as u64, 100)).unwrap();
    }
    symlink("sub/size3", dir.join("short")).unwrap();
    symlink("long/".repeat(40), dir.join("long")).unwrap();
    std::fs::hard_link(dir.join("sub/size3"), dir.join("sub/deeper/again")).unwrap();
    std::fs::write(dir.join("sub/deeper/".to_owned() + &"n".repeat(255)), "x").unwrap();
    for i in 0..150 {
        std::fs::write(dir.join(format!("sub/deeper/many{i}")), format!("{i}")).unwrap();
    }
    std::fs::set_permissions(
        dir.join("sub/size1"),
        std::fs::Permissions::from_mode(0o4750),
    )
    .unwrap();
}

/// Compares a directory of the volume with one of the host.
fn compare(fs: &Fs, ino: Ino, dir: &Path) {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    let mut got: Vec<String> = list(fs, ino)
        .into_iter()
        .map(|e| e.name)
        .filter(|n| n != "lost+found")
        .collect();
    got.sort();
    assert_eq!(got, names, "{}", dir.display());
    for name in names {
        let path = dir.join(&name);
        let meta = std::fs::symlink_metadata(&path).unwrap();
        let child = fs.lookup(ino, &name).unwrap();
        let s = fs.stat(child).unwrap();
        if meta.is_dir() {
            assert_eq!(s.kind, FileType::Dir);
            compare(fs, child, &path);
        } else if meta.is_symlink() {
            assert_eq!(s.kind, FileType::Symlink);
            let target = std::fs::read_link(&path).unwrap();
            assert_eq!(Path::new(&fs.readlink(child).unwrap()), target);
        } else {
            assert_eq!(s.kind, FileType::File);
            assert_eq!(s.mode, meta.mode() & 0o7777, "{name}");
            assert_eq!(u64::from(s.nlink), meta.nlink(), "{name}");
            assert_eq!(s.mtime / 1_000_000_000, meta.mtime(), "{name}");
            assert!(
                read_all(fs, child) == std::fs::read(&path).unwrap(),
                "{name}"
            );
        }
    }
}

#[test]
fn images_from_mke2fs_read_back_and_take_changes() {
    for (bs, inode_size) in [(1024, 128), (1024, 256), (2048, 256), (4096, 256)] {
        let src = tmp("tree");
        let img = tmp("mke2fs.img");
        build_tree(&src, bs);
        std::fs::File::create(&img)
            .unwrap()
            .set_len(24 * MIB as u64)
            .unwrap();
        run(Command::new("/usr/sbin/mke2fs")
            .args(["-q", "-t", "ext2", "-F", "-L", "host"])
            .args(["-b", &bs.to_string(), "-I", &inode_size.to_string()])
            .arg("-d")
            .arg(&src)
            .arg(&img));
        let disk = Arc::new(RamDisk::from_vec(std::fs::read(&img).unwrap()));
        std::fs::remove_file(&img).unwrap();

        let report = check(disk.clone(), false).unwrap();
        assert!(report.is_clean(), "{:?}", report.problems);
        let fs = mount(&disk);
        assert!(fs.was_clean() && !fs.read_only());
        assert_eq!(fs.label(), "host");
        compare(&fs, fs.root(), &src);

        // Change what mke2fs made.
        let sub = lookup_path(&fs, "sub").unwrap();
        let deeper = lookup_path(&fs, "sub/deeper").unwrap();
        for i in 0..150 {
            if i % 2 == 0 {
                fs.unlink(deeper, &format!("many{i}"), NOW).unwrap();
            }
        }
        for i in 0..100 {
            write_file(&fs, deeper, &format!("new{i}"), &bytes(i, 3000));
        }
        let big = lookup_path(&fs, "sub/size7").unwrap();
        fs.truncate(big, 1000, NOW).unwrap();
        fs.write(big, 900_000, b"tail", NOW).unwrap();
        fs.unlink(fs.root(), "sparse", NOW).unwrap();
        fs.rename(sub, "deeper", fs.root(), "moved", NOW).unwrap();
        fs.unmount().unwrap();
        drop(fs);
        assert_clean(&disk, "changed");
        std::fs::remove_dir_all(&src).unwrap();
    }
}

#[test]
fn debugfs_reads_what_was_written() {
    for bs in [1024, 2048, 4096] {
        let disk = format(24 * MIB, bs);
        let fs = mount(&disk);
        let root = fs.root();
        let docs = fs.mkdir(root, "docs", node(0o750)).unwrap();
        let big = bytes(7, 700_000 + bs as usize);
        write_file(&fs, docs, "big", &big);
        write_file(&fs, docs, "empty", b"");
        let sparse = write_file(&fs, docs, "sparse", b"");
        let far = (12 + u64::from(bs) / 4 + 3) * u64::from(bs);
        fs.write(sparse, far, b"far away", NOW).unwrap();
        fs.symlink(root, "fast", "docs/big", node(0o777)).unwrap();
        let slow = "docs/../".repeat(20) + "docs/big";
        fs.symlink(root, "slow", &slow, node(0o777)).unwrap();
        let big_ino = lookup_path(&fs, "docs/big").unwrap();
        fs.link(big_ino, root, "hard", NOW).unwrap();
        let many = fs.mkdir(root, "many", node(0o755)).unwrap();
        for i in 0..300 {
            write_file(&fs, many, &format!("file-{i}"), format!("{i}\n").as_bytes());
        }
        fs.write(big_ino, 0, b"changed", NOW + 123_456_789).unwrap();
        fs.unmount().unwrap();
        drop(fs);
        assert_clean(&disk, "for-debugfs");

        let img = tmp("debugfs.img");
        let out = tmp("rdump");
        std::fs::write(&img, disk.snapshot()).unwrap();
        std::fs::create_dir_all(&out).unwrap();
        run(Command::new("/usr/sbin/debugfs")
            .arg("-R")
            .arg(format!("rdump / {}", out.display()))
            .arg(&img));
        let mut want = big.clone();
        want[..7].copy_from_slice(b"changed");
        assert_eq!(std::fs::read(out.join("docs/big")).unwrap(), want);
        assert_eq!(std::fs::read(out.join("hard")).unwrap(), want);
        assert_eq!(std::fs::read(out.join("docs/empty")).unwrap(), b"");
        let sparse = std::fs::read(out.join("docs/sparse")).unwrap();
        assert_eq!(sparse.len() as u64, far + 8);
        assert!(sparse[..far as usize].iter().all(|&c| c == 0));
        assert_eq!(&sparse[far as usize..], b"far away");
        for i in 0..300 {
            let path = out.join(format!("many/file-{i}"));
            assert_eq!(std::fs::read_to_string(path).unwrap(), format!("{i}\n"));
        }
        for (name, target) in [("fast", "docs/big"), ("slow", slow.as_str())] {
            assert_eq!(
                std::fs::read_link(out.join(name)).unwrap(),
                Path::new(target)
            );
        }
        let stat = Command::new("/usr/sbin/debugfs")
            .arg("-R")
            .arg("stat /docs/big")
            .arg(&img)
            .output()
            .unwrap();
        let stat = String::from_utf8_lossy(&stat.stdout);
        assert!(stat.contains("User:  1000"), "{stat}");
        assert!(stat.contains("Links: 2"), "{stat}");
        // The nanoseconds are in the upper 30 bits of the extension field.
        let nanos = (NOW + 123_456_789) % 1_000_000_000;
        let want = format!(":{:08x}", nanos << 2);
        let mtime = stat.lines().find(|l| l.contains("mtime:")).unwrap();
        assert!(mtime.contains(&want), "{mtime} lacks {want}");
        std::fs::remove_file(&img).unwrap();
        // The directory docs was made read-only for others, not for us.
        std::fs::remove_dir_all(&out).unwrap();
    }
}

/// Runs `e2fsck` or `debugfs` on an image file and returns what it printed.
/// Exit code 1 of `e2fsck` means it changed something, which is expected.
fn tool(program: &str, args: &[&str], img: &Path) -> String {
    let out = Command::new(format!("/usr/sbin/{program}"))
        .args(args)
        .arg(img)
        .output()
        .expect("run tool");
    assert!(
        out.status.code().is_some_and(|c| c <= 1),
        "{program} {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn empty_image(name: &str, bytes: usize) -> std::path::PathBuf {
    let img = tmp(name);
    std::fs::File::create(&img)
        .unwrap()
        .set_len(bytes as u64)
        .unwrap();
    img
}

/// Loads an image file into memory and removes it.
fn load(img: &Path) -> Arc<RamDisk> {
    let disk = Arc::new(RamDisk::from_vec(std::fs::read(img).unwrap()));
    std::fs::remove_file(img).unwrap();
    disk
}

/// Attribute blocks and attributes inside the inode, as Linux writes them.
#[test]
fn extended_attributes_are_kept_and_freed() {
    for inode_size in ["128", "256"] {
        let img = empty_image("xattr.img", 8 * MIB);
        run(Command::new("/usr/sbin/mke2fs")
            .args(["-q", "-t", "ext2", "-F", "-b", "1024", "-I", inode_size])
            .arg(&img));
        let fs_disk = Arc::new(RamDisk::from_vec(std::fs::read(&img).unwrap()));
        let fs = mount(&fs_disk);
        for name in ["kept", "removed", "truncated"] {
            write_file(&fs, fs.root(), name, &bytes(1, 30_000));
        }
        drop(fs);
        std::fs::write(&img, fs_disk.snapshot()).unwrap();
        let long = "v".repeat(200);
        for name in ["kept", "removed", "truncated"] {
            let command = format!("ea_set {name} user.note {long}");
            tool("debugfs", &["-w", "-R", &command], &img);
        }

        let disk = load(&img);
        let report = check(disk.clone(), false).unwrap();
        assert!(report.is_clean(), "{:?}", report.problems);
        let fs = mount(&disk);
        let kept = fs.lookup(fs.root(), "kept").unwrap();
        fs.write(kept, 30_000, b"more", NOW).unwrap();
        fs.unlink(fs.root(), "removed", NOW).unwrap();
        let cut = fs.lookup(fs.root(), "truncated").unwrap();
        fs.truncate(cut, 0, NOW).unwrap();
        drop(fs);
        assert_clean(&disk, "xattr");
        std::fs::write(&img, disk.snapshot()).unwrap();
        for name in ["kept", "truncated"] {
            let got = tool(
                "debugfs",
                &["-R", &format!("ea_get {name} user.note")],
                &img,
            );
            assert!(got.contains(&long), "{inode_size} {name}: {got}");
        }
        std::fs::remove_file(&img).unwrap();
    }
}

/// A directory with a hash index is read, changed and becomes a plain one.
#[test]
fn hashed_directories_can_be_changed() {
    let src = tmp("htree");
    std::fs::create_dir_all(src.join("big")).unwrap();
    for i in 0..600 {
        std::fs::write(src.join(format!("big/a-rather-long-file-name-{i:04}")), "").unwrap();
    }
    let img = empty_image("htree.img", 16 * MIB);
    run(Command::new("/usr/sbin/mke2fs")
        .args([
            "-q",
            "-t",
            "ext2",
            "-F",
            "-b",
            "1024",
            "-O",
            "dir_index",
            "-d",
        ])
        .arg(&src)
        .arg(&img));
    // Builds the indexes.
    tool("e2fsck", &["-f", "-y", "-D"], &img);
    let stat = tool("debugfs", &["-R", "stat /big"], &img);
    assert!(stat.contains("Flags: 0x1000"), "no index: {stat}");

    let disk = load(&img);
    let report = check(disk.clone(), false).unwrap();
    assert!(report.is_clean(), "{:?}", report.problems);
    let fs = mount(&disk);
    let big = fs.lookup(fs.root(), "big").unwrap();
    assert_eq!(list(&fs, big).len(), 600);
    for i in (0..600).step_by(3) {
        fs.unlink(big, &format!("a-rather-long-file-name-{i:04}"), NOW)
            .unwrap();
    }
    for i in 0..300 {
        write_file(&fs, big, &format!("new-{i}"), b"x");
    }
    assert_eq!(list(&fs, big).len(), 700);
    drop(fs);
    assert_clean(&disk, "htree");
    std::fs::remove_dir_all(&src).unwrap();
}

/// The old format: revision 0, no file types in directories, 128 byte inodes.
#[test]
fn revision_0_volumes_work() {
    let img = empty_image("rev0.img", 8 * MIB);
    let out = Command::new("/usr/sbin/mke2fs")
        .args(["-q", "-t", "ext2", "-F", "-b", "1024", "-E", "revision=0"])
        .arg(&img)
        .output()
        .expect("run mke2fs");
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        if err.contains("Bad option") {
            run(Command::new("/usr/sbin/mke2fs")
                .args(["-q", "-t", "ext2", "-F", "-b", "1024", "-r", "0"])
                .arg(&img));
        } else {
            panic!("mke2fs -E revision=0 failed ({}):\n{err}", out.status);
        }
    }
    let disk = load(&img);
    let fs = mount(&disk);
    let root = fs.root();
    let dir = fs.mkdir(root, "dir", node(0o755)).unwrap();
    let file = write_file(&fs, dir, "file", &bytes(2, 40_000));
    fs.symlink(dir, "link", "file", node(0o777)).unwrap();
    let kinds: Vec<_> = list(&fs, dir).into_iter().map(|e| e.kind).collect();
    assert_eq!(kinds, [FileType::File, FileType::Symlink]);
    // Files over 2 GiB need a feature that revision 0 cannot record.
    assert_eq!(
        fs.write(file, 3 << 30, b"x", NOW),
        Err(fe_abi::Errno::EFBIG)
    );
    assert_eq!(read_all(&fs, file), bytes(2, 40_000));
    fs.rename(dir, "file", root, "moved", NOW).unwrap();
    drop(fs);
    assert_clean(&disk, "rev0");
}

/// Names written by other systems need not be UTF-8. They are listed with a
/// replacement character and can still be opened and removed.
#[test]
fn names_that_are_not_utf8_can_be_used() {
    use std::os::unix::ffi::OsStrExt;
    let src = tmp("latin1");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join(std::ffi::OsStr::from_bytes(b"caf\xe9")), "coffee").unwrap();
    let img = empty_image("latin1.img", 8 * MIB);
    run(Command::new("/usr/sbin/mke2fs")
        .args(["-q", "-t", "ext2", "-F", "-b", "1024", "-d"])
        .arg(&src)
        .arg(&img));
    let disk = load(&img);
    let fs = mount(&disk);
    let names: Vec<String> = list(&fs, fs.root()).into_iter().map(|e| e.name).collect();
    assert!(names.contains(&"caf\u{fffd}".to_string()), "{names:?}");
    let ino = fs.lookup(fs.root(), "caf\u{fffd}").unwrap();
    assert_eq!(read_all(&fs, ino), b"coffee");
    fs.unlink(fs.root(), "caf\u{fffd}", NOW).unwrap();
    assert_eq!(list(&fs, fs.root()).len(), 1);
    drop(fs);
    assert_clean(&disk, "latin1");
    std::fs::remove_dir_all(&src).unwrap();
}
