//! Work on descriptor numbers, which the shell has to do where `fe-ulib`
//! hands out owned files.

use alloc::collections::BTreeSet;
use core::mem::ManuallyDrop;
use fe_ulib::fs::{self, File, OpenOptions};
use fe_ulib::poll::{AsFd, OwnedFd};
use fe_ulib::prelude::*;
use fe_ulib::{Errno, Result, env, io, poll, process};

/// The shell keeps its own descriptors from this number up, out of the way of
/// the ones scripts name.
const FIRST_PRIVATE: i32 = 60;

/// Data up to this size fits into any pipe without a reader.
const PIPE_SAFE: usize = 4096;

/// A file over a descriptor that stays open when the value is dropped.
pub fn borrow(fd: i32) -> ManuallyDrop<File> {
    // SAFETY: the value is never dropped, so nothing is closed by it. A number
    // that is not open only makes the calls on it fail with EBADF.
    ManuallyDrop::new(File::from(unsafe { OwnedFd::from_raw_fd(fd) }))
}

/// Close a descriptor that belongs to the shell's table.
pub fn close(fd: i32) {
    // SAFETY: callers pass numbers they own and forget them afterwards.
    drop(unsafe { OwnedFd::from_raw_fd(fd) });
}

/// Make `new` a copy of `old`.
pub fn dup2(old: i32, new: i32) -> Result<()> {
    process::dup2(&old, new)
}

/// True if the number names an open descriptor.
pub fn is_open(fd: i32) -> bool {
    borrow(fd).metadata().is_ok()
}

/// Write everything, waiting if the descriptor is not ready.
pub fn write_all(fd: i32, mut data: &[u8]) -> Result<()> {
    use fe_ulib::io::Write;
    let file = borrow(fd);
    while !data.is_empty() {
        match (&*file).write(data) {
            Ok(0) => return Err(Errno::EIO),
            Ok(n) => data = &data[n.min(data.len())..],
            Err(Errno::EINTR) => {}
            Err(Errno::EAGAIN) => match poll::wait_writable(&fd, None) {
                Ok(_) | Err(Errno::EINTR) => {}
                Err(e) => return Err(e),
            },
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Write a line to standard error. There is nobody to tell if that fails.
pub fn warn(line: &str) {
    let mut text = String::with_capacity(line.len() + 1);
    text.push_str(line);
    text.push('\n');
    let _ = write_all(2, text.as_bytes());
}

/// Read once from a descriptor.
pub fn read(fd: i32, buf: &mut [u8]) -> Result<usize> {
    use fe_ulib::io::Read;
    (&*borrow(fd)).read(buf)
}

/// A file that gives `data` when read from its start, with no writer that has
/// to stay around.
pub fn data_file(data: &[u8]) -> Result<File> {
    if data.len() <= PIPE_SAFE {
        let (reader, writer) = io::pipe()?;
        write_all(writer.as_raw_fd(), data)?;
        return Ok(File::from(OwnedFd::from(reader)));
    }
    let dir = env::temp_dir();
    let mut last = Errno::EEXIST;
    for _ in 0..16 {
        let path = format!("{dir}/.sh-{:016x}", fe_ulib::rand::u64());
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path);
        match file {
            Ok(file) => {
                let reader = write_all(file.as_raw_fd(), data).and_then(|()| File::open(&path));
                // The descriptor keeps the contents after the name is gone.
                let removed = fs::remove_file(&path);
                let reader = reader?;
                removed?;
                return Ok(reader);
            }
            Err(e) => last = e,
        }
        if last != Errno::EEXIST {
            break;
        }
    }
    Err(last)
}

/// Which descriptor numbers are in use, by whom.
#[derive(Debug, Default)]
pub struct Descriptors {
    /// Open descriptors that scripts and children see.
    pub user: BTreeSet<i32>,
    private: BTreeSet<i32>,
}

impl Descriptors {
    /// Note what this process was started with.
    pub fn inherited() -> Descriptors {
        Descriptors {
            user: (0..10).filter(|&fd| is_open(fd)).collect(),
            private: BTreeSet::new(),
        }
    }

    /// Choose a free private number.
    pub fn reserve(&mut self) -> i32 {
        let mut fd = FIRST_PRIVATE;
        while self.private.contains(&fd) || self.user.contains(&fd) {
            fd += 1;
        }
        self.private.insert(fd);
        fd
    }

    /// Copy `fd` to a private number.
    pub fn save(&mut self, fd: i32) -> Result<i32> {
        let slot = self.reserve();
        match dup2(fd, slot) {
            Ok(()) => Ok(slot),
            Err(e) => {
                self.private.remove(&slot);
                Err(e)
            }
        }
    }

    /// Move an open file to a private number.
    pub fn keep(&mut self, file: File) -> Result<i32> {
        self.save(file.as_raw_fd())
    }

    /// Give a private number back and close it.
    pub fn release(&mut self, slot: i32) {
        if self.private.remove(&slot) {
            close(slot);
        }
    }
}
