//! The ramdisk image: written, read back completely, then damaged.

mod common;

use common::*;
use fe_abi::Errno;
use fe_abi::fs::{FileType, open};
use fe_hal::fs::{FileSystem, Ino};
use fe_hal::mock::TestLock;
use fe_vfs::romfs::{BuildErrorKind, Entry, Romfs, RomfsError, build};
use fe_vfs::{Cred, MountOptions, Vfs};
use std::collections::BTreeMap;
use std::sync::Arc;

fn pattern(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
        .collect()
}

fn sample() -> Vec<Entry> {
    let mut entries = vec![
        Entry::dir("/").mode(0o755).mtime(5),
        Entry::file("/bin/coreutils", pattern(70_000, 1))
            .mode(0o755)
            .mtime(1_700_000_000_000_000_000),
        Entry::symlink("/bin/ls", "coreutils"),
        Entry::symlink("bin/cat", "/bin/coreutils"),
        Entry::file("usr/share/exact", pattern(4096, 2)),
        Entry::file("usr/share/one", pattern(1, 3)),
        Entry::file("usr/share/empty", Vec::new()),
        Entry::dir("usr/share").mode(0o750).owner(10, 20),
        Entry::file("su", pattern(8193, 4)).mode(0o4755),
        Entry::dir("empty-dir"),
    ];
    for i in 0..300 {
        entries.push(Entry::file(&format!("many/{i:03}"), pattern(i % 7, 9)));
    }
    entries
}

/// Everything in a tree: path to kind and content.
fn contents(fs: &dyn FileSystem, dir: Ino, path: &str, out: &mut BTreeMap<String, Vec<u8>>) {
    let mut children = Vec::new();
    fs.readdir(dir, 0, &mut |entry, _| {
        children.push(entry);
        true
    })
    .unwrap();
    for child in children {
        let full = format!("{path}/{}", child.name);
        assert_eq!(fs.lookup(dir, &child.name), Ok(child.ino), "{full}");
        let stat = fs.stat(child.ino).unwrap();
        assert_eq!(stat.kind, child.kind);
        match child.kind {
            FileType::Dir => {
                out.insert(full.clone(), b"dir".to_vec());
                contents(fs, child.ino, &full, out);
            }
            FileType::Symlink => {
                out.insert(full, fs.readlink(child.ino).unwrap().into_bytes());
            }
            _ => {
                let mut data = vec![0; stat.size as usize + 3];
                let n = fs.read(child.ino, 0, &mut data).unwrap();
                assert_eq!(n as u64, stat.size);
                data.truncate(n);
                out.insert(full, data);
            }
        }
    }
}

#[test]
fn everything_written_is_read_back() {
    let entries = sample();
    let image = build(&entries).unwrap();
    assert!(image.len().is_multiple_of(4096));
    let fs = Romfs::new(image.clone()).unwrap();
    assert_eq!(fs.image_size(), image.len() as u64);

    let mut found = BTreeMap::new();
    contents(&fs, 1, "", &mut found);
    for entry in &entries {
        let path = format!("/{}", entry.path.trim_start_matches('/'));
        if path == "/" {
            continue;
        }
        let expected = match &entry.content {
            fe_vfs::romfs::Content::Dir => b"dir".to_vec(),
            fe_vfs::romfs::Content::File(data) => data.clone(),
            fe_vfs::romfs::Content::Symlink(target) => target.as_bytes().to_vec(),
        };
        assert_eq!(found.remove(&path), Some(expected), "{path}");
    }
    // What remains are the directories that only appeared in paths.
    let implied: Vec<&str> = found.keys().map(String::as_str).collect();
    assert_eq!(implied, ["/bin", "/many", "/usr"]);

    let at = |path: &str| {
        path.split('/')
            .filter(|p| !p.is_empty())
            .try_fold(1, |dir, name| fs.lookup(dir, name))
    };
    let su = fs.stat(at("su").unwrap()).unwrap();
    assert_eq!((su.mode, su.size, su.allocated), (0o4755, 8193, 12_288));
    let share = fs.stat(at("usr/share").unwrap()).unwrap();
    assert_eq!(
        (share.mode, share.uid, share.gid, share.nlink),
        (0o750, 10, 20, 2)
    );
    let root = fs.stat(1).unwrap();
    assert_eq!((root.mtime, root.nlink), (5, 6));
    let core = at("bin/coreutils").unwrap();
    assert_eq!(fs.stat(core).unwrap().mtime, 1_700_000_000_000_000_000);
    let range = fs.file_range(core).unwrap();
    assert!(range.start.is_multiple_of(4096));
    assert_eq!(fs.file_data(core).unwrap(), pattern(70_000, 1));
    // The rest of the last page is zero, so that pages can be mapped.
    let end = range.end.next_multiple_of(4096);
    assert!(image[range.end..end].iter().all(|&b| b == 0));
    let mut tail = [0; 100];
    assert_eq!(fs.read(core, 69_950, &mut tail), Ok(50));
    assert_eq!(fs.read(core, u64::MAX, &mut tail), Ok(0));
    assert_eq!(fs.file_data(at("usr/share/empty").unwrap()).unwrap(), b"");

    assert_eq!(at("nothing"), Err(Errno::ENOENT));
    assert_eq!(at("su/x"), Err(Errno::ENOTDIR));
    assert_eq!(fs.stat(0), Err(Errno::ENOENT));
    assert_eq!(fs.stat(u64::MAX), Err(Errno::ENOENT));
    assert_eq!(fs.write(core, 0, b"x", 0), Err(Errno::EROFS));
    assert_eq!(fs.unlink(1, "su", 0), Err(Errno::EROFS));
}

