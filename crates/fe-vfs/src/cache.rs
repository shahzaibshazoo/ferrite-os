//! A write-back cache over a block device.
//!
//! Data is kept in blocks of 4 KiB. A write only changes the cache, the block
//! goes to the device when it is evicted, when [`BlockCache::flush_old`] finds
//! it old enough, or on [`BlockDevice::flush`].
//!
//! When a write to the device fails, the data stays in the cache and is tried
//! again later. The error is remembered and the next flush returns it, so a
//! caller of `fsync` learns that something went wrong. Only when the device
//! reports that it is gone is the data thrown away.
//!
//! One lock covers the cache and is held while the device works, so requests
//! run one after the other. The lock has to be a sleeping one.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ops::Range;
use fe_hal::{BlockDevice, BlockError, Env, Level, Mutex, RawMutex};

/// Size of a cache block in bytes.
pub const BLOCK: usize = 4096;
/// Failed write-backs after which a request gives up looking for room.
const EVICT_FAILURES: u32 = 4;
/// First read-ahead of a sequential reader, in blocks. It doubles from here.
const FIRST_AHEAD: u64 = 4;
/// Readers that are followed at the same time. A file system reads its tables
/// between the pieces of a file, which must not end the read-ahead.
const STREAMS: usize = 8;

/// Somebody who reads one block after the other.
#[derive(Clone, Copy)]
struct Stream {
    /// Block behind the last read.
    next: u64,
    /// Blocks to read ahead.
    ahead: u64,
    /// When it last read.
    used: u64,
}

/// Sizes of a [`BlockCache`], in blocks of 4 KiB.
#[derive(Clone, Copy, Debug)]
pub struct CacheConfig {
    /// How many blocks are kept, at least 4.
    pub blocks: usize,
    /// Most blocks read ahead of a sequential reader, 0 for none.
    pub read_ahead: usize,
    /// Most blocks joined into one write.
    pub max_write: usize,
}

impl Default for CacheConfig {
    /// 8 MiB of cache, 128 KiB of read-ahead and writes of up to 256 KiB.
    fn default() -> CacheConfig {
        CacheConfig {
            blocks: 2048,
            read_ahead: 32,
            max_write: 64,
        }
    }
}

/// Numbers about a cache.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStats {
    /// Blocks of reads that were answered from the cache.
    pub hits: u64,
    /// Blocks of reads that had to come from the device.
    pub misses: u64,
    /// Blocks held now.
    pub cached: usize,
    /// Blocks that still have to be written.
    pub dirty: usize,
}

struct Slot {
    data: Box<[u8]>,
    /// Key in the order of last use.
    used: u64,
    /// When the block first differed from the device.
    dirty_since: Option<u64>,
}

struct Inner {
    slots: BTreeMap<u64, Slot>,
    /// Oldest first.
    order: BTreeMap<u64, u64>,
    tick: u64,
    dirty: usize,
    /// A write-back that failed and has not been reported.
    failed: Option<BlockError>,
    gone: bool,
    streams: [Stream; STREAMS],
    hits: u64,
    misses: u64,
}

/// The cache. It is a [`BlockDevice`] itself, with the block size and block
/// count of the device below.
pub struct BlockCache<L: RawMutex> {
    device: Arc<dyn BlockDevice>,
    env: &'static dyn Env,
    config: CacheConfig,
    sector: usize,
    sectors: u64,
    inner: Mutex<L, Inner>,
}

/// A zeroed buffer, or an error instead of stopping the machine when memory is short.
fn buffer(len: usize) -> Result<Vec<u8>, BlockError> {
    let mut data = Vec::new();
    data.try_reserve_exact(len).map_err(|_| BlockError::Io)?;
    data.resize(len, 0);
    Ok(data)
}

/// The part that a block and a request have in common, as ranges into each.
fn overlap(block: u64, block_len: usize, at: u64, len: usize) -> (Range<usize>, Range<usize>) {
    let block_start = block * BLOCK as u64;
    let start = block_start.max(at);
    let end = (block_start + block_len as u64).min(at + len as u64);
    let size = end.saturating_sub(start) as usize;
    let in_block = (start - block_start) as usize;
    let in_request = (start - at) as usize;
    (in_block..in_block + size, in_request..in_request + size)
}

