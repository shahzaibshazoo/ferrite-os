//! Several file systems in one tree.

mod common;

use common::*;
use fe_abi::Errno;
use fe_abi::fs::open;
use fe_hal::fs::FileSystem;
use fe_vfs::{MountOptions, Vfs};

#[test]
fn walking_into_and_out_of_a_mount() {
    let s = sys();
    s.mkdir("/mnt").unwrap();
    s.write("/mnt/below", b"covered").unwrap();
    s.write("/top", b"top").unwrap();
    let under = s.vfs.stat(&s.su, &s.root, "/mnt", 0).unwrap();
    let fs = s.mount_tmpfs("/mnt");
    s.write("/mnt/inside", b"in").unwrap();
    s.mkdir("/mnt/d").unwrap();

    let over = s.vfs.stat(&s.su, &s.root, "/mnt", 0).unwrap();
    assert_eq!((under.dev, over.dev), (1, 2));
    assert_eq!(over.ino, fs.root());
    assert_eq!(s.names("/mnt"), ["d", "inside"]);
    assert_eq!(s.read("/mnt/../mnt/inside").unwrap(), b"in");
    assert_eq!(s.read("/mnt/d/../../top").unwrap(), b"top");
    assert_eq!(s.read("/mnt/../mnt/d/../inside").unwrap(), b"in");
    let d = s.chdir("/mnt/d");
    assert_eq!(d.path().unwrap(), "/mnt/d");
    assert_eq!(s.vfs.realpath(&s.su, &d, "..").unwrap(), "/mnt");
    assert_eq!(s.vfs.realpath(&s.su, &d, "../..").unwrap(), "/");
    assert_eq!(
        s.vfs.realpath(&s.su, &d, "../inside").unwrap(),
        "/mnt/inside"
    );
    drop(d);

    s.vfs.umount(&s.su, &s.root, "/mnt").unwrap();
    assert_eq!(s.read("/mnt/below").unwrap(), b"covered");
    assert_eq!(s.names("/mnt"), ["below"]);
    // The unmounted file system holds nothing that the Vfs forgot to release.
    assert_eq!(std::sync::Arc::strong_count(&fs), 1);
}

#[test]
fn busy_mounts_stay() {
    let s = sys();
    s.mkdir("/mnt").unwrap();
    s.mount_tmpfs("/mnt");
    let (su, cwd) = (&s.su, &s.root);
    s.write("/mnt/f", b"x").unwrap();
    s.mkdir("/mnt/d").unwrap();

    let file = s.open("/mnt/f", open::READ).unwrap();
    assert_eq!(s.vfs.umount(su, cwd, "/mnt"), Err(Errno::EBUSY));
    let copy = file.clone();
    drop(file);
    assert_eq!(s.vfs.umount(su, cwd, "/mnt"), Err(Errno::EBUSY));
    drop(copy);

    let inside = s.chdir("/mnt/d");
    assert_eq!(s.vfs.umount(su, cwd, "/mnt"), Err(Errno::EBUSY));
    assert_eq!(s.vfs.umount(su, &inside, ".."), Err(Errno::EBUSY));
    drop(inside);
    let root_of_it = s.chdir("/mnt");
    assert_eq!(s.vfs.umount(su, &root_of_it, "."), Err(Errno::EBUSY));
    drop(root_of_it);

    s.mount_tmpfs("/mnt/d");
    assert_eq!(s.vfs.umount(su, cwd, "/mnt"), Err(Errno::EBUSY));
    s.vfs.umount(su, cwd, "/mnt/d").unwrap();
    assert_eq!(s.vfs.umount(su, cwd, "/mnt/d"), Err(Errno::EINVAL));
    assert_eq!(s.vfs.umount(su, cwd, "/"), Err(Errno::EBUSY));
    assert_eq!(s.vfs.umount(su, cwd, "/missing"), Err(Errno::ENOENT));
    s.vfs.umount(su, cwd, "/mnt").unwrap();
}

