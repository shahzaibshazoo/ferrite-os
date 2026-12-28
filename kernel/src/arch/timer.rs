//! The virtual timer of each core and the common counter.

use super::{isb, read_reg, write_reg};
use core::sync::atomic::{AtomicU64, Ordering};

/// Interrupt number of the virtual timer, private to each core.
pub const TIMER_IRQ: u32 = 27;

/// Nanoseconds per tick and ticks per nanosecond as 32.32 fixed point numbers.
static NS_PER_TICK: AtomicU64 = AtomicU64::new(0);
static TICKS_PER_NS: AtomicU64 = AtomicU64::new(0);

/// Called once on the first core, before anything asks for the time.
pub fn init() {
    let freq = match read_reg!("cntfrq_el0") {
        0 => 54_000_000,
        f => f,
    };
    NS_PER_TICK.store((1_000_000_000u64 << 32) / freq, Ordering::Relaxed);
    TICKS_PER_NS.store((freq << 32) / 1_000_000_000, Ordering::Relaxed);
}

#[inline]
pub fn ticks() -> u64 {
    isb();
    read_reg!("cntvct_el0")
}

/// Nanoseconds since the counter started, shortly before the kernel.
#[inline]
pub fn now_ns() -> u64 {
    ((ticks() as u128 * NS_PER_TICK.load(Ordering::Relaxed) as u128) >> 32) as u64
}

/// What the counter shows at a time, one more so that this moment has really passed then.
pub fn ticks_at(ns: u64) -> u64 {
    ((ns as u128 * TICKS_PER_NS.load(Ordering::Relaxed) as u128) >> 32) as u64 + 1
}

/// Interrupts this core when `now_ns` reaches the deadline. `u64::MAX` switches the timer off.
pub fn set_deadline(ns: u64) {
    // SAFETY: only affects the timer of this core.
    unsafe {
        if ns == u64::MAX {
            write_reg!("cntv_ctl_el0", 0);
        } else {
            write_reg!("cntv_cval_el0", ticks_at(ns));
            write_reg!("cntv_ctl_el0", 1);
        }
    }
    isb();
}

/// Busy wait.
pub fn delay_ns(ns: u64) {
    let end = now_ns().saturating_add(ns);
    while now_ns() < end {
        core::hint::spin_loop();
    }
}
