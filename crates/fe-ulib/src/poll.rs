//! File descriptors and waiting for them.

use core::time::Duration;

pub use crate::abi::fs::{POLLERR, POLLHUP, POLLIN, POLLNVAL, POLLOUT, PollFd};

use crate::abi::fs::open;
use crate::{Errno, Result, back};

/// The number of a file descriptor.
pub type RawFd = i32;

/// Something that stands for an open descriptor.
pub trait AsFd {
    /// The descriptor number. It stays owned by `self`.
    fn as_raw_fd(&self) -> RawFd;
}

impl AsFd for RawFd {
    fn as_raw_fd(&self) -> RawFd {
        *self
    }
}

impl<T: AsFd + ?Sized> AsFd for &T {
    fn as_raw_fd(&self) -> RawFd {
        (**self).as_raw_fd()
    }
}

/// A descriptor that is closed when dropped.
#[derive(Debug)]
pub struct OwnedFd(RawFd);

impl OwnedFd {
    /// Take ownership of a descriptor.
    ///
    /// # Safety
    /// `fd` is open and nothing else is going to close it.
    pub unsafe fn from_raw_fd(fd: RawFd) -> OwnedFd {
        OwnedFd(fd)
    }

    pub(crate) fn new(fd: RawFd) -> OwnedFd {
        OwnedFd(fd)
    }

    /// Give up ownership without closing.
    pub fn into_raw_fd(self) -> RawFd {
        let fd = self.0;
        core::mem::forget(self);
        fd
    }

    /// A second descriptor for the same open file or socket.
    pub fn try_clone(&self) -> Result<OwnedFd> {
        back::dup(self.0).map(OwnedFd)
    }
}

impl AsFd for OwnedFd {
    fn as_raw_fd(&self) -> RawFd {
        self.0
    }
}

impl Drop for OwnedFd {
    fn drop(&mut self) {
        // The descriptor is gone afterwards even if close reports an error,
        // and there is nobody left to tell.
        let _ = back::close(self.0);
    }
}

/// A [`PollFd`] that asks for `events` (`POLLIN`, `POLLOUT`) on `fd`.
pub fn pollfd(fd: &impl AsFd, events: u16) -> PollFd {
    PollFd {
        fd: fd.as_raw_fd(),
        events,
        revents: 0,
    }
}

/// A timeout as the kernel takes it. `None` and very long durations wait for
/// ever or nearly so.
pub(crate) fn timeout_ns(timeout: Option<Duration>) -> u64 {
    match timeout {
        None => u64::MAX,
        Some(d) => u64::try_from(d.as_nanos()).map_or(u64::MAX - 1, |n| n.min(u64::MAX - 1)),
    }
}

/// Wait until one of the descriptors is ready, a signal set to notify arrives
/// (`EINTR`) or the time is up. Returns how many have a non zero `revents`,
/// which is 0 after a timeout. `None` waits for ever.
pub fn poll(fds: &mut [PollFd], timeout: Option<Duration>) -> Result<usize> {
    back::poll(fds, timeout_ns(timeout))
}

/// Wait for one descriptor. True if reading (or accepting) will not block,
/// false after a timeout. A hang-up or an error counts as ready, because the
/// next call reports it.
pub fn wait_readable(fd: &impl AsFd, timeout: Option<Duration>) -> Result<bool> {
    let mut fds = [pollfd(fd, POLLIN)];
    ready(&mut fds, timeout)
}

/// The same for writing.
pub fn wait_writable(fd: &impl AsFd, timeout: Option<Duration>) -> Result<bool> {
    let mut fds = [pollfd(fd, POLLOUT)];
    ready(&mut fds, timeout)
}

fn ready(fds: &mut [PollFd; 1], timeout: Option<Duration>) -> Result<bool> {
    let n = poll(fds, timeout)?;
    if n > 0 && fds[0].revents & POLLNVAL != 0 {
        return Err(Errno::EBADF);
    }
    Ok(n > 0)
}

/// Make reads and writes on the descriptor return `EAGAIN` instead of waiting.
/// The setting is shared by every copy of the descriptor.
pub fn set_nonblocking(fd: &impl AsFd, nonblocking: bool) -> Result<()> {
    let (set, clear) = if nonblocking {
        (open::NONBLOCK, 0)
    } else {
        (0, open::NONBLOCK)
    };
    back::fdflags(fd.as_raw_fd(), set, clear).map(drop)
}
