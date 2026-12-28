//! The block cache and partitions, against a disk in memory that can fail.

mod common;

use common::Rng;
use fe_hal::mock::{MockEnv, RamDisk, TestLock};
use fe_hal::{BlockDevice, BlockError, Env};
use fe_vfs::{BlockCache, CacheConfig, Partition};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// A RamDisk that records requests and fails on chosen blocks.
struct Disk {
    ram: RamDisk,
    /// Writes that reached the disk: first block and number of blocks.
    writes: Mutex<Vec<(u64, u64)>>,
    reads: Mutex<Vec<(u64, u64)>>,
    bad_read: Mutex<BTreeSet<u64>>,
    bad_write: Mutex<BTreeSet<u64>>,
    flushes: AtomicU64,
    /// Writes asked for, the failed ones included.
    write_attempts: AtomicU64,
    flush_fails: AtomicBool,
    gone: AtomicBool,
}

impl Disk {
    fn new(bytes: usize) -> Arc<Disk> {
        Arc::new(Disk {
            ram: RamDisk::new(bytes),
            writes: Mutex::default(),
            reads: Mutex::default(),
            bad_read: Mutex::default(),
            bad_write: Mutex::default(),
            flushes: AtomicU64::new(0),
            write_attempts: AtomicU64::new(0),
            flush_fails: AtomicBool::new(false),
            gone: AtomicBool::new(false),
        })
    }

    fn check(&self, bad: &Mutex<BTreeSet<u64>>, lba: u64, len: usize) -> Result<(), BlockError> {
        if self.gone.load(Ordering::SeqCst) {
            return Err(BlockError::Gone);
        }
        let range = lba..lba + len as u64 / 512;
        match bad.lock().unwrap().range(range).next() {
            Some(_) => Err(BlockError::Io),
            None => Ok(()),
        }
    }

    fn taken_writes(&self) -> Vec<(u64, u64)> {
        std::mem::take(&mut *self.writes.lock().unwrap())
    }

    fn taken_reads(&self) -> Vec<(u64, u64)> {
        std::mem::take(&mut *self.reads.lock().unwrap())
    }

    fn sector(&self, lba: u64) -> u8 {
        self.ram.snapshot()[lba as usize * 512]
    }
}

