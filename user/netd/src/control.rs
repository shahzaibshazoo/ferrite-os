//! Local IPC control server for `netd`.
//!
//! Uses the same line-oriented text protocol as `init` (`user/sysutils`):
//! clients send one command per line and receive zero or more data lines
//! terminated by `ok`, or a single `error REASON` line.
//!
//! Enforces strict bounds on simultaneous client count, line length, output
//! buffer size and idle time, and restricts state-changing commands to root
//! and members of the `admin` group via `LocalStream::peer_uid`.

use core::net::Ipv4Addr;

use fe_ulib::Errno;
use fe_ulib::io::{Read, Write};
use fe_ulib::net::{LocalListener, LocalStream};
use fe_ulib::poll::{POLLIN, POLLOUT, PollFd, pollfd};
use fe_ulib::prelude::*;

use crate::config::{
    ControlSettings, MAX_DNS_SERVERS, is_valid_dns_ip, is_valid_gateway, is_valid_host_ip,
    is_valid_hostname, is_valid_iface_name, parse_cidr, split_list,
};

/// Maximum accepted length of a single control command line (bytes).
pub const MAX_COMMAND_LEN: usize = 512;
/// Maximum queued outbound response bytes per client.
pub const MAX_RESPONSE_BYTES: usize = 65_536;
const NS_PER_SEC: u64 = 1_000_000_000;

/// Parsed control command from a local IPC client.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ControlCommand {
    /// Connectivity check (`ping`).
    Ping,
    /// High-level daemon summary (`status`).
    Status,
    /// Detailed interface list (`interfaces`).
    Interfaces,
    /// Current DNS resolver configuration (`dns`).
    Dns,
    /// SNTP clock synchronisation status (`time`).
    Time,
    /// mDNS responder and DNS-SD status (`mdns`).
    Mdns,
    /// DHCP client status (`dhcp`).
    Dhcp,
    /// Reload `/etc/ferrite.conf` (admin only).
    Reload,
    /// Trigger an immediate SNTP sync round (admin only).
    SyncNow,
    /// Trigger an immediate mDNS announcement (admin only).
    MdnsAnnounce,
    /// Switch interface to automatic mode (admin only).
    SetAuto {
        /// Optional interface name (defaults to primary managed interface).
        iface: Option<String>,
    },
    /// Configure a static IPv4 address on an interface (admin only).
    SetStatic {
        /// Target interface name.
        iface: String,
        /// IPv4 host address.
        ip: Ipv4Addr,
        /// CIDR prefix length.
        prefix: u8,
        /// Optional default gateway.
        gateway: Option<Ipv4Addr>,
        /// Optional DNS nameservers.
        dns: Vec<Ipv4Addr>,
    },
    /// Update system hostname and mDNS label (admin only).
    SetHostname {
        /// New machine hostname.
        name: String,
    },
}

impl ControlCommand {
    /// True if executing this command requires root or `admin` group privileges.
    pub fn requires_admin(&self) -> bool {
        matches!(
            self,
            Self::Reload
                | Self::SyncNow
                | Self::MdnsAnnounce
                | Self::SetAuto { .. }
                | Self::SetStatic { .. }
                | Self::SetHostname { .. }
        )
    }

