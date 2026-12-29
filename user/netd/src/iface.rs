//! Network interface discovery, link monitoring, IPv4 configuration and atomic
//! `/etc/resolv.conf` maintenance.

use core::net::Ipv4Addr;

use fe_ulib::Errno;
use fe_ulib::abi::sys::text;
use fe_ulib::net::{
    NETIF_DHCP, NETIF_LINK, NETIF_LINKLOCAL, NETIF_LOOPBACK, NETIF_UP, NetConfig, NetIf,
};
use fe_ulib::prelude::*;

use crate::config::{
    AddressMode, MAX_DNS_SERVERS, NetworkSettings, StaticConfig, is_valid_dns_ip,
    is_valid_domain_name, is_valid_gateway, is_valid_host_ip, is_valid_iface_name,
};
use crate::sys_if::NetSystem;

/// Parsed snapshot of a single kernel network interface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IfaceSnapshot {
    /// Interface name (for example `eth0` or `lo`).
    pub name: String,
    /// Hardware MAC address.
    pub mac: [u8; 6],
    /// Assigned IPv4 address, if any (`0.0.0.0` maps to `None`).
    pub ip: Option<Ipv4Addr>,
    /// CIDR prefix length.
    pub prefix: u8,
    /// Default gateway, if any (`0.0.0.0` maps to `None`).
    pub gateway: Option<Ipv4Addr>,
    /// DNS servers reported on the interface.
    pub dns: Vec<Ipv4Addr>,
    /// Administrative up flag (`NETIF_UP`).
    pub up: bool,
    /// Physical carrier/link flag (`NETIF_LINK`).
    pub link: bool,
    /// Loopback interface flag (`NETIF_LOOPBACK`).
    pub loopback: bool,
    /// Address originated from DHCP (`NETIF_DHCP`).
    pub dhcp: bool,
    /// Address is RFC 3927 link-local (`NETIF_LINKLOCAL`).
    pub link_local: bool,
    /// Negotiated link speed in Mbps (0 if unknown or down).
    pub link_mbps: u32,
    /// Received bytes counter.
    pub rx_bytes: u64,
    /// Transmitted bytes counter.
    pub tx_bytes: u64,
    /// Received packets counter.
    pub rx_packets: u64,
    /// Transmitted packets counter.
    pub tx_packets: u64,
    /// Receive errors counter.
    pub rx_errors: u64,
    /// Transmit errors counter.
    pub tx_errors: u64,
}

impl IfaceSnapshot {
    /// Convert a raw kernel [`NetIf`] struct into a validated snapshot.
    pub fn from_netif(raw: &NetIf) -> Self {
        let ip_raw = Ipv4Addr::from(raw.ip);
        let ip = (!ip_raw.is_unspecified()).then_some(ip_raw);
        let gw_raw = Ipv4Addr::from(raw.gateway);
        let gateway = (!gw_raw.is_unspecified()).then_some(gw_raw);
        let mut dns = Vec::new();
        for slot in raw.dns {
            let addr = Ipv4Addr::from(slot);
            if is_valid_dns_ip(addr) && !dns.contains(&addr) {
                dns.push(addr);
            }
        }
        Self {
            name: text(&raw.name).to_string(),
            mac: raw.mac,
            ip,
            prefix: raw.prefix,
            gateway,
            dns,
            up: raw.flags & NETIF_UP != 0,
            link: raw.flags & NETIF_LINK != 0,
            loopback: raw.flags & NETIF_LOOPBACK != 0,
            dhcp: raw.flags & NETIF_DHCP != 0,
            link_local: raw.flags & NETIF_LINKLOCAL != 0,
            link_mbps: raw.link_mbps,
            rx_bytes: raw.rx_bytes,
            tx_bytes: raw.tx_bytes,
            rx_packets: raw.rx_packets,
            tx_packets: raw.tx_packets,
            rx_errors: raw.rx_errors,
            tx_errors: raw.tx_errors,
        }
    }

