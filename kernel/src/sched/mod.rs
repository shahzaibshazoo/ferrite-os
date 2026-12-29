//! The scheduler.
//!
//! One lock protects everything, which is enough for four cores. The lock is held across a switch
//! and released by the thread that was switched to, so nobody can pick a thread whose registers
//! are not saved yet.
//!
//! Real-time kernel threads run first. All others share the time fairly: each has a run time
//! weighted by its nice value, and the one with the lowest runs next. A thread that slept gets a
//! small bonus, which keeps the desktop responsive next to heavy computation.

mod queue;
mod thread;

use crate::arch::timer::{now_ns, set_deadline};
use crate::arch::{
    self, MAX_CPUS, cpu_id, cpu_switch, fp_restore, fp_save, gic, irq_enable, irq_mask, read_reg,
    write_reg,
};
use crate::mm::paging;
use crate::sync::SpinLock;
use core::ptr::null;
use core::sync::atomic::{AtomicBool, Ordering};
use queue::{List, Sorted};
pub use thread::{Class, ReservedId, Thread, discard, for_each, new_user, reserve_id, spawn};
pub(crate) use thread::{
    MAX_THREADS, MAX_USER_THREADS, ThreadSlot, reserve_specific_id, swap_next_id,
};
use thread::{state, unregister};

/// Kernel stacks are 32 KiB.
pub const STACK_ORDER: usize = 3;
pub const STACK_SIZE: usize = crate::mm::PAGE_SIZE << STACK_ORDER;

/// Software interrupt that makes a core look for more important work.
pub const SGI_RESCHEDULE: u32 = 0;

const MS: u64 = 1_000_000;
const TICK: u64 = 4 * MS;
/// How far a thread that slept may be behind the others.
const SLEEP_BONUS: u64 = 6 * MS;
/// A woken thread interrupts another one only when it is behind by this much.
const WAKE_MARGIN: u64 = MS;
/// Staying on the same core is worth this much, because its caches are warm.
const AFFINITY: u64 = MS / 2;
/// How far a thread may be ahead of the others, more than one tick at the lowest weight. Without a
/// limit, one that ran alone for a while would have to wait until all others have caught up.
const MAX_LEAD: u64 = 50 * MS;
/// A new thread starts behind its creator by this much, so that many short threads in a row get no
/// more than one long one.
const START_DEBIT: u64 = MS;

/// 1024 * 1.25^-n for nice values -10 to 10.
const WEIGHTS: [u64; 21] = [
    9537, 7629, 6104, 4883, 3906, 3125, 2500, 2000, 1600, 1280, 1024, 819, 655, 524, 419, 336, 268,
    215, 172, 137, 110,
];

struct Cpu {
    current: *const Thread,
    idle: *const Thread,
    /// Thread that ran before the current one, for `finish_switch`.
    prev: *const Thread,
    /// Whose floating point registers are loaded.
    fp_owner: *const Thread,
    accounted: u64,
    busy_ns: u64,
    switches: u64,
}

struct Sched {
    cpus: [Cpu; MAX_CPUS],
    realtime: List,
    /// By weighted run time.
    fair: Sorted,
    dead: List,
    /// Sleeping threads with a deadline, by deadline.
    timers: Sorted,
    reaper: *const Thread,
    /// Lowest weighted run time that counts, never goes back.
    floor: u64,
    idle_cpus: u32,
    ready: usize,
}

// SAFETY: threads are kept alive by the registry until they are taken off all lists.
unsafe impl Send for Sched {}

static SCHED: SpinLock<Sched> = SpinLock::new(Sched {
    cpus: [const {
        Cpu {
            current: null(),
            idle: null(),
            prev: null(),
            fp_owner: null(),
            accounted: 0,
            busy_ns: 0,
            switches: 0,
        }
    }; MAX_CPUS],
    realtime: List::new(),
    fair: Sorted::new(),
    dead: List::new(),
    timers: Sorted::new(),
    reaper: null(),
    floor: 0,
    idle_cpus: 0,
    ready: 0,
});

static WANTED: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];
static BOOT_THREADS: [Thread; MAX_CPUS] = [const { Thread::boot() }; MAX_CPUS];

/// The running thread. The reference must not be kept after the thread has ended.
#[inline]
pub fn current() -> &'static Thread {
    // SAFETY: the register always holds the running thread, set before the first use on each core.
    unsafe { &*(read_reg!("tpidr_el1") as *const Thread) }
}

