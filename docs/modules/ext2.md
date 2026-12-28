# fe-ext2, the file system for user data

* State on 29 December 2026: **written, review not finished**
* Paths: `crates/fe-ext2`

## Task

Read and write ext2 (revision 1) that Linux tools accept without complaint. no_std with alloc, Ext2<L: RawMutex> over Arc<dyn BlockDevice>, implementing fe_hal::fs::FileSystem completely, including symbolic links (fast and slow), hard links, hold and forget for files that are deleted while open.
- Block sizes 1, 2 and 4 KiB, 128 and 256 byte inodes, features filetype, sparse_super, large_file. Refuse to mount unknown incompatible features, mount read-only for unknown read-only compatible ones. Direct, single, double and triple indirect blocks, sparse files. Allocation keeps files contiguous and spreads directories over groups. Modern timestamps where the inode has room.
- Caches of inodes and of bitmaps so that small writes do not read the same block again and again. Large reads and writes go to the device in long runs. Order the writes so that a power cut can lose recent data but never exposes blocks of other files or cross links blocks: data and bitmaps before the inode, the inode before the directory entry, and the reverse for deletion.
- The state field marks a mounted file system as not clean. mount reports whether it was clean.
- mkfs(device, options) with label, uuid from given random bytes, block size, reserved blocks and inode ratio. check(device, repair) -> Report: superblock and group descriptors (falls back to a backup superblock), inode tables, block pointers out of range or used twice, directory structure, link counts, bitmaps and counters, orphaned files into lost+found. With repair it fixes everything it reports, a second run is clean. The kernel runs it after an unclean shutdown.
- Everything read from the disk is untrusted.
Tests: unit tests, a long random sequence of operations compared with a model in memory, with e2fsck -fn (in /usr/sbin, works on an image file without root) reporting a clean file system at the end for every block size. Images made by mke2fs -t ext2 -d directory read back completely and equal, files written by this crate read back with debugfs. Cut the power at every n-th write with RamDisk::fail_after, then check that repair succeeds, e2fsck -fn is clean and synced files are intact. Filling the disk completely gives ENOSPC and stays consistent.

## Notes for users of this module

Ext2::<L>::mount(Arc<dyn BlockDevice>, MountOptions{read_only, barriers, now, cache_blocks}) -> Result<Ext2<L>>. MountOptions::default() has barriers on. FileSystem needs L: RawMutex + Send + Sync. L must be a sleeping lock, held across device I/O. Extra methods: was_clean(), read_only(), label(), uuid(), unmount().

mkfs(dev, &MkfsOptions{block_size, inode_size, bytes_per_inode, reserved_percent, label, uuid: [u8;16] (random), now}). Defaults: 4096, 256, 16384, 5.

check(dev, repair) -> Result<Report{problems, problem_count, repaired, unfixed, was_clean, used_backup_superblock, shared_blocks, reconnected, files, directories, used_blocks}>, is_clean().

Pitfalls:
- check only an unmounted volume. After unclean shutdown: mount, !was_clean(), drop, check(dev, true), mount again. A volume that was not clean stays so until checked.
- Call sync() periodically (free counters and some times reach disk only then) and unmount() at shutdown. Through Arc<dyn FileSystem> unmount is unreachable. Drop does it but hides errors, so keep the concrete Arc.
- Balance every hold() with forget(), or deleted files keep their space until unmount.
- After a failed device write the volume becomes read-only (EIO, then EROFS).
- The kernel resolves paths, follows symlinks, sets Stat.dev and checks permissions.
- Errors: mount EINVAL (not ext2), EOPNOTSUPP (incompatible features). check(repair) restores a lost superblock from a copy, so run it only on partitions known to be ext2.

## Known gaps

* Not run on the Pi or in QEMU. Compatibility was checked with e2fsck, mke2fs and debugfs 1.47.4 on image files, not by mounting with the Linux kernel.
* Largest test volume is about 40 MiB. Multi GiB partitions and speed on real USB or SD media are not measured. Files over 2 GiB are tested only as sparse files.
* Power cut tests use RamDisk::fail_after and a simulated write cache (the latter at 1 KiB blocks only). Torn or half written sectors are not modelled.
* check does not verify hash tree indexes or the entries inside extended attribute blocks made by other tools, so e2fsck could report damage there that check does not.
* Random damage targets descriptors, bitmaps, inodes, directory and indirect blocks of volumes made by this crate. Damage to resize inodes, hash indexes, attribute blocks and revision 0 volumes is not fuzzed.
* No preallocation: files written in turns can interleave. Directories are linear, so very large ones are slow.
* Allocations are not fallible: a kernel heap too small for check or for the descriptor table of a huge volume would panic.
* mkfs writes all inode tables and check reads them all, which may take a while on a large slow stick (not timed).

## Remarks on the contract

* fe_hal::fs::FileSystem gives write, truncate and set_attr no caller identity, so reserved blocks are granted by the file owner's uid (0) rather than by who is writing.
* FileSystem has no mknod and Stat has no device number: device nodes, pipes and socket files cannot be created on ext2, and existing device nodes show only their type. This matters if the kernel wants socket files on /var.
* FileSystem has no unmount, so a kernel that only holds dyn FileSystem cannot learn whether the final write back failed.
