//! Unified `netd` coordinator and non-blocking `poll`-driven event loop.
//!
//! Combines interface discovery and link monitoring, static or DHCPv4
//! addressing, atomic `/etc/resolv.conf` management, SNTP clock synchronisation,
//! mDNS/DNS-SD responses and the local IPC control server with zero busy-spinning.

use core::net::{Ipv4Addr, SocketAddr, SocketAddrV4};

use fe_ulib::Errno;
use fe_ulib::net::UdpSocket;
use fe_ulib::poll::{self, POLLIN, PollFd, pollfd};
use fe_ulib::prelude::*;
use fe_ulib::signal;

use crate::config::{AddressMode, NetdConfig, is_valid_hostname};
use crate::control::{ControlCommand, ControlServer, format_error, format_ok};
use crate::dhcp::{DHCP_CLIENT_PORT, DhcpAction, DhcpClient};
use crate::iface::{IfaceEvent, IfaceManager, build_static_net_config};
use crate::mdns::{MDNS_MULTICAST_IP, MDNS_TTL, MdnsResponder, MdnsSend, detect_running_services};
use crate::sntp::{SntpClient, SntpSend};
use crate::sys_if::{NetSystem, RealSystem};

const NS_PER_SEC: u64 = 1_000_000_000;
const MAX_PACKETS_PER_POLL: usize = 64;
const MAX_POLL_SLEEP_MS: u64 = 5_000;
const MIN_POLL_SLEEP_MS: u64 = 10;

/// Outbound UDP datagrams produced by one step of [`NetdCore`].
#[derive(Clone, Debug, Default)]
pub struct DaemonOutbound {
    /// Outbound userspace DHCPv4 datagrams.
    pub dhcp: Vec<(SocketAddrV4, Vec<u8>)>,
    /// Outbound SNTPv4 requests.
    pub sntp: Vec<SntpSend>,
    /// Outbound mDNS probes, announcements, replies and goodbyes.
    pub mdns: Vec<MdnsSend>,
}

impl DaemonOutbound {
    fn extend(&mut self, other: Self) {
        self.dhcp.extend(other.dhcp);
        self.sntp.extend(other.sntp);
        self.mdns.extend(other.mdns);
    }
}

/// Socket-independent daemon core driving all state machines through [`NetSystem`].
pub struct NetdCore<S: NetSystem> {
    sys: S,
    config_path: String,
    config: NetdConfig,
    ifaces: IfaceManager,
    dhcp: DhcpClient,
    sntp: SntpClient,
    mdns: MdnsResponder,
    hostname: String,
    last_sys_hostname: Option<String>,
    started_mono_ns: u64,
    next_iface_poll_ns: u64,
    verbose: bool,
}

impl<S: NetSystem> NetdCore<S> {
    /// Construct the daemon core from a validated configuration and system handle.
    pub fn new(sys: S, config: NetdConfig, config_path: String, verbose: bool) -> Self {
        let now_ns = sys.monotonic_ns();
        let sys_host = sys.hostname().ok().filter(|h| !h.is_empty());
        let hostname = config
            .hostname
            .clone()
            .or_else(|| sys_host.clone())
            .filter(|h| !h.is_empty())
            .unwrap_or_else(|| String::from("ferrite"));
        let ifaces = IfaceManager::new(config.network.clone());
        let dhcp = DhcpClient::new([0; 6], hostname.clone());
        let sntp = SntpClient::new(config.ntp.clone(), now_ns);
        let mdns = MdnsResponder::new(config.mdns.clone(), &hostname);
        Self {
            sys,
            config_path,
            config,
            ifaces,
            dhcp,
            sntp,
            mdns,
            hostname,
            last_sys_hostname: sys_host,
            started_mono_ns: now_ns,
            next_iface_poll_ns: now_ns,
            verbose,
        }
    }

    /// Borrow the underlying system handle.
    pub fn sys(&self) -> &S {
        &self.sys
    }

    /// Mutably borrow the underlying system handle (used in tests).
    #[cfg(test)]
    pub fn sys_mut(&mut self) -> &mut S {
        &mut self.sys
    }

