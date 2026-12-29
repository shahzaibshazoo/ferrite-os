//! The line discipline.

use crate::line;
use crate::output::Output;
use crate::{ECHO_RESERVE, Effects, INPUT_MAX, LINE_MAX, LINES_MAX, Outcome};
use alloc::collections::{TryReserveError, VecDeque};
use alloc::vec::Vec;
use fe_abi::fs::{POLLIN, POLLOUT};
use fe_abi::process::{SIGINT, SIGQUIT, SIGTSTP, SIGWINCH};
use fe_abi::tty::{
    ECHO, ECHOCTL, ICANON, ICRNL, ISIG, IXON, ONLCR, Termios, VEOF, VERASE, VINTR, VKILL, VMIN,
    VQUIT, VSUSP, VTIME, VWERASE, WinSize,
};
use fe_abi::{Errno, Result};

/// Ctrl-Q continues output when `IXON` is set.
const START: u8 = 0x11;
/// Ctrl-S stops output when `IXON` is set.
const STOP: u8 = 0x13;

/// Input that has arrived and has not been read.
#[derive(Debug)]
struct Input {
    /// Bytes that a program may read.
    ready: VecDeque<u8>,
    /// In canonical mode, the length of each line in `ready`, oldest first. An
    /// entry of 0 is an end of file. Empty in raw mode.
    lines: VecDeque<u16>,
    /// The line being typed, canonical mode only.
    edit: Vec<u8>,
    /// Column of the screen where the line being typed begins.
    start_column: usize,
    /// Continuation bytes to drop because their character did not fit.
    skip: usize,
    /// Counts stored bytes, so that a waiting read notices new ones.
    arrived: u64,
}

impl Input {
    fn new() -> core::result::Result<Input, TryReserveError> {
        let mut input = Input {
            ready: VecDeque::new(),
            lines: VecDeque::new(),
            edit: Vec::new(),
            start_column: 0,
            skip: 0,
            arrived: 0,
        };
        input.ready.try_reserve_exact(INPUT_MAX)?;
        input.lines.try_reserve_exact(LINES_MAX)?;
        input.edit.try_reserve_exact(LINE_MAX)?;
        Ok(input)
    }

    fn full(&self) -> bool {
        self.ready.len() + self.edit.len() >= INPUT_MAX
    }

    fn clear(&mut self) {
        self.ready.clear();
        self.lines.clear();
        self.edit.clear();
        self.skip = 0;
    }

    /// Makes the typed line readable.
    fn commit(&mut self) {
        // The limits keep a line far below 65536 bytes.
        let len = u16::try_from(self.edit.len()).unwrap_or(u16::MAX);
        self.ready.extend(self.edit.drain(..));
        self.lines.push_back(len);
    }

    fn take(&mut self, buf: &mut [u8]) -> usize {
        let n = buf.len().min(self.ready.len());
        for (to, from) in buf.iter_mut().zip(self.ready.drain(..n)) {
            *to = from;
        }
        n
    }
}

/// A terminal: the line discipline with its input and output queues.
///
/// Input is what a person types. It goes in with [`input`](Tty::input) and a
/// program takes it with [`read`](Tty::read). Output is what programs print. It
/// goes in with [`write`](Tty::write) and the screen or the wire takes it with
/// [`output`](Tty::output). Echo of typed characters joins the output.
///
/// Nothing here waits. All buffers have fixed limits and are reserved when the
/// terminal is made, so no later operation allocates.
#[derive(Debug)]
pub struct Tty {
    termios: Termios,
    winsize: WinSize,
    input: Input,
    output: Output,
    /// Echo that waits because output is stopped.
    held: Vec<u8>,
    /// Length of each atomic echo unit stored in `held`.
    held_lens: Vec<u16>,
    stopped: bool,
    pub(crate) session: i32,
    pub(crate) foreground: i32,
}

impl Tty {
    /// A terminal in canonical mode with echo, 24 rows and 80 columns, that
    /// belongs to no session. Fails with `ENOMEM` when there is no memory.
    pub fn new() -> Result<Tty> {
        let nomem = |_| Errno::ENOMEM;
        let mut held = Vec::new();
        held.try_reserve_exact(ECHO_RESERVE).map_err(nomem)?;
        let mut held_lens = Vec::new();
        held_lens.try_reserve_exact(ECHO_RESERVE).map_err(nomem)?;
        Ok(Tty {
            termios: Termios::default(),
            winsize: WinSize::default(),
            input: Input::new().map_err(nomem)?,
            output: Output::new().map_err(nomem)?,
            held,
            held_lens,
            stopped: false,
            session: 0,
            foreground: 0,
        })
    }

