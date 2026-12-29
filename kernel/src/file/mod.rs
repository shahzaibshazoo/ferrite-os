//! What descriptors refer to.
//!
//! A descriptor is a number in the table of a process. It leads to an [`OpenFile`], which has the
//! position and the flags and may be shared by several descriptors and processes. That leads to
//! the object itself, a [`File`]: a file on a disk, a pipe, a terminal, a socket or a device.

pub mod calls;
pub mod pipe;
pub mod proc;
pub mod tree;

use crate::mm::space::AddressSpace;
use crate::net::Socket;
use crate::sync::{Sleep, SleepLock, SpinLock, WaitQueue};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};
use fe_abi::fs::{FileType, POLLIN, POLLOUT, Stat, open};
use fe_abi::{Errno, Result};
use tree::Node;

/// An object behind a descriptor. When the last descriptor is closed the object is dropped, in a thread
/// that may sleep.
///
/// Calls that can wait get a [`Sleep`] that says how long. Pass it on to [`WaitQueue::wait_io`]. For a
/// descriptor set to NONBLOCK it is [`Sleep::NOT`] and leads to EAGAIN without further work.
pub trait File: Send + Sync {
    fn stat(&self) -> Result<Stat>;

    /// Reads at most `buf.len()` bytes, at least one unless the end is reached. Objects with positions
    /// read at `at` and move it on, others ignore it.
    fn read(&self, _at: &mut u64, _buf: &mut [u8], _how: Sleep) -> Result<usize> {
        Err(Errno::EINVAL)
    }

    /// Writes some of the bytes, at least one. The caller comes back with the rest.
    fn write(&self, _at: &mut u64, _buf: &[u8], _how: Sleep) -> Result<usize> {
        Err(Errno::EINVAL)
    }

    /// Size, for objects with positions. All others say ESPIPE.
    fn size(&self) -> Result<u64> {
        Err(Errno::ESPIPE)
    }

    /// Directory records, see [`fe_vfs::Node::readdir`].
    fn read_dir(&self, _at: &mut u64, _buf: &mut [u8]) -> Result<usize> {
        Err(Errno::ENOTDIR)
    }

    fn truncate(&self, _size: u64) -> Result<()> {
        Err(Errno::EINVAL)
    }

    fn sync(&self) -> Result<()> {
        Err(Errno::EINVAL)
    }

    /// `argument` is a pointer into `space` for all requests of `fe_abi::tty`.
    /// `flags` holds the open access flags of the descriptor (`open::READ`, `open::WRITE`, ...).
    fn ioctl(
        &self,
        _request: usize,
        _argument: usize,
        _space: &AddressSpace,
        _flags: u32,
    ) -> Result<usize> {
        Err(Errno::ENOTTY)
    }

    /// What holds right now: POLLIN, POLLOUT, POLLERR, POLLHUP. Must not sleep, spin locks are fine.
    fn poll(&self) -> u16 {
        POLLIN | POLLOUT
    }

    /// Queues that are woken after each change of what `poll` returns. Objects that are always ready have none.
    fn queues(&self) -> [Option<&WaitQueue>; 3] {
        [None, None, None]
    }

    fn socket(&self) -> Option<&dyn Socket> {
        None
    }

    /// Controlling terminal handle that does not pin an open slave file description.
    fn controlling_terminal(&self) -> Option<Arc<dyn Terminal>> {
        None
    }
}

/// What job control needs from a terminal.
pub trait Terminal: Send + Sync {
    /// Becomes the controlling terminal of a session, with `group` in the foreground.
    /// EPERM when it belongs to another session.
    fn acquire(&self, session: i32, group: i32) -> Result<()>;
    /// The session has ended.
    fn release(&self, session: i32);
    /// Group that may read and gets the signals of the keyboard, 0 for none.
    fn foreground(&self) -> i32;
    fn set_foreground(&self, group: i32);
    /// Opens a fresh tracked terminal file description for `/dev/tty`.
    fn open_controlling(&self) -> Result<Arc<dyn File>>;
    /// Checks whether the current process may place a group in the foreground of `session`.
    fn may_set_foreground(&self, session: i32, group: i32) -> Result<()>;
}

/// An open object with its position and flags.
pub struct OpenFile {
    object: Arc<dyn File>,
    /// For devices, the node in /dev they were opened through.
    node: Option<Node>,
    flags: AtomicU32,
    /// Locked while a call uses it, but only for objects that have positions.
    position: SleepLock<u64>,
}

impl OpenFile {
    pub fn new(object: Arc<dyn File>, flags: u32) -> Arc<OpenFile> {
        Self::with_node(object, flags, None)
    }

    pub fn with_node(object: Arc<dyn File>, flags: u32, node: Option<Node>) -> Arc<OpenFile> {
        Arc::new(OpenFile {
            object,
            node,
            flags: AtomicU32::new(flags),
            position: SleepLock::new(0),
        })
    }

    pub fn object(&self) -> &Arc<dyn File> {
        &self.object
    }

    pub fn flags(&self) -> u32 {
        self.flags.load(Ordering::Relaxed)
    }

    pub fn set_nonblocking(&self, on: bool) {
        if on {
            self.flags.fetch_or(open::NONBLOCK, Ordering::Relaxed);
        } else {
            self.flags.fetch_and(!open::NONBLOCK, Ordering::Relaxed);
        }
    }

    /// How a call on this descriptor waits.
    pub fn how(&self) -> Sleep {
        if self.flags() & open::NONBLOCK != 0 {
            Sleep::NOT
        } else {
            Sleep::INTERRUPTIBLE
        }
    }

