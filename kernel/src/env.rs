//! Services of the kernel for drivers, see `fe_hal::Env`.

use crate::arch::{dsb_ld, dsb_st, irqs_on, timer};
use crate::mm::dma;
use crate::sched;
use crate::sync::{KeyedQueues, Sleep};
use core::fmt;
use fe_hal::{DmaRegion, Env, Level};

pub struct KernelEnv;
pub static ENV: KernelEnv = KernelEnv;

static QUEUES: KeyedQueues = KeyedQueues::new();

/// Whether this code may sleep: it belongs to a thread, not to an interrupt handler or the boot code.
fn can_sleep() -> bool {
    let t = sched::current();
    t.id() != 0 && t.irq_depth.get() == 0 && irqs_on()
}

impl Env for KernelEnv {
    fn now_us(&self) -> u64 {
        timer::now_ns() / 1000
    }

    fn delay_us(&self, us: u64) {
        timer::delay_ns(us.saturating_mul(1000));
    }

    fn sleep_us(&self, us: u64) {
        let ns = us.saturating_mul(1000);
        if can_sleep() {
            sched::sleep_ns(ns);
        } else {
            timer::delay_ns(ns);
        }
    }

    fn dma_alloc(&self, len: usize, align: usize) -> Option<DmaRegion> {
        let r = dma::alloc(len, align.max(64));
        if r.is_none() {
            warn!("memory: no {len} bytes left for devices");
        }
        r
    }

    unsafe fn dma_free(&self, region: DmaRegion) {
        // SAFETY: promised by the caller.
        unsafe { dma::free(region) }
    }

    fn dma_wmb(&self) {
        dsb_st();
    }

    fn dma_rmb(&self) {
        dsb_ld();
    }

    fn log(&self, level: Level, args: fmt::Arguments<'_>) {
        crate::log::write(level, args);
    }

    fn block_on(&self, key: usize, timeout_us: u64, done: &mut dyn FnMut() -> bool) -> bool {
        if can_sleep() {
            let how = Sleep::until(timer::now_ns().saturating_add(timeout_us.saturating_mul(1000)));
            let _ = QUEUES.get(key).wait_until(how, &mut *done);
            return done();
        }
        let start = timer::now_ns();
        while !done() {
            if timer::now_ns() - start >= timeout_us.saturating_mul(1000) {
                return done();
            }
            timer::delay_ns(1000);
        }
        true
    }

    fn notify(&self, key: usize) {
        QUEUES.get(key).wake_all();
    }
}
