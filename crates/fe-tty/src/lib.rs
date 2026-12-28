//! Terminal line discipline and pseudo terminals.
//!
//! This is the logic between a terminal and the programs that run in it. It is
//! made of plain state machines: nothing here waits, locks or calls into the
//! kernel. The caller keeps each object behind its own lock, and every operation
//! says what has to happen next: which signals to send and who to wake.
//!
//! * [`Tty`] is the line discipline with its two byte queues. The serial console
//!   is a `Tty` on its own.
//! * [`Pty`] is a pseudo terminal: a `Tty` with a master end and a terminal end
//!   that can each be closed.
//!
//! Where POSIX leaves room, the behaviour is that of Linux. The `README.md` of
//! the crate lists the deliberate differences and the limits.
#![no_std]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

extern crate alloc;

#[cfg(test)]
extern crate std;

mod effects;
mod job;
mod line;
mod output;
mod pty;
mod read;
mod tty;

pub use effects::{Effects, Outcome, Signal};
pub use job::{Access, Caller};
pub use pty::Pty;
pub use read::{ReadOp, ReadStep};
pub use tty::Tty;

/// Most input bytes a terminal holds: complete lines and the line being typed,
/// or raw bytes that nobody has read yet. A writer of further input has to wait.
pub const INPUT_MAX: usize = 8192;

/// Longest line in canonical mode, including the newline. Further characters of
/// a longer line are dropped, but the line can still be edited and ended.
pub const LINE_MAX: usize = 4096;

/// Most complete lines that can wait to be read in canonical mode.
pub const LINES_MAX: usize = 1024;

/// Most bytes of program output that wait for the other side. A program that
/// writes more has to wait.
pub const OUTPUT_MAX: usize = 16384;

/// Room on top of [`OUTPUT_MAX`] that only the echo of typed characters may use,
/// so that typing stays visible while a program fills the output. Echo that does
/// not fit is dropped. The input itself is never dropped for that reason.
pub const ECHO_RESERVE: usize = 4096;

/// Local mode flag: a program in the background that writes gets `SIGTTOU`.
///
/// `fe-abi` does not define this flag yet. It is off by default, as on Linux.
pub const TOSTOP: u32 = 16;

/// Compiles and runs the example of the README with the tests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;
