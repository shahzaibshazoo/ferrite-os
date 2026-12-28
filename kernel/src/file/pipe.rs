//! Pipes: bytes from one end to the other through a buffer.

use super::File;
use crate::mm::{PAGE_SIZE, frame};
use crate::sync::{PollSet, Sleep, SpinLock, WaitQueue};
use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;
use fe_abi::fs::{FileType, POLLERR, POLLHUP, POLLIN, POLLOUT, Stat};
use fe_abi::{Errno, Result};

const CAPACITY: usize = 64 << 10;
/// Writes up to this size arrive in one piece.
const ATOMIC: usize = 4096;
/// Matches the kernel frame reserve so pipe buffers cannot drain it.
const RESERVE_PAGES: usize = 2048;
/// Total pipe buffer bytes one unprivileged user may hold across all pipes and local sockets.
pub(crate) const MAX_USER_BYTES: usize = 4 << 20;

/// Allocated pipe buffer bytes per non-root real user id, sorted by uid.
static USER_BYTES: SpinLock<Vec<(u32, usize)>> = SpinLock::new(Vec::new());
/// Serializes pipe buffer growth across reserve check, quota charge, and allocation.
/// Lock order: `Pipe::state` -> `GROW_LOCK` -> `USER_BYTES` -> `frame::MAIN`.
static GROW_LOCK: SpinLock<()> = SpinLock::new(());
/// Woken when any pipe releases per-user quota (on empty drain, reader close, transfer, or drop).
static QUOTA_FREED: WaitQueue = WaitQueue::new();

pub(crate) fn quota_queue() -> &'static WaitQueue {
    &QUOTA_FREED
}

fn charge_user(owner: Option<u32>, delta: usize) -> Result<()> {
    let Some(uid) = owner else { return Ok(()) };
    if delta == 0 {
        return Ok(());
    }
    let mut table = USER_BYTES.lock();
    match table.binary_search_by_key(&uid, |&(u, _)| u) {
        Ok(i) => {
            let next = table[i].1.checked_add(delta).ok_or(Errno::ENOMEM)?;
            if next > MAX_USER_BYTES {
                return Err(Errno::ENOMEM);
            }
            table[i].1 = next;
        }
        Err(i) => {
            if delta > MAX_USER_BYTES {
                return Err(Errno::ENOMEM);
            }
            table.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
            table.insert(i, (uid, delta));
        }
    }
    Ok(())
}

fn release_user(owner: Option<u32>, bytes: usize) {
    let Some(uid) = owner else { return };
    if bytes == 0 {
        return;
    }
    let mut table = USER_BYTES.lock();
    if let Ok(i) = table.binary_search_by_key(&uid, |&(u, _)| u) {
        table[i].1 = table[i].1.saturating_sub(bytes);
        if table[i].1 == 0 {
            table.remove(i);
        }
    }
}

pub(crate) fn user_bytes(uid: u32) -> usize {
    let table = USER_BYTES.lock();
    table
        .binary_search_by_key(&uid, |&(u, _)| u)
        .map_or(0, |i| table[i].1)
}

struct State {
    data: VecDeque<u8>,
    /// Exact bytes currently charged in `USER_BYTES` under `charged_uid`.
    charged: usize,
    charged_uid: Option<u32>,
    reader: bool,
    writer: bool,
}

/// The buffer with its two sides. Also carries one direction of a local socket.
pub struct Pipe {
    /// Fallback uid for kernel tests without a current user process.
    owner: Option<u32>,
    state: SpinLock<State>,
    /// Woken when data arrives or the writer goes away.
    pub filled: WaitQueue,
    /// Woken when there is room again or the reader goes away.
    pub drained: WaitQueue,
}

impl Pipe {
    pub fn new() -> Arc<Pipe> {
        let owner = crate::user::current().map(|p| p.identity().real_uid);
        Self::new_for(owner)
    }

    pub(crate) fn new_for(owner: Option<u32>) -> Arc<Pipe> {
        Arc::new(Pipe {
            owner,
            state: SpinLock::new(State {
                data: VecDeque::new(),
                charged: 0,
                charged_uid: None,
                reader: true,
                writer: true,
            }),
            filled: WaitQueue::new(),
            drained: WaitQueue::new(),
        })
    }

