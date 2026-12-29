//! Stream sockets.
//!
//! smoltcp has no backlog: a listening smoltcp socket takes one connection.
//! So none is kept waiting. When a SYN arrives for a listener, a smoltcp
//! socket is made for it just before smoltcp sees the frame. Attempts are
//! therefore never refused because the program has not called accept yet, and
//! an idle listener holds no buffers.

use alloc::collections::VecDeque;
use core::net::Ipv4Addr;

use fe_abi::net::SockAddr;
use fe_abi::{Errno, Result};
use smoltcp::socket::tcp::{Socket, SocketBuffer, State};
use smoltcp::time::Duration;
use smoltcp::wire::{IpAddress, IpListenEndpoint};

use crate::SocketId;
use crate::socket::{Kind, Owner, Sock, buffer, destination, inet, sock_addr};
use crate::stack::Core;

/// Receive buffer of every connection. One less than a power of two on
/// purpose: smoltcp advertises an unscaled 65535 in the handshake and later
/// reads it as scaled, which must not exceed the buffer.
const RECEIVE_BUFFER: usize = (128 << 10) - 1;
/// Send buffer while at most half of the memory budget is in use.
const SEND_BUFFER: usize = 128 << 10;
/// Send buffer when memory is getting short.
const SEND_BUFFER_SMALL: usize = 64 << 10;
const BACKLOG_MAX: usize = 128;
/// Half open connections of all listeners together.
const HALF_OPEN_MAX: usize = 128;
/// A half open connection younger than this is not given up for a newer one.
const HALF_OPEN_GRACE: u64 = 250_000;
const HALF_OPEN_TIMEOUT: u64 = 30_000_000;
/// Silence of the peer after which a connection with unsent data is given up.
/// Longer than the slowest retransmission and window probe of smoltcp.
const DATA_TIMEOUT: u64 = 120_000_000;
/// How long a closed connection waits for the other side to close too.
const LINGER_TIMEOUT: u64 = 60_000_000;
/// How long an aborted connection is kept to get its reset out.
const ABORT_LINGER: u64 = 2_000_000;

/// Both ends of a connection.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(crate) struct Flow {
    pub local: (Ipv4Addr, u16),
    pub remote: (Ipv4Addr, u16),
}

pub(crate) struct Listener {
    pub backlog: usize,
    /// Handshake not finished, oldest first.
    pub half_open: VecDeque<SocketId>,
    /// Waiting for accept, oldest first.
    pub ready: VecDeque<SocketId>,
}

pub(crate) enum Mode {
    Idle,
    Listen(Listener),
    Connecting {
        deadline: Option<u64>,
    },
    Connected,
    /// A connection attempt did not work.
    Failed,
}

pub(crate) struct Tcp {
    pub handle: Option<smoltcp::iface::SocketHandle>,
    pub local: (Ipv4Addr, u16),
    pub remote: Option<(Ipv4Addr, u16)>,
    pub mode: Mode,
    /// State of the smoltcp socket when last looked at.
    pub seen: State,
    /// The other side has sent everything it will send.
    pub peer_fin: bool,
    /// Data that had to be saved from a smoltcp socket about to lose it.
    pub leftover: VecDeque<u8>,
    pub nodelay: bool,
    pub keepalive: u32,
    created: u64,
    /// Start of the current silence, for timeouts.
    pub quiet_since: u64,
    /// A segment arrived since the last look.
    pub heard: bool,
    last_queued: usize,
    aborted: Option<u64>,
}

impl Tcp {
    pub fn new(now: u64) -> Tcp {
        Tcp {
            handle: None,
            local: (Ipv4Addr::UNSPECIFIED, 0),
            remote: None,
            mode: Mode::Idle,
            seen: State::Closed,
            peer_fin: false,
            leftover: VecDeque::new(),
            nodelay: false,
            keepalive: 0,
            created: now,
            quiet_since: now,
            heard: false,
            last_queued: 0,
            aborted: None,
        }
    }

    pub fn flow(&self) -> Option<Flow> {
        self.handle?;
        Some(Flow {
            local: self.local,
            remote: self.remote?,
        })
    }
}

