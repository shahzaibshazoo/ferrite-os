use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use core::time::Duration;

use super::{SockAddr, SocketAddr, SocketAddrV4, ToSocketAddrs, from_abi, to_abi};
use crate::abi::net::{
    AF_INET, AF_LOCAL, SHUT_RD, SHUT_RDWR, SHUT_WR, SO_BROADCAST, SO_ERROR, SO_JOIN_GROUP,
    SO_KEEPALIVE, SO_NODELAY, SO_PEERUID, SO_REUSEADDR, SO_TTL, SOCK_DGRAM, SOCK_PING, SOCK_STREAM,
};
use crate::io::{Read, Write};
use crate::poll::{AsFd, OwnedFd, POLLIN, POLLOUT, RawFd};
use crate::time::Instant;
use crate::{Errno, Result, back};

/// Which directions [`TcpStream::shutdown`] ends.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Shutdown {
    /// No more reading.
    Read,
    /// No more writing, the other side sees the end.
    Write,
    /// Both.
    Both,
}

impl Shutdown {
    fn raw(self) -> u32 {
        match self {
            Shutdown::Read => SHUT_RD,
            Shutdown::Write => SHUT_WR,
            Shutdown::Both => SHUT_RDWR,
        }
    }
}

/// Settings that belong to the socket and so are shared by its clones.
#[derive(Debug, Default)]
struct Options {
    nonblocking: AtomicBool,
    /// Time limits in nanoseconds, 0 for none.
    read_limit: AtomicU64,
    write_limit: AtomicU64,
}

/// A socket descriptor with blocking behaviour and time limits.
///
/// Time limits are kept here: with one set, the descriptor is nonblocking and
/// waiting is done with `poll`.
#[derive(Debug)]
struct Socket {
    fd: OwnedFd,
    options: Arc<Options>,
}

fn limit(timeout: Option<Duration>) -> Result<u64> {
    match timeout {
        None => Ok(0),
        // As in `std`, a limit of zero is a mistake.
        Some(d) if d.is_zero() => Err(Errno::EINVAL),
        Some(d) => Ok(u64::try_from(d.as_nanos()).unwrap_or(u64::MAX - 1)),
    }
}

impl Socket {
    fn new(family: u32, kind: u32) -> Result<Socket> {
        Ok(Socket::from_fd(OwnedFd::new(back::socket(family, kind)?)))
    }

    fn from_fd(fd: OwnedFd) -> Socket {
        Socket {
            fd,
            options: Arc::default(),
        }
    }

    fn raw(&self) -> RawFd {
        self.fd.as_raw_fd()
    }

    fn try_clone(&self) -> Result<Socket> {
        Ok(Socket {
            fd: self.fd.try_clone()?,
            options: self.options.clone(),
        })
    }

    /// Give up the settings that live here and return the descriptor. One
    /// that only waits with `poll` because of a time limit blocks again, unless
    /// another handle still relies on it.
    fn into_fd(self) -> OwnedFd {
        if let Some(o) = Arc::into_inner(self.options)
            && !o.nonblocking.into_inner()
            && (o.read_limit.into_inner() != 0 || o.write_limit.into_inner() != 0)
        {
            // It works as it is, only not as a program expects it.
            let _ = crate::poll::set_nonblocking(&self.fd, false);
        }
        self.fd
    }

    fn update_mode(&self) -> Result<()> {
        let o = &self.options;
        let nonblocking = o.nonblocking.load(Ordering::Relaxed)
            || o.read_limit.load(Ordering::Relaxed) != 0
            || o.write_limit.load(Ordering::Relaxed) != 0;
        crate::poll::set_nonblocking(&self.fd, nonblocking)
    }

    fn set_nonblocking(&self, yes: bool) -> Result<()> {
        self.options.nonblocking.store(yes, Ordering::Relaxed);
        self.update_mode()
    }

    fn set_read_timeout(&self, timeout: Option<Duration>) -> Result<()> {
        self.options
            .read_limit
            .store(limit(timeout)?, Ordering::Relaxed);
        self.update_mode()
    }

    fn set_write_timeout(&self, timeout: Option<Duration>) -> Result<()> {
        self.options
            .write_limit
            .store(limit(timeout)?, Ordering::Relaxed);
        self.update_mode()
    }

    fn read_timeout(&self) -> Option<Duration> {
        let n = self.options.read_limit.load(Ordering::Relaxed);
        (n != 0).then(|| Duration::from_nanos(n))
    }