/// Gives the code that runs since power-up a thread, which later becomes the idle thread of this core.
/// Must be the very first thing in Rust on each core.
pub fn adopt_boot_thread(cpu: usize) {
    let t = &BOOT_THREADS[cpu];
    t.cpu.store(cpu as u8, Ordering::Relaxed);
    // SAFETY: the thread is a static.
    unsafe { write_reg!("tpidr_el1", t as *const Thread as u64) };
}

/// This core takes part in scheduling from now on.
pub fn cpu_online(cpu: usize) {
    let mut s = SCHED.lock();
    let t: *const Thread = &BOOT_THREADS[cpu];
    let c = &mut s.cpus[cpu];
    c.current = t;
    c.idle = t;
    c.accounted = now_ns();
}

/// # Safety
/// Scheduler lock held, thread alive. The reference is used for one step only.
#[allow(clippy::mut_from_ref)]
unsafe fn data(t: &*const Thread) -> &mut thread::SchedData {
    // SAFETY: promised by the caller.
    unsafe { &mut *(**t).sched.get() }
}

/// Time as it counts for a thread with this nice value.
fn weighted(ns: u64, nice: i32) -> u64 {
    ns * 1024 / WEIGHTS[(nice + 10) as usize]
}

impl Sched {
    /// Adds the time since the last call to the running thread.
    fn account(&mut self, cpu: usize, now: u64) {
        let c = &mut self.cpus[cpu];
        let ran = now.saturating_sub(c.accounted);
        c.accounted = now;
        let t = c.current;
        if t != c.idle {
            c.busy_ns += ran;
            // SAFETY: the running thread is alive and the lock is held.
            unsafe {
                (*t).cpu_ns.fetch_add(ran, Ordering::Relaxed);
                let d = data(&t);
                d.vruntime += weighted(ran, d.nice);
                if d.class == Class::Realtime && d.rt_budget_ns > 0 {
                    if now >= d.rt_window_start.saturating_add(d.rt_period_ns) {
                        d.rt_window_start = now;
                        d.rt_used_ns = 0;
                        d.rt_throttled = false;
                    }
                    d.rt_used_ns = d.rt_used_ns.saturating_add(ran);
                    if d.rt_used_ns >= d.rt_budget_ns && !d.rt_throttled {
                        d.rt_throttled = true;
                        WANTED[cpu].store(true, Ordering::Release);
                    }
                }
            }
        }
    }

    /// Moves the floor up to the lowest run time of all that run or want to.
    fn raise_floor(&mut self) {
        let mut low = self.fair.first().map_or(u64::MAX, |e| e.key);
        for c in &self.cpus {
            if !c.current.is_null() && c.current != c.idle {
                // SAFETY: running threads are alive.
                let d = unsafe { data(&c.current) };
                if d.class == Class::Fair {
                    low = low.min(d.vruntime);
                }
            }
        }
        if low != u64::MAX {
            self.floor = self.floor.max(low);
        }
    }

    /// # Safety
    /// The thread is alive, runnable and in no run queue.
    unsafe fn enqueue(&mut self, t: *const Thread) {
        // SAFETY: promised by the caller.
        unsafe {
            let d = data(&t);
            d.queued = true;
            if d.class == Class::Realtime && d.rt_budget_ns > 0 {
                let now = now_ns();
                if now >= d.rt_window_start.saturating_add(d.rt_period_ns) {
                    d.rt_window_start = now;
                    d.rt_used_ns = 0;
                    d.rt_throttled = false;
                }
            }
            match d.class {
                Class::Realtime if !d.rt_throttled => self.realtime.push(t),
                _ => {
                    d.vruntime = d.vruntime.min(self.floor + MAX_LEAD);
                    self.fair.push(t, d.vruntime);
                }
            }
        }
        self.ready += 1;
    }

    /// Takes the next thread for this core off the queues.
    fn pick(&mut self, cpu: usize) -> *const Thread {
        // SAFETY: listed threads are alive.
        unsafe {
            let mut best = self.realtime.first();
            if !best.is_null() {
                self.realtime.remove(best);
            } else {
                let mut lowest = u64::MAX;
                for e in self.fair.top() {
                    let away = (*e.thread).cpu.load(Ordering::Relaxed) as usize != cpu;
                    let key = e.key + if away { AFFINITY } else { 0 };
                    if key < lowest {
                        lowest = key;
                        best = e.thread;
                    }
                }
                if best.is_null() {
                    self.idle_cpus |= 1 << cpu;
                    return self.cpus[cpu].idle;
                }
                self.fair.remove(best);
            }
            data(&best).queued = false;
            self.ready -= 1;
            self.idle_cpus &= !(1 << cpu);
            best
        }
    }

