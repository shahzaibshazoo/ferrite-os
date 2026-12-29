//! Loopback peer UID verification for incoming TCP connections.
//!
//! Because RFB security type None is offered only on `127.0.0.1`, every
//! accepted TCP connection must originate from a local process owned by root
//! (uid 0) or by the graphical session owner.

use core::fmt;
use core::net::{Ipv4Addr, SocketAddr, SocketAddrV4};

use fe_abi::net::{AF_INET, SOCK_STREAM, SocketInfo, TcpState};
use fe_abi::process::ProcInfo;

/// Result of peer authorization check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthError {
    /// Connection endpoint is not IPv4 loopback `127.0.0.1`.
    NonLoopback,
    /// Could not determine the owning UID of the loopback peer socket.
    UnknownPeer,
    /// Owning UID is neither root (`0`) nor the configured session owner.
    Unauthorized {
        /// The UID that owns the connecting process.
        peer_uid: u32,
        /// The UID of the session owner.
        session_uid: u32,
    },
}

impl fmt::Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AuthError::NonLoopback => f.write_str("peer is not on loopback 127.0.0.1"),
            AuthError::UnknownPeer => f.write_str("could not resolve owning UID for loopback peer"),
            AuthError::Unauthorized {
                peer_uid,
                session_uid,
            } => write!(
                f,
                "peer uid {peer_uid} is neither root (0) nor session owner ({session_uid})"
            ),
        }
    }
}

/// Pluggable lookup from a loopback TCP endpoint pair to the owning peer UID.
pub trait PeerAuthorizer {
    /// Return the UID of the local process that owns the client side (`peer_addr`)
    /// connected to `local_addr`, or `None` if it cannot be determined.
    fn peer_uid(&self, peer_addr: SocketAddrV4, local_addr: SocketAddrV4) -> Option<u32>;
}

/// Authorize a connecting TCP peer against `session_uid` and root (`0`).
pub fn authorize_peer(
    authorizer: &dyn PeerAuthorizer,
    peer_addr: SocketAddr,
    local_addr: SocketAddr,
    session_uid: u32,
) -> Result<u32, AuthError> {
    let (SocketAddr::V4(peer_v4), SocketAddr::V4(local_v4)) = (peer_addr, local_addr) else {
        return Err(AuthError::NonLoopback);
    };
    if *peer_v4.ip() != Ipv4Addr::LOCALHOST || *local_v4.ip() != Ipv4Addr::LOCALHOST {
        return Err(AuthError::NonLoopback);
    }
    let uid = authorizer
        .peer_uid(peer_v4, local_v4)
        .ok_or(AuthError::UnknownPeer)?;
    if uid == 0 || uid == session_uid {
        Ok(uid)
    } else {
        Err(AuthError::Unauthorized {
            peer_uid: uid,
            session_uid,
        })
    }
}

/// Look up the client peer UID from Ferrite `socket_list` and `proc_list` tables.
///
/// The client end of a loopback TCP connection has `local == peer_addr` and
/// `remote == local_addr`.
pub fn lookup_uid_from_tables(
    sockets: &[SocketInfo],
    procs: &[ProcInfo],
    peer_addr: SocketAddrV4,
    local_addr: SocketAddrV4,
) -> Option<u32> {
    let peer_ip = peer_addr.ip().octets();
    let peer_port = peer_addr.port();
    let local_ip = local_addr.ip().octets();
    let local_port = local_addr.port();

    let matches_endpoint = |s: &SocketInfo| {
        s.kind == SOCK_STREAM
            && s.local.family == AF_INET as u16
            && s.remote.family == AF_INET as u16
            && s.local.ip == peer_ip
            && s.local.port == peer_port
            && s.remote.ip == local_ip
            && s.remote.port == local_port
            && s.pid > 0
    };

    // Prefer an Established socket entry, falling back to transitional states.
    let sock = sockets
        .iter()
        .find(|s| matches_endpoint(s) && s.state == TcpState::Established)
        .or_else(|| {
            sockets.iter().find(|s| {
                matches_endpoint(s)
                    && matches!(
                        s.state,
                        TcpState::SynSent
                            | TcpState::CloseWait
                            | TcpState::FinWait1
                            | TcpState::FinWait2
                    )
            })
        })?;

    procs.iter().find(|p| p.pid == sock.pid).map(|p| p.uid)
}

/// Parse a Linux `/proc/net/tcp` hex endpoint (`"0100007F:170C"`).
fn parse_proc_net_addr(token: &str) -> Option<SocketAddrV4> {
    let (ip_hex, port_hex) = token.split_once(':')?;
    let ip_raw = u32::from_str_radix(ip_hex, 16).ok()?;
    let port = u16::from_str_radix(port_hex, 16).ok()?;
    Some(SocketAddrV4::new(
        Ipv4Addr::from(ip_raw.to_ne_bytes()),
        port,
    ))
}