    /// Current configuration.
    pub fn config(&self) -> &NetdConfig {
        &self.config
    }

    /// Current interface manager state.
    #[cfg(test)]
    pub fn ifaces(&self) -> &IfaceManager {
        &self.ifaces
    }

    /// Current DHCPv4 client state.
    #[cfg(test)]
    pub fn dhcp(&self) -> &DhcpClient {
        &self.dhcp
    }

    /// Current SNTP client state.
    #[cfg(test)]
    pub fn sntp(&self) -> &SntpClient {
        &self.sntp
    }

    /// Current mDNS responder state.
    #[cfg(test)]
    pub fn mdns(&self) -> &MdnsResponder {
        &self.mdns
    }

    /// Run initial network configuration, interface discovery and first timer tick.
    pub fn startup(&mut self) -> DaemonOutbound {
        if let Some(configured_host) = self.config.hostname.clone()
            && self.last_sys_hostname.as_deref() != Some(configured_host.as_str())
            && self.sys.set_hostname(&configured_host).is_ok()
        {
            self.last_sys_hostname = Some(configured_host);
        }
        if let Err(err) = self.ifaces.apply_configured_mode(&mut self.sys) {
            if !matches!(err, Errno::EPERM | Errno::EOPNOTSUPP) {
                eprintln!("netd: initial network configure failed: {err}");
            } else if self.verbose {
                eprintln!("netd: kernel network configure unavailable in this environment: {err}");
            }
        }
        self.tick()
    }

    /// Advance all periodic timers and state machines without blocking.
    pub fn tick(&mut self) -> DaemonOutbound {
        let mut out = DaemonOutbound::default();
        let now_ns = self.sys.monotonic_ns();

        // 1. Poll interfaces, hostname and local services on schedule.
        if now_ns >= self.next_iface_poll_ns {
            let poll_ns = self
                .config
                .network
                .poll_interval_secs
                .saturating_mul(NS_PER_SEC);
            self.next_iface_poll_ns = now_ns.saturating_add(poll_ns);
            self.poll_system_state(now_ns, &mut out);
        }

        // 2. Advance userspace DHCPv4 state machine if active.
        if self.config.network.mode == AddressMode::DhcpUserspace {
            let rand = self.sys.random_u64();
            let actions = self.dhcp.tick(now_ns, rand);
            self.apply_dhcp_actions(actions, &mut out);
        }

        // 3. Advance SNTP client timers and gentle slew steps.
        let has_network = self.ifaces.has_link() && self.ifaces.primary_ip().is_some();
        let (sntp_sends, _clock_action) = self.sntp.tick(&mut self.sys, has_network);
        out.sntp.extend(sntp_sends);

        // 4. Advance mDNS probe and announcement timers.
        out.mdns.extend(self.mdns.tick(now_ns));

        out
    }

    fn poll_system_state(&mut self, now_ns: u64, out: &mut DaemonOutbound) {
        // Track live system hostname changes (for example `hostname --save`).
        if let Ok(live_host) = self.sys.hostname()
            && !live_host.is_empty()
            && self.last_sys_hostname.as_deref() != Some(live_host.as_str())
        {
            self.last_sys_hostname = Some(live_host.clone());
            if live_host != self.hostname {
                self.hostname = live_host;
                self.dhcp.set_hostname(self.hostname.clone());
                out.mdns
                    .extend(self.mdns.set_base_hostname(&self.hostname, now_ns));
            }
        }

        // Poll kernel interfaces and react to link/address/DNS events.
        if let Ok(events) = self.ifaces.poll(&mut self.sys) {
            if let Some(primary) = self.ifaces.primary() {
                self.dhcp.set_mac(primary.mac);
            }
            for ev in events {
                match ev {
                    IfaceEvent::LinkUp { .. } => {
                        if self.config.network.mode == AddressMode::DhcpUserspace {
                            self.dhcp.on_link_up(now_ns);
                        }
                        self.sntp.on_link_up(now_ns);
                    }
                    IfaceEvent::LinkDown { .. } => {
                        if self.config.network.mode == AddressMode::DhcpUserspace {
                            let actions = self.dhcp.on_link_down();
                            self.apply_dhcp_actions(actions, out);
                        }
                    }
                    IfaceEvent::AddressChanged { new, .. } => {
                        out.mdns.extend(self.mdns.set_address(new, now_ns));
                        if new.is_some() {
                            self.sntp.on_link_up(now_ns);
                        }
                    }
                    IfaceEvent::DnsChanged { .. } => {}
                }
            }
        }

        // Poll running services (`sshd`, `remoted`) for mDNS DNS-SD.
        let services = detect_running_services(&self.sys, &self.config.mdns);
        out.mdns.extend(self.mdns.set_services(services, now_ns));
    }

