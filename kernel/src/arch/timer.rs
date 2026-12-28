//! The virtual timer of each core and the common counter.

use super::{isb, read_reg, write_reg};
use core::sync::atomic::{AtomicU64, Ordering};

/// Interrupt number of the virtual timer, private to each core.
pub const TIMER_IRQ: u32 = 27;

const SECOND: u64 = 1_000_000_000;

/// Counts per second.
static FREQUENCY: AtomicU64 = AtomicU64::new(54_000_000);

/// Called once on the first core, before anything asks for the time.
pub fn init() {
    let f = read_reg!("cntfrq_el0");
    if f != 0 {
        FREQUENCY.store(f, Ordering::Relaxed);
    }
}

#[inline]
pub fn ticks() -> u64 {
    isb();
    read_reg!("cntvct_el0")
}

/// Nanoseconds since the counter started, shortly before the kernel.
#[inline]
pub fn now_ns() -> u64 {
    let (t, f) = (ticks(), FREQUENCY.load(Ordering::Relaxed));
    // Whole seconds apart, so that nothing is rounded away and nothing overflows.
    t / f * SECOND + t % f * SECOND / f
}

/// First count at which `now_ns` shows this time or a later one. Exact, because a timer that fires
/// early would fire again and again until the time is reached.
pub fn ticks_at(ns: u64) -> u64 {
    let f = FREQUENCY.load(Ordering::Relaxed);
    ns / SECOND * f + (ns % SECOND * f).div_ceil(SECOND)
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
