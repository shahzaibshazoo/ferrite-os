//! Queues of sleeping threads.
//!
//! A waiter puts itself in the queue first and checks its condition afterwards. Whoever makes the
//! condition true changes the data first and wakes the queue afterwards. So no wake-up is lost.

use super::SpinLock;
use crate::arch::timer::now_ns;
use crate::sched::{self, Thread};
use alloc::vec::Vec;
use core::marker::PhantomPinned;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicUsize, Ordering, fence};
use fe_abi::{Errno, Result};

/// How to sleep.
#[derive(Clone, Copy, Debug)]
pub struct Sleep {
    /// Value of `now_ns` at which to give up, `u64::MAX` for never.
    pub deadline: u64,
    /// Signals end the wait with EINTR.
    pub interruptible: bool,
}

impl Sleep {
    /// Only for waits that are certain to end, such as those for a disk.
    pub const FOREVER: Sleep = Sleep {
        deadline: u64::MAX,
        interruptible: false,
    };
    /// Until a signal arrives.
    pub const INTERRUPTIBLE: Sleep = Sleep {
        deadline: u64::MAX,
        interruptible: true,
    };

    /// Do not wait at all, for descriptors that are set to NONBLOCK.
    pub const NOT: Sleep = Sleep {
        deadline: 0,
        interruptible: false,
    };

    pub fn until(deadline: u64) -> Sleep {
        Sleep {
            deadline,
            interruptible: false,
        }
    }

    /// Timeout from a system call, `u64::MAX` means none.
    pub fn for_user(timeout_ns: u64) -> Sleep {
        Sleep {
            deadline: now_ns().saturating_add(timeout_ns),
            interruptible: true,
        }
    }
}

struct Waiter {
    prev: *mut Waiter,
    next: *mut Waiter,
    thread: *const Thread,
    queued: bool,
    _pin: PhantomPinned,
}

impl Waiter {
    fn new(thread: &Thread) -> Waiter {
        Waiter {
            prev: null_mut(),
            next: null_mut(),
            thread,
            queued: false,
            _pin: PhantomPinned,
        }
    }
}

struct List {
    head: *mut Waiter,
    tail: *mut Waiter,
}

// SAFETY: the pointers are only followed under the lock of the queue.
unsafe impl Send for List {}

impl List {
    /// # Safety
    /// The waiter stays in place until it is removed, and is in no list.
    unsafe fn push(&mut self, w: *mut Waiter) {
        // SAFETY: the waiter is valid, and so is the tail, because waiters leave the list before they go away.
        unsafe {
            (*w).prev = self.tail;
            (*w).next = null_mut();
            (*w).queued = true;
            if self.tail.is_null() {
                self.head = w;
            } else {
                (*self.tail).next = w;
            }
        }
        self.tail = w;
    }

    /// # Safety
    /// The waiter is in this list.
    unsafe fn remove(&mut self, w: *mut Waiter) {
        // SAFETY: neighbours in the list are valid.
        unsafe {
            let (prev, next) = ((*w).prev, (*w).next);
            if prev.is_null() {
                self.head = next;
            } else {
                (*prev).next = next;
            }
            if next.is_null() {
                self.tail = prev;
            } else {
                (*next).prev = prev;
            }
            (*w).queued = false;
        }
    }
}

pub struct WaitQueue {
    list: SpinLock<List>,
    /// Number of waiters, so that waking an empty queue costs next to nothing.
    count: AtomicUsize,
}

impl Default for WaitQueue {
    fn default() -> WaitQueue {
        WaitQueue::new()
    }
}

impl WaitQueue {
    pub const fn new() -> WaitQueue {
        WaitQueue {
            list: SpinLock::new(List {
                head: null_mut(),
                tail: null_mut(),
            }),
            count: AtomicUsize::new(0),
        }
    }

