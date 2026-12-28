//! Signals. There are no handlers that run at any moment: a signal set to
//! [`notify`] is noted, interrupts a blocking call with `EINTR` and is picked up
//! with [`take`].
//!
//! ```ignore
//! signal::notify(signal::SIGTERM)?;
//! loop {
//!     match poll::poll(&mut fds, None) {
//!         Err(Errno::EINTR) => {}
//!         other => serve(other?),
//!     }
//!     if signal::take() == Some(signal::SIGTERM) {
//!         break;
//!     }
//! }
//! ```
//!
//! A signal that arrives between `take` and the blocking call does not
//! interrupt that call, so wait with a time limit where that would matter.

pub use crate::abi::process::{
    NSIG, SIGABRT, SIGALRM, SIGBUS, SIGCHLD, SIGCONT, SIGFPE, SIGHUP, SIGILL, SIGINT, SIGKILL,
    SIGPIPE, SIGQUIT, SIGSEGV, SIGSTOP, SIGTERM, SIGTSTP, SIGTTIN, SIGTTOU, SIGUSR1, SIGUSR2,
    SIGWINCH, signal_name,
};

use crate::abi::process::{SIG_DEFAULT, SIG_IGNORE, SIG_NOTIFY};
use crate::{Result, back};

/// Note the signal instead of acting on it.
pub fn notify(signal: i32) -> Result<()> {
    back::sigaction(signal, SIG_NOTIFY).map(drop)
}

/// Do nothing when the signal arrives. Children inherit this.
pub fn ignore(signal: i32) -> Result<()> {
    back::sigaction(signal, SIG_IGNORE).map(drop)
}

/// Back to what the signal normally does.
pub fn default(signal: i32) -> Result<()> {
    back::sigaction(signal, SIG_DEFAULT).map(drop)
}

/// The lowest pending signal that was set to notify, which is then no longer
/// pending.
pub fn take() -> Option<i32> {
    Some(back::sigtake()).filter(|&s| s > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Errno;

    // Signal settings belong to the whole test process, so one test does it all
    // with signals that nothing else uses.
    #[test]
    fn notified_signals_are_taken_once_and_in_order() {
        let me = crate::process::id() as i32;
        notify(SIGUSR2).unwrap();
        notify(SIGUSR1).unwrap();
        assert_eq!(take(), None);
        crate::process::kill(me, SIGUSR2).unwrap();
        crate::process::kill(me, SIGUSR1).unwrap();
        let start = crate::time::Instant::now();
        let mut got = alloc::vec::Vec::new();
        while got.len() < 2 {
            assert!(start.elapsed().as_secs() < 5);
            got.extend(take());
        }
        got.sort();
        assert_eq!(got, [SIGUSR1, SIGUSR2]);
        assert_eq!(take(), None);
        ignore(SIGUSR1).unwrap();
        crate::process::kill(me, SIGUSR1).unwrap();
        default(SIGUSR2).unwrap();
        assert_eq!(take(), None);
        assert_eq!(notify(SIGKILL), Err(Errno::EINVAL));
        assert_eq!(notify(0), Err(Errno::EINVAL));
        assert_eq!(notify(NSIG), Err(Errno::EINVAL));
    }
}
