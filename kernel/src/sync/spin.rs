//! Ticket spin lock that masks interrupts.

use crate::arch::{irq_mask, irq_restore, irqs_were_on};
use crate::{arch, sched};
use core::sync::atomic::{AtomicU32, Ordering};

pub struct RawSpin {
    next: AtomicU32,
    serving: AtomicU32,
}

/// Interrupts stay masked until the last spin lock of a thread is released, in whatever order that happens.
fn enter() {
    let daif = irq_mask();
    let t = sched::current();
    if t.irq_depth.get() == 0 {
        t.irq_saved.set(daif);
    }
    t.irq_depth.set(t.irq_depth.get() + 1);
}

fn leave() {
    let t = sched::current();
    let depth = t.irq_depth.get() - 1;
    t.irq_depth.set(depth);
    if depth == 0 {
        let daif = t.irq_saved.get();
        if irqs_were_on(daif) && sched::resched_wanted() {
            // Somebody more important became ready while interrupts were masked.
            sched::preempt();
        }
        irq_restore(daif);
    }
}

// SAFETY: a ticket is served only after the holder before it has unlocked, with acquire and release ordering.
unsafe impl lock_api::RawMutex for RawSpin {
    #[allow(clippy::declare_interior_mutable_const)]
    const INIT: RawSpin = RawSpin {
        next: AtomicU32::new(0),
        serving: AtomicU32::new(0),
    };
    type GuardMarker = lock_api::GuardNoSend;

    fn lock(&self) {
        enter();
        let ticket = self.next.fetch_add(1, Ordering::Relaxed);
        if self.serving.load(Ordering::Acquire) == ticket {
            return;
        }
        let start = arch::timer::now_ns();
        while self.serving.load(Ordering::Acquire) != ticket {
            core::hint::spin_loop();
            if arch::timer::now_ns() - start > 10_000_000_000 {
                crate::panic::lock_stuck(self as *const _ as usize);
            }
        }
    }

    fn try_lock(&self) -> bool {
        enter();
        // This load pairs with `unlock` of the holder before.
        let ticket = self.serving.load(Ordering::Acquire);
        let free = self
            .next
            .compare_exchange(
                ticket,
                ticket.wrapping_add(1),
                Ordering::Acquire,
                Ordering::Relaxed,
            )
            .is_ok();
        if !free {
            leave();
        }
        free
    }

    unsafe fn unlock(&self) {
        let s = self.serving.load(Ordering::Relaxed);
        self.serving.store(s.wrapping_add(1), Ordering::Release);
        leave();
    }

    fn is_locked(&self) -> bool {
        self.next.load(Ordering::Relaxed) != self.serving.load(Ordering::Relaxed)
    }
}
