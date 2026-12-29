//! Local sockets: byte streams between programs on this machine. The listening side has a name.

use super::Socket;
use crate::file::File;
use crate::file::pipe::{self, Pipe};
use crate::sync::{Once, Sleep, SleepLock, SpinLock, WaitQueue};
use crate::time::now_ns;
use crate::user;
use alloc::collections::{BTreeMap, BTreeSet, VecDeque};
use alloc::string::String;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicU64, Ordering};
use fe_abi::fs::{FileType, POLLHUP, POLLIN, POLLOUT, Stat};
use fe_abi::net::*;
use fe_abi::{Errno, Result};

/// Names in use: owner real UID and optional listener (missing between BIND and LISTEN).
type NameEntry = (u32, Option<Arc<Listener>>);
static NAMES: SpinLock<BTreeMap<String, NameEntry>> = SpinLock::new(BTreeMap::new());
/// Names that root has used. Nobody else gets them, or a program could pose as a system service
/// while that restarts. Only root can make this grow.
static SYSTEM_NAMES: SpinLock<BTreeSet<String>> = SpinLock::new(BTreeSet::new());

/// Total non-root names and per-UID cap.
const MAX_NAMES: usize = 2048;
const MAX_USER_NAMES: usize = 128;

/// A name in use, free again when this is dropped.
struct Name(String);

impl Drop for Name {
    fn drop(&mut self) {
        // The listener is dropped after the lock is released.
        let gone = NAMES.lock().remove(&self.0);
        if let Some((_, Some(l))) = gone {
            l.close();
        }
    }
}

struct Waiting {
    ends: VecDeque<End>,
    limit: usize,
    open: bool,
}

/// A listening socket.
struct Listener {
    address: SockAddr,
    uid: u32,
    waiting: SpinLock<Waiting>,
    arrived: WaitQueue,
    room: WaitQueue,
}

impl Listener {
    fn close(&self) {
        let ends = {
            let mut w = self.waiting.lock();
            w.open = false;
            core::mem::take(&mut w.ends)
        };
        drop(ends);
        self.arrived.wake_all();
        self.room.wake_all();
    }
}

/// One side of a connection.
struct End {
    input: Arc<Pipe>,
    output: Arc<Pipe>,
    local: SockAddr,
    peer: SockAddr,
    peer_uid: u32,
}

impl Drop for End {
    fn drop(&mut self) {
        self.input.close_reader();
        self.output.close_writer();
    }
}

enum Role {
    Listener(Arc<Listener>),
    Stream(End),
}

pub struct LocalSocket {
    /// The name from BIND. Held during calls that change what the socket is.
    name: SleepLock<Option<Name>>,
    role: Once<Role>,
    /// SO_RCVTIMEO in milliseconds, 0 for none.
    receive_ms: AtomicU64,
}

const NO_NAME: SockAddr = SockAddr {
    family: AF_LOCAL as u16,
    port: 0,
    ip: [0; 4],
    name_len: 0,
    name: [0; 52],
};

pub fn create(kind: u32) -> Result<Arc<dyn File>> {
    if kind != SOCK_STREAM {
        return Err(Errno::EPROTONOSUPPORT);
    }
    Ok(LocalSocket::new())
}

fn uid() -> u32 {
    user::current().map_or(0, |p| p.identity().cred.uid)
}

/// The name in an address, checked.
fn name_of(a: &SockAddr) -> Result<&str> {
    if a.family as u32 != AF_LOCAL {
        return Err(Errno::EAFNOSUPPORT);
    }
    let name = a.local_name();
    if name.is_empty() || name.len() != a.name_len as usize || name.chars().any(char::is_control) {
        return Err(Errno::EINVAL);
    }
    Ok(name)
}

impl LocalSocket {
    fn new() -> Arc<LocalSocket> {
        Arc::new(LocalSocket {
            name: SleepLock::new(None),
            role: Once::new(),
            receive_ms: AtomicU64::new(0),
        })
    }

    fn end(&self) -> Result<&End> {
        match self.role.get() {
            Some(Role::Stream(e)) => Ok(e),
            _ => Err(Errno::ENOTCONN),
        }
    }

