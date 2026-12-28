//! Path walking, symbolic links and the open flags.

mod common;

use common::*;
use fe_abi::Errno;
use fe_abi::fs::{FileType, NAME_MAX, PATH_MAX, STAT_NOFOLLOW, open};
use fe_hal::fs::FileSystem;

#[test]
fn slashes_dots_and_dotdot() {
    let s = sys();
    s.mkdir("/a").unwrap();
    s.mkdir("/a/b/").unwrap();
    s.write("/a/b/f", b"hi").unwrap();
    for path in [
        "/a/b/f",
        "//a///b//f",
        "/a/./b/./f",
        "/a/b/../b/f",
        "/../../a/b/f",
        "a/b/f",
        "./a/../a/b/f",
    ] {
        assert_eq!(s.read(path).unwrap(), b"hi", "{path}");
    }
    let b = s.chdir("/a/b");
    let stat = |p: &str| s.vfs.stat(&s.su, &b, p, 0);
    assert_eq!(stat("f").unwrap().size, 2);
    assert_eq!(stat("../b/f").unwrap().size, 2);
    assert_eq!(stat("../../a/b/f").unwrap().size, 2);
    assert_eq!(stat(".").unwrap().kind, FileType::Dir);
    assert_eq!(stat("..").unwrap().ino, stat("/a").unwrap().ino);
    assert_eq!(stat("/..").unwrap().ino, stat("/").unwrap().ino);
    assert_eq!(b.path().unwrap(), "/a/b");
    assert_eq!(s.root.path().unwrap(), "/");
}

#[test]
fn trailing_slash_asks_for_a_directory() {
    let s = sys();
    s.mkdir("/d").unwrap();
    s.write("/f", b"x").unwrap();
    s.vfs.symlink(&s.su, &s.root, "d", "/to_d").unwrap();
    s.vfs.symlink(&s.su, &s.root, "f", "/to_f").unwrap();

    let stat = |p: &str, flags| s.vfs.stat(&s.su, &s.root, p, flags).map(|st| st.kind);
    assert_eq!(stat("/f/", 0), Err(Errno::ENOTDIR));
    assert_eq!(stat("/f/.", 0), Err(Errno::ENOTDIR));
    assert_eq!(stat("/f/x", 0), Err(Errno::ENOTDIR));
    assert_eq!(stat("/to_f/", 0), Err(Errno::ENOTDIR));
    assert_eq!(stat("/to_d/", STAT_NOFOLLOW), Ok(FileType::Dir));
    assert_eq!(stat("/to_d", STAT_NOFOLLOW), Ok(FileType::Symlink));
    assert_eq!(s.open("/f/", open::READ).unwrap_err(), Errno::ENOTDIR);
    assert_eq!(
        s.open("/new/", open::WRITE | open::CREATE).unwrap_err(),
        Errno::EISDIR
    );
    assert!(!s.exists("/new"));

    let su = &s.su;
    let cwd = &s.root;
    assert_eq!(s.vfs.unlink(su, cwd, "/f/"), Err(Errno::ENOTDIR));
    assert_eq!(s.vfs.rmdir(su, cwd, "/to_d/"), Err(Errno::ENOTDIR));
    assert_eq!(s.vfs.rename(su, cwd, "/f/", "/g"), Err(Errno::ENOTDIR));
    assert_eq!(s.vfs.rename(su, cwd, "/f", "/g/"), Err(Errno::ENOTDIR));
    assert_eq!(s.vfs.symlink(su, cwd, "x", "/new/"), Err(Errno::ENOENT));
    assert_eq!(s.vfs.link(su, cwd, "/f", "/new/"), Err(Errno::ENOENT));
    s.vfs.mkdir(su, cwd, "/made/", 0o755).unwrap();
    s.vfs.rename(su, cwd, "/made/", "/moved/").unwrap();
    s.vfs.rmdir(su, cwd, "/moved/").unwrap();
    assert_eq!(s.names("/"), ["d", "f", "to_d", "to_f"]);
}

