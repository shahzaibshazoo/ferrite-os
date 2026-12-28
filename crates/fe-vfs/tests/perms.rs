//! Permissions for owner, group, others and root.

mod common;

use common::*;
use fe_abi::Errno;
use fe_abi::fs::{Stat, open};
use fe_abi::sys::GID_VIDEO;
use fe_vfs::{Access, Cred, KEEP_ID};

const ALICE: u32 = 1000;
const BOB: u32 = 1001;

fn alice() -> Cred {
    Cred::new(ALICE, ALICE)
}

fn bob() -> Cred {
    Cred::new(BOB, BOB)
}

/// "/home" owned by alice, "/tmp" shared with the sticky bit.
fn setup() -> Sys {
    let s = sys();
    s.mkdir("/home").unwrap();
    s.vfs.chown(&s.su, &s.root, "/home", ALICE, ALICE).unwrap();
    s.mkdir("/tmp").unwrap();
    s.vfs.chmod(&s.su, &s.root, "/tmp", 0o1777).unwrap();
    s
}

fn make(s: &Sys, cred: &Cred, path: &str, mode: u32) {
    s.vfs
        .open(cred, &s.root, path, open::WRITE | open::CREATE, mode)
        .unwrap();
}

fn stat(s: &Sys, path: &str) -> Stat {
    s.vfs.stat(&s.su, &s.root, path, 1).unwrap()
}

fn try_open(s: &Sys, cred: &Cred, path: &str, flags: u32) -> Result<(), Errno> {
    s.vfs.open(cred, &s.root, path, flags, 0).map(|_| ())
}

#[test]
fn file_modes_decide_who_reads_and_writes() {
    let s = setup();
    make(&s, &alice(), "/home/f", 0o640);
    let st = stat(&s, "/home/f");
    assert_eq!((st.uid, st.gid, st.mode), (ALICE, ALICE, 0o640));
    assert_eq!(try_open(&s, &alice(), "/home/f", open::WRITE), Ok(()));
    assert_eq!(
        try_open(&s, &bob(), "/home/f", open::READ),
        Err(Errno::EACCES)
    );
    let mut friend = bob();
    friend.groups.push(ALICE);
    assert_eq!(try_open(&s, &friend, "/home/f", open::READ), Ok(()));
    assert_eq!(
        try_open(&s, &friend, "/home/f", open::READ | open::WRITE),
        Err(Errno::EACCES)
    );
    s.vfs.chmod(&alice(), &s.root, "/home/f", 0o000).unwrap();
    assert_eq!(
        try_open(&s, &alice(), "/home/f", open::READ),
        Err(Errno::EACCES)
    );
    assert_eq!(try_open(&s, &s.su, "/home/f", open::WRITE), Ok(()));
}

#[test]
fn a_new_file_opens_for_writing_whatever_its_mode() {
    let s = setup();
    let node = s
        .vfs
        .open(
            &alice(),
            &s.root,
            "/home/ro",
            open::WRITE | open::CREATE | open::EXCL,
            0o400,
        )
        .unwrap();
    assert_eq!(node.write(0, b"once").unwrap().0, 4);
    assert_eq!(
        try_open(&s, &alice(), "/home/ro", open::WRITE),
        Err(Errno::EACCES)
    );
    assert_eq!(
        try_open(&s, &alice(), "/home/ro", open::WRITE | open::TRUNC),
        Err(Errno::EACCES)
    );
    assert_eq!(stat(&s, "/home/ro").size, 4);
}

