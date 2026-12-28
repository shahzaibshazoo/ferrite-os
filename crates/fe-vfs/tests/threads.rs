//! Walks, renames and removals from several threads at once.

mod common;

use common::*;
use fe_abi::Errno;
use fe_abi::fs::open;

#[test]
fn walking_while_names_move() {
    let s = sys();
    for dir in ["/a", "/b", "/a/x", "/a/x/y", "/b/z"] {
        s.mkdir(dir).unwrap();
    }
    s.write("/a/x/y/f", b"f").unwrap();
    s.mkdir("/mnt").unwrap();

    let ok = [
        Errno::ENOENT,
        Errno::EINVAL,
        Errno::EEXIST,
        Errno::ENOTEMPTY,
    ];
    let allowed = |r: Result<(), Errno>| {
        if let Err(e) = r {
            assert!(ok.contains(&e) || e == Errno::EBUSY, "unexpected {e}");
        }
    };
    std::thread::scope(|scope| {
        for seed in 1..=3 {
            let s = &s;
            // Movers: they try to build loops, which must never work.
            scope.spawn(move || {
                const PATHS: [&str; 8] = [
                    "/a/x", "/b/x", "/a/x/y", "/b/y", "/b/z", "/a/z", "/a/x/y/z", "/b/x/z",
                ];
                let mut rng = Rng(seed * 77);
                for _ in 0..3000 {
                    let from = PATHS[rng.below(8) as usize];
                    let to = PATHS[rng.below(8) as usize];
                    allowed(s.vfs.rename(&s.su, &s.root, from, to));
                    if rng.below(10) == 0 {
                        allowed(s.mkdir(to));
                    }
                    if rng.below(10) == 0 {
                        allowed(s.vfs.rmdir(&s.su, &s.root, from));
                    }
                }
            });
        }
        for seed in 1..=3 {
            let s = &s;
            // Walkers: they keep handles and ask where they are.
            scope.spawn(move || {
                let mut rng = Rng(seed * 991);
                let mut cwd = s.chdir("/");
                for _ in 0..6000 {
                    const STEPS: [&str; 8] = ["a", "b", "x", "y", "z", "..", "..", "/a/x"];
                    let step = STEPS[rng.below(8) as usize];
                    if let Ok(next) = s.vfs.chdir(&s.su, &cwd, step) {
                        cwd = next;
                    }
                    match cwd.path() {
                        Ok(path) => assert!(path.len() < 100, "a loop: {path}"),
                        Err(e) => assert_eq!(e, Errno::ENOENT),
                    }
                    let found = s.vfs.open(&s.su, &cwd, "y/f", open::READ, 0);
                    if let Ok(node) = found {
                        assert_eq!(read_all(&node).unwrap(), b"f");
                    }
                }
            });
        }
        scope.spawn(|| {
            for _ in 0..500 {
                let fs = tmpfs(1 << 16);
                s.vfs
                    .mount(&s.su, &s.root, "/mnt", fs, fe_vfs::MountOptions::new(""))
                    .unwrap();
                // Fails while a walker is inside, which is fine.
                while let Err(e) = s.vfs.umount(&s.su, &s.root, "/mnt") {
                    assert_eq!(e, Errno::EBUSY);
                    std::thread::yield_now();
                }
            }
        });
        scope.spawn(|| {
            for _ in 0..3000 {
                allowed(s.write("/mnt/t", b"t"));
                allowed(s.vfs.stat(&s.su, &s.root, "/mnt/..", 0).map(|_| ()));
                s.vfs.mounts();
            }
        });
    });
}

/// Replacing a file or a link by renaming over it must never leave a moment in
/// which the name is missing.
#[test]
fn a_name_that_is_replaced_never_goes_missing() {
    let s = sys();
    s.write("/one", b"1").unwrap();
    s.write("/two", b"2").unwrap();
    s.write("/config", b"1").unwrap();
    s.vfs.symlink(&s.su, &s.root, "one", "/current").unwrap();
    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for i in 0..4000 {
                let (data, target) = if i % 2 == 0 {
                    (b"2", "two")
                } else {
                    (b"1", "one")
                };
                s.write("/config.new", data).unwrap();
                s.vfs
                    .rename(&s.su, &s.root, "/config.new", "/config")
                    .unwrap();
                s.vfs
                    .symlink(&s.su, &s.root, target, "/current.new")
                    .unwrap();
                s.vfs
                    .rename(&s.su, &s.root, "/current.new", "/current")
                    .unwrap();
            }
            done.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        for _ in 0..4 {
            scope.spawn(|| {
                while !done.load(std::sync::atomic::Ordering::SeqCst) {
                    for path in ["/config", "/current"] {
                        let data = s.read(path).unwrap_or_else(|e| panic!("{path}: {e}"));
                        assert!(data == b"1" || data == b"2", "{path}: {data:?}");
                        s.vfs.stat(&s.su, &s.root, path, 0).unwrap();
                        s.vfs.chmod(&s.su, &s.root, path, 0o644).unwrap();
                    }
                }
            });
        }
    });
    // Every replaced file has been freed: the root, four names and no more.
    assert_eq!(alive(&s.rootfs, 20_000).len(), 5);
}

#[test]
fn everything_can_be_shared_between_threads() {
    fn shared<T: Send + Sync>() {}
    use fe_hal::mock::TestLock;
    shared::<fe_vfs::Vfs<TestLock>>();
    shared::<fe_vfs::Node<TestLock>>();
    shared::<fe_vfs::TmpFs<TestLock>>();
    shared::<fe_vfs::NodeFs<TestLock>>();
    shared::<fe_vfs::BlockCache<TestLock>>();
    shared::<fe_vfs::Partition>();
    shared::<fe_vfs::romfs::Romfs<&'static [u8]>>();
}