impl Core {
    fn tcp(&self, id: SocketId) -> Option<&Tcp> {
        match &self.table.get(id)?.kind {
            Kind::Tcp(t) => Some(t),
            Kind::Datagram(_) => None,
        }
    }

    fn tcp_mut(&mut self, id: SocketId) -> Option<&mut Tcp> {
        match &mut self.table.get_mut(id)?.kind {
            Kind::Tcp(t) => Some(t),
            Kind::Datagram(_) => None,
        }
    }

    fn listener_mut(&mut self, id: SocketId) -> Option<&mut Listener> {
        match &mut self.tcp_mut(id)?.mode {
            Mode::Listen(l) => Some(l),
            _ => None,
        }
    }

    /// A smoltcp socket with buffers, and the bytes they take.
    fn tcp_buffers(&mut self) -> Result<(Socket<'static>, usize)> {
        let send = if self.memory < self.config.max_memory / 2 {
            SEND_BUFFER
        } else {
            SEND_BUFFER_SMALL
        };
        let bytes = RECEIVE_BUFFER + send;
        self.reserve(bytes)?;
        let socket = Socket::new(
            SocketBuffer::new(buffer(RECEIVE_BUFFER)?),
            SocketBuffer::new(buffer(send)?),
        );
        Ok((socket, bytes))
    }

    pub(crate) fn listen(&mut self, id: SocketId, backlog: usize) -> Result<()> {
        let backlog = backlog.clamp(1, BACKLOG_MAX);
        let sock = self.user(id)?;
        let Kind::Tcp(t) = &sock.kind else {
            return Err(Errno::EOPNOTSUPP);
        };
        let (ip, port) = t.local;
        match t.mode {
            Mode::Listen(_) => {
                if let Some(l) = self.listener_mut(id) {
                    l.backlog = backlog;
                }
                return Ok(());
            }
            Mode::Idle => {}
            _ => return Err(Errno::EINVAL),
        }
        let port = if port == 0 {
            self.free_port(tcp_port_taken)?
        } else {
            let listening = self.table.iter().any(|(other, s)| {
                matches!(&s.kind, Kind::Tcp(o) if matches!(o.mode, Mode::Listen(_))
                    && o.local.1 == port
                    && (o.local.0 == ip || o.local.0.is_unspecified() || ip.is_unspecified()))
                    && other != id
            });
            if listening {
                return Err(Errno::EADDRINUSE);
            }
            port
        };
        if let Some(t) = self.tcp_mut(id) {
            t.local = (ip, port);
            t.mode = Mode::Listen(Listener {
                backlog,
                half_open: VecDeque::new(),
                ready: VecDeque::new(),
            });
        }
        self.check(id);
        Ok(())
    }

    fn listener_for(&self, local: (Ipv4Addr, u16)) -> Option<SocketId> {
        self.table
            .iter()
            .filter_map(|(id, s)| match &s.kind {
                Kind::Tcp(t)
                    if matches!(t.mode, Mode::Listen(_))
                        && t.local.1 == local.1
                        && (t.local.0 == local.0 || t.local.0.is_unspecified()) =>
                {
                    Some((t.local.0.is_unspecified(), id))
                }
                _ => None,
            })
            .min()
            .map(|(_, id)| id)
    }