    fn write_timeout(&self) -> Option<Duration> {
        let n = self.options.write_limit.load(Ordering::Relaxed);
        (n != 0).then(|| Duration::from_nanos(n))
    }

    /// Run an operation, waiting for the socket as long as it says `EAGAIN` and
    /// the socket is meant to block.
    fn wait_for<T>(
        &self,
        events: u16,
        timeout: Option<Duration>,
        mut operation: impl FnMut(RawFd) -> Result<T>,
    ) -> Result<T> {
        let start = timeout.map(|_| Instant::now());
        loop {
            match operation(self.raw()) {
                Err(Errno::EAGAIN) if !self.options.nonblocking.load(Ordering::Relaxed) => {
                    let left = match (timeout, start) {
                        (Some(t), Some(s)) => {
                            match t.checked_sub(s.elapsed()).filter(|d| !d.is_zero()) {
                                Some(left) => Some(left),
                                None => return Err(Errno::EAGAIN),
                            }
                        }
                        _ => None,
                    };
                    let mut fds = [crate::poll::pollfd(&self.fd, events)];
                    if crate::poll::poll(&mut fds, left)? == 0 {
                        return Err(Errno::EAGAIN);
                    }
                }
                other => return other,
            }
        }
    }

    fn read(&self, buf: &mut [u8]) -> Result<usize> {
        self.wait_for(POLLIN, self.read_timeout(), |fd| back::read(fd, buf))
    }

    fn write(&self, buf: &[u8]) -> Result<usize> {
        self.wait_for(POLLOUT, self.write_timeout(), |fd| back::write(fd, buf))
    }

    fn send_to(&self, buf: &[u8], to: Option<&SockAddr>) -> Result<usize> {
        self.wait_for(POLLOUT, self.write_timeout(), |fd| {
            back::sendto(fd, buf, to)
        })
    }

    fn recv_from(&self, buf: &mut [u8]) -> Result<(usize, SockAddr)> {
        self.wait_for(POLLIN, self.read_timeout(), |fd| back::recvfrom(fd, buf))
    }

    fn accept(&self) -> Result<(Socket, SockAddr)> {
        let (fd, addr) = loop {
            match self.wait_for(POLLIN, None, back::accept) {
                Err(Errno::EINTR) => {}
                other => break other?,
            }
        };
        let socket = Socket::from_fd(OwnedFd::new(fd));
        // A new connection blocks, whatever the listener does.
        socket.update_mode()?;
        Ok((socket, addr))
    }

    fn take_error(&self) -> Result<Option<Errno>> {
        let code = back::getsockopt(self.raw(), SO_ERROR)?;
        Ok((code != 0).then(|| Errno::from_raw(code as i32)))
    }