    /// Short plain label describing how the current address was obtained.
    pub fn address_source(&self) -> &'static str {
        if self.loopback {
            "loopback"
        } else if self.ip.is_none() {
            "none"
        } else if self.dhcp {
            "dhcp"
        } else if self.link_local {
            "link-local"
        } else {
            "static"
        }
    }

    /// Format the MAC address as `aa:bb:cc:dd:ee:ff`.
    pub fn mac_string(&self) -> String {
        format!(
            "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
            self.mac[0], self.mac[1], self.mac[2], self.mac[3], self.mac[4], self.mac[5]
        )
    }
}

/// State transitions observed on the managed network interface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IfaceEvent {
    /// Physical carrier appeared on the managed interface.
    LinkUp {
        /// Interface name.
        iface: String,
    },
    /// Physical carrier was lost on the managed interface.
    LinkDown {
        /// Interface name.
        iface: String,
    },
    /// Assigned IPv4 address or prefix changed.
    AddressChanged {
        /// Interface name.
        iface: String,
        /// Previous IPv4 address.
        old: Option<Ipv4Addr>,
        /// Current IPv4 address.
        new: Option<Ipv4Addr>,
        /// Current prefix length.
        prefix: u8,
    },
    /// Effective DNS server list changed.
    DnsChanged {
        /// Ordered effective nameservers.
        servers: Vec<Ipv4Addr>,
    },
}

fn fill_iface_name(iface: &str) -> Result<[u8; 16], Errno> {
    if !is_valid_iface_name(iface) {
        return Err(Errno::EINVAL);
    }
    let mut name = [0u8; 16];
    let bytes = iface.as_bytes();
    name[..bytes.len()].copy_from_slice(bytes);
    Ok(name)
}

/// Build a kernel [`NetConfig`] requesting automatic mode (DHCP + link-local fallback).
pub fn build_auto_net_config(iface: &str) -> Result<NetConfig, Errno> {
    Ok(NetConfig {
        name: fill_iface_name(iface)?,
        mode: 0,
        ip: [0; 4],
        gateway: [0; 4],
        dns: [[0; 4]; 2],
        prefix: 0,
        _pad: [0; 3],
    })
}

/// Build a validated kernel [`NetConfig`] for a fixed IPv4 configuration.
pub fn build_static_net_config(
    iface: &str,
    ip: Ipv4Addr,
    prefix: u8,
    gateway: Option<Ipv4Addr>,
    dns: &[Ipv4Addr],
) -> Result<NetConfig, Errno> {
    let name = fill_iface_name(iface)?;
    if !is_valid_host_ip(ip, prefix) {
        return Err(Errno::EINVAL);
    }
    let gw_octets = match gateway {
        Some(gw) if !gw.is_unspecified() => {
            if !is_valid_gateway(gw, ip, prefix) {
                return Err(Errno::EINVAL);
            }
            gw.octets()
        }
        _ => [0; 4],
    };
    let mut dns_slots = [[0u8; 4]; 2];
    let mut count = 0usize;
    for &server in dns {
        if !is_valid_dns_ip(server) {
            return Err(Errno::EINVAL);
        }
        let octets = server.octets();
        if count < 2 && !dns_slots[..count].contains(&octets) {
            dns_slots[count] = octets;
            count += 1;
        }
    }
    Ok(NetConfig {
        name,
        mode: 1,
        ip: ip.octets(),
        gateway: gw_octets,
        dns: dns_slots,
        prefix,
        _pad: [0; 3],
    })
}

/// Render `/etc/resolv.conf` deterministically from validated nameservers and
/// optional search domain.
pub fn render_resolv_conf(servers: &[Ipv4Addr], search_domain: Option<&str>) -> String {
    let mut out = String::from("# Generated by netd\n");
    if let Some(domain) = search_domain.map(str::trim).filter(|d| !d.is_empty())
        && is_valid_domain_name(domain)
    {
        out.push_str("search ");
        out.push_str(domain);
        out.push('\n');
    }
    let mut written = Vec::new();
    for &ip in servers {
        if is_valid_dns_ip(ip) && !written.contains(&ip) && written.len() < MAX_DNS_SERVERS {
            written.push(ip);
            out.push_str("nameserver ");
            out.push_str(&format!("{ip}\n"));
        }
    }
    if written.is_empty() {
        out.push_str("# No nameservers configured\n");
    }
    out
}

