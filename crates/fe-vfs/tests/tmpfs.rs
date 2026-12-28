//! tmpfs and directory listings.

mod common;

use common::*;
use fe_abi::Errno;
use fe_abi::fs::{FileType, open};
use fe_hal::fs::{FileSystem, NewNode};
use std::collections::{BTreeMap, HashSet};

#[test]
fn files_are_sparse_and_read_zeros_in_holes() {
    let s = sys();
    let f = s
        .open("/f", open::READ | open::WRITE | open::CREATE)
        .unwrap();
    f.write(10_000, b"far").unwrap();
    let st = f.stat().unwrap();
    assert_eq!((st.size, st.allocated), (10_003, 4096));
    let data = read_all(&f).unwrap();
    assert_eq!(&data[10_000..], b"far");
    assert!(data[..10_000].iter().all(|&b| b == 0));
    // A terabyte of nothing costs nothing.
    f.truncate(1 << 40).unwrap();
    assert_eq!(f.stat().unwrap().allocated, 4096);
    let mut buf = [1; 8];
    assert_eq!(f.read((1 << 40) - 4, &mut buf), Ok(4));
    assert_eq!(buf[..4], [0; 4]);
    assert_eq!(f.read(u64::MAX, &mut buf), Ok(0));
    assert_eq!(f.write(u64::MAX - 1, b"ab"), Err(Errno::EFBIG));
    assert_eq!(f.truncate(u64::MAX), Err(Errno::EFBIG));
}

#[test]
fn shrinking_and_growing_does_not_bring_data_back() {
    let s = sys();
    let f = s
        .open("/f", open::READ | open::WRITE | open::CREATE)
        .unwrap();
    f.write(0, &[7; 9000]).unwrap();
    f.truncate(5000).unwrap();
    assert_eq!(f.stat().unwrap().allocated, 8192);
    f.truncate(9000).unwrap();
    let data = read_all(&f).unwrap();
    assert!(data[..5000].iter().all(|&b| b == 7));
    assert!(data[5000..].iter().all(|&b| b == 0));
    f.truncate(0).unwrap();
    assert_eq!(f.stat().unwrap().allocated, 0);
}

#[test]
fn random_writes_and_truncates_match_a_vector() {
    let s = sys();
    let f = s
        .open("/f", open::READ | open::WRITE | open::CREATE)
        .unwrap();
    let mut model: Vec<u8> = Vec::new();
    let mut rng = Rng(99);
    for step in 0..2000 {
        let at = rng.below(30_000) as usize;
        if rng.below(5) == 0 {
            f.truncate(at as u64).unwrap();
            model.resize(at, 0);
        } else {
            let data = vec![step as u8 | 1; rng.below(9000) as usize];
            f.write(at as u64, &data).unwrap();
            if !data.is_empty() {
                model.resize(model.len().max(at + data.len()), 0);
                model[at..at + data.len()].copy_from_slice(&data);
            }
        }
        if step % 50 == 0 {
            assert_eq!(read_all(&f).unwrap(), model, "step {step}");
        }
    }
    assert_eq!(read_all(&f).unwrap(), model);
}

#[test]
fn the_size_limit_holds_and_space_comes_back() {
    let s = sys();
    s.mkdir("/t").unwrap();
    let fs = tmpfs(16 * 4096);
    s.vfs
        .mount(
            &s.su,
            &s.root,
            "/t",
            fs.clone(),
            fe_vfs::MountOptions::new(""),
        )
        .unwrap();
    let f = s.open("/t/f", open::WRITE | open::CREATE).unwrap();
    // Metadata of "/t/f" takes part of the first page, so 15 full pages fit.
    assert_eq!(f.write(0, &[1; 20 * 4096]).unwrap().0, 15 * 4096);
    assert_eq!(f.write(15 * 4096, b"x"), Err(Errno::ENOSPC));
    assert_eq!(f.stat().unwrap().size, 15 * 4096);
    // Writing over what is there needs no space.
    assert_eq!(f.write(100, b"x").unwrap().0, 1);
    let info = fs.statfs().unwrap();
    assert_eq!(info.total_bytes, 16 * 4096);
    assert!(info.free_bytes < 4096);
    assert_eq!(fe_abi::sys::text(&info.fs_type), "tmpfs");

    // An open file keeps its space until it is closed.
    s.vfs.unlink(&s.su, &s.root, "/t/f").unwrap();
    assert!(fs.statfs().unwrap().free_bytes < 4096);
    assert_eq!(s.write("/t/g", b"x"), Err(Errno::ENOSPC));
    drop(f);
    assert!(fs.statfs().unwrap().free_bytes > 15 * 4096);
    s.write("/t/g", b"x").unwrap();
    s.vfs.unlink(&s.su, &s.root, "/t/g").unwrap();
    assert_eq!(fs.statfs().unwrap().free_bytes, 16 * 4096);
}

