//! Pseudo terminals.

use crate::{Access, Caller, Effects, Outcome, ReadOp, ReadStep, Tty};
use fe_abi::fs::{POLLERR, POLLHUP, POLLIN, POLLOUT};
use fe_abi::process::{SIGCONT, SIGHUP};
use fe_abi::tty::{Termios, WinSize};
use fe_abi::{Errno, Result};

/// A pseudo terminal.
///
/// The master end belongs to a terminal emulator or a remote login server: what
/// it writes is typed, what it reads is what the screen shows. The terminal end
/// (`/dev/pts/N`) is where programs run.
///
/// The master end is open from the start and is closed once. The terminal end is
/// counted: call [`open_terminal`](Pty::open_terminal) for every open of it,
/// including the one that comes with `OPENPTY`, and
/// [`close_terminal`](Pty::close_terminal) when the last descriptor of an open
/// is closed. Duplicated and inherited descriptors are the same open.
#[derive(Debug)]
pub struct Pty {
    tty: Tty,
    terminals: u32,
    /// The terminal end has been open at least once.
    used: bool,
    master_open: bool,
}

impl Pty {
    /// A new pseudo terminal with the master open and the terminal end not yet
    /// open. Fails with `ENOMEM` when there is no memory.
    pub fn new() -> Result<Pty> {
        Ok(Pty {
            tty: Tty::new()?,
            terminals: 0,
            used: false,
            master_open: true,
        })
    }

    /// The line discipline, for questions.
    pub fn tty(&self) -> &Tty {
        &self.tty
    }

    /// The master has been closed. The terminal is dead from now on.
    pub fn is_hung_up(&self) -> bool {
        !self.master_open
    }

    /// Nothing is open any more and the object can go.
    pub fn is_closed(&self) -> bool {
        !self.master_open && self.terminals == 0
    }

    /// One more open of the terminal end. `EIO` after the master has been
    /// closed.
    pub fn open_terminal(&mut self) -> Result<()> {
        if !self.master_open {
            return Err(Errno::EIO);
        }
        self.terminals = self.terminals.checked_add(1).ok_or(Errno::EMFILE)?;
        self.used = true;
        Ok(())
    }

    /// One open of the terminal end is gone. After the last one the master reads
    /// what is left and then gets `EIO`. Another open undoes this.
    pub fn close_terminal(&mut self) -> Effects {
        let mut effects = Effects::new();
        let Some(left) = self.terminals.checked_sub(1) else {
            return effects;
        };
        self.terminals = left;
        if left == 0 {
            // Echo that was held back by Ctrl-S must still reach the master.
            self.tty.resume(&mut effects);
            effects.wake_all();
        }
        effects
    }

    fn all_terminals_closed(&self) -> bool {
        self.used && self.terminals == 0
    }

    /// The master is closed: hang up. The foreground group and the leader of the
    /// session get `SIGHUP` and `SIGCONT`. Programs can still read the lines that
    /// were entered before, then they get end of file, and writes fail with
    /// `EIO`. The line that was being typed is dropped.
    pub fn close_master(&mut self) -> Effects {
        let mut effects = Effects::new();
        if !self.master_open {
            return effects;
        }
        self.master_open = false;
        self.tty.discard_typed_line();
        self.tty.discard_output();
        // The leader of a session is also the number of its first group.
        for group in [self.tty.foreground(), self.tty.session()] {
            effects.signal(group, SIGHUP);
            effects.signal(group, SIGCONT);
        }
        effects.wake_all();
        effects
    }

    // Master end

    /// What the screen shows. `EAGAIN` when there is nothing yet (wait for
    /// `master_readable`), `EIO` when the terminal end has been closed and all
    /// output has been read.
    pub fn master_read(&mut self, buf: &mut [u8]) -> Result<Outcome<usize>> {
        if !self.master_open {
            return Err(Errno::EIO);
        }
        if self.tty.has_output() || buf.is_empty() {
            Ok(self.tty.output(buf))
        } else if self.all_terminals_closed() {
            Err(Errno::EIO)
        } else {
            Err(Errno::EAGAIN)
        }
    }

