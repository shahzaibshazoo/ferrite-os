//! The file tree: which file systems are mounted where.

use super::File;
use crate::boot::Region;
use crate::dev;
use crate::mm::{PAGE_SIZE, frame, phys_to_virt, virt_to_phys};
use crate::sync::{Once, RawSleep, Sleep, SpinLock};
use crate::time::realtime;
use crate::user::calls::Call;
use alloc::string::String;
use alloc::sync::Arc;
use fe_abi::fs::{FileType, MountArgs, PATH_MAX, Stat};
use fe_abi::{Errno, Result};
use fe_hal::fs::{FileSystem, NewNode};
use fe_vfs::romfs::Romfs;
use fe_vfs::{Cred, MountOptions, NodeFs, PageSource, TmpFs};

pub type Vfs = fe_vfs::Vfs<RawSleep>;
/// A file or directory in use. Keeps the file system mounted.
pub type Node = fe_vfs::Node<RawSleep>;
type Ramdisk = Romfs<&'static [u8]>;

struct Tree {
    vfs: Vfs,
    ramdisk: Arc<Ramdisk>,
    /// File system number of the ramdisk.
    ramdisk_dev: u32,
}

static TREE: Once<Tree> = Once::new();

/// The tree. Only used after [`init`].
pub fn vfs() -> &'static Vfs {
    match TREE.get() {
        Some(t) => &t.vfs,
        None => panic!("the file tree is used before it exists"),
    }
}

/// Mounts the ramdisk as "/", and /dev, /proc, /tmp and /run in it.
pub fn init(ramdisk: Region) -> Result<()> {
    let len = (ramdisk.end - ramdisk.start) as usize;
    // SAFETY: the memory was reserved at boot and is never written again.
    let image: &'static [u8] =
        unsafe { core::slice::from_raw_parts(phys_to_virt(ramdisk.start) as *const u8, len) };
    let ramdisk = Arc::new(Romfs::new(image).map_err(|e| {
        error!("ramdisk: {e}");
        Errno::from(e)
    })?);
    let options = MountOptions::new("system.img").read_only().allow_suid();
    let vfs = Vfs::new(ramdisk.clone(), options, realtime)?;
    let ramdisk_dev = vfs.root_dir()?.dev();
    TREE.set(Tree {
        vfs,
        ramdisk,
        ramdisk_dev,
    });
    let vfs = self::vfs();
    let root = Cred::root();
    let top = vfs.root_dir()?;
    vfs.mount_special(
        &root,
        &top,
        "/dev",
        dev::tree().clone(),
        MountOptions::new(""),
    )?;
    let proc = Arc::new(NodeFs::new("proc", realtime()));
    super::proc::fill(&proc)?;
    vfs.mount_special(&root, &top, "/proc", proc, MountOptions::new(""))?;
    for (path, mode) in [("/tmp", 0o1777), ("/run", 0o755)] {
        vfs.mount(&root, &top, path, memory_fs(mode), MountOptions::new(""))?;
    }
    Ok(())
}

/// Pages for `/tmp` and `/run` come from user memory so they cannot exhaust the kernel reserve.
struct UserPages;

/// Keep a margin above the 2048-page kernel reserve for metadata growth.
const TMPFS_RESERVE_PAGES: usize = 2048 + 64;

/// Serializes `/tmp` page allocations before taking `frame::MAIN` so they stop above the reserve
/// without tripping the global OOM shortage flag.
static TMPFS_ALLOC: SpinLock<()> = SpinLock::new(());

impl PageSource for UserPages {
    fn alloc(&self) -> Result<*mut u8> {
        let phys = {
            let _guard = TMPFS_ALLOC.lock();
            if frame::is_short() || frame::stats().1 <= TMPFS_RESERVE_PAGES {
                return Err(Errno::ENOSPC);
            }
            let phys = frame::alloc(0).ok_or(Errno::ENOSPC)?;
            if frame::is_short() || frame::stats().1 < TMPFS_RESERVE_PAGES {
                // SAFETY: `phys` was just allocated and has not been exposed.
                unsafe { frame::free(phys, 0) };
                return Err(Errno::ENOSPC);
            }
            phys
        };
        let virt = phys_to_virt(phys);
        crate::arch::zero_page(virt);
        Ok(virt as *mut u8)
    }