#[test]
fn the_number_of_files_is_limited() {
    let s = sys();
    s.mkdir("/t").unwrap();
    let fs = tmpfs(512 * 1024);
    s.vfs
        .mount(
            &s.su,
            &s.root,
            "/t",
            fs.clone(),
            fe_vfs::MountOptions::new(""),
        )
        .unwrap();
    s.write("/t/a", b"").unwrap();
    let mut made = 1;
    let error = loop {
        match s.vfs.link(&s.su, &s.root, "/t/a", &format!("/t/l{made}")) {
            Ok(()) => made += 1,
            Err(e) => break e,
        }
    };
    // The root and 1023 names.
    assert_eq!((error, made), (Errno::ENOSPC, 1023));
    assert_eq!(s.write("/t/b", b""), Err(Errno::ENOSPC));
    s.vfs.unlink(&s.su, &s.root, "/t/l1").unwrap();
    s.write("/t/b", b"").unwrap();
    assert_eq!(fs.statfs().unwrap().free_inodes, 0);
}

#[test]
fn hard_links_share_one_file() {
    let s = sys();
    let (v, su, cwd) = (&s.vfs, &s.su, &s.root);
    s.write("/a", b"one").unwrap();
    v.link(su, cwd, "/a", "/b").unwrap();
    s.write("/b", b"two").unwrap();
    assert_eq!(s.read("/a").unwrap(), b"two");
    assert_eq!(v.stat(su, cwd, "/a", 0).unwrap().nlink, 2);
    // Moving one name of a file onto the other does nothing.
    v.rename(su, cwd, "/a", "/b").unwrap();
    assert_eq!(s.names("/"), ["a", "b"]);
    v.unlink(su, cwd, "/a").unwrap();
    assert_eq!(v.stat(su, cwd, "/b", 0).unwrap().nlink, 1);
    s.mkdir("/d").unwrap();
    assert_eq!(v.link(su, cwd, "/d", "/e"), Err(Errno::EPERM));
    // A link to a link is a second name of the link itself.
    v.symlink(su, cwd, "b", "/s").unwrap();
    v.link(su, cwd, "/s", "/s2").unwrap();
    assert_eq!(v.stat(su, cwd, "/s2", 1).unwrap().kind, FileType::Symlink);
}

#[test]
fn directory_link_counts_and_times() {
    let s = sys();
    let (v, su, cwd) = (&s.vfs, &s.su, &s.root);
    let stat = |p: &str| v.stat(su, cwd, p, 0).unwrap();
    s.mkdir("/a").unwrap();
    s.mkdir("/b").unwrap();
    s.mkdir("/a/x").unwrap();
    assert_eq!((stat("/").nlink, stat("/a").nlink), (4, 3));
    let before = stat("/b");
    v.rename(su, cwd, "/a/x", "/b/x").unwrap();
    assert_eq!((stat("/a").nlink, stat("/b").nlink), (2, 3));
    assert!(stat("/b").mtime > before.mtime);
    let created = stat("/b/x").mtime;
    s.write("/b/x/f", b"1").unwrap();
    assert!(stat("/b/x").mtime > created);
    v.chmod(su, cwd, "/b/x/f", 0o600).unwrap();
    let f = stat("/b/x/f");
    assert!(f.ctime > f.mtime);
}