impl<L: RawMutex> BlockCache<L> {
    /// A cache over `device`. `env` gives the time and takes log messages.
    ///
    /// OutOfRange when the block size of the device does not divide 4096.
    pub fn new(
        device: Arc<dyn BlockDevice>,
        env: &'static dyn Env,
        config: CacheConfig,
    ) -> Result<BlockCache<L>, BlockError> {
        let sector = device.block_size();
        if sector == 0 || sector > BLOCK || !BLOCK.is_multiple_of(sector) {
            return Err(BlockError::OutOfRange);
        }
        let sectors = device.block_count();
        // Byte positions must fit, whatever the device claims.
        if sectors.checked_mul(sector as u64).is_none() {
            return Err(BlockError::OutOfRange);
        }
        Ok(BlockCache {
            env,
            config: CacheConfig {
                blocks: config.blocks.max(4),
                read_ahead: config.read_ahead,
                max_write: config.max_write.max(1),
            },
            sector,
            sectors,
            device,
            inner: Mutex::new(Inner {
                slots: BTreeMap::new(),
                order: BTreeMap::new(),
                tick: 0,
                dirty: 0,
                failed: None,
                gone: false,
                streams: [Stream {
                    next: u64::MAX,
                    ahead: 0,
                    used: 0,
                }; STREAMS],
                hits: 0,
                misses: 0,
            }),
        })
    }

    /// Counters for `/proc`.
    pub fn stats(&self) -> CacheStats {
        let inner = self.inner.lock();
        CacheStats {
            hits: inner.hits,
            misses: inner.misses,
            cached: inner.slots.len(),
            dirty: inner.dirty,
        }
    }

    fn bytes(&self) -> u64 {
        self.sectors * self.sector as u64
    }

    fn total_blocks(&self) -> u64 {
        self.bytes().div_ceil(BLOCK as u64)
    }

    /// The last block of a device can be shorter than the others.
    fn block_len(&self, block: u64) -> usize {
        (self.bytes() - block * BLOCK as u64).min(BLOCK as u64) as usize
    }

    fn lba(&self, block: u64) -> u64 {
        block * (BLOCK / self.sector) as u64
    }

    /// Byte position of a request and the blocks it touches.
    fn request(&self, lba: u64, len: usize) -> Result<(u64, Range<u64>), BlockError> {
        if !len.is_multiple_of(self.sector)
            || lba
                .checked_add((len / self.sector) as u64)
                .is_none_or(|end| end > self.sectors)
        {
            return Err(BlockError::OutOfRange);
        }
        let at = lba * self.sector as u64;
        let first = at / BLOCK as u64;
        let end = (at + len as u64).div_ceil(BLOCK as u64);
        Ok((at, first..end.max(first)))
    }

    /// Requests larger than half the cache go straight to the device.
    fn too_big(&self, blocks: &Range<u64>) -> bool {
        blocks.end - blocks.start > self.config.blocks as u64 / 2
    }

