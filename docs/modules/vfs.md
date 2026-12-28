# fe-vfs, mount table, path walking, block cache, tmpfs and romfs

* State on 29 December 2026: **written and reviewed**
* Paths: `crates/fe-vfs`

## Task

The file system layer that the kernel builds its file calls on. no_std with alloc, generic over a lock L: fe_hal::RawMutex where state is shared.
- Vfs with a mount table over Arc<dyn fe_hal::fs::FileSystem>: mount, umount (EBUSY while files are open there, hold and forget are counted), bind mounts of directories, read-only and nosuid flags, list for /proc/mounts.
- Path walking for absolute paths and paths relative to a directory: ".", "..", repeated slashes, trailing slashes, symbolic links with a limit of 16, crossing mount points in both directions, NAME_MAX and PATH_MAX. Permission checks for owner, group and others with a Cred { uid, gid, groups }, sticky bit in shared directories, root bypass. Every call of the abi that takes a path exists as a method: open (all flags, including the exact rules for CREATE, EXCL, TRUNC, DIRECTORY, NOFOLLOW), stat, readdir encoding into packed DirentHeader records with offsets that continue correctly while entries are added and removed, mkdir, unlink, rmdir, rename (refuses to move a directory into itself, EXDEV between file systems), chmod, chown, symlink, readlink, link, utimens, truncate, statfs, realpath for getcwd. open returns a node handle with file system, inode and kind, which the kernel turns into a file object. Handles keep the inode alive.
- tmpfs: full FileSystem implementation in memory with a size limit, sparse files by page, hard links, symbolic links.
- romfs: a compact read-only image format of our own for the initial ramdisk, 4 KiB aligned file data so that it can be mapped or copied fast, directories, symbolic links, owner, mode, times, a checksum of the metadata, version field. Writer (used by xtask on the laptop, input is a list of entries) and reader that is safe against damaged images and does lookups without scanning everything.
- NodeFs: a small file system whose files are registered at run time, for /dev and /proc: directories, device nodes with a device number that the kernel interprets, symbolic links, and text files whose content comes from a callback when they are opened. Entries can come and go, dynamic directories can list numbers such as process ids through a callback.
- BlockCache: write-back cache over a BlockDevice that itself is a BlockDevice. Whole 4 KiB blocks, least recently used, configurable size, read ahead for sequential access, joins neighbouring dirty blocks into one large write in ascending order, flush writes everything and then flushes the device, a flush_old(age) for a background thread, errors are kept and reported by the next flush. Partition: a BlockDevice view on a range of another one, with bounds checks.
Tests with several mounts, permissions for different users, symlink loops, rename corner cases, readdir while deleting everything (rm -r pattern), random operations compared with a simple model, a romfs image that is written, read back completely and then damaged at random, cache behaviour against RamDisk including failures.

## Notes for users of this module

Types: `Vfs<L>`, `Node<L>`, `Cred`, `Access`, `MountOptions::new(src).read_only().allow_suid()` (nosuid by default), `TmpFs::<L>::new(bytes, NewNode)`. `L: RawMutex + Send + Sync` must be a sleeping lock.

`Vfs::new(root_fs, options, clock_ns)`, `root_dir()`. Path calls take `(&Cred, &Node cwd, path, ..)`: open(flags, mode), open_exec, chdir, access, stat(flags), realpath, mkdir, rmdir, unlink, rename, link, symlink(target, path), readlink, chmod, chown(uid, gid. KEEP_ID), utimens(Option, Option), truncate, statfs, mount(fs), mount_special(fs), bind(src, dst), umount. Also mounts(), proc_mounts(), sync().

`Node`: stat, read(off, buf), write(off, buf) -> (n, end), truncate, sync, readdir(cookie, buf) -> (bytes, next. No "." or ".."), path() for getcwd, device(), nosuid(), flags(). Read and write through the Node, not node.fs(). Device nodes answer ENXIO. Root and chdir handles cannot be listed. Clone for child processes.

`NodeFs::<L>::new("devfs", now)`, `add("pts/0", Perm, Entry::{Dir, CharDevice(n), BlockDevice(n), Symlink, link_with(f), file(f)})`, `remove(path)`, `set_numbered(path, Arc<dyn Numbered>)`. Mount with mount_special or devices are inert. link_with and Numbered callbacks must not change names or mounts.