#[test]
fn records_are_packed_and_small_buffers_are_refused() {
    let s = sys();
    s.write("/a", b"").unwrap();
    s.mkdir("/a-directory-with-a-longer-name").unwrap();
    s.vfs.symlink(&s.su, &s.root, "a", "/l").unwrap();
    let dir = s.open("/", open::READ).unwrap();
    let mut buf = [0xAA; 256];
    let (used, cookie) = dir.readdir(0, &mut buf).unwrap();
    let entries = records(&buf[..used]);
    let kinds: Vec<(&str, u8)> = entries.iter().map(|e| (e.0.as_str(), e.2)).collect();
    assert_eq!(
        kinds,
        [
            ("a", FileType::File as u8),
            ("a-directory-with-a-longer-name", FileType::Dir as u8),
            ("l", FileType::Symlink as u8)
        ]
    );
    assert_eq!(dir.readdir(cookie, &mut buf), Ok((0, cookie)));
    // One record of "a" takes 24 bytes.
    assert_eq!(dir.readdir(0, &mut buf[..23]), Err(Errno::EINVAL));
    let (used, next) = dir.readdir(0, &mut buf[..24]).unwrap();
    assert_eq!(used, 24);
    // The next one does not fit: an error, not the end.
    assert_eq!(dir.readdir(next, &mut buf[..24]), Err(Errno::EINVAL));
    assert_eq!(list(&dir, 56).len(), 3);
    let file = s.open("/a", open::READ).unwrap();
    assert_eq!(file.readdir(0, &mut buf), Err(Errno::ENOTDIR));
}

#[test]
fn deleting_while_listing_removes_everything() {
    let s = sys();
    s.mkdir("/d").unwrap();
    for i in 0..500 {
        s.write(&format!("/d/file-{i}"), b"").unwrap();
    }
    let dir = s.open("/d", open::READ).unwrap();
    let mut buf = [0; 200];
    let mut cookie = 0;
    let mut seen = 0;
    loop {
        let (used, next) = dir.readdir(cookie, &mut buf).unwrap();
        if used == 0 {
            break;
        }
        cookie = next;
        for (name, ..) in records(&buf[..used]) {
            s.vfs.unlink(&s.su, &s.root, &format!("/d/{name}")).unwrap();
            seen += 1;
        }
    }
    assert_eq!(seen, 500);
    s.vfs.rmdir(&s.su, &s.root, "/d").unwrap();
}

#[test]
fn entries_that_stay_are_listed_exactly_once() {
    let s = sys();
    s.mkdir("/d").unwrap();
    for i in 0..300 {
        s.write(&format!("/d/stays-{i}"), b"").unwrap();
    }
    for i in 0..300 {
        s.write(&format!("/d/goes-{i}"), b"").unwrap();
    }
    let dir = s.open("/d", open::READ).unwrap();
    let mut buf = [0; 128];
    let mut cookie = 0;
    let mut rng = Rng(7);
    let mut count: BTreeMap<String, u32> = BTreeMap::new();
    let mut added = 0;
    let mut gone = HashSet::new();
    loop {
        let (used, next) = dir.readdir(cookie, &mut buf).unwrap();
        if used == 0 {
            break;
        }
        cookie = next;
        for (name, ..) in records(&buf[..used]) {
            assert!(!gone.contains(&name), "{name} was listed after removal");
            *count.entry(name).or_default() += 1;
        }
        let victim = format!("goes-{}", rng.below(300));
        if gone.insert(victim.clone()) {
            s.vfs
                .unlink(&s.su, &s.root, &format!("/d/{victim}"))
                .unwrap();
        }
        if added < 100 {
            s.write(&format!("/d/new-{added}"), b"").unwrap();
            added += 1;
        }
    }
    assert!(count.values().all(|&n| n == 1));
    assert_eq!(
        count.keys().filter(|n| n.starts_with("stays-")).count(),
        300
    );
}

#[test]
fn renaming_within_a_directory_does_not_list_twice() {
    let s = sys();
    s.mkdir("/d").unwrap();
    for i in 0..50 {
        s.write(&format!("/d/{i}"), b"").unwrap();
    }
    let dir = s.open("/d", open::READ).unwrap();
    let mut buf = [0; 24];
    let mut cookie = 0;
    let mut seen = 0;
    loop {
        let (used, next) = dir.readdir(cookie, &mut buf).unwrap();
        if used == 0 {
            break;
        }
        cookie = next;
        seen += 1;
        assert!(seen <= 50, "the listing does not end");
        let name = records(&buf[..used])[0].0.clone();
        s.vfs
            .rename(
                &s.su,
                &s.root,
                &format!("/d/{name}"),
                &format!("/d/{name}.bak"),
            )
            .unwrap();
    }
    assert_eq!(seen, 50);
}

