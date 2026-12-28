//! The socket table and what all kinds of socket share.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::net::Ipv4Addr;

use fe_abi::fs::{POLLERR, POLLHUP, POLLIN, POLLNVAL, POLLOUT};
use fe_abi::net::{
    AF_INET, SHUT_RD, SHUT_RDWR, SHUT_WR, SO_BROADCAST, SO_ERROR, SO_JOIN_GROUP, SO_KEEPALIVE,
    SO_NODELAY, SO_RCVTIMEO, SO_REUSEADDR, SO_TTL, SOCK_DGRAM, SOCK_PING, SOCK_STREAM, SockAddr,
    SocketInfo, TcpState,
};
use fe_abi::{Errno, Result};
use smoltcp::socket::tcp::State;

use crate::SocketId;
use crate::stack::Core;
use crate::tcp::{Mode, Tcp};
use crate::udp::Datagram;

pub(crate) const LOCALHOST: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 1);
/// First of the ports picked for sockets that did not ask for one.
const EPHEMERAL: u16 = 49152;
/// Closing connections kept at most.
const ORPHAN_MAX: usize = 256;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Owner {
    /// A program holds the id.
    User,
    /// A connection that its listener has not handed out yet.
    Pending(SocketId),
    /// Closed by the program, still finishing its work.
    Orphan,
}

pub(crate) enum Kind {
    Tcp(Tcp),
    Datagram(Datagram),
}

/// What [`Core::check`] compares to decide whether to report a socket.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Signature {
    bits: u16,
    received: usize,
    queued: usize,
    ready: usize,
    state: u8,
    error: Option<Errno>,
}

pub(crate) struct Sock {
    pub pid: i32,
    pub owner: Owner,
    pub reuse: bool,
    pub broadcast: bool,
    /// Time to live of outgoing packets, 0 for the default.
    pub ttl: u8,
    pub receive_timeout: usize,
    pub error: Option<Errno>,
    pub read_shut: bool,
    pub write_shut: bool,
    pub groups: Vec<Ipv4Addr>,
    /// Buffer bytes this socket holds of the budget.
    pub memory: usize,
    pub signature: Signature,
    pub kind: Kind,
}

impl Sock {
    pub fn new(kind: Kind) -> Sock {
        Sock {
            pid: 0,
            owner: Owner::User,
            reuse: false,
            broadcast: false,
            ttl: 0,
            receive_timeout: 0,
            error: None,
            read_shut: false,
            write_shut: false,
            groups: Vec::new(),
            memory: 0,
            signature: Signature::default(),
            kind,
        }
    }

    pub fn local(&self) -> (Ipv4Addr, u16) {
        match &self.kind {
            Kind::Tcp(t) => t.local,
            Kind::Datagram(d) => d.local,
        }
    }
}

/// Sockets by id. The upper half of an id counts how often its slot was used.
#[derive(Default)]
pub(crate) struct Table {
    slots: Vec<Option<Box<Sock>>>,
    generations: Vec<u16>,
    free: VecDeque<u16>,
}

impl Table {
    pub fn insert(&mut self, sock: Sock) -> Result<SocketId> {
        // Old slots are reused only when a few are waiting, so that an id that
        // was just closed stays invalid for a while.
        let full = self.slots.len() > usize::from(u16::MAX);
        let reused = if full || self.free.len() > 16 {
            self.free.pop_front()
        } else {
            None
        };
        let index = match reused {
            Some(index) => index,
            None if !full => {
                self.slots.push(None);
                self.generations.push(0);
                (self.slots.len() - 1) as u16
            }
            None => return Err(Errno::ENFILE),
        };
        let i = usize::from(index);
        self.generations[i] = self.generations[i].wrapping_add(1).max(1);
        self.slots[i] = Some(Box::new(sock));
        Ok(SocketId::from_raw(
            u32::from(self.generations[i]) << 16 | u32::from(index),
        ))
    }

