//! NodeFs as `/dev` and `/proc`.

mod common;

use common::*;
use fe_abi::Errno;
use fe_abi::fs::{FileType, STAT_NOFOLLOW, open};
use fe_hal::fs::FileSystem;
use fe_hal::mock::TestLock;
use fe_vfs::{Cred, Entry, MountOptions, NodeFs, Numbered, NumberedFile, Perm};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

struct Processes(Mutex<Vec<u64>>);

const FILES: [NumberedFile; 3] = [
    NumberedFile {
        name: "status",
        mode: 0o444,
        link: false,
    },
    NumberedFile {
        name: "environ",
        mode: 0o400,
        link: false,
    },
    NumberedFile {
        name: "cwd",
        mode: 0o777,
        link: true,
    },
];

impl Numbered for Processes {
    fn numbers(&self) -> Vec<u64> {
        self.0.lock().unwrap().clone()
    }
    fn owner(&self, number: u64) -> Option<(u32, u32)> {
        self.numbers()
            .contains(&number)
            .then(|| (number as u32 * 10, 5))
    }
    fn files(&self) -> &[NumberedFile] {
        &FILES
    }
    fn read(&self, number: u64, name: &str) -> fe_abi::Result<Vec<u8>> {
        Ok(format!("{name} of {number}\n").into_bytes())
    }
    fn readlink(&self, _number: u64, _name: &str) -> fe_abi::Result<String> {
        Ok("/dev".to_string())
    }
}

fn devices() -> (Sys, Arc<NodeFs<TestLock>>) {
    let s = sys();
    s.mkdir("/dev").unwrap();
    let dev = Arc::new(NodeFs::new("devfs", 42));
    dev.add("null", Perm::new(0o666), Entry::CharDevice(0x103))
        .unwrap();
    dev.add("usb0", Perm::new(0o600), Entry::BlockDevice(0x800))
        .unwrap();
    dev.add("pts", Perm::new(0o755), Entry::Dir).unwrap();
    dev.add(
        "pts/0",
        Perm::owned(0o620, 1000, 5),
        Entry::CharDevice(0x8800),
    )
    .unwrap();
    dev.add("stdout", Perm::new(0o777), Entry::Symlink("tty".into()))
        .unwrap();
    s.vfs
        .mount_special(
            &s.su,
            &s.root,
            "/dev",
            dev.clone(),
            MountOptions::new("devfs"),
        )
        .unwrap();
    (s, dev)
}

#[test]
fn device_nodes_give_their_number() {
    let (s, _dev) = devices();
    let null = s.open("/dev/null", open::WRITE | open::TRUNC).unwrap();
    assert_eq!(
        (null.kind(), null.device()),
        (FileType::CharDev, Some(0x103))
    );
    assert_eq!(null.clone().device(), Some(0x103));
    // The kernel serves devices itself.
    assert_eq!(null.write(0, b"x"), Err(Errno::ENXIO));
    assert_eq!(null.truncate(0), Err(Errno::EINVAL));
    let disk = s.open("/dev/usb0", open::READ).unwrap();
    assert_eq!(
        (disk.kind(), disk.device()),
        (FileType::BlockDev, Some(0x800))
    );
    let user = Cred::new(1000, 1000);
    let v = &s.vfs;
    assert_eq!(
        v.open(&user, &s.root, "/dev/usb0", open::READ, 0)
            .map(|_| ()),
        Err(Errno::EACCES)
    );
    assert!(v.open(&user, &s.root, "/dev/pts/0", open::WRITE, 0).is_ok());
    assert_eq!(s.names("/dev"), ["null", "pts", "stdout", "usb0"]);
    assert_eq!(v.readlink(&s.su, &s.root, "/dev/stdout").unwrap(), "tty");
}

#[test]
fn a_device_node_outside_a_special_mount_has_no_power() {
    let (s, dev) = devices();
    s.mkdir("/plain").unwrap();
    s.vfs
        .mount(&s.su, &s.root, "/plain", dev, MountOptions::new(""))
        .unwrap();
    let node = s.open("/plain/usb0", open::READ).unwrap();
    assert_eq!((node.kind(), node.device()), (FileType::BlockDev, None));
}

