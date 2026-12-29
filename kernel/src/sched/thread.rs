//! Threads.

use super::queue::CAPACITY;
use super::{STACK_ORDER, STACK_SIZE};
use crate::arch::trap::TrapFrame;
use crate::arch::{Context, FpState, thread_start};
use crate::mm::{frame, phys_to_virt, virt_to_phys};
use crate::sync::SpinLock;
use crate::user::Process;
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::{Cell, UnsafeCell};
use core::ptr::null;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use fe_abi::{Errno, Result};

/// Value at the lowest address of every stack. When it is gone the stack was too small.
const CANARY: u64 = 0xFE22_17E0_57AC_C0DE;
/// The state of the process has changed.
const ATTENTION: u8 = 1;
/// A signal has arrived that the program wants to know about.
const NOTIFIED: u8 = 2;
/// Programs together cannot have more threads than this.
pub const MAX_THREADS: usize = 4096;
/// One non-root user cannot hold more threads than this across all processes.
pub const MAX_USER_THREADS: usize = 512;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Class {
    /// Kernel threads that serve devices. They run before everything else, so they must be short.
    Realtime,
    /// Shares the processor fairly, weighted by the nice value.
    Fair,
    /// Only the idle threads.
    Idle,
}

pub mod state {
    /// Runs or wants to run.
    pub const RUNNING: u8 = 0;
    /// Sleeps until it is woken.
    pub const BLOCKED: u8 = 1;
    /// Sleeps until it is woken or gets a signal.
    pub const BLOCKED_INTERRUPTIBLE: u8 = 2;
    /// Ended, waits to be freed.
    pub const DEAD: u8 = 3;
}

/// Belongs to the scheduler and is only used with its lock held.
pub(super) struct SchedData {
    pub class: Class,
    pub nice: i32,
    /// Weighted run time. The thread with the lowest value runs next.
    pub vruntime: u64,
    /// In a run queue.
    pub queued: bool,
    /// Running on a core right now.
    pub on_cpu: bool,
    pub next: *const Thread,
    pub prev: *const Thread,
    pub on_timer: bool,
    /// Index in the sorted queue that the thread is in.
    pub place: usize,
    pub deadline: u64,
    /// Per-period realtime CPU budget in ns (0 = kernel realtime thread, unbounded).
    pub rt_budget_ns: u64,
    /// Replenishment period in ns for bounded user realtime threads.
    pub rt_period_ns: u64,
    /// Nanoseconds consumed in the current replenishment window.
    pub rt_used_ns: u64,
    /// Start timestamp (`now_ns`) of the current replenishment window.
    pub rt_window_start: u64,
    /// True once the thread exhausted its budget in the current period.
    pub rt_throttled: bool,
}

/// What a thread of a program has in addition.
pub struct UserPart {
    pub process: Arc<Process>,
    pub(super) fp: UnsafeCell<FpState>,
    pub(super) tls: Cell<u64>,
    /// Core whose registers still hold the floating point state.
    pub(super) fp_cpu: Cell<usize>,
}

enum Start {
    Nothing,
    Kernel(Box<dyn FnOnce() + Send>),
    User(Box<TrapFrame>),
}

#[repr(C)]
pub struct Thread {
    /// First field, known to the context switch.
    pub(super) context: UnsafeCell<Context>,
    /// Number of spin locks this thread holds, and the interrupt state before the first.
    pub irq_depth: Cell<u32>,
    pub irq_saved: Cell<u64>,
    pub(super) state: AtomicU8,
    /// ATTENTION and NOTIFIED.
    interrupt: AtomicU8,
    /// The thread itself asked to end.
    leaving: AtomicBool,
    /// Core it runs on or ran on last.
    pub cpu: AtomicU8,
    pub cpu_ns: AtomicU64,
    id: AtomicI32,
    stack: AtomicUsize,
    pub(super) sched: UnsafeCell<SchedData>,
    start: UnsafeCell<Start>,
    name: SpinLock<String>,
    user: Option<Box<UserPart>>,
}

// SAFETY: the cells are used by the running thread itself or under the scheduler lock, as noted at each field.
unsafe impl Sync for Thread {}
unsafe impl Send for Thread {}

