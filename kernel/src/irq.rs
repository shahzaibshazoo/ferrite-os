//! Interrupt handlers.

use crate::arch::{gic, timer};
use crate::arch::trap::TrapFrame;
use crate::{panic, profile, sched};
use alloc::boxed::Box;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicPtr, AtomicU64, Ordering};

/// Sent to all cores by a core that panics.
pub const SGI_STOP: u32 = 1;

type Handler = Box<dyn Fn() + Send + Sync>;

static HANDLERS: [AtomicPtr<Handler>; gic::MAX_IRQ as usize] =
    [const { AtomicPtr::new(null_mut()) }; gic::MAX_IRQ as usize];
static COUNTS: [AtomicU64; gic::MAX_IRQ as usize] =
    [const { AtomicU64::new(0) }; gic::MAX_IRQ as usize];

pub fn init() {
    gic::init_distributor();
    init_cpu();
}

pub fn init_cpu() {
    gic::init_cpu();
    timer::set_deadline(u64::MAX);
    gic::enable(timer::TIMER_IRQ, 0);
}

/// Installs a handler and lets the interrupt through to one core. Handlers run with interrupts masked,
/// must be short and cannot sleep. The device has to be quiet when the handler returns.
/// Several handlers for one line are not possible, a shared line needs one handler that asks all devices.
pub fn register(irq: u32, cpu: usize, handler: impl Fn() + Send + Sync + 'static) {
    let h: Handler = Box::new(handler);
    // Handlers stay for ever, so an interrupt that is being handled never loses its code.
    let old = HANDLERS[irq as usize].swap(Box::into_raw(Box::new(h)), Ordering::AcqRel);
    if !old.is_null() {
        warn!("irq: line {irq} has a new handler");
    }
    gic::enable(irq, 1 << cpu);
}

/// Called with interrupts masked.
pub fn dispatch(frame: &TrapFrame) {
    while let Some((irq, raw)) = gic::acknowledge() {
        COUNTS[irq as usize % COUNTS.len()].fetch_add(1, Ordering::Relaxed);
        match irq {
            timer::TIMER_IRQ => sched::on_timer(),
            sched::SGI_RESCHEDULE => profile::join(),
            profile::IRQ => profile::on_timer(frame),
            SGI_STOP => {
                gic::finish(raw);
                panic::stop_core()
            }
            _ => {
                let h = HANDLERS
                    .get(irq as usize)
                    .map_or(null_mut(), |h| h.load(Ordering::Acquire));
                if h.is_null() {
                    gic::disable(irq);
                    warn!("irq: unexpected interrupt {irq}, line switched off");
                } else {
                    // SAFETY: handlers are leaked boxes and stay valid.
                    unsafe { (*h)() }
                }
            }
        }
        gic::finish(raw);
    }
}

/// How often each line has fired, for /proc/interrupts.
pub fn counts() -> impl Iterator<Item = (u32, u64)> {
    COUNTS
        .iter()
        .enumerate()
        .map(|(i, c)| (i as u32, c.load(Ordering::Relaxed)))
        .filter(|&(_, c)| c > 0)
}