#[test]
fn mounts_stack() {
    let s = sys();
    s.mkdir("/mnt").unwrap();
    s.mount_tmpfs("/mnt");
    s.write("/mnt/first", b"1").unwrap();
    s.mount_tmpfs("/mnt");
    s.write("/mnt/second", b"2").unwrap();
    assert_eq!(s.names("/mnt"), ["second"]);
    let cwd = s.chdir("/mnt");
    assert_eq!(s.vfs.realpath(&s.su, &cwd, "..").unwrap(), "/");
    assert_eq!(cwd.path().unwrap(), "/mnt");
    drop(cwd);
    s.vfs.umount(&s.su, &s.root, "/mnt").unwrap();
    assert_eq!(s.names("/mnt"), ["first"]);
    s.vfs.umount(&s.su, &s.root, "/mnt").unwrap();
    assert!(s.names("/mnt").is_empty());
}

#[test]
fn nothing_moves_or_links_between_mounts() {
    let s = sys();
    let (su, cwd) = (&s.su, &s.root);
    s.mkdir("/mnt").unwrap();
    s.mount_tmpfs("/mnt");
    s.write("/a", b"a").unwrap();
    s.write("/mnt/b", b"b").unwrap();
    assert_eq!(s.vfs.rename(su, cwd, "/a", "/mnt/a"), Err(Errno::EXDEV));
    assert_eq!(s.vfs.rename(su, cwd, "/mnt/b", "/b"), Err(Errno::EXDEV));
    assert_eq!(s.vfs.link(su, cwd, "/a", "/mnt/a"), Err(Errno::EXDEV));
    // A symbolic link may cross.
    s.vfs.symlink(su, cwd, "/a", "/mnt/a").unwrap();
    assert_eq!(s.read("/mnt/a").unwrap(), b"a");
}

#[test]
fn mount_points_cannot_be_removed_or_moved() {
    let s = sys();
    let (su, cwd) = (&s.su, &s.root);
    s.mkdir("/a").unwrap();
    s.mkdir("/a/mnt").unwrap();
    s.mkdir("/other").unwrap();
    s.mount_tmpfs("/a/mnt");
    s.write("/a/mnt/f", b"f").unwrap();
    assert_eq!(s.vfs.rmdir(su, cwd, "/a/mnt"), Err(Errno::EBUSY));
    assert_eq!(s.vfs.rename(su, cwd, "/a/mnt", "/x"), Err(Errno::EBUSY));
    assert_eq!(s.vfs.rename(su, cwd, "/other", "/a/mnt"), Err(Errno::EBUSY));
    assert_eq!(s.vfs.unlink(su, cwd, "/a/mnt"), Err(Errno::EISDIR));
    // Also not through a bind of the parent.
    s.mkdir("/view").unwrap();
    s.vfs
        .bind(su, cwd, "/a", "/view", MountOptions::new(""))
        .unwrap();
    assert!(s.names("/view/mnt").is_empty(), "binds are not recursive");
    assert_eq!(s.vfs.rmdir(su, cwd, "/view/mnt"), Err(Errno::EBUSY));
    // A directory above a mount point moves and takes the mount along.
    s.vfs.rename(su, cwd, "/a", "/b").unwrap();
    assert_eq!(s.read("/b/mnt/f").unwrap(), b"f");
    let targets: Vec<String> = s.vfs.mounts().into_iter().map(|m| m.target).collect();
    assert_eq!(targets, ["/", "/b/mnt", "/view"]);
    s.vfs.umount(su, cwd, "/b/mnt").unwrap();
    s.vfs.rmdir(su, cwd, "/b/mnt").unwrap();
}