    fn apply_dhcp_actions(&mut self, actions: Vec<DhcpAction>, out: &mut DaemonOutbound) {
        for act in actions {
            match act {
                DhcpAction::SendPacket { dest, payload } => {
                    out.dhcp.push((dest, payload));
                }
                DhcpAction::ApplyLease(lease) => {
                    if let Ok(cfg) = build_static_net_config(
                        &self.config.network.interface,
                        lease.ip,
                        lease.prefix,
                        lease.gateway,
                        &lease.dns,
                    ) {
                        let _ = self.sys.configure(&cfg);
                    }
                    let _ = self.ifaces.set_dhcp_resolver(
                        lease.dns.clone(),
                        lease.domain_name.clone(),
                        &mut self.sys,
                    );
                    if !lease.ntp_servers.is_empty() {
                        self.sntp.set_dhcp_servers(lease.ntp_servers);
                    }
                    let now_ns = self.sys.monotonic_ns();
                    out.mdns
                        .extend(self.mdns.set_address(Some(lease.ip), now_ns));
                }
                DhcpAction::ClearLease => {
                    let _ = self
                        .ifaces
                        .set_dhcp_resolver(Vec::new(), None, &mut self.sys);
                    let now_ns = self.sys.monotonic_ns();
                    out.mdns.extend(self.mdns.set_address(None, now_ns));
                }
            }
        }
    }

    /// Process an incoming DHCPv4 datagram (userspace DHCP mode).
    pub fn handle_dhcp_packet(&mut self, buf: &[u8]) -> DaemonOutbound {
        let mut out = DaemonOutbound::default();
        if self.config.network.mode != AddressMode::DhcpUserspace {
            return out;
        }
        let now_ns = self.sys.monotonic_ns();
        let rand = self.sys.random_u64();
        let actions = self.dhcp.handle_packet(now_ns, buf, rand);
        self.apply_dhcp_actions(actions, &mut out);
        out
    }

    /// Process an incoming SNTPv4 UDP reply.
    pub fn handle_sntp_packet(&mut self, from: SocketAddrV4, buf: &[u8]) -> DaemonOutbound {
        let _ = self.sntp.handle_reply(from, buf, &mut self.sys);
        DaemonOutbound::default()
    }

    /// Process an incoming mDNS UDP packet.
    pub fn handle_mdns_packet(&mut self, from: SocketAddrV4, buf: &[u8]) -> DaemonOutbound {
        let now_ns = self.sys.monotonic_ns();
        DaemonOutbound {
            mdns: self.mdns.handle_packet(from, buf, now_ns),
            ..DaemonOutbound::default()
        }
    }