    /// Finds a core for a thread that has just become ready and tells it.
    ///
    /// # Safety
    /// The thread is alive.
    unsafe fn kick(&mut self, t: *const Thread) {
        // SAFETY: promised by the caller, and running threads are alive.
        unsafe {
            let last = (*t).cpu.load(Ordering::Relaxed) as usize;
            let target = if self.idle_cpus & (1 << last) != 0 {
                last
            } else if self.idle_cpus != 0 {
                self.idle_cpus.trailing_zeros() as usize
            } else {
                // All cores are busy. Look for the one with the least important thread.
                let d = data(&t);
                let effective_rt = d.class == Class::Realtime && !d.rt_throttled;
                let mine = d.vruntime;
                let mut worst = None;
                let mut highest = 0;
                for (i, c) in self.cpus.iter().enumerate() {
                    if c.current.is_null() || c.current == c.idle {
                        continue;
                    }
                    let d = data(&c.current);
                    if d.class == Class::Fair && d.vruntime >= highest {
                        highest = d.vruntime;
                        worst = Some(i);
                    }
                }
                match worst {
                    Some(i) if effective_rt || mine + WAKE_MARGIN < highest => i,
                    _ => return,
                }
            };
            self.idle_cpus &= !(1 << target);
            WANTED[target].store(true, Ordering::Release);
            if target != cpu_id() {
                gic::send(SGI_RESCHEDULE, 1 << target);
            }
        }
    }

    /// Makes a sleeping thread ready. Does nothing when it is awake.
    ///
    /// # Safety
    /// The thread is alive.
    unsafe fn wake(&mut self, t: *const Thread) {
        // SAFETY: promised by the caller.
        unsafe {
            let st = (*t).state.load(Ordering::SeqCst);
            if st != state::BLOCKED && st != state::BLOCKED_INTERRUPTIBLE {
                return;
            }
            (*t).state.store(state::RUNNING, Ordering::SeqCst);
            self.cancel_timer(t);
            let d = data(&t);
            // A thread that has not switched away yet notices the new state by itself.
            if !d.on_cpu && !d.queued {
                d.vruntime = d.vruntime.max(self.floor.saturating_sub(SLEEP_BONUS));
                self.enqueue(t);
                self.kick(t);
            }
        }
    }

    /// # Safety
    /// The thread is alive and in no queue.
    unsafe fn add_timer(&mut self, t: *const Thread) {
        // SAFETY: promised by the caller.
        unsafe {
            let d = data(&t);
            d.on_timer = true;
            self.timers.push(t, d.deadline);
        }
    }

    /// # Safety
    /// The thread is alive.
    unsafe fn cancel_timer(&mut self, t: *const Thread) {
        // SAFETY: promised by the caller.
        unsafe {
            if core::mem::take(&mut data(&t).on_timer) {
                self.timers.remove(t);
            }
        }
    }

    /// Every deadline is covered, because the core on which a thread goes to sleep sets its own
    /// timer to the earliest one afterwards, and sets it again after each interrupt.
    fn set_timer(&self, cpu: usize, now: u64) {
        let c = &self.cpus[cpu];
        let mut at = if c.current == c.idle {
            u64::MAX
        } else {
            now + TICK
        };
        if let Some(e) = self.timers.first() {
            at = at.min(e.key);
        }
        set_deadline(at);
    }
}

