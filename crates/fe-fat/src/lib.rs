//! FAT file systems and partition tables.
//!
//! * [`Fat`] mounts a FAT12, FAT16 or FAT32 volume over a
//!   [`fe_hal::BlockDevice`] and implements [`fe_hal::fs::FileSystem`].
//! * [`mkfs`] creates a FAT32 or FAT16 volume.
//! * [`read_table`] and [`write_mbr`] handle partition tables.
//! * [`detect`] tells what a partition holds.
//!
//! # What survives a power cut
//!
//! Changes are on the disk after `sync`, after the last `forget` of a file that
//! was written, and after unmounting. Writes are ordered with `flush` of the
//! device so that two files never share a cluster. What a power cut can leave
//! behind are clusters that belong to no file, a size that does not match the
//! chain and unequal copies of the table, all of which `fsck.vfat` repairs.
//!
//! FAT cannot move a name in one step unless both entries are in the same
//! sector. A rename to a free name removes the old entry before it writes the
//! new one, so a cut in between leaves the file as lost clusters. Renaming over
//! an existing file is different: the target name always exists and leads to
//! the old or to the new contents.
//!
//! When the device fails a write, nothing more is written and the file system
//! becomes read-only.
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod bpb;
mod bytes;
mod cache;
mod chain;
mod dir;
mod disk;
mod entry;
mod fs;
mod mkfs;
mod name;
mod ops;
mod part;
mod probe;
mod table;
mod time;
mod volume;

pub use bpb::FatType;
pub use fs::{Fat, MountOptions};
pub use mkfs::{MkfsOptions, mkfs};
pub use part::{
    ALIGNMENT, Entry, Guid, Kind, MbrPartition, Scheme, Table, mbr_type, read_table, write_mbr,
};
pub use probe::{Content, detect};