    /// Reload `/etc/ferrite.conf` cleanly, keeping the active config if parsing fails.
    pub fn reload_config(&mut self) -> Result<DaemonOutbound, String> {
        let text = self
            .sys
            .read_to_string(&self.config_path)
            .map_err(|e| format!("cannot read {}: {e}", self.config_path))?;
        let (new_cfg, _warnings) =
            NetdConfig::parse(&text).map_err(|e| format!("invalid config: {e}"))?;

        let now_ns = self.sys.monotonic_ns();
        let mut out = DaemonOutbound::default();

        self.ifaces.update_settings(new_cfg.network.clone());
        if let Err(err) = self.ifaces.apply_configured_mode(&mut self.sys)
            && !matches!(err, Errno::EPERM | Errno::EOPNOTSUPP)
        {
            self.ifaces.update_settings(self.config.network.clone());
            return Err(format!("failed to apply network config: {err}"));
        }
        let _ = self.ifaces.sync_resolv_conf(&mut self.sys);

        self.sntp.update_settings(new_cfg.ntp.clone(), now_ns);
        out.mdns
            .extend(self.mdns.update_settings(new_cfg.mdns.clone(), now_ns));

        if let Some(h) = &new_cfg.hostname
            && *h != self.hostname
        {
            if self.sys.set_hostname(h).is_ok() {
                self.last_sys_hostname = Some(h.clone());
            }
            self.hostname = h.clone();
            self.dhcp.set_hostname(self.hostname.clone());
            out.mdns
                .extend(self.mdns.set_base_hostname(&self.hostname, now_ns));
        }

        self.config = new_cfg;
        self.next_iface_poll_ns = now_ns;
        out.extend(self.tick());
        Ok(out)
    }