    /// Parse and validate one untrusted control command line.
    pub fn parse(raw_line: &str) -> Result<Self, &'static str> {
        let line = raw_line.trim_end_matches(['\r', '\n']);
        if line.len() > MAX_COMMAND_LEN {
            return Err("command too long");
        }
        if line
            .bytes()
            .any(|b| b == 0 || (b < 0x20 && b != b'\t') || b == 0x7F)
        {
            return Err("control characters are not allowed");
        }
        let tokens: Vec<&str> = line.split_whitespace().collect();
        let Some(&cmd) = tokens.first() else {
            return Err("empty command");
        };
        let args = &tokens[1..];
        match cmd {
            "ping" if args.is_empty() => Ok(Self::Ping),
            "status" if args.is_empty() => Ok(Self::Status),
            "interfaces" if args.is_empty() => Ok(Self::Interfaces),
            "dns" if args.is_empty() => Ok(Self::Dns),
            "time" if args.is_empty() => Ok(Self::Time),
            "mdns" if args.is_empty() => Ok(Self::Mdns),
            "dhcp" if args.is_empty() => Ok(Self::Dhcp),
            "reload" if args.is_empty() => Ok(Self::Reload),
            "sync-now" if args.is_empty() => Ok(Self::SyncNow),
            "mdns-announce" if args.is_empty() => Ok(Self::MdnsAnnounce),
            "set-auto" => {
                if args.len() > 1 {
                    return Err("usage: set-auto [IFACE]");
                }
                if let Some(&iface) = args.first() {
                    if !is_valid_iface_name(iface) {
                        return Err("invalid interface name");
                    }
                    Ok(Self::SetAuto {
                        iface: Some(iface.to_string()),
                    })
                } else {
                    Ok(Self::SetAuto { iface: None })
                }
            }
            "set-static" => parse_set_static(args),
            "set-hostname" => {
                if args.len() != 1 {
                    return Err("usage: set-hostname NAME");
                }
                if !is_valid_hostname(args[0]) {
                    return Err("invalid hostname");
                }
                Ok(Self::SetHostname {
                    name: args[0].to_string(),
                })
            }
            "ping" | "status" | "interfaces" | "dns" | "time" | "mdns" | "dhcp" | "reload"
            | "sync-now" | "mdns-announce" => Err("unexpected arguments"),
            _ => Err("unknown command"),
        }
    }
}

fn parse_set_static(args: &[&str]) -> Result<ControlCommand, &'static str> {
    if args.len() < 2 {
        return Err("usage: set-static IFACE IP/PREFIX [via GW] [dns DNS1[,DNS2]]");
    }
    let iface = args[0];
    if !is_valid_iface_name(iface) {
        return Err("invalid interface name");
    }
    let (ip, prefix) = parse_cidr(args[1]).map_err(|_| "invalid IPv4/prefix")?;
    if !is_valid_host_ip(ip, prefix) {
        return Err("address is not a usable host address");
    }
    let mut gateway: Option<Ipv4Addr> = None;
    let mut dns: Vec<Ipv4Addr> = Vec::new();
    let mut i = 2usize;
    while i < args.len() {
        match args[i] {
            "via" => {
                let Some(&gw_str) = args.get(i + 1) else {
                    return Err("missing gateway after via");
                };
                let gw: Ipv4Addr = gw_str.parse().map_err(|_| "invalid gateway address")?;
                if !is_valid_gateway(gw, ip, prefix) {
                    return Err("gateway is not on the interface subnet");
                }
                gateway = Some(gw);
                i += 2;
            }
            "dns" => {
                let Some(&dns_str) = args.get(i + 1) else {
                    return Err("missing nameserver after dns");
                };
                for part in split_list(dns_str) {
                    let addr: Ipv4Addr = part.parse().map_err(|_| "invalid DNS address")?;
                    if !is_valid_dns_ip(addr) {
                        return Err("DNS address must be a valid unicast IPv4");
                    }
                    if !dns.contains(&addr) && dns.len() < MAX_DNS_SERVERS {
                        dns.push(addr);
                    }
                }
                i += 2;
            }
            _ => return Err("unexpected argument in set-static"),
        }
    }
    Ok(ControlCommand::SetStatic {
        iface: iface.to_string(),
        ip,
        prefix,
        gateway,
        dns,
    })
}

/// Format a successful multi-line control response terminated by `ok\n`.
pub fn format_ok(lines: &[String]) -> String {
    let mut out = String::new();
    for line in lines {
        out.push_str(line);
        out.push('\n');
    }
    out.push_str("ok\n");
    out
}

/// Format an error control response (`error REASON\n`).
pub fn format_error(reason: &str) -> String {
    format!("error {reason}\n")
}

struct ClientSlot {
    stream: LocalStream,
    peer_uid: u32,
    is_admin: bool,
    read_buf: Vec<u8>,
    write_buf: Vec<u8>,
    write_pos: usize,
    last_activity_ns: u64,
    close_after_write: bool,
}