/// Switches to the most important ready thread. With `preempt` the current one stays ready
/// whatever its state says, because it was interrupted and did not ask to sleep.
fn reschedule(preempt: bool) {
    let mut s = SCHED.lock();
    let me = current();
    let this: *const Thread = me;
    let cpu = cpu_id();
    WANTED[cpu].store(false, Ordering::Relaxed);
    me.check_stack();
    let now = now_ns();
    s.account(cpu, now);
    s.raise_floor();
    if this != s.cpus[cpu].idle {
        let st = me.state.load(Ordering::SeqCst);
        if st == state::BLOCKED_INTERRUPTIBLE && me.interrupt_pending() {
            me.state.store(state::RUNNING, Ordering::SeqCst);
        }
        // SAFETY: the thread runs right now, so it is alive and in no list.
        unsafe {
            if preempt || me.state.load(Ordering::SeqCst) == state::RUNNING {
                s.enqueue(this);
            } else if st != state::DEAD && data(&this).deadline != u64::MAX {
                s.add_timer(this);
            }
        }
    }
    let next = s.pick(cpu);
    s.cpus[cpu].current = next;
    s.set_timer(cpu, now);
    if next == this {
        return;
    }
    s.cpus[cpu].prev = this;
    s.cpus[cpu].switches += 1;
    // SAFETY: both threads are alive. The lock stays held until `finish_switch`.
    unsafe {
        data(&this).on_cpu = false;
        data(&next).on_cpu = true;
        let next = &*next;
        next.cpu.store(cpu as u8, Ordering::Relaxed);
        if let Some(u) = me.user_part() {
            fp_save(u.fp.get());
            u.tls.set(read_reg!("tpidr_el0"));
            u.fp_cpu.set(cpu);
            s.cpus[cpu].fp_owner = this;
        }
        if let Some(u) = next.user_part() {
            // The registers may still be there when only kernel threads ran in between.
            if !core::ptr::eq(s.cpus[cpu].fp_owner, next) || u.fp_cpu.get() != cpu {
                fp_restore(u.fp.get());
                s.cpus[cpu].fp_owner = next;
            }
            write_reg!("tpidr_el0", u.tls.get());
            paging::set_user_table(u.process.space().ttbr());
        } else if me.user_part().is_some() {
            paging::use_empty_user_table();
        }
        core::mem::forget(s);
        // Cache and address translation work that this thread has started must be complete before it
        // continues on another core.
        arch::dsb_ish();
        write_reg!("tpidr_el1", next as *const Thread as u64);
        cpu_switch(me.context.get(), next.context.get());
        finish_switch();
    }
}

/// Second half of a switch, on the stack of the new thread.
///
/// # Safety
/// Called once after each `cpu_switch`, with the scheduler lock held by the switch.
unsafe fn finish_switch() {
    // SAFETY: the lock was taken in `reschedule` and passed on to this thread.
    unsafe {
        let s = &mut *SCHED.data_ptr();
        let prev = s.cpus[cpu_id()].prev;
        if (*prev).state.load(Ordering::SeqCst) == state::DEAD {
            for c in &mut s.cpus {
                if c.fp_owner == prev {
                    c.fp_owner = null();
                }
            }
            s.dead.push(prev);
            if !s.reaper.is_null() {
                s.wake(s.reaper);
            }
        }
        SCHED.force_unlock();
    }
}

/// Lets others run. The thread stays ready.
pub fn yield_now() {
    {
        let s = SCHED.lock();
        if let Some(e) = s.fair.first() {
            // SAFETY: lock held, thread alive.
            let d = unsafe { &mut *current().sched.get() };
            d.vruntime = d.vruntime.max(e.key + AFFINITY + 1);
        }
    }
    reschedule(true);
}

/// Called with interrupts masked and no spin lock held.
pub fn preempt() {
    reschedule(true);
}

pub fn preempt_after_irq() {
    if resched_wanted() && current().irq_depth.get() == 0 {
        reschedule(true);
    }
}

/// Whether this core should switch soon. Interrupts are masked.
#[inline]
pub fn resched_wanted() -> bool {
    WANTED[cpu_id()].load(Ordering::Acquire)
}

pub fn take_resched() -> bool {
    WANTED[cpu_id()].swap(false, Ordering::Acquire)
}

/// Announces that the thread is about to sleep. Every wake-up from now on is noticed by [`sleep`].
pub fn prepare_to_sleep(interruptible: bool) {
    let st = if interruptible {
        state::BLOCKED_INTERRUPTIBLE
    } else {
        state::BLOCKED
    };
    current().state.store(st, Ordering::SeqCst);
}

/// Sleeps until somebody wakes the thread or the deadline has passed.
pub fn sleep(deadline: u64) {
    let me = current();
    debug_assert!(me.irq_depth.get() == 0, "sleeping with a spin lock held");
    {
        let _s = SCHED.lock();
        // SAFETY: lock held, thread alive.
        unsafe { (*me.sched.get()).deadline = deadline };
    }
    reschedule(false);
}

/// Takes `prepare_to_sleep` back.
pub fn stay_awake() {
    current().state.store(state::RUNNING, Ordering::SeqCst);
}

/// Sleeps for a time, not interruptible.
pub fn sleep_ns(ns: u64) {
    let end = now_ns().saturating_add(ns);
    while now_ns() < end {
        prepare_to_sleep(false);
        sleep(end);
    }
    stay_awake();
}