    /// Execute one control IPC command on behalf of `peer_uid`.
    pub fn handle_control_command(
        &mut self,
        peer_uid: u32,
        raw_line: &str,
    ) -> (String, DaemonOutbound) {
        let cmd = match ControlCommand::parse(raw_line) {
            Ok(c) => c,
            Err(reason) => return (format_error(reason), DaemonOutbound::default()),
        };

        if cmd.requires_admin() && !self.sys.is_admin_uid(peer_uid) {
            return (format_error("permission denied"), DaemonOutbound::default());
        }

        let now_ns = self.sys.monotonic_ns();
        let mut out = DaemonOutbound::default();

        match cmd {
            ControlCommand::Ping => (format_ok(&[String::from("pong")]), out),
            ControlCommand::Status => {
                let uptime_secs = now_ns.saturating_sub(self.started_mono_ns) / NS_PER_SEC;
                let (iface_name, link, ip_str, source) = match self.ifaces.primary() {
                    Some(p) => (
                        p.name.as_str(),
                        if p.up && p.link { "up" } else { "down" },
                        match p.ip {
                            Some(ip) => format!("{ip}/{}", p.prefix),
                            None => String::from("none"),
                        },
                        p.address_source(),
                    ),
                    None => (
                        self.config.network.interface.as_str(),
                        "down",
                        String::from("none"),
                        "none",
                    ),
                };
                let ntp = self.sntp.status();
                let mdns = self.mdns.status();
                let lines = vec![
                    format!("hostname {}", self.hostname),
                    format!("uptime_secs {uptime_secs}"),
                    format!("interface {iface_name}"),
                    format!("link {link}"),
                    format!("address {ip_str}"),
                    format!("address_source {source}"),
                    format!("dns_count {}", self.ifaces.effective_dns().len()),
                    format!("ntp_synced {}", if ntp.synced { "yes" } else { "no" }),
                    format!("ntp_offset_ms {}", ntp.last_offset_ms),
                    format!("mdns_state {}", mdns.state.as_str()),
                    format!("mdns_fqdn {}", mdns.fqdn),
                    format!("dhcp_state {}", self.dhcp.state().as_str()),
                ];
                (format_ok(&lines), out)
            }
            ControlCommand::Interfaces => {
                let lines: Vec<String> = self
                    .ifaces
                    .all()
                    .iter()
                    .map(|s| {
                        let ip = match s.ip {
                            Some(ip) => format!("{ip}/{}", s.prefix),
                            None => String::from("none"),
                        };
                        let gw = match s.gateway {
                            Some(g) => format!("{g}"),
                            None => String::from("none"),
                        };
                        let state = if s.up && s.link {
                            "up"
                        } else if s.up {
                            "no-carrier"
                        } else {
                            "down"
                        };
                        format!(
                            "{} {} {} {} {} {} {} {} {}",
                            s.name,
                            state,
                            s.mac_string(),
                            ip,
                            gw,
                            s.address_source(),
                            s.link_mbps,
                            s.rx_bytes,
                            s.tx_bytes
                        )
                    })
                    .collect();
                (format_ok(&lines), out)
            }
            ControlCommand::Dns => {
                let mut lines = vec![
                    format!("resolv_conf {}", self.ifaces.settings().resolv_conf_path),
                    format!("writes {}", self.ifaces.resolv_write_count()),
                ];
                if let Some(search) = self.ifaces.effective_search_domain() {
                    lines.push(format!("search {search}"));
                }
                for ip in self.ifaces.effective_dns() {
                    lines.push(format!("nameserver {ip}"));
                }
                (format_ok(&lines), out)
            }
            ControlCommand::Time => {
                let st = self.sntp.status();
                let srv = match st.last_server {
                    Some(ip) => format!("{ip}"),
                    None => String::from("none"),
                };
                let lines = vec![
                    format!("enabled {}", if st.enabled { "yes" } else { "no" }),
                    format!("synced {}", if st.synced { "yes" } else { "no" }),
                    format!("server {srv}"),
                    format!("stratum {}", st.last_stratum),
                    format!("offset_ms {}", st.last_offset_ms),
                    format!("delay_ms {}", st.last_delay_ms),
                    format!("pending_slew_ms {}", st.pending_slew_ms),
                    format!("adjustments {}", st.adjustments),
                    format!("rejected {}", st.rejected_replies),
                    format!("failures {}", st.consecutive_failures),
                ];
                (format_ok(&lines), out)
            }
            ControlCommand::Mdns => {
                let st = self.mdns.status();
                let ip = match st.ip {
                    Some(a) => format!("{a}"),
                    None => String::from("none"),
                };
                let lines = vec![
                    format!("enabled {}", if st.enabled { "yes" } else { "no" }),
                    format!("state {}", st.state.as_str()),
                    format!("fqdn {}", st.fqdn),
                    format!("ip {ip}"),
                    format!("ssh {}", if st.services.ssh { "yes" } else { "no" }),
                    format!("rfb {}", if st.services.rfb { "yes" } else { "no" }),
                    format!("conflicts {}", st.conflicts),
                    format!("queries_answered {}", st.queries_answered),
                    format!("malformed {}", st.malformed_packets),
                ];
                (format_ok(&lines), out)
            }
            ControlCommand::Dhcp => {
                let mode = match self.config.network.mode {
                    AddressMode::Auto => "kernel-auto",
                    AddressMode::DhcpUserspace => "userspace",
                    AddressMode::Static => "static",
                };
                let mut lines = vec![
                    format!("mode {mode}"),
                    format!("state {}", self.dhcp.state().as_str()),
                    format!("malformed {}", self.dhcp.malformed_packets()),
                ];
                if let Some(lease) = self.dhcp.lease() {
                    let rem_secs = lease.expires_ns.saturating_sub(now_ns) / NS_PER_SEC;
                    lines.push(format!("lease {}/{}", lease.ip, lease.prefix));
                    lines.push(format!("server {}", lease.server_id));
                    lines.push(format!("remaining_secs {rem_secs}"));
                }
                (format_ok(&lines), out)
            }
            ControlCommand::Reload => match self.reload_config() {
                Ok(o) => {
                    out.extend(o);
                    (format_ok(&[]), out)
                }
                Err(reason) => (format_error(&reason), out),
            },
            ControlCommand::SyncNow => {
                self.sntp.force_sync_now(now_ns);
                let has_net = self.ifaces.has_link() && self.ifaces.primary_ip().is_some();
                let (sends, _) = self.sntp.tick(&mut self.sys, has_net);
                out.sntp.extend(sends);
                (format_ok(&[]), out)
            }
            ControlCommand::MdnsAnnounce => {
                out.mdns.extend(self.mdns.force_announce(now_ns));
                (format_ok(&[]), out)
            }
            ControlCommand::SetAuto { iface } => {
                match self.ifaces.set_auto(iface.as_deref(), &mut self.sys) {
                    Ok(()) => {
                        self.config.network.mode = AddressMode::Auto;
                        (format_ok(&[]), out)
                    }
                    Err(e) => (
                        format_error(&format!("cannot set automatic mode: {e}")),
                        out,
                    ),
                }
            }
            ControlCommand::SetStatic {
                iface,
                ip,
                prefix,
                gateway,
                dns,
            } => match self
                .ifaces
                .set_static(&iface, ip, prefix, gateway, dns, &mut self.sys)
            {
                Ok(()) => {
                    self.config.network.mode = AddressMode::Static;
                    out.mdns.extend(self.mdns.set_address(Some(ip), now_ns));
                    (format_ok(&[]), out)
                }
                Err(e) => (
                    format_error(&format!("cannot set static address: {e}")),
                    out,
                ),
            },
            ControlCommand::SetHostname { name } => {
                if !is_valid_hostname(&name) {
                    return (format_error("invalid hostname"), out);
                }
                if let Err(e) = self.sys.set_hostname(&name) {
                    return (format_error(&format!("cannot set hostname: {e}")), out);
                }
                self.last_sys_hostname = Some(name.clone());
                self.hostname = name.clone();
                self.dhcp.set_hostname(name);
                out.mdns
                    .extend(self.mdns.set_base_hostname(&self.hostname, now_ns));
                (format_ok(&[]), out)
            }
        }
    }

