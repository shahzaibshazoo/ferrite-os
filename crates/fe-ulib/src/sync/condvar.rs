use core::sync::atomic::{AtomicU32, Ordering};
use core::time::Duration;

use super::{LockResult, MutexGuard};
use crate::back;
use crate::time::Instant;

/// Lets threads sleep until another thread says that something changed. See
/// `std::sync::Condvar`. As there, a wait may end for no reason, so check the
/// condition in a loop or use [`Condvar::wait_while`].
#[derive(Debug, Default)]
pub struct Condvar {
    /// Counts notifications. A waiter sleeps only while the count it saw under
    /// the mutex is still current, so no notification is lost in between.
    count: AtomicU32,
}

/// Says why a timed wait ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WaitTimeoutResult(bool);

impl WaitTimeoutResult {
    /// True if the time ran out.
    pub fn timed_out(&self) -> bool {
        self.0
    }
}

impl Condvar {
    /// A condition variable with no waiters.
    pub const fn new() -> Self {
        Condvar {
            count: AtomicU32::new(0),
        }
    }

    fn sleep<T: ?Sized>(&self, guard: &mut MutexGuard<'_, T>, timeout_ns: u64) {
        let seen = self.count.load(Ordering::Relaxed);
        // SAFETY: the guard is not touched until it is locked again, two lines
        // further down.
        unsafe { guard.unlock_for_wait() };
        back::futex_wait(&self.count, seen, timeout_ns);
        guard.relock();
    }

    /// Release the lock, sleep until notified and take the lock again.
    pub fn wait<'a, T: ?Sized>(
        &self,
        mut guard: MutexGuard<'a, T>,
    ) -> LockResult<MutexGuard<'a, T>> {
        self.sleep(&mut guard, u64::MAX);
        Ok(guard)
    }

    /// Wait as long as `condition` returns true.
    pub fn wait_while<'a, T: ?Sized>(
        &self,
        mut guard: MutexGuard<'a, T>,
        mut condition: impl FnMut(&mut T) -> bool,
    ) -> LockResult<MutexGuard<'a, T>> {
        while condition(&mut *guard) {
            self.sleep(&mut guard, u64::MAX);
        }
        Ok(guard)
    }

    /// Like [`Condvar::wait`], but give up after `timeout`.
    pub fn wait_timeout<'a, T: ?Sized>(
        &self,
        mut guard: MutexGuard<'a, T>,
        timeout: Duration,
    ) -> LockResult<(MutexGuard<'a, T>, WaitTimeoutResult)> {
        let start = Instant::now();
        self.sleep(&mut guard, nanos(timeout));
        let timed_out = start.elapsed() >= timeout;
        Ok((guard, WaitTimeoutResult(timed_out)))
    }

    /// Wait as long as `condition` returns true, but not longer than `timeout`
    /// in total.
    pub fn wait_timeout_while<'a, T: ?Sized>(
        &self,
        mut guard: MutexGuard<'a, T>,
        timeout: Duration,
        mut condition: impl FnMut(&mut T) -> bool,
    ) -> LockResult<(MutexGuard<'a, T>, WaitTimeoutResult)> {
        let start = Instant::now();
        while condition(&mut *guard) {
            let Some(left) = timeout
                .checked_sub(start.elapsed())
                .filter(|d| !d.is_zero())
            else {
                return Ok((guard, WaitTimeoutResult(true)));
            };
            self.sleep(&mut guard, nanos(left));
        }
        Ok((guard, WaitTimeoutResult(false)))
    }

    /// Wake one waiter.
    pub fn notify_one(&self) {
        self.count.fetch_add(1, Ordering::Relaxed);
        back::futex_wake(&self.count, 1);
    }

    /// Wake all waiters.
    pub fn notify_all(&self) {
        self.count.fetch_add(1, Ordering::Relaxed);
        back::futex_wake(&self.count, u32::MAX);
    }
}

/// A duration as a kernel timeout. `u64::MAX` means for ever, so very long
/// durations stop just short of it.
fn nanos(d: Duration) -> u64 {
    u64::try_from(d.as_nanos()).map_or(u64::MAX - 1, |n| n.min(u64::MAX - 1))
}