    /// A SYN for one of our addresses is about to be processed. False means
    /// that smoltcp must not see it.
    pub(crate) fn on_syn(&mut self, flow: Flow) -> bool {
        let listener = self.listener_for(flow.local);
        if let Some(&existing) = self.flows.get(&flow) {
            let finished = self
                .tcp(existing)
                .is_some_and(|t| matches!(t.seen, State::TimeWait | State::Closed));
            if !finished || listener.is_none() {
                return true;
            }
            // A new connection between the same ports replaces the old one.
            match self.table.get(existing).map(|s| s.owner) {
                Some(Owner::User) => self.detach(existing),
                _ => self.destroy_connection(existing),
            }
        }
        // Without a listener smoltcp answers with a reset.
        let Some(listener) = listener else {
            return true;
        };
        let Some(Kind::Tcp(t)) = self.table.get(listener).map(|s| &s.kind) else {
            return true;
        };
        let (nodelay, keepalive) = (t.nodelay, t.keepalive);
        let ttl = self.table.get(listener).map_or(0, |s| s.ttl);
        let Mode::Listen(l) = &t.mode else {
            return true;
        };
        if l.ready.len() >= l.backlog {
            return false;
        }
        let limit = l.backlog.clamp(8, 64);
        let mine = l.half_open.len();
        let oldest_mine = l.half_open.front().copied();
        let (total, oldest) = self
            .table
            .iter()
            .filter_map(|(id, s)| match (&s.owner, &s.kind) {
                (Owner::Pending(_), Kind::Tcp(t)) if t.seen == State::SynReceived => {
                    Some((t.created, id))
                }
                _ => None,
            })
            .fold(
                (0, None),
                |(n, oldest): (usize, Option<(u64, SocketId)>), c| {
                    (n + 1, Some(oldest.map_or(c, |o| o.min(c))))
                },
            );
        if mine >= limit || total >= HALF_OPEN_MAX {
            let victim = if mine >= limit {
                oldest_mine
            } else {
                oldest.map(|(_, id)| id)
            };
            let Some(victim) = victim else {
                return false;
            };
            let young = self
                .tcp(victim)
                .is_some_and(|t| self.now.saturating_sub(t.created) < HALF_OPEN_GRACE);
            if young {
                return false;
            }
            // Removed without a reset: if it was a real one, the other side
            // learns it when it sends.
            self.destroy_connection(victim);
        }

        let Ok((mut socket, bytes)) = self.tcp_buffers() else {
            return false;
        };
        let endpoint = IpListenEndpoint {
            addr: Some(IpAddress::Ipv4(flow.local.0)),
            port: flow.local.1,
        };
        if socket.listen(endpoint).is_err() {
            return false;
        }
        let mut t = Tcp::new(self.now);
        t.handle = Some(self.set.add(socket));
        t.local = flow.local;
        t.remote = Some(flow.remote);
        t.mode = Mode::Connected;
        t.seen = State::Listen;
        t.nodelay = nodelay;
        t.keepalive = keepalive;
        let handle = t.handle;
        let mut sock = Sock::new(Kind::Tcp(t));
        sock.owner = Owner::Pending(listener);
        sock.ttl = ttl;
        sock.memory = bytes;
        let Ok(id) = self.table.insert(sock) else {
            if let Some(handle) = handle {
                self.set.remove(handle);
            }
            return false;
        };
        self.memory += bytes;
        self.flows.insert(flow, id);
        self.apply_options(id);
        if let Some(l) = self.listener_mut(listener) {
            l.half_open.push_back(id);
        }
        true
    }

    /// Remove a connection nobody holds, and take it off its listener.
    pub(crate) fn destroy_connection(&mut self, id: SocketId) {
        if let Some(Owner::Pending(listener)) = self.table.get(id).map(|s| s.owner) {
            if let Some(l) = self.listener_mut(listener) {
                l.half_open.retain(|&c| c != id);
                l.ready.retain(|&c| c != id);
            }
            self.destroy(id);
            self.check(listener);
        } else {
            self.destroy(id);
        }
    }

