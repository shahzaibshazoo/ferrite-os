//! Locks and waiting.
//!
//! Order of locks: a sleeping lock may be held while taking a spin lock, never the other way
//! round. The list of a wait queue is locked before the scheduler. Nothing is locked inside the
//! scheduler lock except the heap.

mod sleep;
mod spin;
mod wait;

pub use sleep::RawSleep;
pub use spin::RawSpin;
pub use wait::{KeyedQueues, PollSet, Sleep, WaitQueue};

/// Masks interrupts while held. For short sections and for data that interrupt handlers use.
pub type SpinLock<T> = lock_api::Mutex<RawSpin, T>;
pub type SpinGuard<'a, T> = lock_api::MutexGuard<'a, RawSpin, T>;
/// Lets the thread sleep while it waits. For longer sections, for example around disk access.
pub type SleepLock<T> = lock_api::Mutex<RawSleep, T>;

/// A value that is set once during boot.
pub struct Once<T> {
    value: core::cell::UnsafeCell<Option<T>>,
    ready: core::sync::atomic::AtomicBool,
    lock: SpinLock<()>,
}

// SAFETY: the value is written once under the lock and only read after `ready` is set.
unsafe impl<T: Send + Sync> Sync for Once<T> {}

impl<T> Once<T> {
    pub const fn new() -> Once<T> {
        Once {
            value: core::cell::UnsafeCell::new(None),
            ready: core::sync::atomic::AtomicBool::new(false),
            lock: SpinLock::new(()),
        }
    }

    /// Returns false when the value was set before.
    pub fn set(&self, value: T) -> bool {
        let _guard = self.lock.lock();
        if self.ready.load(core::sync::atomic::Ordering::Relaxed) {
            return false;
        }
        // SAFETY: nobody reads before `ready`, and the lock keeps other writers out.
        unsafe { *self.value.get() = Some(value) };
        self.ready
            .store(true, core::sync::atomic::Ordering::Release);
        true
    }

    pub fn get(&self) -> Option<&T> {
        if self.ready.load(core::sync::atomic::Ordering::Acquire) {
            // SAFETY: the value does not change any more.
            unsafe { (*self.value.get()).as_ref() }
        } else {
            None
        }
    }
}