#[test]
fn directories_need_search_read_and_write_separately() {
    let s = setup();
    s.mkdir("/home/d").unwrap();
    s.write("/home/d/f", b"x").unwrap();
    s.mkdir("/home/d/sub").unwrap();
    let mode = |m| s.vfs.chmod(&s.su, &s.root, "/home/d", m).unwrap();
    let bob = bob();
    let (v, cwd) = (&s.vfs, &s.root);

    // Search only: known names work, listing does not.
    mode(0o711);
    assert_eq!(try_open(&s, &bob, "/home/d/f", open::READ), Ok(()));
    assert_eq!(
        try_open(&s, &bob, "/home/d", open::READ),
        Err(Errno::EACCES)
    );
    assert!(v.chdir(&bob, cwd, "/home/d").is_ok());

    // Read only: listing works, nothing below does.
    mode(0o744);
    assert_eq!(try_open(&s, &bob, "/home/d", open::READ), Ok(()));
    for path in ["/home/d/f", "/home/d/.", "/home/d/..", "/home/d/sub/.."] {
        assert_eq!(v.stat(&bob, cwd, path, 0), Err(Errno::EACCES), "{path}");
    }
    assert_eq!(
        v.chdir(&bob, cwd, "/home/d").map(|_| ()),
        Err(Errno::EACCES)
    );

    // A missing search permission also applies relative to a held directory.
    mode(0o755);
    let held = v.chdir(&bob, cwd, "/home/d").unwrap();
    mode(0o700);
    assert_eq!(v.stat(&bob, &held, "f", 0), Err(Errno::EACCES));

    // No write permission: no change of names.
    mode(0o755);
    assert_eq!(v.unlink(&bob, cwd, "/home/d/f"), Err(Errno::EACCES));
    assert_eq!(v.rmdir(&bob, cwd, "/home/d/sub"), Err(Errno::EACCES));
    assert_eq!(v.mkdir(&bob, cwd, "/home/d/n", 0o755), Err(Errno::EACCES));
    assert_eq!(v.symlink(&bob, cwd, "f", "/home/d/n"), Err(Errno::EACCES));
    assert_eq!(
        v.link(&bob, cwd, "/home/d/f", "/home/d/n"),
        Err(Errno::EACCES)
    );
    assert_eq!(
        v.rename(&bob, cwd, "/home/d/f", "/tmp/f"),
        Err(Errno::EACCES)
    );
    assert_eq!(
        try_open(&s, &bob, "/home/d/n", open::WRITE | open::CREATE),
        Err(Errno::EACCES)
    );
    // What exists is still told apart from what does not.
    assert_eq!(v.mkdir(&bob, cwd, "/home/d/sub", 0o755), Err(Errno::EEXIST));
    assert_eq!(v.unlink(&bob, cwd, "/home/d/nothing"), Err(Errno::ENOENT));
}

#[test]
fn the_sticky_bit_protects_other_peoples_names() {
    let s = setup();
    let (v, cwd) = (&s.vfs, &s.root);
    make(&s, &alice(), "/tmp/a", 0o666);
    make(&s, &bob(), "/tmp/b", 0o666);
    v.mkdir(&alice(), cwd, "/tmp/adir", 0o777).unwrap();

    assert_eq!(v.unlink(&bob(), cwd, "/tmp/a"), Err(Errno::EPERM));
    assert_eq!(v.rmdir(&bob(), cwd, "/tmp/adir"), Err(Errno::EPERM));
    assert_eq!(
        v.rename(&bob(), cwd, "/tmp/a", "/tmp/mine"),
        Err(Errno::EPERM)
    );
    // Replacing is removing as well.
    assert_eq!(v.rename(&bob(), cwd, "/tmp/b", "/tmp/a"), Err(Errno::EPERM));
    v.rename(&bob(), cwd, "/tmp/b", "/tmp/b2").unwrap();
    v.unlink(&bob(), cwd, "/tmp/b2").unwrap();
    v.unlink(&alice(), cwd, "/tmp/a").unwrap();

    // The owner of the directory and root may remove anything.
    make(&s, &bob(), "/tmp/b", 0o600);
    v.chown(&s.su, cwd, "/tmp", ALICE, KEEP_ID).unwrap();
    v.unlink(&alice(), cwd, "/tmp/b").unwrap();
    v.rmdir(&s.su, cwd, "/tmp/adir").unwrap();
    assert!(s.names("/tmp").is_empty());
}

#[test]
fn moving_a_directory_elsewhere_needs_write_permission_on_it() {
    let s = setup();
    let (v, cwd) = (&s.vfs, &s.root);
    v.mkdir(&alice(), cwd, "/home/d", 0o555).unwrap();
    v.mkdir(&alice(), cwd, "/home/e", 0o755).unwrap();
    v.rename(&alice(), cwd, "/home/d", "/home/d2").unwrap();
    assert_eq!(
        v.rename(&alice(), cwd, "/home/d2", "/home/e/d"),
        Err(Errno::EACCES)
    );
}

