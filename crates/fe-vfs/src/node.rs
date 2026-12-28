//! Handles to open files and directories.

use crate::path::check_name;
use crate::walk::{Loc, Shared};
use alloc::string::String;
use alloc::sync::Arc;
use core::fmt;
use fe_abi::fs::{DirentHeader, FileType, Stat, open};
use fe_abi::{Errno, Result};
use fe_hal::RawMutex;
use fe_hal::fs::{FileSystem, Ino};

/// What reading a handle gives.
pub(crate) enum Content {
    /// Whatever the file system says.
    Plain,
    /// Text that was made when the handle was opened.
    Generated(Arc<[u8]>),
    /// A device node, the number is for the kernel.
    Device(u64),
}

/// A file, directory or device that somebody has in hand.
///
/// As long as a handle exists, the inode stays alive even when its last name
/// is removed, and the file system cannot be unmounted. The kernel keeps one
/// behind every open file and one as the working directory of every process.
///
/// The position in a file is not part of the handle, the kernel file object
/// keeps it and passes it in.
pub struct Node<L: RawMutex> {
    pub(crate) shared: Arc<Shared<L>>,
    pub(crate) loc: Loc<L>,
    pub(crate) flags: u32,
    pub(crate) content: Content,
}

/// Size of the fixed part of a directory record.
const HEADER: usize = size_of::<DirentHeader>();

impl<L: RawMutex> Node<L> {
    /// Takes a hold on the inode of `loc`.
    pub(crate) fn new(shared: &Arc<Shared<L>>, loc: Loc<L>, flags: u32) -> Node<L> {
        loc.mount.fs.hold(loc.ino);
        Node {
            shared: shared.clone(),
            loc,
            flags,
            content: Content::Plain,
        }
    }

    /// The file system the object lives in.
    ///
    /// Read and write through the methods of the handle, not through this:
    /// they respect generated files, read-only mounts and appending.
    pub fn fs(&self) -> &Arc<dyn FileSystem> {
        &self.loc.mount.fs
    }

    /// Inode number inside that file system.
    pub fn ino(&self) -> Ino {
        self.loc.ino
    }

    /// Number of the file system, the same that `stat` reports.
    pub fn dev(&self) -> u32 {
        self.loc.mount.dev
    }

    /// Kind of the object. It never changes.
    pub fn kind(&self) -> FileType {
        self.loc.stat.kind
    }

    /// The `open` flags the handle was made with, see [`fe_abi::fs::open`].
    pub fn flags(&self) -> u32 {
        self.flags
    }

    /// The device number, for a device node of a [`crate::SpecialFs`]. None
    /// for everything else, also for device nodes that are on a disk.
    pub fn device(&self) -> Option<u64> {
        match self.content {
            Content::Device(number) => Some(number),
            _ => None,
        }
    }

    /// The mount the object was reached through refuses changes.
    pub fn read_only(&self) -> bool {
        self.loc.mount.read_only
    }

    /// Set-user-id bits of this file must be ignored.
    pub fn nosuid(&self) -> bool {
        self.loc.mount.nosuid
    }

    /// Current attributes.
    pub fn stat(&self) -> Result<Stat> {
        let mut stat = self.fs().stat(self.loc.ino)?;
        stat.dev = self.loc.mount.dev;
        Ok(stat)
    }

    /// The absolute path of a directory, for `getcwd`.
    ///
    /// ENOTDIR for other objects, ENOENT once the directory has been removed.
    pub fn path(&self) -> Result<String> {
        let dir = self.loc.dir.as_ref().ok_or(Errno::ENOTDIR)?;
        self.shared.path_of(self.loc.mount.mount(), dir)
    }

    fn need(&self, flag: u32) -> Result<()> {
        if self.flags & flag == 0 {
            return Err(Errno::EBADF);
        }
        Ok(())
    }

    /// Reads at `offset`. 0 means the end of the file.
    ///
    /// EBADF without the read flag, EISDIR for a directory. ENXIO for a device
    /// node, which the kernel has to serve itself, and for a device node, pipe
    /// or socket that is on a disk.
    pub fn read(&self, offset: u64, buf: &mut [u8]) -> Result<usize> {
        self.need(open::READ)?;
        match &self.content {
            Content::Generated(data) => {
                let from = usize::try_from(offset)
                    .unwrap_or(usize::MAX)
                    .min(data.len());
                let count = buf.len().min(data.len() - from);
                buf[..count].copy_from_slice(&data[from..from + count]);
                Ok(count)
            }
            Content::Device(_) => Err(Errno::ENXIO),
            Content::Plain => match self.kind() {
                FileType::File => self.fs().read(self.loc.ino, offset, buf),
                FileType::Dir => Err(Errno::EISDIR),
                _ => Err(Errno::ENXIO),
            },
        }
    }