#[test]
fn binds_keep_the_devices() {
    let (s, _dev) = devices();
    s.mkdir("/jail").unwrap();
    s.vfs
        .bind(&s.su, &s.root, "/dev", "/jail", MountOptions::new(""))
        .unwrap();
    assert_eq!(
        s.open("/jail/null", open::READ).unwrap().device(),
        Some(0x103)
    );
}

#[test]
fn programs_cannot_change_the_entries() {
    let (s, _dev) = devices();
    let (v, su, cwd) = (&s.vfs, &s.su, &s.root);
    let eperm = Err(Errno::EPERM);
    assert_eq!(s.mkdir("/dev/x"), eperm);
    assert_eq!(s.write("/dev/x", b""), eperm);
    assert_eq!(v.unlink(su, cwd, "/dev/null"), eperm);
    assert_eq!(v.rmdir(su, cwd, "/dev/pts"), eperm);
    assert_eq!(v.rename(su, cwd, "/dev/null", "/dev/x"), eperm);
    assert_eq!(v.symlink(su, cwd, "null", "/dev/x"), eperm);
    assert_eq!(v.link(su, cwd, "/dev/null", "/dev/x"), eperm);
    // Owner and mode can change, as for a terminal at login.
    v.chown(su, cwd, "/dev/pts/0", 1001, 5).unwrap();
    v.chmod(su, cwd, "/dev/pts/0", 0o600).unwrap();
    let st = v.stat(su, cwd, "/dev/pts/0", 0).unwrap();
    assert_eq!((st.uid, st.gid, st.mode), (1001, 5, 0o600));
}

#[test]
fn entries_come_and_go() {
    let (s, dev) = devices();
    assert_eq!(
        dev.add("null", Perm::new(0), Entry::Dir),
        Err(Errno::EEXIST)
    );
    assert_eq!(
        dev.add("no/dir", Perm::new(0), Entry::Dir),
        Err(Errno::ENOENT)
    );
    assert_eq!(
        dev.add("null/x", Perm::new(0), Entry::Dir),
        Err(Errno::ENOTDIR)
    );
    assert_eq!(
        dev.add("a/..", Perm::new(0), Entry::Dir),
        Err(Errno::EINVAL)
    );
    assert_eq!(dev.remove("no"), Err(Errno::ENOENT));

    let held = s.open("/dev/pts/0", open::READ).unwrap();
    let inside = s.chdir("/dev/pts");
    dev.remove("pts").unwrap();
    assert!(!s.exists("/dev/pts"));
    assert_eq!(held.device(), Some(0x8800));
    assert_eq!(held.stat().unwrap().nlink, 0);
    assert_eq!(s.vfs.stat(&s.su, &inside, "0", 0), Err(Errno::ENOENT));
    let ino = held.ino();
    drop(held);
    drop(inside);
    assert_eq!(dev.stat(ino), Err(Errno::ENOENT));
}

fn proc() -> (Sys, Arc<NodeFs<TestLock>>, Arc<Processes>) {
    let (s, _) = devices();
    s.mkdir("/proc").unwrap();
    let proc = Arc::new(NodeFs::new("proc", 42));
    let opened = AtomicU32::new(0);
    proc.add(
        "uptime",
        Perm::new(0o444),
        Entry::file(move || {
            let n = opened.fetch_add(1, Ordering::Relaxed);
            Ok(format!("{}", n).repeat(3000).into_bytes())
        }),
    )
    .unwrap();
    proc.add(
        "self",
        Perm::new(0o777),
        Entry::link_with(|| Ok("7".to_string())),
    )
    .unwrap();
    let processes = Arc::new(Processes(Mutex::new(vec![30, 7, 1])));
    proc.set_numbered("", processes.clone()).unwrap();
    s.vfs
        .mount_special(
            &s.su,
            &s.root,
            "/proc",
            proc.clone(),
            MountOptions::new("proc"),
        )
        .unwrap();
    (s, proc, processes)
}

#[test]
fn a_generated_file_keeps_the_content_of_the_opening() {
    let (s, proc, _) = proc();
    assert_eq!(
        s.vfs.stat(&s.su, &s.root, "/proc/uptime", 0).unwrap().size,
        0
    );
    let first = s.open("/proc/uptime", open::READ).unwrap();
    let second = s.open("/proc/uptime", open::READ).unwrap();
    assert_eq!(read_all(&first).unwrap(), "0".repeat(3000).into_bytes());
    assert_eq!(read_all(&second).unwrap(), "1".repeat(3000).into_bytes());
    assert_eq!(read_all(&first.clone()).unwrap()[0], b'0');
    // Root passes the mode check and still cannot write.
    assert_eq!(
        s.open("/proc/uptime", open::WRITE).map(|_| ()),
        Err(Errno::EACCES)
    );
    let ino = first.ino();
    assert_eq!(proc.write(ino, 0, b"x", 0), Err(Errno::EPERM));
}