    /// # Safety
    /// The waiter stays in place until `remove`.
    unsafe fn add(&self, w: *mut Waiter) {
        let mut l = self.list.lock();
        // SAFETY: `queued` only changes under the lock.
        unsafe {
            if !(*w).queued {
                l.push(w);
                self.count.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    /// Returns false when somebody has woken the waiter, which takes it off the list.
    ///
    /// # Safety
    /// The waiter was given to `add` of this queue.
    unsafe fn remove(&self, w: *mut Waiter) -> bool {
        let mut l = self.list.lock();
        // SAFETY: as in `add`.
        unsafe {
            let queued = (*w).queued;
            if queued {
                l.remove(w);
                self.count.fetch_sub(1, Ordering::SeqCst);
            }
            queued
        }
    }

    /// Sleeps until `ready` returns true. Errors are ETIMEDOUT and, when interruptible, EINTR.
    /// `ready` runs several times and must not sleep itself, spin locks are fine.
    pub fn wait_until(&self, how: Sleep, mut ready: impl FnMut() -> bool) -> Result<()> {
        if ready() {
            return Ok(());
        }
        let me = sched::current();
        let mut waiter = Waiter::new(me);
        let w = &raw mut waiter;
        let result = loop {
            sched::prepare_to_sleep(how.interruptible);
            // SAFETY: `waiter` lives until the end of this function and is removed before.
            unsafe { self.add(w) };
            fence(Ordering::SeqCst);
            if ready() {
                break Ok(());
            }
            if how.interruptible && me.interrupt_pending() {
                break Err(Errno::EINTR);
            }
            if now_ns() >= how.deadline {
                break Err(Errno::ETIMEDOUT);
            }
            sched::sleep(how.deadline);
        };
        sched::stay_awake();
        // SAFETY: added above.
        let was_queued = unsafe { self.remove(w) };
        if result.is_err() && !was_queued {
            // This thread was chosen by `wake_one` but gives up, so the next one gets its chance.
            self.wake_one();
        }
        result
    }

    /// Sleeps until `ready` returns a value.
    pub fn wait_for<T>(&self, how: Sleep, mut ready: impl FnMut() -> Option<T>) -> Result<T> {
        let mut value = None;
        self.wait_until(how, || {
            value = ready();
            value.is_some()
        })?;
        value.ok_or(Errno::EIO)
    }

    /// Like [`WaitQueue::wait_for`] with the error that `read` and `write` give when time is up: EAGAIN.
    pub fn wait_io<T>(&self, how: Sleep, ready: impl FnMut() -> Option<T>) -> Result<T> {
        self.wait_for(how, ready).map_err(|e| match e {
            Errno::ETIMEDOUT => Errno::EAGAIN,
            e => e,
        })
    }

    pub fn wake_one(&self) {
        fence(Ordering::SeqCst);
        if self.count.load(Ordering::SeqCst) == 0 {
            return;
        }
        let mut l = self.list.lock();
        let w = l.head;
        if !w.is_null() {
            // SAFETY: listed waiters are valid while the lock is held, and so is their thread.
            unsafe {
                l.remove(w);
                self.count.fetch_sub(1, Ordering::SeqCst);
                sched::wake(&*(*w).thread);
            }
        }
    }

    pub fn wake_all(&self) {
        fence(Ordering::SeqCst);
        if self.count.load(Ordering::SeqCst) == 0 {
            return;
        }
        let mut l = self.list.lock();
        while !l.head.is_null() {
            let w = l.head;
            // SAFETY: as in `wake_one`.
            unsafe {
                l.remove(w);
                self.count.fetch_sub(1, Ordering::SeqCst);
                sched::wake(&*(*w).thread);
            }
        }
    }
}

/// Waits on several queues at once, for `poll`.
///
/// The backing buffer of `entries` is never grown or reallocated after construction so every
/// embedded `Waiter` keeps a stable address until `Drop` removes it from its queue.
pub struct PollSet<'a> {
    entries: Vec<(&'a WaitQueue, Waiter)>,
}

impl<'a> PollSet<'a> {
    pub fn try_new(queues: impl Iterator<Item = &'a WaitQueue>) -> Result<PollSet<'a>> {
        let mut unique: Vec<&'a WaitQueue> = Vec::new();
        for q in queues {
            let addr = q as *const WaitQueue as usize;
            if let Err(pos) =
                unique.binary_search_by_key(&addr, |&u| u as *const WaitQueue as usize)
            {
                unique.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
                unique.insert(pos, q);
            }
        }
        let me = sched::current();
        let mut entries = Vec::new();
        entries
            .try_reserve_exact(unique.len())
            .map_err(|_| Errno::ENOMEM)?;
        for q in unique {
            entries.push((q, Waiter::new(me)));
        }
        Ok(PollSet { entries })
    }

    pub fn new(queues: impl Iterator<Item = &'a WaitQueue>) -> PollSet<'a> {
        Self::try_new(queues).expect("out of memory in PollSet::new")
    }

    /// Number of deduplicated wait queues registered in this set.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Like [`WaitQueue::wait_until`], woken by any of the queues.
    pub fn wait_until(&mut self, how: Sleep, mut ready: impl FnMut() -> bool) -> Result<()> {
        if ready() {
            return Ok(());
        }
        let me = sched::current();
        let result = loop {
            sched::prepare_to_sleep(how.interruptible);
            for (q, w) in &mut self.entries {
                // SAFETY: `entries` is never reallocated after construction and `Drop` removes every waiter.
                unsafe { q.add(&raw mut *w) };
            }
            fence(Ordering::SeqCst);
            if ready() {
                break Ok(());
            }
            if how.interruptible && me.interrupt_pending() {
                break Err(Errno::EINTR);
            }
            if now_ns() >= how.deadline {
                break Err(Errno::ETIMEDOUT);
            }
            sched::sleep(how.deadline);
        };
        sched::stay_awake();
        for (q, w) in &mut self.entries {
            // SAFETY: added above.
            if !unsafe { q.remove(&raw mut *w) } {
                // The wake-up may have been meant for one thread only. Others check for themselves.
                q.wake_one();
            }
        }
        result
    }
}

impl Drop for PollSet<'_> {
    fn drop(&mut self) {
        for (q, w) in &mut self.entries {
            // SAFETY: removing a waiter that is not queued does nothing.
            unsafe { q.remove(&raw mut *w) };
        }
    }
}

/// Queues found by number, for drivers and futexes. Different keys may share a queue, so
/// waiters can wake up without reason and check again.
pub struct KeyedQueues {
    queues: [WaitQueue; 64],
}

impl KeyedQueues {
    pub const fn new() -> KeyedQueues {
        KeyedQueues {
            queues: [const { WaitQueue::new() }; 64],
        }
    }

    pub fn get(&self, key: usize) -> &WaitQueue {
        let hash = (key as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 58;
        &self.queues[hash as usize]
    }
}