    fn lock_alive(&self) -> Result<fe_hal::MutexGuard<'_, L, Inner>, BlockError> {
        let inner = self.inner.lock();
        if inner.gone {
            return Err(BlockError::Gone);
        }
        Ok(inner)
    }

    /// Throws everything away: the device will not come back.
    fn lose(&self, inner: &mut Inner) {
        if inner.dirty != 0 {
            self.env.log(
                Level::Error,
                format_args!("cache: device gone, {} blocks not written", inner.dirty),
            );
        }
        inner.gone = true;
        inner.failed = Some(BlockError::Gone);
        inner.slots.clear();
        inner.order.clear();
        inner.dirty = 0;
    }

    fn note(&self, inner: &mut Inner, result: Result<(), BlockError>) -> Result<(), BlockError> {
        if result == Err(BlockError::Gone) {
            self.lose(inner);
        }
        result
    }

    fn touch(inner: &mut Inner, block: u64) {
        if let Some(slot) = inner.slots.get_mut(&block) {
            inner.order.remove(&slot.used);
            inner.tick += 1;
            slot.used = inner.tick;
            inner.order.insert(inner.tick, block);
        }
    }

    fn drop_slot(inner: &mut Inner, block: u64) {
        if let Some(slot) = inner.slots.remove(&block) {
            inner.order.remove(&slot.used);
            if slot.dirty_since.is_some() {
                inner.dirty -= 1;
            }
        }
    }

    fn mark_clean(inner: &mut Inner, block: u64) {
        if let Some(slot) = inner.slots.get_mut(&block)
            && slot.dirty_since.take().is_some()
        {
            inner.dirty -= 1;
        }
    }

    fn is_dirty(inner: &Inner, block: u64) -> bool {
        inner
            .slots
            .get(&block)
            .is_some_and(|s| s.dirty_since.is_some())
    }

    /// The run of dirty blocks around `block` that one write can take.
    fn dirty_run(&self, inner: &Inner, block: u64) -> Range<u64> {
        let most = self.config.max_write as u64;
        let mut start = block;
        while start > 0 && block - start + 1 < most && Self::is_dirty(inner, start - 1) {
            start -= 1;
        }
        let mut end = block + 1;
        while end - start < most && Self::is_dirty(inner, end) {
            end += 1;
        }
        start..end
    }

    /// Writes a run of dirty blocks with one request. When that fails, the
    /// blocks are tried one by one, so that one bad sector holds back no others.
    fn write_run(&self, inner: &mut Inner, run: Range<u64>) -> Result<(), BlockError> {
        let joined = if run.end - run.start > 1 {
            let mut data = Vec::new();
            let len = run.clone().map(|b| self.block_len(b)).sum();
            // Without memory for the joined copy the blocks go one by one.
            data.try_reserve_exact(len).is_ok().then(|| {
                for block in run.clone() {
                    if let Some(slot) = inner.slots.get(&block) {
                        data.extend_from_slice(&slot.data);
                    }
                }
                self.device.write_blocks(self.lba(run.start), &data)
            })
        } else {
            None
        };
        let mut result = match joined {
            Some(Ok(())) => {
                run.for_each(|block| Self::mark_clean(inner, block));
                return Ok(());
            }
            Some(Err(BlockError::Gone)) => return self.note(inner, Err(BlockError::Gone)),
            _ => Ok(()),
        };
        for block in run {
            let Some(slot) = inner.slots.get(&block) else {
                continue;
            };
            match self.device.write_blocks(self.lba(block), &slot.data) {
                Ok(()) => Self::mark_clean(inner, block),
                Err(BlockError::Gone) => return self.note(inner, Err(BlockError::Gone)),
                Err(e) => {
                    self.env.log(
                        Level::Error,
                        format_args!("cache: writing block {block} failed: {e:?}"),
                    );
                    result = Err(e);
                }
            }
        }
        if let Err(e) = result {
            inner.failed.get_or_insert(e);
        }
        result
    }

    /// Writes every dirty block that `wanted` picks, in ascending order. All
    /// are tried, the first error is returned.
    fn write_dirty(
        &self,
        inner: &mut Inner,
        wanted: impl Fn(u64) -> bool,
    ) -> Result<bool, BlockError> {
        let picked: Vec<u64> = inner
            .slots
            .iter()
            .filter(|(_, s)| s.dirty_since.is_some_and(&wanted))
            .map(|(&block, _)| block)
            .collect();
        let mut result = Ok(!picked.is_empty());
        for block in picked {
            // Already written as a neighbour of an earlier one.
            if !Self::is_dirty(inner, block) {
                continue;
            }
            let run = self.dirty_run(inner, block);
            if let Err(e) = self.write_run(inner, run) {
                result = result.and(Err(e));
                if e == BlockError::Gone {
                    break;
                }
            }
        }
        result
    }

    /// Evicts until one more block fits.
    fn make_room(&self, inner: &mut Inner) -> Result<(), BlockError> {
        let mut failures = 0;
        while inner.slots.len() >= self.config.blocks {
            let Some((_, &victim)) = inner.order.first_key_value() else {
                break;
            };
            if !Self::is_dirty(inner, victim) {
                Self::drop_slot(inner, victim);
                continue;
            }
            let run = self.dirty_run(inner, victim);
            if let Err(e) = self.write_run(inner, run) {
                failures += 1;
                if e == BlockError::Gone || failures == EVICT_FAILURES {
                    return Err(e);
                }
                // Out of the way of the blocks that can be evicted.
                if Self::is_dirty(inner, victim) {
                    Self::touch(inner, victim);
                }
            }
        }
        Ok(())
    }

    fn insert(&self, inner: &mut Inner, block: u64, data: Box<[u8]>) -> Result<(), BlockError> {
        self.make_room(inner)?;
        inner.tick += 1;
        inner.order.insert(inner.tick, block);
        inner.slots.insert(
            block,
            Slot {
                data,
                used: inner.tick,
                dirty_since: None,
            },
        );
        Ok(())
    }

    /// Finds the reader that `blocks` continues, or starts to follow a new one
    /// in place of the one that was quiet longest.
    fn follow(inner: &mut Inner, blocks: &Range<u64>) -> (usize, bool) {
        let streams = &inner.streams;
        let found = streams
            .iter()
            .position(|s| s.next == blocks.start)
            // A small read that stays inside the block of the last one.
            .or_else(|| {
                streams
                    .iter()
                    .position(|s| blocks.start.checked_add(1) == Some(s.next))
            });
        let index = found.unwrap_or_else(|| {
            (0..STREAMS)
                .min_by_key(|&i| streams[i].used)
                .unwrap_or_default()
        });
        inner.tick += 1;
        let stream = &mut inner.streams[index];
        stream.next = blocks.end;
        stream.used = inner.tick;
        if found.is_none() {
            stream.ahead = 0;
        }
        (index, found.is_some())
    }

    /// Reads the blocks `run` in one request and hands them to `buf` and the cache.
    fn fetch(
        &self,
        inner: &mut Inner,
        run: Range<u64>,
        ahead: u64,
        at: u64,
        buf: &mut [u8],
    ) -> Result<(), BlockError> {
        let size = |blocks: Range<u64>| blocks.map(|b| self.block_len(b)).sum::<usize>();
        let mut end = run.end + ahead;
        let mut data = buffer(size(run.start..end))?;
        let mut result = self.device.read_blocks(self.lba(run.start), &mut data);
        if result.is_err() && result != Err(BlockError::Gone) && end > run.end {
            // A bad block that nobody asked for must not fail the request.
            end = run.end;
            data.truncate(size(run.start..end));
            result = self.device.read_blocks(self.lba(run.start), &mut data);
        }
        self.note(inner, result)?;
        let mut from = 0;
        let mut keep = true;
        for block in run.start..end {
            let part = &data[from..from + self.block_len(block)];
            from += part.len();
            if block < run.end {
                let (in_block, in_buf) = overlap(block, part.len(), at, buf.len());
                buf[in_buf].copy_from_slice(&part[in_block]);
            }
            // A cache that cannot take the block still answers the read. It
            // does not look for room again for the rest, because a cache full
            // of unwritable blocks would retry all of them every time.
            if keep && let Ok(mut copy) = buffer(part.len()) {
                copy.copy_from_slice(part);
                keep = self.insert(inner, block, copy.into_boxed_slice()).is_ok();
            }
        }
        Ok(())
    }

    /// Writes the blocks that have been waiting for at least `age_us`
    /// microseconds, then flushes the device if anything was written. Meant to
    /// be called now and then by a background thread.
    pub fn flush_old(&self, age_us: u64) -> Result<(), BlockError> {
        let mut inner = self.lock_alive()?;
        let now = self.env.now_us();
        let written = self.write_dirty(&mut inner, |since| now.saturating_sub(since) >= age_us);
        // Also after a failure, for the blocks that did go out.
        if written != Ok(false) && !inner.gone {
            let result = self.device.flush();
            if let Err(e) = result {
                inner.failed.get_or_insert(e);
            }
            self.note(&mut inner, result)?;
        }
        written.map(|_| ())
    }
}

