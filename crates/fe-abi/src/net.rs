//! Sockets and network interfaces.

pub const AF_LOCAL: u32 = 1;
pub const AF_INET: u32 = 2;

pub const SOCK_STREAM: u32 = 1;
pub const SOCK_DGRAM: u32 = 2;
/// ICMP echo socket. Payloads are whole ICMP messages. Open to every user.
pub const SOCK_PING: u32 = 3;

pub const SHUT_RD: u32 = 0;
pub const SHUT_WR: u32 = 1;
pub const SHUT_RDWR: u32 = 2;

pub const SO_REUSEADDR: u32 = 1;
/// Send small segments at once.
pub const SO_NODELAY: u32 = 2;
/// Seconds between keep-alive probes, 0 turns them off.
pub const SO_KEEPALIVE: u32 = 3;
/// Read only: pending error as a positive errno, cleared by reading.
pub const SO_ERROR: u32 = 4;
/// Milliseconds before a blocking receive gives up with EAGAIN, 0 waits for ever.
pub const SO_RCVTIMEO: u32 = 5;
pub const SO_BROADCAST: u32 = 6;
/// Value is an IPv4 group address in host byte order.
pub const SO_JOIN_GROUP: u32 = 7;
/// Time to live of outgoing packets.
pub const SO_TTL: u32 = 8;
/// Read only: uid of the process at the other end of a local socket.
pub const SO_PEERUID: u32 = 9;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(C)]
pub struct SockAddr {
    pub family: u16,
    /// Host byte order.
    pub port: u16,
    /// IPv4 address, first byte is the leftmost number.
    pub ip: [u8; 4],
    pub name_len: u32,
    /// Name of a local socket, for example "display".
    pub name: [u8; 52],
}

impl SockAddr {
    pub const fn inet(ip: [u8; 4], port: u16) -> SockAddr {
        SockAddr {
            family: AF_INET as u16,
            port,
            ip,
            name_len: 0,
            name: [0; 52],
        }
    }
    pub fn local(name: &str) -> Option<SockAddr> {
        let b = name.as_bytes();
        if b.is_empty() || b.len() > 52 {
            return None;
        }
        let mut a = SockAddr {
            family: AF_LOCAL as u16,
            port: 0,
            ip: [0; 4],
            name_len: b.len() as u32,
            name: [0; 52],
        };
        a.name[..b.len()].copy_from_slice(b);
        Some(a)
    }
    pub fn local_name(&self) -> &str {
        core::str::from_utf8(&self.name[..(self.name_len as usize).min(52)]).unwrap_or("")
    }
}

impl Default for SockAddr {
    fn default() -> Self {
        SockAddr::inet([0; 4], 0)
    }
}

pub const NETIF_UP: u32 = 1;
/// Cable plugged in and link negotiated.
pub const NETIF_LINK: u32 = 2;
pub const NETIF_LOOPBACK: u32 = 4;
/// Address came from DHCP.
pub const NETIF_DHCP: u32 = 8;
/// No DHCP answer, a 169.254 address is in use.
pub const NETIF_LINKLOCAL: u32 = 16;

#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct NetIf {
    pub name: [u8; 16],
    pub mac: [u8; 6],
    pub prefix: u8,
    pub _pad: u8,
    pub ip: [u8; 4],
    pub gateway: [u8; 4],
    pub dns: [[u8; 4]; 2],
    pub flags: u32,
    pub link_mbps: u32,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub rx_packets: u64,
    pub tx_packets: u64,
    pub rx_errors: u64,
    pub tx_errors: u64,
}

#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct NetConfig {
    pub name: [u8; 16],
    /// 0 automatic (DHCP, then link local), 1 fixed address.
    pub mode: u32,
    pub ip: [u8; 4],
    pub gateway: [u8; 4],
    pub dns: [[u8; 4]; 2],
    pub prefix: u8,
    pub _pad: [u8; 3],
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
#[repr(u8)]
pub enum TcpState {
    #[default]
    Closed = 0,
    Listen = 1,
    SynSent = 2,
    SynReceived = 3,
    Established = 4,
    FinWait1 = 5,
    FinWait2 = 6,
    CloseWait = 7,
    Closing = 8,
    LastAck = 9,
    TimeWait = 10,
}

#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct SocketInfo {
    pub local: SockAddr,
    pub remote: SockAddr,
    /// SOCK_STREAM, SOCK_DGRAM or SOCK_PING.
    pub kind: u32,
    pub pid: i32,
    pub state: TcpState,
    pub _pad: [u8; 7],
}