    /// Note what has happened to a connection since the last look.
    pub(crate) fn observe(&mut self, id: SocketId) {
        let Some(sock) = self.table.get(id) else {
            return;
        };
        let owner = sock.owner;
        let Kind::Tcp(t) = &sock.kind else { return };
        let Some(handle) = t.handle else { return };
        let state = self.set.get::<Socket>(handle).state();
        if state == t.seen {
            return;
        }
        let old = t.seen;

        if let Owner::Pending(listener) = owner {
            match state {
                State::Listen | State::Closed => {
                    self.destroy_connection(id);
                    return;
                }
                State::SynReceived => {}
                _ if matches!(old, State::Listen | State::SynReceived) => {
                    if let Some(l) = self.listener_mut(listener) {
                        l.half_open.retain(|&c| c != id);
                        l.ready.push_back(id);
                    }
                    self.check(listener);
                }
                _ => {}
            }
        }

        let mut refused = false;
        let mut finished = false;
        if let Some(sock) = self.table.get_mut(id) {
            let Kind::Tcp(t) = &mut sock.kind else { return };
            t.seen = state;
            if matches!(
                state,
                State::CloseWait | State::LastAck | State::Closing | State::TimeWait
            ) {
                t.peer_fin = true;
            }
            match t.mode {
                Mode::Connecting { .. } => match state {
                    State::SynSent | State::SynReceived => {}
                    State::Closed => refused = true,
                    _ => t.mode = Mode::Connected,
                },
                Mode::Connected => {
                    let orderly = matches!(old, State::LastAck | State::TimeWait);
                    if state == State::Closed && !orderly && t.aborted.is_none() {
                        sock.error = Some(Errno::ECONNRESET);
                    }
                }
                _ => {}
            }
            finished = matches!(state, State::TimeWait | State::Closed);
        }
        if refused {
            self.fail_connect(id, Errno::ECONNREFUSED);
        } else if state == State::Closed && owner == Owner::User {
            // Connection is over: move unread bytes to leftover and free the dead buffers.
            self.detach(id);
        } else if finished && owner != Owner::Orphan {
            // smoltcp drops the receive buffer when the wait after a close
            // ends, which may be long before the program reads it.
            self.save_received(id);
        }
        self.check(id);
    }

    fn clear_leftover(&mut self, id: SocketId, drop_buf: bool) {
        let Some(sock) = self.table.get_mut(id) else {
            return;
        };
        let Kind::Tcp(t) = &mut sock.kind else { return };
        let n = t.leftover.len();
        if drop_buf {
            t.leftover = VecDeque::new();
        } else {
            t.leftover.clear();
        }
        sock.memory = sock.memory.saturating_sub(n);
        self.memory = self.memory.saturating_sub(n);
    }

    fn save_received(&mut self, id: SocketId) {
        let Some(sock) = self.table.get_mut(id) else {
            return;
        };
        let read_shut = sock.read_shut;
        let Kind::Tcp(t) = &mut sock.kind else { return };
        let Some(handle) = t.handle else { return };
        let socket = self.set.get_mut::<Socket>(handle);
        let mut added = 0usize;
        while socket.recv_queue() > 0 {
            let taken = socket.recv(|data| {
                let room = RECEIVE_BUFFER.saturating_sub(t.leftover.len());
                let keep = data.len().min(room);
                if !read_shut && keep > 0 && t.leftover.try_reserve(keep).is_ok() {
                    t.leftover.extend(&data[..keep]);
                    added += keep;
                }
                (data.len(), data.len())
            });
            if taken.unwrap_or(0) == 0 {
                break;
            }
        }
        sock.memory += added;
        self.memory += added;
    }

    /// Take the smoltcp socket away from a socket the program still holds.
    fn detach(&mut self, id: SocketId) {
        self.save_received(id);
        let Some(sock) = self.table.get_mut(id) else {
            return;
        };
        let Kind::Tcp(t) = &mut sock.kind else { return };
        let keep = t.leftover.len();
        let freed = sock.memory.saturating_sub(keep);
        sock.memory = keep;
        let flow = t.flow();
        let handle = t.handle.take();
        t.seen = State::Closed;
        self.memory = self.memory.saturating_sub(freed);
        if let Some(flow) = flow
            && self.flows.get(&flow) == Some(&id)
        {
            self.flows.remove(&flow);
        }
        if let Some(handle) = handle {
            self.set.remove(handle);
        }
    }

    fn fail_connect(&mut self, id: SocketId, error: Errno) {
        self.detach(id);
        if let Some(sock) = self.table.get_mut(id) {
            sock.error = Some(error);
            if let Kind::Tcp(t) = &mut sock.kind {
                t.mode = Mode::Failed;
            }
        }
        self.check(id);
    }