    unsafe fn free(&self, ptr: *mut u8) {
        // SAFETY: `ptr` came from `UserPages::alloc` via `phys_to_virt` and is no longer used.
        unsafe { frame::free(virt_to_phys(ptr as usize), 0) };
    }

    fn has_room(&self) -> bool {
        !frame::is_short() && frame::stats().1 > TMPFS_RESERVE_PAGES
    }
}

/// Files in memory, at most half of what the machine has.
pub(crate) fn memory_fs(mode: u32) -> Arc<dyn FileSystem> {
    let root = NewNode {
        mode,
        uid: 0,
        gid: 0,
        now: realtime(),
    };
    let half = (frame::stats().0 * PAGE_SIZE / 2) as u64;
    Arc::new(TmpFs::<RawSleep>::with_pages(
        half,
        root,
        Arc::new(UserPages),
    ))
}

/// Contents of a file in the ramdisk, which stay in memory for ever. They start on a page boundary and
/// are padded with zeros to a whole page. None for files elsewhere.
pub fn ramdisk_data(node: &Node) -> Option<&'static [u8]> {
    let t = TREE.get()?;
    if node.dev() != t.ramdisk_dev {
        return None;
    }
    let data = t.ramdisk.file_data(node.ino()).ok()?;
    let aligned = (data.as_ptr() as usize).is_multiple_of(PAGE_SIZE);
    // SAFETY: the ramdisk lives as long as the kernel, `Romfs` only borrows it.
    aligned.then(|| unsafe { core::slice::from_raw_parts(data.as_ptr(), data.len()) })
}

/// MOUNT
pub fn mount(c: &Call) -> Result<usize> {
    c.need_root()?;
    let a: MountArgs = c.space().get(c.args[0])?;
    let string = |s: fe_abi::process::Str| -> Result<String> {
        c.space().read_string(s.ptr as usize, s.len, PATH_MAX)
    };
    let (source, target, kind) = (string(a.source)?, string(a.target)?, string(a.fs_type)?);
    if a.flags & !1 != 0 {
        return Err(Errno::EINVAL);
    }
    let cred = &c.process.identity().cred;
    let cwd = c.process.directory()?;
    let mut options = MountOptions::new(&source);
    options.read_only = a.flags & 1 != 0;
    match kind.as_str() {
        "bind" => vfs().bind(cred, &cwd, &source, &target, options)?,
        "tmpfs" => vfs().mount(cred, &cwd, &target, memory_fs(0o755), options)?,
        kind => {
            // The files of a volume without owners belong to the owner of the directory it appears in.
            let place = vfs().stat(cred, &cwd, &target, 0)?;
            let owner = (place.uid, place.gid);
            let fs = dev::block::open_file_system(&source, kind, options.read_only, owner)?;
            vfs().mount(cred, &cwd, &target, fs, options)?;
        }
    }
    info!("mounted {source} at {target} as {kind}");
    Ok(0)
}

/// UMOUNT
pub fn unmount(c: &Call) -> Result<usize> {
    c.need_root()?;
    let target = c.path(0)?;
    let cred = &c.process.identity().cred;
    vfs().umount(cred, &*c.process.directory()?, &target)?;
    Ok(0)
}

/// A file or directory of a mounted file system.
pub struct TreeFile(pub Node);

impl File for TreeFile {
    fn stat(&self) -> Result<Stat> {
        self.0.stat()
    }

    fn read(&self, at: &mut u64, buf: &mut [u8], _how: Sleep) -> Result<usize> {
        let n = self.0.read(*at, buf)?;
        *at += n as u64;
        Ok(n)
    }

    fn write(&self, at: &mut u64, buf: &[u8], _how: Sleep) -> Result<usize> {
        let (n, next) = self.0.write(*at, buf)?;
        *at = next;
        Ok(n)
    }

    fn size(&self) -> Result<u64> {
        match self.0.kind() {
            FileType::File => Ok(self.0.stat()?.size),
            // Directories can only go back to the start.
            _ => Ok(0),
        }
    }

    fn read_dir(&self, at: &mut u64, buf: &mut [u8]) -> Result<usize> {
        let (n, next) = self.0.readdir(*at, buf)?;
        *at = next;
        Ok(n)
    }

    fn truncate(&self, size: u64) -> Result<()> {
        self.0.truncate(size)
    }

    fn sync(&self) -> Result<()> {
        self.0.sync()
    }
}