impl<L: RawMutex + Send + Sync> BlockDevice for BlockCache<L> {
    fn block_size(&self) -> usize {
        self.sector
    }

    fn block_count(&self) -> u64 {
        self.sectors
    }

    fn read_only(&self) -> bool {
        self.device.read_only()
    }

    fn read_blocks(&self, lba: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        let (at, blocks) = self.request(lba, buf.len())?;
        let mut inner = self.lock_alive()?;
        if buf.is_empty() {
            return Ok(());
        }
        let (stream, sequential) = Self::follow(&mut inner, &blocks);

        if self.too_big(&blocks) {
            let result = self.device.read_blocks(lba, buf);
            self.note(&mut inner, result)?;
            // Blocks in the cache may be newer than what the device holds.
            for (&block, slot) in inner.slots.range(blocks) {
                let (in_block, in_buf) = overlap(block, slot.data.len(), at, buf.len());
                buf[in_buf].copy_from_slice(&slot.data[in_block]);
            }
            return Ok(());
        }

        let mut missing: Vec<Range<u64>> = Vec::new();
        for block in blocks.clone() {
            if let Some(slot) = inner.slots.get(&block) {
                let (in_block, in_buf) = overlap(block, slot.data.len(), at, buf.len());
                buf[in_buf].copy_from_slice(&slot.data[in_block]);
                inner.hits += 1;
                Self::touch(&mut inner, block);
            } else {
                inner.misses += 1;
                match missing.last_mut() {
                    Some(run) if run.end == block => run.end += 1,
                    _ => missing.push(block..block + 1),
                }
            }
        }
        if sequential && !missing.is_empty() {
            // Never so much that it pushes out what was just asked for.
            let most = self.config.read_ahead.min(self.config.blocks / 4) as u64;
            let ahead = &mut inner.streams[stream].ahead;
            *ahead = (*ahead * 2).max(FIRST_AHEAD).min(most);
        }
        for run in missing {
            let mut ahead = 0;
            if run.end == blocks.end {
                while ahead < inner.streams[stream].ahead
                    && run.end + ahead < self.total_blocks()
                    && !inner.slots.contains_key(&(run.end + ahead))
                {
                    ahead += 1;
                }
            }
            self.fetch(&mut inner, run, ahead, at, buf)?;
        }
        Ok(())
    }

