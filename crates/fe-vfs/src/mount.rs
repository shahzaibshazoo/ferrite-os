//! Mounted file systems.

use crate::dirs::Dir;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ops::Deref;
use core::sync::atomic::{AtomicUsize, Ordering};
use fe_abi::Result;
use fe_hal::fs::{FileSystem, Ino};
use fe_hal::{Mutex, RawMutex};

/// A file system with device nodes, or with files whose content is made at the
/// moment they are opened. [`crate::NodeFs`] is one.
///
/// Only file systems mounted with [`crate::Vfs::mount_special`] can give
/// meaning to a device node. A device node found on a disk stays powerless.
pub trait SpecialFs: FileSystem {
    /// The content of a generated file as of now, None for every other inode.
    fn open_data(&self, ino: Ino) -> Option<Result<Vec<u8>>>;
    /// The number of a device node, None for every other inode.
    fn device(&self, ino: Ino) -> Option<u64>;
}

/// How something is mounted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MountOptions<'a> {
    /// What `/proc/mounts` shows as the source, for example "/dev/usb0p2".
    /// Empty shows the type of the file system.
    pub source: &'a str,
    /// Refuse every change with EROFS.
    pub read_only: bool,
    /// Set-user-id bits have no effect.
    pub nosuid: bool,
}

impl<'a> MountOptions<'a> {
    /// Readable and writable, set-user-id bits ignored.
    pub fn new(source: &'a str) -> MountOptions<'a> {
        MountOptions {
            source,
            read_only: false,
            nosuid: true,
        }
    }

    /// The same options, but nothing can be changed.
    pub fn read_only(mut self) -> Self {
        self.read_only = true;
        self
    }

    /// The same options, but set-user-id bits work. Meant for the system image only.
    pub fn allow_suid(mut self) -> Self {
        self.nosuid = false;
        self
    }
}

/// One line of the mount table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MountInfo {
    /// Device or bound directory, or the type when there is neither.
    pub source: String,
    /// Where it is mounted now.
    pub target: String,
    /// Type as the file system reports it.
    pub fs_type: String,
    /// Nothing can be changed.
    pub read_only: bool,
    /// Set-user-id bits have no effect.
    pub nosuid: bool,
    /// The number that `stat` reports for files here.
    pub dev: u32,
}

/// The place a mount covers.
pub(crate) struct Point<L: RawMutex> {
    pub mount: Arc<Mount<L>>,
    pub dir: Arc<Dir<L>>,
}

pub(crate) struct Mount<L: RawMutex> {
    pub id: u64,
    /// Equal for all mounts of the same file system.
    pub dev: u32,
    pub fs: Arc<dyn FileSystem>,
    pub special: Option<Arc<dyn SpecialFs>>,
    pub read_only: bool,
    pub nosuid: bool,
    pub source: String,
    /// The directory that appears at the mount point. Not always the root of
    /// the file system, because a bind mount shows a part of it.
    pub root: Arc<Dir<L>>,
    /// None for the mount at "/".
    pub point: Option<Point<L>>,
    /// Open handles and path walks that are inside. Unmounting needs zero.
    pub users: AtomicUsize,
    /// Makes "find the end and write there" one step. Shared like `dev`.
    pub append: Arc<Mutex<L, ()>>,
}

/// A counted reference to a mount.
pub(crate) struct MountRef<L: RawMutex>(Arc<Mount<L>>);

impl<L: RawMutex> MountRef<L> {
    pub fn new(mount: &Arc<Mount<L>>) -> MountRef<L> {
        mount.users.fetch_add(1, Ordering::SeqCst);
        MountRef(mount.clone())
    }

    pub fn mount(&self) -> &Arc<Mount<L>> {
        &self.0
    }
}

impl<L: RawMutex> Clone for MountRef<L> {
    fn clone(&self) -> Self {
        MountRef::new(&self.0)
    }
}

impl<L: RawMutex> Deref for MountRef<L> {
    type Target = Mount<L>;
    fn deref(&self) -> &Mount<L> {
        &self.0
    }
}

impl<L: RawMutex> Drop for MountRef<L> {
    fn drop(&mut self) {
        self.0.users.fetch_sub(1, Ordering::SeqCst);
    }
}

pub(crate) struct Table<L: RawMutex> {
    /// In the order of mounting, the root mount first.
    pub mounts: Vec<Arc<Mount<L>>>,
    pub next_id: u64,
    pub next_dev: u32,
}

impl<L: RawMutex> Table<L> {
    /// The mount that covers the directory `ino` as seen through mount `id`.
    pub fn covering(&self, id: u64, ino: Ino) -> Option<&Arc<Mount<L>>> {
        self.mounts.iter().rev().find(|m| {
            m.point
                .as_ref()
                .is_some_and(|p| p.mount.id == id && p.dir.ino == ino)
        })
    }

    /// True when any mount covers this directory of this file system, no
    /// matter through which mount it was reached.
    pub fn is_mount_point(&self, dev: u32, ino: Ino) -> bool {
        self.mounts
            .iter()
            .filter_map(|m| m.point.as_ref())
            .any(|p| p.dir.dev == dev && p.dir.ino == ino)
    }
}
