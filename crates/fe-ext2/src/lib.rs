//! ext2 file system for user data.
//!
//! [`Ext2`] mounts a volume over a [`fe_hal::BlockDevice`] and implements
//! [`fe_hal::fs::FileSystem`]. [`mkfs`] creates a volume and [`check`] repairs
//! one.
//!
//! # What survives a power cut
//!
//! Changes made before the last successful `sync` are on the disk. Later
//! changes may be lost in part. Writes are ordered so that a block never
//! appears in a file before its contents are there, and is never given to a
//! second owner while the disk still shows the first one. This relies on
//! `flush` of the device and on [`MountOptions::barriers`]. After a power cut
//! the volume is not clean and [`check`] should run before it is mounted: it
//! repairs counters, bitmaps and half finished operations.
//!
//! When the device fails a write, nothing more is written and the file system
//! becomes read-only.
#![no_std]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

extern crate alloc;

mod blockmap;
mod check;
mod dir;
mod disk;
mod file;
mod fs;
mod layout;
mod mkfs;
mod volume;

pub use check::{Report, check};
pub use fs::{Ext2, MountOptions};
pub use mkfs::{MkfsOptions, mkfs};
