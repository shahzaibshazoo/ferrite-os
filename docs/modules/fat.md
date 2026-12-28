# fe-fat, FAT file systems and partition tables

* State on 29 December 2026: **written, review not finished**
* Paths: `crates/fe-fat`

## Task

Needed for the boot partition of the Raspberry Pi, for USB sticks of the user, and by xtask on the laptop to build images. no_std with alloc, Fat<L: RawMutex> over Arc<dyn BlockDevice>.
- FAT12, FAT16 and FAT32 reading and writing with long file names (creation with correct short names and checksums, case-insensitive lookup, UTF-16 including surrogates, names with trailing dots or spaces and other illegal characters rejected with EINVAL), implementing fe_hal::fs::FileSystem completely. Inode numbers are stable while the file system is mounted, also for empty files and after rename. Owner and mode are synthetic and given at mount time. Read-only attribute, time stamps with the 2 second resolution, deleted while open, rename over an existing file.
- FAT caching so that long files are fast, contiguous allocation, FSInfo sector, both FAT copies kept equal, dirty flag set while mounted for writing. Update order that never cross links after a power cut. Cluster chains with loops or out of range values give EIO and never hang.
- mkfs for FAT32 (and FAT16 for small volumes) with label and volume id, layout accepted by fsck.vfat and by the Raspberry Pi firmware (512 byte sectors, partition type 0x0C, sensible cluster size, partition start aligned to 4 MiB).
- Partition tables: read MBR with extended partitions and GPT with both headers and CRC checks, list partitions with type, name, start and size after sanity checks for overlap and range. Write an MBR with up to four partitions, keeping boot code and disk signature. Detect the file system type on a partition (FAT, ext2/3/4, exFAT, NTFS, swap, unknown) from its content.
Tests: random operations compared with a model, then fsck.vfat -n (in /usr/sbin) clean and the content equal when read with mcopy and mdir from $FERRITE_BUILD/bin. Images made with mkfs.vfat from the laptop and mcopy read back equal. Partition tables written here are read correctly by sfdisk -l (in /usr/sbin) on an image file and the other way round. Power cuts with RamDisk::fail_after, hostile images.

## Notes for users of this module

Fat::<L>::mount(Arc<dyn BlockDevice>, MountOptions) -> Result<Fat<L>>. L: RawMutex + Send + Sync, use a sleeping lock. MountOptions { read_only, uid, gid, file_mode, dir_mode, utc_offset_minutes }, Default is rw, root, 0644/0755, UTC.
Also: unmount(), was_clean(), read_only(), fat_type(), label(), volume_id(). Root inode is 1.

mkfs(Arc<dyn BlockDevice>, &MkfsOptions { label, volume_id, fat_type, sectors_per_cluster, hidden_sectors }) -> Result<FatType>. It formats the whole device, so pass a partition view (fe_vfs::Partition).
read_table(&dyn BlockDevice) -> Result<Table { scheme, entries, problems }>. Entry { number, start, blocks, kind, name, bootable, id }. Skip kind.is_extended().
write_mbr(&dyn BlockDevice, &[MbrPartition { bootable, kind, start, blocks }], Option<u32>). ALIGNMENT = 4 MiB, mbr_type::FAT32_LBA.
detect(&dyn BlockDevice, start, blocks) -> Result<Content>. Content::name(), is_fat(). All positions are in device blocks.

Pitfalls:
- Durable only after sync, the last forget of a written file, or unmount. There is no timer, so the kernel should call sync now and then. forget cannot report errors.
- A failed device write makes the volume read-only, and sync then returns EIO.
- Unmount or drop clears the in-use mark.
- A rename to a free name is not atomic (a power cut can leave the file as lost clusters). Rename over an existing file always keeps the target, so xtask and updaters should write a temporary file and rename it over the old one.
- Rename over a file keeps the target's spelling.
- Only the read-only attribute is stored from mode. A foreign uid/gid in set_attr gives EPERM.
- Directory nlink is 1. ctime equals mtime.
- Put BlockCache under the partition. Its flush must write everything, ordering depends on it.

## Known gaps

* Not tested on a real Pi, with the Pi firmware, or in QEMU. Firmware acceptance of the mkfs and MBR layout rests on fsck.vfat, blkid, sfdisk and mtools only.
* mkfs tested up to 600 MiB. The cluster size rules for volumes above 8 GiB and FAT32 volumes of USB stick size were not run.
* No real USB or SD hardware: flush cost and speed are unmeasured.
* 4 KiB block devices were tested only with a wrapper over a RAM disk. GPT on 4 KiB blocks was not tested.
* The reordering write cache power test runs on FAT16 only. FAT32 has ordered-write cuts. FAT12 has no power cut test, and a FAT12 entry spanning two sectors can be torn.
* A rename to a free name is not atomic unless both entries share a sector (lost clusters, never a cross link).
* mtools truncates characters outside the basic plane, so surrogate names are verified only by this crate, the raw bytes and fsck.
* GPT and logical partitions are read but not written. There is no check or repair function (fsck.vfat does that on the laptop). exFAT and NTFS are only detected.
* Every looked up or listed file is remembered until unmount (about 150 bytes each, estimated), so inode numbers stay stable.
* create, mkdir-less attribute changes and set_attr without a data write are not flushed until sync or unmount.

## Remarks on the contract

* fe-vfs, Vfs::rename: when source and target resolve to the same inode it returns Ok without calling the file system. On a case-insensitive volume 'mv a.txt A.txt' therefore does nothing. It should also compare the two names (or let the file system decide). fe-fat handles the case-only rename itself.
* fe-hal FileSystem::rename promises atomic replace as POSIX does. FAT cannot guarantee that across sectors, see gaps.
* fe-hal FileSystem::forget returns nothing, so a failed write-back on close is only reported by a later operation or sync.
* The kernel needs to call sync periodically (and on shutdown unmount) for FAT and any other write-back file system. DESIGN.md does not say who does this.
* DESIGN.md does not say which time zone FAT times use. MountOptions::utc_offset_minutes defaults to 0 (UTC), the kernel or init can set it from /etc/ferrite.conf.
