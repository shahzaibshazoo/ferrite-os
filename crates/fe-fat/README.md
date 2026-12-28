# fe-fat

FAT12, FAT16 and FAT32 file systems, partition tables and telling file systems
apart. `no_std` with `alloc`. Used by the kernel for the boot partition and USB
sticks and by `xtask` to build images.

## Example

```rust
use std::sync::Arc;
use fe_fat::{Fat, MbrPartition, MkfsOptions, MountOptions, mbr_type, mkfs, write_mbr};
use fe_hal::fs::{FileSystem, NewNode};

// `disk` is an Arc<dyn BlockDevice>, `boot` a view of the partition on it,
// `Lock` the lock type of the caller. The kernel passes one that sleeps.
let start = fe_fat::ALIGNMENT / disk.block_size() as u64;
let part = MbrPartition {
    bootable: true,
    kind: mbr_type::FAT32_LBA,
    start,
    blocks: disk.block_count() - start,
};
write_mbr(disk.as_ref(), &[part], Some(serial))?;
mkfs(boot.clone(), &MkfsOptions {
    label: "BOOT",
    volume_id: serial,
    hidden_sectors: start as u32,
    ..MkfsOptions::default()
})?;

let fs = Fat::<Lock>::mount(boot, MountOptions::default())?;
let node = NewNode { mode: 0o644, uid: 0, gid: 0, now };
let file = fs.create(fs.root(), "config.txt", node)?;
fs.write(file, 0, b"arm_64bit=1\n", now)?;
fs.unmount()?;
```

A view of a partition is `fe_vfs::Partition`. `read_table` lists the partitions
of a disk, `detect` tells what one holds.

## What the caller has to know

* Changes are durable after `sync`, after the last `forget` of a file that was
  written, and after `unmount`. There is no timer in this crate, so call `sync`
  now and then when files stay open.
* `unmount` (or drop) clears the mark that the volume is in use. A volume that
  was not clean at mount keeps the mark. `was_clean` tells, `fsck.vfat` repairs.
* After a failed write to the device the file system is read only.
* A power cut never leaves two files sharing clusters. It can leave lost
  clusters, a size that does not fit the chain and unequal table copies.
* A rename to a free name is not atomic unless both entries share a sector: a
  cut in between leaves the file as lost clusters. Renaming over an existing
  file keeps that name present with the old or the new contents, so write a
  temporary file and rename it over the old one to replace a file safely.
* Renaming over a file keeps the spelling of the replaced name.
* Owner and permissions come from the mount options. Only the read only
  attribute is stored. Directories report a link count of 1.
* `mtime` has a resolution of 2 seconds, `atime` of a day, `ctime` equals `mtime`.
* Names are compared without regard to case. Names whose UTF-8 form is longer
  than 255 bytes show under their 8.3 name.

## Limits

* Files up to 4 GiB less one byte, directories up to 65536 entries.
* No symbolic or hard links.
* `mkfs` creates FAT32 and FAT16, not FAT12.
* `write_mbr` writes primary partitions only. GPT is read, not written.
* Every file or directory that was looked up or listed is remembered until
  unmount, about 150 bytes each, so that its number stays the same.
* One lock covers a volume: requests run one after the other.

## Tests

`cargo test -p fe-fat` compares random operations with a model, cuts the power
at every step (also with a write cache that reorders), damages images at random
and checks the results with `fsck.vfat`, `mtools`, `sfdisk` and `blkid`. It
needs the tools in `/usr/sbin`, and `mtools` in the path or in `$FERRITE_BUILD/bin`.