    /// The current modes.
    pub fn termios(&self) -> Termios {
        self.termios
    }

    /// Changes the modes. Input that is waiting stays.
    ///
    /// From canonical to raw mode, the line being typed becomes readable. From
    /// raw to canonical mode, all waiting input becomes one line. Turning `IXON`
    /// off continues stopped output.
    pub fn set_termios(&mut self, new: Termios) -> Effects {
        let was = self.canonical();
        self.termios = new;
        let mut effects = Effects::new();
        match (was, self.canonical()) {
            (true, false) => {
                let input = &mut self.input;
                input.ready.extend(input.edit.drain(..));
                input.lines.clear();
                input.skip = 0;
            }
            (false, true) => {
                let len = self.input.ready.len();
                if len > 0 {
                    self.input
                        .lines
                        .push_back(u16::try_from(len).unwrap_or(u16::MAX));
                }
            }
            _ => {}
        }
        if self.stopped && new.iflag & IXON == 0 {
            self.resume(&mut effects);
        }
        effects.wake_all();
        effects
    }

    /// The window size.
    pub fn winsize(&self) -> WinSize {
        self.winsize
    }

    /// Changes the window size. A change asks for `SIGWINCH` to the foreground
    /// group.
    pub fn set_winsize(&mut self, new: WinSize) -> Effects {
        let mut effects = Effects::new();
        if new != self.winsize {
            self.winsize = new;
            effects.signal(self.foreground, SIGWINCH);
        }
        effects
    }

    pub(crate) fn canonical(&self) -> bool {
        self.termios.lflag & ICANON != 0
    }

    fn local(&self, flag: u32) -> bool {
        self.termios.lflag & flag != 0
    }

    /// Whether `byte` is the control character with index `which`. A value of 0
    /// switches the function off.
    fn is(&self, byte: u8, which: usize) -> bool {
        self.termios.cc[which] != 0 && byte == self.termios.cc[which]
    }

    // Input side

    /// Takes typed bytes. Returns how many were accepted, which is less than
    /// all of them when the input queue is full. The rest has to be offered
    /// again after `master_writable`.
    ///
    /// Signal and flow control characters need no room and are always accepted
    /// when they are reached.
    pub fn input(&mut self, data: &[u8]) -> Outcome<usize> {
        let mut effects = Effects::new();
        let mut accepted = 0;
        for &byte in data {
            if !self.receive(byte, &mut effects) {
                break;
            }
            accepted += 1;
        }
        Outcome {
            value: accepted,
            effects,
        }
    }

    /// Whether another ordinary byte of input would be accepted.
    pub fn input_room(&self) -> bool {
        !self.input.full() && self.input.lines.len() < LINES_MAX
    }

    /// Processes one byte. False when there is no room for it, in which case
    /// nothing has changed.
    fn receive(&mut self, byte: u8, effects: &mut Effects) -> bool {
        if self.termios.iflag & IXON != 0 {
            if byte == STOP {
                self.stopped = true;
                return true;
            }
            if byte == START {
                self.resume(effects);
                return true;
            }
        }
        if self.local(ISIG) {
            for (which, signo) in [(VINTR, SIGINT), (VQUIT, SIGQUIT), (VSUSP, SIGTSTP)] {
                if self.is(byte, which) {
                    self.interrupt(byte, signo, effects);
                    return true;
                }
            }
        }
        let c = if byte == b'\r' && self.termios.iflag & ICRNL != 0 {
            b'\n'
        } else {
            byte
        };
        if !self.canonical() {
            if self.input.full() {
                return false;
            }
            self.input.ready.push_back(c);
            self.input.arrived = self.input.arrived.wrapping_add(1);
            effects.terminal_readable = true;
            if self.local(ECHO) {
                // Only an Enter that was translated moves to the next line. A
                // line feed that was sent as such shows as ^J, as on Linux.
                if c == b'\n' && byte == b'\r' {
                    self.echo(b"\n", effects);
                } else {
                    self.echo_char(c, effects);
                }
            }
            return true;
        }

        if self.is(c, VERASE) {
            self.erase_last(effects);
        } else if self.is(c, VWERASE) {
            self.erase_word(effects);
        } else if self.is(c, VKILL) {
            while self.erase_last(effects).is_some() {}
        } else if c == b'\n' {
            if self.input.full() || self.input.lines.len() >= LINES_MAX {
                return false;
            }
            if self.local(ECHO) {
                self.echo(b"\n", effects);
            }
            self.input.edit.push(b'\n');
            self.input.arrived = self.input.arrived.wrapping_add(1);
            self.input.skip = 0;
            self.input.commit();
            effects.terminal_readable = true;
        } else if self.is(c, VEOF) {
            if self.input.lines.len() >= LINES_MAX {
                return false;
            }
            self.input.skip = 0;
            self.input.commit();
            effects.terminal_readable = true;
        } else {
            return self.add_to_line(c, effects);
        }
        true
    }