    /// Wait for a connection attempt that goes on by itself.
    fn finish_connect(&self, timeout: Option<Duration>) -> Result<()> {
        let start = Instant::now();
        loop {
            let left = match timeout {
                Some(t) => Some(t.checked_sub(start.elapsed()).ok_or(Errno::ETIMEDOUT)?),
                None => None,
            };
            match crate::poll::wait_writable(&self.fd, left) {
                Ok(true) => break,
                Ok(false) => return Err(Errno::ETIMEDOUT),
                Err(Errno::EINTR) => {}
                Err(e) => return Err(e),
            }
        }
        match self.take_error()? {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    fn connect(&self, addr: &SockAddr, timeout: Option<Duration>) -> Result<()> {
        if timeout.is_some() {
            crate::poll::set_nonblocking(&self.fd, true)?;
        }
        let result = match back::connect(self.raw(), addr) {
            Err(Errno::EINPROGRESS | Errno::EINTR) => self.finish_connect(timeout),
            other => other,
        };
        if timeout.is_some() {
            self.update_mode()?;
        }
        result
    }

    fn local_addr(&self) -> Result<SocketAddr> {
        back::getsockname(self.raw()).map(|a| from_abi(&a))
    }

    fn peer_addr(&self) -> Result<SocketAddr> {
        back::getpeername(self.raw()).map(|a| from_abi(&a))
    }

    fn option(&self, option: u32, value: usize) -> Result<()> {
        back::setsockopt(self.raw(), option, value)
    }
}

/// Try every address a name stands for and keep the first success.
fn each_address<T>(
    addr: impl ToSocketAddrs,
    mut attempt: impl FnMut(SocketAddr) -> Result<T>,
) -> Result<T> {
    let mut error = Errno::EADDRNOTAVAIL;
    for a in addr.to_socket_addrs()? {
        match attempt(a) {
            Ok(value) => return Ok(value),
            Err(e) => error = e,
        }
    }
    Err(error)
}

/// What TCP and local streams share.
macro_rules! stream_common {
    ($name:ident) => {
        impl $name {
            /// A second handle for the same connection. Time limits and the
            /// blocking mode are shared.
            pub fn try_clone(&self) -> Result<$name> {
                self.0.try_clone().map($name)
            }
            /// End one or both directions.
            pub fn shutdown(&self, how: Shutdown) -> Result<()> {
                back::shutdown(self.0.raw(), how.raw())
            }
            /// How long a read may wait, `None` for ever. Zero is `EINVAL`.
            ///
            /// While a limit is set the descriptor itself is nonblocking, so
            /// take the limits off before handing it to a child with
            /// [`Command::fd`](crate::process::Command::fd).
            pub fn set_read_timeout(&self, timeout: Option<Duration>) -> Result<()> {
                self.0.set_read_timeout(timeout)
            }
            /// How long a write may wait, `None` for ever. Zero is `EINVAL`.
            pub fn set_write_timeout(&self, timeout: Option<Duration>) -> Result<()> {
                self.0.set_write_timeout(timeout)
            }
            /// The limit of reads.
            pub fn read_timeout(&self) -> Result<Option<Duration>> {
                Ok(self.0.read_timeout())
            }
            /// The limit of writes.
            pub fn write_timeout(&self) -> Result<Option<Duration>> {
                Ok(self.0.write_timeout())
            }
            /// Make operations return `EAGAIN` instead of waiting.
            pub fn set_nonblocking(&self, nonblocking: bool) -> Result<()> {
                self.0.set_nonblocking(nonblocking)
            }
            /// The pending error of the socket, which reading clears.
            pub fn take_error(&self) -> Result<Option<Errno>> {
                self.0.take_error()
            }
        }

        impl Read for $name {
            fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
                self.0.read(buf)
            }
        }

        impl Read for &$name {
            fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
                self.0.read(buf)
            }
        }

        impl Write for $name {
            fn write(&mut self, buf: &[u8]) -> Result<usize> {
                self.0.write(buf)
            }
            fn flush(&mut self) -> Result<()> {
                Ok(())
            }
        }

        impl Write for &$name {
            fn write(&mut self, buf: &[u8]) -> Result<usize> {
                self.0.write(buf)
            }
            fn flush(&mut self) -> Result<()> {
                Ok(())
            }
        }

        impl AsFd for $name {
            fn as_raw_fd(&self) -> RawFd {
                self.0.raw()
            }
        }

        /// The descriptor must be a connected socket of this kind.
        impl From<OwnedFd> for $name {
            fn from(fd: OwnedFd) -> $name {
                $name(Socket::from_fd(fd))
            }
        }

        impl From<$name> for OwnedFd {
            fn from(stream: $name) -> OwnedFd {
                stream.0.into_fd()
            }
        }
    };
}

/// A TCP connection. See `std::net::TcpStream`.
#[derive(Debug)]
pub struct TcpStream(Socket);
stream_common!(TcpStream);

impl TcpStream {
    fn open(addr: SocketAddr, timeout: Option<Duration>) -> Result<TcpStream> {
        let addr = to_abi(addr)?;
        let socket = Socket::new(AF_INET, SOCK_STREAM)?;
        socket.connect(&addr, timeout)?;
        Ok(TcpStream(socket))
    }

    /// Connect to the first address that answers.
    pub fn connect(addr: impl ToSocketAddrs) -> Result<TcpStream> {
        each_address(addr, |a| TcpStream::open(a, None))
    }

    /// Connect to one address, giving up after `timeout` with `ETIMEDOUT`.
    pub fn connect_timeout(addr: &SocketAddr, timeout: Duration) -> Result<TcpStream> {
        if timeout.is_zero() {
            return Err(Errno::EINVAL);
        }
        TcpStream::open(*addr, Some(timeout))
    }

    /// The address of the other side.
    pub fn peer_addr(&self) -> Result<SocketAddr> {
        self.0.peer_addr()
    }

    /// The address of this side.
    pub fn local_addr(&self) -> Result<SocketAddr> {
        self.0.local_addr()
    }