    /// EBADF unless the file was opened for this, READ or WRITE.
    pub fn need(&self, flag: u32) -> Result<()> {
        if self.flags() & flag == 0 {
            return Err(Errno::EBADF);
        }
        Ok(())
    }

    pub fn stat(&self) -> Result<Stat> {
        match &self.node {
            Some(n) => {
                let mut s = n.stat()?;
                if matches!(s.kind, FileType::BlockDev | FileType::CharDev)
                    && let Ok(size) = self.object.size()
                {
                    s.size = size;
                }
                Ok(s)
            }
            None => self.object.stat(),
        }
    }

    pub fn socket(&self) -> Result<&dyn Socket> {
        self.object.socket().ok_or(Errno::ENOTSOCK)
    }
}

struct Slot {
    file: Arc<OpenFile>,
    close_on_exec: bool,
}

struct Table {
    slots: Vec<Option<Slot>>,
    used: usize,
    reserved: usize,
}

impl Table {
    fn alloc_index(&mut self) -> usize {
        match self.slots.iter().position(Option::is_none) {
            Some(i) => i,
            None => {
                self.slots.push(None);
                self.slots.len() - 1
            }
        }
    }
}

/// A reserved descriptor place that returns to the table unless [`FdSlot::fill`] consumes it.
pub struct FdSlot<'a> {
    table: &'a Descriptors,
    active: bool,
}

impl FdSlot<'_> {
    /// Places `file` at the lowest free descriptor number.
    pub fn fill(mut self, file: Arc<OpenFile>, close_on_exec: bool) -> i32 {
        let mut t = self.table.table.lock();
        self.active = false;
        t.reserved -= 1;
        let i = t.alloc_index();
        t.slots[i] = Some(Slot {
            file,
            close_on_exec,
        });
        t.used += 1;
        i as i32
    }
}

impl Drop for FdSlot<'_> {
    fn drop(&mut self) {
        if self.active {
            self.table.table.lock().reserved -= 1;
        }
    }
}

/// Descriptor table of a process. Files are dropped after the lock is released, because closing may sleep.
pub struct Descriptors {
    table: SpinLock<Table>,
}

impl Descriptors {
    pub const MAX: usize = 1024;

    pub fn new() -> Descriptors {
        Descriptors {
            table: SpinLock::new(Table {
                slots: Vec::new(),
                used: 0,
                reserved: 0,
            }),
        }
    }

    pub fn get(&self, fd: i32) -> Result<Arc<OpenFile>> {
        let t = self.table.lock();
        usize::try_from(fd)
            .ok()
            .and_then(|i| t.slots.get(i)?.as_ref())
            .map(|s| s.file.clone())
            .ok_or(Errno::EBADF)
    }

    /// Reserves a descriptor place before work that creates or changes a file.
    pub fn reserve(&self) -> Result<FdSlot<'_>> {
        let mut t = self.table.lock();
        if t.used + t.reserved >= Self::MAX {
            return Err(Errno::EMFILE);
        }
        t.reserved += 1;
        Ok(FdSlot {
            table: self,
            active: true,
        })
    }

    /// Lowest free number.
    pub fn add(&self, file: Arc<OpenFile>, close_on_exec: bool) -> Result<i32> {
        let slot = Slot {
            file,
            close_on_exec,
        };
        let mut t = self.table.lock();
        if t.used + t.reserved >= Self::MAX {
            drop(t);
            drop(slot);
            return Err(Errno::EMFILE);
        }
        let i = t.alloc_index();
        t.slots[i] = Some(slot);
        t.used += 1;
        Ok(i as i32)
    }

    /// Uses a given number and closes what it was before.
    pub fn put(&self, fd: i32, file: Arc<OpenFile>, close_on_exec: bool) -> Result<()> {
        let i = usize::try_from(fd)
            .ok()
            .filter(|&i| i < Self::MAX)
            .ok_or(Errno::EBADF)?;
        let slot = Slot {
            file,
            close_on_exec,
        };
        let old = {
            let mut t = self.table.lock();
            let replacing = t.slots.get(i).is_some_and(Option::is_some);
            if !replacing && t.used + t.reserved >= Self::MAX {
                drop(t);
                drop(slot);
                return Err(Errno::EMFILE);
            }
            if t.slots.len() <= i {
                t.slots.resize_with(i + 1, || None);
            }
            let prev = t.slots[i].replace(slot);
            if prev.is_none() {
                t.used += 1;
            }
            prev
        };
        drop(old);
        Ok(())
    }

    /// Takes a descriptor out of the table. The file is closed when the caller drops it.
    pub fn remove(&self, fd: i32) -> Result<Arc<OpenFile>> {
        let mut t = self.table.lock();
        let taken = usize::try_from(fd)
            .ok()
            .and_then(|i| t.slots.get_mut(i)?.take())
            .map(|s| s.file)
            .ok_or(Errno::EBADF)?;
        t.used -= 1;
        Ok(taken)
    }

    pub fn close_on_exec(&self, fd: i32) -> Result<bool> {
        let t = self.table.lock();
        usize::try_from(fd)
            .ok()
            .and_then(|i| t.slots.get(i)?.as_ref())
            .map(|s| s.close_on_exec)
            .ok_or(Errno::EBADF)
    }

    pub fn set_close_on_exec(&self, fd: i32, on: bool) -> Result<()> {
        let mut t = self.table.lock();
        usize::try_from(fd)
            .ok()
            .and_then(|i| t.slots.get_mut(i)?.as_mut())
            .map(|s| s.close_on_exec = on)
            .ok_or(Errno::EBADF)
    }

    pub fn clear(&self) {
        let old = {
            let mut t = self.table.lock();
            t.used = 0;
            core::mem::take(&mut t.slots)
        };
        drop(old);
    }
}