    /// Writes `buf` and returns the number of bytes taken and the offset behind them.
    ///
    /// With the append flag `offset` is ignored and the data goes to the end
    /// of the file in one step.
    pub fn write(&self, offset: u64, buf: &[u8]) -> Result<(usize, u64)> {
        self.need(open::WRITE)?;
        self.writable_file()?;
        if buf.is_empty() {
            return Ok((0, offset));
        }
        let _append;
        let offset = if self.flags & open::APPEND != 0 {
            _append = self.loc.mount.append.lock();
            self.fs().stat(self.loc.ino)?.size
        } else {
            offset
        };
        if offset.checked_add(buf.len() as u64).is_none() {
            return Err(Errno::EFBIG);
        }
        let now = (self.shared.clock)();
        let count = self.fs().write(self.loc.ino, offset, buf, now)?;
        Ok((count, offset + count as u64))
    }

    fn writable_file(&self) -> Result<()> {
        match (&self.content, self.kind()) {
            (Content::Device(_), _) => Err(Errno::ENXIO),
            (_, FileType::Dir) => Err(Errno::EISDIR),
            (_, FileType::File) if self.read_only() => Err(Errno::EROFS),
            (_, FileType::File) => Ok(()),
            (_, FileType::Symlink) => Err(Errno::EINVAL),
            _ => Err(Errno::ENXIO),
        }
    }

    /// Sets the size of a file that is open for writing, for `ftruncate`.
    pub fn truncate(&self, size: u64) -> Result<()> {
        if self.flags & open::WRITE == 0 || self.kind() != FileType::File {
            return Err(Errno::EINVAL);
        }
        self.writable_file()?;
        self.resize(size)
    }

    /// The truncate of the file system, kept apart from appending writes. An
    /// append that had already found the end would otherwise leave a hole.
    pub(crate) fn resize(&self, size: u64) -> Result<()> {
        let _append = self.loc.mount.append.lock();
        self.fs()
            .truncate(self.loc.ino, size, (self.shared.clock)())
    }

    /// Writes the file system back to its device, for `fsync`.
    pub fn sync(&self) -> Result<()> {
        self.fs().sync()
    }

    /// Fills `buf` with packed records, a [`DirentHeader`] followed by the
    /// name, each padded to a multiple of 8. "." and ".." are not listed.
    ///
    /// `cookie` is 0 for the start and afterwards the value returned by the
    /// call before. Returns the bytes used, 0 at the end, and the next cookie.
    /// Entries that exist during the whole listing appear exactly once, also
    /// while others are added or removed. EINVAL when `buf` cannot hold even
    /// one record.
    pub fn readdir(&self, cookie: u64, buf: &mut [u8]) -> Result<(usize, u64)> {
        if self.kind() != FileType::Dir {
            return Err(Errno::ENOTDIR);
        }
        self.need(open::READ)?;
        if self.loc.dir.as_ref().is_some_and(|d| d.is_removed()) {
            return Ok((0, cookie));
        }
        let mut used = 0;
        let mut next = cookie;
        let mut too_small = false;
        self.fs()
            .readdir(self.loc.ino, cookie, &mut |entry, after| {
                let name = entry.name.as_bytes();
                // A damaged disk must not break the record format.
                if check_name(&entry.name).is_err() {
                    next = after;
                    return true;
                }
                let length = (HEADER + name.len()).next_multiple_of(8);
                let Some(record) = buf.get_mut(used..used + length) else {
                    too_small = used == 0;
                    return false;
                };
                record.fill(0);
                record[0..8].copy_from_slice(&entry.ino.to_ne_bytes());
                record[8..10].copy_from_slice(&(length as u16).to_ne_bytes());
                record[10..12].copy_from_slice(&(name.len() as u16).to_ne_bytes());
                record[12] = entry.kind as u8;
                record[HEADER..HEADER + name.len()].copy_from_slice(name);
                used += length;
                next = after;
                true
            })?;
        if too_small {
            return Err(Errno::EINVAL);
        }
        Ok((used, next))
    }
}

/// Another handle to the same object, for example for a child process.
impl<L: RawMutex> Clone for Node<L> {
    fn clone(&self) -> Self {
        let mut node = Node::new(&self.shared, self.loc.clone(), self.flags);
        node.content = match &self.content {
            Content::Plain => Content::Plain,
            Content::Generated(data) => Content::Generated(data.clone()),
            Content::Device(number) => Content::Device(*number),
        };
        node
    }
}

impl<L: RawMutex> Drop for Node<L> {
    fn drop(&mut self) {
        self.loc.mount.fs.forget(self.loc.ino);
    }
}

impl<L: RawMutex> fmt::Debug for Node<L> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Node")
            .field("dev", &self.dev())
            .field("ino", &self.ino())
            .field("kind", &self.kind())
            .field("flags", &self.flags)
            .finish()
    }
}
