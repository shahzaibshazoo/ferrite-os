//! Disks and partitions: their nodes in /dev, a cache for each disk, and the file systems on them.

use crate::env::ENV;
use crate::file::File;
use crate::sync::{RawSleep, Sleep, SleepLock, SpinLock, WaitQueue};
use crate::time::{now_ns, realtime};
use crate::{dev, sched};
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use fe_abi::fs::{FileType, Stat};
use fe_abi::{Errno, Result};
use fe_ext2::Ext2;
use fe_fat::{Fat, Scheme};
use fe_hal::fs::FileSystem;
use fe_hal::{BlockDevice, BlockError};
use fe_vfs::{BlockCache, CacheConfig, Partition, Perm};

/// A disk or a partition.
struct Volume {
    name: String,
    device: Arc<dyn BlockDevice>,
    /// The disk that a partition is on.
    disk: Option<Arc<Volume>>,
    /// True while this volume itself is mounted.
    mounted: AtomicBool,
    /// Number of mounted partitions on this disk (0 for partitions).
    part_mounts: AtomicUsize,
    /// Number of in-flight raw writes on this volume or (for disks) on its partitions.
    raw_writers: AtomicUsize,
    /// Serializes raw block writes on the disk so aligned and unaligned writes never race.
    io_lock: SleepLock<()>,
}

/// Serializes mount claims and raw-write start/end transitions across volumes and their parent disk.
static MOUNT_LOCK: SpinLock<()> = SpinLock::new(());

/// What went to and came from a disk itself, below the cache.
#[derive(Default)]
struct Traffic {
    reads: AtomicU64,
    read_bytes: AtomicU64,
    writes: AtomicU64,
    written_bytes: AtomicU64,
    flushes: AtomicU64,
    /// Time with a request under way, in microseconds. Requests that overlap count twice.
    busy_us: AtomicU64,
}

struct Counted {
    device: Arc<dyn BlockDevice>,
    traffic: Arc<Traffic>,
}

impl Counted {
    fn timed(&self, count: &AtomicU64, work: impl FnOnce() -> Done) -> Done {
        let start = now_ns();
        let done = work();
        count.fetch_add(1, Ordering::Relaxed);
        self.traffic
            .busy_us
            .fetch_add((now_ns() - start) / 1000, Ordering::Relaxed);
        done
    }
}

impl BlockDevice for Counted {
    fn block_size(&self) -> usize {
        self.device.block_size()
    }
    fn block_count(&self) -> u64 {
        self.device.block_count()
    }
    fn read_blocks(&self, lba: u64, buf: &mut [u8]) -> Done {
        self.traffic
            .read_bytes
            .fetch_add(buf.len() as u64, Ordering::Relaxed);
        self.timed(&self.traffic.reads, || self.device.read_blocks(lba, buf))
    }
    fn write_blocks(&self, lba: u64, buf: &[u8]) -> Done {
        self.traffic
            .written_bytes
            .fetch_add(buf.len() as u64, Ordering::Relaxed);
        self.timed(&self.traffic.writes, || self.device.write_blocks(lba, buf))
    }
    fn flush(&self) -> Done {
        self.timed(&self.traffic.flushes, || self.device.flush())
    }
    fn read_only(&self) -> bool {
        self.device.read_only()
    }
}

struct Disk {
    name: String,
    traffic: Arc<Traffic>,
    cache: Arc<BlockCache<RawSleep>>,
    volumes: Vec<Arc<Volume>>,
}

static DISKS: SleepLock<Vec<Disk>> = SleepLock::new(Vec::new());
/// Woken when a disk comes or goes.
static CHANGED: WaitQueue = WaitQueue::new();

/// What block devices answer.
type Done = core::result::Result<(), BlockError>;

/// How long written data may stay in memory only.
const WRITE_BACK_US: u64 = 5_000_000;

impl Volume {
    fn new(name: &str, device: Arc<dyn BlockDevice>, disk: Option<Arc<Volume>>) -> Arc<Volume> {
        Arc::new(Volume {
            name: String::from(name),
            device,
            disk,
            mounted: AtomicBool::new(false),
            part_mounts: AtomicUsize::new(0),
            raw_writers: AtomicUsize::new(0),
            io_lock: SleepLock::new(()),
        })
    }