    fn index(&self, id: SocketId) -> Option<usize> {
        let i = (id.raw() & 0xFFFF) as usize;
        (self.generations.get(i).copied() == Some((id.raw() >> 16) as u16)).then_some(i)
    }

    pub fn get(&self, id: SocketId) -> Option<&Sock> {
        self.slots[self.index(id)?].as_deref()
    }

    pub fn get_mut(&mut self, id: SocketId) -> Option<&mut Sock> {
        let i = self.index(id)?;
        self.slots[i].as_deref_mut()
    }

    pub fn remove(&mut self, id: SocketId) -> Option<Box<Sock>> {
        let i = self.index(id)?;
        let sock = self.slots[i].take()?;
        self.free.push_back(i as u16);
        Some(sock)
    }

    pub fn iter(&self) -> impl Iterator<Item = (SocketId, &Sock)> {
        self.slots.iter().enumerate().filter_map(|(i, s)| {
            let id = SocketId::from_raw(u32::from(self.generations[i]) << 16 | i as u32);
            s.as_deref().map(|s| (id, s))
        })
    }

    pub fn ids(&self) -> Vec<SocketId> {
        self.iter().map(|(id, _)| id).collect()
    }
}

/// The address and port of a `SockAddr` for this stack.
pub(crate) fn inet(address: &SockAddr) -> Result<(Ipv4Addr, u16)> {
    if u32::from(address.family) != AF_INET {
        return Err(Errno::EAFNOSUPPORT);
    }
    Ok((Ipv4Addr::from(address.ip), address.port))
}

pub(crate) fn sock_addr(endpoint: (Ipv4Addr, u16)) -> SockAddr {
    SockAddr::inet(endpoint.0.octets(), endpoint.1)
}

/// The address a packet really goes to: every loopback address is 127.0.0.1,
/// and 0.0.0.0 means this machine.
pub(crate) fn destination(ip: Ipv4Addr) -> Ipv4Addr {
    if ip.is_loopback() || ip.is_unspecified() {
        LOCALHOST
    } else {
        ip
    }
}

/// An empty buffer of a fixed size, or `ENOBUFS` when memory is short.
pub(crate) fn buffer(len: usize) -> Result<Vec<u8>> {
    let mut v = Vec::new();
    v.try_reserve_exact(len).map_err(|_| Errno::ENOBUFS)?;
    v.resize(len, 0);
    Ok(v)
}

fn overlap(a: Ipv4Addr, b: Ipv4Addr) -> bool {
    a == b || a.is_unspecified() || b.is_unspecified()
}

impl Core {
    /// The socket a program names.
    pub(crate) fn user(&self, id: SocketId) -> Result<&Sock> {
        self.table
            .get(id)
            .filter(|s| s.owner == Owner::User)
            .ok_or(Errno::EBADF)
    }

    pub(crate) fn user_mut(&mut self, id: SocketId) -> Result<&mut Sock> {
        self.table
            .get_mut(id)
            .filter(|s| s.owner == Owner::User)
            .ok_or(Errno::EBADF)
    }

    pub(crate) fn create(&mut self, kind: u32) -> Result<SocketId> {
        let held = self
            .table
            .iter()
            .filter(|(_, s)| s.owner == Owner::User)
            .count();
        if held >= self.config.max_sockets {
            return Err(Errno::ENFILE);
        }
        let sock = match kind {
            SOCK_STREAM => Sock::new(Kind::Tcp(Tcp::new(self.now))),
            SOCK_DGRAM => Sock::new(Kind::Datagram(Datagram::new(false))),
            SOCK_PING => Sock::new(Kind::Datagram(Datagram::new(true))),
            _ => return Err(Errno::EPROTONOSUPPORT),
        };
        let id = self.table.insert(sock)?;
        if kind == SOCK_PING
            && let Err(e) = self.open_ping(id, 0)
        {
            self.destroy(id);
            return Err(e);
        }
        self.check(id);
        Ok(id)
    }