#[test]
fn the_file_system_alone_checks_names_and_kinds() {
    let fs = tmpfs(1 << 16);
    let node = fe_hal::fs::NewNode::default();
    let dir = fs.mkdir(1, "d", node).unwrap();
    let file = fs.create(1, "f", node).unwrap();
    for bad in ["", ".", "..", "a/b"] {
        assert_eq!(fs.create(1, bad, node), Err(Errno::EINVAL), "{bad:?}");
    }
    assert_eq!(fs.create(file, "x", node), Err(Errno::ENOTDIR));
    assert_eq!(fs.lookup(file, "x"), Err(Errno::ENOTDIR));
    assert_eq!(fs.unlink(1, "d", 0), Err(Errno::EISDIR));
    assert_eq!(fs.rmdir(1, "f", 0), Err(Errno::ENOTDIR));
    let below = fs.mkdir(dir, "e", node).unwrap();
    assert_eq!(fs.rename(1, "d", below, "d", 0), Err(Errno::EINVAL));
    assert_eq!(fs.rename(1, "d", 1, "f", 0), Err(Errno::ENOTDIR));
    assert_eq!(fs.rename(1, "f", 1, "d", 0), Err(Errno::EISDIR));
    // Calls on inodes that do not exist are errors, not panics.
    assert_eq!(fs.read(999, 0, &mut [0]), Err(Errno::ENOENT));
    fs.hold(999);
    fs.forget(999);
    fs.forget(1);
    assert!(fs.stat(1).is_ok());
}

/// Any user can make links in /tmp, so their targets must not be free memory.
#[test]
fn long_link_targets_count_against_the_size_limit() {
    let fs = tmpfs(4 * 4096);
    let node = NewNode {
        mode: 0o777,
        uid: 1,
        gid: 1,
        now: 2,
    };
    let long = "x".repeat(4096);
    // Each 4096-byte symlink also charges its inode and name, so 3 fit in 16 KiB.
    for name in ["a", "b", "c"] {
        fs.symlink(1, name, &long, node).unwrap();
    }
    assert!(fs.statfs().unwrap().free_bytes < 4096);
    assert_eq!(fs.symlink(1, "d", &long, node), Err(Errno::ENOSPC));
    let before = fs.statfs().unwrap().free_bytes;
    fs.unlink(1, "a", 3).unwrap();
    let after = fs.statfs().unwrap().free_bytes;
    assert!(after > before + 4096);
    fs.symlink(1, "d", &long, node).unwrap();
    // A held link keeps its inode and target bytes until the last user is gone.
    let ino = fs.lookup(1, "d").unwrap();
    let held_before = fs.statfs().unwrap().free_bytes;
    fs.hold(ino);
    fs.unlink(1, "d", 4).unwrap();
    let unlinked = fs.statfs().unwrap().free_bytes;
    assert!(unlinked > held_before && unlinked < held_before + 4096);
    fs.forget(ino);
    assert!(fs.statfs().unwrap().free_bytes > unlinked + 4096);
}

#[test]
fn names_inodes_and_short_symlinks_count_against_the_budget() {
    let fs = tmpfs(4 * 4096);
    let node = NewNode {
        mode: 0o777,
        uid: 1,
        gid: 1,
        now: 2,
    };
    let mut created = 0usize;
    let err = loop {
        let name = format!("n{created:03}-{}", "a".repeat(200));
        let target = "t".repeat(120);
        match fs.symlink(1, &name, &target, node) {
            Ok(_) => created += 1,
            Err(e) => break e,
        }
        assert!(
            created < 200,
            "budget did not stop short symlinks and long names"
        );
    };
    assert_eq!(err, Errno::ENOSPC);
    assert!(created > 0);
    // Removing all symlinks restores the full byte budget.
    for i in 0..created {
        let name = format!("n{i:03}-{}", "a".repeat(200));
        fs.unlink(1, &name, 3).unwrap();
    }
    assert_eq!(fs.statfs().unwrap().free_bytes, 4 * 4096);
}

