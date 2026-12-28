//! Standard input, output and error.
//!
//! Standard output is line buffered on a terminal and block buffered otherwise
//! and is flushed when the program ends. Standard error is not buffered. A
//! write to standard output or error after the reader has gone ends the program
//! quietly with code 141, as a shell expects.

use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::fmt;
use core::time::Duration;

use super::{BufRead, BufReader, Lines, Read, Result, Write};
use crate::poll::{AsFd, RawFd};
use crate::sync::{Mutex, MutexGuard, ReentrantGuard, ReentrantMutex};
use crate::{Errno, back};

/// The exit code of a program whose output pipe was closed: 128 plus SIGPIPE.
const BROKEN_PIPE_EXIT: i32 = 141;

/// How many bytes standard output holds back at most.
const OUTPUT_BUFFER: usize = 8 * 1024;

/// How long the end of the program waits for a thread that is printing. One
/// that is stuck writing must not keep the program alive.
const EXIT_PATIENCE: Duration = Duration::from_millis(500);

fn broken_pipe() -> ! {
    crate::exit::cleanup();
    back::exit_now(BROKEN_PIPE_EXIT)
}

/// Write all of `data` to a standard stream.
fn write_stream(fd: RawFd, mut data: &[u8]) -> Result<()> {
    while !data.is_empty() {
        match back::write(fd, data) {
            Ok(0) => return Err(Errno::EIO),
            Ok(n) => data = &data[n.min(data.len())..],
            Err(Errno::EINTR) => {}
            // Someone made the shared descriptor nonblocking.
            Err(Errno::EAGAIN) => match crate::poll::wait_writable(&fd, None) {
                Ok(_) | Err(Errno::EINTR) => {}
                Err(e) => return Err(e),
            },
            Err(Errno::EPIPE) => broken_pipe(),
            // Started without this stream: the output has nowhere to go.
            Err(Errno::EBADF) => return Ok(()),
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Buffering {
    Line,
    Block,
}

struct Output {
    buf: Vec<u8>,
    /// Decided at the first write.
    buffering: Option<Buffering>,
    /// The first write that failed, reported when the program ends.
    failed: Option<Errno>,
}

impl Output {
    fn flush(&mut self) -> Result<()> {
        let result = write_stream(1, &self.buf);
        // Bytes that cannot be written are dropped: keeping them would grow
        // the buffer without limit.
        self.buf.clear();
        self.note(result)
    }

    /// Write what can be written after a panic. A closed pipe must not turn
    /// the exit code into that of a broken pipe.
    #[cfg(target_os = "none")]
    fn flush_quietly(&mut self) {
        let mut data = &self.buf[..];
        while !data.is_empty() {
            match back::write(1, data) {
                Ok(n) if n > 0 => data = &data[n.min(data.len())..],
                Err(Errno::EINTR) => {}
                _ => break,
            }
        }
        self.buf.clear();
    }

    fn note(&mut self, result: Result<()>) -> Result<()> {
        if let Err(e) = result {
            self.failed.get_or_insert(e);
        }
        result
    }

    fn buffering(&mut self) -> Buffering {
        *self.buffering.get_or_insert_with(|| {
            crate::exit::register();
            if crate::term::is_terminal(&1) {
                Buffering::Line
            } else {
                Buffering::Block
            }
        })
    }

    fn append(&mut self, data: &[u8]) -> Result<()> {
        if data.len() > OUTPUT_BUFFER.saturating_sub(self.buf.len()) {
            self.flush()?;
            if data.len() >= OUTPUT_BUFFER {
                let result = write_stream(1, data);
                return self.note(result);
            }
        }
        self.buf.extend_from_slice(data);
        Ok(())
    }

    fn write(&mut self, data: &[u8]) -> Result<()> {
        if self.buffering() == Buffering::Line
            && let Some(last) = data.iter().rposition(|&b| b == b'\n')
        {
            self.append(&data[..=last])?;
            self.flush()?;
            return self.append(&data[last + 1..]);
        }
        self.append(data)
    }
}

static OUTPUT: ReentrantMutex<RefCell<Output>> = ReentrantMutex::new(RefCell::new(Output {
    buf: Vec::new(),
    buffering: None,
    failed: None,
}));

static ERRORS: ReentrantMutex<()> = ReentrantMutex::new(());

static INPUT: Mutex<Option<BufReader<Descriptor0>>> = Mutex::new(None);

/// Descriptor 0 without buffering.
struct Descriptor0;

impl Read for Descriptor0 {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        match back::read(0, buf) {
            // Started without a standard input: it is simply empty.
            Err(Errno::EBADF) => Ok(0),
            other => other,
        }
    }
}

/// Push standard output out, for example before a child writes to the same
/// place.
pub(crate) fn flush_stdout() {
    // The error is remembered and reported at exit.
    let _ = stdout().flush();
}

/// Flush at the end of the program. If output was lost, say so and do not
/// report success.
pub(crate) fn flush_at_exit(code: i32) -> i32 {
    let Some(guard) = OUTPUT.lock_within(EXIT_PATIENCE) else {
        return code;
    };
    let Ok(mut out) = guard.try_borrow_mut() else {
        return code;
    };
    let _ = out.flush();
    match out.failed.take() {
        Some(e) => {
            let name = crate::env::program_name();
            // Without the lock: a thread that holds it must not stop the exit.
            let text = alloc::format!("{name}: write error: {e}\n");
            let _ = write_stream(2, text.as_bytes());
            if code == 0 { 1 } else { code }
        }
        None => code,
    }
}

/// Save what can be saved of the output after a panic.
#[cfg(target_os = "none")]
pub(crate) fn flush_after_panic() {
    if let Some(guard) = OUTPUT.lock_within(EXIT_PATIENCE)
        && let Ok(mut out) = guard.try_borrow_mut()
    {
        out.flush_quietly();
    }
}

/// Standard output.
#[derive(Debug, Clone, Copy)]
pub struct Stdout(());

/// Exclusive use of standard output until dropped. The same thread may still
/// use `println!`.
pub struct StdoutLock<'a> {
    guard: ReentrantGuard<'a, RefCell<Output>>,
}

/// Standard output.
pub fn stdout() -> Stdout {
    Stdout(())
}

impl Stdout {
    /// Keep other threads out while writing several pieces.
    pub fn lock(&self) -> StdoutLock<'static> {
        StdoutLock {
            guard: OUTPUT.lock(),
        }
    }

    /// True if output goes to a terminal.
    pub fn is_terminal(&self) -> bool {
        crate::term::is_terminal(&1)
    }
}