impl Thread {
    /// Thread for the code that runs on a core from the start. It becomes the idle thread.
    pub(super) const fn boot() -> Thread {
        Thread {
            context: UnsafeCell::new(Context::ZERO),
            irq_depth: Cell::new(0),
            irq_saved: Cell::new(0),
            state: AtomicU8::new(state::RUNNING),
            interrupt: AtomicU8::new(0),
            leaving: AtomicBool::new(false),
            cpu: AtomicU8::new(0),
            cpu_ns: AtomicU64::new(0),
            id: AtomicI32::new(0),
            stack: AtomicUsize::new(0),
            sched: UnsafeCell::new(SchedData {
                class: Class::Idle,
                nice: 0,
                vruntime: 0,
                queued: false,
                on_cpu: true,
                next: null(),
                prev: null(),
                on_timer: false,
                place: 0,
                deadline: u64::MAX,
                rt_budget_ns: 0,
                rt_period_ns: 0,
                rt_used_ns: 0,
                rt_window_start: 0,
                rt_throttled: false,
            }),
            start: UnsafeCell::new(Start::Nothing),
            name: SpinLock::new(String::new()),
            user: None,
        }
    }

    fn new(name: &str, class: Class, start: Start, user: Option<Box<UserPart>>) -> Result<Thread> {
        let stack = if user.is_some() {
            frame::alloc_for_program(STACK_ORDER)
        } else {
            frame::alloc(STACK_ORDER)
        };
        let stack = phys_to_virt(stack.ok_or(Errno::ENOMEM)?);
        // SAFETY: the stack is new memory.
        unsafe { (stack as *mut u64).write(CANARY) };
        let mut t = Thread::boot();
        // The top of the stack stays free for the registers of user mode.
        let top = stack + STACK_SIZE - size_of::<TrapFrame>();
        let context = t.context.get_mut();
        context.regs[11] = thread_start as *const () as u64;
        context.sp = top as u64;
        // It starts inside the scheduler and releases that lock first, which enables interrupts.
        t.irq_depth.set(1);
        t.irq_saved.set(0);
        t.stack.store(stack, Ordering::Relaxed);
        t.start = UnsafeCell::new(start);
        t.user = user;
        t.name = SpinLock::new(String::from(name));
        let s = t.sched.get_mut();
        s.class = class;
        s.on_cpu = false;
        Ok(t)
    }

    pub fn id(&self) -> i32 {
        self.id.load(Ordering::Relaxed)
    }

    pub fn name(&self) -> String {
        self.name.lock().clone()
    }

    pub fn process(&self) -> Option<&Arc<Process>> {
        self.user.as_ref().map(|u| &u.process)
    }

    pub(super) fn user_part(&self) -> Option<&UserPart> {
        self.user.as_deref()
    }

    pub fn is_dead(&self) -> bool {
        self.state.load(Ordering::Acquire) == state::DEAD
    }

    pub fn is_running(&self) -> bool {
        self.state.load(Ordering::Relaxed) == state::RUNNING
    }

    /// Whether an interruptible sleep has to end.
    pub fn interrupt_pending(&self) -> bool {
        self.interrupt.load(Ordering::SeqCst) != 0
    }

    /// Makes the thread look at the state of its process before it goes back to the program.
    /// Ends an interruptible sleep now or the next one that begins.
    pub fn interrupt(&self) {
        self.interrupt.fetch_or(ATTENTION, Ordering::SeqCst);
        super::wake_interruptible(self);
    }

    /// Tells the program about a signal it wants to know: the current or the next blocking call fails with EINTR.
    pub fn notify(&self) {
        self.interrupt.fetch_or(NOTIFIED, Ordering::SeqCst);
        super::wake_interruptible(self);
    }

    pub fn needs_attention(&self) -> bool {
        self.interrupt.load(Ordering::SeqCst) & ATTENTION != 0
    }

    pub fn is_notified(&self) -> bool {
        self.interrupt.load(Ordering::SeqCst) & NOTIFIED != 0
    }

    /// Called by the thread itself, before it looks at the state of its process.
    pub fn clear_attention(&self) {
        self.interrupt.fetch_and(!ATTENTION, Ordering::SeqCst);
    }

    /// Called by the thread itself when it reports a signal to the program.
    pub fn take_notified(&self) -> bool {
        self.interrupt.fetch_and(!NOTIFIED, Ordering::SeqCst) & NOTIFIED != 0
    }

    /// The thread ends before it would go back to the program.
    pub fn leave(&self) {
        self.leaving.store(true, Ordering::Relaxed);
        self.interrupt.fetch_or(ATTENTION, Ordering::SeqCst);
    }

    pub fn is_leaving(&self) -> bool {
        self.leaving.load(Ordering::Relaxed)
    }

    pub(super) fn check_stack(&self) {
        let base = self.stack.load(Ordering::Relaxed);
        // SAFETY: the stack exists as long as the thread.
        if base != 0 && unsafe { (base as *const u64).read_volatile() } != CANARY {
            panic!(
                "kernel stack of thread {} ({}) overflowed",
                self.id(),
                self.name()
            );
        }
    }

