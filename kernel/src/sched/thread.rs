//! Threads.

use super::{List, STACK_ORDER, STACK_SIZE};
use crate::arch::trap::TrapFrame;
use crate::arch::{Context, FpState, thread_start};
use crate::mm::{frame, phys_to_virt, virt_to_phys};
use crate::sync::SpinLock;
use crate::user::Process;
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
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
const MAX_THREADS: usize = 4096;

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
    pub timer_next: *const Thread,
    pub timer_prev: *const Thread,
    pub deadline: u64,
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
                timer_next: null(),
                timer_prev: null(),
                deadline: u64::MAX,
            }),
            start: UnsafeCell::new(Start::Nothing),
            name: SpinLock::new(String::new()),
            user: None,
        }
    }

    fn new(name: &str, class: Class, start: Start, user: Option<Box<UserPart>>) -> Result<Thread> {
        let stack = phys_to_virt(frame::alloc(STACK_ORDER).ok_or(Errno::ENOMEM)?);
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
            panic!("kernel stack of thread {} ({}) overflowed", self.id(), self.name());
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

/// All threads except the idle ones. This keeps them alive, the scheduler only has plain pointers.
static THREADS: SpinLock<BTreeMap<i32, Arc<Thread>>> = SpinLock::new(BTreeMap::new());
/// Number 1 belongs to the first program.
static NEXT_ID: AtomicI32 = AtomicI32::new(2);

/// Process and thread ids come from the same numbers. Skips those in use.
pub fn new_id() -> i32 {
    loop {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        if id >= 1 << 22 {
            NEXT_ID.store(300, Ordering::Relaxed);
            continue;
        }
        if !THREADS.lock().contains_key(&id) && !crate::user::id_in_use(id) {
            return id;
        }
    }
}

fn register(t: Thread, id: i32) -> Arc<Thread> {
    t.id.store(id, Ordering::Relaxed);
    let t = Arc::new(t);
    THREADS.lock().insert(id, t.clone());
    t
}

/// Starts a kernel thread.
pub fn spawn(name: &str, class: Class, f: impl FnOnce() + Send + 'static) -> Result<Arc<Thread>> {
    let t = Thread::new(name, class, Start::Kernel(Box::new(f)), None)?;
    let t = register(t, new_id());
    super::start(&t);
    Ok(t)
}

/// Creates a thread of a program that will begin with these registers. It runs after [`super::start`].
pub fn new_user(
    process: Arc<Process>,
    id: i32,
    name: &str,
    frame: TrapFrame,
    tls: u64,
    nice: i32,
) -> Result<Arc<Thread>> {
    if THREADS.lock().len() >= MAX_THREADS {
        return Err(Errno::EAGAIN);
    }
    let user = Box::new(UserPart {
        process,
        fp: UnsafeCell::new(FpState::ZERO),
        tls: Cell::new(tls),
        fp_cpu: Cell::new(usize::MAX),
    });
    let mut t = Thread::new(name, Class::Fair, Start::User(Box::new(frame)), Some(user))?;
    t.sched.get_mut().nice = nice;
    Ok(register(t, id))
}

/// Forgets a thread that ended or never started.
pub(super) fn unregister(id: i32) -> Option<Arc<Thread>> {
    THREADS.lock().remove(&id)
}

/// Drops a thread that was created but not started.
pub fn discard(t: Arc<Thread>) {
    unregister(t.id());
}

/// Calls `each` for every thread. `each` must not sleep.
pub fn for_each(mut each: impl FnMut(&Arc<Thread>)) {
    for t in THREADS.lock().values() {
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

/// Intrusive list of threads for the run queues.
impl List {
    pub(super) const fn new() -> List {
        List {
            head: null(),
            tail: null(),
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.head.is_null()
    }

    /// # Safety
    /// Scheduler lock held, thread alive and in no list.
    pub(super) unsafe fn push(&mut self, t: *const Thread) {
        // SAFETY: as promised, and listed threads are alive.
        unsafe {
            let d = &mut *(*t).sched.get();
            d.prev = self.tail;
            d.next = null();
            if self.tail.is_null() {
                self.head = t;
            } else {
                (*(*self.tail).sched.get()).next = t;
            }
        }
        self.tail = t;
    }

    /// # Safety
    /// Scheduler lock held, thread in this list.
    pub(super) unsafe fn remove(&mut self, t: *const Thread) {
        // SAFETY: as in `push`.
        unsafe {
            let (prev, next) = {
                let d = &*(*t).sched.get();
                (d.prev, d.next)
            };
            if prev.is_null() {
                self.head = next;
            } else {
                (*(*prev).sched.get()).next = next;
            }
            if next.is_null() {
                self.tail = prev;
            } else {
                (*(*next).sched.get()).prev = prev;
            }
        }
    }
}