    /// Adds the time limit of the socket to a wait that has none.
    fn receive_wait(&self, how: Sleep) -> Sleep {
        let ms = self.receive_ms.load(Ordering::Relaxed);
        if ms == 0 || how.deadline != u64::MAX {
            return how;
        }
        Sleep {
            deadline: now_ns().saturating_add(ms.saturating_mul(1_000_000)),
            ..how
        }
    }
}

impl Socket for LocalSocket {
    fn is_stream(&self) -> bool {
        true
    }

    fn bind(&self, address: &SockAddr) -> Result<()> {
        let text = String::from(name_of(address)?);
        let owner = user::current().map_or(0, |p| p.identity().real_uid);
        let root = uid() == 0;
        let mut own = self.name.try_lock().ok_or(Errno::EALREADY)?;
        if own.is_some() || self.role.get().is_some() {
            return Err(Errno::EINVAL);
        }
        if !root && SYSTEM_NAMES.lock().contains(&text) {
            return Err(Errno::EACCES);
        }
        {
            let mut names = NAMES.lock();
            if names.contains_key(&text) {
                return Err(Errno::EADDRINUSE);
            }
            if !root {
                let user_count = names.values().filter(|(u, _)| *u == owner).count();
                if user_count >= MAX_USER_NAMES || names.len() >= MAX_NAMES {
                    return Err(Errno::ENOBUFS);
                }
            }
            names.insert(text.clone(), (owner, None));
        }
        if root {
            SYSTEM_NAMES.lock().insert(text.clone());
        }
        *own = Some(Name(text));
        Ok(())
    }

    fn listen(&self, backlog: usize) -> Result<()> {
        let own = self.name.try_lock().ok_or(Errno::EALREADY)?;
        let name = own.as_ref().ok_or(Errno::EDESTADDRREQ)?;
        match self.role.get() {
            Some(Role::Listener(l)) => {
                l.waiting.lock().limit = backlog;
                l.room.wake_all();
                return Ok(());
            }
            Some(Role::Stream(_)) => return Err(Errno::EISCONN),
            None => {}
        }
        let listener = Arc::new(Listener {
            address: SockAddr::local(&name.0).ok_or(Errno::EINVAL)?,
            uid: uid(),
            waiting: SpinLock::new(Waiting {
                ends: VecDeque::new(),
                limit: backlog,
                open: true,
            }),
            arrived: WaitQueue::new(),
            room: WaitQueue::new(),
        });
        self.role.set(Role::Listener(listener.clone()));
        if let Some((_, entry)) = NAMES.lock().get_mut(&name.0) {
            *entry = Some(listener);
        }
        Ok(())
    }

    fn accept(&self, how: Sleep) -> Result<(Arc<dyn File>, SockAddr)> {
        let Some(Role::Listener(l)) = self.role.get() else {
            return Err(Errno::EINVAL);
        };
        let end = l
            .arrived
            .wait_io(self.receive_wait(how), || l.waiting.lock().ends.pop_front())?;
        l.room.wake_one();
        let peer = end.peer;
        let new = LocalSocket::new();
        new.role.set(Role::Stream(end));
        Ok((new, peer))
    }

    fn connect(&self, address: &SockAddr, how: Sleep) -> Result<()> {
        let to = name_of(address)?;
        let own = self.name.try_lock().ok_or(Errno::EALREADY)?;
        if self.role.get().is_some() {
            return Err(Errno::EISCONN);
        }
        let listener = NAMES.lock().get(to).and_then(|(_, l)| l.clone());
        let listener = listener.ok_or(Errno::ECONNREFUSED)?;
        let local = own
            .as_ref()
            .and_then(|n| SockAddr::local(&n.0))
            .unwrap_or(NO_NAME);
        let (request, answer) = (Pipe::new(), Pipe::new());
        let ours = End {
            input: answer.clone(),
            output: request.clone(),
            local,
            peer: listener.address,
            peer_uid: listener.uid,
        };
        let mut theirs = Some(End {
            input: request,
            output: answer,
            local: listener.address,
            peer: local,
            peer_uid: uid(),
        });
        listener.room.wait_io(how, || {
            let mut w = listener.waiting.lock();
            if !w.open {
                return Some(Err(Errno::ECONNREFUSED));
            }
            if w.ends.len() >= w.limit {
                return None;
            }
            w.ends.extend(theirs.take());
            Some(Ok(()))
        })??;
        listener.arrived.wake_one();
        self.role.set(Role::Stream(ours));
        Ok(())
    }