    /// Stack memory, for a backtrace.
    pub fn stack_range(&self) -> (usize, usize) {
        match self.stack.load(Ordering::Relaxed) {
            0 => (0, usize::MAX),
            s => (s, s + STACK_SIZE),
        }
    }
}

impl Drop for Thread {
    fn drop(&mut self) {
        let stack = self.stack.load(Ordering::Relaxed);
        if stack != 0 {
            // SAFETY: a thread is dropped after it left its stack for good.
            unsafe { frame::free(virt_to_phys(stack), STACK_ORDER) };
        }
    }
}

const MIN_ID: i32 = 300;
const MAX_ID: i32 = 1 << 22;

struct Registry {
    threads: BTreeMap<i32, Arc<Thread>>,
    reserved: usize,
    /// Pending thread reservations per non-root real user id, sorted by uid.
    reserved_user: Vec<(u32, usize)>,
    /// Sorted list of process and thread ids reserved while creation is in flight.
    reserved_ids: Vec<i32>,
    /// Next candidate id; number 1 belongs to the first program.
    next_id: i32,
}

impl Registry {
    fn unreserve(&mut self, uid: Option<u32>) {
        self.reserved -= 1;
        if let Some(u) = uid
            && u != 0
            && let Ok(i) = self.reserved_user.binary_search_by_key(&u, |&(id, _)| id)
        {
            self.reserved_user[i].1 -= 1;
            if self.reserved_user[i].1 == 0 {
                self.reserved_user.remove(i);
            }
        }
    }
}

/// All threads except the idle ones. This keeps them alive, the scheduler only has plain pointers.
/// Lock order: `THREADS` before `user::table::TABLE`.
static THREADS: SpinLock<Registry> = SpinLock::new(Registry {
    threads: BTreeMap::new(),
    reserved: 0,
    reserved_user: Vec::new(),
    reserved_ids: Vec::new(),
    next_id: 2,
});

/// A process or thread id reserved in `THREADS` until committed or dropped.
pub struct ReservedId {
    id: i32,
    active: bool,
}

impl ReservedId {
    pub fn id(&self) -> i32 {
        self.id
    }
}

impl Drop for ReservedId {
    fn drop(&mut self) {
        if self.active {
            let mut reg = THREADS.lock();
            if let Ok(i) = reg.reserved_ids.binary_search(&self.id) {
                reg.reserved_ids.remove(i);
            }
        }
    }
}

/// A reserved place in the thread table, returned on drop unless [`ThreadSlot::commit`] consumes it.
pub(crate) struct ThreadSlot {
    uid: Option<u32>,
    active: bool,
}

impl ThreadSlot {
    pub(crate) fn reserve(limit: usize) -> Result<ThreadSlot> {
        Self::reserve_for(None, limit)
    }

    pub(crate) fn reserve_for(uid: Option<u32>, limit: usize) -> Result<ThreadSlot> {
        let mut reg = THREADS.lock();
        if reg.threads.len() + reg.reserved >= limit {
            return Err(Errno::EAGAIN);
        }
        if let Some(u) = uid
            && u != 0
        {
            let existing = reg
                .threads
                .values()
                .filter(|t| t.process().is_some_and(|p| p.identity().real_uid == u))
                .count();
            let pos = reg.reserved_user.binary_search_by_key(&u, |&(id, _)| id);
            let pending = pos.map_or(0, |i| reg.reserved_user[i].1);
            if existing + pending >= MAX_USER_THREADS {
                return Err(Errno::EAGAIN);
            }
            match pos {
                Ok(i) => reg.reserved_user[i].1 += 1,
                Err(i) => {
                    reg.reserved_user
                        .try_reserve(1)
                        .map_err(|_| Errno::ENOMEM)?;
                    reg.reserved_user.insert(i, (u, 1));
                }
            }
        }
        reg.reserved += 1;
        Ok(ThreadSlot { uid, active: true })
    }

    fn commit(mut self, t: Thread, mut id: ReservedId) -> Arc<Thread> {
        t.id.store(id.id, Ordering::Relaxed);
        let t = Arc::new(t);
        let mut reg = THREADS.lock();
        self.active = false;
        reg.unreserve(self.uid);
        id.active = false;
        if let Ok(i) = reg.reserved_ids.binary_search(&id.id) {
            reg.reserved_ids.remove(i);
        }
        debug_assert!(!reg.threads.contains_key(&id.id), "duplicate thread id");
        reg.threads.insert(id.id, t.clone());
        t
    }
}

impl Drop for ThreadSlot {
    fn drop(&mut self) {
        if self.active {
            THREADS.lock().unreserve(self.uid);
        }
    }
}

