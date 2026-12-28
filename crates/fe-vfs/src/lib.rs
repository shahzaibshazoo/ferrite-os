//! The file system layer of Ferrite.
//!
//! The kernel builds its file calls on [`Vfs`]: a table of mounted
//! [`fe_hal::fs::FileSystem`]s, path walking with permission checks, and
//! [`Node`] handles that stand behind open files and working directories.
//!
//! The crate also contains the file systems that need no device and the block
//! layer under the ones that do:
//!
//! * [`TmpFs`], files in memory,
//! * [`romfs`], the read-only image format of the initial ramdisk,
//! * [`NodeFs`], files registered at run time, for `/dev` and `/proc`,
//! * [`BlockCache`], a write-back cache over a block device,
//! * [`Partition`], a part of a block device.
//!
//! Shared state is guarded by a lock type `L` that implements
//! [`fe_hal::RawMutex`]. The kernel passes a sleeping lock, because file
//! systems and devices are called while some of these locks are held.
//!
//! # Example
//!
//! ```
//! use fe_abi::fs::open;
//! use fe_hal::fs::NewNode;
//! use fe_hal::mock::TestLock as Lock;
//! use fe_vfs::romfs::{Entry as RomEntry, Romfs, build};
//! use fe_vfs::{Cred, Entry, MountOptions, NodeFs, Perm, TmpFs, Vfs};
//! use std::sync::Arc;
//!
//! fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     let image = build(&[RomEntry::dir("tmp"), RomEntry::dir("dev")])?;
//!     let root = Arc::new(Romfs::new(image)?);
//!     let options = MountOptions::new("system.img").read_only().allow_suid();
//!     let vfs: Vfs<Lock> = Vfs::new(root, options, || 0)?;
//!     let su = Cred::root();
//!     let cwd = vfs.root_dir()?;
//!
//!     let dir = NewNode { mode: 0o1777, uid: 0, gid: 0, now: 0 };
//!     let tmp = Arc::new(TmpFs::<Lock>::new(64 << 20, dir));
//!     vfs.mount(&su, &cwd, "/tmp", tmp, MountOptions::new(""))?;
//!
//!     let dev = Arc::new(NodeFs::<Lock>::new("devfs", 0));
//!     dev.add("null", Perm::new(0o666), Entry::CharDevice(3))?;
//!     vfs.mount_special(&su, &cwd, "/dev", dev.clone(), MountOptions::new(""))?;
//!
//!     let flags = open::WRITE | open::CREATE;
//!     let file = vfs.open(&su, &cwd, "/tmp/hello", flags, 0o644)?;
//!     file.write(0, b"hi")?;
//!     assert_eq!(vfs.open(&su, &cwd, "/dev/null", open::READ, 0)?.device(), Some(3));
//!     Ok(())
//! }
//! ```
#![no_std]

extern crate alloc;

mod cache;
mod cred;
mod dirs;
mod mount;
mod node;
mod nodefs;
mod partition;
mod path;
pub mod romfs;
mod tmpfs;
mod vfs;
mod walk;

pub use cache::{BLOCK as CACHE_BLOCK, BlockCache, CacheConfig, CacheStats};
pub use cred::{Access, Cred, permission};
pub use mount::{MountInfo, MountOptions, SpecialFs};
pub use node::Node;
pub use nodefs::{Entry, NodeFs, Numbered, NumberedFile, Perm};
pub use partition::Partition;
pub use path::{SYMLINK_MAX, check_name};
pub use tmpfs::{PageSource, TmpFs};
pub use vfs::{KEEP_ID, Vfs};

/// Compiles and runs the example in the README.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeExample;