    /// Send small pieces at once instead of collecting them.
    pub fn set_nodelay(&self, nodelay: bool) -> Result<()> {
        self.0.option(SO_NODELAY, usize::from(nodelay))
    }

    /// Probe an idle connection this often, to notice that the other side is
    /// gone. `None` turns it off.
    pub fn set_keepalive(&self, every: Option<Duration>) -> Result<()> {
        let seconds = every.map_or(0, |d| d.as_secs().clamp(1, 32767));
        self.0.option(SO_KEEPALIVE, seconds as usize)
    }
}

/// A TCP server socket.
#[derive(Debug)]
pub struct TcpListener(Socket);

impl TcpListener {
    /// Listen on an address. Port 0 picks a free one.
    pub fn bind(addr: impl ToSocketAddrs) -> Result<TcpListener> {
        each_address(addr, |a| {
            let addr = to_abi(a)?;
            let socket = Socket::new(AF_INET, SOCK_STREAM)?;
            // A restarted server must not wait for old connections to expire.
            socket.option(SO_REUSEADDR, 1)?;
            back::bind(socket.raw(), &addr)?;
            back::listen(socket.raw(), 128)?;
            Ok(TcpListener(socket))
        })
    }

    /// Wait for a connection.
    pub fn accept(&self) -> Result<(TcpStream, SocketAddr)> {
        let (socket, addr) = self.0.accept()?;
        Ok((TcpStream(socket), from_abi(&addr)))
    }

    /// Connections as they come, for ever.
    pub fn incoming(&self) -> Incoming<'_> {
        Incoming(self)
    }

    /// The address that is listened on.
    pub fn local_addr(&self) -> Result<SocketAddr> {
        self.0.local_addr()
    }

    /// Make `accept` return `EAGAIN` when nobody is waiting.
    pub fn set_nonblocking(&self, nonblocking: bool) -> Result<()> {
        self.0.set_nonblocking(nonblocking)
    }

    /// A second handle for the same socket.
    pub fn try_clone(&self) -> Result<TcpListener> {
        self.0.try_clone().map(TcpListener)
    }
}

impl AsFd for TcpListener {
    fn as_raw_fd(&self) -> RawFd {
        self.0.raw()
    }
}

/// See [`TcpListener::incoming`].
#[derive(Debug)]
pub struct Incoming<'a>(&'a TcpListener);

impl Iterator for Incoming<'_> {
    type Item = Result<TcpStream>;
    fn next(&mut self) -> Option<Result<TcpStream>> {
        Some(self.0.accept().map(|(stream, _)| stream))
    }
}

/// A UDP socket. See `std::net::UdpSocket`.
#[derive(Debug)]
pub struct UdpSocket(Socket);

impl UdpSocket {
    fn open(addr: impl ToSocketAddrs, reuse: bool) -> Result<UdpSocket> {
        each_address(addr, |a| {
            let addr = to_abi(a)?;
            let socket = Socket::new(AF_INET, SOCK_DGRAM)?;
            if reuse {
                socket.option(SO_REUSEADDR, 1)?;
            }
            back::bind(socket.raw(), &addr)?;
            Ok(UdpSocket(socket))
        })
    }

    /// A socket on the address. `"0.0.0.0:0"` picks any free port.
    pub fn bind(addr: impl ToSocketAddrs) -> Result<UdpSocket> {
        UdpSocket::open(addr, false)
    }

    /// Like [`UdpSocket::bind`], but others may bind the same port too, which
    /// multicast services such as mDNS need.
    pub fn bind_reuse(addr: impl ToSocketAddrs) -> Result<UdpSocket> {
        UdpSocket::open(addr, true)
    }

    /// Send a datagram to an address.
    pub fn send_to(&self, buf: &[u8], addr: impl ToSocketAddrs) -> Result<usize> {
        let addr = addr.to_socket_addrs()?.next().ok_or(Errno::EADDRNOTAVAIL)?;
        self.0.send_to(buf, Some(&to_abi(addr)?))
    }

    /// Wait for a datagram. What does not fit in `buf` is lost.
    pub fn recv_from(&self, buf: &mut [u8]) -> Result<(usize, SocketAddr)> {
        let (n, from) = self.0.recv_from(buf)?;
        Ok((n, from_abi(&from)))
    }