/// Tracks interface state, applies static/auto config and keeps `/etc/resolv.conf`
/// synchronized atomically.
#[derive(Clone, Debug)]
pub struct IfaceManager {
    settings: NetworkSettings,
    snapshots: Vec<IfaceSnapshot>,
    primary_index: Option<usize>,
    last_link: bool,
    last_ip: Option<Ipv4Addr>,
    last_prefix: u8,
    effective_dns: Vec<Ipv4Addr>,
    dhcp_dns: Vec<Ipv4Addr>,
    dhcp_domain: Option<String>,
    last_resolv_written: Option<String>,
    resolv_writes: u64,
}

impl IfaceManager {
    /// Create a new interface manager with the given network settings.
    pub fn new(settings: NetworkSettings) -> Self {
        Self {
            settings,
            snapshots: Vec::new(),
            primary_index: None,
            last_link: false,
            last_ip: None,
            last_prefix: 0,
            effective_dns: Vec::new(),
            dhcp_dns: Vec::new(),
            dhcp_domain: None,
            last_resolv_written: None,
            resolv_writes: 0,
        }
    }

    /// Current network settings.
    pub fn settings(&self) -> &NetworkSettings {
        &self.settings
    }

    /// Replace settings on configuration reload.
    pub fn update_settings(&mut self, settings: NetworkSettings) {
        if self.settings.resolv_conf_path != settings.resolv_conf_path {
            self.last_resolv_written = None;
        }
        self.settings = settings;
    }

    /// Apply the configured addressing mode (automatic or static) to the kernel.
    pub fn apply_configured_mode(&mut self, sys: &mut impl NetSystem) -> Result<(), Errno> {
        match self.settings.mode {
            AddressMode::Auto => {
                let cfg = build_auto_net_config(&self.settings.interface)?;
                sys.configure(&cfg)
            }
            AddressMode::Static => {
                let Some(StaticConfig {
                    ip,
                    prefix,
                    gateway,
                }) = self.settings.static_cfg.clone()
                else {
                    return Err(Errno::EINVAL);
                };
                let cfg = build_static_net_config(
                    &self.settings.interface,
                    ip,
                    prefix,
                    gateway,
                    &self.settings.dns,
                )?;
                sys.configure(&cfg)
            }
            AddressMode::DhcpUserspace => Ok(()),
        }
    }

    /// Switch an interface to automatic mode immediately.
    pub fn set_auto(&mut self, iface: Option<&str>, sys: &mut impl NetSystem) -> Result<(), Errno> {
        let target = iface.unwrap_or(&self.settings.interface).to_string();
        let cfg = build_auto_net_config(&target)?;
        sys.configure(&cfg)?;
        if self.primary().is_none_or(|p| p.name == target) {
            self.settings.interface = target;
            self.settings.mode = AddressMode::Auto;
            self.settings.static_cfg = None;
            self.dhcp_dns.clear();
            self.dhcp_domain = None;
        }
        Ok(())
    }

    /// Switch an interface to a validated fixed IPv4 configuration immediately.
    pub fn set_static(
        &mut self,
        iface: &str,
        ip: Ipv4Addr,
        prefix: u8,
        gateway: Option<Ipv4Addr>,
        dns: Vec<Ipv4Addr>,
        sys: &mut impl NetSystem,
    ) -> Result<(), Errno> {
        let cfg = build_static_net_config(iface, ip, prefix, gateway, &dns)?;
        sys.configure(&cfg)?;
        if self.primary().is_none_or(|p| p.name == iface) {
            self.settings.interface = iface.to_string();
            self.settings.mode = AddressMode::Static;
            self.settings.static_cfg = Some(StaticConfig {
                ip,
                prefix,
                gateway,
            });
            if !dns.is_empty() {
                self.settings.dns = dns;
            }
            self.dhcp_dns.clear();
            self.dhcp_domain = None;
            self.sync_resolv_conf(sys)?;
        }
        Ok(())
    }

    /// Update DNS servers and search domain obtained by the userspace DHCP client.
    pub fn set_dhcp_resolver(
        &mut self,
        dns: Vec<Ipv4Addr>,
        domain: Option<String>,
        sys: &mut impl NetSystem,
    ) -> Result<bool, Errno> {
        self.dhcp_dns = dns
            .into_iter()
            .filter(|&ip| is_valid_dns_ip(ip))
            .take(MAX_DNS_SERVERS)
            .collect();
        self.dhcp_domain = domain.filter(|d| is_valid_domain_name(d));
        self.sync_resolv_conf(sys)
    }