impl Write for Stdout {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        self.lock().write(buf)
    }
    fn flush(&mut self) -> Result<()> {
        self.lock().flush()
    }
    fn write_all(&mut self, buf: &[u8]) -> Result<()> {
        self.lock().write_all(buf)
    }
    fn write_fmt(&mut self, args: fmt::Arguments<'_>) -> Result<()> {
        self.lock().write_fmt(args)
    }
}

impl Write for StdoutLock<'_> {
    // The buffer is borrowed for one piece at a time, so a `Display` that
    // prints something itself does not collide with the outer print.
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        self.guard.borrow_mut().write(buf)?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> Result<()> {
        self.guard.borrow_mut().flush()
    }
}

impl AsFd for Stdout {
    fn as_raw_fd(&self) -> RawFd {
        1
    }
}

impl AsFd for StdoutLock<'_> {
    fn as_raw_fd(&self) -> RawFd {
        1
    }
}

/// Standard error.
#[derive(Debug, Clone, Copy)]
pub struct Stderr(());

/// Exclusive use of standard error until dropped.
pub struct StderrLock<'a> {
    _guard: ReentrantGuard<'a, ()>,
}

/// Standard error.
pub fn stderr() -> Stderr {
    Stderr(())
}

impl Stderr {
    /// Keep other threads out while writing several pieces.
    pub fn lock(&self) -> StderrLock<'static> {
        StderrLock {
            _guard: ERRORS.lock(),
        }
    }

    /// True if errors go to a terminal.
    pub fn is_terminal(&self) -> bool {
        crate::term::is_terminal(&2)
    }
}

impl Write for Stderr {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        self.lock().write(buf)
    }
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
    fn write_all(&mut self, buf: &[u8]) -> Result<()> {
        self.lock().write_all(buf)
    }
    fn write_fmt(&mut self, args: fmt::Arguments<'_>) -> Result<()> {
        // One write for the whole message, so that lines of different
        // processes do not mix.
        let mut text = String::new();
        fmt::Write::write_fmt(&mut text, args).map_err(|_| Errno::EINVAL)?;
        self.write_all(text.as_bytes())
    }
}