    /// Fix the other side, for `send` and `recv`. Datagrams from others are
    /// then dropped.
    pub fn connect(&self, addr: impl ToSocketAddrs) -> Result<()> {
        each_address(addr, |a| back::connect(self.0.raw(), &to_abi(a)?))
    }

    /// Send to the connected address.
    pub fn send(&self, buf: &[u8]) -> Result<usize> {
        self.0.send_to(buf, None)
    }

    /// Receive from the connected address.
    pub fn recv(&self, buf: &mut [u8]) -> Result<usize> {
        self.0.recv_from(buf).map(|(n, _)| n)
    }

    /// Allow sending to broadcast addresses.
    pub fn set_broadcast(&self, broadcast: bool) -> Result<()> {
        self.0.option(SO_BROADCAST, usize::from(broadcast))
    }

    /// Receive what is sent to a multicast group. The second argument is there
    /// for compatibility with `std` and ignored: the system picks the
    /// interface.
    pub fn join_multicast_v4(
        &self,
        group: &super::Ipv4Addr,
        _interface: &super::Ipv4Addr,
    ) -> Result<()> {
        if !group.is_multicast() {
            return Err(Errno::EINVAL);
        }
        self.0.option(SO_JOIN_GROUP, u32::from(*group) as usize)
    }

    /// The time to live of what is sent.
    pub fn set_ttl(&self, ttl: u32) -> Result<()> {
        self.0.option(SO_TTL, ttl as usize)
    }

    /// The address of this side.
    pub fn local_addr(&self) -> Result<SocketAddr> {
        self.0.local_addr()
    }

    /// The connected address.
    pub fn peer_addr(&self) -> Result<SocketAddr> {
        self.0.peer_addr()
    }

    /// How long receiving may wait, `None` for ever.
    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> Result<()> {
        self.0.set_read_timeout(timeout)
    }

    /// How long sending may wait, `None` for ever.
    pub fn set_write_timeout(&self, timeout: Option<Duration>) -> Result<()> {
        self.0.set_write_timeout(timeout)
    }

    /// Make operations return `EAGAIN` instead of waiting.
    pub fn set_nonblocking(&self, nonblocking: bool) -> Result<()> {
        self.0.set_nonblocking(nonblocking)
    }

    /// The pending error of the socket, which reading clears.
    pub fn take_error(&self) -> Result<Option<Errno>> {
        self.0.take_error()
    }

    /// A second handle for the same socket.
    pub fn try_clone(&self) -> Result<UdpSocket> {
        self.0.try_clone().map(UdpSocket)
    }
}

impl AsFd for UdpSocket {
    fn as_raw_fd(&self) -> RawFd {
        self.0.raw()
    }
}

/// Sends and receives ICMP messages for `ping`. Datagrams are whole ICMP
/// messages starting with type, code and checksum. Fill in the checksum: the
/// system may also set it and the identifier itself.
#[derive(Debug)]
pub struct PingSocket(Socket);

impl PingSocket {
    /// A new socket. On the laptop this depends on the sysctl
    /// `net.ipv4.ping_group_range`.
    pub fn new() -> Result<PingSocket> {
        Socket::new(AF_INET, SOCK_PING).map(PingSocket)
    }

    /// Send a message to a host.
    pub fn send_to(&self, message: &[u8], host: super::Ipv4Addr) -> Result<usize> {
        let to = to_abi(SocketAddrV4::new(host, 0).into())?;
        self.0.send_to(message, Some(&to))
    }

    /// Wait for an answer and say who sent it.
    pub fn recv_from(&self, buf: &mut [u8]) -> Result<(usize, super::Ipv4Addr)> {
        let (n, from) = self.0.recv_from(buf)?;
        Ok((n, super::Ipv4Addr::from(from.ip)))
    }

    /// The time to live of what is sent.
    pub fn set_ttl(&self, ttl: u32) -> Result<()> {
        self.0.option(SO_TTL, ttl as usize)
    }

    /// How long receiving may wait, `None` for ever.
    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> Result<()> {
        self.0.set_read_timeout(timeout)
    }

    /// Make operations return `EAGAIN` instead of waiting.
    pub fn set_nonblocking(&self, nonblocking: bool) -> Result<()> {
        self.0.set_nonblocking(nonblocking)
    }
}

impl AsFd for PingSocket {
    fn as_raw_fd(&self) -> RawFd {
        self.0.raw()
    }
}