    fn bytes(&self) -> u64 {
        self.device
            .block_count()
            .saturating_mul(self.device.block_size() as u64)
    }

    fn root(&self) -> &Volume {
        self.disk.as_deref().unwrap_or(self)
    }

    fn is_mounted(&self) -> bool {
        let _g = MOUNT_LOCK.lock();
        self.mounted.load(Ordering::Relaxed) || self.part_mounts.load(Ordering::Relaxed) != 0
    }
}

/// The device of a mounted file system. Nobody else can write to the volume as long as it exists.
struct Claim(Arc<Volume>);

impl Claim {
    fn new(v: &Arc<Volume>) -> Result<Arc<Claim>> {
        let _g = MOUNT_LOCK.lock();
        if v.mounted.load(Ordering::Relaxed) {
            return Err(Errno::EBUSY);
        }
        if let Some(d) = &v.disk {
            if d.mounted.load(Ordering::Relaxed)
                || v.raw_writers.load(Ordering::Relaxed) != 0
                || d.raw_writers.load(Ordering::Relaxed) != 0
            {
                return Err(Errno::EBUSY);
            }
            v.mounted.store(true, Ordering::Relaxed);
            d.part_mounts.fetch_add(1, Ordering::Relaxed);
        } else {
            if v.part_mounts.load(Ordering::Relaxed) != 0
                || v.raw_writers.load(Ordering::Relaxed) != 0
            {
                return Err(Errno::EBUSY);
            }
            v.mounted.store(true, Ordering::Relaxed);
        }
        Ok(Arc::new(Claim(v.clone())))
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        let _g = MOUNT_LOCK.lock();
        self.0.mounted.store(false, Ordering::Relaxed);
        if let Some(d) = &self.0.disk {
            d.part_mounts.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

struct RawWriteGuard<'a>(&'a Volume);

impl<'a> RawWriteGuard<'a> {
    fn enter(v: &'a Volume) -> Result<RawWriteGuard<'a>> {
        let _g = MOUNT_LOCK.lock();
        if v.mounted.load(Ordering::Relaxed) || v.part_mounts.load(Ordering::Relaxed) != 0 {
            return Err(Errno::EBUSY);
        }
        if let Some(d) = &v.disk
            && d.mounted.load(Ordering::Relaxed)
        {
            return Err(Errno::EBUSY);
        }
        v.raw_writers.fetch_add(1, Ordering::Relaxed);
        if let Some(d) = &v.disk {
            d.raw_writers.fetch_add(1, Ordering::Relaxed);
        }
        Ok(RawWriteGuard(v))
    }
}

impl Drop for RawWriteGuard<'_> {
    fn drop(&mut self) {
        let _g = MOUNT_LOCK.lock();
        self.0.raw_writers.fetch_sub(1, Ordering::Relaxed);
        if let Some(d) = &self.0.disk {
            d.raw_writers.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

impl BlockDevice for Claim {
    fn block_size(&self) -> usize {
        self.0.device.block_size()
    }
    fn block_count(&self) -> u64 {
        self.0.device.block_count()
    }
    fn read_blocks(&self, lba: u64, buf: &mut [u8]) -> Done {
        self.0.device.read_blocks(lba, buf)
    }
    fn write_blocks(&self, lba: u64, buf: &[u8]) -> Done {
        self.0.device.write_blocks(lba, buf)
    }
    fn flush(&self) -> Done {
        self.0.device.flush()
    }
    fn read_only(&self) -> bool {
        self.0.device.read_only()
    }
}

/// An open disk or partition, read and written like a file.
struct RawFile(Arc<Volume>);

impl RawFile {
    /// The whole blocks around a range: first block, offset of the range in them and a buffer of their size.
    fn around(&self, at: u64, len: usize) -> Result<(u64, usize, Vec<u8>)> {
        let size = self.0.device.block_size();
        if size == 0 {
            return Err(Errno::EIO);
        }
        let first = at / size as u64;
        let skip = (at % size as u64) as usize;
        let total = skip
            .checked_add(len)
            .and_then(|n| n.checked_next_multiple_of(size))
            .ok_or(Errno::EINVAL)?;
        let mut buf = Vec::new();
        buf.try_reserve_exact(total).map_err(|_| Errno::ENOMEM)?;
        buf.resize(total, 0);
        Ok((first, skip, buf))
    }
}

impl File for RawFile {
    fn stat(&self) -> Result<Stat> {
        Ok(Stat {
            kind: FileType::BlockDev,
            mode: 0o600,
            nlink: 1,
            size: self.0.bytes(),
            ..Stat::default()
        })
    }

    fn size(&self) -> Result<u64> {
        Ok(self.0.bytes())
    }

    fn read(&self, at: &mut u64, buf: &mut [u8], _how: Sleep) -> Result<usize> {
        let n = (buf.len() as u64).min(self.0.bytes().saturating_sub(*at)) as usize;
        if n == 0 {
            return Ok(0);
        }
        let (first, skip, mut blocks) = self.around(*at, n)?;
        self.0.device.read_blocks(first, &mut blocks)?;
        buf[..n].copy_from_slice(&blocks[skip..skip + n]);
        *at += n as u64;
        Ok(n)
    }

    fn write(&self, at: &mut u64, buf: &[u8], _how: Sleep) -> Result<usize> {
        let _io = self.0.root().io_lock.lock();
        let _active = RawWriteGuard::enter(&self.0)?;
        let n = (buf.len() as u64).min(self.0.bytes().saturating_sub(*at)) as usize;
        if n == 0 {
            return Err(Errno::ENOSPC);
        }
        let (first, skip, mut blocks) = self.around(*at, n)?;
        if blocks.len() != n {
            self.0.device.read_blocks(first, &mut blocks)?;
        }
        blocks[skip..skip + n].copy_from_slice(&buf[..n]);
        self.0.device.write_blocks(first, &blocks)?;
        *at += n as u64;
        Ok(n)
    }

    fn sync(&self) -> Result<()> {
        Ok(self.0.device.flush()?)
    }
}

fn size_text(bytes: u64) -> String {
    match bytes / 1_000_000 {
        mb @ 0..10_000 => format!("{mb} MB"),
        mb => format!("{}.{} GB", mb / 1000, mb % 1000 / 100),
    }
}

fn publish(v: &Arc<Volume>) {
    let own = v.clone();
    let node = dev::add_block(&v.name, Perm::new(0o600), move |_| {
        Ok(Arc::new(RawFile(own.clone())))
    });
    if let Err(e) = node {
        error!("disk: no node for {}: {}", v.name, e.message());
    }
}

/// Makes a disk known under a new name such as "usb0" and finds its partitions.
pub fn add_disk(prefix: &str, device: Arc<dyn BlockDevice>, description: &str) -> Result<String> {
    let bs = device.block_size();
    if bs == 0 || !bs.is_power_of_two() {
        return Err(Errno::EINVAL);
    }
    // A share of the memory, so that small boards keep room for programs.
    let pages = crate::mm::frame::stats().0;
    let config = CacheConfig {
        blocks: (pages / 32).clamp(1024, 16_384),
        ..CacheConfig::default()
    };
    let traffic = Arc::new(Traffic::default());
    let device = Arc::new(Counted {
        device,
        traffic: traffic.clone(),
    });
    let cache = Arc::new(BlockCache::<RawSleep>::new(device, &ENV, config)?);
    let table = fe_fat::read_table(&*cache);
    let mut disks = DISKS.lock();
    let name = (0..)
        .map(|n| format!("{prefix}{n}"))
        .find(|n| disks.iter().all(|d| d.name != *n))
        .ok_or(Errno::ENOMEM)?;
    let whole = Volume::new(&name, cache.clone(), None);
    info!(
        "disk: {name} is {description}, {}{}",
        size_text(whole.bytes()),
        if cache.read_only() { ", read only" } else { "" }
    );
    let mut volumes = alloc::vec![whole.clone()];
    match table {
        Ok(t) => {
            for p in &t.problems {
                warn!("disk: {name}: {p}");
            }
            for e in t.entries.iter().filter(|e| !e.kind.is_extended()) {
                let part = match Partition::new(cache.clone(), e.start, e.blocks) {
                    Ok(p) => p,
                    Err(_) => continue,
                };
                let v = Volume::new(
                    &format!("{name}p{}", e.number),
                    Arc::new(part),
                    Some(whole.clone()),
                );
                info!(
                    "disk: {} is {}, {}",
                    v.name,
                    size_text(v.bytes()),
                    e.kind.describe()
                );
                volumes.push(v);
            }
            if t.scheme == Scheme::None {
                debug!("disk: {name} has no partitions");
            }
        }
        Err(e) => warn!(
            "disk: {name}: the partition table cannot be read: {}",
            e.message()
        ),
    }
    volumes.iter().for_each(publish);
    disks.push(Disk {
        name: name.clone(),
        traffic,
        cache,
        volumes,
    });
    drop(disks);
    CHANGED.wake_all();
    Ok(name)
}

/// The disk is gone. File systems on it give errors until they are unmounted.
pub fn remove_disk(name: &str) {
    let gone = {
        let mut disks = DISKS.lock();
        let i = disks.iter().position(|d| d.name == name);
        i.map(|i| disks.remove(i))
    };
    let Some(disk) = gone else { return };
    info!("disk: {name} is gone");
    for v in &disk.volumes {
        dev::remove(&v.name);
        if v.disk.is_some() && v.is_mounted() {
            warn!("disk: {} was still mounted", v.name);
        }
    }
    CHANGED.wake_all();
}

fn find(source: &str) -> Result<Arc<Volume>> {
    let name = source.strip_prefix("/dev/").ok_or(Errno::ENODEV)?;
    DISKS
        .lock()
        .iter()
        .flat_map(|d| &d.volumes)
        .find(|v| v.name == name)
        .cloned()
        .ok_or(Errno::ENODEV)
}

/// Opens the file system of type `kind` ("ext2" or "fat") on a device such as "/dev/usb0p2".
/// FAT has no owners, there all files belong to `owner` (uid and gid).
pub fn open_file_system(
    source: &str,
    kind: &str,
    read_only: bool,
    owner: (u32, u32),
) -> Result<Arc<dyn FileSystem>> {
    let volume = find(source)?;
    match kind {
        "ext2" => {
            let options = fe_ext2::MountOptions {
                read_only,
                now: realtime(),
                ..Default::default()
            };
            let claim = Claim::new(&volume)?;
            let fs = Ext2::<RawSleep>::mount(claim.clone(), options)?;
            if fs.was_clean() || fs.read_only() {
                return Ok(Arc::new(fs));
            }
            drop(fs);
            warn!("disk: {source} was not unmounted, checking it");
            let report = fe_ext2::check(claim.clone(), true)?;
            for p in report.problems.iter().take(10) {
                warn!("disk: {source}: {p}");
            }
            info!(
                "disk: {source}: {} files, {} problems, {} left",
                report.files, report.problem_count, report.unfixed
            );
            Ok(Arc::new(Ext2::<RawSleep>::mount(claim, options)?))
        }
        "fat" => {
            let options = fe_fat::MountOptions {
                read_only,
                uid: owner.0,
                gid: owner.1,
                ..Default::default()
            };
            Ok(Arc::new(Fat::<RawSleep>::mount(
                Claim::new(&volume)?,
                options,
            )?))
        }
        _ => Err(Errno::ENODEV),
    }
}

/// Starts the thread that writes changed blocks back to the disks.
pub fn init() {
    let started = sched::spawn("[flush]", sched::Class::Fair, || {
        loop {
            sched::sleep_ns(1_000_000_000);
            let caches: Vec<_> = DISKS.lock().iter().map(|d| d.cache.clone()).collect();
            for c in caches {
                // The cache remembers the error for the next `sync`.
                let _ = c.flush_old(WRITE_BACK_US);
            }
        }
    });
    if started.is_err() {
        error!("disk: no memory for the write back thread");
    }
}

/// Text for /proc.
pub fn statistics() -> String {
    let mut text = String::from(
        "disk    reads   read_kB  writes  written_kB  flushes  busy_ms    hits  misses  cached_kB  dirty_kB\n",
    );
    for d in DISKS.lock().iter() {
        let n = |c: &AtomicU64| c.load(Ordering::Relaxed);
        let (t, c) = (&d.traffic, d.cache.stats());
        text += &format!(
            "{:<6}{:>7}{:>10}{:>8}{:>12}{:>9}{:>9}{:>8}{:>8}{:>11}{:>10}\n",
            d.name,
            n(&t.reads),
            n(&t.read_bytes) / 1024,
            n(&t.writes),
            n(&t.written_bytes) / 1024,
            n(&t.flushes),
            n(&t.busy_us) / 1000,
            c.hits,
            c.misses,
            c.cached * 4,
            c.dirty * 4,
        );
    }
    text
}