    pub(crate) fn connect(&mut self, id: SocketId, address: &SockAddr) -> Result<()> {
        if matches!(self.user(id)?.kind, Kind::Datagram(_)) {
            return self.connect_datagram(id, address);
        }
        let (ip, port) = inet(address)?;
        let sock = self.user_mut(id)?;
        let Kind::Tcp(t) = &mut sock.kind else {
            return Err(Errno::EOPNOTSUPP);
        };
        match t.mode {
            Mode::Idle => {}
            Mode::Connecting { .. } => return Err(Errno::EALREADY),
            Mode::Connected => return Err(Errno::EISCONN),
            Mode::Listen(_) => return Err(Errno::EOPNOTSUPP),
            Mode::Failed => {
                t.mode = Mode::Idle;
                if let Some(error) = sock.error.take() {
                    self.check(id);
                    return Err(error);
                }
            }
        }
        let bound = t.local;
        let (nodelay, keepalive) = (t.nodelay, t.keepalive);
        if port == 0 {
            return Err(Errno::ECONNREFUSED);
        }
        let remote = (destination(ip), port);
        if remote.0.is_multicast() || self.is_broadcast(remote.0) {
            return Err(Errno::ENETUNREACH);
        }
        let source = self.source_for(remote.0, bound.0)?;
        let local_port = if bound.1 != 0 {
            bound.1
        } else {
            self.free_port(tcp_port_taken)?
        };
        let flow = Flow {
            local: (source, local_port),
            remote,
        };
        // A socket connecting to itself has nobody to talk to.
        if flow.local == flow.remote {
            return Err(Errno::ECONNREFUSED);
        }
        if let Some(&existing) = self.flows.get(&flow) {
            let reusable = self
                .table
                .get(existing)
                .is_some_and(|s| s.owner == Owner::Orphan)
                && self
                    .tcp(existing)
                    .is_some_and(|t| matches!(t.seen, State::TimeWait | State::Closed));
            if !reusable {
                return Err(Errno::EADDRINUSE);
            }
            self.destroy(existing);
        }
        let (mut socket, bytes) = self.tcp_buffers()?;
        socket.set_nagle_enabled(!nodelay);
        socket.set_keep_alive((keepalive > 0).then(|| Duration::from_secs(keepalive.into())));
        let endpoint = IpListenEndpoint {
            addr: Some(IpAddress::Ipv4(source)),
            port: local_port,
        };
        socket
            .connect(self.iface.context(), (remote.0, remote.1), endpoint)
            .map_err(|_| Errno::EADDRNOTAVAIL)?;
        let handle = self.set.add(socket);
        self.clear_leftover(id, false);
        let now = self.now;
        if let Some(sock) = self.table.get_mut(id) {
            self.memory = self.memory.saturating_sub(sock.memory) + bytes;
            sock.memory = bytes;
            sock.error = None;
            sock.read_shut = false;
            sock.write_shut = false;
            if let Kind::Tcp(t) = &mut sock.kind {
                t.handle = Some(handle);
                t.local = flow.local;
                t.remote = Some(flow.remote);
                t.mode = Mode::Connecting { deadline: None };
                t.seen = State::SynSent;
                t.peer_fin = false;
                t.quiet_since = now;
                t.aborted = None;
            }
        }
        self.flows.insert(flow, id);
        self.apply_options(id);
        self.check(id);
        self.pending.wake = true;
        Err(Errno::EINPROGRESS)
    }

    pub(crate) fn connect_status(&mut self, id: SocketId) -> Result<()> {
        let sock = self.user_mut(id)?;
        let Kind::Tcp(t) = &sock.kind else {
            return Ok(());
        };
        match t.mode {
            Mode::Connecting { .. } => Err(Errno::EAGAIN),
            Mode::Connected => Ok(()),
            Mode::Idle | Mode::Listen(_) => Err(Errno::ENOTCONN),
            Mode::Failed => {
                let error = sock.error.take().unwrap_or(Errno::ENOTCONN);
                self.check(id);
                Err(error)
            }
        }
    }

