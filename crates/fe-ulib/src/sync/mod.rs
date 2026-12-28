//! Synchronisation between threads, built on the futex.
//!
//! The types follow `std::sync`. A panic ends the whole program on Ferrite, so
//! there is no poisoning: the `Result`s that `std` code expects are always `Ok`.

mod condvar;
mod futex;
pub mod mpsc;
mod mutex;
mod once;
mod rwlock;

use core::fmt;

pub use alloc::sync::{Arc, Weak};
pub use core::sync::atomic;

pub use condvar::{Condvar, WaitTimeoutResult};
pub(crate) use futex::{RawMutex, ReentrantGuard, ReentrantMutex};
pub use mutex::{Mutex, MutexGuard};
pub use once::{LazyLock, Once, OnceLock};
pub use rwlock::{RwLock, RwLockReadGuard, RwLockWriteGuard};

/// The error of a lock that a panicking thread left behind. It never happens
/// here and exists so that code written for `std` compiles.
pub struct PoisonError<T> {
    value: T,
}

impl<T> PoisonError<T> {
    /// Use the guard or value anyway.
    pub fn into_inner(self) -> T {
        self.value
    }
}

impl<T> fmt::Debug for PoisonError<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PoisonError")
    }
}

impl<T> fmt::Display for PoisonError<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("lock was poisoned by a panic")
    }
}

impl<T> core::error::Error for PoisonError<T> {}

/// What locking returns.
pub type LockResult<T> = core::result::Result<T, PoisonError<T>>;

/// Why `try_lock` did not get the lock.
pub enum TryLockError<T> {
    /// Never happens, see [`PoisonError`].
    Poisoned(PoisonError<T>),
    /// Someone else holds it.
    WouldBlock,
}

impl<T> fmt::Debug for TryLockError<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TryLockError::Poisoned(_) => f.write_str("Poisoned"),
            TryLockError::WouldBlock => f.write_str("WouldBlock"),
        }
    }
}

impl<T> fmt::Display for TryLockError<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TryLockError::Poisoned(_) => f.write_str("lock was poisoned by a panic"),
            TryLockError::WouldBlock => f.write_str("lock is held elsewhere"),
        }
    }
}

impl<T> core::error::Error for TryLockError<T> {}

/// What `try_lock` returns.
pub type TryLockResult<T> = core::result::Result<T, TryLockError<T>>;

#[cfg(test)]
mod tests;