    fn write_blocks(&self, lba: u64, buf: &[u8]) -> Result<(), BlockError> {
        let (at, blocks) = self.request(lba, buf.len())?;
        if self.device.read_only() {
            return Err(BlockError::ReadOnly);
        }
        let mut inner = self.lock_alive()?;
        if buf.is_empty() {
            return Ok(());
        }

        if self.too_big(&blocks) {
            let result = self.device.write_blocks(lba, buf);
            let _ = self.note(&mut inner, result);
            let cached: Vec<u64> = inner.slots.range(blocks).map(|(&b, _)| b).collect();
            for block in cached {
                if result.is_ok() {
                    let Some(slot) = inner.slots.get_mut(&block) else {
                        continue;
                    };
                    let (in_block, in_buf) = overlap(block, slot.data.len(), at, buf.len());
                    let whole = in_block.len() == slot.data.len();
                    slot.data[in_block].copy_from_slice(&buf[in_buf]);
                    if whole {
                        Self::mark_clean(&mut inner, block);
                    }
                } else if !Self::is_dirty(&inner, block) {
                    // The device may hold a mix of old and new now.
                    Self::drop_slot(&mut inner, block);
                }
            }
            return result;
        }

        let now = self.env.now_us();
        for block in blocks {
            let len = self.block_len(block);
            let (in_block, in_buf) = overlap(block, len, at, buf.len());
            if inner.slots.contains_key(&block) {
                Self::touch(&mut inner, block);
            } else {
                let mut data = buffer(len)?;
                // Keep what the request does not cover.
                if in_block.len() != len {
                    let result = self.device.read_blocks(self.lba(block), &mut data);
                    self.note(&mut inner, result)?;
                }
                self.insert(&mut inner, block, data.into_boxed_slice())?;
            }
            let Some(slot) = inner.slots.get_mut(&block) else {
                return Err(BlockError::Io);
            };
            slot.data[in_block].copy_from_slice(&buf[in_buf]);
            if slot.dirty_since.is_none() {
                slot.dirty_since = Some(now);
                inner.dirty += 1;
            }
        }
        Ok(())
    }

    /// Writes everything, then flushes the device. Returns the first error of
    /// this call or of any write-back since the last flush.
    fn flush(&self) -> Result<(), BlockError> {
        let mut inner = self.inner.lock();
        if inner.gone {
            return Err(BlockError::Gone);
        }
        let written = self.write_dirty(&mut inner, |_| true).map(|_| ());
        let flushed = if inner.gone {
            Err(BlockError::Gone)
        } else {
            let result = self.device.flush();
            self.note(&mut inner, result)
        };
        let earlier = inner.failed.take().map_or(Ok(()), Err);
        written.and(flushed).and(earlier)
    }
}

impl<L: RawMutex> Drop for BlockCache<L> {
    fn drop(&mut self) {
        let mut inner = self.inner.lock();
        if inner.gone || inner.dirty == 0 {
            return;
        }
        let written = self.write_dirty(&mut inner, |_| true);
        if written.is_err() || self.device.flush().is_err() {
            self.env.log(
                Level::Error,
                format_args!("cache: {} blocks could not be written", inner.dirty),
            );
        }
    }
}
