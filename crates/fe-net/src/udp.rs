//! UDP and ping sockets.

use alloc::collections::VecDeque;
use alloc::vec;
use alloc::vec::Vec;
use core::net::Ipv4Addr;

use fe_abi::net::SockAddr;
use fe_abi::{Errno, Result};
use smoltcp::iface::SocketHandle;
use smoltcp::socket::{icmp, udp};
use smoltcp::wire::{IpAddress, IpEndpoint, IpListenEndpoint};

use crate::socket::{Kind, Owner, Sock, destination, inet, sock_addr};
use crate::stack::Core;
use crate::{MAX_DATAGRAM, SocketId};

/// The largest datagram that can arrive must fit.
const UDP_RECEIVE: usize = 64 << 10;
const UDP_RECEIVE_COUNT: usize = 128;
const UDP_SEND: usize = 16 << 10;
const UDP_SEND_COUNT: usize = 32;
const PING_BUFFER: usize = 8 << 10;
const PING_COUNT: usize = 16;
/// Echo replies kept for a ping socket.
const PING_QUEUE: usize = 32;
/// A datagram that could not be sent for this long (usually because nobody
/// answers for the address) is thrown away, so that it does not block the
/// ones behind it.
const SEND_TIMEOUT: u64 = 3_000_000;
const ECHO_REPLY: u8 = 0;
const ECHO_REQUEST: u8 = 8;

pub(crate) struct Datagram {
    pub ping: bool,
    pub handle: Option<SocketHandle>,
    /// For a ping socket the port is the echo identifier.
    pub local: (Ipv4Addr, u16),
    /// The program or the first send has fixed the local address.
    pub bound: bool,
    pub remote: Option<(Ipv4Addr, u16)>,
    /// Received data taken out of smoltcp: echo replies, and datagrams saved
    /// when a smoltcp socket had to be replaced.
    queue: VecDeque<(Vec<u8>, Ipv4Addr, u16)>,
    quiet_since: u64,
    last_queued: usize,
}

impl Datagram {
    pub fn new(ping: bool) -> Datagram {
        Datagram {
            ping,
            handle: None,
            local: (Ipv4Addr::UNSPECIFIED, 0),
            bound: false,
            remote: None,
            queue: VecDeque::new(),
            quiet_since: 0,
            last_queued: 0,
        }
    }
}

fn udp_buffer(bytes: usize, count: usize) -> Result<udp::PacketBuffer<'static>> {
    Ok(udp::PacketBuffer::new(
        vec![udp::PacketMetadata::EMPTY; count],
        crate::socket::buffer(bytes)?,
    ))
}

fn ping_buffer() -> Result<icmp::PacketBuffer<'static>> {
    Ok(icmp::PacketBuffer::new(
        vec![icmp::PacketMetadata::EMPTY; PING_COUNT],
        crate::socket::buffer(PING_BUFFER)?,
    ))
}

fn matches(remote: Option<(Ipv4Addr, u16)>, from: IpEndpoint) -> bool {
    let IpAddress::Ipv4(ip) = from.addr;
    remote.is_none_or(|r| r == (ip, from.port))
}

impl Core {
    fn datagram(&self, id: SocketId) -> Option<&Datagram> {
        match &self.table.get(id)?.kind {
            Kind::Datagram(d) => Some(d),
            Kind::Tcp(_) => None,
        }
    }

    fn datagram_mut(&mut self, id: SocketId) -> Option<&mut Datagram> {
        match &mut self.table.get_mut(id)?.kind {
            Kind::Datagram(d) => Some(d),
            Kind::Tcp(_) => None,
        }
    }

    /// Bytes waiting in each direction, and whether a full size datagram can be
    /// queued.
    pub(crate) fn datagram_queues(&self, d: &Datagram) -> (usize, usize, bool) {
        let queued: usize = d.queue.iter().map(|(data, ..)| data.len() + 1).sum();
        let Some(handle) = d.handle else {
            return (queued, 0, true);
        };
        if d.ping {
            let s = self.set.get::<icmp::Socket>(handle);
            let room = s.can_send() && s.send_queue() + MAX_DATAGRAM <= s.payload_send_capacity();
            (queued, s.send_queue(), room)
        } else {
            let s = self.set.get::<udp::Socket>(handle);
            let room = s.can_send() && s.send_queue() + MAX_DATAGRAM <= s.payload_send_capacity();
            let waiting = s.recv_queue() + usize::from(s.can_recv());
            (queued + waiting, s.send_queue(), room)
        }
    }

