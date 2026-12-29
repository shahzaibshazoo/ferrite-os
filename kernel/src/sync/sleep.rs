//! Lock that lets the thread sleep while it waits.

use super::wait::{Sleep, WaitQueue};
use core::sync::atomic::{AtomicBool, Ordering};

pub struct RawSleep {
    locked: AtomicBool,
    queue: WaitQueue,
}

// SAFETY: only the thread that changed `locked` from false to true holds the lock.
unsafe impl lock_api::RawMutex for RawSleep {
    #[allow(clippy::declare_interior_mutable_const)]
    const INIT: RawSleep = RawSleep {
        locked: AtomicBool::new(false),
        queue: WaitQueue::new(),
    };
    type GuardMarker = lock_api::GuardNoSend;

    fn lock(&self) {
        if self.try_lock() {
            return;
        }
        // Short adaptive spin avoids sleep/wake queue churn on brief critical sections and
        // prevents lock convoy stalls under host preemption in QEMU.
        for _ in 0..64 {
            if !self.locked.load(Ordering::Relaxed) && self.try_lock() {
                return;
            }
            core::hint::spin_loop();
        }
        // Cannot fail without a deadline and without interruption.
        let _ = self.queue.wait_until(Sleep::FOREVER, || self.try_lock());
    }

    fn try_lock(&self) -> bool {
        self.locked
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
    }

    unsafe fn unlock(&self) {
        // Sequentially consistent together with the counter of the queue: either the waiter sees
        // the free lock, or we see the waiter.
        self.locked.store(false, Ordering::SeqCst);
        self.queue.wake_one();
    }

    fn is_locked(&self) -> bool {
        self.locked.load(Ordering::Relaxed)
    }
}