#[test]
fn the_order_of_entries_does_not_matter_and_extra_bytes_are_fine() {
    let mut entries = sample();
    let image = build(&entries).unwrap();
    entries.reverse();
    let mut reversed = build(&entries).unwrap();
    assert_eq!(image, reversed);
    reversed.extend_from_slice(&[0xAB; 5000]);
    assert!(Romfs::new(reversed).is_ok());
    let empty = Romfs::new(build(&[]).unwrap()).unwrap();
    assert_eq!(empty.lookup(1, "x"), Err(Errno::ENOENT));
    assert_eq!(empty.stat(1).unwrap().kind, FileType::Dir);
}

#[test]
fn listing_continues_at_the_cookie() {
    let image = build(&sample()).unwrap();
    let fs = Romfs::new(image).unwrap();
    let many = fs.lookup(1, "many").unwrap();
    let mut names = Vec::new();
    let mut cookie = 0;
    loop {
        let mut taken = 0;
        fs.readdir(many, cookie, &mut |entry, next| {
            if taken == 7 {
                return false;
            }
            taken += 1;
            cookie = next;
            names.push(entry.name);
            true
        })
        .unwrap();
        if taken == 0 {
            break;
        }
    }
    let expected: Vec<String> = (0..300).map(|i| format!("{i:03}")).collect();
    assert_eq!(names, expected);
}

#[test]
fn bad_entry_lists_are_refused() {
    let kind = |entries: &[Entry]| build(entries).map(|_| ()).map_err(|e| e.kind);
    let long = "n".repeat(256);
    for path in ["a/../b", "./a", &long] {
        assert_eq!(kind(&[Entry::dir(path)]), Err(BuildErrorKind::Name));
    }
    assert_eq!(
        kind(&[Entry::file("a", *b"1"), Entry::file("/a", *b"2")]),
        Err(BuildErrorKind::Duplicate)
    );
    for entries in [
        [Entry::file("a", *b""), Entry::file("a/b", *b"")],
        [Entry::file("a/b", *b""), Entry::file("a", *b"")],
        [Entry::symlink("a", "x"), Entry::dir("a/b")],
    ] {
        assert_eq!(kind(&entries), Err(BuildErrorKind::NotADirectory));
    }
    assert_eq!(
        kind(&[Entry::file("/", *b"")]),
        Err(BuildErrorKind::NotADirectory)
    );
    for target in ["", "a\0b"] {
        assert_eq!(
            kind(&[Entry::symlink("l", target)]),
            Err(BuildErrorKind::Target)
        );
    }
    let error = build(&[Entry::dir("a/..")]).unwrap_err();
    assert_eq!(error.to_string(), "a/..: invalid name");
}

/// Reads everything that can be reached. Errors are fine, panics and endless
/// walks are not.
fn explore(fs: &Romfs<Vec<u8>>) {
    let mut todo = vec![1];
    let mut visited = 0;
    while let Some(dir) = todo.pop() {
        visited += 1;
        assert!(visited < 100_000, "the tree does not end");
        let mut children = Vec::new();
        let _ = fs.readdir(dir, 0, &mut |entry, _| {
            children.push(entry);
            true
        });
        for child in children {
            let _ = fs.lookup(dir, &child.name);
            let _ = fs.stat(child.ino);
            let _ = fs.readlink(child.ino);
            let _ = fs.file_data(child.ino);
            let _ = fs.read(child.ino, 3, &mut [0; 64]);
            if child.kind == FileType::Dir {
                todo.push(child.ino);
            }
        }
    }
    let _ = fs.statfs();
}

/// Writes a matching checksum, to get damaged tables past the first check.
fn repair_checksum(image: &mut [u8]) {
    let field = |at: usize| u32::from_le_bytes(image[at..at + 4].try_into().unwrap()) as u64;
    let length = 64 + field(12) * 40 + field(16) * 12 + field(20);
    if length > image.len() as u64 {
        return;
    }
    image[40..44].fill(0);
    let mut crc = !0u32;
    for &byte in &image[..length as usize] {
        crc ^= byte as u32;
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        }
    }
    image[40..44].copy_from_slice(&(!crc).to_le_bytes());
}

fn metadata_length(image: &[u8]) -> usize {
    let field = |at: usize| u32::from_le_bytes(image[at..at + 4].try_into().unwrap()) as usize;
    64 + field(12) * 40 + field(16) * 12 + field(20)
}

