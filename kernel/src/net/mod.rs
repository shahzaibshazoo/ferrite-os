//! Sockets and the network.

pub mod calls;
pub mod inet;
pub mod local;

use crate::file::File;
use crate::sync::Sleep;
use alloc::sync::Arc;
use fe_abi::net::SockAddr;
use fe_abi::{Errno, Result};

/// The calls that only sockets have. Reading, writing and polling go through [`File`].
///
/// Waiting follows the rules of [`File`]. A time limit from SO_RCVTIMEO is kept by the socket itself.
pub trait Socket: Send + Sync {
    /// Bytes in order without borders between them, not datagrams.
    fn is_stream(&self) -> bool;
    fn bind(&self, address: &SockAddr) -> Result<()>;
    fn listen(&self, backlog: usize) -> Result<()>;
    /// Next connection that has arrived, with the address of the other side.
    fn accept(&self, how: Sleep) -> Result<(Arc<dyn File>, SockAddr)>;
    /// With [`Sleep::NOT`] a connection that takes time gives EINPROGRESS. Then the socket becomes writable
    /// when it is done, and SO_ERROR says how it went.
    fn connect(&self, address: &SockAddr, how: Sleep) -> Result<()>;
    fn send(&self, buf: &[u8], to: Option<&SockAddr>, how: Sleep) -> Result<usize>;
    /// Returns 0 when the other side has finished sending.
    fn receive(&self, buf: &mut [u8], how: Sleep) -> Result<(usize, SockAddr)>;
    /// SHUT_RD, SHUT_WR or SHUT_RDWR, checked by the caller.
    fn shutdown(&self, side: u32) -> Result<()>;
    fn local_address(&self) -> Result<SockAddr>;
    fn peer_address(&self) -> Result<SockAddr>;
    fn set_option(&self, option: u32, value: usize) -> Result<()>;
    fn option(&self, option: u32) -> Result<usize>;
}

/// New socket for SOCKET.
fn create(family: u32, kind: u32) -> Result<Arc<dyn File>> {
    match family {
        fe_abi::net::AF_LOCAL => local::create(kind),
        fe_abi::net::AF_INET => inet::create(kind),
        _ => Err(Errno::EAFNOSUPPORT),
    }
}
