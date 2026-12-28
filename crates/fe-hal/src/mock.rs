//! Stand-ins for hardware, for tests on the build machine.

extern crate std;

use crate::{BlockDevice, BlockError, DmaRegion, Env, Level};
use alloc::vec::Vec;
use core::fmt;
use core::ptr::NonNull;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

/// Environment with a clock that only advances when the driver waits.
/// "Physical" addresses are the real addresses of the allocations.
pub struct MockEnv {
    clock_us: AtomicU64,
    pub live_dma: AtomicUsize,
    pub verbose: bool,
}

impl MockEnv {
    pub fn leak() -> &'static MockEnv {
        std::boxed::Box::leak(std::boxed::Box::new(MockEnv {
            clock_us: AtomicU64::new(0),
            live_dma: AtomicUsize::new(0),
            verbose: std::env::var_os("FE_MOCK_LOG").is_some(),
        }))
    }
}

impl Env for MockEnv {
    fn now_us(&self) -> u64 {
        self.clock_us.fetch_add(1, Ordering::Relaxed)
    }
    fn delay_us(&self, us: u64) {
        self.clock_us.fetch_add(us, Ordering::Relaxed);
    }
    fn sleep_us(&self, us: u64) {
        self.clock_us.fetch_add(us, Ordering::Relaxed);
        std::thread::yield_now();
    }
    fn dma_alloc(&self, len: usize, align: usize) -> Option<DmaRegion> {
        let layout = std::alloc::Layout::from_size_align(len.max(1), align.max(64)).ok()?;
        // SAFETY: the layout has a size of at least one byte.
        let p = NonNull::new(unsafe { std::alloc::alloc_zeroed(layout) })?;
        self.live_dma.fetch_add(1, Ordering::Relaxed);
        Some(DmaRegion {
            virt: p,
            phys: p.as_ptr() as u64,
            len,
        })
    }
    unsafe fn dma_free(&self, _region: DmaRegion) {
        // The alignment is not known here, so tests leak the memory and only count.
        self.live_dma.fetch_sub(1, Ordering::Relaxed);
    }
    fn dma_wmb(&self) {
        std::sync::atomic::fence(Ordering::SeqCst);
    }
    fn dma_rmb(&self) {
        std::sync::atomic::fence(Ordering::SeqCst);
    }
    fn log(&self, level: Level, args: fmt::Arguments<'_>) {
        if self.verbose {
            std::eprintln!("[{level:?}] {args}");
        }
    }
}

/// Lock for tests.
pub struct TestLock(std::sync::atomic::AtomicBool);

// SAFETY: the flag is taken with acquire and given back with release ordering.
unsafe impl crate::RawMutex for TestLock {
    #[allow(clippy::declare_interior_mutable_const)]
    const INIT: TestLock = TestLock(std::sync::atomic::AtomicBool::new(false));
    type GuardMarker = lock_api::GuardNoSend;
    fn lock(&self) {
        while !self.try_lock() {
            std::thread::yield_now();
        }
    }
    fn try_lock(&self) -> bool {
        !self.0.swap(true, Ordering::Acquire)
    }
    unsafe fn unlock(&self) {
        self.0.store(false, Ordering::Release);
    }
}

/// A disk in memory. Can fail on purpose and counts its traffic.
pub struct RamDisk {
    data: Mutex<Vec<u8>>,
    pub reads: AtomicU64,
    pub writes: AtomicU64,
    /// Writes fail once this many have been done. Models a power cut.
    pub fail_after: AtomicU64,
}

impl RamDisk {
    pub fn new(bytes: usize) -> RamDisk {
        RamDisk::from_vec(alloc::vec![0; bytes])
    }
    pub fn from_vec(mut data: Vec<u8>) -> RamDisk {
        let whole = data.len() / 512 * 512;
        data.truncate(whole);
        RamDisk {
            data: Mutex::new(data),
            reads: AtomicU64::new(0),
            writes: AtomicU64::new(0),
            fail_after: AtomicU64::new(u64::MAX),
        }
    }
    pub fn snapshot(&self) -> Vec<u8> {
        self.data.lock().unwrap().clone()
    }
}

impl BlockDevice for RamDisk {
    fn block_count(&self) -> u64 {
        self.data.lock().unwrap().len() as u64 / 512
    }
    fn read_blocks(&self, lba: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        let d = self.data.lock().unwrap();
        let start = lba as usize * 512;
        if !buf.len().is_multiple_of(512) || start + buf.len() > d.len() {
            return Err(BlockError::OutOfRange);
        }
        self.reads.fetch_add(1, Ordering::Relaxed);
        buf.copy_from_slice(&d[start..start + buf.len()]);
        Ok(())
    }
    fn write_blocks(&self, lba: u64, buf: &[u8]) -> Result<(), BlockError> {
        let mut d = self.data.lock().unwrap();
        let start = lba as usize * 512;
        if !buf.len().is_multiple_of(512) || start + buf.len() > d.len() {
            return Err(BlockError::OutOfRange);
        }
        if self.writes.fetch_add(1, Ordering::Relaxed) >= self.fail_after.load(Ordering::Relaxed) {
            return Err(BlockError::Io);
        }
        d[start..start + buf.len()].copy_from_slice(buf);
        Ok(())
    }
    fn flush(&self) -> Result<(), BlockError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DmaBuf, Mutex, wait_until};

    #[test]
    fn disk_checks_bounds_and_fails_on_request() {
        let d = RamDisk::new(4096);
        assert_eq!(d.block_count(), 8);
        d.write_blocks(7, &[7; 512]).unwrap();
        let mut b = [0; 512];
        d.read_blocks(7, &mut b).unwrap();
        assert_eq!(b, [7; 512]);
        assert_eq!(d.read_blocks(8, &mut b), Err(BlockError::OutOfRange));
        d.fail_after.store(1, Ordering::Relaxed);
        assert_eq!(d.write_blocks(0, &b), Err(BlockError::Io));
    }

    #[test]
    fn waiting_ends_at_the_deadline() {
        let env = MockEnv::leak();
        assert!(!wait_until(env, 500, || false));
        assert!(env.now_us() >= 500 && env.now_us() < 5000);
        let mut n = 0;
        assert!(wait_until(env, 500, || {
            n += 1;
            n == 3
        }));
    }

    #[test]
    fn blocking_ends_with_the_condition_or_the_deadline() {
        let env = MockEnv::leak();
        let mut n = 0;
        assert!(env.block_on(1, 10_000, &mut || {
            n += 1;
            n == 5
        }));
        env.notify(1);
        let start = env.now_us();
        assert!(!env.block_on(1, 300, &mut || false));
        assert!(env.now_us() - start >= 300);
    }

    #[test]
    fn dma_memory_is_counted_and_typed() {
        let env = MockEnv::leak();
        {
            let b = DmaBuf::new(env, 128, 64).unwrap();
            b.write::<u32>(4, 0xAABB_CCDD);
            assert_eq!(b.read::<u8>(4), 0xDD);
            assert_eq!(env.live_dma.load(Ordering::Relaxed), 1);
        }
        assert_eq!(env.live_dma.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn lock_excludes() {
        let m = std::sync::Arc::new(Mutex::<TestLock, u32>::new(0));
        let t: Vec<_> = (0..4)
            .map(|_| {
                let m = m.clone();
                std::thread::spawn(move || (0..1000).for_each(|_| *m.lock() += 1))
            })
            .collect();
        t.into_iter().for_each(|t| t.join().unwrap());
        assert_eq!(*m.lock(), 4000);
    }
}