    /// Remove a socket with everything that belongs to it.
    pub(crate) fn destroy(&mut self, id: SocketId) {
        let Some(sock) = self.table.remove(id) else {
            return;
        };
        self.memory -= sock.memory;
        for group in &sock.groups {
            self.leave_group(*group);
        }
        let handle = match &sock.kind {
            Kind::Tcp(t) => {
                if let Some(flow) = t.flow()
                    && self.flows.get(&flow) == Some(&id)
                {
                    self.flows.remove(&flow);
                }
                t.handle
            }
            Kind::Datagram(d) => d.handle,
        };
        if let Some(handle) = handle {
            self.set.remove(handle);
        }
    }

    /// Make room for `bytes` of buffers, giving up closing connections if that
    /// is what it takes.
    pub(crate) fn reserve(&mut self, bytes: usize) -> Result<()> {
        while self.memory + bytes > self.config.max_memory {
            if !self.drop_orphan(true) {
                return Err(Errno::ENOBUFS);
            }
        }
        Ok(())
    }

    /// Remove the longest closing connection. With `idle_only` only one that
    /// waits for nothing but time.
    fn drop_orphan(&mut self, idle_only: bool) -> bool {
        let victim = self
            .table
            .iter()
            .filter(|(_, s)| s.owner == Owner::Orphan)
            .filter_map(|(id, s)| {
                let Kind::Tcp(t) = &s.kind else { return None };
                let finished = matches!(t.seen, State::TimeWait | State::Closed);
                (finished || !idle_only).then_some((!finished, t.quiet_since, id))
            })
            .min();
        match victim {
            Some((_, _, id)) => {
                self.destroy(id);
                true
            }
            None => false,
        }
    }

    pub(crate) fn limit_orphans(&mut self) {
        let count = self
            .table
            .iter()
            .filter(|(_, s)| s.owner == Owner::Orphan)
            .count();
        for _ in ORPHAN_MAX..count {
            if !self.drop_orphan(false) {
                break;
            }
        }
    }

    /// Whether `ip` may be a local address. Returns the address to use.
    fn own_address(&self, ip: Ipv4Addr, datagram: bool) -> Result<Ipv4Addr> {
        if ip.is_unspecified() {
            Ok(ip)
        } else if ip.is_loopback() {
            Ok(LOCALHOST)
        } else if self.port.tx.address == Some(ip) {
            Ok(ip)
        } else if datagram
            && (ip.is_multicast() || ip.is_broadcast() || self.port.tx.broadcast == Some(ip))
        {
            Ok(Ipv4Addr::UNSPECIFIED)
        } else {
            Err(Errno::EADDRNOTAVAIL)
        }
    }

    /// A free port. `taken` says which ones are not.
    pub(crate) fn free_port(&mut self, taken: impl Fn(&Core, u16) -> bool) -> Result<u16> {
        let span = u64::from(u16::MAX - EPHEMERAL) + 1;
        let start = self.random() % span;
        (0..span)
            .map(|i| EPHEMERAL + ((start + i) % span) as u16)
            .find(|&p| !taken(self, p))
            .ok_or(Errno::EADDRNOTAVAIL)
    }

    /// Whether another socket of the same protocol stands in the way of
    /// binding to this address.
    pub(crate) fn address_taken(&self, id: SocketId, ip: Ipv4Addr, port: u16, reuse: bool) -> bool {
        let Some(me) = self.table.get(id) else {
            return false;
        };
        self.table.iter().any(|(other_id, other)| {
            let (other_ip, other_port) = other.local();
            // A closed datagram socket only finishes sending.
            let leaving = other.owner == Owner::Orphan && matches!(other.kind, Kind::Datagram(_));
            if other_id == id || leaving || other_port != port || !overlap(ip, other_ip) {
                return false;
            }
            match (&me.kind, &other.kind) {
                (Kind::Tcp(_), Kind::Tcp(t)) => matches!(t.mode, Mode::Listen(_)) || !reuse,
                (Kind::Datagram(a), Kind::Datagram(b)) => {
                    a.ping == b.ping && !(reuse && other.reuse)
                }
                _ => false,
            }
        })
    }