/// Non-blocking local control socket server integrated into the main `poll` loop.
pub struct ControlServer {
    listener: LocalListener,
    max_clients: usize,
    idle_timeout_ns: u64,
    clients: Vec<ClientSlot>,
    rejected_over_limit: u64,
}

impl ControlServer {
    /// Bind the named local control socket in non-blocking mode.
    pub fn bind(settings: &ControlSettings) -> Result<Self, Errno> {
        let listener = LocalListener::bind(&settings.socket_name)?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            listener,
            max_clients: settings.max_clients,
            idle_timeout_ns: settings.idle_timeout_secs.saturating_mul(NS_PER_SEC),
            clients: Vec::new(),
            rejected_over_limit: 0,
        })
    }

    /// Update limits on configuration reload.
    pub fn update_limits(&mut self, settings: &ControlSettings) {
        self.max_clients = settings.max_clients;
        self.idle_timeout_ns = settings.idle_timeout_secs.saturating_mul(NS_PER_SEC);
    }

    /// Number of currently connected clients.
    #[cfg(test)]
    pub fn client_count(&self) -> usize {
        self.clients.len()
    }

    /// Count of connections refused due to the client ceiling.
    #[cfg(test)]
    pub fn rejected_over_limit(&self) -> u64 {
        self.rejected_over_limit
    }

    /// Earliest idle-eviction deadline among active clients, if any.
    pub fn next_deadline_ns(&self) -> Option<u64> {
        self.clients
            .iter()
            .map(|c| c.last_activity_ns.saturating_add(self.idle_timeout_ns))
            .min()
    }

    /// Number of slots reserved exclusively for `uid == 0` / admin peers.
    pub(crate) fn admin_reserved_slots(&self) -> usize {
        if self.max_clients >= 2 {
            (self.max_clients / 4).max(1)
        } else {
            0
        }
    }

    /// Maximum concurrent connections allowed from all non-admin peers combined.
    pub(crate) fn non_admin_total_limit(&self) -> usize {
        self.max_clients.saturating_sub(self.admin_reserved_slots())
    }

    /// Maximum concurrent connections allowed from any single non-admin UID.
    pub(crate) fn non_admin_per_uid_limit(&self) -> usize {
        let total = self.non_admin_total_limit();
        if total == 0 {
            0
        } else {
            (total / 2).clamp(1, 4)
        }
    }

    /// Check whether a new connection from `(peer_uid, is_admin)` may take a slot.
    pub(crate) fn allows_peer(&self, peer_uid: u32, is_admin: bool) -> bool {
        if self.clients.len() >= self.max_clients {
            return false;
        }
        if is_admin {
            return true;
        }
        let non_admin_count = self.clients.iter().filter(|c| !c.is_admin).count();
        if non_admin_count >= self.non_admin_total_limit() {
            return false;
        }
        let same_uid_count = self
            .clients
            .iter()
            .filter(|c| !c.is_admin && c.peer_uid == peer_uid)
            .count();
        same_uid_count < self.non_admin_per_uid_limit()
    }

    /// Append listener and client descriptors into `fds` for `poll::poll`.
    pub fn register_pollfds(&self, fds: &mut Vec<PollFd>) {
        if self.clients.len() < self.max_clients {
            fds.push(pollfd(&self.listener, POLLIN));
        }
        for client in &self.clients {
            let mut events = 0u16;
            if !client.close_after_write {
                events |= POLLIN;
            }
            if client.write_pos < client.write_buf.len() {
                events |= POLLOUT;
            }
            if events != 0 {
                fds.push(pollfd(&client.stream, events));
            }
        }
    }

    /// Accept waiting connections while slots remain available, enforcing
    /// per-UID caps and reserved admin slots so unprivileged users cannot
    /// exhaust `max_clients`.
    pub fn accept(&mut self, now_ns: u64, mut is_admin: impl FnMut(u32) -> bool) {
        self.accept_inner(now_ns, |stream| {
            let uid = stream.peer_uid()?;
            Ok((uid, uid == 0 || is_admin(uid)))
        });
    }

    fn accept_inner(
        &mut self,
        now_ns: u64,
        mut classify: impl FnMut(&LocalStream) -> Result<(u32, bool), Errno>,
    ) {
        for _ in 0..16 {
            if self.clients.len() >= self.max_clients {
                break;
            }
            match self.listener.accept() {
                Ok((mut stream, _)) => {
                    if stream.set_nonblocking(true).is_err() {
                        continue;
                    }
                    let Ok((peer_uid, admin)) = classify(&stream) else {
                        continue;
                    };
                    if !self.allows_peer(peer_uid, admin) {
                        self.rejected_over_limit = self.rejected_over_limit.saturating_add(1);
                        let _ = stream.write_all(b"error too many clients\n");
                        continue;
                    }
                    self.clients.push(ClientSlot {
                        stream,
                        peer_uid,
                        is_admin: admin,
                        read_buf: Vec::new(),
                        write_buf: Vec::new(),
                        write_pos: 0,
                        last_activity_ns: now_ns,
                        close_after_write: false,
                    });
                }
                Err(Errno::EAGAIN | Errno::EINTR) => break,
                Err(_) => break,
            }
        }
    }

    /// Accept waiting connections (treating `uid == 0` as admin), drain readable
    /// client commands, flush queued replies and evict idle or closed clients.
    #[cfg(test)]
    pub fn service(&mut self, now_ns: u64, dispatch: impl FnMut(u32, &str) -> String) {
        self.accept(now_ns, |uid| uid == 0);
        self.service_clients(now_ns, dispatch);
    }

    /// Drain readable client commands, flush queued replies and evict idle or
    /// closed clients without calling `accept`.
    pub fn service_clients(&mut self, now_ns: u64, mut dispatch: impl FnMut(u32, &str) -> String) {
        let mut idx = 0usize;
        while idx < self.clients.len() {
            let mut drop_client = false;

            // Idle eviction check.
            if now_ns.saturating_sub(self.clients[idx].last_activity_ns) >= self.idle_timeout_ns {
                drop_client = true;
            }

            // Read incoming bytes if not closing.
            if !drop_client && !self.clients[idx].close_after_write {
                let mut chunk = [0u8; 512];
                loop {
                    match self.clients[idx].stream.read(&mut chunk) {
                        Ok(0) => {
                            if self.clients[idx].write_pos >= self.clients[idx].write_buf.len() {
                                drop_client = true;
                            } else {
                                self.clients[idx].close_after_write = true;
                            }
                            break;
                        }
                        Ok(n) => {
                            let slot = &mut self.clients[idx];
                            slot.last_activity_ns = now_ns;
                            slot.read_buf
                                .extend_from_slice(&chunk[..n.min(chunk.len())]);
                            if let Some(nl) = slot.read_buf.iter().position(|&b| b == b'\n') {
                                let line_len = if nl > 0 && slot.read_buf[nl - 1] == b'\r' {
                                    nl - 1
                                } else {
                                    nl
                                };
                                if line_len > MAX_COMMAND_LEN {
                                    queue_reply(slot, &format_error("command too long"));
                                    slot.close_after_write = true;
                                }
                                break;
                            }
                            if slot.read_buf.len() > MAX_COMMAND_LEN + 1 {
                                queue_reply(slot, &format_error("command too long"));
                                slot.close_after_write = true;
                                break;
                            }
                        }
                        Err(Errno::EAGAIN) => break,
                        Err(Errno::EINTR) => {}
                        Err(_) => {
                            drop_client = true;
                            break;
                        }
                    }
                }

                // Process the first complete line in `read_buf`.
                if !drop_client
                    && !self.clients[idx].close_after_write
                    && let Some(nl) = self.clients[idx].read_buf.iter().position(|&b| b == b'\n')
                {
                    let raw_line: Vec<u8> = self.clients[idx].read_buf.drain(..=nl).collect();
                    let uid = self.clients[idx].peer_uid;
                    let reply = match core::str::from_utf8(&raw_line) {
                        Ok(s) => dispatch(uid, s),
                        Err(_) => format_error("command must be valid UTF-8"),
                    };
                    let slot = &mut self.clients[idx];
                    queue_reply(slot, &reply);
                    // One request/response per connection keeps compatibility with `sysutils` clients.
                    slot.close_after_write = true;
                }
            }

            // Flush outbound response bytes.
            if !drop_client {
                let slot = &mut self.clients[idx];
                while slot.write_pos < slot.write_buf.len() {
                    match slot.stream.write(&slot.write_buf[slot.write_pos..]) {
                        Ok(0) => {
                            drop_client = true;
                            break;
                        }
                        Ok(n) => {
                            slot.write_pos += n;
                            slot.last_activity_ns = now_ns;
                        }
                        Err(Errno::EAGAIN) => break,
                        Err(Errno::EINTR) => {}
                        Err(_) => {
                            drop_client = true;
                            break;
                        }
                    }
                }
                if slot.write_pos >= slot.write_buf.len() {
                    slot.write_buf.clear();
                    slot.write_pos = 0;
                    if slot.close_after_write {
                        drop_client = true;
                    }
                }
            }

            if drop_client {
                self.clients.swap_remove(idx);
            } else {
                idx += 1;
            }
        }
    }
}