    /// An ordinary byte in canonical mode.
    fn add_to_line(&mut self, c: u8, effects: &mut Effects) -> bool {
        if line::is_continuation(c) && self.input.skip > 0 {
            self.input.skip -= 1;
            return true;
        }
        let len = line::sequence_len(c);
        // One byte is kept free for the newline.
        if self.input.edit.len() + len > LINE_MAX - 1 {
            self.input.skip = len - 1;
            return true;
        }
        if self.input.full() {
            return false;
        }
        self.input.skip = 0;
        if self.input.edit.is_empty() {
            self.input.start_column = self.output.column();
        }
        self.input.edit.push(c);
        self.input.arrived = self.input.arrived.wrapping_add(1);
        if self.local(ECHO) {
            self.echo_char(c, effects);
        }
        true
    }

    /// Removes the last character of the typed line and its echo.
    fn erase_last(&mut self, effects: &mut Effects) -> Option<char> {
        let (start, base) = line::last_cluster(&self.input.edit)?;
        self.input.skip = 0;
        if self.local(ECHO) {
            let echoctl = self.local(ECHOCTL);
            if base == '\t' {
                let before = &self.input.edit[..start];
                let n = line::tab_width(before, self.input.start_column, echoctl);
                for _ in 0..n {
                    self.echo(b"\x08", effects);
                }
            } else {
                for _ in 0..line::echo_width(base, echoctl) {
                    self.echo(b"\x08 \x08", effects);
                }
            }
        }
        self.input.edit.truncate(start);
        Some(base)
    }

    /// Removes what follows the last word, then the word.
    fn erase_word(&mut self, effects: &mut Effects) {
        let mut in_word = false;
        while let Some((_, base)) = line::last_cluster(&self.input.edit) {
            if line::is_word(base) {
                in_word = true;
            } else if in_word {
                break;
            }
            self.erase_last(effects);
        }
    }

    /// A signal character: throw away the input and tell the foreground group.
    /// Output that programs have written stays.
    fn interrupt(&mut self, byte: u8, signo: i32, effects: &mut Effects) {
        effects.signal(self.foreground, signo);
        self.input.clear();
        self.held.clear();
        self.held_lens.clear();
        if self.termios.iflag & IXON != 0 {
            self.resume(effects);
        }
        if self.local(ECHO) {
            self.echo_char(byte, effects);
        }
        effects.master_writable = true;
    }

    // Echo

    fn echo_char(&mut self, byte: u8, effects: &mut Effects) {
        if self.local(ECHOCTL) && line::is_caret(byte) {
            self.echo(&[b'^', byte ^ 0x40], effects);
        } else {
            self.echo(&[byte], effects);
        }
    }

    fn echo(&mut self, bytes: &[u8], effects: &mut Effects) {
        if self.stopped {
            if !bytes.is_empty()
                && self.held.len() + bytes.len() <= ECHO_RESERVE
                && self.held_lens.len() < self.held_lens.capacity()
                && let Ok(len) = u16::try_from(bytes.len())
            {
                self.held.extend_from_slice(bytes);
                self.held_lens.push(len);
            }
        } else if self.output.echo(bytes, self.termios.oflag & ONLCR != 0) {
            effects.master_readable = true;
        }
    }