#[test]
fn bind_mounts_show_a_directory_twice() {
    let s = sys();
    let (su, cwd) = (&s.su, &s.root);
    s.mkdir("/data").unwrap();
    s.mkdir("/etc").unwrap();
    let data = s.mount_tmpfs("/data");
    s.mkdir("/data/etc").unwrap();
    s.mkdir("/data/etc/sub").unwrap();
    s.write("/data/secret", b"s").unwrap();
    s.vfs
        .bind(su, cwd, "/data/etc", "/etc", MountOptions::new(""))
        .unwrap();
    s.write("/etc/conf", b"c").unwrap();
    assert_eq!(s.read("/data/etc/conf").unwrap(), b"c");
    let a = s.vfs.stat(su, cwd, "/etc/conf", 0).unwrap();
    let b = s.vfs.stat(su, cwd, "/data/etc/conf", 0).unwrap();
    assert_eq!((a.dev, a.ino), (b.dev, b.ino));

    // ".." leaves through the mount point, not to the parent of the source.
    assert_eq!(s.vfs.realpath(su, cwd, "/etc/..").unwrap(), "/");
    assert_eq!(s.vfs.stat(su, cwd, "/etc/../secret", 0), Err(Errno::ENOENT));
    let sub = s.chdir("/etc/sub");
    assert_eq!(sub.path().unwrap(), "/etc/sub");
    assert_eq!(s.vfs.realpath(su, &sub, "../..").unwrap(), "/");
    drop(sub);
    assert_eq!(s.chdir("/data/etc/sub").path().unwrap(), "/data/etc/sub");

    // One file system through two mounts still counts as two for moving.
    assert_eq!(
        s.vfs.rename(su, cwd, "/etc/conf", "/data/conf"),
        Err(Errno::EXDEV)
    );
    assert_eq!(s.vfs.umount(su, cwd, "/data"), Ok(()), "bind keeps working");
    assert_eq!(s.read("/etc/conf").unwrap(), b"c");
    assert!(s.names("/data").is_empty());
    s.vfs.umount(su, cwd, "/etc").unwrap();
    assert_eq!(std::sync::Arc::strong_count(&data), 1);

    s.write("/plain", b"").unwrap();
    assert_eq!(
        s.vfs.bind(su, cwd, "/plain", "/etc", MountOptions::new("")),
        Err(Errno::ENOTDIR)
    );
    assert_eq!(
        s.vfs.bind(su, cwd, "/etc", "/plain", MountOptions::new("")),
        Err(Errno::ENOTDIR)
    );
    assert_eq!(
        s.vfs.bind(su, cwd, "/etc", "/", MountOptions::new("")),
        Err(Errno::EBUSY)
    );
}

#[test]
fn a_directory_moved_out_of_a_bound_tree() {
    let s = sys();
    let (su, cwd) = (&s.su, &s.root);
    s.mkdir("/src").unwrap();
    s.mkdir("/src/d").unwrap();
    s.mkdir("/view").unwrap();
    s.vfs
        .bind(su, cwd, "/src", "/view", MountOptions::new(""))
        .unwrap();
    let d = s.chdir("/view/d");
    s.vfs.rename(su, cwd, "/src/d", "/elsewhere").unwrap();
    // There is no path to it through the bind any more, walking still ends.
    assert_eq!(d.path(), Err(Errno::ENOENT));
    assert!(s.vfs.stat(su, &d, "../../..", 0).is_ok());
}

