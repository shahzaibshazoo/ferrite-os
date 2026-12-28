# fe-vfs

The file system layer of Ferrite: mount table, path walking with permissions, node handles, tmpfs,
romfs, NodeFs for `/dev` and `/proc`, a write-back block cache and partitions.

It is `no_std` with `alloc`. Shared state is generic over `L: fe_hal::RawMutex`. The kernel should
pass a sleeping lock, because file systems and devices are called while some locks are held.

## Example

`TestLock` comes from `fe_hal::mock` (feature `mock`). The kernel passes its sleeping lock instead.

```rust
use fe_abi::fs::open;
use fe_hal::fs::NewNode;
use fe_hal::mock::TestLock as Lock;
use fe_vfs::romfs::{Entry as RomEntry, Romfs, build};
use fe_vfs::{Cred, Entry, MountOptions, NodeFs, Perm, TmpFs, Vfs};
use std::sync::Arc;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // On the Pi the image is `system.img` as loaded by the firmware.
    let image = build(&[RomEntry::dir("tmp"), RomEntry::dir("dev")])?;
    let root = Arc::new(Romfs::new(image)?);
    let options = MountOptions::new("system.img").read_only().allow_suid();
    let vfs: Vfs<Lock> = Vfs::new(root, options, || 0)?;
    let su = Cred::root();
    let cwd = vfs.root_dir()?;

    // The mount points must exist in the root image.
    let dir = NewNode { mode: 0o1777, uid: 0, gid: 0, now: 0 };
    let tmp = Arc::new(TmpFs::<Lock>::new(64 << 20, dir));
    vfs.mount(&su, &cwd, "/tmp", tmp, MountOptions::new(""))?;

    // `/dev` and `/proc` are `NodeFs` instances, mounted with `mount_special`.
    let dev = Arc::new(NodeFs::<Lock>::new("devfs", 0));
    dev.add("null", Perm::new(0o666), Entry::CharDevice(3))?;
    vfs.mount_special(&su, &cwd, "/dev", dev.clone(), MountOptions::new(""))?;

    let file = vfs.open(&su, &cwd, "/tmp/hello", open::WRITE | open::CREATE, 0o644)?;
    file.write(0, b"hi")?;
    assert_eq!(vfs.open(&su, &cwd, "/dev/null", open::READ, 0)?.device(), Some(3));
    Ok(())
}
```

A disk gets one `BlockCache` for the whole device and `Partition`s on top of it. Call
`flush_old` from a background thread.

## Rules for the kernel

* Keep one `Node` per open file and one as the working directory of each process. Clone it for a
  child process.
* Read, write and truncate through the `Node`, not through `Node::fs`.
* `Node::device` is the number of a device node. `read` and `write` answer ENXIO for those, and
  for device nodes, pipes and sockets found on a disk.
* Load programs with `open_exec` and ignore set-user-id bits when `Node::nosuid` is true.
* Times are not passed in. `Vfs::new` takes a clock that returns nanoseconds since 1970.

## Rules for file system implementations

* Inode numbers stay the same across `rename` and are not used for something else while they are
  held. `hold` and `forget` are counted, and either may be called for an inode that has just been
  removed.
* A removed directory that is still held must not accept new entries.
* `readdir` cookies stay valid while entries are added and removed.

## Behaviour and limits

* `rename` and `link` return EXDEV across mounts, also between bind mounts of one file system.
* Bind mounts are not recursive. "/" cannot be mounted over. There is no remount.
* The protections Linux can add for links in sticky directories (protected_symlinks and
  protected_hardlinks) are not there.
* Reading does not change access times.
* Calls that add, move or remove names or change attributes run one at a time for the whole
  tree. Lookups do not wait for them, unless changes keep getting in their way.
* Callbacks of `NodeFs` that run during a path walk must not change names, mounts or attributes.
* The size limit of a tmpfs covers file contents and a page for each link target over 128 bytes.
  Names and other bookkeeping are bounded by the number of files.
* Writing to a file keeps its set-id bits. Only the read-only system image is mounted so that
  they count.
* The block cache has one lock that is held during device requests.
* A block that keeps failing to be written stays in the cache until it succeeds or the device is
  gone.
* romfs checks a CRC-32 of its metadata, not of file contents. It has no device nodes and no hard
  links.

The image format is described in `src/romfs/mod.rs`.