    /// Graceful shutdown: send mDNS goodbye packets, release userspace DHCP lease
    /// and persist the current clock if synchronised.
    pub fn shutdown(&mut self) -> DaemonOutbound {
        let mut out = DaemonOutbound::default();
        if let Some(bye) = self.mdns.build_goodbye() {
            out.mdns.push(bye);
        }
        if self.config.network.mode == AddressMode::DhcpUserspace {
            let rand = self.sys.random_u64();
            if let Some(rel) = self.dhcp.build_release(rand) {
                out.dhcp.push(rel);
            }
        }
        if self.sntp.status().synced {
            let secs = self.sys.realtime_ns().div_euclid(1_000_000_000);
            let payload = format!("{secs}\n");
            let _ = self
                .sys
                .write_atomic(&self.config.ntp.clock_file, payload.as_bytes());
        }
        out
    }

    /// Earliest monotonic timestamp (ns) when any subsystem needs to wake up.
    pub fn next_deadline_ns(&self) -> u64 {
        let mut earliest = self.next_iface_poll_ns;
        if self.config.network.mode == AddressMode::DhcpUserspace
            && let Some(d) = self.dhcp.next_deadline_ns()
        {
            earliest = earliest.min(d);
        }
        if let Some(d) = self.sntp.next_deadline_ns() {
            earliest = earliest.min(d);
        }
        if let Some(d) = self.mdns.next_deadline_ns() {
            earliest = earliest.min(d);
        }
        earliest
    }
}

fn send_outbound(
    out: DaemonOutbound,
    dhcp_sock: Option<&UdpSocket>,
    sntp_sock: Option<&UdpSocket>,
    mdns_sock: Option<&UdpSocket>,
) {
    if let Some(sock) = dhcp_sock {
        for (dest, pkt) in out.dhcp {
            let _ = sock.send_to(&pkt, dest);
        }
    }
    if let Some(sock) = sntp_sock {
        for item in out.sntp {
            let _ = sock.send_to(&item.payload, item.dest);
        }
    }
    if let Some(sock) = mdns_sock {
        for item in out.mdns {
            let _ = sock.send_to(&item.payload, item.dest);
        }
    }
}

fn open_sntp_socket() -> Option<UdpSocket> {
    let sock = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    let _ = sock.set_nonblocking(true);
    Some(sock)
}

fn open_mdns_socket(port: u16) -> Result<UdpSocket, Errno> {
    let sock = UdpSocket::bind_reuse(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port))?;
    sock.join_multicast_v4(&MDNS_MULTICAST_IP, &Ipv4Addr::UNSPECIFIED)?;
    sock.set_ttl(MDNS_TTL)?;
    sock.set_nonblocking(true)?;
    Ok(sock)
}

