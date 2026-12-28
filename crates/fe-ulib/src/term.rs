//! Terminals: size, modes, the foreground group and pseudo terminals.

use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

pub use crate::abi::tty::{Termios, WinSize};

use crate::abi::process::{SIG_IGNORE, SIGTTOU};
use crate::abi::tty::{VMIN, VTIME};
use crate::fs::File;
use crate::poll::{AsFd, OwnedFd, RawFd};
use crate::sync::Mutex;
use crate::{Result, back};

/// True if the descriptor is a terminal.
pub fn is_terminal(fd: &impl AsFd) -> bool {
    back::get_termios(fd.as_raw_fd()).is_ok()
}

/// Rows and columns of a terminal, `ENOTTY` if it is none.
pub fn size(fd: &impl AsFd) -> Result<WinSize> {
    back::get_winsize(fd.as_raw_fd())
}

/// Change the size, which sends `SIGWINCH` to the foreground group.
pub fn set_size(fd: &impl AsFd, size: WinSize) -> Result<()> {
    back::set_winsize(fd.as_raw_fd(), &size)
}

/// The modes of a terminal.
pub fn attributes(fd: &impl AsFd) -> Result<Termios> {
    back::get_termios(fd.as_raw_fd())
}

/// Set the modes of a terminal. Prefer [`RawMode`] for a temporary change.
pub fn set_attributes(fd: &impl AsFd, modes: &Termios) -> Result<()> {
    back::set_termios(fd.as_raw_fd(), modes)
}

/// How many bytes can be read without waiting.
pub fn bytes_ready(fd: &impl AsFd) -> Result<usize> {
    back::bytes_ready(fd.as_raw_fd())
}

/// The process group that receives keyboard signals.
pub fn foreground(fd: &impl AsFd) -> Result<i32> {
    back::get_foreground(fd.as_raw_fd())
}

/// Make a process group the foreground group. Works from the background too.
pub fn set_foreground(fd: &impl AsFd, pgid: i32) -> Result<()> {
    // Doing this from the background raises SIGTTOU, which would stop us.
    let before = back::sigaction(SIGTTOU, SIG_IGNORE)?;
    let result = back::set_foreground(fd.as_raw_fd(), pgid);
    back::sigaction(SIGTTOU, before)?;
    result
}

/// Terminals that are in raw mode now, to restore them however we leave.
static SAVED: Mutex<Vec<(u64, RawFd, back::SavedMode)>> = Mutex::new(Vec::new());

pub(crate) fn restore_all() {
    if let Ok(mut saved) = SAVED.try_lock() {
        // The oldest entry holds the mode from before any change, so it is
        // applied last.
        while let Some((_, fd, mode)) = saved.pop() {
            let _ = back::restore_mode(fd, &mode);
        }
    }
}

/// Keeps a terminal in raw mode: every key arrives at once and unchanged,
/// nothing is echoed, no key sends a signal and output is not translated, so a
/// new line needs `\r\n`. A read waits for at least one byte.
///
/// The previous mode returns when this is dropped, and also on
/// `process::exit` and after a panic.
#[derive(Debug)]
pub struct RawMode {
    token: u64,
}

impl RawMode {
    /// Switch the terminal `fd` to raw mode.
    pub fn enable(fd: &impl AsFd) -> Result<RawMode> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let fd = fd.as_raw_fd();
        let saved = back::save_mode(fd)?;
        let current = back::get_termios(fd)?;
        let mut raw = Termios {
            cc: current.cc,
            ..Termios::raw()
        };
        raw.cc[VMIN] = 1;
        raw.cc[VTIME] = 0;
        crate::exit::register();
        let token = NEXT.fetch_add(1, Ordering::Relaxed);
        let mut list = SAVED.lock().unwrap_or_else(|e| e.into_inner());
        back::set_termios(fd, &raw)?;
        list.push((token, fd, saved));
        Ok(RawMode { token })
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        let mut list = SAVED.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(at) = list.iter().position(|(t, ..)| *t == self.token) {
            let (_, fd, mode) = list.remove(at);
            // A newer guard of the same terminal keeps it raw and takes over
            // the mode to go back to.
            if let Some(newer) = list[at..].iter_mut().find(|(_, f, _)| *f == fd) {
                newer.2 = mode;
                return;
            }
            // The terminal may have gone away, and then there is nothing left
            // to restore.
            let _ = back::restore_mode(fd, &mode);
        }
    }
}