    pub(crate) fn accept(&mut self, id: SocketId) -> Result<(SocketId, SockAddr)> {
        let Kind::Tcp(t) = &self.user(id)?.kind else {
            return Err(Errno::EOPNOTSUPP);
        };
        if !matches!(t.mode, Mode::Listen(_)) {
            return Err(Errno::EINVAL);
        }
        let held = self
            .table
            .iter()
            .filter(|(_, s)| s.owner == Owner::User)
            .count();
        if held >= self.config.max_sockets {
            return Err(Errno::ENFILE);
        }
        loop {
            let next = self.listener_mut(id).and_then(|l| l.ready.pop_front());
            let Some(next) = next else {
                return Err(Errno::EAGAIN);
            };
            let Some(sock) = self.table.get_mut(next) else {
                continue;
            };
            sock.owner = Owner::User;
            let Kind::Tcp(t) = &sock.kind else { continue };
            let remote = t.remote.unwrap_or((Ipv4Addr::UNSPECIFIED, 0));
            self.check(next);
            self.check(id);
            return Ok((next, sock_addr(remote)));
        }
    }

    pub(crate) fn send_tcp(&mut self, id: SocketId, data: &[u8]) -> Result<usize> {
        let sock = self.user_mut(id)?;
        let Kind::Tcp(t) = &sock.kind else {
            return Err(Errno::EOPNOTSUPP);
        };
        if matches!(t.mode, Mode::Connecting { .. }) {
            return Err(Errno::EAGAIN);
        }
        let handle = t.handle;
        let connected = matches!(t.mode, Mode::Connected);
        if let Some(error) = sock.error.take() {
            self.check(id);
            return Err(error);
        }
        if !connected {
            return Err(Errno::ENOTCONN);
        }
        let Some(handle) = handle.filter(|_| !sock.write_shut) else {
            return Err(Errno::EPIPE);
        };
        let socket = self.set.get_mut::<Socket>(handle);
        let n = socket.send_slice(data).map_err(|_| Errno::EPIPE)?;
        if n == 0 && !data.is_empty() {
            return Err(Errno::EAGAIN);
        }
        self.check(id);
        self.pending.wake = true;
        Ok(n)
    }

    pub(crate) fn recv_tcp(&mut self, id: SocketId, out: &mut [u8]) -> Result<usize> {
        // Not through user_mut: the smoltcp sockets are borrowed alongside.
        let sock = self
            .table
            .get_mut(id)
            .filter(|s| s.owner == Owner::User)
            .ok_or(Errno::EBADF)?;
        let Kind::Tcp(t) = &mut sock.kind else {
            return Err(Errno::EOPNOTSUPP);
        };
        if !t.leftover.is_empty() {
            let n = out.len().min(t.leftover.len());
            for (slot, byte) in out.iter_mut().zip(t.leftover.drain(..n)) {
                *slot = byte;
            }
            sock.memory = sock.memory.saturating_sub(n);
            self.memory = self.memory.saturating_sub(n);
            self.check(id);
            return Ok(n);
        }
        let connected = matches!(t.mode, Mode::Connected);
        if connected
            && !sock.read_shut
            && let Some(handle) = t.handle
        {
            let socket = self.set.get_mut::<Socket>(handle);
            if socket.recv_queue() > 0 {
                let n = socket.recv_slice(out).map_err(|_| Errno::ENOTCONN)?;
                if n > 0 {
                    self.check(id);
                    // The window may have opened.
                    self.pending.wake = true;
                }
                return Ok(n);
            }
        }
        match t.mode {
            Mode::Connecting { .. } => return Err(Errno::EAGAIN),
            Mode::Connected if t.peer_fin || sock.read_shut => return Ok(0),
            _ => {}
        }
        if let Some(error) = sock.error.take() {
            self.check(id);
            return Err(error);
        }
        if !connected {
            return Err(Errno::ENOTCONN);
        }
        if matches!(t.seen, State::Closed | State::TimeWait) || out.is_empty() {
            return Ok(0);
        }
        Err(Errno::EAGAIN)
    }

    /// Reset a connection. The caller decides what the program is told.
    fn abort(&mut self, id: SocketId) {
        let now = self.now;
        let Some(t) = self.tcp_mut(id) else { return };
        t.aborted = Some(now);
        if let Some(handle) = t.handle {
            self.set.get_mut::<Socket>(handle).abort();
            self.pending.wake = true;
        }
    }

    /// Stop listening and reset everything that was not handed out.
    fn stop_listening(&mut self, id: SocketId) {
        let Some(t) = self.tcp_mut(id) else { return };
        let Mode::Listen(l) = core::mem::replace(&mut t.mode, Mode::Idle) else {
            return;
        };
        for child in l.half_open.into_iter().chain(l.ready) {
            self.abort(child);
            if let Some(sock) = self.table.get_mut(child) {
                sock.owner = Owner::Orphan;
            }
        }
    }

