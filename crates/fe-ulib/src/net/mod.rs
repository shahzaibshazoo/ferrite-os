//! Networking: TCP, UDP, ping and local sockets, name lookup and the
//! interfaces. Addresses are those of `core::net`. Ferrite has IPv4 only, an
//! IPv6 address gives `EAFNOSUPPORT`.
//!
//! A read or write that runs past its time limit fails with `EAGAIN`, as in
//! `std`. Accepting and connecting are not interrupted by signals: use
//! [`poll`](crate::poll::poll) first where a signal must be noticed.

mod dns;
mod resolve;
mod socket;
#[cfg(test)]
mod tests;

use alloc::string::String;
use alloc::vec::Vec;

pub use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};

pub use crate::abi::net::{
    NETIF_DHCP, NETIF_LINK, NETIF_LINKLOCAL, NETIF_LOOPBACK, NETIF_UP, NetConfig, NetIf, SockAddr,
    SocketInfo, TcpState,
};
pub use resolve::lookup_host;
pub use socket::{
    Incoming, LocalIncoming, LocalListener, LocalStream, PingSocket, Shutdown, TcpListener,
    TcpStream, UdpSocket,
};

use crate::{Errno, Result, back};

/// Every network interface with its addresses and counters. Names are in zero
/// padded fields, see [`abi::sys::text`](crate::abi::sys::text).
pub fn interfaces() -> Result<Vec<NetIf>> {
    back::netif_list()
}

/// Choose between automatic and fixed addresses. Root only, and refused on the
/// laptop.
pub fn configure(config: &NetConfig) -> Result<()> {
    if config.mode > 1 || config.prefix > 32 {
        return Err(Errno::EINVAL);
    }
    back::netif_config(config)
}

/// Every socket of the system.
pub fn socket_list() -> Result<Vec<SocketInfo>> {
    back::socket_list()
}

/// Something that names one or more addresses, like the trait of `std`.
pub trait ToSocketAddrs {
    /// The addresses.
    type Iter: Iterator<Item = SocketAddr>;
    /// Find them, looking names up if needed.
    fn to_socket_addrs(&self) -> Result<Self::Iter>;
}

type One = core::option::IntoIter<SocketAddr>;

fn one(addr: SocketAddr) -> Result<One> {
    Ok(Some(addr).into_iter())
}

impl ToSocketAddrs for SocketAddr {
    type Iter = One;
    fn to_socket_addrs(&self) -> Result<One> {
        one(*self)
    }
}

impl ToSocketAddrs for SocketAddrV4 {
    type Iter = One;
    fn to_socket_addrs(&self) -> Result<One> {
        one((*self).into())
    }
}

impl ToSocketAddrs for (Ipv4Addr, u16) {
    type Iter = One;
    fn to_socket_addrs(&self) -> Result<One> {
        one((*self).into())
    }
}

impl ToSocketAddrs for (IpAddr, u16) {
    type Iter = One;
    fn to_socket_addrs(&self) -> Result<One> {
        one((*self).into())
    }
}

impl ToSocketAddrs for (&str, u16) {
    type Iter = alloc::vec::IntoIter<SocketAddr>;
    fn to_socket_addrs(&self) -> Result<Self::Iter> {
        let (host, port) = *self;
        let found: Vec<SocketAddr> = lookup_host(host)?
            .into_iter()
            .map(|ip| SocketAddr::from((ip, port)))
            .collect();
        Ok(found.into_iter())
    }
}

impl ToSocketAddrs for (String, u16) {
    type Iter = alloc::vec::IntoIter<SocketAddr>;
    fn to_socket_addrs(&self) -> Result<Self::Iter> {
        (self.0.as_str(), self.1).to_socket_addrs()
    }
}

/// "host:port".
impl ToSocketAddrs for str {
    type Iter = alloc::vec::IntoIter<SocketAddr>;
    fn to_socket_addrs(&self) -> Result<Self::Iter> {
        if let Ok(addr) = self.parse::<SocketAddr>() {
            return Ok(alloc::vec![addr].into_iter());
        }
        let (host, port) = self.rsplit_once(':').ok_or(Errno::EINVAL)?;
        let port = port.parse().map_err(|_| Errno::EINVAL)?;
        (host, port).to_socket_addrs()
    }
}

impl ToSocketAddrs for String {
    type Iter = alloc::vec::IntoIter<SocketAddr>;
    fn to_socket_addrs(&self) -> Result<Self::Iter> {
        self.as_str().to_socket_addrs()
    }
}

impl<T: ToSocketAddrs + ?Sized> ToSocketAddrs for &T {
    type Iter = T::Iter;
    fn to_socket_addrs(&self) -> Result<Self::Iter> {
        (**self).to_socket_addrs()
    }
}

fn to_abi(addr: SocketAddr) -> Result<SockAddr> {
    match addr {
        SocketAddr::V4(a) => Ok(SockAddr::inet(a.ip().octets(), a.port())),
        SocketAddr::V6(_) => Err(Errno::EAFNOSUPPORT),
    }
}

fn from_abi(addr: &SockAddr) -> SocketAddr {
    SocketAddr::from((Ipv4Addr::from(addr.ip), addr.port))
}
