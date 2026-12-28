//! Memory for devices. It is mapped uncached because bus masters of the BCM2711 do not see
//! the caches of the processor, and it lies below 1 GiB where all of them can reach it.

use super::frame::{Buddy, MAX_ORDER};
use super::{PAGE_SIZE, phys_to_virt};
use crate::boot::Region;
use crate::sync::SpinLock;
use core::cell::UnsafeCell;
use fe_hal::DmaRegion;

/// Largest pool: 32 MiB.
const MAX_FRAMES: usize = (32 << 20) / PAGE_SIZE;

struct Pool {
    base: u64,
    buddy: Buddy,
    /// Order of the block that starts at a frame, needed to give it back.
    orders: [u8; MAX_FRAMES],
}

static POOL: SpinLock<Pool> = SpinLock::new(Pool {
    base: 0,
    buddy: Buddy::empty(),
    orders: [0; MAX_FRAMES],
});

struct State(UnsafeCell<[u8; MAX_FRAMES]>);
// SAFETY: only used by the allocator behind its lock.
unsafe impl Sync for State {}
static STATE: State = State(UnsafeCell::new([0; MAX_FRAMES]));

/// # Safety
/// The region is unused, starts at a multiple of the largest block and is mapped uncached.
/// Called once, before the other cores start.
pub unsafe fn init(region: Region) {
    let frames = ((region.end - region.start) as usize / PAGE_SIZE).min(MAX_FRAMES);
    // The memory was mapped cacheable before, so drop what the caches still hold of it.
    crate::arch::flush_all_dcache();
    let mut p = POOL.lock();
    p.base = region.start;
    // SAFETY: promised by the caller, and the static is only used here.
    unsafe {
        p.buddy.setup(region.start, STATE.0.get().cast(), frames);
        p.buddy
            .add(region.start, region.start + (frames * PAGE_SIZE) as u64);
    }
}

/// Zero filled memory, aligned to its size rounded up to a power of two pages.
pub fn alloc(len: usize, align: usize) -> Option<DmaRegion> {
    let largest = PAGE_SIZE << MAX_ORDER;
    if !align.is_power_of_two() || len > largest || align > largest {
        return None;
    }
    let pages = len.max(align).max(1).div_ceil(PAGE_SIZE);
    let order = pages.next_power_of_two().trailing_zeros() as usize;
    let phys = {
        let mut p = POOL.lock();
        let phys = p.buddy.alloc(order)?;
        let index = ((phys - p.base) / PAGE_SIZE as u64) as usize;
        p.orders[index] = order as u8;
        phys
    };
    let virt = core::ptr::NonNull::new(phys_to_virt(phys) as *mut u8)?;
    // SAFETY: the block is ours now and mapped as normal memory.
    unsafe { virt.as_ptr().write_bytes(0, PAGE_SIZE << order) };
    Some(DmaRegion { virt, phys, len })
}

/// # Safety
/// The region came from `alloc` and no device uses it any more.
pub unsafe fn free(region: DmaRegion) {
    let mut p = POOL.lock();
    let index = ((region.phys - p.base) / PAGE_SIZE as u64) as usize;
    let order = p.orders[index] as usize;
    // SAFETY: promised by the caller.
    unsafe { p.buddy.free(region.phys, order) }
}

/// Total and free pages.
pub fn stats() -> (usize, usize) {
    POOL.lock().buddy.counts()
}
