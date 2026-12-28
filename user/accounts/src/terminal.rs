//! Asking questions on a terminal, and reading secrets without showing them.

use core::mem::ManuallyDrop;

use fe_ulib::abi::tty::ECHO;
use fe_ulib::fs::File;
use fe_ulib::io::{Read, Write};
use fe_ulib::poll::{self, OwnedFd, RawFd};
use fe_ulib::prelude::*;
use fe_ulib::signal::{self, SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGTSTP};
use fe_ulib::term::{self, Termios};
use fe_ulib::time::Instant;
use fe_ulib::{Errno, Result};
use fe_users::{MAX_PASSWORD, Secret, Zeroizing};

/// Where questions are asked.
pub struct Terminal {
    input: File,
    output: File,
}

/// What came back from a question.
pub enum Answer {
    /// The line without its end.
    Line(Secret),
    /// Nothing more to read, Ctrl-D for example.
    End,
    /// A signal asked the program to stop.
    Interrupted,
    /// Nobody answered in time.
    TimedOut,
}

/// A second descriptor for one of the standard streams, so that it can be used
/// as a file without closing the stream later.
fn duplicate(fd: RawFd) -> Result<File> {
    // SAFETY: the standard descriptors were made sure to be open at the start,
    // and `ManuallyDrop` keeps this handle from closing the number.
    let borrowed = ManuallyDrop::new(unsafe { OwnedFd::from_raw_fd(fd) });
    borrowed.try_clone().map(File::from)
}

/// A handle to standard input that works on both Ferrite and Linux without
/// opening `/dev/stdin`.
pub fn stdin() -> Result<File> {
    duplicate(0)
}

/// Switches the echo off until dropped.
struct Hidden<'a> {
    file: &'a File,
    before: Termios,
}

impl<'a> Hidden<'a> {
    fn new(file: &'a File) -> Result<Hidden<'a>> {
        let before = term::attributes(file)?;
        let mut quiet = before;
        quiet.lflag &= !ECHO;
        term::set_attributes(file, &quiet)?;
        Ok(Hidden { file, before })
    }
}

impl Drop for Hidden<'_> {
    fn drop(&mut self) {
        // A terminal that has gone away needs no restoring.
        let _ = term::set_attributes(self.file, &self.before);
    }
}

/// Read one line, byte by byte so that nothing after it is taken. A line longer
/// than [`MAX_PASSWORD`] is drained to its end and kept at `MAX_PASSWORD + 1`
/// bytes so callers can report it as too long while verification still rejects
/// it without extra work.
pub fn read_line(from: &File, deadline: Option<Instant>) -> Result<Answer> {
    // The full size at once: growing would leave copies of a password behind.
    let mut line: Secret = Zeroizing::new(Vec::with_capacity(MAX_PASSWORD + 1));
    let mut byte = Zeroizing::new([0u8; 1]);
    let mut reader = from;
    loop {
        if let Some(deadline) = deadline {
            let left = deadline.saturating_duration_since(Instant::now());
            match poll::wait_readable(from, Some(left)) {
                Ok(true) => {}
                Ok(false) => return Ok(Answer::TimedOut),
                Err(Errno::EINTR) if asked_to_stop() => return Ok(Answer::Interrupted),
                Err(Errno::EINTR) => continue,
                Err(e) => return Err(e),
            }
        }
        match reader.read(byte.as_mut()) {
            Ok(0) if line.is_empty() => return Ok(Answer::End),
            Ok(0) => break,
            Ok(_) if byte[0] == b'\n' => break,
            Ok(_) if line.len() <= MAX_PASSWORD => line.push(byte[0]),
            Ok(_) => {}
            Err(Errno::EINTR) if asked_to_stop() => return Ok(Answer::Interrupted),
            Err(Errno::EINTR | Errno::EAGAIN) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(Answer::Line(line))
}

/// Whether one of the pending signals means the question should be given up.
fn asked_to_stop() -> bool {
    let mut stop = false;
    while let Some(s) = signal::take() {
        // Being suspended in the middle of a password would leave the terminal
        // without echo, so that one is passed over.
        stop |= s != SIGTSTP;
    }
    stop
}

const HELD_BACK: [i32; 5] = [SIGINT, SIGQUIT, SIGTERM, SIGHUP, SIGTSTP];

impl Terminal {
    /// The controlling terminal of the program, whatever the standard streams
    /// are connected to.
    pub fn controlling() -> Result<Terminal> {
        let file = File::options().read(true).write(true).open("/dev/tty")?;
        Ok(Terminal {
            output: file.try_clone()?,
            input: file,
        })
    }

    /// Standard input and output, which must be a terminal.
    pub fn standard() -> Result<Terminal> {
        if !term::is_terminal(&0) {
            return Err(Errno::ENOTTY);
        }
        Ok(Terminal {
            input: duplicate(0)?,
            output: duplicate(1)?,
        })
    }

    /// Show text.
    pub fn say(&mut self, text: &str) -> Result<()> {
        self.output.write_all(text.as_bytes())
    }

    fn ask_with(
        &mut self,
        prompt: &str,
        hidden: bool,
        deadline: Option<Instant>,
    ) -> Result<Answer> {
        // Signals are only noted while the terminal is changed, so that the
        // echo is always switched on again.
        for s in HELD_BACK {
            signal::notify(s)?;
        }
        let answer = (|| {
            let quiet = if hidden {
                Some(Hidden::new(&self.input)?)
            } else {
                None
            };
            self.output.write_all(prompt.as_bytes())?;
            let answer = read_line(&self.input, deadline);
            drop(quiet);
            answer
        })();
        if hidden {
            // The newline that was typed was not shown.
            let _ = self.say("\n");
        }
        for s in HELD_BACK {
            signal::default(s)?;
        }
        answer
    }

    /// Ask for a line that is shown while it is typed.
    pub fn ask(&mut self, prompt: &str, deadline: Option<Instant>) -> Result<Answer> {
        self.ask_with(prompt, false, deadline)
    }

    /// Ask for a password.
    pub fn ask_secret(&mut self, prompt: &str, deadline: Option<Instant>) -> Result<Answer> {
        self.ask_with(prompt, true, deadline)
    }
}