/// A pseudo terminal: what is written to the master is typed on the terminal,
/// what the terminal shows is read from the master.
#[derive(Debug)]
pub struct Pty {
    /// The side of the terminal emulator or the SSH server.
    pub master: File,
    /// The terminal that programs see.
    pub slave: File,
}

impl Pty {
    /// A new pseudo terminal.
    pub fn open() -> Result<Pty> {
        let (master, slave) = back::openpty()?;
        Ok(Pty {
            master: File::from(OwnedFd::new(master)),
            slave: File::from(OwnedFd::new(slave)),
        })
    }

    /// The number N of `/dev/pts/N`.
    pub fn number(&self) -> Result<u32> {
        back::pts_number(self.master.as_raw_fd())
    }

    /// The path of the terminal side.
    pub fn path(&self) -> Result<String> {
        Ok(alloc::format!("/dev/pts/{}", self.number()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Errno;
    use crate::io::{Read, Write};
    use crate::time::Duration;

    fn read_some(mut from: &File) -> Vec<u8> {
        assert!(crate::poll::wait_readable(&from, Some(Duration::from_secs(5))).unwrap());
        let mut buf = [0; 128];
        let n = from.read(&mut buf).unwrap();
        buf[..n].to_vec()
    }

    #[test]
    fn pseudo_terminals_have_a_size_and_a_line_discipline() {
        let pty = Pty::open().unwrap();
        assert!(is_terminal(&pty.slave));
        assert!(pty.path().unwrap().starts_with("/dev/pts/"));
        let wanted = WinSize {
            rows: 40,
            cols: 100,
            xpixel: 0,
            ypixel: 0,
        };
        set_size(&pty.master, wanted).unwrap();
        assert_eq!(size(&pty.slave), Ok(wanted));

        let modes = attributes(&pty.slave).unwrap();
        assert_ne!(modes.lflag & crate::abi::tty::ECHO, 0);
        {
            let _raw = RawMode::enable(&pty.slave).unwrap();
            let raw = attributes(&pty.slave).unwrap();
            assert_eq!((raw.iflag, raw.oflag, raw.lflag), (0, 0, 0));
            // A single byte arrives without a newline and without an echo.
            (&pty.master).write_all(b"k").unwrap();
            assert_eq!(read_some(&pty.slave), b"k");
            assert_eq!(bytes_ready(&pty.master), Ok(0), "echoed in raw mode");
            (&pty.slave).write_all(b"a\n").unwrap();
            assert_eq!(read_some(&pty.master), b"a\n");
        }
        assert_eq!(attributes(&pty.slave), Ok(modes));
        (&pty.slave).write_all(b"b\n").unwrap();
        assert_eq!(read_some(&pty.master), b"b\r\n");
    }

    #[test]
    fn guards_dropped_in_any_order_end_in_the_first_mode() {
        let pty = Pty::open().unwrap();
        let cooked = attributes(&pty.slave).unwrap();
        for first_goes_first in [true, false] {
            let first = RawMode::enable(&pty.slave).unwrap();
            let second = RawMode::enable(&pty.slave).unwrap();
            if first_goes_first {
                drop(first);
                assert_eq!(attributes(&pty.slave).unwrap().lflag, 0, "still wanted");
                drop(second);
            } else {
                drop(second);
                assert_eq!(attributes(&pty.slave).unwrap().lflag, 0, "still wanted");
                drop(first);
            }
            assert_eq!(attributes(&pty.slave), Ok(cooked), "{first_goes_first}");
        }
    }

    #[test]
    fn files_are_not_terminals() {
        let null = File::open("/dev/null").unwrap();
        assert!(!is_terminal(&null));
        assert_eq!(size(&null), Err(Errno::ENOTTY));
        assert_eq!(RawMode::enable(&null).err(), Some(Errno::ENOTTY));
    }
}
