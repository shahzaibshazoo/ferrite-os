//! Where the time goes: with `profile=1000` on the command line a second timer stops each core 1000
//! times a second and notes the place. `/proc/profile` shows and forgets the notes, see
//! `tools/profile.py`. Code that runs with interrupts masked shows up where it unmasks them.

use crate::arch::trap::TrapFrame;
use crate::arch::{MAX_CPUS, cpu_id, gic, isb, smp, timer, write_reg};
use crate::panic;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

/// The physical timer, private to each core. The scheduler uses the virtual one.
pub const IRQ: u32 = 30;
/// Notes kept, then sampling stops until somebody reads them.
const NOTES: usize = 32_768;
/// The place and its callers.
const DEPTH: usize = 6;

static PERIOD_NS: AtomicU64 = AtomicU64::new(0);
static USED: AtomicUsize = AtomicUsize::new(0);
static JOINED: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];
static PLACES: crate::sync::Once<Vec<[AtomicU64; DEPTH]>> = crate::sync::Once::new();

/// Starts sampling on all cores.
pub fn start(hz: u64) {
    let mut v = Vec::new();
    if hz == 0 || v.try_reserve_exact(NOTES).is_err() {
        return;
    }
    v.resize_with(NOTES, || [const { AtomicU64::new(0) }; DEPTH]);
    PLACES.set(v);
    PERIOD_NS.store(1_000_000_000 / hz.min(10_000), Ordering::Release);
    // Every core, also this one, starts its timer when it gets the interrupt.
    gic::send(crate::sched::SGI_RESCHEDULE, smp::online_mask());
    info!("profile: {hz} samples a second on each core");
}

/// Starts the timer of this core when it does not run yet.
pub fn join() {
    if PERIOD_NS.load(Ordering::Acquire) != 0 && !JOINED[cpu_id()].swap(true, Ordering::Relaxed) {
        gic::enable(IRQ, 0);
        next();
    }
}

fn next() {
    let at = timer::now_ns() + PERIOD_NS.load(Ordering::Relaxed);
    // SAFETY: only affects the second timer of this core, which nobody else uses.
    unsafe {
        write_reg!("cntp_cval_el0", timer::ticks_at(at));
        write_reg!("cntp_ctl_el0", 1);
    }
    isb();
}

/// The timer has fired while `frame` was running.
pub fn on_timer(frame: &TrapFrame) {
    next();
    let Some(places) = PLACES.get() else { return };
    let i = USED.fetch_add(1, Ordering::Relaxed);
    let Some(note) = places.get(i) else {
        USED.store(NOTES, Ordering::Relaxed);
        return;
    };
    let mut n = 0;
    let mut add = |pc: u64| {
        if n < DEPTH {
            note[n].store(pc, Ordering::Relaxed);
            n += 1;
        }
    };
    add(frame.pc);
    if frame.pc >> 63 != 0 {
        panic::backtrace(frame.x[29], crate::sched::current().stack_range(), &mut add);
    }
    while n < DEPTH {
        note[n].store(0, Ordering::Relaxed);
        n += 1;
    }
}

/// The most common places, one per line: how often, the place, its callers.
pub fn report() -> String {
    let Some(places) = PLACES.get() else {
        return String::new();
    };
    let used = USED.load(Ordering::Relaxed).min(NOTES);
    let mut found: BTreeMap<[u64; DEPTH], u32> = BTreeMap::new();
    for note in &places[..used] {
        *found
            .entry(note.each_ref().map(|a| a.load(Ordering::Relaxed)))
            .or_default() += 1;
    }
    USED.store(0, Ordering::Relaxed);
    let mut list: Vec<_> = found.into_iter().collect();
    list.sort_by_key(|&(_, n)| core::cmp::Reverse(n));
    let mut text = String::new();
    let _ = writeln!(text, "profile {used} samples");
    for (places, n) in list.iter().take(400) {
        let _ = write!(text, "{n}");
        for p in places.iter().take_while(|&&p| p != 0) {
            let _ = write!(text, " {p:x}");
        }
        text.push('\n');
    }
    text
}