    /// Real uid subject to the unprivileged 4 MiB pipe quota (`None` for root / kernel).
    fn effective_uid(&self) -> Option<u32> {
        let uid = crate::user::current()
            .map(|p| p.identity().real_uid)
            .or(self.owner)?;
        (uid != 0).then_some(uid)
    }

    /// Bytes waiting to be read.
    pub fn len(&self) -> usize {
        self.state.lock().data.len()
    }

    /// Returns 0 at the end: nothing is left and one side was closed.
    pub fn read(&self, buf: &mut [u8], how: Sleep) -> Result<usize> {
        let mut drained_empty: Option<(VecDeque<u8>, Option<u32>, usize)> = None;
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
            if s.data.is_empty() && (s.data.capacity() > 0 || s.charged > 0) {
                drained_empty = Some((
                    core::mem::take(&mut s.data),
                    s.charged_uid.take(),
                    core::mem::take(&mut s.charged),
                ));
            }
            Some(n)
        })?;
        if let Some((old, uid, freed)) = drained_empty {
            drop(old);
            if freed > 0 {
                release_user(uid, freed);
                QUOTA_FREED.wake_all();
            }
        }
        if n > 0 {
            self.drained.wake_all();
        }
        Ok(n)
    }

    /// Single non-blocking attempt to write into the pipe. Returns `(None, _)` when the caller must
    /// wait for room or per-user quota, and `(Some(res), wake_quota)` when an outcome is ready.
    fn try_write_once(&self, buf: &[u8]) -> (Option<Result<usize>>, bool) {
        let mut wake_quota = false;
        let outcome = {
            let mut s = self.state.lock();
            if !s.reader || !s.writer {
                return (Some(Err(Errno::EPIPE)), false);
            }
            if buf.is_empty() {
                return (Some(Ok(0)), false);
            }
            let used = s.data.len();
            let cap_room = CAPACITY - used;
            if cap_room == 0 || (buf.len() <= ATOMIC && cap_room < buf.len()) {
                return (None, false);
            }
            let cap = s.data.capacity();
            let buf_room = cap.saturating_sub(used);
            let want = cap_room.min(buf.len());
            if buf_room >= want {
                s.data.extend(&buf[..want]);
                return (Some(Ok(want)), false);
            }

            let writer_uid = self.effective_uid();
            let desired = (cap * 2)
                .clamp(ATOMIC, CAPACITY)
                .max(used + want)
                .next_power_of_two()
                .min(CAPACITY);

            let _grow = GROW_LOCK.lock();

            let max_quota_cap = match writer_uid {
                None => CAPACITY,
                Some(uid) => {
                    let current = user_bytes(uid);
                    let rem = MAX_USER_BYTES.saturating_sub(current);
                    if s.charged_uid == Some(uid) {
                        s.charged.saturating_add(rem).min(CAPACITY)
                    } else {
                        rem.min(CAPACITY)
                    }
                }
            };

            let avail_pages = if frame::is_short() {
                0
            } else {
                frame::stats().1.saturating_sub(RESERVE_PAGES)
            };
            let max_reserve_cap = (avail_pages.saturating_mul(PAGE_SIZE)).min(CAPACITY);

            let mut target = desired;
            while target > max_quota_cap || target > max_reserve_cap {
                target /= 2;
                if target < ATOMIC || target <= cap {
                    target = 0;
                    break;
                }
            }

            let min_needed_cap = if buf.len() <= ATOMIC {
                (used + buf.len()).next_power_of_two().max(ATOMIC)
            } else {
                0
            };

            if target == 0 || (buf.len() <= ATOMIC && target < min_needed_cap) {
                if buf.len() > ATOMIC && buf_room > 0 {
                    s.data.extend(&buf[..buf_room]);
                    return (Some(Ok(buf_room)), false);
                }
                let min_growth_cap = if buf.len() <= ATOMIC {
                    min_needed_cap
                } else {
                    (cap * 2).clamp(ATOMIC, CAPACITY)
                };
                if max_quota_cap < min_growth_cap {
                    return (None, false);
                }
                return (Some(Err(Errno::ENOMEM)), false);
            }

            let charge_delta = match writer_uid {
                None => 0,
                Some(uid) if s.charged_uid == Some(uid) => target.saturating_sub(s.charged),
                Some(_) => target,
            };
            if charge_delta > 0 && charge_user(writer_uid, charge_delta).is_err() {
                if buf.len() > ATOMIC && buf_room > 0 {
                    s.data.extend(&buf[..buf_room]);
                    return (Some(Ok(buf_room)), false);
                }
                return (None, false);
            }

            if s.data.try_reserve_exact(target - used).is_err() {
                if charge_delta > 0 {
                    release_user(writer_uid, charge_delta);
                }
                if buf.len() > ATOMIC && buf_room > 0 {
                    s.data.extend(&buf[..buf_room]);
                    return (Some(Ok(buf_room)), false);
                }
                return (Some(Err(Errno::ENOMEM)), false);
            }

            if let Some(uid) = writer_uid {
                if s.charged_uid == Some(uid) {
                    s.charged += charge_delta;
                } else {
                    let old_uid = s.charged_uid.replace(uid);
                    let old_charged = core::mem::replace(&mut s.charged, target);
                    if old_charged > 0 {
                        release_user(old_uid, old_charged);
                        wake_quota = true;
                    }
                }
            }

            let new_room = s.data.capacity().saturating_sub(used).min(cap_room);
            let n = want.min(new_room);
            s.data.extend(&buf[..n]);
            Some(Ok(n))
        };
        (outcome, wake_quota)
    }

    /// Writes some of the bytes, all of them when there are few. EPIPE when nobody can read them.
    pub fn write(&self, buf: &[u8], how: Sleep) -> Result<usize> {
        let (first, mut wake_quota) = self.try_write_once(buf);
        let n = match first {
            Some(r) => {
                if wake_quota {
                    QUOTA_FREED.wake_all();
                }
                r?
            }
            None => {
                if how.deadline == 0 {
                    return Err(Errno::EAGAIN);
                }
                let mut result = None;
                let mut set = PollSet::new([&self.drained, &QUOTA_FREED].into_iter());
                let wait_res = set
                    .wait_until(how, || {
                        let (r, wq) = self.try_write_once(buf);
                        wake_quota |= wq;
                        result = r;
                        result.is_some()
                    })
                    .map_err(|e| match e {
                        Errno::ETIMEDOUT => Errno::EAGAIN,
                        e => e,
                    });
                if wake_quota {
                    QUOTA_FREED.wake_all();
                }
                wait_res?;
                result.ok_or(Errno::EIO)??
            }
        };
        if n > 0 {
            self.filled.wake_all();
        }
        Ok(n)
    }

    pub fn close_reader(&self) {
        let (old, uid, freed) = {
            let mut s = self.state.lock();
            s.reader = false;
            (
                core::mem::take(&mut s.data),
                s.charged_uid.take(),
                core::mem::take(&mut s.charged),
            )
        };
        drop(old);
        if freed > 0 {
            release_user(uid, freed);
            QUOTA_FREED.wake_all();
        }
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

    /// Whether an `ATOMIC` write will not block, and whether anybody will read.
    pub fn writable(&self) -> (bool, bool) {
        let writer_uid = self.effective_uid();
        let s = self.state.lock();
        let open = s.reader && s.writer;
        if !open {
            return (false, false);
        }
        let used = s.data.len();
        if CAPACITY - used < ATOMIC {
            return (false, true);
        }
        let cap = s.data.capacity();
        if cap.saturating_sub(used) >= ATOMIC {
            return (true, true);
        }
        let Some(uid) = writer_uid else {
            return (true, true);
        };
        let min_target = (used + ATOMIC).next_power_of_two().min(CAPACITY);
        let needed_extra = if s.charged_uid == Some(uid) {
            min_target.saturating_sub(s.charged)
        } else {
            min_target
        };
        let current = user_bytes(uid);
        (current.saturating_add(needed_extra) <= MAX_USER_BYTES, true)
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

impl Drop for Pipe {
    fn drop(&mut self) {
        let s = self.state.get_mut();
        let old = core::mem::take(&mut s.data);
        let uid = s.charged_uid.take();
        let freed = core::mem::take(&mut s.charged);
        drop(old);
        if freed > 0 {
            release_user(uid, freed);
            QUOTA_FREED.wake_all();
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

    fn queues(&self) -> [Option<&WaitQueue>; 3] {
        [Some(&self.0.filled), None, None]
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

    fn queues(&self) -> [Option<&WaitQueue>; 3] {
        [Some(&self.0.drained), Some(&QUOTA_FREED), None]
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.0.close_writer();
    }
}