    /// Types `data`. Returns how many bytes were accepted, or `EAGAIN` when none
    /// could be (wait for `master_writable`).
    pub fn master_write(&mut self, data: &[u8]) -> Result<Outcome<usize>> {
        if !self.master_open {
            return Err(Errno::EIO);
        }
        let outcome = self.tty.input(data);
        if outcome.value == 0 && !data.is_empty() {
            return Err(Errno::EAGAIN);
        }
        Ok(outcome)
    }

    /// `POLLIN`, `POLLOUT` and `POLLHUP` of the master end.
    pub fn master_poll(&self) -> u16 {
        let mut events = 0;
        if self.tty.has_output() {
            events |= POLLIN;
        }
        if self.tty.input_room() {
            events |= POLLOUT;
        }
        if self.all_terminals_closed() {
            events |= POLLHUP;
        }
        events
    }

    /// Bytes that the master can read now.
    pub fn master_bytes_ready(&self) -> usize {
        self.tty.output_len()
    }

    // Terminal end

    /// As [`Tty::read`]. After a hang up it returns what was entered before and
    /// then 0, without waiting.
    pub fn terminal_read(
        &mut self,
        op: &mut ReadOp,
        buf: &mut [u8],
        now: u64,
    ) -> Result<Outcome<ReadStep>> {
        if self.master_open {
            return self.tty.read(op, buf, now);
        }
        let n = if buf.is_empty() {
            0
        } else if self.tty.canonical() {
            self.tty.take_line(buf).unwrap_or(0)
        } else {
            self.tty.take_raw(buf)
        };
        Ok(Outcome {
            value: ReadStep::Done(n),
            effects: Effects::new(),
        })
    }

    /// As [`Tty::read_interrupted`].
    pub fn terminal_read_interrupted(&mut self, buf: &mut [u8]) -> Option<Outcome<usize>> {
        self.tty.read_interrupted(buf)
    }

    /// As [`Tty::write`], and `EIO` after a hang up.
    pub fn terminal_write(&mut self, data: &[u8]) -> Result<Outcome<usize>> {
        if !self.master_open {
            return Err(Errno::EIO);
        }
        self.tty.write(data)
    }

    /// `POLLIN`, `POLLOUT`, `POLLERR` and `POLLHUP` of the terminal end.
    pub fn terminal_poll(&self) -> u16 {
        if self.master_open {
            self.tty.poll()
        } else {
            POLLIN | POLLOUT | POLLERR | POLLHUP
        }
    }

    // Controls, for both ends

    /// The current modes.
    pub fn termios(&self) -> Termios {
        self.tty.termios()
    }

    /// As [`Tty::set_termios`].
    pub fn set_termios(&mut self, new: Termios) -> Effects {
        self.tty.set_termios(new)
    }

    /// The window size.
    pub fn winsize(&self) -> WinSize {
        self.tty.winsize()
    }

    /// As [`Tty::set_winsize`].
    pub fn set_winsize(&mut self, new: WinSize) -> Effects {
        self.tty.set_winsize(new)
    }

    /// As [`Tty::acquire`].
    pub fn acquire(&mut self, session: i32, group: i32) -> Result<()> {
        if !self.master_open {
            return Err(Errno::EIO);
        }
        self.tty.acquire(session, group)
    }

    /// As [`Tty::release`].
    pub fn release(&mut self, session: i32) {
        self.tty.release(session);
    }

    /// As [`Tty::foreground`].
    pub fn foreground(&self) -> i32 {
        self.tty.foreground()
    }

    /// As [`Tty::set_foreground`].
    pub fn set_foreground(&mut self, group: i32) {
        self.tty.set_foreground(group);
    }

    /// As [`Tty::check_read`]. A dead terminal restricts nobody.
    pub fn check_read(&self, who: &Caller) -> Access {
        if self.master_open {
            self.tty.check_read(who)
        } else {
            Access::Allowed
        }
    }

    /// As [`Tty::check_write`].
    pub fn check_write(&self, who: &Caller) -> Access {
        if self.master_open {
            self.tty.check_write(who)
        } else {
            Access::Allowed
        }
    }

    /// As [`Tty::check_change`].
    pub fn check_change(&self, who: &Caller) -> Access {
        if self.master_open {
            self.tty.check_change(who)
        } else {
            Access::Allowed
        }
    }
}
