//! The two locks everything else is built from.

use core::cell::Cell;
use core::sync::atomic::{AtomicI32, AtomicU32, Ordering};

use crate::back;

const FREE: u32 = 0;
const HELD: u32 = 1;
/// Held, and someone may be asleep waiting for it.
const CONTENDED: u32 = 2;

/// A lock without data. It does not allocate, so the allocator can use it.
pub(crate) struct RawMutex {
    state: AtomicU32,
}

impl RawMutex {
    pub(crate) const fn new() -> Self {
        RawMutex {
            state: AtomicU32::new(FREE),
        }
    }

    pub(crate) fn try_lock(&self) -> bool {
        self.state
            .compare_exchange(FREE, HELD, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
    }

    pub(crate) fn lock(&self) {
        if !self.try_lock() {
            self.lock_contended();
        }
    }

    #[cold]
    fn lock_contended(&self) {
        // Short critical sections are the common case, so look a few times
        // before asking the kernel to put us to sleep.
        for _ in 0..40 {
            if self.state.load(Ordering::Relaxed) == FREE && self.try_lock() {
                return;
            }
            core::hint::spin_loop();
        }
        // Taking it as CONTENDED may cause one wake-up too many later, but
        // never one too few.
        while self.state.swap(CONTENDED, Ordering::Acquire) != FREE {
            back::futex_wait(&self.state, CONTENDED, u64::MAX);
        }
    }

    /// # Safety
    /// The caller holds the lock.
    pub(crate) unsafe fn unlock(&self) {
        if self.state.swap(FREE, Ordering::Release) == CONTENDED {
            back::futex_wake(&self.state, 1);
        }
    }
}

/// A lock that the holding thread may take again. Standard output needs this:
/// `println!` inside a `Display` that is being printed, or while the caller
/// holds `stdout().lock()`, must not deadlock.
///
/// It only gives shared access, the data brings its own interior mutability.
pub(crate) struct ReentrantMutex<T> {
    lock: RawMutex,
    owner: AtomicI32,
    depth: Cell<u32>,
    value: T,
}

// SAFETY: `depth` is only touched by the thread that holds `lock`, and `value`
// is only reachable through a guard of that thread.
unsafe impl<T: Send> Sync for ReentrantMutex<T> {}

pub(crate) struct ReentrantGuard<'a, T> {
    mutex: &'a ReentrantMutex<T>,
    // The guard must be dropped by the thread that made it.
    _not_send: core::marker::PhantomData<*const ()>,
}

impl<T> ReentrantMutex<T> {
    pub(crate) const fn new(value: T) -> Self {
        ReentrantMutex {
            lock: RawMutex::new(),
            owner: AtomicI32::new(0),
            depth: Cell::new(0),
            value,
        }
    }

    pub(crate) fn lock(&self) -> ReentrantGuard<'_, T> {
        let me = back::gettid();
        // Only this thread can have stored its own number, so a relaxed load
        // is enough to recognise it.
        if self.owner.load(Ordering::Relaxed) != me {
            self.lock.lock();
            self.owner.store(me, Ordering::Relaxed);
        }
        self.enter()
    }

    pub(crate) fn try_lock(&self) -> Option<ReentrantGuard<'_, T>> {
        let me = back::gettid();
        if self.owner.load(Ordering::Relaxed) != me {
            if !self.lock.try_lock() {
                return None;
            }
            self.owner.store(me, Ordering::Relaxed);
        }
        Some(self.enter())
    }

    fn enter(&self) -> ReentrantGuard<'_, T> {
        self.depth.set(self.depth.get() + 1);
        ReentrantGuard {
            mutex: self,
            _not_send: core::marker::PhantomData,
        }
    }
}

impl<T> core::ops::Deref for ReentrantGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.mutex.value
    }
}

impl<T> Drop for ReentrantGuard<'_, T> {
    fn drop(&mut self) {
        let depth = self.mutex.depth.get() - 1;
        self.mutex.depth.set(depth);
        if depth == 0 {
            self.mutex.owner.store(0, Ordering::Relaxed);
            // SAFETY: this thread took the lock when the depth was zero.
            unsafe { self.mutex.lock.unlock() };
        }
    }
}