#[test]
fn numbered_directories_follow_the_callback() {
    let (s, _proc, processes) = proc();
    let v = &s.vfs;
    assert_eq!(s.names("/proc"), ["1", "30", "7", "self", "uptime"]);
    assert_eq!(s.names("/proc/7"), ["cwd", "environ", "status"]);
    assert_eq!(s.read("/proc/30/status").unwrap(), b"status of 30\n");
    assert_eq!(s.read("/proc/self/status").unwrap(), b"status of 7\n");
    let st = v.stat(&s.su, &s.root, "/proc/30/environ", 0).unwrap();
    assert_eq!((st.uid, st.gid, st.mode), (300, 5, 0o400));
    let user = Cred::new(70, 70);
    assert!(
        v.open(&user, &s.root, "/proc/7/environ", open::READ, 0)
            .is_ok()
    );
    assert_eq!(
        v.open(&user, &s.root, "/proc/30/environ", open::READ, 0)
            .map(|_| ()),
        Err(Errno::EACCES)
    );
    // The link of a process can be followed out of the file system.
    assert_eq!(
        v.realpath(&s.su, &s.root, "/proc/7/cwd/null").unwrap(),
        "/dev/null"
    );
    assert_eq!(
        v.stat(&s.su, &s.root, "/proc/7/cwd", STAT_NOFOLLOW)
            .unwrap()
            .kind,
        FileType::Symlink
    );
    for gone in [
        "/proc/8",
        "/proc/07",
        "/proc/+7",
        "/proc/99999999999999999999",
    ] {
        assert!(!s.exists(gone), "{gone}");
    }
    assert_eq!(
        s.open("/proc/7/status/x", open::READ).map(|_| ()),
        Err(Errno::ENOTDIR)
    );
    assert_eq!(v.chmod(&s.su, &s.root, "/proc/7", 0o777), Err(Errno::EPERM));

    let cwd = s.chdir("/proc/30");
    assert_eq!(cwd.path().unwrap(), "/proc/30");
    let open_status = s.open("/proc/30/status", open::READ).unwrap();
    processes.0.lock().unwrap().retain(|&n| n != 30);
    assert_eq!(v.stat(&s.su, &cwd, "status", 0), Err(Errno::ENOENT));
    assert!(!s.exists("/proc/30"));
    // What was open keeps what it saw.
    assert_eq!(read_all(&open_status).unwrap(), b"status of 30\n");
}

#[test]
fn listing_numbers_continues_across_changes() {
    let (s, _proc, processes) = proc();
    *processes.0.lock().unwrap() = (1..=100).collect();
    let dir = s.open("/proc", open::READ).unwrap();
    let mut buf = [0; 64];
    let mut cookie = 0;
    let mut seen = Vec::new();
    loop {
        let (used, next) = dir.readdir(cookie, &mut buf).unwrap();
        if used == 0 {
            break;
        }
        cookie = next;
        for (name, ..) in records(&buf[..used]) {
            if let Ok(n) = name.parse::<u64>() {
                // The process exits as soon as it has been seen.
                processes.0.lock().unwrap().retain(|&p| p != n);
            }
            seen.push(name);
        }
    }
    assert_eq!(seen.len(), 102);
    assert_eq!(seen[..3], ["uptime", "self", "1"]);
    assert_eq!(seen[101], "100");
}

#[test]
fn proc_mounts_can_come_from_the_vfs() {
    let (s, proc, _) = proc();
    let vfs = s.vfs.clone();
    proc.add(
        "mounts",
        Perm::new(0o444),
        Entry::file(move || Ok(vfs.proc_mounts().into_bytes())),
    )
    .unwrap();
    let text = String::from_utf8(s.read("/proc/mounts").unwrap()).unwrap();
    assert!(text.contains("proc /proc proc rw,nosuid 0 0\n"), "{text}");
    assert!(text.contains("devfs /dev devfs rw,nosuid 0 0\n"), "{text}");
}