#[test]
fn dots_and_root_as_the_last_name_of_a_change() {
    let s = sys();
    s.mkdir("/d").unwrap();
    s.mkdir("/d/e").unwrap();
    let (su, cwd) = (&s.su, &s.root);
    for path in ["/", "/d/.", "/d/e/..", "/d"] {
        assert_eq!(s.mkdir(path), Err(Errno::EEXIST), "{path}");
    }
    assert_eq!(s.vfs.rmdir(su, cwd, "/d/e/."), Err(Errno::EINVAL));
    assert_eq!(s.vfs.rmdir(su, cwd, "/d/e/.."), Err(Errno::ENOTEMPTY));
    assert_eq!(s.vfs.rmdir(su, cwd, "/"), Err(Errno::EBUSY));
    assert_eq!(s.vfs.unlink(su, cwd, "/d/."), Err(Errno::EISDIR));
    assert_eq!(s.vfs.unlink(su, cwd, "/"), Err(Errno::EISDIR));
    assert_eq!(s.vfs.rename(su, cwd, "/d/.", "/x"), Err(Errno::EBUSY));
    assert_eq!(s.vfs.rename(su, cwd, "/d", "/d/.."), Err(Errno::EBUSY));
    assert_eq!(s.vfs.rename(su, cwd, "/", "/x"), Err(Errno::EBUSY));
}

#[test]
fn names_and_paths_have_limits() {
    let s = sys();
    let long = "n".repeat(NAME_MAX);
    s.write(&long, b"").unwrap();
    assert!(s.exists(&long));
    let longer = "n".repeat(NAME_MAX + 1);
    assert_eq!(s.write(&longer, b""), Err(Errno::ENAMETOOLONG));
    assert_eq!(s.mkdir(&longer), Err(Errno::ENAMETOOLONG));
    assert_eq!(
        s.open(&format!("/{longer}/x"), open::READ).unwrap_err(),
        Errno::ENAMETOOLONG
    );
    let just = "./".repeat(PATH_MAX / 2);
    assert_eq!(just.len(), PATH_MAX);
    assert!(s.exists(&just));
    assert_eq!(
        s.open(&format!("{just}."), open::READ).unwrap_err(),
        Errno::ENAMETOOLONG
    );
    assert_eq!(s.open("", open::READ).unwrap_err(), Errno::ENOENT);
    assert_eq!(s.open("a\0b", open::READ).unwrap_err(), Errno::EINVAL);
}

#[test]
fn symbolic_links_are_followed_from_where_they_are() {
    let s = sys();
    let (su, cwd) = (&s.su, &s.root);
    s.mkdir("/a").unwrap();
    s.mkdir("/a/b").unwrap();
    s.write("/a/target", b"T").unwrap();
    s.vfs.symlink(su, cwd, "../target", "/a/b/rel").unwrap();
    s.vfs.symlink(su, cwd, "/a/target", "/a/b/abs").unwrap();
    s.vfs.symlink(su, cwd, "a/b", "/dirlink").unwrap();
    for path in ["/a/b/rel", "/a/b/abs", "/dirlink/rel", "/dirlink/../target"] {
        assert_eq!(s.read(path).unwrap(), b"T", "{path}");
    }
    // ".." after a link leaves the directory the link leads to.
    assert_eq!(
        s.vfs.realpath(su, cwd, "/dirlink/..").unwrap(),
        "/a".to_string()
    );
    assert_eq!(
        s.vfs.realpath(su, cwd, "/dirlink/abs").unwrap(),
        "/a/target"
    );
    assert_eq!(s.vfs.realpath(su, cwd, "/dirlink").unwrap(), "/a/b");
    assert_eq!(s.vfs.readlink(su, cwd, "/dirlink").unwrap(), "a/b");
    assert_eq!(s.vfs.readlink(su, cwd, "/a/b/rel").unwrap(), "../target");
    assert_eq!(s.vfs.readlink(su, cwd, "/a"), Err(Errno::EINVAL));
    assert_eq!(s.vfs.symlink(su, cwd, "", "/e"), Err(Errno::ENOENT));
    assert_eq!(s.vfs.symlink(su, cwd, "x", "/a"), Err(Errno::EEXIST));
    let stat = s.vfs.stat(su, cwd, "/dirlink", STAT_NOFOLLOW).unwrap();
    assert_eq!((stat.kind, stat.size), (FileType::Symlink, 3));
}

