//! Values that are set up once.

use core::cell::{Cell, UnsafeCell};
use core::fmt;
use core::mem::MaybeUninit;
use core::ops::Deref;
use core::sync::atomic::{AtomicU32, Ordering};

use crate::back;

const NEW: u32 = 0;
const RUNNING: u32 = 1;
/// Running, and someone is asleep waiting for the end.
const WAITED_FOR: u32 = 2;
const DONE: u32 = 3;

/// Runs a piece of code exactly once. See `std::sync::Once`.
#[derive(Debug)]
pub struct Once {
    state: AtomicU32,
}

/// Puts the state back if the code did not finish, which can only happen with a
/// panic that is caught, on the laptop. The next caller tries again.
struct Running<'a> {
    state: &'a AtomicU32,
    end: u32,
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        if self.state.swap(self.end, Ordering::AcqRel) == WAITED_FOR {
            back::futex_wake(self.state, u32::MAX);
        }
    }
}

impl Once {
    /// A `Once` that has not run.
    pub const fn new() -> Self {
        Once {
            state: AtomicU32::new(NEW),
        }
    }

    /// True once a call of [`Once::call_once`] has finished.
    pub fn is_completed(&self) -> bool {
        self.state.load(Ordering::Acquire) == DONE
    }

    /// Run `f` if nothing has run yet. Every caller returns only after the one
    /// run has finished. Calling this from inside `f` deadlocks.
    pub fn call_once(&self, f: impl FnOnce()) {
        if self.is_completed() {
            return;
        }
        loop {
            match self
                .state
                .compare_exchange(NEW, RUNNING, Ordering::Acquire, Ordering::Acquire)
            {
                Ok(_) => {
                    let mut running = Running {
                        state: &self.state,
                        end: NEW,
                    };
                    f();
                    running.end = DONE;
                    return;
                }
                Err(DONE) => return,
                Err(seen) => {
                    if seen == RUNNING
                        && self
                            .state
                            .compare_exchange(
                                RUNNING,
                                WAITED_FOR,
                                Ordering::Relaxed,
                                Ordering::Relaxed,
                            )
                            .is_err()
                    {
                        continue;
                    }
                    back::futex_wait(&self.state, WAITED_FOR, u64::MAX);
                }
            }
        }
    }
}

impl Default for Once {
    fn default() -> Self {
        Once::new()
    }
}

/// A cell that can be written once. See `std::sync::OnceLock`.
pub struct OnceLock<T> {
    once: Once,
    value: UnsafeCell<MaybeUninit<T>>,
}

// SAFETY: the value is written once, before `once` is complete, and only read
// after that.
unsafe impl<T: Send + Sync> Sync for OnceLock<T> {}
// SAFETY: the cell owns the value.
unsafe impl<T: Send> Send for OnceLock<T> {}

impl<T> OnceLock<T> {
    /// An empty cell.
    pub const fn new() -> Self {
        OnceLock {
            once: Once::new(),
            value: UnsafeCell::new(MaybeUninit::uninit()),
        }
    }

    /// The value, if there is one.
    pub fn get(&self) -> Option<&T> {
        // SAFETY: a completed `once` means the value was written, and it does
        // not change while the cell is shared.
        self.once
            .is_completed()
            .then(|| unsafe { (*self.value.get()).assume_init_ref() })
    }

    /// The value, filled by `f` first if the cell is empty.
    pub fn get_or_init(&self, f: impl FnOnce() -> T) -> &T {
        self.once.call_once(|| {
            // SAFETY: only one caller gets here, and nobody reads yet.
            unsafe { (*self.value.get()).write(f()) };
        });
        // SAFETY: `call_once` returns only after the value has been written.
        unsafe { (*self.value.get()).assume_init_ref() }
    }

    /// Fill the empty cell, or give the value back if it is already filled.
    pub fn set(&self, value: T) -> core::result::Result<(), T> {
        let mut value = Some(value);
        self.get_or_init(|| match value.take() {
            Some(v) => v,
            // The closure runs at most once, so the value is still there.
            None => unreachable!("initialiser ran twice"),
        });
        value.map_or(Ok(()), Err)
    }

    /// Empty the cell and return what was in it.
    pub fn take(&mut self) -> Option<T> {
        if !self.once.is_completed() {
            return None;
        }
        self.once = Once::new();
        // SAFETY: the value was written, and resetting `once` first means it
        // will not be read or dropped again.
        Some(unsafe { (*self.value.get()).assume_init_read() })
    }

    /// The value, with the cell used up.
    pub fn into_inner(mut self) -> Option<T> {
        self.take()
    }
}

impl<T> Default for OnceLock<T> {
    fn default() -> Self {
        OnceLock::new()
    }
}

impl<T: fmt::Debug> fmt::Debug for OnceLock<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("OnceLock").field(&self.get()).finish()
    }
}

impl<T> Drop for OnceLock<T> {
    fn drop(&mut self) {
        drop(self.take());
    }
}

/// A value computed at first use. See `std::sync::LazyLock`.
pub struct LazyLock<T, F = fn() -> T> {
    cell: OnceLock<T>,
    init: Cell<Option<F>>,
}

// SAFETY: `init` is only taken inside the one run of the cell's `Once`.
unsafe impl<T: Send + Sync, F: Send> Sync for LazyLock<T, F> {}

impl<T, F: FnOnce() -> T> LazyLock<T, F> {
    /// A value that `init` will produce.
    pub const fn new(init: F) -> Self {
        LazyLock {
            cell: OnceLock::new(),
            init: Cell::new(Some(init)),
        }
    }

    /// Compute the value now if it has not been.
    pub fn force(this: &Self) -> &T {
        this.cell.get_or_init(|| match this.init.take() {
            Some(f) => f(),
            None => panic!("LazyLock initialiser failed earlier"),
        })
    }
}

impl<T, F: FnOnce() -> T> Deref for LazyLock<T, F> {
    type Target = T;
    fn deref(&self) -> &T {
        LazyLock::force(self)
    }
}