impl Write for StderrLock<'_> {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        write_stream(2, buf)?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

impl AsFd for Stderr {
    fn as_raw_fd(&self) -> RawFd {
        2
    }
}

impl AsFd for StderrLock<'_> {
    fn as_raw_fd(&self) -> RawFd {
        2
    }
}

/// Standard input. All handles share one buffer.
#[derive(Debug, Clone, Copy)]
pub struct Stdin(());

/// The buffer of standard input, held until dropped.
pub struct StdinLock<'a> {
    guard: MutexGuard<'a, Option<BufReader<Descriptor0>>>,
}

/// Standard input.
pub fn stdin() -> Stdin {
    Stdin(())
}

impl Stdin {
    /// Lock the shared buffer, which gives access to [`BufRead`].
    pub fn lock(&self) -> StdinLock<'static> {
        StdinLock {
            guard: INPUT.lock().unwrap_or_else(|e| e.into_inner()),
        }
    }

    /// Append the next line to `buf`. Returns 0 at the end.
    pub fn read_line(&self, buf: &mut String) -> Result<usize> {
        self.lock().read_line(buf)
    }

    /// The lines of standard input.
    pub fn lines(self) -> Lines<StdinLock<'static>> {
        BufRead::lines(self.lock())
    }

    /// True if input comes from a terminal.
    pub fn is_terminal(&self) -> bool {
        crate::term::is_terminal(&0)
    }
}

impl StdinLock<'_> {
    fn reader(&mut self) -> &mut BufReader<Descriptor0> {
        self.guard
            .get_or_insert_with(|| BufReader::new(Descriptor0))
    }
}

impl Read for StdinLock<'_> {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        self.reader().read(buf)
    }
    fn read_to_end(&mut self, buf: &mut Vec<u8>) -> Result<usize> {
        self.reader().read_to_end(buf)
    }
}

impl BufRead for StdinLock<'_> {
    fn fill_buf(&mut self) -> Result<&[u8]> {
        self.reader().fill_buf()
    }
    fn consume(&mut self, n: usize) {
        self.reader().consume(n)
    }
}

impl Read for Stdin {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        self.lock().read(buf)
    }
    fn read_to_end(&mut self, buf: &mut Vec<u8>) -> Result<usize> {
        self.lock().read_to_end(buf)
    }
}

impl AsFd for Stdin {
    fn as_raw_fd(&self) -> RawFd {
        0
    }
}

impl AsFd for StdinLock<'_> {
    fn as_raw_fd(&self) -> RawFd {
        0
    }
}

#[doc(hidden)]
pub fn _print(args: fmt::Arguments<'_>) {
    // A failure is remembered and reported at exit, as there is nobody here
    // to return it to.
    let _ = stdout().lock().write_fmt(args);
}

#[doc(hidden)]
pub fn _println(args: fmt::Arguments<'_>) {
    let mut out = stdout().lock();
    let _ = out.write_fmt(args);
    let _ = out.write_all(b"\n");
}

#[doc(hidden)]
pub fn _eprint(args: fmt::Arguments<'_>) {
    // If standard error fails there is no place left to say so.
    let _ = stderr().write_fmt(args);
}

#[doc(hidden)]
pub fn _eprintln(args: fmt::Arguments<'_>) {
    let _ = stderr().write_fmt(format_args!("{args}\n"));
}

/// Print to standard output.
#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => {
        $crate::io::_print(::core::format_args!($($arg)*))
    };
}

/// Print a line to standard output.
#[macro_export]
macro_rules! println {
    () => {
        $crate::io::_print(::core::format_args!("\n"))
    };
    ($($arg:tt)*) => {
        $crate::io::_println(::core::format_args!($($arg)*))
    };
}

/// Print to standard error.
#[macro_export]
macro_rules! eprint {
    ($($arg:tt)*) => {
        $crate::io::_eprint(::core::format_args!($($arg)*))
    };
}

/// Print a line to standard error.
#[macro_export]
macro_rules! eprintln {
    () => {
        $crate::io::_eprint(::core::format_args!("\n"))
    };
    ($($arg:tt)*) => {
        $crate::io::_eprintln(::core::format_args!($($arg)*))
    };
}