#[test]
fn only_owner_and_root_change_attributes() {
    let s = setup();
    let (v, cwd) = (&s.vfs, &s.root);
    make(&s, &alice(), "/home/f", 0o666);
    assert_eq!(v.chmod(&bob(), cwd, "/home/f", 0o777), Err(Errno::EPERM));
    assert_eq!(
        v.utimens(&bob(), cwd, "/home/f", Some(1), Some(2)),
        Err(Errno::EPERM)
    );
    v.utimens(&alice(), cwd, "/home/f", Some(1), None).unwrap();
    v.utimens(&alice(), cwd, "/home/f", None, Some(2)).unwrap();
    let st = stat(&s, "/home/f");
    assert_eq!((st.atime, st.mtime), (1, 2));

    // The owner cannot give the file away, only change to a group of his own.
    assert_eq!(
        v.chown(&alice(), cwd, "/home/f", BOB, KEEP_ID),
        Err(Errno::EPERM)
    );
    assert_eq!(
        v.chown(&alice(), cwd, "/home/f", KEEP_ID, GID_VIDEO),
        Err(Errno::EPERM)
    );
    assert_eq!(
        v.chown(&bob(), cwd, "/home/f", KEEP_ID, BOB),
        Err(Errno::EPERM)
    );
    v.chown(&bob(), cwd, "/home/f", KEEP_ID, KEEP_ID).unwrap();
    let mut member = alice();
    member.groups.push(GID_VIDEO);
    v.chown(&member, cwd, "/home/f", ALICE, GID_VIDEO).unwrap();
    assert_eq!(stat(&s, "/home/f").gid, GID_VIDEO);

    // Set-group-id cannot be set for a group one is not in.
    v.chmod(&alice(), cwd, "/home/f", 0o2755).unwrap();
    assert_eq!(stat(&s, "/home/f").mode, 0o755);
    v.chmod(&member, cwd, "/home/f", 0o6755).unwrap();
    assert_eq!(stat(&s, "/home/f").mode, 0o6755);
    // A new owner does not inherit the special bits.
    v.chown(&s.su, cwd, "/home/f", BOB, BOB).unwrap();
    let st = stat(&s, "/home/f");
    assert_eq!((st.uid, st.gid, st.mode), (BOB, BOB, 0o755));
}

#[test]
fn set_group_id_directories_pass_on_their_group() {
    let s = setup();
    let (v, cwd) = (&s.vfs, &s.root);
    s.mkdir("/shared").unwrap();
    v.chown(&s.su, cwd, "/shared", KEEP_ID, 500).unwrap();
    v.chmod(&s.su, cwd, "/shared", 0o2777).unwrap();
    make(&s, &alice(), "/shared/f", 0o644);
    v.mkdir(&alice(), cwd, "/shared/d", 0o755).unwrap();
    assert_eq!(stat(&s, "/shared/f").gid, 500);
    let d = stat(&s, "/shared/d");
    assert_eq!((d.gid, d.mode), (500, 0o2755));
    make(&s, &alice(), "/shared/g", 0o2755);
    assert_eq!(stat(&s, "/shared/g").mode, 0o755);
}

#[test]
fn programs_need_execute_permission() {
    let s = setup();
    let (v, cwd) = (&s.vfs, &s.root);
    make(&s, &alice(), "/home/prog", 0o711);
    make(&s, &alice(), "/home/text", 0o644);
    let node = v.open_exec(&bob(), cwd, "/home/prog").unwrap();
    assert_eq!(node.read(0, &mut [0; 4]), Ok(0));
    assert!(node.nosuid());
    assert_eq!(
        v.open_exec(&bob(), cwd, "/home/text").map(|_| ()),
        Err(Errno::EACCES)
    );
    assert_eq!(
        v.open_exec(&s.su, cwd, "/home/text").map(|_| ()),
        Err(Errno::EACCES)
    );
    assert_eq!(
        v.open_exec(&s.su, cwd, "/home").map(|_| ()),
        Err(Errno::EACCES)
    );
    assert_eq!(v.access(&bob(), cwd, "/home/text", Access::READ), Ok(()));
    assert_eq!(
        v.access(&bob(), cwd, "/home/text", Access::WRITE),
        Err(Errno::EACCES)
    );
    assert_eq!(
        v.access(&bob(), cwd, "/home/no", Access::NONE),
        Err(Errno::ENOENT)
    );
}

#[test]
fn truncate_by_name_needs_write_permission() {
    let s = setup();
    s.write("/home/f", b"12345").unwrap();
    let (v, cwd) = (&s.vfs, &s.root);
    assert_eq!(v.truncate(&bob(), cwd, "/home/f", 0), Err(Errno::EACCES));
    assert_eq!(v.truncate(&s.su, cwd, "/home", 0), Err(Errno::EISDIR));
    v.truncate(&s.su, cwd, "/home/f", 2).unwrap();
    assert_eq!(s.read("/home/f").unwrap(), b"12");
}

#[test]
fn mounting_is_for_root() {
    let s = setup();
    let (v, cwd) = (&s.vfs, &s.root);
    let fs = tmpfs(1 << 16);
    let options = fe_vfs::MountOptions::new("");
    assert_eq!(
        v.mount(&alice(), cwd, "/tmp", fs, options),
        Err(Errno::EPERM)
    );
    assert_eq!(
        v.bind(&alice(), cwd, "/home", "/tmp", options),
        Err(Errno::EPERM)
    );
    assert_eq!(v.umount(&alice(), cwd, "/tmp"), Err(Errno::EPERM));
}