fn open_dhcp_socket() -> Result<UdpSocket, Errno> {
    let sock = UdpSocket::bind_reuse(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, DHCP_CLIENT_PORT))?;
    sock.set_broadcast(true)?;
    sock.set_nonblocking(true)?;
    Ok(sock)
}

/// Run the live `netd` daemon loop on `RealSystem`.
pub fn run(config: NetdConfig, config_path: String, once: bool, verbose: bool) -> i32 {
    if let Err(e) = signal::notify(signal::SIGTERM) {
        eprintln!("netd: cannot register SIGTERM: {e}");
        return 1;
    }
    if let Err(e) = signal::notify(signal::SIGINT) {
        eprintln!("netd: cannot register SIGINT: {e}");
        return 1;
    }
    if let Err(e) = signal::notify(signal::SIGHUP) {
        eprintln!("netd: cannot register SIGHUP: {e}");
        return 1;
    }

    let sntp_sock = if config.ntp.enabled {
        let s = open_sntp_socket();
        if s.is_none() {
            eprintln!("netd: warning: cannot open SNTP UDP socket");
        }
        s
    } else {
        None
    };

    let mdns_sock = if config.mdns.enabled {
        match open_mdns_socket(config.mdns.port) {
            Ok(s) => Some(s),
            Err(e) => {
                eprintln!(
                    "netd: warning: cannot open mDNS socket on port {}: {e}",
                    config.mdns.port
                );
                None
            }
        }
    } else {
        None
    };

    let dhcp_sock = if config.network.mode == AddressMode::DhcpUserspace {
        match open_dhcp_socket() {
            Ok(s) => Some(s),
            Err(e) => {
                eprintln!("netd: warning: cannot open DHCP socket on port 68: {e}");
                None
            }
        }
    } else {
        None
    };

    let mut control = if config.control.enabled && !once {
        match ControlServer::bind(&config.control) {
            Ok(srv) => Some(srv),
            Err(e) => {
                eprintln!(
                    "netd: cannot bind control socket '{}': {e}",
                    config.control.socket_name
                );
                return 1;
            }
        }
    } else {
        None
    };

    let mut core = NetdCore::new(RealSystem::new(), config, config_path, verbose);
    let out = core.startup();
    send_outbound(
        out,
        dhcp_sock.as_ref(),
        sntp_sock.as_ref(),
        mdns_sock.as_ref(),
    );

    if once {
        let bye = core.shutdown();
        send_outbound(
            bye,
            dhcp_sock.as_ref(),
            sntp_sock.as_ref(),
            mdns_sock.as_ref(),
        );
        return 0;
    }

    let mut buf = vec![0u8; 4096];
    let mut pollfds: Vec<PollFd> = Vec::with_capacity(32);

    loop {
        // Check pending signals before blocking in poll.
        while let Some(sig) = signal::take() {
            match sig {
                signal::SIGTERM | signal::SIGINT => {
                    let bye = core.shutdown();
                    send_outbound(
                        bye,
                        dhcp_sock.as_ref(),
                        sntp_sock.as_ref(),
                        mdns_sock.as_ref(),
                    );
                    return 0;
                }
                signal::SIGHUP => match core.reload_config() {
                    Ok(out) => {
                        if let Some(ctrl) = control.as_mut() {
                            ctrl.update_limits(&core.config().control);
                        }
                        send_outbound(
                            out,
                            dhcp_sock.as_ref(),
                            sntp_sock.as_ref(),
                            mdns_sock.as_ref(),
                        );
                    }
                    Err(reason) => {
                        eprintln!("netd: reload failed: {reason}");
                    }
                },
                _ => {}
            }
        }

        // Compute exact sleep duration until the next timer deadline (zero busy-spinning).
        let now_ns = core.sys().monotonic_ns();
        let mut next_ns = core.next_deadline_ns();
        if let Some(ctrl) = control.as_ref()
            && let Some(d) = ctrl.next_deadline_ns()
        {
            next_ns = next_ns.min(d);
        }
        let wait_ms = next_ns
            .saturating_sub(now_ns)
            .div_ceil(1_000_000)
            .clamp(MIN_POLL_SLEEP_MS, MAX_POLL_SLEEP_MS);

        pollfds.clear();
        let dhcp_idx = dhcp_sock.as_ref().map(|s| {
            let i = pollfds.len();
            pollfds.push(pollfd(s, POLLIN));
            i
        });
        let sntp_idx = sntp_sock.as_ref().map(|s| {
            let i = pollfds.len();
            pollfds.push(pollfd(s, POLLIN));
            i
        });
        let mdns_idx = mdns_sock.as_ref().map(|s| {
            let i = pollfds.len();
            pollfds.push(pollfd(s, POLLIN));
            i
        });
        if let Some(ctrl) = control.as_ref() {
            ctrl.register_pollfds(&mut pollfds);
        }

        match poll::poll(&mut pollfds, Some(Duration::from_millis(wait_ms))) {
            Ok(_) | Err(Errno::EINTR) => {}
            Err(e) => {
                eprintln!("netd: poll error: {e}");
                fe_ulib::thread::sleep(Duration::from_millis(100));
                continue;
            }
        }

        // Drain UDP sockets in bounded batches.
        if let (Some(sock), Some(idx)) = (dhcp_sock.as_ref(), dhcp_idx)
            && pollfds[idx].revents & POLLIN != 0
        {
            for _ in 0..MAX_PACKETS_PER_POLL {
                match sock.recv_from(&mut buf) {
                    Ok((n, _)) => {
                        let out = core.handle_dhcp_packet(&buf[..n.min(buf.len())]);
                        send_outbound(
                            out,
                            dhcp_sock.as_ref(),
                            sntp_sock.as_ref(),
                            mdns_sock.as_ref(),
                        );
                    }
                    Err(Errno::EAGAIN) => break,
                    Err(_) => break,
                }
            }
        }

        if let (Some(sock), Some(idx)) = (sntp_sock.as_ref(), sntp_idx)
            && pollfds[idx].revents & POLLIN != 0
        {
            for _ in 0..MAX_PACKETS_PER_POLL {
                match sock.recv_from(&mut buf) {
                    Ok((n, SocketAddr::V4(from))) => {
                        let out = core.handle_sntp_packet(from, &buf[..n.min(buf.len())]);
                        send_outbound(
                            out,
                            dhcp_sock.as_ref(),
                            sntp_sock.as_ref(),
                            mdns_sock.as_ref(),
                        );
                    }
                    Ok(_) => {}
                    Err(Errno::EAGAIN) => break,
                    Err(_) => break,
                }
            }
        }

        if let (Some(sock), Some(idx)) = (mdns_sock.as_ref(), mdns_idx)
            && pollfds[idx].revents & POLLIN != 0
        {
            for _ in 0..MAX_PACKETS_PER_POLL {
                match sock.recv_from(&mut buf) {
                    Ok((n, SocketAddr::V4(from))) => {
                        let out = core.handle_mdns_packet(from, &buf[..n.min(buf.len())]);
                        send_outbound(
                            out,
                            dhcp_sock.as_ref(),
                            sntp_sock.as_ref(),
                            mdns_sock.as_ref(),
                        );
                    }
                    Ok(_) => {}
                    Err(Errno::EAGAIN) => break,
                    Err(_) => break,
                }
            }
        }

        // Service local IPC control clients.
        if let Some(ctrl) = control.as_mut() {
            let now = core.sys().monotonic_ns();
            let mut pending_out = DaemonOutbound::default();
            ctrl.service(now, |uid, line| {
                let (reply, out) = core.handle_control_command(uid, line);
                pending_out.extend(out);
                reply
            });
            send_outbound(
                pending_out,
                dhcp_sock.as_ref(),
                sntp_sock.as_ref(),
                mdns_sock.as_ref(),
            );
        }

        // Run periodic state machine ticks.
        let out = core.tick();
        send_outbound(
            out,
            dhcp_sock.as_ref(),
            sntp_sock.as_ref(),
            mdns_sock.as_ref(),
        );
    }
}