#[test]
fn read_only_mounts_refuse_every_change() {
    let s = sys();
    let (su, cwd) = (&s.su, &s.root);
    s.mkdir("/src").unwrap();
    s.mkdir("/src/d").unwrap();
    s.write("/src/f", b"f").unwrap();
    s.mkdir("/ro").unwrap();
    s.vfs
        .bind(su, cwd, "/src", "/ro", MountOptions::new("").read_only())
        .unwrap();
    let v = &s.vfs;
    let erofs = Err(Errno::EROFS);
    assert_eq!(v.mkdir(su, cwd, "/ro/x", 0o755), erofs);
    assert_eq!(v.mkdir(su, cwd, "/ro/d", 0o755), Err(Errno::EEXIST));
    assert_eq!(v.rmdir(su, cwd, "/ro/d"), erofs);
    assert_eq!(v.unlink(su, cwd, "/ro/f"), erofs);
    assert_eq!(v.unlink(su, cwd, "/ro/none"), Err(Errno::ENOENT));
    assert_eq!(v.rename(su, cwd, "/ro/f", "/ro/g"), erofs);
    assert_eq!(v.symlink(su, cwd, "f", "/ro/l"), erofs);
    assert_eq!(v.link(su, cwd, "/ro/f", "/ro/l"), erofs);
    assert_eq!(v.chmod(su, cwd, "/ro/f", 0o777), erofs);
    assert_eq!(v.chown(su, cwd, "/ro/f", 1, 1), erofs);
    assert_eq!(v.utimens(su, cwd, "/ro/f", Some(0), Some(0)), erofs);
    assert_eq!(v.truncate(su, cwd, "/ro/f", 0), erofs);
    assert_eq!(s.open("/ro/f", open::WRITE).map(|_| ()), erofs);
    assert_eq!(
        s.open("/ro/new", open::WRITE | open::CREATE).map(|_| ()),
        erofs
    );
    assert_eq!(
        s.open("/ro/f", open::READ | open::CREATE).map(|_| ()),
        Ok(())
    );
    assert_eq!(v.statfs(su, cwd, "/ro").unwrap().flags & 1, 1);
    assert_eq!(v.statfs(su, cwd, "/src").unwrap().flags & 1, 0);
    assert_eq!(v.access(su, cwd, "/ro/f", fe_vfs::Access::WRITE), erofs);
    assert_eq!(s.read("/ro/f").unwrap(), b"f");

    // A bind of a read-only mount stays read-only.
    s.mkdir("/again").unwrap();
    v.bind(su, cwd, "/ro", "/again", MountOptions::new(""))
        .unwrap();
    assert_eq!(v.unlink(su, cwd, "/again/f"), erofs);
}

#[test]
fn set_user_id_is_honoured_only_where_allowed() {
    let fs = tmpfs(1 << 16);
    let vfs: Vfs<fe_hal::mock::TestLock> =
        Vfs::new(fs, MountOptions::new("").allow_suid(), || 0).unwrap();
    let root = vfs.root_dir().unwrap();
    let su = fe_vfs::Cred::root();
    vfs.open(&su, &root, "/su", open::WRITE | open::CREATE, 0o4755)
        .unwrap();
    vfs.mkdir(&su, &root, "/m", 0o755).unwrap();
    assert!(!vfs.open_exec(&su, &root, "/su").unwrap().nosuid());
    vfs.mount(&su, &root, "/m", tmpfs(1 << 16), MountOptions::new(""))
        .unwrap();
    vfs.open(&su, &root, "/m/su", open::WRITE | open::CREATE, 0o4755)
        .unwrap();
    assert!(vfs.open_exec(&su, &root, "/m/su").unwrap().nosuid());
}

#[test]
fn the_mount_table_is_listed() {
    let s = sys();
    let (su, cwd) = (&s.su, &s.root);
    s.mkdir("/tmp").unwrap();
    s.mkdir("/with space").unwrap();
    s.vfs
        .mount(su, cwd, "/tmp", tmpfs(1 << 16), MountOptions::new(""))
        .unwrap();
    s.vfs
        .mount(
            su,
            cwd,
            "/with space",
            tmpfs(1 << 16),
            MountOptions::new("/dev/usb0p1").read_only().allow_suid(),
        )
        .unwrap();
    assert_eq!(
        s.vfs.proc_mounts(),
        "root / tmpfs rw,nosuid 0 0\n\
         tmpfs /tmp tmpfs rw,nosuid 0 0\n\
         /dev/usb0p1 /with\\040space tmpfs ro 0 0\n"
    );
    s.vfs.sync().unwrap();
}