/// The address of a local socket name: 1 to 52 bytes, no `/`.
fn local_address(name: &str) -> Result<SockAddr> {
    if name.contains(['/', '\0']) || name == "." || name == ".." {
        return Err(Errno::EINVAL);
    }
    if name.len() > 52 {
        return Err(Errno::ENAMETOOLONG);
    }
    SockAddr::local(name).ok_or(Errno::EINVAL)
}

/// A connection between two programs on this machine.
#[derive(Debug)]
pub struct LocalStream(Socket);
stream_common!(LocalStream);

impl LocalStream {
    /// Connect to the listener of that name, `ECONNREFUSED` if there is none.
    pub fn connect(name: &str) -> Result<LocalStream> {
        let addr = local_address(name)?;
        let socket = Socket::new(AF_LOCAL, SOCK_STREAM)?;
        match socket.connect(&addr, None) {
            // The laptop reports a missing socket file, Ferrite a missing name.
            Err(Errno::ENOENT) => Err(Errno::ECONNREFUSED),
            other => other.map(|()| LocalStream(socket)),
        }
    }

    /// The user of the process at the other end.
    pub fn peer_uid(&self) -> Result<u32> {
        back::getsockopt(self.0.raw(), SO_PEERUID).map(|uid| uid as u32)
    }
}

/// A server that ended without cleaning up leaves its file behind on the
/// laptop. Nobody answering there shows that.
#[cfg(not(target_os = "none"))]
fn left_behind(addr: &SockAddr) -> bool {
    Socket::new(AF_LOCAL, SOCK_STREAM).is_ok_and(|probe| {
        // A server with a full queue must not be waited for.
        probe.set_nonblocking(true).is_ok()
            && matches!(
                back::connect(probe.raw(), addr),
                Err(Errno::ECONNREFUSED | Errno::ENOENT)
            )
    })
}

/// On Ferrite a name goes away with its socket, and a probe would only hand the
/// server a connection from nobody.
#[cfg(target_os = "none")]
fn left_behind(_addr: &SockAddr) -> bool {
    false
}

/// Removes the name when the last handle of a listener goes.
#[derive(Debug)]
struct Name(SockAddr);

impl Drop for Name {
    fn drop(&mut self) {
        back::release_local_name(self.0.local_name());
    }
}

/// A server socket with a name on this machine, such as `display`.
#[derive(Debug)]
pub struct LocalListener {
    socket: Socket,
    name: Arc<Name>,
}

impl LocalListener {
    /// Listen under a name. `EADDRINUSE` if a server already does.
    pub fn bind(name: &str) -> Result<LocalListener> {
        let addr = local_address(name)?;
        let socket = Socket::new(AF_LOCAL, SOCK_STREAM)?;
        if let Err(e) = back::bind(socket.raw(), &addr) {
            if e != Errno::EADDRINUSE || !left_behind(&addr) {
                return Err(e);
            }
            back::release_local_name(name);
            back::bind(socket.raw(), &addr)?;
        }
        let name = Arc::new(Name(addr));
        back::listen(socket.raw(), 128)?;
        Ok(LocalListener { socket, name })
    }

    /// Wait for a connection. The address says nothing about the other side,
    /// use [`LocalStream::peer_uid`].
    pub fn accept(&self) -> Result<(LocalStream, SockAddr)> {
        let (socket, addr) = self.socket.accept()?;
        Ok((LocalStream(socket), addr))
    }

    /// Connections as they come, for ever.
    pub fn incoming(&self) -> LocalIncoming<'_> {
        LocalIncoming(self)
    }

    /// Make `accept` return `EAGAIN` when nobody is waiting.
    pub fn set_nonblocking(&self, nonblocking: bool) -> Result<()> {
        self.socket.set_nonblocking(nonblocking)
    }

    /// A second handle for the same socket.
    pub fn try_clone(&self) -> Result<LocalListener> {
        Ok(LocalListener {
            socket: self.socket.try_clone()?,
            name: self.name.clone(),
        })
    }
}

impl AsFd for LocalListener {
    fn as_raw_fd(&self) -> RawFd {
        self.socket.raw()
    }
}

/// See [`LocalListener::incoming`].
#[derive(Debug)]
pub struct LocalIncoming<'a>(&'a LocalListener);

impl Iterator for LocalIncoming<'_> {
    type Item = Result<LocalStream>;
    fn next(&mut self) -> Option<Result<LocalStream>> {
        Some(self.0.accept().map(|(stream, _)| stream))
    }
}
