//! Starting a program in place of this one, as far as the system allows: start
//! it, wait, and end the way it ended.

use fe_ulib::process::{self, Command, WUNTRACED};
use fe_ulib::signal::{
    self, SIGCONT, SIGHUP, SIGINT, SIGPIPE, SIGQUIT, SIGSTOP, SIGTERM, SIGTSTP,
};
use fe_ulib::{Errno, Result};

/// What to do when the program is stopped.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Stops {
    /// Stop too, so that the shell that started us sees it. Continuing us
    /// continues the program.
    Follow,
    /// Set the program going again: nobody could continue us.
    Undo,
}

/// Run `command` and return the exit code to end with.
pub fn run(command: &mut Command, stops: Stops) -> Result<i32> {
    // The library ignores this one, and an ignored signal is passed on.
    signal::default(SIGPIPE)?;
    // Keys pressed on the terminal reach the program and us. It decides what
    // they mean, we only note them. A noted signal is back to normal in the
    // child.
    for s in [SIGINT, SIGQUIT, SIGTERM, SIGHUP, SIGTSTP] {
        signal::notify(s)?;
    }
    let child = command.spawn()?;
    let pid = child.id() as i32;
    loop {
        match process::waitpid(pid, WUNTRACED) {
            Ok(Some((_, status))) if status.stopped_signal().is_some() => {
                if stops == Stops::Follow {
                    process::kill(process::id() as i32, SIGSTOP)?;
                }
                // It may have ended while we were stopped.
                let _ = process::kill(pid, SIGCONT);
            }
            Ok(Some((_, status))) if status.continued() => {}
            Ok(Some((_, status))) => return Ok(status.shell_code()),
            Ok(None) => {}
            Err(Errno::EINTR) => {
                while let Some(s) = signal::take() {
                    // A request to end that was sent to us alone. Keys on the
                    // terminal have already reached the program.
                    if s == SIGTERM || s == SIGHUP {
                        let _ = process::kill(pid, s);
                    }
                }
            }
            Err(e) => return Err(e),
        }
    }
}