/// Process and thread ids come from the same numbers. Atomically reserves an unused id in `THREADS`.
pub fn reserve_id() -> Result<ReservedId> {
    let mut reg = THREADS.lock();
    let span = (MAX_ID - 2) as usize;
    for _ in 0..span {
        let id = reg.next_id;
        reg.next_id = if id + 1 < MAX_ID { id + 1 } else { MIN_ID };
        if reg.threads.contains_key(&id) {
            continue;
        }
        let Err(pos) = reg.reserved_ids.binary_search(&id) else {
            continue;
        };
        if crate::user::id_in_use(id) {
            continue;
        }
        reg.reserved_ids.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
        reg.reserved_ids.insert(pos, id);
        return Ok(ReservedId { id, active: true });
    }
    Err(Errno::EAGAIN)
}

/// Reserves a specific process or thread id (used for PID 1 at boot).
pub(crate) fn reserve_specific_id(id: i32) -> Result<ReservedId> {
    let mut reg = THREADS.lock();
    if reg.threads.contains_key(&id) || crate::user::id_in_use(id) {
        return Err(Errno::EEXIST);
    }
    let Err(pos) = reg.reserved_ids.binary_search(&id) else {
        return Err(Errno::EEXIST);
    };
    reg.reserved_ids.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
    reg.reserved_ids.insert(pos, id);
    Ok(ReservedId { id, active: true })
}

/// Replaces the next candidate id, returning the previous value (for wraparound tests).
pub(crate) fn swap_next_id(next: i32) -> i32 {
    let mut reg = THREADS.lock();
    core::mem::replace(&mut reg.next_id, next)
}

/// Starts a kernel thread.
pub fn spawn(name: &str, class: Class, f: impl FnOnce() + Send + 'static) -> Result<Arc<Thread>> {
    let slot = ThreadSlot::reserve(CAPACITY - 16)?;
    let id = reserve_id()?;
    let t = Thread::new(name, class, Start::Kernel(Box::new(f)), None)?;
    let t = slot.commit(t, id);
    super::start(&t);
    Ok(t)
}

/// Creates a thread of a program that will begin with these registers. It runs after [`super::start`].
pub fn new_user(
    process: Arc<Process>,
    id: ReservedId,
    name: &str,
    frame: TrapFrame,
    tls: u64,
    nice: i32,
) -> Result<Arc<Thread>> {
    let slot = ThreadSlot::reserve_for(Some(process.identity().real_uid), MAX_THREADS)?;
    let user = Box::new(UserPart {
        process,
        fp: UnsafeCell::new(FpState::ZERO),
        tls: Cell::new(tls),
        fp_cpu: Cell::new(usize::MAX),
    });
    let mut t = Thread::new(name, Class::Fair, Start::User(Box::new(frame)), Some(user))?;
    t.sched.get_mut().nice = nice;
    Ok(slot.commit(t, id))
}

/// Forgets a thread that ended or never started.
pub(super) fn unregister(id: i32) -> Option<Arc<Thread>> {
    THREADS.lock().threads.remove(&id)
}

/// Drops a thread that was created but not started, breaking any Process <-> Thread reference cycle.
pub fn discard(t: Arc<Thread>) {
    let reg = unregister(t.id());
    let proc_ref = t.process().and_then(|p| p.remove_thread(t.id()));
    drop(proc_ref);
    drop(reg);
    drop(t);
}

/// Calls `each` for every thread. `each` must not sleep.
pub fn for_each(mut each: impl FnMut(&Arc<Thread>)) {
    for t in THREADS.lock().threads.values() {
        each(t);
    }
}

/// First Rust code of a new thread, called from switch.s.
#[unsafe(no_mangle)]
extern "C" fn thread_main() -> ! {
    // SAFETY: this is the other side of the switch that started the thread.
    unsafe { super::finish_switch() };
    let me = super::current();
    // SAFETY: only the thread itself takes this, once.
    let start = core::mem::replace(unsafe { &mut *me.start.get() }, Start::Nothing);
    match start {
        Start::Kernel(f) => f(),
        Start::User(frame) => {
            let top = me.stack_range().1 - size_of::<TrapFrame>();
            let frame = *frame;
            // SAFETY: the space at the top of the stack is kept for this, and everything on the
            // stack that needs dropping is gone.
            unsafe {
                (top as *mut TrapFrame).write(frame);
                let f = &mut *(top as *mut TrapFrame);
                crate::arch::trap::leave_to_user(f);
                crate::arch::enter_user(f)
            }
        }
        Start::Nothing => {}
    }
    super::exit_thread()
}
