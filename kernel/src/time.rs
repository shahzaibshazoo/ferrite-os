//! Clocks.

pub use crate::arch::timer::{delay_ns, now_ns};
use core::sync::atomic::{AtomicBool, AtomicI64, Ordering};

/// Difference between the time of day and the monotonic clock.
static OFFSET: AtomicI64 = AtomicI64::new(BUILD_TIME);
static IS_SET: AtomicBool = AtomicBool::new(false);

/// The board has no battery clock. Until somebody sets the time it starts at 28 December 2026.
const BUILD_TIME: i64 = 1_798_416_000_000_000_000;

/// Nanoseconds since 1970.
pub fn realtime() -> i64 {
    now_ns() as i64 + OFFSET.load(Ordering::Relaxed)
}

pub fn set_realtime(ns: i64) {
    OFFSET.store(ns - now_ns() as i64, Ordering::Relaxed);
    IS_SET.store(true, Ordering::Relaxed);
}

/// Whether the time of day was set since the start.
pub fn is_set() -> bool {
    IS_SET.load(Ordering::Relaxed)
}