/// Makes a sleeping thread ready. Allowed in interrupt handlers.
pub fn wake(t: &Thread) {
    let mut s = SCHED.lock();
    // SAFETY: the reference shows that the thread is alive.
    unsafe { s.wake(t) }
}

fn wake_interruptible(t: &Thread) {
    let mut s = SCHED.lock();
    if t.state.load(Ordering::SeqCst) == state::BLOCKED_INTERRUPTIBLE {
        // SAFETY: as in `wake`.
        unsafe { s.wake(t) }
    } else {
        // SAFETY: lock held, thread alive.
        let d = unsafe { &*t.sched.get() };
        let cpu = t.cpu.load(Ordering::Relaxed) as usize;
        if d.on_cpu && cpu != cpu_id() {
            // It runs a program on another core. Make it enter the kernel, where it sees the signal.
            gic::send(SGI_RESCHEDULE, 1 << cpu);
        }
    }
}

/// Lets a new thread run.
pub fn start(t: &Thread) {
    let mut s = SCHED.lock();
    let cpu = cpu_id();
    s.account(cpu, now_ns());
    let me: *const Thread = current();
    // SAFETY: the thread is alive and new, so it is in no list. The current one is alive as well.
    unsafe {
        let mut from = s.floor;
        if data(&me).class == Class::Fair {
            from = from.max(data(&me).vruntime);
        }
        let new: *const Thread = t;
        let d = data(&new);
        d.vruntime = from + weighted(START_DEBIT, d.nice);
        t.cpu.store(cpu as u8, Ordering::Relaxed);
        s.enqueue(t);
        s.kick(t);
    }
}

pub fn set_nice(t: &Thread, nice: i32) {
    let _s = SCHED.lock();
    // SAFETY: lock held, thread alive.
    unsafe { (*t.sched.get()).nice = nice.clamp(-10, 10) }
}

/// Switches a thread between fair and bounded user realtime scheduling.
/// Passing `realtime = false` returns it to `Class::Fair` with no budget.
pub fn set_user_sched(t: &Thread, realtime: bool, budget_ns: u64, period_ns: u64) {
    let _s = SCHED.lock();
    let now = now_ns();
    // SAFETY: SCHED lock is held and `t` is alive.
    unsafe {
        let d = &mut *t.sched.get();
        if realtime {
            d.class = Class::Realtime;
            d.rt_budget_ns = budget_ns;
            d.rt_period_ns = period_ns;
            d.rt_used_ns = 0;
            d.rt_window_start = now;
            d.rt_throttled = false;
        } else {
            d.class = Class::Fair;
            d.rt_budget_ns = 0;
            d.rt_period_ns = 0;
            d.rt_used_ns = 0;
            d.rt_window_start = 0;
            d.rt_throttled = false;
        }
    }
}

/// Returns `(is_realtime, is_throttled, used_ns, budget_ns)` for a thread.
pub fn user_sched_state(t: &Thread) -> (bool, bool, u64, u64) {
    let _s = SCHED.lock();
    // SAFETY: SCHED lock is held and `t` is alive.
    unsafe {
        let d = &*t.sched.get();
        (
            d.class == Class::Realtime,
            d.rt_throttled,
            d.rt_used_ns,
            d.rt_budget_ns,
        )
    }
}

/// Ends the current kernel thread, or a thread of a program after its process has let go of it.
pub fn exit_thread() -> ! {
    // Being preempted between these two steps would put a dead thread in a run queue.
    irq_mask();
    current().state.store(state::DEAD, Ordering::SeqCst);
    reschedule(false);
    unreachable!("a dead thread was scheduled")
}

/// Timer interrupt of one core.
pub fn on_timer() {
    let mut s = SCHED.lock();
    let cpu = cpu_id();
    let now = now_ns();
    s.account(cpu, now);
    // SAFETY: listed and running threads are alive.
    unsafe {
        while let Some(e) = s.timers.first()
            && e.key <= now
        {
            s.wake(e.thread);
            // `wake` does nothing for a thread that is awake already, the timer must go in any case.
            s.cancel_timer(e.thread);
        }
        s.raise_floor();
        let c = &s.cpus[cpu];
        if c.current != c.idle {
            let d = data(&c.current);
            let better = !s.realtime.first().is_null()
                || s.fair.first().is_some_and(|e| {
                    d.class == Class::Idle
                        || (d.class == Class::Fair && e.key + WAKE_MARGIN < d.vruntime)
                });
            if better {
                WANTED[cpu].store(true, Ordering::Release);
            }
        }
    }
    s.set_timer(cpu, now);
}