    pub(crate) fn bind(&mut self, id: SocketId, address: &SockAddr) -> Result<()> {
        let (ip, port) = inet(address)?;
        let sock = self.user(id)?;
        let reuse = sock.reuse;
        let (datagram, ping) = match &sock.kind {
            Kind::Tcp(t) => {
                if t.local.1 != 0 || !matches!(t.mode, Mode::Idle) {
                    return Err(Errno::EINVAL);
                }
                (false, false)
            }
            Kind::Datagram(d) => {
                if d.bound {
                    return Err(Errno::EINVAL);
                }
                (true, d.ping)
            }
        };
        let ip = self.own_address(ip, datagram)?;
        if ping {
            return self.open_ping(id, port).map(|()| {
                if let Some(Sock {
                    kind: Kind::Datagram(d),
                    ..
                }) = self.table.get_mut(id)
                {
                    d.local.0 = ip;
                    d.bound = true;
                }
            });
        }
        let port = if port == 0 {
            self.free_port(|core, p| {
                core.table.iter().any(|(_, s)| {
                    s.local().1 == p && matches!(s.kind, Kind::Datagram(_)) == datagram
                })
            })?
        } else if self.address_taken(id, ip, port, reuse) {
            return Err(Errno::EADDRINUSE);
        } else {
            port
        };
        if datagram {
            self.open_udp(id, ip, port)?;
        } else if let Kind::Tcp(t) = &mut self.user_mut(id)?.kind {
            t.local = (ip, port);
        }
        self.check(id);
        Ok(())
    }

    pub(crate) fn close(&mut self, id: SocketId) -> Result<()> {
        let sock = self.user_mut(id)?;
        let groups = core::mem::take(&mut sock.groups);
        let stream = matches!(sock.kind, Kind::Tcp(_));
        if stream {
            self.close_tcp(id);
        } else {
            self.close_datagram(id);
        }
        for group in groups {
            self.leave_group(group);
        }
        self.limit_orphans();
        self.pending.wake = true;
        Ok(())
    }

    pub(crate) fn shutdown(&mut self, id: SocketId, how: u32) -> Result<()> {
        let (read, write) = match how {
            SHUT_RD => (true, false),
            SHUT_WR => (false, true),
            SHUT_RDWR => (true, true),
            _ => return Err(Errno::EINVAL),
        };
        match &self.user(id)?.kind {
            Kind::Tcp(_) => self.shutdown_tcp(id, read, write)?,
            Kind::Datagram(d) => {
                if d.remote.is_none() {
                    return Err(Errno::ENOTCONN);
                }
                let sock = self.user_mut(id)?;
                sock.read_shut |= read;
                sock.write_shut |= write;
            }
        }
        self.check(id);
        self.pending.wake = true;
        Ok(())
    }