#[test]
fn loops_and_chains_end_after_sixteen_links() {
    let s = sys();
    let (su, cwd) = (&s.su, &s.root);
    s.vfs.symlink(su, cwd, "self", "/self").unwrap();
    s.vfs.symlink(su, cwd, "b", "/a").unwrap();
    s.vfs.symlink(su, cwd, "a", "/b").unwrap();
    s.vfs.symlink(su, cwd, "/a/x", "/deep").unwrap();
    for path in ["/self", "/a", "/self/x", "/deep"] {
        assert_eq!(
            s.open(path, open::READ).unwrap_err(),
            Errno::ELOOP,
            "{path}"
        );
    }
    s.write("/l0", b"end").unwrap();
    for i in 1..=17 {
        s.vfs
            .symlink(su, cwd, &format!("l{}", i - 1), &format!("/l{i}"))
            .unwrap();
    }
    assert_eq!(s.read("/l16").unwrap(), b"end");
    assert_eq!(s.read("/l17").unwrap_err(), Errno::ELOOP);
    // The links of the whole path count together.
    s.mkdir("/d").unwrap();
    s.vfs.symlink(su, cwd, ".", "/d/here").unwrap();
    assert!(s.exists(&format!("/d/{}", "here/".repeat(16))));
    assert_eq!(
        s.open(&format!("/d/{}", "here/".repeat(17)), open::READ)
            .unwrap_err(),
        Errno::ELOOP
    );
}

#[test]
fn open_flags() {
    let s = sys();
    let (su, cwd) = (&s.su, &s.root);
    assert_eq!(s.open("/f", open::READ).unwrap_err(), Errno::ENOENT);
    let excl = open::WRITE | open::CREATE | open::EXCL;
    s.open("/f", excl).unwrap().write(0, b"abc").unwrap();
    assert_eq!(s.open("/f", excl).unwrap_err(), Errno::EEXIST);
    // CREATE alone keeps what is there, TRUNC empties it.
    s.open("/f", open::WRITE | open::CREATE).unwrap();
    assert_eq!(s.read("/f").unwrap(), b"abc");
    s.open("/f", open::WRITE | open::TRUNC).unwrap();
    assert_eq!(s.read("/f").unwrap(), b"");

    assert_eq!(
        s.open("/f", open::READ | open::TRUNC).unwrap_err(),
        Errno::EINVAL
    );
    assert_eq!(s.open("/f", 1 << 20).unwrap_err(), Errno::EINVAL);
    assert_eq!(
        s.open("/x", open::CREATE | open::DIRECTORY).unwrap_err(),
        Errno::EINVAL
    );
    assert_eq!(
        s.open("/f", open::READ | open::DIRECTORY).unwrap_err(),
        Errno::ENOTDIR
    );
    assert_eq!(s.open("/", open::WRITE).unwrap_err(), Errno::EISDIR);
    assert_eq!(
        s.open("/", open::READ | open::CREATE).unwrap_err(),
        Errno::EISDIR
    );
    let dir = s.open("/", open::READ | open::DIRECTORY).unwrap();
    assert_eq!(dir.read(0, &mut [0]), Err(Errno::EISDIR));

    s.vfs.symlink(su, cwd, "made", "/dangling").unwrap();
    // EXCL does not follow, plain CREATE makes the target.
    assert_eq!(s.open("/dangling", excl).unwrap_err(), Errno::EEXIST);
    assert!(!s.exists("/made"));
    assert_eq!(s.open("/dangling", open::READ).unwrap_err(), Errno::ENOENT);
    s.write("/dangling", b"via").unwrap();
    assert_eq!(s.read("/made").unwrap(), b"via");
    assert_eq!(
        s.open("/dangling", open::READ | open::NOFOLLOW)
            .unwrap_err(),
        Errno::ELOOP
    );
    assert_eq!(
        s.open("/dangling", open::READ | open::NOFOLLOW | open::DIRECTORY)
            .unwrap_err(),
        Errno::ENOTDIR
    );

    let w = s.open("/f", open::WRITE).unwrap();
    assert_eq!(w.read(0, &mut [0]), Err(Errno::EBADF));
    let r = s.open("/f", open::READ).unwrap();
    assert_eq!(r.write(0, b"x"), Err(Errno::EBADF));
    assert_eq!(r.truncate(0), Err(Errno::EINVAL));
}