#[test]
fn custom_page_source_limits_and_frees_pages() {
    use fe_vfs::{PageSource, TmpFs};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct CappedPages {
        limit: usize,
        live: AtomicUsize,
        room: AtomicBool,
    }

    impl PageSource for CappedPages {
        fn alloc(&self) -> fe_abi::Result<*mut u8> {
            let mut cur = self.live.load(Ordering::SeqCst);
            loop {
                if cur >= self.limit {
                    return Err(Errno::ENOMEM);
                }
                match self
                    .live
                    .compare_exchange(cur, cur + 1, Ordering::SeqCst, Ordering::SeqCst)
                {
                    Ok(_) => break,
                    Err(next) => cur = next,
                }
            }
            let page = vec![0u8; fe_abi::PAGE_SIZE].into_boxed_slice();
            Ok(Box::into_raw(page) as *mut u8)
        }

        unsafe fn free(&self, ptr: *mut u8) {
            // SAFETY: `ptr` came from `Box::into_raw` on a `PAGE_SIZE` slice.
            unsafe {
                drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(
                    ptr,
                    fe_abi::PAGE_SIZE,
                )));
            }
            self.live.fetch_sub(1, Ordering::SeqCst);
        }

        fn has_room(&self) -> bool {
            self.room.load(Ordering::SeqCst)
        }
    }

    let source = Arc::new(CappedPages {
        limit: 2,
        live: AtomicUsize::new(0),
        room: AtomicBool::new(true),
    });
    let root = NewNode {
        mode: 0o755,
        uid: 0,
        gid: 0,
        now: 1,
    };
    let fs = TmpFs::<fe_hal::mock::TestLock>::with_pages(16 * 4096, root, source.clone());
    let f = fs.create(1, "f", root).unwrap();
    // Only 2 pages available from the page source, even though TmpFs limit is 16 pages.
    assert_eq!(fs.write(f, 0, &[9u8; 3 * 4096], 2), Ok(2 * 4096));
    assert_eq!(source.live.load(Ordering::SeqCst), 2);
    assert_eq!(fs.write(f, 2 * 4096, b"z", 3), Err(Errno::ENOMEM));
    // Metadata growth also stops when `has_room` returns false.
    source.room.store(false, Ordering::SeqCst);
    assert_eq!(fs.create(1, "g", root), Err(Errno::ENOMEM));
    assert_eq!(fs.symlink(1, "s", "target", root), Err(Errno::ENOMEM));
    source.room.store(true, Ordering::SeqCst);
    // Truncating and unlinking return every page to the source.
    fs.truncate(f, 4096, 4).unwrap();
    assert_eq!(source.live.load(Ordering::SeqCst), 1);
    fs.unlink(1, "f", 5).unwrap();
    assert_eq!(source.live.load(Ordering::SeqCst), 0);
    assert_eq!(fs.statfs().unwrap().free_bytes, 16 * 4096);
}

#[test]
fn rename_and_hard_links_respect_the_byte_budget() {
    let fs = tmpfs(4096);
    let node = NewNode {
        mode: 0o644,
        uid: 1,
        gid: 1,
        now: 1,
    };
    let a = fs.create(1, "a", node).unwrap();
    let mut links = 0usize;
    let err = loop {
        let name = format!("h{links:02}-{}", "b".repeat(120));
        match fs.link(a, 1, &name, 2) {
            Ok(()) => links += 1,
            Err(e) => break e,
        }
        assert!(links < 50, "hard links bypassed byte budget");
    };
    assert_eq!(err, Errno::ENOSPC);
    assert!(links > 0);
    // Renaming a short name to a much longer name must fail with ENOSPC when full.
    let long_name = "r".repeat(250);
    assert_eq!(fs.rename(1, "a", 1, &long_name, 3), Err(Errno::ENOSPC));
    assert_eq!(fs.lookup(1, "a"), Ok(a));
    for i in 0..links {
        let name = format!("h{i:02}-{}", "b".repeat(120));
        fs.unlink(1, &name, 4).unwrap();
    }
    fs.unlink(1, "a", 5).unwrap();
    assert_eq!(fs.statfs().unwrap().free_bytes, 4096);
}