    /// Continues stopped output and lets the held echo out.
    pub(crate) fn resume(&mut self, effects: &mut Effects) {
        if !self.stopped {
            return;
        }
        self.stopped = false;
        let onlcr = self.termios.oflag & ONLCR != 0;
        let mut pos = 0;
        for &len in &self.held_lens {
            let end = pos + usize::from(len);
            if !self.output.echo(&self.held[pos..end], onlcr) {
                break;
            }
            pos = end;
        }
        self.held.clear();
        self.held_lens.clear();
        effects.master_readable = true;
        effects.terminal_writable = true;
    }

    // Output side

    /// Takes output of a program. Returns how many bytes were accepted, which
    /// may be less than all of them. `EAGAIN` when none can be accepted now,
    /// because the output queue is full or output is stopped: wait for
    /// `terminal_writable`.
    pub fn write(&mut self, data: &[u8]) -> Result<Outcome<usize>> {
        let mut n = 0;
        if !self.stopped {
            let onlcr = self.termios.oflag & ONLCR != 0;
            n = data
                .iter()
                .take_while(|&&b| self.output.write(b, onlcr))
                .count();
        }
        if n == 0 && !data.is_empty() {
            return Err(Errno::EAGAIN);
        }
        let mut effects = Effects::new();
        effects.master_readable = n > 0;
        Ok(Outcome { value: n, effects })
    }

    /// Moves processed output into `buf`, for the master or the device driver.
    /// Returns 0 when there is none.
    ///
    /// This also delivers while output is stopped: what is already queued counts
    /// as sent. A driver that wants Ctrl-S to act at once asks
    /// [`is_stopped`](Tty::is_stopped) first.
    pub fn output(&mut self, buf: &mut [u8]) -> Outcome<usize> {
        let n = self.output.take(buf);
        let mut effects = Effects::new();
        effects.terminal_writable = n > 0 && !self.stopped;
        Outcome { value: n, effects }
    }

    /// Bytes waiting for [`output`](Tty::output).
    pub fn output_len(&self) -> usize {
        self.output.len()
    }

    pub(crate) fn has_output(&self) -> bool {
        !self.output.is_empty()
    }

    /// Drops all output, when nobody is left to take it.
    pub(crate) fn discard_output(&mut self) {
        self.output.clear();
        self.held.clear();
        self.held_lens.clear();
    }

    /// Drops the line that has not been entered yet.
    pub(crate) fn discard_typed_line(&mut self) {
        self.input.edit.clear();
        self.input.skip = 0;
    }

    /// Whether Ctrl-S has stopped the output.
    pub fn is_stopped(&self) -> bool {
        self.stopped
    }

    // Readiness

    /// `POLLIN` and `POLLOUT` as programs on the terminal see them.
    ///
    /// In raw mode with `VTIME` 0, the terminal counts as readable only when
    /// `VMIN` bytes are there, as on Linux.
    pub fn poll(&self) -> u16 {
        let readable = if self.canonical() {
            !self.input.lines.is_empty()
        } else {
            let min = usize::from(self.termios.cc[VMIN]);
            let need = if self.termios.cc[VTIME] == 0 {
                min.max(1)
            } else {
                1
            };
            self.input.ready.len() >= need
        };
        let mut events = 0;
        if readable {
            events |= POLLIN;
        }
        if !self.stopped && self.output.writable() {
            events |= POLLOUT;
        }
        events
    }

    /// Bytes that can be read without waiting, for `IOCTL_BYTES_READY`.
    pub fn bytes_ready(&self) -> usize {
        self.input.ready.len()
    }

    // Reading, see read.rs

    /// Whether something is left that a read could return.
    pub(crate) fn has_input(&self) -> bool {
        !self.input.ready.is_empty() || !self.input.lines.is_empty()
    }

    pub(crate) fn arrived(&self) -> u64 {
        self.input.arrived
    }

    /// The next line in canonical mode, or as much of it as fits. `None` when no
    /// line is complete. `buf` must not be empty.
    pub(crate) fn take_line(&mut self, buf: &mut [u8]) -> Option<usize> {
        let len = usize::from(*self.input.lines.front()?);
        let limit = len.min(buf.len());
        let n = self.input.take(&mut buf[..limit]);
        if n >= len {
            self.input.lines.pop_front();
        } else if let Some(front) = self.input.lines.front_mut() {
            *front -= u16::try_from(n).unwrap_or(*front);
        }
        Some(n)
    }

    /// Waiting bytes in raw mode.
    pub(crate) fn take_raw(&mut self, buf: &mut [u8]) -> usize {
        self.input.take(buf)
    }
}
