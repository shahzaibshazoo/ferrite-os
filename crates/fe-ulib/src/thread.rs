//! Threads. See `std::thread`.
//!
//! On Ferrite a panic in any thread ends the whole program, so `join` only
//! returns `Err` on the laptop. There are no thread local variables.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::sync::Arc;
use core::any::Any;
use core::cell::UnsafeCell;
use core::fmt;
use core::sync::atomic::{AtomicU32, Ordering};
use core::time::Duration;

use crate::time::Instant;
use crate::{Result, back};

/// What [`JoinHandle::join`] returns, as in `std`.
pub type ThreadResult<T> = core::result::Result<T, Box<dyn Any + Send + 'static>>;

/// The stack of a thread unless the [`Builder`] says otherwise. Only the pages
/// that are used take memory.
pub const DEFAULT_STACK_SIZE: usize = 2 * 1024 * 1024;

/// Shared between a thread and its handle.
struct Packet<T> {
    finished: AtomicU32,
    result: UnsafeCell<Option<ThreadResult<T>>>,
}

// SAFETY: the thread writes the result before it sets `finished`, and the
// handle reads it only after seeing `finished`.
unsafe impl<T: Send> Sync for Packet<T> {}
// SAFETY: as above.
unsafe impl<T: Send> Send for Packet<T> {}

/// A started thread. Dropping the handle lets the thread run on by itself.
pub struct JoinHandle<T> {
    packet: Arc<Packet<T>>,
}

impl<T> JoinHandle<T> {
    /// True once the thread's function has returned.
    pub fn is_finished(&self) -> bool {
        self.packet.finished.load(Ordering::Acquire) != 0
    }

    /// Wait for the thread and take what its function returned.
    pub fn join(self) -> ThreadResult<T> {
        while !self.is_finished() {
            back::futex_wait(&self.packet.finished, 0, u64::MAX);
        }
        // SAFETY: the thread is done with the result, see `Packet`, and `self`
        // is used up, so nothing reads it a second time.
        let result = unsafe { (*self.packet.result.get()).take() };
        result.unwrap_or_else(|| Err(Box::new("the thread left no result")))
    }
}

impl<T> fmt::Debug for JoinHandle<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JoinHandle")
    }
}

/// Settings for a thread that is about to start.
#[derive(Debug, Default)]
pub struct Builder {
    name: Option<String>,
    stack_size: Option<usize>,
}

impl Builder {
    /// The default settings.
    pub fn new() -> Builder {
        Builder::default()
    }

    /// A name for debuggers. Ferrite has no names for threads and ignores it.
    pub fn name(mut self, name: String) -> Builder {
        self.name = Some(name);
        self
    }

    /// The size of the stack in bytes.
    pub fn stack_size(mut self, size: usize) -> Builder {
        self.stack_size = Some(size);
        self
    }

    /// Start a thread that runs `f`.
    pub fn spawn<F, T>(self, f: F) -> Result<JoinHandle<T>>
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        let packet = Arc::new(Packet {
            finished: AtomicU32::new(0),
            result: UnsafeCell::new(None),
        });
        let theirs = packet.clone();
        let main = Box::new(move || {
            #[cfg(not(target_os = "none"))]
            let result = std::panic::catch_unwind(core::panic::AssertUnwindSafe(f));
            #[cfg(target_os = "none")]
            let result = Ok(f());
            // SAFETY: only this thread touches the result until `finished`.
            unsafe { *theirs.result.get() = Some(result) };
            theirs.finished.store(1, Ordering::Release);
            back::futex_wake(&theirs.finished, u32::MAX);
        });
        back::spawn_thread(
            main,
            self.stack_size.unwrap_or(DEFAULT_STACK_SIZE),
            self.name.as_deref(),
        )?;
        Ok(JoinHandle { packet })
    }
}

/// Start a thread that runs `f`.
///
/// # Panics
/// If the system cannot create a thread, as in `std`. Use [`Builder::spawn`]
/// to handle that.
pub fn spawn<F, T>(f: F) -> JoinHandle<T>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    match Builder::new().spawn(f) {
        Ok(handle) => handle,
        Err(e) => panic!("cannot create a thread: {e}"),
    }
}

/// Sleep for at least this long, however many signals arrive.
pub fn sleep(duration: Duration) {
    let start = Instant::now();
    let mut left = duration;
    while !left.is_zero() {
        // An interrupted sleep goes on with what is left of it.
        let _ = back::sleep_ns(u64::try_from(left.as_nanos()).unwrap_or(u64::MAX - 1));
        left = duration.saturating_sub(start.elapsed());
    }
}

/// Sleep, but return `EINTR` as soon as a signal set to notify arrives.
pub fn sleep_interruptible(duration: Duration) -> Result<()> {
    back::sleep_ns(u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX - 1))
}

/// Let other threads run.
pub fn yield_now() {
    back::yield_now();
}

/// The number of processor cores that threads can use.
pub fn available_parallelism() -> usize {
    back::parallelism()
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;

    #[test]
    fn join_returns_the_value() {
        let threads: Vec<_> = (0..50u64).map(|i| spawn(move || i * i)).collect();
        let sum: u64 = threads.into_iter().map(|t| t.join().unwrap()).sum();
        assert_eq!(sum, (0..50).map(|i| i * i).sum());
    }

    #[test]
    fn detached_threads_run_on() {
        let flag = Arc::new(AtomicU32::new(0));
        let theirs = flag.clone();
        drop(spawn(move || theirs.store(1, Ordering::SeqCst)));
        let start = Instant::now();
        while flag.load(Ordering::SeqCst) == 0 {
            assert!(start.elapsed() < Duration::from_secs(5));
            yield_now();
        }
    }

    #[test]
    fn a_panic_reaches_join_on_the_laptop() {
        let t = spawn(|| panic!("expected in this test"));
        assert!(t.join().is_err());
    }

    #[test]
    fn builder_sets_stack_and_name() {
        let t = Builder::new()
            .name("deep".into())
            .stack_size(16 * 1024 * 1024)
            .spawn(|| {
                let big = core::hint::black_box([1u8; 4 * 1024 * 1024]);
                (
                    big.iter().map(|&b| usize::from(b)).sum::<usize>(),
                    std::thread::current().name().map(String::from),
                )
            })
            .unwrap();
        assert_eq!(t.join().unwrap(), (4 * 1024 * 1024, Some("deep".into())));
    }

    #[test]
    fn sleep_lasts_long_enough() {
        let start = Instant::now();
        sleep(Duration::from_millis(15));
        assert!(start.elapsed() >= Duration::from_millis(15));
    }
}