    /// Poll kernel interfaces, emit link/address/DNS change events and update
    /// `/etc/resolv.conf` atomically when needed.
    pub fn poll(&mut self, sys: &mut impl NetSystem) -> Result<Vec<IfaceEvent>, Errno> {
        let raw = sys.interfaces()?;
        self.snapshots = raw.iter().map(IfaceSnapshot::from_netif).collect();
        self.primary_index = self.select_primary_index();

        let mut events = Vec::new();
        let (iface_name, cur_link, cur_ip, cur_prefix) = match self.primary() {
            Some(p) => (p.name.clone(), p.up && p.link, p.ip, p.prefix),
            None => (self.settings.interface.clone(), false, None, 0),
        };

        if cur_link != self.last_link {
            if cur_link {
                events.push(IfaceEvent::LinkUp {
                    iface: iface_name.clone(),
                });
            } else {
                events.push(IfaceEvent::LinkDown {
                    iface: iface_name.clone(),
                });
            }
            self.last_link = cur_link;
        }

        if cur_ip != self.last_ip || (cur_ip.is_some() && cur_prefix != self.last_prefix) {
            events.push(IfaceEvent::AddressChanged {
                iface: iface_name,
                old: self.last_ip,
                new: cur_ip,
                prefix: cur_prefix,
            });
            self.last_ip = cur_ip;
            self.last_prefix = cur_prefix;
        }

        let new_dns = self.compute_effective_dns();
        if new_dns != self.effective_dns {
            self.effective_dns = new_dns.clone();
            events.push(IfaceEvent::DnsChanged { servers: new_dns });
        }

        // Write `/etc/resolv.conf` atomically only when its rendered text changes.
        let _ = self.sync_resolv_conf(sys)?;

        Ok(events)
    }

    /// Recompute effective DNS and write `/etc/resolv.conf` atomically if changed.
    /// Returns `Ok(true)` if the file was written.
    pub fn sync_resolv_conf(&mut self, sys: &mut impl NetSystem) -> Result<bool, Errno> {
        self.effective_dns = self.compute_effective_dns();
        if !self.settings.write_resolv_conf {
            return Ok(false);
        }
        let search = self
            .settings
            .search_domain
            .as_deref()
            .or(self.dhcp_domain.as_deref());
        let rendered = render_resolv_conf(&self.effective_dns, search);
        if self.last_resolv_written.as_deref() == Some(rendered.as_str()) {
            return Ok(false);
        }
        sys.write_atomic_mode(&self.settings.resolv_conf_path, rendered.as_bytes(), 0o644)?;
        self.last_resolv_written = Some(rendered);
        self.resolv_writes = self.resolv_writes.saturating_add(1);
        Ok(true)
    }

    /// Primary managed non-loopback interface snapshot, if discovered.
    pub fn primary(&self) -> Option<&IfaceSnapshot> {
        self.primary_index.and_then(|idx| self.snapshots.get(idx))
    }

    /// All discovered interface snapshots.
    pub fn all(&self) -> &[IfaceSnapshot] {
        &self.snapshots
    }

    /// Current effective DNS nameserver list.
    pub fn effective_dns(&self) -> &[Ipv4Addr] {
        &self.effective_dns
    }

    /// Effective search domain, if any.
    pub fn effective_search_domain(&self) -> Option<&str> {
        self.settings
            .search_domain
            .as_deref()
            .or(self.dhcp_domain.as_deref())
    }

    /// True if the primary interface currently has link up.
    pub fn has_link(&self) -> bool {
        self.last_link
    }

    /// Current primary IPv4 address, if any.
    pub fn primary_ip(&self) -> Option<Ipv4Addr> {
        self.last_ip
    }

    /// Total number of atomic `/etc/resolv.conf` writes performed.
    pub fn resolv_write_count(&self) -> u64 {
        self.resolv_writes
    }

