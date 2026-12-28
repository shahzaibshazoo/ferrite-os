//! Things that have to happen before the program ends: flushing standard
//! output, putting terminals back and removing what only this process knew
//! about. They run for a return from `main`, for `process::exit` and, in part,
//! after a panic.

use crate::io::stdio;

/// Flush and clean up, and return the exit code the program should use.
///
/// Losing output is a failure even if `main` said otherwise.
pub(crate) fn finish(code: i32) -> i32 {
    let code = stdio::flush_at_exit(code);
    cleanup();
    code
}

/// The part that is safe to run after a panic as well.
pub(crate) fn cleanup() {
    crate::term::restore_all();
    crate::shm::release_at_exit();
}

/// Make sure the cleanup also runs when the laptop program leaves through
/// the C library, for example by returning from an ordinary `main`.
pub(crate) fn register() {
    #[cfg(not(target_os = "none"))]
    crate::back::at_exit(on_host_exit);
}

#[cfg(not(target_os = "none"))]
extern "C" fn on_host_exit() {
    let code = finish(0);
    if code != 0 {
        // The C library is already exiting, so leave directly.
        crate::back::exit_now(code);
    }
}
