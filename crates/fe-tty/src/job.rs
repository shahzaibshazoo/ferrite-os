//! Sessions, the foreground group and what background programs may do.

use crate::{Signal, TOSTOP, Tty};
use fe_abi::process::{SIGTTIN, SIGTTOU};
use fe_abi::{Errno, Result};

/// What the line discipline needs to know about a process that uses a terminal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Caller {
    /// Session of the process.
    pub session: i32,
    /// Process group of the process.
    pub group: i32,
    /// The process ignores `SIGTTIN`.
    pub ignores_ttin: bool,
    /// The process ignores `SIGTTOU`.
    pub ignores_ttou: bool,
    /// Its group is orphaned: nobody could continue it after a stop.
    pub orphaned: bool,
}

/// Whether a process may go on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    /// Go on.
    Allowed,
    /// The process is in the background. Send this signal to its group and end
    /// the call with `EINTR`, so that it is tried again after it continues.
    Stop(Signal),
    /// End the call with this error.
    Refused(Errno),
}

impl Tty {
    /// Session that has this as its controlling terminal, 0 for none.
    pub fn session(&self) -> i32 {
        self.session
    }

    /// Group that may read and that gets the signals of the keyboard, 0 for
    /// none.
    pub fn foreground(&self) -> i32 {
        self.foreground
    }

    /// Makes this the controlling terminal of a session, with `group` in the
    /// foreground. `EPERM` when it belongs to another session.
    pub fn acquire(&mut self, session: i32, group: i32) -> Result<()> {
        if session <= 0 || (self.session != 0 && self.session != session) {
            return Err(Errno::EPERM);
        }
        self.session = session;
        self.foreground = group.max(0);
        Ok(())
    }

    /// The session has ended. Does nothing for a session that does not have
    /// this terminal.
    pub fn release(&mut self, session: i32) {
        if self.session == session {
            self.session = 0;
            self.foreground = 0;
        }
    }

    /// Puts a group in the foreground. The caller has checked with
    /// [`check_change`](Tty::check_change) and that the group exists in the
    /// session of the terminal.
    pub fn set_foreground(&mut self, group: i32) {
        self.foreground = group.max(0);
    }

    /// May this process read? A background process gets `SIGTTIN`, or `EIO` when
    /// it ignores that signal or could never be continued.
    pub fn check_read(&self, who: &Caller) -> Access {
        if !self.in_background(who) {
            Access::Allowed
        } else if who.ignores_ttin || who.orphaned {
            Access::Refused(Errno::EIO)
        } else {
            stop(who, SIGTTIN)
        }
    }

    /// May this process write? Background processes may, unless [`TOSTOP`] is
    /// set.
    pub fn check_write(&self, who: &Caller) -> Access {
        if self.termios().lflag & TOSTOP == 0 {
            Access::Allowed
        } else {
            self.check_change(who)
        }
    }

    /// May this process change the terminal, that is set the modes or the
    /// foreground group? A background process gets `SIGTTOU`. It may go on when
    /// it ignores that signal.
    pub fn check_change(&self, who: &Caller) -> Access {
        if !self.in_background(who) || who.ignores_ttou {
            Access::Allowed
        } else if who.orphaned {
            Access::Refused(Errno::EIO)
        } else {
            stop(who, SIGTTOU)
        }
    }

    /// Only processes of the session that owns the terminal are restricted.
    fn in_background(&self, who: &Caller) -> bool {
        self.session != 0
            && who.session == self.session
            && self.foreground != 0
            && who.group != self.foreground
    }
}

fn stop(who: &Caller, signo: i32) -> Access {
    Access::Stop(Signal {
        group: who.group,
        signo,
    })
}