#[test]
fn append_goes_to_the_end() {
    let s = sys();
    let flags = open::WRITE | open::APPEND | open::CREATE;
    let one = s.open("/log", flags).unwrap();
    let two = s.open("/log", flags).unwrap();
    assert_eq!(one.write(0, b"aa"), Ok((2, 2)));
    assert_eq!(two.write(0, b"bb"), Ok((2, 4)));
    assert_eq!(one.write(77, b"cc"), Ok((2, 6)));
    assert_eq!(s.read("/log").unwrap(), b"aabbcc");
    assert_eq!(one.write(0, b""), Ok((0, 0)));
}

#[test]
fn an_open_file_outlives_its_name() {
    let s = sys();
    let (su, cwd) = (&s.su, &s.root);
    s.write("/f", b"keep").unwrap();
    let node = s.open("/f", open::READ | open::WRITE).unwrap();
    let ino = node.ino();
    let second = node.clone();
    s.vfs.unlink(su, cwd, "/f").unwrap();
    assert!(!s.exists("/f"));
    drop(node);
    assert_eq!(read_all(&second).unwrap(), b"keep");
    second.write(4, b"ing").unwrap();
    assert_eq!(second.stat().unwrap().nlink, 0);
    drop(second);
    assert_eq!(s.rootfs.stat(ino), Err(Errno::ENOENT));
}

#[test]
fn a_removed_working_directory_holds_nothing_new() {
    let s = sys();
    let (su, cwd) = (&s.su, &s.root);
    s.mkdir("/p").unwrap();
    s.mkdir("/p/d").unwrap();
    let d = s.chdir("/p/d");
    let ino = d.ino();
    s.vfs.rmdir(su, cwd, "/p/d").unwrap();
    assert_eq!(d.path(), Err(Errno::ENOENT));
    assert_eq!(
        s.vfs.mkdir(su, &d, "x", 0o755),
        Err(Errno::ENOENT),
        "nothing can be made in it"
    );
    assert_eq!(
        s.vfs
            .open(su, &d, "x", open::WRITE | open::CREATE, 0o600)
            .unwrap_err(),
        Errno::ENOENT
    );
    assert_eq!(s.vfs.symlink(su, &d, "t", "x"), Err(Errno::ENOENT));
    assert!(s.vfs.stat(su, &d, ".", 0).is_ok());
    assert_eq!(s.vfs.realpath(su, &d, "."), Err(Errno::ENOENT));
    // ".." still leads to where it was.
    assert_eq!(s.vfs.realpath(su, &d, "..").unwrap(), "/p");
    // A new directory of the same name is a different one.
    s.mkdir("/p/d").unwrap();
    assert_eq!(s.chdir("/p/d").path().unwrap(), "/p/d");
    assert_eq!(d.path(), Err(Errno::ENOENT));
    drop(d);
    assert_eq!(s.rootfs.stat(ino), Err(Errno::ENOENT));
}

