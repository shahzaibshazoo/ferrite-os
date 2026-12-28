//! Reading, including the timing rules of raw mode.

use crate::{Effects, Outcome, Tty};
use fe_abi::tty::{VMIN, VTIME};
use fe_abi::{Errno, Result};

/// One tenth of a second, the unit of `VTIME`, in nanoseconds.
const TENTH: u64 = 100_000_000;

/// The state of one read call while it waits. Make a new one for each call.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReadOp {
    nonblocking: bool,
    deadline: Option<u64>,
    /// Arrival count at which the timer between bytes was last started.
    seen: Option<u64>,
}

impl ReadOp {
    /// A call that waits, or one on a descriptor with `NONBLOCK` set.
    pub fn new(nonblocking: bool) -> ReadOp {
        ReadOp {
            nonblocking,
            ..ReadOp::default()
        }
    }
}

/// What a read call has to do now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadStep {
    /// The call is finished with this many bytes. 0 means end of file, or that
    /// the time of a raw mode read ran out.
    Done(usize),
    /// Sleep until `terminal_readable` or until the clock reaches `deadline`,
    /// then call again with the same [`ReadOp`].
    Wait {
        /// Time on the clock that was passed as `now`, in nanoseconds.
        deadline: Option<u64>,
    },
}

impl Tty {
    /// Tries to finish a read into `buf`. `now` is a monotonic clock in
    /// nanoseconds.
    ///
    /// In canonical mode one call returns at most one line. A line longer than
    /// `buf` is returned in pieces.
    ///
    /// In raw mode `VMIN` and `VTIME` apply:
    ///
    /// | `VMIN` | `VTIME` | the call ends |
    /// |---|---|---|
    /// | 0 | 0 | at once, with what is there |
    /// | 0 | t | with the first data, or with 0 after t |
    /// | n | 0 | when n bytes are there |
    /// | n | t | when n bytes are there, or t after the latest byte |
    ///
    /// n is capped at the size of `buf`. A non blocking call returns what is
    /// there, or `EAGAIN` when nothing is (0 when both values are 0).
    pub fn read(&mut self, op: &mut ReadOp, buf: &mut [u8], now: u64) -> Result<Outcome<ReadStep>> {
        if buf.is_empty() {
            return Ok(self.finished(0));
        }
        if self.canonical() {
            return match self.take_line(buf) {
                Some(n) => Ok(self.finished(n)),
                None if op.nonblocking => Err(Errno::EAGAIN),
                None => Ok(waiting(None)),
            };
        }

        let min = usize::from(self.termios().cc[VMIN]);
        let time = u64::from(self.termios().cc[VTIME]) * TENTH;
        let available = self.bytes_ready();

        if min == 0 {
            if available > 0 || time == 0 {
                let n = self.take_raw(buf);
                return Ok(self.finished(n));
            }
            if op.nonblocking {
                return Err(Errno::EAGAIN);
            }
            let deadline = *op.deadline.get_or_insert(now.saturating_add(time));
            return Ok(if now >= deadline {
                self.finished(0)
            } else {
                waiting(Some(deadline))
            });
        }

        if available >= min.min(buf.len()) || (op.nonblocking && available > 0) {
            let n = self.take_raw(buf);
            return Ok(self.finished(n));
        }
        if op.nonblocking {
            return Err(Errno::EAGAIN);
        }
        // The timer runs only once something has arrived.
        if time == 0 || available == 0 {
            op.deadline = None;
            op.seen = None;
            return Ok(waiting(None));
        }
        if op.seen != Some(self.arrived()) {
            op.seen = Some(self.arrived());
            op.deadline = Some(now.saturating_add(time));
        }
        if op.deadline.is_some_and(|d| now >= d) {
            let n = self.take_raw(buf);
            return Ok(self.finished(n));
        }
        Ok(waiting(op.deadline))
    }

    fn finished(&self, n: usize) -> Outcome<ReadStep> {
        let mut effects = Effects::new();
        effects.master_writable = true;
        // Another reader may get what this one has left.
        effects.terminal_readable = self.has_input();
        Outcome {
            value: ReadStep::Done(n),
            effects,
        }
    }

    /// Call when a signal ends the wait of a read. If a raw mode read has
    /// already collected bytes, they are its result. `None` means that the call
    /// fails with `EINTR`.
    pub fn read_interrupted(&mut self, buf: &mut [u8]) -> Option<Outcome<usize>> {
        if self.canonical() || self.termios().cc[VMIN] == 0 {
            return None;
        }
        let n = self.take_raw(buf);
        (n > 0).then(|| {
            let mut effects = Effects::new();
            effects.master_writable = true;
            Outcome { value: n, effects }
        })
    }
}

fn waiting(deadline: Option<u64>) -> Outcome<ReadStep> {
    Outcome {
        value: ReadStep::Wait { deadline },
        effects: Effects::new(),
    }
}