    fn send(&self, buf: &[u8], to: Option<&SockAddr>, how: Sleep) -> Result<usize> {
        let end = self.end()?;
        if to.is_some() {
            return Err(Errno::EISCONN);
        }
        end.output.write(buf, how)
    }

    fn receive(&self, buf: &mut [u8], how: Sleep) -> Result<(usize, SockAddr)> {
        let end = self.end()?;
        let n = end.input.read(buf, self.receive_wait(how))?;
        Ok((n, end.peer))
    }

    fn shutdown(&self, side: u32) -> Result<()> {
        let end = self.end()?;
        if side != SHUT_WR {
            end.input.close_reader();
        }
        if side != SHUT_RD {
            end.output.close_writer();
        }
        Ok(())
    }

    fn local_address(&self) -> Result<SockAddr> {
        match self.role.get() {
            Some(Role::Stream(e)) => Ok(e.local),
            Some(Role::Listener(l)) => Ok(l.address),
            None => {
                let name = self.name.lock();
                Ok(name
                    .as_ref()
                    .and_then(|n| SockAddr::local(&n.0))
                    .unwrap_or(NO_NAME))
            }
        }
    }

    fn peer_address(&self) -> Result<SockAddr> {
        Ok(self.end()?.peer)
    }

    fn set_option(&self, option: u32, value: usize) -> Result<()> {
        match option {
            SO_RCVTIMEO => {
                self.receive_ms
                    .store((value as u64).min(u32::MAX as u64), Ordering::Relaxed);
                Ok(())
            }
            SO_REUSEADDR => Ok(()),
            _ => Err(Errno::EOPNOTSUPP),
        }
    }

    fn option(&self, option: u32) -> Result<usize> {
        match option {
            SO_PEERUID => Ok(self.end()?.peer_uid as usize),
            SO_RCVTIMEO => Ok(self.receive_ms.load(Ordering::Relaxed) as usize),
            SO_ERROR => Ok(0),
            _ => Err(Errno::EOPNOTSUPP),
        }
    }
}

impl File for LocalSocket {
    fn stat(&self) -> Result<Stat> {
        Ok(Stat {
            mode: 0o600,
            nlink: 1,
            kind: FileType::Socket,
            ..Stat::default()
        })
    }

    fn read(&self, _at: &mut u64, buf: &mut [u8], how: Sleep) -> Result<usize> {
        self.receive(buf, how).map(|(n, _)| n)
    }

    fn write(&self, _at: &mut u64, buf: &[u8], how: Sleep) -> Result<usize> {
        self.send(buf, None, how)
    }

    fn poll(&self) -> u16 {
        match self.role.get() {
            None => POLLHUP,
            Some(Role::Listener(l)) => {
                if l.waiting.lock().ends.is_empty() {
                    0
                } else {
                    POLLIN
                }
            }
            Some(Role::Stream(e)) => {
                let (data, more) = e.input.readable();
                let (room, open) = e.output.writable();
                // At the end a read returns 0 at once, so that counts as readable.
                let mut now = if data || !more { POLLIN } else { 0 };
                if room || !open {
                    now |= POLLOUT;
                }
                if !more && !open {
                    now |= POLLHUP;
                }
                now
            }
        }
    }

    fn queues(&self) -> [Option<&WaitQueue>; 3] {
        match self.role.get() {
            None => [None, None, None],
            Some(Role::Listener(l)) => [Some(&l.arrived), None, None],
            Some(Role::Stream(e)) => [
                Some(&e.input.filled),
                Some(&e.output.drained),
                Some(pipe::quota_queue()),
            ],
        }
    }

    fn socket(&self) -> Option<&dyn Socket> {
        Some(self)
    }
}