    /// Put a new smoltcp socket in place for this one.
    fn replace_handle(&mut self, id: SocketId, handle: SocketHandle, memory: usize) {
        let Some(sock) = self.table.get_mut(id) else {
            self.set.remove(handle);
            return;
        };
        self.memory = self.memory - sock.memory + memory;
        sock.memory = memory;
        if let Kind::Datagram(d) = &mut sock.kind
            && let Some(old) = d.handle.replace(handle)
        {
            self.set.remove(old);
        }
        self.apply_options(id);
    }

    pub(crate) fn open_udp(&mut self, id: SocketId, ip: Ipv4Addr, port: u16) -> Result<()> {
        let memory = UDP_RECEIVE + UDP_SEND;
        let existing = self.table.get(id).map_or(0, |s| s.memory);
        self.reserve(memory.saturating_sub(existing))?;
        let mut socket = udp::Socket::new(
            udp_buffer(UDP_RECEIVE, UDP_RECEIVE_COUNT)?,
            udp_buffer(UDP_SEND, UDP_SEND_COUNT)?,
        );
        let endpoint = IpListenEndpoint {
            addr: (!ip.is_unspecified()).then_some(IpAddress::Ipv4(ip)),
            port,
        };
        socket.bind(endpoint).map_err(|_| Errno::EINVAL)?;
        let handle = self.set.add(socket);
        self.replace_handle(id, handle, memory);
        if let Some(d) = self.datagram_mut(id) {
            d.local = (ip, port);
            d.bound = true;
        }
        Ok(())
    }

    /// Give a ping socket its identifier, 0 picks one.
    pub(crate) fn open_ping(&mut self, id: SocketId, ident: u16) -> Result<()> {
        let used = |core: &Core, ident: u16| {
            core.table.iter().any(|(other, s)| {
                other != id && matches!(&s.kind, Kind::Datagram(d) if d.ping && d.local.1 == ident)
            })
        };
        let ident = if ident == 0 {
            self.free_port(used)?
        } else if used(self, ident) {
            return Err(Errno::EADDRINUSE);
        } else {
            ident
        };
        let memory = 2 * PING_BUFFER;
        let existing = self.table.get(id).map_or(0, |s| s.memory);
        self.reserve(memory.saturating_sub(existing))?;
        let mut socket = icmp::Socket::new(ping_buffer()?, ping_buffer()?);
        socket
            .bind(icmp::Endpoint::Ident(ident))
            .map_err(|_| Errno::EINVAL)?;
        let handle = self.set.add(socket);
        self.replace_handle(id, handle, memory);
        if let Some(d) = self.datagram_mut(id) {
            d.local.1 = ident;
        }
        Ok(())
    }

    fn auto_bind(&mut self, id: SocketId) -> Result<()> {
        let Some(d) = self.datagram(id) else {
            return Err(Errno::EBADF);
        };
        if d.ping || d.handle.is_some() {
            return Ok(());
        }
        let port = self.free_port(|core, p| {
            core.table
                .iter()
                .any(|(_, s)| matches!(&s.kind, Kind::Datagram(d) if !d.ping && d.local.1 == p))
        })?;
        self.open_udp(id, Ipv4Addr::UNSPECIFIED, port)
    }

    pub(crate) fn connect_datagram(&mut self, id: SocketId, address: &SockAddr) -> Result<()> {
        // Family 0 takes the default destination away again.
        if address.family == 0 {
            if let Some(d) = self.datagram_mut(id) {
                d.remote = None;
            }
            return Ok(());
        }
        let (ip, port) = inet(address)?;
        let sock = self.user(id)?;
        let broadcast = sock.broadcast;
        let Kind::Datagram(d) = &sock.kind else {
            return Err(Errno::EOPNOTSUPP);
        };
        let ping = d.ping;
        let bound = d.local.0;
        if port == 0 && !ping {
            return Err(Errno::EINVAL);
        }
        let ip = destination(ip);
        if self.is_broadcast(ip) && !broadcast {
            return Err(Errno::EACCES);
        }
        self.source_for(ip, bound)?;
        self.auto_bind(id)?;
        if let Some(d) = self.datagram_mut(id) {
            d.remote = Some((ip, if ping { 0 } else { port }));
        }
        self.trim(id);
        self.check(id);
        Ok(())
    }

