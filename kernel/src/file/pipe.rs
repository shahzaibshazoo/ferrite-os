//! Pipes: bytes from one end to the other through a buffer.

use super::File;
use crate::sync::{Sleep, SpinLock, WaitQueue};
use alloc::collections::VecDeque;
use alloc::sync::Arc;
use fe_abi::fs::{FileType, POLLERR, POLLHUP, POLLIN, POLLOUT, Stat};
use fe_abi::{Errno, Result};

const CAPACITY: usize = 64 << 10;
/// Writes up to this size arrive in one piece.
const ATOMIC: usize = 4096;

struct State {
    data: VecDeque<u8>,
    reader: bool,
    writer: bool,
}

/// The buffer with its two sides. Also carries one direction of a local socket.
pub struct Pipe {
    state: SpinLock<State>,
    /// Woken when data arrives or the writer goes away.
    pub filled: WaitQueue,
    /// Woken when there is room again or the reader goes away.
    pub drained: WaitQueue,
}

impl Pipe {
    pub fn new() -> Arc<Pipe> {
        Arc::new(Pipe {
            state: SpinLock::new(State {
                data: VecDeque::new(),
                reader: true,
                writer: true,
            }),
            filled: WaitQueue::new(),
            drained: WaitQueue::new(),
        })
    }

    /// Bytes waiting to be read.
    pub fn len(&self) -> usize {
        self.state.lock().data.len()
    }

    /// Returns 0 at the end: nothing is left and one side was closed.
    pub fn read(&self, buf: &mut [u8], how: Sleep) -> Result<usize> {
        let n = self.filled.wait_io(how, || {
            let mut s = self.state.lock();
            if s.data.is_empty() {
                return (!s.writer || !s.reader).then_some(0);
            }
            let n = buf.len().min(s.data.len());
            let (a, b) = s.data.as_slices();
            let first = n.min(a.len());
            buf[..first].copy_from_slice(&a[..first]);
            buf[first..n].copy_from_slice(&b[..n - first]);
            s.data.drain(..n);
            Some(n)
        })?;
        if n > 0 {
            self.drained.wake_all();
        }
        Ok(n)
    }

    /// Writes some of the bytes, all of them when there are few. EPIPE when nobody can read them.
    pub fn write(&self, buf: &[u8], how: Sleep) -> Result<usize> {
        let n = self.drained.wait_io(how, || {
            let mut s = self.state.lock();
            if !s.reader || !s.writer {
                return Some(Err(Errno::EPIPE));
            }
            let used = s.data.len();
            let room = CAPACITY - used;
            if room == 0 || (buf.len() <= ATOMIC && room < buf.len()) {
                return None;
            }
            let n = room.min(buf.len());
            if s.data.capacity() - used < n {
                let size = (s.data.capacity() * 2)
                    .clamp(ATOMIC, CAPACITY)
                    .max(used + n);
                if s.data.try_reserve_exact(size - used).is_err() {
                    return Some(Err(Errno::ENOMEM));
                }
            }
            s.data.extend(&buf[..n]);
            Some(Ok(n))
        })??;
        self.filled.wake_all();
        Ok(n)
    }

    pub fn close_reader(&self) {
        let old = {
            let mut s = self.state.lock();
            s.reader = false;
            core::mem::take(&mut s.data)
        };
        drop(old);
        self.drained.wake_all();
        self.filled.wake_all();
    }

    pub fn close_writer(&self) {
        self.state.lock().writer = false;
        self.filled.wake_all();
        self.drained.wake_all();
    }

    /// Whether there is data, and whether more can come.
    pub fn readable(&self) -> (bool, bool) {
        let s = self.state.lock();
        (!s.data.is_empty(), s.writer && s.reader)
    }

    /// Whether there is room, and whether anybody will read.
    pub fn writable(&self) -> (bool, bool) {
        let s = self.state.lock();
        (CAPACITY - s.data.len() >= ATOMIC, s.reader && s.writer)
    }

    fn stat(&self) -> Stat {
        Stat {
            size: self.len() as u64,
            mode: 0o600,
            nlink: 1,
            kind: FileType::Pipe,
            ..Stat::default()
        }
    }
}

pub struct Reader(Arc<Pipe>);
pub struct Writer(Arc<Pipe>);

/// The reading and the writing end.
pub fn new() -> (Arc<Reader>, Arc<Writer>) {
    let p = Pipe::new();
    (Arc::new(Reader(p.clone())), Arc::new(Writer(p)))
}

impl File for Reader {
    fn stat(&self) -> Result<Stat> {
        Ok(self.0.stat())
    }

    fn read(&self, _at: &mut u64, buf: &mut [u8], how: Sleep) -> Result<usize> {
        self.0.read(buf, how)
    }

    fn poll(&self) -> u16 {
        let (data, more) = self.0.readable();
        (if data { POLLIN } else { 0 }) | if more { 0 } else { POLLHUP }
    }

    fn queues(&self) -> [Option<&WaitQueue>; 2] {
        [Some(&self.0.filled), None]
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.0.close_reader();
    }
}

impl File for Writer {
    fn stat(&self) -> Result<Stat> {
        Ok(self.0.stat())
    }

    fn write(&self, _at: &mut u64, buf: &[u8], how: Sleep) -> Result<usize> {
        self.0.write(buf, how)
    }

    fn poll(&self) -> u16 {
        match self.0.writable() {
            (_, false) => POLLERR | POLLOUT,
            (true, true) => POLLOUT,
            (false, true) => 0,
        }
    }

    fn queues(&self) -> [Option<&WaitQueue>; 2] {
        [Some(&self.0.drained), None]
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.0.close_writer();
    }
}
