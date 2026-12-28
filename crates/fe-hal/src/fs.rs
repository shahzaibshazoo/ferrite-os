//! What a file system offers to the virtual file system.
//!
//! Files are named by inode number. The kernel resolves paths, checks
//! permissions, follows symbolic links and crosses mount points, so an
//! implementation only works on single names inside one directory. Names never
//! contain '/' and are never "." or "..".

use alloc::string::String;
pub use fe_abi::fs::{FileType, Stat, StatFs};
use fe_abi::{Errno, Result};

pub type Ino = u64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SetAttr {
    pub mode: Option<u32>,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    pub atime: Option<i64>,
    pub mtime: Option<i64>,
}

/// Owner, permissions and time for something new.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NewNode {
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    /// Nanoseconds since 1970.
    pub now: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    pub ino: Ino,
    pub kind: FileType,
    pub name: String,
}

pub trait FileSystem: Send + Sync {
    fn root(&self) -> Ino;
    fn lookup(&self, dir: Ino, name: &str) -> Result<Ino>;
    fn stat(&self, ino: Ino) -> Result<Stat>;
    /// Returns 0 at or after the end of the file.
    fn read(&self, ino: Ino, offset: u64, buf: &mut [u8]) -> Result<usize>;
    /// Extends the file when needed, a gap reads as zeros. `now` becomes the modification time.
    fn write(&self, ino: Ino, offset: u64, buf: &[u8], now: i64) -> Result<usize>;
    fn truncate(&self, ino: Ino, size: u64, now: i64) -> Result<()>;
    /// Regular file. EEXIST when the name is taken.
    fn create(&self, dir: Ino, name: &str, node: NewNode) -> Result<Ino>;
    fn mkdir(&self, dir: Ino, name: &str, node: NewNode) -> Result<Ino>;
    /// Removes a name that is not a directory. The data goes away with the
    /// last name, but not before `forget` when the file is open.
    fn unlink(&self, dir: Ino, name: &str, now: i64) -> Result<()>;
    fn rmdir(&self, dir: Ino, name: &str, now: i64) -> Result<()>;
    /// Atomically replaces an existing target of the same kind, as POSIX rename does.
    /// The caller has checked that a directory is not moved into itself.
    fn rename(&self, dir: Ino, name: &str, new_dir: Ino, new_name: &str, now: i64) -> Result<()>;
    /// Calls `each` for the entries after `cookie` (0 starts), without "." and "..",
    /// until it returns false. Each entry comes with the cookie that continues after it.
    fn readdir(
        &self,
        dir: Ino,
        cookie: u64,
        each: &mut dyn FnMut(DirEntry, u64) -> bool,
    ) -> Result<()>;
    fn set_attr(&self, ino: Ino, attr: SetAttr, now: i64) -> Result<()>;
    fn statfs(&self) -> Result<StatFs>;
    /// Write everything back to the device.
    fn sync(&self) -> Result<()>;

    fn symlink(&self, _dir: Ino, _name: &str, _target: &str, _node: NewNode) -> Result<Ino> {
        Err(Errno::EOPNOTSUPP)
    }
    fn readlink(&self, _ino: Ino) -> Result<String> {
        Err(Errno::EINVAL)
    }
    /// Another name for a regular file.
    fn link(&self, _ino: Ino, _dir: Ino, _name: &str, _now: i64) -> Result<()> {
        Err(Errno::EOPNOTSUPP)
    }
    /// The kernel holds the file open. Balanced by `forget`.
    fn hold(&self, _ino: Ino) {}
    /// The last user closed the file. A file without names is freed now.
    fn forget(&self, _ino: Ino) {}
}
