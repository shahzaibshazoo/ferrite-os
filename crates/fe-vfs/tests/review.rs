//! Cases found while reviewing: special nodes on disks, damaged listings,
//! races between calls and what is left to do when a file system is unmounted.

mod common;

use common::*;
use fe_abi::fs::{Stat, StatFs, open};
use fe_abi::{Errno, Result};
use fe_hal::fs::{DirEntry, FileSystem, FileType, Ino, NewNode, SetAttr};
use fe_hal::mock::TestLock;
use fe_vfs::{MountOptions, Vfs};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

type Hook = Box<dyn Fn(Ino) + Send + Sync>;

/// A tmpfs that records what happens and can act or lie in the middle of a call.
struct Spy {
    inner: Arc<Tmp>,
    events: Mutex<Vec<&'static str>>,
    on_hold: OnceLock<Hook>,
    on_set_attr: OnceLock<Hook>,
    /// Inode that claims to be a character device.
    device: AtomicU64,
    /// Listings begin with names that no directory may contain.
    bad_names: AtomicBool,
}

impl Spy {
    /// Also usable while a failed test unwinds.
    fn events(&self) -> std::sync::MutexGuard<'_, Vec<&'static str>> {
        self.events.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn spy() -> Arc<Spy> {
    Arc::new(Spy {
        inner: tmpfs(1 << 20),
        events: Mutex::new(Vec::new()),
        on_hold: OnceLock::new(),
        on_set_attr: OnceLock::new(),
        device: AtomicU64::new(0),
        bad_names: AtomicBool::new(false),
    })
}

impl FileSystem for Spy {
    fn root(&self) -> Ino {
        self.inner.root()
    }
    fn lookup(&self, dir: Ino, name: &str) -> Result<Ino> {
        self.inner.lookup(dir, name)
    }
    fn stat(&self, ino: Ino) -> Result<Stat> {
        let mut stat = self.inner.stat(ino)?;
        if ino == self.device.load(Ordering::SeqCst) {
            stat.kind = FileType::CharDev;
        }
        Ok(stat)
    }
    fn read(&self, ino: Ino, offset: u64, buf: &mut [u8]) -> Result<usize> {
        self.inner.read(ino, offset, buf)
    }
    fn write(&self, ino: Ino, offset: u64, buf: &[u8], now: i64) -> Result<usize> {
        self.inner.write(ino, offset, buf, now)
    }
    fn truncate(&self, ino: Ino, size: u64, now: i64) -> Result<()> {
        self.inner.truncate(ino, size, now)
    }
    fn create(&self, dir: Ino, name: &str, node: NewNode) -> Result<Ino> {
        self.inner.create(dir, name, node)
    }
    fn mkdir(&self, dir: Ino, name: &str, node: NewNode) -> Result<Ino> {
        self.inner.mkdir(dir, name, node)
    }
    fn unlink(&self, dir: Ino, name: &str, now: i64) -> Result<()> {
        self.inner.unlink(dir, name, now)
    }
    fn rmdir(&self, dir: Ino, name: &str, now: i64) -> Result<()> {
        self.inner.rmdir(dir, name, now)
    }
    fn rename(&self, dir: Ino, name: &str, new_dir: Ino, new_name: &str, now: i64) -> Result<()> {
        self.inner.rename(dir, name, new_dir, new_name, now)
    }
    fn readdir(
        &self,
        dir: Ino,
        cookie: u64,
        each: &mut dyn FnMut(DirEntry, u64) -> bool,
    ) -> Result<()> {
        if cookie == 0 && self.bad_names.load(Ordering::SeqCst) {
            for name in ["", ".", "..", "a/b", "a\0b"] {
                let entry = DirEntry {
                    ino: 99,
                    kind: FileType::File,
                    name: name.to_string(),
                };
                if !each(entry, 0) {
                    return Ok(());
                }
            }
        }
        self.inner.readdir(dir, cookie, each)
    }
    fn set_attr(&self, ino: Ino, attr: SetAttr, now: i64) -> Result<()> {
        // Only for a change of the mode alone, which is what chmod does.
        if attr.uid.is_none()
            && let Some(hook) = self.on_set_attr.get()
        {
            hook(ino);
        }
        self.inner.set_attr(ino, attr, now)
    }
    fn statfs(&self) -> Result<StatFs> {
        self.inner.statfs()
    }
    fn sync(&self) -> Result<()> {
        self.events().push("sync");
        self.inner.sync()
    }
    fn hold(&self, ino: Ino) {
        self.inner.hold(ino);
        self.events().push("hold");
        if let Some(hook) = self.on_hold.get() {
            hook(ino);
        }
    }
    fn forget(&self, ino: Ino) {
        self.events().push("forget");
        self.inner.forget(ino);
    }
}

fn mounted(s: &Sys) -> Arc<Spy> {
    let fs = spy();
    s.mkdir("/m").unwrap();
    s.vfs
        .mount(&s.su, &s.root, "/m", fs.clone(), MountOptions::new(""))
        .unwrap();
    fs
}

#[test]
fn a_device_node_on_a_disk_cannot_be_read_or_written() {
    let s = sys();
    let fs = mounted(&s);
    s.write("/m/dev", b"block numbers").unwrap();
    let ino = s.vfs.stat(&s.su, &s.root, "/m/dev", 0).unwrap().ino;
    fs.device.store(ino, Ordering::SeqCst);
    let node = s.open("/m/dev", open::READ | open::WRITE).unwrap();
    assert_eq!(node.device(), None);
    assert_eq!(node.read(0, &mut [0; 8]), Err(Errno::ENXIO));
    assert_eq!(node.write(0, b"x"), Err(Errno::ENXIO));
}

#[test]
fn names_that_cannot_exist_are_not_listed() {
    let s = sys();
    let fs = mounted(&s);
    s.write("/m/good", b"").unwrap();
    fs.bad_names.store(true, Ordering::SeqCst);
    assert_eq!(s.names("/m"), ["good"]);
}

#[test]
fn unmounting_writes_back_after_the_last_inode_is_let_go() {
    let s = sys();
    let fs = mounted(&s);
    s.mkdir("/m/d").unwrap();
    s.mkdir("/b").unwrap();
    s.vfs
        .bind(&s.su, &s.root, "/m/d", "/b", MountOptions::new(""))
        .unwrap();
    // The bound directory is removed: its inode is freed with the last mount.
    s.vfs.rmdir(&s.su, &s.root, "/m/d").unwrap();
    for target in ["/b", "/m"] {
        fs.events().clear();
        s.vfs.umount(&s.su, &s.root, target).unwrap();
        let events = fs.events();
        assert_eq!(events.last(), Some(&"sync"), "{target}: {events:?}");
    }
}

/// A program that renames all the time must not keep others from opening files.
#[test]
fn constant_renaming_cannot_starve_a_lookup() {
    for flags in [open::READ, 0] {
        let fs = spy();
        let vfs: Arc<Vfs<TestLock>> =
            Arc::new(Vfs::new(fs.clone(), MountOptions::new("spy"), || 0).unwrap());
        let su = fe_vfs::Cred::root();
        let root = vfs.root_dir().unwrap();
        for name in ["/wanted", "/a"] {
            vfs.open(&su, &root, name, open::WRITE | open::CREATE, 0o644)
                .unwrap();
        }
        let wanted = vfs.stat(&su, &root, "/wanted", 0).unwrap().ino;
        let holds = Arc::new(AtomicUsize::new(0));
        let movers = Arc::new(Mutex::new(Vec::new()));
        let (other, count, threads) = (vfs.clone(), holds.clone(), movers.clone());
        let hook: Hook = Box::new(move |ino| {
            let turn = count.fetch_add(usize::from(ino == wanted), Ordering::SeqCst);
            if ino != wanted || turn >= 200 {
                return;
            }
            // A rename right between the lookup and the check behind it. It runs
            // in another thread and gets a moment, so that nothing hangs when
            // the lookup keeps changes out.
            let vfs = other.clone();
            let mover = std::thread::spawn(move || {
                let su = fe_vfs::Cred::root();
                let root = vfs.root_dir().unwrap();
                let (from, to) = if turn % 2 == 0 {
                    ("/a", "/b")
                } else {
                    ("/b", "/a")
                };
                vfs.rename(&su, &root, from, to).unwrap();
            });
            for _ in 0..200 {
                if mover.is_finished() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            threads.lock().unwrap().push(mover);
        });
        assert!(fs.on_hold.set(hook).is_ok());
        match flags {
            0 => drop(vfs.chdir(&su, &root, "/wanted")),
            _ => drop(vfs.open(&su, &root, "/wanted", flags, 0).unwrap()),
        }
        let seen = holds.load(Ordering::SeqCst);
        for mover in std::mem::take(&mut *movers.lock().unwrap()) {
            mover.join().unwrap();
        }
        assert!(seen < 20, "{seen} tries with flags {flags}");
    }
}

/// Appending and truncating at the same time must not leave a hole.
#[test]
fn truncating_under_an_appender_leaves_no_hole() {
    let s = sys();
    s.write("/log", b"").unwrap();
    let log = s.open("/log", open::WRITE | open::APPEND).unwrap();
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for _ in 0..20_000 {
                log.write(0, b"line").unwrap();
            }
            done.store(true, Ordering::SeqCst);
        });
        scope.spawn(|| {
            let held = s.open("/log", open::WRITE).unwrap();
            let mut turn = 0;
            while !done.load(Ordering::SeqCst) {
                match turn % 3 {
                    0 => held.truncate(0).unwrap(),
                    1 => s.vfs.truncate(&s.su, &s.root, "/log", 0).unwrap(),
                    _ => drop(s.open("/log", open::WRITE | open::TRUNC).unwrap()),
                }
                turn += 1;
                std::thread::yield_now();
            }
        });
        for _ in 0..2000 {
            let data = s.read("/log").unwrap();
            assert!(!data.contains(&0), "a hole in {} bytes", data.len());
        }
    });
}