    pub(crate) fn send_datagram(
        &mut self,
        id: SocketId,
        data: &[u8],
        to: Option<&SockAddr>,
    ) -> Result<usize> {
        let to = to.map(inet).transpose()?;
        let sock = self.user_mut(id)?;
        if let Some(error) = sock.error.take() {
            self.check(id);
            return Err(error);
        }
        if sock.write_shut {
            return Err(Errno::EPIPE);
        }
        let broadcast = sock.broadcast;
        let Kind::Datagram(d) = &sock.kind else {
            return Err(Errno::EOPNOTSUPP);
        };
        let (ping, bound) = (d.ping, d.local.0);
        let (ip, port) = to.or(d.remote).ok_or(Errno::EDESTADDRREQ)?;
        if port == 0 && !ping {
            return Err(Errno::EINVAL);
        }
        let ip = destination(ip);
        if self.is_broadcast(ip) && !broadcast {
            return Err(Errno::EACCES);
        }
        if data.len() > MAX_DATAGRAM {
            return Err(Errno::EMSGSIZE);
        }
        if ping && (data.len() < 8 || data[0] != ECHO_REQUEST || data[1] != 0) {
            return Err(Errno::EINVAL);
        }
        let source = self.source_for(ip, bound)?;
        self.auto_bind(id)?;
        let Some(d) = self.datagram(id) else {
            return Err(Errno::EBADF);
        };
        let ident = d.local.1;
        let Some(handle) = d.handle else {
            return Err(Errno::EBADF);
        };
        if ping {
            let socket = self.set.get_mut::<icmp::Socket>(handle);
            let packet = socket
                .send(data.len(), IpAddress::Ipv4(ip))
                .map_err(|_| Errno::EAGAIN)?;
            packet.copy_from_slice(data);
            // The identifier names the socket, the checksum is made on the way
            // out.
            packet[4..6].copy_from_slice(&ident.to_be_bytes());
        } else {
            let meta = udp::UdpMetadata {
                local_address: Some(IpAddress::Ipv4(source)),
                ..udp::UdpMetadata::from(IpEndpoint::new(IpAddress::Ipv4(ip), port))
            };
            self.set
                .get_mut::<udp::Socket>(handle)
                .send_slice(data, meta)
                .map_err(|_| Errno::EAGAIN)?;
        }
        self.check(id);
        self.pending.wake = true;
        Ok(data.len())
    }

    /// Drop datagrams at the head of the queue that a connected socket does not
    /// want.
    fn trim(&mut self, id: SocketId) {
        let Some(d) = self.datagram_mut(id) else {
            return;
        };
        let remote = d.remote;
        let Some((ip, port)) = remote else { return };
        d.queue
            .retain(|&(_, from, p)| from == ip && (d.ping || p == port));
        let (ping, handle) = (d.ping, d.handle);
        if let Some(handle) = handle
            && !ping
        {
            let socket = self.set.get_mut::<udp::Socket>(handle);
            while socket
                .peek()
                .is_ok_and(|(_, meta)| !matches(remote, meta.endpoint))
            {
                let _ = socket.recv();
            }
        }
    }

    pub(crate) fn recv_datagram(
        &mut self,
        id: SocketId,
        out: &mut [u8],
    ) -> Result<(usize, SockAddr)> {
        self.user(id)?;
        self.trim(id);
        let copy = |out: &mut [u8], data: &[u8]| {
            let n = out.len().min(data.len());
            out[..n].copy_from_slice(&data[..n]);
            n
        };
        let Some(d) = self.datagram_mut(id) else {
            return Err(Errno::EBADF);
        };
        let mut got = d
            .queue
            .pop_front()
            .map(|(data, ip, port)| (copy(out, &data), sock_addr((ip, port))));
        let (ping, handle) = (d.ping, d.handle);
        if got.is_none()
            && !ping
            && let Some(handle) = handle
            && let Ok((data, meta)) = self.set.get_mut::<udp::Socket>(handle).recv()
        {
            let IpAddress::Ipv4(ip) = meta.endpoint.addr;
            got = Some((copy(out, data), sock_addr((ip, meta.endpoint.port))));
        }
        if let Some(got) = got {
            self.trim(id);
            self.check(id);
            return Ok(got);
        }
        let sock = self.user_mut(id)?;
        if let Some(error) = sock.error.take() {
            self.check(id);
            return Err(error);
        }
        if sock.read_shut {
            return Ok((0, SockAddr::default()));
        }
        // Unwanted datagrams may just have been dropped.
        self.check(id);
        Err(Errno::EAGAIN)
    }