    pub(crate) fn shutdown_tcp(&mut self, id: SocketId, read: bool, write: bool) -> Result<()> {
        let Some(t) = self.tcp(id) else {
            return Err(Errno::EBADF);
        };
        match t.mode {
            Mode::Listen(_) => {
                if read {
                    self.stop_listening(id);
                }
            }
            Mode::Idle | Mode::Failed => return Err(Errno::ENOTCONN),
            Mode::Connecting { .. } => self.fail_connect(id, Errno::ECONNABORTED),
            Mode::Connected => {
                let handle = t.handle;
                let Some(sock) = self.table.get_mut(id) else {
                    return Err(Errno::EBADF);
                };
                let close = write && !sock.write_shut;
                sock.write_shut |= write;
                sock.read_shut |= read;
                if let Some(handle) = handle
                    && close
                {
                    self.set.get_mut::<Socket>(handle).close();
                }
                if read {
                    self.save_received(id);
                    self.clear_leftover(id, false);
                }
                self.observe(id);
            }
        }
        Ok(())
    }

    pub(crate) fn close_tcp(&mut self, id: SocketId) {
        self.observe(id);
        let Some(t) = self.tcp(id) else { return };
        match (&t.mode, t.handle) {
            (Mode::Listen(_), _) => {
                self.stop_listening(id);
                self.destroy(id);
                return;
            }
            (Mode::Connected, Some(handle)) => {
                let socket = self.set.get_mut::<Socket>(handle);
                let over = matches!(socket.state(), State::Closed | State::TimeWait);
                if socket.state() == State::Closed && socket.remote_endpoint().is_none() {
                    self.destroy(id);
                    return;
                }
                // Unread input means lost data, which the other side must not
                // mistake for a normal end.
                if !over && socket.recv_queue() > 0 {
                    self.abort(id);
                } else {
                    socket.close();
                }
            }
            _ => {
                self.destroy(id);
                return;
            }
        }
        self.clear_leftover(id, true);
        let now = self.now;
        if let Some(sock) = self.table.get_mut(id) {
            sock.owner = Owner::Orphan;
            sock.error = None;
            if let Kind::Tcp(t) = &mut sock.kind {
                t.quiet_since = now;
                t.heard = false;
                t.last_queued = 0;
            }
        }
        self.observe(id);
    }

    /// The address of the card changed: connections that used the old one are
    /// lost.
    pub(crate) fn drop_address(&mut self, ip: Ipv4Addr) {
        for id in self.table.ids() {
            let Some(t) = self.tcp(id) else { continue };
            if t.handle.is_none() || t.local.0 != ip {
                continue;
            }
            match self.table.get(id).map(|s| s.owner) {
                Some(Owner::User) => {
                    if matches!(self.tcp(id).map(|t| &t.mode), Some(Mode::Connecting { .. })) {
                        self.fail_connect(id, Errno::ENETDOWN);
                    } else {
                        self.detach(id);
                        if let Some(sock) = self.table.get_mut(id) {
                            sock.error = Some(Errno::ECONNABORTED);
                        }
                        self.check(id);
                    }
                }
                _ => self.destroy_connection(id),
            }
        }
    }

    /// Push the socket options down to smoltcp.
    pub(crate) fn apply_options(&mut self, id: SocketId) {
        let Some(sock) = self.table.get(id) else {
            return;
        };
        let ttl = (sock.ttl != 0).then_some(sock.ttl);
        match &sock.kind {
            Kind::Tcp(t) => {
                if let Some(handle) = t.handle {
                    let socket = self.set.get_mut::<Socket>(handle);
                    socket.set_nagle_enabled(!t.nodelay);
                    socket.set_hop_limit(ttl);
                    let interval =
                        (t.keepalive > 0).then(|| Duration::from_secs(t.keepalive.into()));
                    if socket.keep_alive() != interval {
                        socket.set_keep_alive(interval);
                    }
                }
            }
            Kind::Datagram(d) => {
                if let Some(handle) = d.handle {
                    if d.ping {
                        self.set
                            .get_mut::<smoltcp::socket::icmp::Socket>(handle)
                            .set_hop_limit(ttl);
                    } else {
                        self.set
                            .get_mut::<smoltcp::socket::udp::Socket>(handle)
                            .set_hop_limit(ttl);
                    }
                }
            }
        }
    }