#[test]
fn any_change_of_the_metadata_is_noticed() {
    let image = build(&sample()).unwrap();
    let mut rng = Rng(5);
    for _ in 0..3000 {
        let mut damaged = image.clone();
        let at = rng.below(metadata_length(&image) as u64) as usize;
        damaged[at] ^= 1 << rng.below(8);
        assert!(Romfs::new(damaged).is_err(), "byte {at}");
    }
    let mut copy = image.clone();
    repair_checksum(&mut copy);
    assert_eq!(copy, image, "the test computes the same checksum");
    let mut other = image.clone();
    other[0] = b'X';
    assert_eq!(Romfs::new(other).err(), Some(RomfsError::Magic));
    let mut newer = image.clone();
    newer[8] = 2;
    assert_eq!(Romfs::new(newer).err(), Some(RomfsError::Version(2)));
}

#[test]
fn damaged_tables_with_a_correct_checksum_do_no_harm() {
    let image = build(&sample()).unwrap();
    let length = metadata_length(&image);
    let mut rng = Rng(12345);
    let mut accepted = 0;
    let mut refused = 0;
    for _ in 0..6000 {
        let mut damaged = image.clone();
        for _ in 0..1 + rng.below(4) {
            let at = 12 + rng.below(length as u64 - 12) as usize;
            match rng.below(4) {
                0 => damaged[at] ^= 1 << rng.below(8),
                1 => damaged[at] = rng.next() as u8,
                2 => damaged[at] = 0,
                _ => {
                    let end = (at + 4).min(damaged.len());
                    damaged[at..end].fill(0xFF);
                }
            }
        }
        repair_checksum(&mut damaged);
        match Romfs::new(damaged) {
            Ok(fs) => {
                accepted += 1;
                explore(&fs);
            }
            Err(_) => refused += 1,
        }
    }
    // Both outcomes must occur, or the damage does not test anything.
    assert!(accepted > 100 && refused > 100, "{accepted} {refused}");
}

#[test]
fn cut_off_and_random_images_are_refused() {
    let image = build(&sample()).unwrap();
    for length in [0, 1, 7, 8, 63, 64, 100, 4096, image.len() - 1] {
        assert!(Romfs::new(image[..length].to_vec()).is_err(), "{length}");
    }
    let mut rng = Rng(3);
    for _ in 0..2000 {
        let mut noise: Vec<u8> = (0..rng.below(9000)).map(|_| rng.next() as u8).collect();
        if noise.len() > 12 {
            noise[..8].copy_from_slice(b"FeRomfs\0");
            noise[8..12].copy_from_slice(&1u32.to_le_bytes());
            repair_checksum_if_possible(&mut noise);
        }
        assert!(Romfs::new(noise).is_err());
    }
}

fn repair_checksum_if_possible(image: &mut [u8]) {
    if image.len() >= 64 {
        repair_checksum(image);
    }
}

#[test]
fn a_directory_can_only_have_one_name() {
    // Two entries for one directory would let ".." and unmounting go wrong.
    let image = build(&[Entry::dir("a"), Entry::dir("b")]).unwrap();
    let mut damaged = image.clone();
    // Header, three inodes, then the entries of the root. Point "b" at "a".
    let second = 64 + 3 * 40 + 12;
    damaged[second + 8..second + 12].copy_from_slice(&2u32.to_le_bytes());
    repair_checksum(&mut damaged);
    assert_eq!(
        Romfs::new(damaged).err(),
        Some(RomfsError::Corrupt("directory with two names"))
    );
}

#[test]
fn as_the_root_of_a_system() {
    let image: &'static [u8] = Box::leak(build(&sample()).unwrap().into_boxed_slice());
    let fs = Arc::new(Romfs::new(image).unwrap());
    let vfs: Vfs<TestLock> =
        Vfs::new(fs, MountOptions::new("rom").read_only().allow_suid(), || 0).unwrap();
    let root = vfs.root_dir().unwrap();
    let user = Cred::new(1000, 1000);
    let ls = vfs.open_exec(&user, &root, "/bin/ls").unwrap();
    assert_eq!(read_all(&ls).unwrap(), pattern(70_000, 1));
    assert!(!ls.nosuid());
    assert_eq!(
        vfs.realpath(&user, &root, "/bin/cat").unwrap(),
        "/bin/coreutils"
    );
    assert_eq!(
        vfs.open(&user, &root, "/usr/share/one", open::READ, 0)
            .map(|_| ()),
        Err(Errno::EACCES)
    );
    assert_eq!(
        vfs.mkdir(&Cred::root(), &root, "/new", 0o755),
        Err(Errno::EROFS)
    );
    assert_eq!(root.readdir(0, &mut [0; 100]), Err(Errno::EBADF));
    let listing = vfs.open(&user, &root, "/", open::READ, 0).unwrap();
    assert_eq!(list(&listing, 100).len(), 5);
}
