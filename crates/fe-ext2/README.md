# fe-ext2

The ext2 file system for user data. It reads and writes revision 1 volumes (and the older revision 0) that
`e2fsck`, `mke2fs` and `debugfs` accept, and it is `no_std` with `alloc`.

- `Ext2<L>` implements `fe_hal::fs::FileSystem`, including symbolic links, hard links and files that are deleted
  while open (`hold` and `forget`). `L` is the lock, one for the whole volume.
- `mkfs` makes a new volume.
- `check` looks for damage and repairs it.

## Usage

```rust
use fe_ext2::{Ext2, MkfsOptions, MountOptions, check, mkfs};

// Only when the partition is new. The random bytes become the volume identifier.
mkfs(dev.clone(), &MkfsOptions { label: "data".into(), uuid, now, ..MkfsOptions::default() })?;

let options = MountOptions { now, ..MountOptions::default() };
let mut fs = Ext2::<SleepLock>::mount(dev.clone(), options)?;
if !fs.was_clean() {
    // The volume must not be mounted while it is checked.
    drop(fs);
    let report = check(dev.clone(), true)?;
    for problem in &report.problems {
        log(problem);
    }
    fs = Ext2::mount(dev, options)?;
}
// ... use it through `FileSystem` ...
fs.sync()?;    // everything so far is on the device
fs.unmount()?; // and the volume is marked clean
```

## What it supports

- Block sizes 1, 2 and 4 KiB. Inodes of 128 bytes or more. Only 256 byte inodes keep nanoseconds and times
  after 2038.
- Features `filetype`, `sparse_super` and `large_file`. Other incompatible features refuse the mount, other
  read-only compatible ones (apart from `extra_isize`) give a read-only mount.
- Direct, single, double and triple indirect blocks and sparse files.
- Volumes with `resize_inode`, `dir_index` or `ext_attr` from other tools can be used. A hash index is dropped
  when its directory changes. Extended attributes are kept and freed with their file, but cannot be read here.

## Power cuts

Everything done before the last successful `sync` is on the disk. Writes are ordered with `flush` so that a file
never shows blocks of another file and no block gets two owners. After a power cut run `check` with `repair`.
It fixes counters and bitmaps, frees what was half made and puts files without a name into `lost+found`. A cut
in the middle of a rename can leave both names, or keep the replaced file in `lost+found`.

When the device fails a write, nothing more is written and the volume is read-only until it is mounted again.

## Limits

- One lock per volume, so operations do not run in parallel.
- No preallocation. Files that are written in turns can end up interleaved on the disk.
- Directories are searched entry by entry. Thousands of names in one directory are slow to fill.
- The reserved blocks are for files owned by the reserved user (uid 0), because the interface does not say who
  is writing.
- Symbolic link targets are UTF-8 and shorter than one block. Names that are not UTF-8 are listed with a
  replacement character and can still be opened and removed.
- `Stat` has no device number, so device nodes made by other systems only show their type.
- `check` does not verify hash indexes or the entries inside attribute blocks, `e2fsck` does.
- `check` reads every inode table, and `mkfs` writes them all. On a large slow stick both take a while.
- `check` with `repair` restores a lost superblock from a copy. Only run it on a partition that is meant to be
  ext2.

## Tests

`cargo test -p fe-ext2` needs `e2fsck`, `mke2fs` and `debugfs` in `/usr/sbin` and needs no root. It compares long
random runs with a model, cuts the power at every write, and damages images at random.
`EXT2_FUZZ_ROUNDS=20000` makes the damage tests run longer.