fn queue_reply(slot: &mut ClientSlot, reply: &str) {
    let bytes = reply.as_bytes();
    let room = MAX_RESPONSE_BYTES.saturating_sub(slot.write_buf.len());
    let take = bytes.len().min(room);
    slot.write_buf.extend_from_slice(&bytes[..take]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_read_and_write_control_commands_strictly() {
        assert_eq!(ControlCommand::parse("ping\n"), Ok(ControlCommand::Ping));
        assert!(!ControlCommand::Ping.requires_admin());
        assert_eq!(
            ControlCommand::parse("status\r\n"),
            Ok(ControlCommand::Status)
        );
        assert_eq!(
            ControlCommand::parse("reload\n"),
            Ok(ControlCommand::Reload)
        );
        assert!(ControlCommand::Reload.requires_admin());

        assert_eq!(
            ControlCommand::parse("set-auto eth0\n"),
            Ok(ControlCommand::SetAuto {
                iface: Some(String::from("eth0"))
            })
        );
        assert_eq!(
            ControlCommand::parse(
                "set-static eth0 192.0.2.20/24 via 192.0.2.1 dns 192.0.2.53,198.51.100.53\n"
            ),
            Ok(ControlCommand::SetStatic {
                iface: String::from("eth0"),
                ip: Ipv4Addr::new(192, 0, 2, 20),
                prefix: 24,
                gateway: Some(Ipv4Addr::new(192, 0, 2, 1)),
                dns: vec![
                    Ipv4Addr::new(192, 0, 2, 53),
                    Ipv4Addr::new(198, 51, 100, 53)
                ],
            })
        );
        assert_eq!(
            ControlCommand::parse("set-hostname pi4-lab\n"),
            Ok(ControlCommand::SetHostname {
                name: String::from("pi4-lab")
            })
        );

        // Reject invalid, oversized and control-char inputs.
        assert!(ControlCommand::parse("").is_err());
        assert!(ControlCommand::parse("unknown-cmd").is_err());
        assert!(ControlCommand::parse("status extra").is_err());
        assert!(ControlCommand::parse("ping\x00evil").is_err());
        assert!(ControlCommand::parse("ping\x1b[31m").is_err());
        let giant = "a".repeat(MAX_COMMAND_LEN + 10);
        assert_eq!(ControlCommand::parse(&giant), Err("command too long"));
        assert!(ControlCommand::parse("set-static eth0 192.0.2.20/24 via 198.51.100.1").is_err());
        assert!(ControlCommand::parse("set-static eth0 192.0.2.0/24").is_err());
        assert!(ControlCommand::parse("set-hostname -bad").is_err());
    }

    #[test]
    fn register_pollfds_omits_listener_at_capacity_and_pollin_when_closing() {
        use fe_ulib::poll::AsFd;

        let sock_name = format!("netd-ctrl-poll-{}", fe_ulib::process::id());
        let settings = ControlSettings {
            enabled: true,
            socket_name: sock_name.clone(),
            max_clients: 2,
            idle_timeout_secs: 10,
        };
        let mut srv = ControlServer::bind(&settings).unwrap();
        let listener_fd = srv.listener.as_raw_fd();

        // When below capacity, listener is registered.
        let mut fds = Vec::new();
        srv.register_pollfds(&mut fds);
        assert!(fds.iter().any(|f| f.fd == listener_fd));

        // Fill capacity with 2 clients + 1 waiting in backlog.
        let mut c1 = LocalStream::connect(&sock_name).unwrap();
        let _c2 = LocalStream::connect(&sock_name).unwrap();
        let mut c3 = LocalStream::connect(&sock_name).unwrap();

        srv.accept_inner(10 * NS_PER_SEC, |_| Ok((0, true)));
        srv.service_clients(10 * NS_PER_SEC, |_uid, line| {
            if line.trim() == "ping" {
                String::from("pong\nok\n")
            } else {
                String::from("error bad\n")
            }
        });
        assert_eq!(srv.client_count(), 2);

        // At capacity: listener must be omitted from pollfds so poll() never busy-spins.
        fds.clear();
        srv.register_pollfds(&mut fds);
        assert!(
            !fds.iter().any(|f| f.fd == listener_fd),
            "listener must be omitted from pollfds at max_clients"
        );

        // When a client has close_after_write=true and pending outbound bytes, register POLLOUT only.
        srv.clients[0].close_after_write = true;
        srv.clients[0].write_buf = b"pong\nok\n".to_vec();
        srv.clients[0].write_pos = 0;
        let c0_fd = srv.clients[0].stream.as_raw_fd();
        fds.clear();
        srv.register_pollfds(&mut fds);
        let c0_pfd = fds.iter().find(|f| f.fd == c0_fd).unwrap();
        assert_eq!(
            c0_pfd.events & POLLIN,
            0,
            "POLLIN must not be registered when close_after_write is true"
        );
        assert_ne!(c0_pfd.events & POLLOUT, 0);

        // Flushing c1 frees a slot (listener was skipped while at capacity).
        srv.accept_inner(10 * NS_PER_SEC + 1, |_| Ok((0, true)));
        srv.service_clients(10 * NS_PER_SEC + 1, |_uid, _| String::from("ok\n"));
        assert_eq!(srv.client_count(), 1);
        let mut buf = [0u8; 64];
        c1.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let n = c1.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"pong\nok\n");

        // Now below capacity -> listener automatically resumes in pollfds and c3 is accepted & served.
        fds.clear();
        srv.register_pollfds(&mut fds);
        assert!(
            fds.iter().any(|f| f.fd == listener_fd),
            "listener must resume in pollfds once a slot frees"
        );
        c3.write_all(b"ping\n").unwrap();
        srv.accept_inner(10 * NS_PER_SEC + 2, |_| Ok((0, true)));
        srv.service_clients(10 * NS_PER_SEC + 2, |_uid, line| {
            if line.trim() == "ping" {
                String::from("pong\nok\n")
            } else {
                String::from("error bad\n")
            }
        });
        c3.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let n = c3.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"pong\nok\n");
    }

    #[test]
    fn non_admin_per_uid_cap_and_reserved_admin_slots_prevent_exhaustion() {
        let sock_name = format!("netd-ctrl-quota-{}", fe_ulib::process::id());
        let settings = ControlSettings {
            enabled: true,
            socket_name: sock_name.clone(),
            max_clients: 8, // 2 reserved for admin, 6 non-admin total, 3 per non-admin UID
            idle_timeout_secs: 10,
        };
        let mut srv = ControlServer::bind(&settings).unwrap();
        assert_eq!(srv.admin_reserved_slots(), 2);
        assert_eq!(srv.non_admin_total_limit(), 6);
        assert_eq!(srv.non_admin_per_uid_limit(), 3);

        // Single non-admin UID 1000 tries 4 concurrent connections -> 3 accepted, 4th rejected.
        let _u1_a = LocalStream::connect(&sock_name).unwrap();
        let _u1_b = LocalStream::connect(&sock_name).unwrap();
        let _u1_c = LocalStream::connect(&sock_name).unwrap();
        let mut u1_d = LocalStream::connect(&sock_name).unwrap();
        srv.accept_inner(10 * NS_PER_SEC, |_| Ok((1000, false)));
        assert_eq!(srv.client_count(), 3);
        assert_eq!(srv.rejected_over_limit(), 1);
        let mut buf = [0u8; 64];
        u1_d.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let n = u1_d.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"error too many clients\n");

        // Second non-admin UID 1001 fills remaining 3 non-admin slots (total 6/8).
        let _u2_a = LocalStream::connect(&sock_name).unwrap();
        let _u2_b = LocalStream::connect(&sock_name).unwrap();
        let _u2_c = LocalStream::connect(&sock_name).unwrap();
        srv.accept_inner(10 * NS_PER_SEC, |_| Ok((1001, false)));
        assert_eq!(srv.client_count(), 6);

        // Third non-admin UID 1002 must be rejected so 2 slots stay reserved for admin.
        let mut u3_a = LocalStream::connect(&sock_name).unwrap();
        srv.accept_inner(10 * NS_PER_SEC, |_| Ok((1002, false)));
        assert_eq!(srv.client_count(), 6);
        assert_eq!(srv.rejected_over_limit(), 2);
        u3_a.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let n = u3_a.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"error too many clients\n");

        // Admin (uid 0) still connects and gets served in the reserved slots.
        let mut admin = LocalStream::connect(&sock_name).unwrap();
        admin.write_all(b"ping\n").unwrap();
        srv.accept_inner(10 * NS_PER_SEC, |_| Ok((0, true)));
        assert_eq!(srv.client_count(), 7);
        srv.service_clients(10 * NS_PER_SEC, |_uid, line| {
            if line.trim() == "ping" {
                String::from("pong\nok\n")
            } else {
                String::from("error bad\n")
            }
        });
        admin
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let n = admin.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"pong\nok\n");
    }

    #[test]
    fn read_loop_breaks_at_first_newline_and_checks_first_line_length() {
        let sock_name = format!("netd-ctrl-nl-{}", fe_ulib::process::id());
        let settings = ControlSettings {
            enabled: true,
            socket_name: sock_name.clone(),
            max_clients: 4,
            idle_timeout_secs: 10,
        };
        let mut srv = ControlServer::bind(&settings).unwrap();

        // Send a short valid command followed immediately by >MAX_COMMAND_LEN trailing bytes.
        let mut c1 = LocalStream::connect(&sock_name).unwrap();
        let mut payload = b"ping\n".to_vec();
        payload.extend(core::iter::repeat_n(b'x', MAX_COMMAND_LEN + 100));
        c1.write_all(&payload).unwrap();

        srv.service(10 * NS_PER_SEC, |_uid, line| {
            match ControlCommand::parse(line) {
                Ok(ControlCommand::Ping) => format_ok(&[String::from("pong")]),
                Ok(_) => format_ok(&[]),
                Err(e) => format_error(e),
            }
        });
        let mut buf = [0u8; 128];
        c1.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let n = c1.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"pong\nok\n");

        // A line exceeding MAX_COMMAND_LEN before the first newline must still be rejected.
        let mut c2 = LocalStream::connect(&sock_name).unwrap();
        let mut too_long = vec![b'a'; MAX_COMMAND_LEN + 1];
        too_long.push(b'\n');
        c2.write_all(&too_long).unwrap();
        srv.service(
            10 * NS_PER_SEC + 1,
            |_uid, line| match ControlCommand::parse(line) {
                Ok(_) => format_ok(&[]),
                Err(e) => format_error(e),
            },
        );
        c2.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let n = c2.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"error command too long\n");
    }
}