    pub(crate) fn set_option(&mut self, id: SocketId, option: u32, value: usize) -> Result<()> {
        let on = value != 0;
        let sock = self.user_mut(id)?;
        match option {
            SO_REUSEADDR => sock.reuse = on,
            SO_BROADCAST => sock.broadcast = on,
            SO_RCVTIMEO => sock.receive_timeout = value,
            SO_TTL => {
                let ttl = u8::try_from(value).ok().filter(|&t| t != 0);
                sock.ttl = ttl.ok_or(Errno::EINVAL)?;
                self.apply_options(id);
            }
            SO_NODELAY | SO_KEEPALIVE => {
                let Kind::Tcp(t) = &mut sock.kind else {
                    return Err(Errno::EOPNOTSUPP);
                };
                if option == SO_NODELAY {
                    t.nodelay = on;
                } else {
                    t.keepalive = u32::try_from(value)
                        .ok()
                        .filter(|&s| s <= 32767)
                        .ok_or(Errno::EINVAL)?;
                }
                self.apply_options(id);
                self.pending.wake = true;
            }
            SO_JOIN_GROUP => {
                if !matches!(&sock.kind, Kind::Datagram(d) if !d.ping) {
                    return Err(Errno::EOPNOTSUPP);
                }
                let group = u32::try_from(value)
                    .ok()
                    .map(Ipv4Addr::from)
                    .filter(Ipv4Addr::is_multicast)
                    .ok_or(Errno::EINVAL)?;
                if sock.groups.contains(&group) {
                    return Err(Errno::EADDRINUSE);
                }
                self.join_group(group)?;
                self.user_mut(id)?.groups.push(group);
                self.pending.wake = true;
            }
            _ => return Err(Errno::EINVAL),
        }
        Ok(())
    }

    pub(crate) fn option(&mut self, id: SocketId, option: u32) -> Result<usize> {
        let sock = self.user_mut(id)?;
        let tcp = match &sock.kind {
            Kind::Tcp(t) => Some((t.nodelay, t.keepalive)),
            Kind::Datagram(_) => None,
        };
        let value = match option {
            SO_REUSEADDR => usize::from(sock.reuse),
            SO_BROADCAST => usize::from(sock.broadcast),
            SO_RCVTIMEO => sock.receive_timeout,
            SO_TTL => usize::from(if sock.ttl == 0 { 64 } else { sock.ttl }),
            SO_NODELAY => usize::from(tcp.ok_or(Errno::EOPNOTSUPP)?.0),
            SO_KEEPALIVE => tcp.ok_or(Errno::EOPNOTSUPP)?.1 as usize,
            SO_ERROR => {
                let error = sock.error.take().map_or(0, |e| e as usize);
                self.check(id);
                error
            }
            _ => return Err(Errno::EINVAL),
        };
        Ok(value)
    }

    pub(crate) fn local_address(&self, id: SocketId) -> Result<SockAddr> {
        Ok(sock_addr(self.user(id)?.local()))
    }

    pub(crate) fn peer_address(&self, id: SocketId) -> Result<SockAddr> {
        let remote = match &self.user(id)?.kind {
            Kind::Tcp(t) if matches!(t.mode, Mode::Connected) => t.remote,
            Kind::Tcp(_) => None,
            Kind::Datagram(d) => d.remote,
        };
        remote.map(sock_addr).ok_or(Errno::ENOTCONN)
    }

    pub(crate) fn readiness(&self, id: SocketId) -> u16 {
        match self.user(id) {
            Ok(sock) => self.signature(sock).bits,
            Err(_) => POLLNVAL,
        }
    }