/// Root takes a file over while its old owner is in the middle of a chmod. The
/// set-user-id bit must not end up on a file of root.
#[test]
fn chmod_cannot_outlive_a_change_of_owner() {
    let fs = spy();
    let options = MountOptions::new("spy").allow_suid();
    let vfs: Arc<Vfs<TestLock>> = Arc::new(Vfs::new(fs.clone(), options, || 0).unwrap());
    let su = fe_vfs::Cred::root();
    let user = fe_vfs::Cred::new(5, 5);
    let root = vfs.root_dir().unwrap();
    vfs.open(&su, &root, "/f", open::WRITE | open::CREATE, 0o755)
        .unwrap();
    vfs.chown(&su, &root, "/f", 5, 5).unwrap();

    let taker = Arc::new(Mutex::new(None));
    let (other, thread) = (vfs.clone(), taker.clone());
    let hook: Hook = Box::new(move |_| {
        let vfs = other.clone();
        let chown = std::thread::spawn(move || {
            let su = fe_vfs::Cred::root();
            let root = vfs.root_dir().unwrap();
            vfs.chown(&su, &root, "/f", 0, 0).unwrap();
        });
        // Long enough to finish when nothing keeps it waiting.
        for _ in 0..200 {
            if chown.is_finished() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        *thread.lock().unwrap() = Some(chown);
    });
    assert!(fs.on_set_attr.set(hook).is_ok());
    vfs.chmod(&user, &root, "/f", 0o4755).unwrap();
    let chown = taker.lock().unwrap().take().expect("the hook ran");
    chown.join().unwrap();
    let stat = vfs.stat(&su, &root, "/f", 0).unwrap();
    assert_eq!((stat.uid, stat.mode), (0, 0o755));
}