#[test]
fn a_working_directory_follows_renames() {
    let s = sys();
    let (su, cwd) = (&s.su, &s.root);
    s.mkdir("/a").unwrap();
    s.mkdir("/a/b").unwrap();
    s.mkdir("/a/b/c").unwrap();
    s.mkdir("/x").unwrap();
    s.write("/x/marker", b"x").unwrap();
    let c = s.chdir("/a/b/c");
    s.vfs.rename(su, cwd, "/a/b", "/x/moved").unwrap();
    assert_eq!(c.path().unwrap(), "/x/moved/c");
    assert!(s.vfs.stat(su, &c, "../../marker", 0).is_ok());
    s.vfs.rename(su, cwd, "/x", "/a/y").unwrap();
    assert_eq!(c.path().unwrap(), "/a/y/moved/c");
}

#[test]
fn deep_trees_do_not_need_deep_stacks() {
    let thread = std::thread::Builder::new().stack_size(128 * 1024);
    let run = thread.spawn(|| {
        let s = sys();
        let mut at = s.chdir("/");
        for _ in 0..600 {
            s.vfs.mkdir(&s.su, &at, "d", 0o755).unwrap();
            at = s.vfs.chdir(&s.su, &at, "d").unwrap();
        }
        assert_eq!(at.path().unwrap(), "/d".repeat(600));
        // Deeper than a path can name.
        for _ in 0..2000 {
            s.vfs.mkdir(&s.su, &at, "d", 0o755).unwrap();
            at = s.vfs.chdir(&s.su, &at, "d").unwrap();
        }
        assert_eq!(at.path(), Err(Errno::ENAMETOOLONG));
        drop(at);
    });
    run.unwrap().join().unwrap();
}

#[test]
fn nothing_stays_held_after_use() {
    let s = sys();
    s.mkdir("/a").unwrap();
    s.mkdir("/a/b").unwrap();
    s.write("/a/b/f", b"1").unwrap();
    let (su, cwd) = (&s.su, &s.root);
    {
        let _f = s.open("/a/b/f", open::READ).unwrap();
        let _b = s.chdir("/a/b");
    }
    s.vfs.unlink(su, cwd, "/a/b/f").unwrap();
    s.vfs.rmdir(su, cwd, "/a/b").unwrap();
    s.vfs.rmdir(su, cwd, "/a").unwrap();
    assert_eq!(alive(&s.rootfs, 10), [1]);
}

#[test]
fn dir_cache_bounds_deep_tree_allocations() {
    use fe_hal::fs::NewNode;
    use fe_vfs::{Cred, MountOptions, TmpFs, Vfs};
    use std::sync::Arc;

    let fs = Arc::new(TmpFs::<fe_hal::mock::TestLock>::new(
        64 << 20,
        NewNode {
            mode: 0o755,
            uid: 0,
            gid: 0,
            now: 1,
        },
    ));
    let vfs = Vfs::<fe_hal::mock::TestLock>::new(fs, MountOptions::new("tmpfs"), || 1).unwrap();
    let su = Cred::root();
    let root = vfs.root_dir().unwrap();
    let mut at = root.clone();
    let mut depth = 0usize;
    let err = loop {
        if let Err(e) = vfs.mkdir(&su, &at, "d", 0o755) {
            break e;
        }
        match vfs.chdir(&su, &at, "d") {
            Ok(next) => {
                at = next;
                depth += 1;
            }
            Err(e) => break e,
        }
        assert!(depth < 20_000, "dir cache grew without bound to {depth}");
    };
    assert_eq!(err, Errno::ENOMEM);
    assert!(depth >= 2600, "deep tree cap too small: {depth}");
    drop(at);
    // After dropping the deep handle, walking again works.
    let again = vfs.chdir(&su, &root, "d").unwrap();
    drop(again);
}