    /// Timers of one connection. Returns when it needs to be looked at again.
    pub(crate) fn tcp_timers(&mut self, id: SocketId) -> Option<u64> {
        self.observe(id);
        let now = self.now;
        let connect_timeout = self.config.connect_timeout_us;
        let sock = self.table.get_mut(id)?;
        let owner = sock.owner;
        let read_shut = sock.read_shut;
        let Kind::Tcp(t) = &mut sock.kind else {
            return None;
        };
        if let Mode::Connecting { deadline } = &mut t.mode {
            let at = *deadline.get_or_insert(now.saturating_add(connect_timeout));
            if now < at {
                return Some(at);
            }
            self.fail_connect(id, Errno::ETIMEDOUT);
            return None;
        }
        let Some(handle) = t.handle else {
            if owner == Owner::Orphan {
                self.destroy(id);
            }
            return None;
        };
        let socket = self.set.get_mut::<Socket>(handle);
        let state = socket.state();
        let queued = socket.send_queue();

        if let Owner::Pending(_) = owner
            && state == State::SynReceived
        {
            let at = t.created.saturating_add(HALF_OPEN_TIMEOUT);
            if now >= at {
                self.destroy_connection(id);
                return None;
            }
            return Some(at);
        }
        if owner == Owner::Orphan {
            let reset_sent = socket.remote_endpoint().is_none();
            let gave_up = t
                .aborted
                .is_some_and(|at| now.saturating_sub(at) >= ABORT_LINGER);
            if state == State::Closed && (reset_sent || gave_up) {
                self.destroy(id);
                return None;
            }
            if state != State::Closed && state != State::TimeWait && socket.recv_queue() > 0 {
                // Data for a program that is gone.
                self.abort(id);
                return Some(now.saturating_add(ABORT_LINGER));
            }
            if state == State::Closed {
                return t.aborted.map(|at| at.saturating_add(ABORT_LINGER));
            }
        }
        if read_shut && socket.recv_queue() > 0 && owner == Owner::User {
            self.save_received(id);
            self.clear_leftover(id, false);
            return Some(now);
        }

        let orphan = owner == Owner::Orphan;
        let limit = match state {
            State::Closed | State::TimeWait | State::Listen => None,
            State::SynSent | State::SynReceived => None,
            State::FinWait2 => orphan.then_some(LINGER_TIMEOUT),
            State::FinWait1 | State::Closing | State::LastAck => {
                Some(if orphan { LINGER_TIMEOUT } else { DATA_TIMEOUT })
            }
            State::Established | State::CloseWait => {
                if queued > 0 {
                    Some(DATA_TIMEOUT)
                } else if t.keepalive > 0 {
                    Some(u64::from(t.keepalive) * 4_000_000 + 5_000_000)
                } else {
                    None
                }
            }
        };
        // For a closed connection only progress counts, or a peer that answers
        // but never reads would keep it for ever.
        let alive = if orphan {
            queued < t.last_queued
        } else {
            t.heard
        };
        t.heard = false;
        t.last_queued = queued;
        let Some(limit) = limit else {
            t.quiet_since = now;
            return None;
        };
        if alive {
            t.quiet_since = now;
        }
        let at = t.quiet_since.saturating_add(limit);
        if now < at {
            return Some(at);
        }
        self.abort(id);
        if owner == Owner::User
            && let Some(sock) = self.table.get_mut(id)
        {
            sock.error = Some(Errno::ETIMEDOUT);
        }
        self.observe(id);
        None
    }
}

/// Whether a stream socket uses this local port already.
fn tcp_port_taken(core: &Core, port: u16) -> bool {
    core.table
        .iter()
        .any(|(_, s)| matches!(&s.kind, Kind::Tcp(t) if t.local.1 == port))
}
