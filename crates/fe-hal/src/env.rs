//! Services a driver needs from the kernel.

use core::fmt;
use core::ptr::NonNull;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Level {
    Error,
    Warn,
    Info,
    Debug,
}

/// Memory shared with a device. It is mapped uncached, so the processor and
/// the device always see the same bytes. It lies below 1 GiB physical, where
/// every bus master of the BCM2711 can reach it.
#[derive(Clone, Copy, Debug)]
pub struct DmaRegion {
    pub virt: NonNull<u8>,
    /// Address the device uses. Bus and physical addresses are the same here.
    pub phys: u64,
    pub len: usize,
}

// SAFETY: a region is plain memory, whoever holds it decides about sharing.
unsafe impl Send for DmaRegion {}
unsafe impl Sync for DmaRegion {}

pub trait Env: Send + Sync {
    /// Microseconds since start.
    fn now_us(&self) -> u64;
    /// Busy wait. Allowed everywhere, keep it below 100 microseconds in interrupt handlers.
    fn delay_us(&self, us: u64);
    /// Lets other threads run. Only from thread context, never while holding a spin lock.
    fn sleep_us(&self, us: u64);
    /// Zero filled memory. `align` is a power of two, at least 64 is used.
    fn dma_alloc(&self, len: usize, align: usize) -> Option<DmaRegion>;
    /// # Safety
    /// The region came from `dma_alloc` and no device uses it any more.
    unsafe fn dma_free(&self, region: DmaRegion);
    /// Make earlier writes to DMA memory visible before the next register write.
    fn dma_wmb(&self);
    /// Make sure later reads of DMA memory happen after the last register read.
    fn dma_rmb(&self);
    fn log(&self, level: Level, args: fmt::Arguments<'_>);

    /// Lets the thread sleep until `done` returns true or `timeout_us` has passed, and returns
    /// what `done` said last. `done` runs again after every [`Env::notify`] with the same key, so
    /// an interrupt handler can end the wait. No wake-up is lost between the check and the sleep.
    /// The key is any number the driver chooses, usually the address of one of its fields.
    /// Only from thread context, never while holding a spin lock. `done` must not sleep.
    ///
    /// This default polls, the kernel really sleeps.
    fn block_on(&self, _key: usize, timeout_us: u64, done: &mut dyn FnMut() -> bool) -> bool {
        let start = self.now_us();
        loop {
            if done() {
                return true;
            }
            let waited = self.now_us().saturating_sub(start);
            if waited >= timeout_us {
                return done();
            }
            if waited < 50 {
                self.delay_us(1)
            } else {
                self.sleep_us((waited / 4).clamp(20, 1000))
            }
        }
    }
    /// Makes every thread in [`Env::block_on`] with this key check again. Allowed in interrupt handlers.
    fn notify(&self, _key: usize) {}
}

/// Poll `done` until it returns true or `timeout_us` has passed. Returns false on timeout.
/// Spins for short waits and sleeps between polls after the first 50 microseconds.
pub fn wait_until(env: &dyn Env, timeout_us: u64, mut done: impl FnMut() -> bool) -> bool {
    let start = env.now_us();
    loop {
        if done() {
            return true;
        }
        let waited = env.now_us().saturating_sub(start);
        if waited >= timeout_us {
            return done();
        }
        if waited < 50 {
            env.delay_us(1)
        } else {
            env.sleep_us((waited / 4).clamp(20, 1000))
        }
    }
}

/// Owned DMA memory that is given back when dropped.
pub struct DmaBuf {
    env: &'static dyn Env,
    region: DmaRegion,
}

impl DmaBuf {
    pub fn new(env: &'static dyn Env, len: usize, align: usize) -> Option<DmaBuf> {
        Some(DmaBuf {
            env,
            region: env.dma_alloc(len, align)?,
        })
    }
    pub fn phys(&self) -> u64 {
        self.region.phys
    }
    pub fn len(&self) -> usize {
        self.region.len
    }
    pub fn is_empty(&self) -> bool {
        self.region.len == 0
    }
    pub fn as_ptr(&self) -> *mut u8 {
        self.region.virt.as_ptr()
    }
    /// Volatile read of a plain value at a byte offset.
    pub fn read<T: Copy>(&self, offset: usize) -> T {
        assert!(
            offset + size_of::<T>() <= self.region.len && offset.is_multiple_of(align_of::<T>())
        );
        // SAFETY: inside the region and aligned, checked above.
        unsafe { (self.as_ptr().add(offset) as *const T).read_volatile() }
    }
    /// Volatile write of a plain value at a byte offset.
    pub fn write<T: Copy>(&self, offset: usize, value: T) {
        assert!(
            offset + size_of::<T>() <= self.region.len && offset.is_multiple_of(align_of::<T>())
        );
        // SAFETY: inside the region and aligned, checked above.
        unsafe { (self.as_ptr().add(offset) as *mut T).write_volatile(value) }
    }
    pub fn copy_in(&self, offset: usize, data: &[u8]) {
        assert!(offset + data.len() <= self.region.len);
        // SAFETY: inside the region, checked above, and `data` is ordinary memory.
        unsafe {
            core::ptr::copy_nonoverlapping(data.as_ptr(), self.as_ptr().add(offset), data.len())
        }
    }
    pub fn copy_out(&self, offset: usize, data: &mut [u8]) {
        assert!(offset + data.len() <= self.region.len);
        // SAFETY: inside the region, checked above, and `data` is ordinary memory.
        unsafe {
            core::ptr::copy_nonoverlapping(self.as_ptr().add(offset), data.as_mut_ptr(), data.len())
        }
    }
}

impl Drop for DmaBuf {
    fn drop(&mut self) {
        // SAFETY: the owner of a DmaBuf stops the device before dropping it.
        unsafe { self.env.dma_free(self.region) }
    }
}