    /// A machine answered that nothing listens where a datagram went.
    pub(crate) fn port_unreachable(&mut self, local_port: u16, remote: (Ipv4Addr, u16)) {
        for id in self.table.ids() {
            let connected = self
                .datagram(id)
                .is_some_and(|d| !d.ping && d.local.1 == local_port && d.remote == Some(remote));
            if connected && let Some(sock) = self.table.get_mut(id) {
                sock.error = Some(Errno::ECONNREFUSED);
                self.check(id);
            }
        }
    }

    pub(crate) fn close_datagram(&mut self, id: SocketId) {
        let queued = self.datagram(id).map_or(0, |d| self.datagram_queues(d).1);
        if queued == 0 {
            self.destroy(id);
            return;
        }
        // Let what was accepted for sending go out first.
        let now = self.now;
        if let Some(sock) = self.table.get_mut(id) {
            sock.owner = Owner::Orphan;
            if let Kind::Datagram(d) = &mut sock.kind {
                d.queue.clear();
                d.quiet_since = now;
                d.last_queued = queued;
            }
        }
    }

    /// Move echo replies to the socket's own queue. smoltcp also hands the
    /// socket the requests when a machine pings itself.
    fn collect_replies(&mut self, id: SocketId) {
        let Some(Sock {
            kind: Kind::Datagram(d),
            ..
        }) = self.table.get_mut(id)
        else {
            return;
        };
        if !d.ping {
            return;
        }
        let Some(handle) = d.handle else { return };
        let socket = self.set.get_mut::<icmp::Socket>(handle);
        while let Ok((packet, from)) = socket.recv() {
            let IpAddress::Ipv4(from) = from;
            if packet.first() == Some(&ECHO_REPLY)
                && d.remote.is_none_or(|(ip, _)| ip == from)
                && d.queue.len() < PING_QUEUE
            {
                let mut copy = Vec::new();
                if copy.try_reserve_exact(packet.len()).is_ok() && d.queue.try_reserve(1).is_ok() {
                    copy.extend_from_slice(packet);
                    d.queue.push_back((copy, from, 0));
                }
            }
        }
    }

    /// Throw away what cannot be sent, keeping what was received.
    fn drop_unsendable(&mut self, id: SocketId) {
        let Some(sock) = self.table.get_mut(id) else {
            return;
        };
        let Kind::Datagram(d) = &mut sock.kind else {
            return;
        };
        let Some(handle) = d.handle else { return };
        let (ping, local) = (d.ping, d.local);
        let now = self.now;
        d.quiet_since = now;
        d.last_queued = 0;
        if !ping {
            let mut queued_bytes: usize = d.queue.iter().map(|(b, ..)| b.len()).sum();
            let socket = self.set.get_mut::<udp::Socket>(handle);
            while let Ok((data, meta)) = socket.recv() {
                if d.queue.len() >= UDP_RECEIVE_COUNT
                    || queued_bytes.saturating_add(data.len()) > UDP_RECEIVE
                {
                    continue;
                }
                let mut copy = Vec::new();
                if copy.try_reserve_exact(data.len()).is_ok() && d.queue.try_reserve(1).is_ok() {
                    copy.extend_from_slice(data);
                    let IpAddress::Ipv4(ip) = meta.endpoint.addr;
                    queued_bytes += copy.len();
                    d.queue.push_back((copy, ip, meta.endpoint.port));
                }
            }
        }
        if sock.owner == Owner::User {
            sock.error = Some(Errno::EHOSTUNREACH);
        }
        // Only a new socket can empty the send buffer. If there is no memory
        // for one, the old one stays.
        let _ = if ping {
            self.open_ping(id, local.1)
        } else {
            self.open_udp(id, local.0, local.1)
        };
    }

    /// Housekeeping of one datagram socket. Returns when it wants another look.
    pub(crate) fn datagram_timers(&mut self, id: SocketId) -> Option<u64> {
        self.collect_replies(id);
        self.trim(id);
        let now = self.now;
        let queued = self.datagram_queues(self.datagram(id)?).1;
        let owner = self.table.get(id)?.owner;
        // A full transmit ring is no reason to give up on a datagram.
        let card_busy = self.port.tx.has_backlog();
        let d = self.datagram_mut(id)?;
        if queued == 0 || queued < d.last_queued || card_busy {
            d.quiet_since = now;
        }
        d.last_queued = queued;
        let at = d.quiet_since.saturating_add(SEND_TIMEOUT);
        if owner == Owner::Orphan {
            if queued == 0 || now >= at {
                self.destroy(id);
                return None;
            }
            return Some(at);
        }
        if queued > 0 && now >= at {
            self.drop_unsendable(id);
        }
        self.check(id);
        (queued > 0 && now < at).then_some(at)
    }
}