/// Look up the client peer UID directly from Linux `/proc/net/tcp` text.
///
/// Columns (0-indexed):
/// `0: sl`, `1: local_address`, `2: rem_address`, `3: st`,
/// `4: tx_queue:rx_queue`, `5: tr:tm->when`, `6: retrnsmt`, `7: uid`.
pub fn lookup_uid_from_proc_net_tcp(
    text: &str,
    peer_addr: SocketAddrV4,
    local_addr: SocketAddrV4,
) -> Option<u32> {
    let mut fallback: Option<u32> = None;
    for line in text.lines().skip(1) {
        let mut fields = line.split_whitespace();
        let Some(_sl) = fields.next() else {
            continue;
        };
        let Some(local_tok) = fields.next() else {
            continue;
        };
        let Some(remote_tok) = fields.next() else {
            continue;
        };
        let Some(state_tok) = fields.next() else {
            continue;
        };
        // Skip tx/rx queue, tr:tm, retrnsmt (3 columns).
        let _q = fields.next();
        let _tr = fields.next();
        let _ret = fields.next();
        let Some(uid_tok) = fields.next() else {
            continue;
        };
        let (Some(sock_local), Some(sock_remote)) = (
            parse_proc_net_addr(local_tok),
            parse_proc_net_addr(remote_tok),
        ) else {
            continue;
        };
        if sock_local != peer_addr || sock_remote != local_addr {
            continue;
        }
        let Ok(uid) = uid_tok.parse::<u32>() else {
            continue;
        };
        let state = u8::from_str_radix(state_tok, 16).unwrap_or(0);
        if state == 0x01 {
            return Some(uid);
        }
        if matches!(state, 0x02 | 0x04 | 0x05 | 0x08) {
            fallback = Some(uid);
        }
    }
    fallback
}

/// System peer authorizer using `fe_ulib::net::socket_list` + `processes` on
/// Ferrite, and `/proc/net/tcp` on host Linux.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemPeerAuthorizer;

impl PeerAuthorizer for SystemPeerAuthorizer {
    fn peer_uid(&self, peer_addr: SocketAddrV4, local_addr: SocketAddrV4) -> Option<u32> {
        #[cfg(target_os = "none")]
        {
            let sockets = fe_ulib::net::socket_list().ok()?;
            let procs = fe_ulib::sys::processes().ok()?;
            lookup_uid_from_tables(&sockets, &procs, peer_addr, local_addr)
        }
        #[cfg(not(target_os = "none"))]
        {
            let content = fe_ulib::fs::read_to_string("/proc/net/tcp").ok()?;
            lookup_uid_from_proc_net_tcp(&content, peer_addr, local_addr)
        }
    }
}

/// Fixed-UID authorizer intended for unit and integration tests.
#[derive(Clone, Copy, Debug)]
pub struct FixedPeerAuthorizer(pub Option<u32>);

impl PeerAuthorizer for FixedPeerAuthorizer {
    fn peer_uid(&self, _peer_addr: SocketAddrV4, _local_addr: SocketAddrV4) -> Option<u32> {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fe_abi::net::SockAddr;
    use fe_ulib::prelude::*;

    #[test]
    fn ferrite_socket_and_proc_table_lookup() {
        let peer = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 42123);
        let local = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 5900);
        let sockets = vec![
            // Server side socket (local=5900, remote=42123) owned by remoted (pid 10)
            SocketInfo {
                local: SockAddr::inet([127, 0, 0, 1], 5900),
                remote: SockAddr::inet([127, 0, 0, 1], 42123),
                kind: SOCK_STREAM,
                pid: 10,
                state: TcpState::Established,
                _pad: [0; 7],
            },
            // Client side socket (local=42123, remote=5900) owned by sshd (pid 42)
            SocketInfo {
                local: SockAddr::inet([127, 0, 0, 1], 42123),
                remote: SockAddr::inet([127, 0, 0, 1], 5900),
                kind: SOCK_STREAM,
                pid: 42,
                state: TcpState::Established,
                _pad: [0; 7],
            },
        ];
        let proc10 = ProcInfo {
            pid: 10,
            uid: 1000,
            ..ProcInfo::default()
        };
        let proc42 = ProcInfo {
            pid: 42,
            uid: 1001,
            ..ProcInfo::default()
        };
        let procs = vec![proc10, proc42];

        assert_eq!(
            lookup_uid_from_tables(&sockets, &procs, peer, local),
            Some(1001)
        );
        assert_eq!(
            lookup_uid_from_tables(
                &sockets,
                &procs,
                SocketAddrV4::new(Ipv4Addr::LOCALHOST, 50000),
                local
            ),
            None
        );
    }

    #[test]
    fn proc_net_tcp_lookup() {
        let loopback_hex = u32::from_ne_bytes([127, 0, 0, 1]);
        let text = format!(
            "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
             \n\
               \t  \n\
             0: {loopback_hex:08X}:170C {loopback_hex:08X}:A48B 01 00000000:00000000 00:00000000 00000000 1000 0 111\n\
             \n\
             1: {loopback_hex:08X}:A48B {loopback_hex:08X}:170C 01 00000000:00000000 00:00000000 00000000 1005 0 222\n"
        );
        let peer = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0xA48B);
        let local = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0x170C);
        assert_eq!(lookup_uid_from_proc_net_tcp(&text, peer, local), Some(1005));
    }

    #[test]
    fn authorization_rules_enforce_root_or_session_uid() {
        let peer = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 40000));
        let local = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 5900));

        assert_eq!(
            authorize_peer(&FixedPeerAuthorizer(Some(0)), peer, local, 1000),
            Ok(0)
        );
        assert_eq!(
            authorize_peer(&FixedPeerAuthorizer(Some(1000)), peer, local, 1000),
            Ok(1000)
        );
        assert_eq!(
            authorize_peer(&FixedPeerAuthorizer(Some(1001)), peer, local, 1000),
            Err(AuthError::Unauthorized {
                peer_uid: 1001,
                session_uid: 1000
            })
        );
        assert_eq!(
            authorize_peer(&FixedPeerAuthorizer(None), peer, local, 1000),
            Err(AuthError::UnknownPeer)
        );

        let remote_peer = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 5), 40000));
        assert_eq!(
            authorize_peer(&FixedPeerAuthorizer(Some(0)), remote_peer, local, 1000),
            Err(AuthError::NonLoopback)
        );
    }
}