    fn signature(&self, sock: &Sock) -> Signature {
        let mut s = Signature {
            error: sock.error,
            ..Signature::default()
        };
        let failed = sock.error.is_some();
        match &sock.kind {
            Kind::Tcp(t) => {
                let smol = t
                    .handle
                    .map(|h| self.set.get::<smoltcp::socket::tcp::Socket>(h));
                s.state = smol.map_or(0, |c| 1 + c.state() as u8);
                s.received = t.leftover.len() + smol.map_or(0, |c| c.recv_queue());
                s.queued = smol.map_or(0, |c| c.send_queue());
                s.bits = match &t.mode {
                    Mode::Idle if failed => POLLIN | POLLOUT | POLLERR | POLLHUP,
                    Mode::Idle => POLLOUT | POLLHUP,
                    Mode::Listen(l) => {
                        s.ready = l.ready.len();
                        if l.ready.is_empty() { 0 } else { POLLIN }
                    }
                    Mode::Connecting { .. } => 0,
                    Mode::Failed => POLLIN | POLLOUT | POLLHUP | if failed { POLLERR } else { 0 },
                    Mode::Connected => {
                        let mut bits = 0;
                        let state = smol.map_or(State::Closed, |c| c.state());
                        let over = matches!(state, State::Closed | State::TimeWait);
                        if s.received > 0 || t.peer_fin || sock.read_shut || over || failed {
                            bits |= POLLIN;
                        }
                        let writable = smol.is_some_and(|c| c.may_send()) && !sock.write_shut;
                        let room = smol.is_some_and(|c| {
                            c.send_capacity() - c.send_queue() >= (c.send_capacity() / 4).min(4096)
                        });
                        // A write that fails at once does not block either.
                        if !writable || room || failed {
                            bits |= POLLOUT;
                        }
                        if failed {
                            bits |= POLLERR;
                        }
                        if over || (t.peer_fin && sock.write_shut) {
                            bits |= POLLHUP;
                        }
                        bits
                    }
                };
            }
            Kind::Datagram(d) => {
                let (received, queued, room) = self.datagram_queues(d);
                s.received = received;
                s.queued = queued;
                if received > 0 || sock.read_shut || failed {
                    s.bits |= POLLIN;
                }
                if room || sock.write_shut || failed {
                    s.bits |= POLLOUT;
                }
                if failed {
                    s.bits |= POLLERR;
                }
            }
        }
        s
    }

    /// Report the socket if something about it changed since the last look.
    pub(crate) fn check(&mut self, id: SocketId) {
        let Some(sock) = self.table.get(id) else {
            return;
        };
        if sock.owner != Owner::User {
            return;
        }
        let now = self.signature(sock);
        if let Some(sock) = self.table.get_mut(id)
            && sock.signature != now
        {
            sock.signature = now;
            self.pending.ready(id);
        }
    }

    pub(crate) fn socket_list(&self) -> Vec<SocketInfo> {
        let mut list = Vec::new();
        for (_, sock) in self.table.iter() {
            let mut info = SocketInfo {
                local: sock_addr(sock.local()),
                remote: SockAddr::default(),
                pid: if sock.owner == Owner::User {
                    sock.pid
                } else {
                    0
                },
                ..SocketInfo::default()
            };
            match &sock.kind {
                Kind::Tcp(t) => {
                    info.kind = SOCK_STREAM;
                    info.state = match &t.mode {
                        Mode::Listen(_) => TcpState::Listen,
                        Mode::Idle | Mode::Failed => TcpState::Closed,
                        Mode::Connecting { .. } | Mode::Connected => {
                            t.handle.map_or(TcpState::Closed, |h| {
                                tcp_state(self.set.get::<smoltcp::socket::tcp::Socket>(h).state())
                            })
                        }
                    };
                    if let Some(remote) = t.remote {
                        info.remote = sock_addr(remote);
                    }
                }
                Kind::Datagram(d) => {
                    info.kind = if d.ping { SOCK_PING } else { SOCK_DGRAM };
                    if let Some(remote) = d.remote {
                        info.remote = sock_addr(remote);
                    }
                }
            }
            if info.local.port != 0 {
                list.push(info);
            }
        }
        list
    }

    pub(crate) fn memory_used(&self) -> usize {
        self.memory
    }
}

fn tcp_state(state: State) -> TcpState {
    match state {
        State::Closed => TcpState::Closed,
        State::Listen => TcpState::Listen,
        State::SynSent => TcpState::SynSent,
        State::SynReceived => TcpState::SynReceived,
        State::Established => TcpState::Established,
        State::FinWait1 => TcpState::FinWait1,
        State::FinWait2 => TcpState::FinWait2,
        State::CloseWait => TcpState::CloseWait,
        State::Closing => TcpState::Closing,
        State::LastAck => TcpState::LastAck,
        State::TimeWait => TcpState::TimeWait,
    }
}