    fn select_primary_index(&self) -> Option<usize> {
        if let Some(i) = self
            .snapshots
            .iter()
            .position(|s| !s.loopback && s.name == self.settings.interface)
        {
            return Some(i);
        }
        if let Some(i) = self
            .snapshots
            .iter()
            .position(|s| !s.loopback && s.up && s.link && s.ip.is_some())
        {
            return Some(i);
        }
        self.snapshots.iter().position(|s| !s.loopback)
    }

    fn compute_effective_dns(&self) -> Vec<Ipv4Addr> {
        fn push_unique(out: &mut Vec<Ipv4Addr>, ip: Ipv4Addr) {
            if is_valid_dns_ip(ip) && !out.contains(&ip) && out.len() < MAX_DNS_SERVERS {
                out.push(ip);
            }
        }
        let mut out = Vec::new();
        match self.settings.mode {
            AddressMode::Static => {
                for &ip in &self.settings.dns {
                    push_unique(&mut out, ip);
                }
                if out.is_empty()
                    && let Some(p) = self.primary()
                {
                    for &ip in &p.dns {
                        push_unique(&mut out, ip);
                    }
                }
            }
            AddressMode::DhcpUserspace => {
                for &ip in &self.dhcp_dns {
                    push_unique(&mut out, ip);
                }
                for &ip in &self.settings.dns {
                    push_unique(&mut out, ip);
                }
            }
            AddressMode::Auto => {
                if let Some(p) = self.primary()
                    && p.up
                {
                    for &ip in &p.dns {
                        push_unique(&mut out, ip);
                    }
                }
                for s in &self.snapshots {
                    if !s.loopback && s.up {
                        for &ip in &s.dns {
                            push_unique(&mut out, ip);
                        }
                    }
                }
                for &ip in &self.settings.dns {
                    push_unique(&mut out, ip);
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::NetdConfig;
    use crate::sys_if::mock::MockSystem;

    #[test]
    fn builds_and_validates_net_configs() {
        let auto = build_auto_net_config("eth0").unwrap();
        assert_eq!(auto.mode, 0);
        assert_eq!(text(&auto.name), "eth0");

        let st = build_static_net_config(
            "eth0",
            Ipv4Addr::new(192, 0, 2, 10),
            24,
            Some(Ipv4Addr::new(192, 0, 2, 1)),
            &[
                Ipv4Addr::new(192, 0, 2, 53),
                Ipv4Addr::new(198, 51, 100, 53),
            ],
        )
        .unwrap();
        assert_eq!(st.mode, 1);
        assert_eq!(st.ip, [192, 0, 2, 10]);
        assert_eq!(st.prefix, 24);
        assert_eq!(st.gateway, [192, 0, 2, 1]);
        assert_eq!(st.dns, [[192, 0, 2, 53], [198, 51, 100, 53]]);

        // Gateway on wrong subnet fails.
        assert_eq!(
            build_static_net_config(
                "eth0",
                Ipv4Addr::new(192, 0, 2, 10),
                24,
                Some(Ipv4Addr::new(198, 51, 100, 1)),
                &[],
            )
            .unwrap_err(),
            Errno::EINVAL
        );
        // Invalid interface name fails.
        assert_eq!(build_auto_net_config("").unwrap_err(), Errno::EINVAL);
    }

    #[test]
    fn tracks_link_up_down_address_change_and_atomic_resolv_writes() {
        let cfg = NetdConfig::default();
        let mut mgr = IfaceManager::new(cfg.network);
        // Loopback + eth0 initially down without IP.
        let mut sys = MockSystem {
            ifaces: vec![
                MockSystem::make_iface(
                    "lo",
                    [0; 6],
                    Ipv4Addr::LOCALHOST,
                    8,
                    Ipv4Addr::UNSPECIFIED,
                    [[0; 4]; 2],
                    NETIF_UP | NETIF_LINK | NETIF_LOOPBACK,
                ),
                MockSystem::make_iface(
                    "eth0",
                    [0x02, 0x11, 0x22, 0x33, 0x44, 0x55],
                    Ipv4Addr::UNSPECIFIED,
                    0,
                    Ipv4Addr::UNSPECIFIED,
                    [[0; 4]; 2],
                    NETIF_UP,
                ),
            ],
            ..Default::default()
        };

        let ev = mgr.poll(&mut sys).unwrap();
        assert!(ev.is_empty());
        assert!(!mgr.has_link());
        assert_eq!(sys.write_counts.get("/etc/resolv.conf"), Some(&1));

        // Link comes up and DHCP assigns IP + DNS.
        sys.ifaces[1].flags = NETIF_UP | NETIF_LINK | NETIF_DHCP;
        sys.ifaces[1].ip = [192, 0, 2, 42];
        sys.ifaces[1].prefix = 24;
        sys.ifaces[1].gateway = [192, 0, 2, 1];
        sys.ifaces[1].dns = [[192, 0, 2, 53], [0; 4]];

        let ev = mgr.poll(&mut sys).unwrap();
        assert!(ev.contains(&IfaceEvent::LinkUp {
            iface: String::from("eth0")
        }));
        assert!(ev.contains(&IfaceEvent::AddressChanged {
            iface: String::from("eth0"),
            old: None,
            new: Some(Ipv4Addr::new(192, 0, 2, 42)),
            prefix: 24,
        }));
        assert!(ev.contains(&IfaceEvent::DnsChanged {
            servers: vec![Ipv4Addr::new(192, 0, 2, 53)]
        }));
        assert_eq!(sys.write_counts.get("/etc/resolv.conf"), Some(&2));
        let resolv = sys.read_to_string("/etc/resolv.conf").unwrap();
        assert_eq!(resolv, "# Generated by netd\nnameserver 192.0.2.53\n");

        // Steady-state poll must not rewrite `/etc/resolv.conf` redundantly.
        let ev = mgr.poll(&mut sys).unwrap();
        assert!(ev.is_empty());
        assert_eq!(sys.write_counts.get("/etc/resolv.conf"), Some(&2));

        // Link goes down and recovers with a new IP.
        sys.ifaces[1].flags = NETIF_UP;
        let ev = mgr.poll(&mut sys).unwrap();
        assert_eq!(
            ev,
            vec![IfaceEvent::LinkDown {
                iface: String::from("eth0")
            }]
        );
        assert!(!mgr.has_link());

        sys.ifaces[1].flags = NETIF_UP | NETIF_LINK | NETIF_DHCP;
        sys.ifaces[1].ip = [192, 0, 2, 99];
        sys.ifaces[1].dns = [[192, 0, 2, 53], [198, 51, 100, 53]];
        let ev = mgr.poll(&mut sys).unwrap();
        assert!(ev.contains(&IfaceEvent::LinkUp {
            iface: String::from("eth0")
        }));
        assert!(ev.contains(&IfaceEvent::AddressChanged {
            iface: String::from("eth0"),
            old: Some(Ipv4Addr::new(192, 0, 2, 42)),
            new: Some(Ipv4Addr::new(192, 0, 2, 99)),
            prefix: 24,
        }));
        assert_eq!(sys.write_counts.get("/etc/resolv.conf"), Some(&3));
        let resolv = sys.read_to_string("/etc/resolv.conf").unwrap();
        assert_eq!(
            resolv,
            "# Generated by netd\nnameserver 192.0.2.53\nnameserver 198.51.100.53\n"
        );
    }

    #[test]
    fn static_configuration_applies_and_updates_resolv_conf() {
        let text = r#"
[network]
mode = static
address = 198.51.100.15/24
gateway = 198.51.100.1
dns = 198.51.100.53
search = internal.example
"#;
        let (cfg, _) = NetdConfig::parse(text).unwrap();
        let mut mgr = IfaceManager::new(cfg.network);
        let mut sys = MockSystem::default();

        mgr.apply_configured_mode(&mut sys).unwrap();
        assert_eq!(sys.configured.len(), 1);
        assert_eq!(sys.configured[0].mode, 1);
        assert_eq!(sys.configured[0].ip, [198, 51, 100, 15]);
        assert_eq!(sys.configured[0].gateway, [198, 51, 100, 1]);

        mgr.sync_resolv_conf(&mut sys).unwrap();
        assert_eq!(sys.write_modes.get("/etc/resolv.conf"), Some(&0o644));
        let resolv = sys.read_to_string("/etc/resolv.conf").unwrap();
        assert_eq!(
            resolv,
            "# Generated by netd\nsearch internal.example\nnameserver 198.51.100.53\n"
        );
    }
}