`romfs::build(&[Entry::{dir,file,symlink}(..).mode().owner().mtime()])`; `Romfs::new(&'static [u8])`, file_data(ino). The image needs empty dirs for every mount point.

`BlockCache::<L>::new(disk, env, CacheConfig::default())`: call flush_old(age_us) from a thread. One cache per disk, `Partition::new(cache, start, count)` on top.

File system authors: inode numbers stay stable across rename and are not reused while held. Hold/forget are counted and called on directories during every walk (keep them cheap). A removed held directory refuses new entries. Readdir cookies survive changes.

## Known gaps

* Not run in the kernel, in QEMU or on the Pi. Only host tests with the mock TestLock and RamDisk, plus bare metal compilation.
* The run's originating request is to boot the Pi from the plugged in USB stick. This module step did not inspect or write any block device, so preparing and booting the stick is still to be done.
* Not tested together with real fe-ext2 or fe-fat implementations.
* No performance measurements. All name changes share one namespace lock, and BlockCache holds one lock during device I/O.
* Linux protected_symlinks and protected_hardlinks are not implemented. Writing to a file does not clear set-id bits (they only take effect on mounts that allow suid).
* utimens is allowed to owner and root only.
* Numbered NodeFs inode numbers repeat when a number repeats: a working directory held in /proc/N would see a later process N. getcwd in a directory removed with NodeFs::remove still returns the old path.
* No remount, no recursive bind, nothing can be mounted over "/".
* A block that always fails to write stays pinned in the cache until the device is gone, and each flush reports it.
* romfs checksums metadata only and has no hard links or device nodes.

## Remarks on the contract

* fe-hal FileSystem has no open hook and no device number, so fe-vfs adds the trait SpecialFs for generated files and device nodes.
* fe-abi Stat has no rdev field: programs cannot see major/minor numbers of device nodes, only the kernel gets them through Node::device().
* FileSystem documentation should state what fe-vfs relies on: stable inode numbers across rename, no reuse while held, cheap counted hold/forget also on directories, refusal to create in a removed held directory, stable readdir cookies. The fe-ext2 and fe-fat authors need this. FAT inode numbers derived from the directory entry position would break it.
* FileSystem has no atomic append. fe-vfs serialises appends made through Node::write with a lock per file system.
* UTIMENS has no 'set to now' value, so a user with only write permission cannot touch a file.
* DESIGN.md should say that system.img must contain the empty mount point directories (dev, proc, tmp, run, data, etc, home, var, boot). This is a task for xtask.

## Remarks of the review

* Not run in the kernel, in QEMU or on the Pi. Host tests and bare metal compilation only.
* The kernel was not rebuilt after these changes. No public signature changed. Behaviour changes it can see: ENXIO for special nodes on disk, and chmod, chown and utimens now take the namespace lock, so NodeFs walk callbacks must not call them.
* Not tested together with fe-ext2 or fe-fat. They must keep inode numbers stable across rename and not reuse a held one.
* No performance measurements on the Cortex-A72. All name and attribute changes share one lock, and BlockCache holds its lock during device I/O.
* Node::path (getcwd) can return a path that never existed if parent directories are renamed while it runs. Found by reading, not fixed.
* NodeFs::remove of a directory that has something mounted on it leaves that mount unreachable, so it cannot be unmounted. Found by reading, not tested. Only the kernel calls remove.
* Removing a numbered NodeFs directory and registering a new set can make old inode numbers point at the new set. Numbered inode numbers also repeat when a process id repeats.
* Writing does not clear set-id bits. It has no effect today because only the read-only romfs honours them. Linux protected_symlinks and protected_hardlinks are not implemented.
* utimens is allowed to owner and root only, because the ABI has no 'set to now' value.
* For the integrator: kernel/src/file/tree.rs gives each tmpfs a limit of half of RAM, and names and page maps are not charged against it.
* The author's contract issues still stand: no rdev in Stat, no atomic append in FileSystem, and the FileSystem documentation does not state what fe-vfs relies on.