/// What a core does when there is nothing to do. The boot code of each core ends here.
pub fn idle() -> ! {
    // The first look at the run queues also marks this core as free.
    reschedule(false);
    loop {
        irq_mask();
        if resched_wanted() {
            irq_enable();
            reschedule(false);
        } else {
            arch::wait_for_interrupt();
            irq_enable();
        }
    }
}

/// Frees threads that have ended. Started once during boot.
pub fn start_reaper() {
    let reaper = spawn("[reaper]", Class::Realtime, || {
        loop {
            prepare_to_sleep(false);
            let id = {
                let mut s = SCHED.lock();
                let t = s.dead.first();
                if t.is_null() {
                    None
                } else {
                    // SAFETY: dead threads stay registered until they are removed below.
                    unsafe {
                        s.dead.remove(t);
                        Some((*t).id())
                    }
                }
            };
            match id {
                Some(id) => {
                    stay_awake();
                    // The last reference may free a whole address space, so no lock is held here.
                    drop(unregister(id));
                }
                None => sleep(u64::MAX),
            }
        }
    });
    if let Ok(t) = reaper {
        SCHED.lock().reaper = &*t;
    }
}

#[derive(Clone, Copy, Default, Debug)]
pub struct CpuLoad {
    pub busy_ns: u64,
    pub switches: u64,
}

/// Work done by a core so far.
pub fn cpu_load(cpu: usize) -> CpuLoad {
    let mut s = SCHED.lock();
    if s.cpus[cpu].current.is_null() {
        return CpuLoad::default();
    }
    if cpu == cpu_id() {
        s.account(cpu, now_ns());
    }
    CpuLoad {
        busy_ns: s.cpus[cpu].busy_ns,
        switches: s.cpus[cpu].switches,
    }
}

/// Atomically snapshots `(now_ns, per_core_busy_ns)` under a single `SCHED` lock acquisition.
/// Includes the read-only in-flight delta `now.saturating_sub(c.accounted)` for busy cores.
pub fn cpu_busy_snapshot() -> (u64, [u64; MAX_CPUS]) {
    let s = SCHED.lock();
    let now = now_ns();
    let busy = core::array::from_fn(|cpu| {
        let c = &s.cpus[cpu];
        if c.current.is_null() {
            0
        } else if c.current != c.idle {
            c.busy_ns.saturating_add(now.saturating_sub(c.accounted))
        } else {
            c.busy_ns
        }
    });
    (now, busy)
}

/// Threads that wait for a core, without those that run.
pub fn ready_count() -> usize {
    SCHED.lock().ready
}

/// Thread that runs on a core, for the panic message.
pub fn running_on(cpu: usize) -> Option<i32> {
    // SAFETY: read without the lock, because a panic may happen while it is held. Threads on a core are alive.
    unsafe {
        let t = (*SCHED.data_ptr()).cpus[cpu].current;
        (!t.is_null()).then(|| (*t).id())
    }
}

/// Writes the state of all threads to the log, for the search for hangs.
pub fn dump() {
    let floor = SCHED.lock().floor;
    warn!(
        "switches {:?}, threads ready {}",
        [0, 1, 2, 3].map(|c| cpu_load(c).switches),
        ready_count()
    );
    warn!("threads, run times relative to {floor}:");
    thread::for_each(|t| {
        let (class, nice, lead, queued, on_cpu, deadline) = {
            let _s = SCHED.lock();
            // SAFETY: lock held, thread alive.
            let d = unsafe { &*t.sched.get() };
            let lead = d.vruntime as i64 - floor as i64;
            let deadline = if d.on_timer { d.deadline } else { 0 };
            (d.class, d.nice, lead, d.queued, d.on_cpu, deadline)
        };
        warn!(
            "{} {} {} {class:?} nice {nice} lead {} us, ran {} us, core {}{}{}{}",
            t.id(),
            t.name(),
            ["runs", "sleeps", "waits", "ended"][t.state.load(Ordering::Relaxed) as usize & 3],
            lead / 1000,
            t.cpu_ns.load(Ordering::Relaxed) / 1000,
            t.cpu.load(Ordering::Relaxed),
            if queued { ", in the queue" } else { "" },
            if on_cpu { ", on it" } else { "" },
            if deadline > 0 { ", until a time" } else { "" },
        );
    });
}