impl BlockDevice for Disk {
    fn block_count(&self) -> u64 {
        self.ram.block_count()
    }
    fn read_blocks(&self, lba: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        self.check(&self.bad_read, lba, buf.len())?;
        self.reads
            .lock()
            .unwrap()
            .push((lba, buf.len() as u64 / 512));
        self.ram.read_blocks(lba, buf)
    }
    fn write_blocks(&self, lba: u64, buf: &[u8]) -> Result<(), BlockError> {
        self.write_attempts.fetch_add(1, Ordering::SeqCst);
        self.check(&self.bad_write, lba, buf.len())?;
        self.writes
            .lock()
            .unwrap()
            .push((lba, buf.len() as u64 / 512));
        self.ram.write_blocks(lba, buf)
    }
    fn flush(&self) -> Result<(), BlockError> {
        if self.gone.load(Ordering::SeqCst) {
            return Err(BlockError::Gone);
        }
        if self.flush_fails.load(Ordering::SeqCst) {
            return Err(BlockError::Io);
        }
        self.flushes.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

fn cache_of(disk: &Arc<Disk>, config: CacheConfig) -> (BlockCache<TestLock>, &'static MockEnv) {
    let env = MockEnv::leak();
    (BlockCache::new(disk.clone(), env, config).unwrap(), env)
}

fn small(blocks: usize) -> CacheConfig {
    CacheConfig {
        blocks,
        read_ahead: 8,
        max_write: 16,
    }
}

fn sector(cache: &dyn BlockDevice, lba: u64) -> Result<u8, BlockError> {
    let mut buf = [0; 512];
    cache.read_blocks(lba, &mut buf)?;
    assert!(buf.iter().all(|&b| b == buf[0]));
    Ok(buf[0])
}

#[test]
fn writes_wait_in_the_cache_until_flush() {
    let disk = Disk::new(1 << 20);
    let (cache, _) = cache_of(&disk, small(64));
    cache.write_blocks(3, &[1; 512]).unwrap();
    assert_eq!(disk.sector(3), 0);
    assert_eq!(sector(&cache, 3), Ok(1));
    assert_eq!(cache.stats().dirty, 1);
    cache.flush().unwrap();
    assert_eq!((disk.sector(3), disk.sector(2)), (1, 0));
    assert_eq!(disk.flushes.load(Ordering::SeqCst), 1);
    assert_eq!(cache.stats().dirty, 0);
    disk.taken_writes();
    cache.flush().unwrap();
    assert!(disk.taken_writes().is_empty());
}

#[test]
fn neighbours_are_joined_and_written_in_ascending_order() {
    let disk = Disk::new(1 << 20);
    let (cache, _) = cache_of(&disk, small(256));
    // Cache blocks 9, 2, 0, 1 and 10, in that order.
    for block in [9, 2, 0, 1, 10] {
        cache
            .write_blocks(block * 8, &[block as u8 + 1; 4096])
            .unwrap();
    }
    cache.flush().unwrap();
    assert_eq!(disk.taken_writes(), [(0, 24), (72, 16)]);
    // A run longer than the limit is split.
    for block in (0..40).rev() {
        cache.write_blocks(block * 8, &[2; 4096]).unwrap();
    }
    cache.flush().unwrap();
    assert_eq!(disk.taken_writes(), [(0, 128), (128, 128), (256, 64)]);
}

#[test]
fn eviction_keeps_the_recently_used_and_loses_nothing() {
    let disk = Disk::new(1 << 20);
    let (cache, _) = cache_of(
        &disk,
        CacheConfig {
            blocks: 4,
            read_ahead: 0,
            max_write: 1,
        },
    );
    for block in 0..4 {
        cache
            .write_blocks(block * 8, &[block as u8 + 1; 512])
            .unwrap();
    }
    // Block 0 is used again, so block 1 is the oldest.
    assert_eq!(sector(&cache, 0), Ok(1));
    cache.write_blocks(80, &[9; 512]).unwrap();
    assert_eq!(disk.taken_writes(), [(8, 8)]);
    assert_eq!(cache.stats().cached, 4);
    for block in 0..4 {
        assert_eq!(sector(&cache, block * 8), Ok(block as u8 + 1));
    }
}

#[test]
fn partial_writes_keep_the_rest_of_the_block() {
    let disk = Disk::new(64 * 512);
    disk.ram.write_blocks(0, &[5; 8192]).unwrap();
    let (cache, _) = cache_of(&disk, small(16));
    cache.write_blocks(2, &[7; 1024]).unwrap();
    cache.flush().unwrap();
    let data = disk.ram.snapshot();
    assert_eq!((data[0], data[1024], data[2047], data[2048]), (5, 7, 7, 5));
    // A whole block does not have to be read first.
    disk.taken_reads();
    cache.write_blocks(16, &[1; 4096]).unwrap();
    assert!(disk.taken_reads().is_empty());
}

#[test]
fn sequential_readers_get_read_ahead() {
    let disk = Disk::new(1 << 20);
    let (cache, _) = cache_of(&disk, small(128));
    for lba in 0..512 {
        sector(&cache, lba).unwrap();
    }
    let reads = disk.taken_reads();
    assert!(reads.len() <= 14, "{reads:?}");
    assert!(cache.stats().hits > 450);

    // Jumping around reads only what is asked for.
    for lba in [800, 1600, 1000, 1400] {
        sector(&cache, lba).unwrap();
    }
    assert!(disk.taken_reads().iter().all(|r| r.1 == 8));
}

#[test]
fn read_ahead_survives_other_readers_in_between() {
    let disk = Disk::new(1 << 20);
    let (cache, _) = cache_of(&disk, small(256));
    // Two files read in turns, and a table that is looked at before each step.
    for i in 0..256 {
        sector(&cache, 1800).unwrap();
        sector(&cache, i).unwrap();
        sector(&cache, 1024 + i).unwrap();
    }
    let reads = disk.taken_reads();
    assert!(reads.len() <= 20, "{reads:?}");
}

#[test]
fn flush_old_flushes_what_went_out_before_a_failure() {
    let disk = Disk::new(1 << 20);
    let (cache, _) = cache_of(&disk, small(64));
    cache.write_blocks(0, &[1; 512]).unwrap();
    cache.write_blocks(80, &[2; 512]).unwrap();
    disk.bad_write.lock().unwrap().insert(80);
    assert_eq!(cache.flush_old(0), Err(BlockError::Io));
    assert_eq!(disk.sector(0), 1);
    assert_eq!(disk.flushes.load(Ordering::SeqCst), 1);
}

#[test]
fn the_end_of_an_odd_sized_disk_works() {
    // 19 sectors: the third cache block has only 3.
    let disk = Disk::new(19 * 512);
    let (cache, _) = cache_of(&disk, small(16));
    assert_eq!(cache.block_count(), 19);
    cache.write_blocks(18, &[4; 512]).unwrap();
    cache.write_blocks(14, &[3; 4 * 512]).unwrap();
    for lba in 0..19 {
        sector(&cache, lba).unwrap();
    }
    cache.flush().unwrap();
    assert_eq!((disk.sector(17), disk.sector(18)), (3, 4));
    let mut buf = [0; 1024];
    assert_eq!(cache.read_blocks(18, &mut buf), Err(BlockError::OutOfRange));
    assert_eq!(cache.write_blocks(19, &buf), Err(BlockError::OutOfRange));
    assert_eq!(
        cache.read_blocks(u64::MAX, &mut buf),
        Err(BlockError::OutOfRange)
    );
    assert_eq!(
        cache.read_blocks(0, &mut buf[..100]),
        Err(BlockError::OutOfRange)
    );
    assert_eq!(cache.read_blocks(19, &mut []), Ok(()));
}

#[test]
fn large_requests_go_around_the_cache_and_stay_coherent() {
    let disk = Disk::new(1 << 20);
    let (cache, _) = cache_of(&disk, small(16));
    cache.write_blocks(5, &[1; 512]).unwrap();
    let mut big = vec![0; 40 * 4096];
    cache.read_blocks(0, &mut big).unwrap();
    assert_eq!((big[5 * 512], big[4 * 512]), (1, 0), "newer data wins");
    let data = vec![2; 40 * 4096];
    cache.write_blocks(0, &data).unwrap();
    assert_eq!(disk.sector(5), 2);
    assert_eq!(sector(&cache, 5), Ok(2));
    assert_eq!(cache.stats().dirty, 0);
    cache.flush().unwrap();
    assert_eq!(disk.sector(5), 2);
    // A large write that covers only part of a dirty block leaves it dirty.
    cache.write_blocks(400, &[3; 4096]).unwrap();
    cache.write_blocks(404, &data[..20 * 4096]).unwrap();
    cache.flush().unwrap();
    assert_eq!((disk.sector(400), disk.sector(404)), (3, 2));
}

#[test]
fn only_old_blocks_are_written_by_flush_old() {
    let disk = Disk::new(1 << 20);
    let (cache, env) = cache_of(&disk, small(64));
    cache.write_blocks(0, &[1; 512]).unwrap();
    env.delay_us(10_000);
    cache.write_blocks(80, &[2; 512]).unwrap();
    cache.flush_old(5_000).unwrap();
    assert_eq!((disk.sector(0), disk.sector(80)), (1, 0));
    assert_eq!(disk.flushes.load(Ordering::SeqCst), 1);
    cache.flush_old(5_000).unwrap();
    assert_eq!(disk.flushes.load(Ordering::SeqCst), 1, "nothing to do");
    // Writing again does not make a block younger.
    cache.write_blocks(160, &[3; 512]).unwrap();
    env.delay_us(4_000);
    cache.write_blocks(160, &[4; 512]).unwrap();
    env.delay_us(2_000);
    cache.flush_old(5_000).unwrap();
    assert_eq!(disk.sector(160), 4);
}

#[test]
fn a_failed_write_back_is_reported_and_tried_again() {
    let disk = Disk::new(1 << 20);
    let (cache, _) = cache_of(&disk, small(64));
    for block in 0..6 {
        cache.write_blocks(block * 8, &[9; 4096]).unwrap();
    }
    disk.bad_write.lock().unwrap().insert(3 * 8 + 1);
    assert_eq!(cache.flush(), Err(BlockError::Io));
    // Only the bad block stays back.
    assert_eq!(cache.stats().dirty, 1);
    for block in 0..6 {
        assert_eq!(disk.sector(block * 8), if block == 3 { 0 } else { 9 });
    }
    assert_eq!(cache.flush(), Err(BlockError::Io));
    assert_eq!(sector(&cache, 24), Ok(9), "the data is not lost");
    disk.bad_write.lock().unwrap().clear();
    assert_eq!(cache.flush(), Ok(()));
    assert_eq!(disk.sector(24), 9);
}

#[test]
fn errors_of_the_background_reach_the_next_flush() {
    let disk = Disk::new(1 << 20);
    let (cache, _) = cache_of(&disk, small(64));
    cache.write_blocks(0, &[1; 512]).unwrap();
    disk.bad_write.lock().unwrap().insert(0);
    assert_eq!(cache.flush_old(0), Err(BlockError::Io));
    disk.bad_write.lock().unwrap().clear();
    assert_eq!(cache.flush_old(0), Ok(()));
    assert_eq!(disk.sector(0), 1);
    // Everything is written, the flush still tells of the failure, once.
    assert_eq!(cache.flush(), Err(BlockError::Io));
    assert_eq!(cache.flush(), Ok(()));

    disk.flush_fails.store(true, Ordering::SeqCst);
    assert_eq!(cache.flush(), Err(BlockError::Io));
}

#[test]
fn a_cache_full_of_unwritable_blocks_returns_errors() {
    let disk = Disk::new(1 << 20);
    let (cache, _) = cache_of(&disk, small(8));
    disk.bad_write.lock().unwrap().extend(0..64);
    for block in 0..8 {
        cache.write_blocks(block * 8, &[1; 4096]).unwrap();
    }
    assert_eq!(cache.write_blocks(512, &[2; 4096]), Err(BlockError::Io));
    // Reading still works, it just cannot be kept.
    assert_eq!(sector(&cache, 800), Ok(0));
    assert_eq!(sector(&cache, 0), Ok(1));
    assert_eq!(cache.stats().dirty, 8);
    disk.bad_write.lock().unwrap().clear();
    cache.write_blocks(512, &[2; 4096]).unwrap();
    assert_eq!(cache.flush(), Err(BlockError::Io));
    assert_eq!(cache.flush(), Ok(()));
    assert_eq!((disk.sector(0), disk.sector(512)), (1, 2));
}

#[test]
fn a_read_tries_unwritable_blocks_only_once() {
    let disk = Disk::new(1 << 20);
    let (cache, _) = cache_of(&disk, small(64));
    disk.bad_write.lock().unwrap().extend(0..512);
    for block in 0..64 {
        cache.write_blocks(block * 8, &[1; 4096]).unwrap();
    }
    disk.write_attempts.store(0, Ordering::SeqCst);
    let mut data = vec![9; 16 * 4096];
    cache.read_blocks(1024, &mut data).unwrap();
    assert!(data.iter().all(|&b| b == 0));
    // One look for room, not one for each of the sixteen blocks.
    let attempts = disk.write_attempts.load(Ordering::SeqCst);
    assert!(attempts <= 4 * 17, "{attempts} writes for one read");
}

#[test]
fn a_bad_block_in_the_read_ahead_does_not_hurt() {
    let disk = Disk::new(1 << 20);
    let (cache, _) = cache_of(&disk, small(64));
    disk.bad_read.lock().unwrap().insert(5 * 8);
    for lba in 0..40 {
        assert_eq!(sector(&cache, lba), Ok(0), "{lba}");
    }
    assert_eq!(sector(&cache, 40), Err(BlockError::Io));
    assert_eq!(sector(&cache, 48), Ok(0));
}

#[test]
fn a_device_that_is_gone_stays_gone() {
    let disk = Disk::new(1 << 20);
    let (cache, _) = cache_of(&disk, small(64));
    cache.write_blocks(0, &[1; 512]).unwrap();
    disk.gone.store(true, Ordering::SeqCst);
    assert_eq!(cache.flush(), Err(BlockError::Gone));
    disk.gone.store(false, Ordering::SeqCst);
    let mut buf = [0; 512];
    assert_eq!(cache.read_blocks(0, &mut buf), Err(BlockError::Gone));
    assert_eq!(cache.write_blocks(0, &buf), Err(BlockError::Gone));
    assert_eq!(cache.flush(), Err(BlockError::Gone));
    assert_eq!(cache.stats().cached, 0);
}

#[test]
fn dropping_the_cache_writes_it_out() {
    let disk = Disk::new(1 << 20);
    let (cache, _) = cache_of(&disk, small(64));
    cache.write_blocks(9, &[6; 512]).unwrap();
    drop(cache);
    assert_eq!(disk.sector(9), 6);
}

/// Random reads, writes and flushes, compared with a plain vector, while the
/// disk fails now and then.
#[test]
fn random_requests_match_a_vector() {
    for seed in 1..=40 {
        let mut rng = Rng(seed * 0x2545_F491);
        let sectors = 200 + rng.below(400);
        let disk = Disk::new(sectors as usize * 512);
        let (cache, env) = cache_of(
            &disk,
            CacheConfig {
                blocks: 4 + rng.below(20) as usize,
                read_ahead: rng.below(8) as usize,
                max_write: 1 + rng.below(8) as usize,
            },
        );
        let mut model = vec![0u8; sectors as usize * 512];
        // Sectors whose last write reported an error have undefined content.
        let mut unsure = BTreeSet::new();
        let mut at = 0;
        for step in 0..1500 {
            let lba = if rng.below(2) == 0 {
                at.min(sectors - 1)
            } else {
                rng.below(sectors)
            };
            let longest = if rng.below(20) == 0 { 150 } else { 12 };
            let count = 1 + rng.below(longest);
            let count = count.min(sectors - lba);
            at = lba + count;
            let bytes = lba as usize * 512..(lba + count) as usize * 512;
            let context = format!("seed {seed} step {step} at {lba}+{count}");
            match rng.below(10) {
                0..=3 => {
                    let mut data = vec![0; bytes.len()];
                    for part in data.chunks_mut(512) {
                        part.fill(rng.next() as u8);
                    }
                    match cache.write_blocks(lba, &data) {
                        Ok(()) => {
                            model[bytes].copy_from_slice(&data);
                            (lba..at).for_each(|s| {
                                unsure.remove(&s);
                            });
                        }
                        Err(_) => unsure.extend(lba..at),
                    }
                }
                4..=7 => {
                    let mut data = vec![0; bytes.len()];
                    if cache.read_blocks(lba, &mut data).is_ok() {
                        for (i, part) in data.chunks(512).enumerate() {
                            let s = lba + i as u64;
                            let expected = &model[s as usize * 512..][..512];
                            assert!(unsure.contains(&s) || part == expected, "{context}: {s}");
                        }
                    }
                }
                8 => {
                    env.delay_us(rng.below(100));
                    let _ = if rng.below(2) == 0 {
                        cache.flush()
                    } else {
                        cache.flush_old(rng.below(100))
                    };
                }
                _ => {
                    let mut bad = disk.bad_write.lock().unwrap();
                    bad.clear();
                    if rng.below(3) == 0 {
                        bad.insert(rng.below(sectors));
                    }
                }
            }
        }
        disk.bad_write.lock().unwrap().clear();
        let _ = cache.flush();
        cache.flush().unwrap();
        assert_eq!(cache.stats().dirty, 0);
        let on_disk = disk.ram.snapshot();
        for s in 0..sectors {
            let part = s as usize * 512..(s as usize + 1) * 512;
            assert!(
                unsure.contains(&s) || on_disk[part.clone()] == model[part],
                "seed {seed}: sector {s} on disk"
            );
        }
    }
}

#[test]
fn a_power_cut_leaves_whole_sectors_and_an_error() {
    let ram = Arc::new(RamDisk::new(1 << 20));
    let env = MockEnv::leak();
    let cache: BlockCache<TestLock> = BlockCache::new(ram.clone(), env, small(64)).unwrap();
    for block in 0..10 {
        cache.write_blocks(block * 16, &[1; 4096]).unwrap();
    }
    ram.fail_after.store(4, Ordering::SeqCst);
    assert_eq!(cache.flush(), Err(BlockError::Io));
    let written = ram.snapshot().chunks(8192).filter(|c| c[0] == 1).count();
    assert_eq!((written, cache.stats().dirty), (4, 6));
}

#[test]
fn partitions_stay_inside_their_range() {
    let disk = Disk::new(100 * 512);
    let part = Partition::new(disk.clone(), 10, 20).unwrap();
    assert_eq!((part.block_size(), part.block_count()), (512, 20));
    part.write_blocks(0, &[1; 512]).unwrap();
    part.write_blocks(19, &[2; 512]).unwrap();
    assert_eq!((disk.sector(10), disk.sector(29)), (1, 2));
    for (lba, len) in [
        (20, 512),
        (19, 1024),
        (u64::MAX, 512),
        (0, 21 * 512),
        (0, 100),
    ] {
        let mut buf = vec![0; len];
        assert_eq!(part.read_blocks(lba, &mut buf), Err(BlockError::OutOfRange));
        assert_eq!(part.write_blocks(lba, &buf), Err(BlockError::OutOfRange));
    }
    assert_eq!(disk.sector(9) + disk.sector(30), 0);
    part.flush().unwrap();
    for (start, count) in [(90, 11), (101, 0), (u64::MAX, 2), (1, u64::MAX)] {
        assert!(Partition::new(disk.clone(), start, count).is_err());
    }
    assert!(Partition::new(disk.clone(), 90, 10).is_ok());
}

#[test]
fn a_partition_on_the_cache_sees_the_same_data() {
    let disk = Disk::new(1 << 20);
    let (cache, _) = cache_of(&disk, small(64));
    let cache = Arc::new(cache);
    let part = Partition::new(cache.clone(), 7, 100).unwrap();
    part.write_blocks(0, &[8; 512]).unwrap();
    assert_eq!(sector(cache.as_ref(), 7), Ok(8));
    part.flush().unwrap();
    assert_eq!(disk.sector(7), 8);
}

#[test]
fn several_threads_share_a_cache() {
    let disk = Disk::new(1 << 20);
    let (cache, _) = cache_of(&disk, small(16));
    std::thread::scope(|scope| {
        for thread in 0..4u64 {
            let cache = &cache;
            scope.spawn(move || {
                for round in 0..300u64 {
                    let lba = thread * 500 + round % 40;
                    cache
                        .write_blocks(lba, &[(round % 250) as u8; 512])
                        .unwrap();
                    assert_eq!(sector(cache, lba), Ok((round % 250) as u8));
                    if round % 50 == 0 {
                        cache.flush().unwrap();
                    }
                }
            });
        }
    });
}