#[test]
fn rename_checks_page_room_even_without_extra_bytes() {
    use fe_vfs::{PageSource, TmpFs};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct ToggleRoom(AtomicBool);
    impl PageSource for ToggleRoom {
        fn alloc(&self) -> fe_abi::Result<*mut u8> {
            let page = vec![0u8; fe_abi::PAGE_SIZE].into_boxed_slice();
            Ok(Box::into_raw(page) as *mut u8)
        }
        unsafe fn free(&self, ptr: *mut u8) {
            // SAFETY: `ptr` came from `Box::into_raw` on a `PAGE_SIZE` slice.
            unsafe {
                drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(
                    ptr,
                    fe_abi::PAGE_SIZE,
                )));
            }
        }
        fn has_room(&self) -> bool {
            self.0.load(Ordering::SeqCst)
        }
    }

    let source = Arc::new(ToggleRoom(AtomicBool::new(true)));
    let root = NewNode {
        mode: 0o755,
        uid: 0,
        gid: 0,
        now: 1,
    };
    let fs = TmpFs::<fe_hal::mock::TestLock>::with_pages(16 * 4096, root, source.clone());
    let d1 = fs.mkdir(1, "d1", root).unwrap();
    let d2 = fs.mkdir(1, "d2", root).unwrap();
    let f = fs.create(d1, "longname", root).unwrap();
    // Moving into an empty directory with a shorter or equal name has extra == 0,
    // but still allocates BTreeMap nodes and must be refused when has_room() is false.
    source.0.store(false, Ordering::SeqCst);
    assert_eq!(fs.rename(d1, "longname", d2, "a", 2), Err(Errno::ENOMEM));
    assert_eq!(
        fs.rename(d1, "longname", d2, "longname", 2),
        Err(Errno::ENOMEM)
    );
    assert_eq!(fs.lookup(d1, "longname"), Ok(f));
    assert_eq!(fs.lookup(d2, "a"), Err(Errno::ENOENT));
    source.0.store(true, Ordering::SeqCst);
    fs.rename(d1, "longname", d2, "a", 3).unwrap();
    assert_eq!(fs.lookup(d2, "a"), Ok(f));
}

#[test]
fn symlink_checks_name_and_dir_before_budget_and_room() {
    use fe_vfs::{PageSource, TmpFs};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct ToggleRoom(AtomicBool);
    impl PageSource for ToggleRoom {
        fn alloc(&self) -> fe_abi::Result<*mut u8> {
            let page = vec![0u8; fe_abi::PAGE_SIZE].into_boxed_slice();
            Ok(Box::into_raw(page) as *mut u8)
        }
        unsafe fn free(&self, ptr: *mut u8) {
            // SAFETY: `ptr` came from `Box::into_raw` on a `PAGE_SIZE` slice.
            unsafe {
                drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(
                    ptr,
                    fe_abi::PAGE_SIZE,
                )));
            }
        }
        fn has_room(&self) -> bool {
            self.0.load(Ordering::SeqCst)
        }
    }

    let source = Arc::new(ToggleRoom(AtomicBool::new(true)));
    let root = NewNode {
        mode: 0o755,
        uid: 0,
        gid: 0,
        now: 1,
    };
    let fs = TmpFs::<fe_hal::mock::TestLock>::with_pages(4096, root, source.clone());
    let f = fs.create(1, "existing", root).unwrap();
    // Fill remaining byte budget completely with a file page or long names.
    let mut i = 0usize;
    while fs
        .symlink(1, &format!("s{i:02}"), &"x".repeat(200), root)
        .is_ok()
    {
        i += 1;
    }
    let long = "a".repeat(fe_abi::fs::NAME_MAX + 1);
    // When budget is full (ENOSPC), EEXIST/ENAMETOOLONG/EINVAL/ENOTDIR must win.
    assert_eq!(fs.symlink(1, "existing", "t", root), Err(Errno::EEXIST));
    assert_eq!(fs.symlink(1, &long, "t", root), Err(Errno::ENAMETOOLONG));
    assert_eq!(fs.symlink(1, "a/b", "t", root), Err(Errno::EINVAL));
    assert_eq!(fs.symlink(f, "child", "t", root), Err(Errno::ENOTDIR));

    // When has_room() is false (ENOMEM), the same errors must still win.
    source.0.store(false, Ordering::SeqCst);
    assert_eq!(fs.symlink(1, "existing", "t", root), Err(Errno::EEXIST));
    assert_eq!(fs.symlink(1, &long, "t", root), Err(Errno::ENAMETOOLONG));
    assert_eq!(fs.symlink(1, "a/b", "t", root), Err(Errno::EINVAL));
    assert_eq!(fs.symlink(f, "child", "t", root), Err(Errno::ENOTDIR));
}
