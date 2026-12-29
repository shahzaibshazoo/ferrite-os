//! Configuration parsing and validation for `netd`.
//!
//! Reads `/etc/ferrite.conf` using `fe_util::config::Config`. Unknown keys and
//! sections owned by other programs (such as timezone, keyboard or services)
//! are ignored cleanly.

use core::fmt;
use core::net::Ipv4Addr;

use fe_ulib::prelude::*;
use fe_util::config::Config;

/// Default configuration file path.
pub const DEFAULT_CONFIG_PATH: &str = "/etc/ferrite.conf";
/// Default resolver file path.
pub const DEFAULT_RESOLV_PATH: &str = "/etc/resolv.conf";
/// Default saved clock file path read by `init` at boot.
pub const DEFAULT_CLOCK_PATH: &str = "/var/lib/clock";
/// Default local control socket name.
pub const DEFAULT_CONTROL_SOCKET: &str = "netd";
/// Default network interface name on Raspberry Pi 4.
pub const DEFAULT_INTERFACE: &str = "eth0";
/// Default NTP UDP port.
pub const DEFAULT_NTP_PORT: u16 = 123;
/// Default mDNS UDP port.
pub const DEFAULT_MDNS_PORT: u16 = 5353;
/// Default SSH service port.
pub const DEFAULT_SSH_PORT: u16 = 22;
/// Default RFB (VNC) service port.
pub const DEFAULT_RFB_PORT: u16 = 5900;
/// Maximum number of configured NTP servers.
pub const MAX_NTP_SERVERS: usize = 8;
/// Maximum number of configured DNS nameservers.
pub const MAX_DNS_SERVERS: usize = 3;
/// Hard ceiling on simultaneous control socket clients.
pub const HARD_MAX_CONTROL_CLIENTS: usize = 64;

/// Default NTP pool hostnames used when none are listed in `/etc/ferrite.conf`.
pub const DEFAULT_NTP_SERVERS: &[&str] = &["0.pool.ntp.org", "1.pool.ntp.org", "2.pool.ntp.org"];

/// Addressing mode for the managed Ethernet interface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddressMode {
    /// Kernel automatic configuration (DHCPv4 with RFC 3927 link-local fallback).
    Auto,
    /// Userspace RFC 2131 DHCPv4 client driven by `netd`.
    DhcpUserspace,
    /// Fixed IPv4 address, prefix length, optional gateway and DNS servers.
    Static,
}

/// Static IPv4 settings validated against Ferrite's kernel rules.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StaticConfig {
    /// Interface IPv4 host address.
    pub ip: Ipv4Addr,
    /// CIDR prefix length (`1..=32`).
    pub prefix: u8,
    /// Optional default gateway on the same subnet.
    pub gateway: Option<Ipv4Addr>,
}

/// Network interface and resolver settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetworkSettings {
    /// Primary interface name (for example `eth0`).
    pub interface: String,
    /// Addressing mode.
    pub mode: AddressMode,
    /// Static IPv4 details when `mode == AddressMode::Static`.
    pub static_cfg: Option<StaticConfig>,
    /// Explicitly configured DNS nameservers (at most [`MAX_DNS_SERVERS`]).
    pub dns: Vec<Ipv4Addr>,
    /// Optional DNS search domain written to `/etc/resolv.conf`.
    pub search_domain: Option<String>,
    /// Whether `netd` maintains `/etc/resolv.conf`.
    pub write_resolv_conf: bool,
    /// Path of the resolver file.
    pub resolv_conf_path: String,
    /// Interval between interface and link-state polls, in seconds.
    pub poll_interval_secs: u64,
}

/// SNTP client settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NtpSettings {
    /// Whether SNTP clock synchronisation is enabled.
    pub enabled: bool,
    /// Ordered list of NTP server hostnames or IPv4 addresses.
    pub servers: Vec<String>,
    /// UDP port on NTP servers (default 123).
    pub port: u16,
    /// Initial retry interval before the first successful sync, in seconds.
    pub initial_retry_secs: u64,
    /// Steady-state poll interval after sync, in seconds (default 3600).
    pub poll_interval_secs: u64,
    /// Offset threshold above which the clock is stepped directly, in milliseconds.
    pub step_threshold_ms: u64,
    /// Maximum adjustment per gentle step when within the step threshold, in milliseconds.
    pub max_slew_step_ms: u64,
    /// Path where the last synced Unix timestamp is saved for `init`.
    pub clock_file: String,
}

/// Multicast DNS and DNS-SD responder settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MdnsSettings {
    /// Whether the mDNS responder is enabled.
    pub enabled: bool,
    /// UDP port (default 5353).
    pub port: u16,
    /// TTL in seconds for host `A` and `NSEC` records (RFC 6762 default 120).
    pub host_ttl: u32,
    /// TTL in seconds for `PTR`, `SRV` and `TXT` service records.
    pub service_ttl: u32,
    /// Whether to advertise `_ssh._tcp` when `sshd` is running.
    pub announce_ssh: bool,
    /// TCP port advertised for `_ssh._tcp`.
    pub ssh_port: u16,
    /// Whether to advertise `_rfb._tcp` when `remoted` is running.
    pub announce_rfb: bool,
    /// TCP port advertised for `_rfb._tcp`.
    pub rfb_port: u16,
}

/// Local control socket settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ControlSettings {
    /// Whether the local control socket is enabled.
    pub enabled: bool,
    /// Socket name passed to `LocalListener::bind`.
    pub socket_name: String,
    /// Maximum simultaneous connected clients.
    pub max_clients: usize,
    /// Per-client idle timeout in seconds.
    pub idle_timeout_secs: u64,
}

/// Complete validated configuration for `netd`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetdConfig {
    /// Optional hostname override from `/etc/ferrite.conf`.
    pub hostname: Option<String>,
    /// Network interface and resolver settings.
    pub network: NetworkSettings,
    /// SNTP clock synchronisation settings.
    pub ntp: NtpSettings,
    /// Multicast DNS responder settings.
    pub mdns: MdnsSettings,
    /// Control IPC settings.
    pub control: ControlSettings,
}

/// Error returned when a configuration value is invalid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigValidationError {
    /// Key or field name that failed validation.
    pub field: &'static str,
    /// Plain English explanation.
    pub reason: String,
}

impl ConfigValidationError {
    fn new(field: &'static str, reason: impl Into<String>) -> Self {
        Self {
            field,
            reason: reason.into(),
        }
    }
}

impl fmt::Display for ConfigValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.field, self.reason)
    }
}

impl Default for NetdConfig {
    fn default() -> Self {
        Self {
            hostname: None,
            network: NetworkSettings {
                interface: DEFAULT_INTERFACE.to_string(),
                mode: AddressMode::Auto,
                static_cfg: None,
                dns: Vec::new(),
                search_domain: None,
                write_resolv_conf: true,
                resolv_conf_path: DEFAULT_RESOLV_PATH.to_string(),
                poll_interval_secs: 2,
            },
            ntp: NtpSettings {
                enabled: true,
                servers: DEFAULT_NTP_SERVERS
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect(),
                port: DEFAULT_NTP_PORT,
                initial_retry_secs: 5,
                poll_interval_secs: 3600,
                step_threshold_ms: 1000,
                max_slew_step_ms: 50,
                clock_file: DEFAULT_CLOCK_PATH.to_string(),
            },
            mdns: MdnsSettings {
                enabled: true,
                port: DEFAULT_MDNS_PORT,
                host_ttl: 120,
                service_ttl: 4500,
                announce_ssh: true,
                ssh_port: DEFAULT_SSH_PORT,
                announce_rfb: true,
                rfb_port: DEFAULT_RFB_PORT,
            },
            control: ControlSettings {
                enabled: true,
                socket_name: DEFAULT_CONTROL_SOCKET.to_string(),
                max_clients: 16,
                idle_timeout_secs: 10,
            },
        }
    }
}

impl NetdConfig {
    /// Parse and validate `netd` settings from `/etc/ferrite.conf` text.
    ///
    /// Non-fatal warnings (such as syntax errors in unrelated lines) are
    /// collected in the second tuple element so callers can log them.
    pub fn parse(text: &str) -> Result<(Self, Vec<String>), ConfigValidationError> {
        let raw = Config::parse(text);
        let mut warnings = Vec::new();
        for err in raw.errors() {
            warnings.push(format!("config parse warning: {err}"));
        }

        let mut cfg = Self::default();

        // Top-level hostname.
        if let Some(h) = raw.get("hostname").map(str::trim).filter(|s| !s.is_empty()) {
            if !is_valid_hostname(h) {
                return Err(ConfigValidationError::new(
                    "hostname",
                    "must be 1 to 63 ASCII hostname characters",
                ));
            }
            cfg.hostname = Some(h.to_string());
        }

        // [network] section.
        let net = raw.section("network");
        if let Some(iface) = net
            .get("interface")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if !is_valid_iface_name(iface) {
                return Err(ConfigValidationError::new(
                    "network.interface",
                    "must be 1 to 15 ASCII identifier characters",
                ));
            }
            cfg.network.interface = iface.to_string();
        }

        if let Some(mode_str) = net.get("mode").map(str::trim).filter(|s| !s.is_empty()) {
            cfg.network.mode = match mode_str.to_ascii_lowercase().as_str() {
                "auto" | "dhcp" => AddressMode::Auto,
                "dhcp-userspace" | "userspace-dhcp" => AddressMode::DhcpUserspace,
                "static" | "fixed" | "manual" => AddressMode::Static,
                _ => {
                    return Err(ConfigValidationError::new(
                        "network.mode",
                        "expected auto, dhcp, dhcp-userspace or static",
                    ));
                }
            };
        } else if let Some(dhcp_val) = net.get("dhcp") {
            match net.get_bool("dhcp") {
                Some(true) => cfg.network.mode = AddressMode::Auto,
                Some(false) => cfg.network.mode = AddressMode::Static,
                None => {
                    return Err(ConfigValidationError::new(
                        "network.dhcp",
                        format!("invalid boolean value '{dhcp_val}'"),
                    ));
                }
            }
        }

        // Parse static IPv4 settings if provided (required in Static mode).
        let addr_opt = net.get("address").map(str::trim).filter(|s| !s.is_empty());
        let ip_opt = net.get("ip").map(str::trim).filter(|s| !s.is_empty());
        let parsed_ip_prefix = if let Some(addr) = addr_opt {
            if addr.contains('/') {
                Some(parse_cidr(addr)?)
            } else {
                let ip: Ipv4Addr = addr.parse().map_err(|_| {
                    ConfigValidationError::new("network.address", "invalid IPv4 address")
                })?;
                let prefix = parse_opt_prefix_or_netmask(&net)?.ok_or_else(|| {
                    ConfigValidationError::new(
                        "network.address",
                        "expected IPv4/prefix notation or bare IPv4 paired with prefix/netmask",
                    )
                })?;
                Some((ip, prefix))
            }
        } else if let Some(ip_str) = ip_opt {
            let ip: Ipv4Addr = ip_str
                .parse()
                .map_err(|_| ConfigValidationError::new("network.ip", "invalid IPv4 address"))?;
            let prefix = parse_opt_prefix_or_netmask(&net)?.unwrap_or(24);
            Some((ip, prefix))
        } else {
            None
        };

        let gateway =
            if let Some(gw_str) = net.get("gateway").map(str::trim).filter(|s| !s.is_empty()) {
                let gw: Ipv4Addr = gw_str.parse().map_err(|_| {
                    ConfigValidationError::new("network.gateway", "invalid IPv4 gateway address")
                })?;
                if gw.is_unspecified() { None } else { Some(gw) }
            } else {
                None
            };

        if let Some((ip, prefix)) = parsed_ip_prefix {
            if !is_valid_host_ip(ip, prefix) {
                return Err(ConfigValidationError::new(
                    "network.address",
                    "address is not a usable IPv4 host address for its prefix",
                ));
            }
            if let Some(gw) = gateway
                && !is_valid_gateway(gw, ip, prefix)
            {
                return Err(ConfigValidationError::new(
                    "network.gateway",
                    "gateway must be a usable host on the same subnet and distinct from address",
                ));
            }
            cfg.network.static_cfg = Some(StaticConfig {
                ip,
                prefix,
                gateway,
            });
        } else if cfg.network.mode == AddressMode::Static {
            return Err(ConfigValidationError::new(
                "network.address",
                "static mode requires an IPv4 address",
            ));
        }

        // DNS servers in [network].
        if net.get("dns").is_some() {
            let mut dns_list = Vec::new();
            for item in split_list(net.get("dns").unwrap_or("")) {
                let ip: Ipv4Addr = item.parse().map_err(|_| {
                    ConfigValidationError::new("network.dns", "invalid IPv4 nameserver address")
                })?;
                if !is_valid_dns_ip(ip) {
                    return Err(ConfigValidationError::new(
                        "network.dns",
                        "nameserver address must be a valid unicast IPv4 address",
                    ));
                }
                if !dns_list.contains(&ip) && dns_list.len() < MAX_DNS_SERVERS {
                    dns_list.push(ip);
                }
            }
            cfg.network.dns = dns_list;
        }

        if let Some(search) = ["search", "search_domain", "domain"]
            .into_iter()
            .find_map(|k| net.get(k).map(str::trim).filter(|s| !s.is_empty()))
        {
            if !is_valid_domain_name(search) {
                return Err(ConfigValidationError::new(
                    "network.search",
                    "invalid DNS search domain name",
                ));
            }
            cfg.network.search_domain = Some(search.to_string());
        }

        if let Some(v) = parse_opt_bool(&net, "write_resolv_conf", "network.write_resolv_conf")? {
            cfg.network.write_resolv_conf = v;
        }
        if let Some(path) = net
            .get("resolv_conf")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if !is_safe_path(path) {
                return Err(ConfigValidationError::new(
                    "network.resolv_conf",
                    "path must be absolute and contain no control characters",
                ));
            }
            cfg.network.resolv_conf_path = path.to_string();
        }
        if let Some(secs) = parse_opt_u64_alias(
            &net,
            "poll_interval_secs",
            "poll_interval",
            "network.poll_interval",
        )? {
            cfg.network.poll_interval_secs = secs.clamp(1, 60);
        }

        // [ntp] section (with top-level fallbacks `ntp` and `ntp_servers`).
        let ntp = raw.section("ntp");
        if let Some(v) = parse_opt_bool(&ntp, "enabled", "ntp.enabled")? {
            cfg.ntp.enabled = v;
        } else if let Some(val) = raw.get("ntp") {
            cfg.ntp.enabled = raw.get_bool("ntp").ok_or_else(|| {
                ConfigValidationError::new("ntp", format!("invalid boolean value '{val}'"))
            })?;
        }

        let servers_raw = ntp.get("servers").or_else(|| raw.get("ntp_servers"));
        if let Some(list_str) = servers_raw {
            let mut servers = Vec::new();
            for item in split_list(list_str) {
                if !is_valid_server_spec(item) {
                    return Err(ConfigValidationError::new(
                        "ntp.servers",
                        format!("invalid NTP server '{item}'"),
                    ));
                }
                if !servers
                    .iter()
                    .any(|s: &String| s.eq_ignore_ascii_case(item))
                    && servers.len() < MAX_NTP_SERVERS
                {
                    servers.push(item.to_string());
                }
            }
            cfg.ntp.servers = servers;
        }

        if let Some(p) = parse_opt_u16(&ntp, "port", "ntp.port")? {
            if p == 0 {
                return Err(ConfigValidationError::new(
                    "ntp.port",
                    "port must be greater than 0",
                ));
            }
            cfg.ntp.port = p;
        }
        if let Some(s) = parse_opt_u64_alias(
            &ntp,
            "initial_retry_secs",
            "initial_retry",
            "ntp.initial_retry",
        )? {
            cfg.ntp.initial_retry_secs = s.clamp(1, 300);
        }
        if let Some(s) = parse_opt_u64_alias(
            &ntp,
            "poll_interval_secs",
            "poll_interval",
            "ntp.poll_interval",
        )? {
            cfg.ntp.poll_interval_secs = s.clamp(60, 86_400);
        }
        if let Some(ms) = parse_opt_u64(&ntp, "step_threshold_ms", "ntp.step_threshold_ms")? {
            cfg.ntp.step_threshold_ms = ms.clamp(100, 60_000);
        }
        if let Some(ms) = parse_opt_u64(&ntp, "max_slew_step_ms", "ntp.max_slew_step_ms")? {
            cfg.ntp.max_slew_step_ms = ms.clamp(5, 500);
        }
        if let Some(path) = ntp
            .get("clock_file")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if !is_safe_path(path) {
                return Err(ConfigValidationError::new(
                    "ntp.clock_file",
                    "path must be absolute and contain no control characters",
                ));
            }
            cfg.ntp.clock_file = path.to_string();
        }

        // [mdns] section (with top-level fallback `mdns`).
        let mdns = raw.section("mdns");
        if let Some(v) = parse_opt_bool(&mdns, "enabled", "mdns.enabled")? {
            cfg.mdns.enabled = v;
        } else if let Some(val) = raw.get("mdns") {
            cfg.mdns.enabled = raw.get_bool("mdns").ok_or_else(|| {
                ConfigValidationError::new("mdns", format!("invalid boolean value '{val}'"))
            })?;
        }
        if let Some(p) = parse_opt_u16(&mdns, "port", "mdns.port")? {
            if p == 0 {
                return Err(ConfigValidationError::new(
                    "mdns.port",
                    "port must be greater than 0",
                ));
            }
            cfg.mdns.port = p;
        }
        if let Some(ttl) = parse_opt_u64(&mdns, "host_ttl", "mdns.host_ttl")? {
            cfg.mdns.host_ttl = (ttl.clamp(10, 3600)) as u32;
        }
        if let Some(ttl) = parse_opt_u64(&mdns, "service_ttl", "mdns.service_ttl")? {
            cfg.mdns.service_ttl = (ttl.clamp(60, 86_400)) as u32;
        }
        if let Some(v) = parse_opt_bool(&mdns, "announce_ssh", "mdns.announce_ssh")? {
            cfg.mdns.announce_ssh = v;
        }
        if let Some(p) = parse_opt_u16(&mdns, "ssh_port", "mdns.ssh_port")? {
            if p == 0 {
                return Err(ConfigValidationError::new(
                    "mdns.ssh_port",
                    "port must be greater than 0",
                ));
            }
            cfg.mdns.ssh_port = p;
        }
        if let Some(v) = parse_opt_bool(&mdns, "announce_rfb", "mdns.announce_rfb")? {
            cfg.mdns.announce_rfb = v;
        }
        if let Some(p) = parse_opt_u16(&mdns, "rfb_port", "mdns.rfb_port")? {
            if p == 0 {
                return Err(ConfigValidationError::new(
                    "mdns.rfb_port",
                    "port must be greater than 0",
                ));
            }
            cfg.mdns.rfb_port = p;
        }

        // [control] section.
        let ctrl = raw.section("control");
        if let Some(v) = parse_opt_bool(&ctrl, "enabled", "control.enabled")? {
            cfg.control.enabled = v;
        }
        if let Some(sock) = ctrl.get("socket").map(str::trim).filter(|s| !s.is_empty()) {
            if !is_valid_socket_name(sock) {
                return Err(ConfigValidationError::new(
                    "control.socket",
                    "socket name must be 1 to 52 characters without slash or control bytes",
                ));
            }
            cfg.control.socket_name = sock.to_string();
        }
        if let Some(max_c) = parse_opt_u64(&ctrl, "max_clients", "control.max_clients")? {
            cfg.control.max_clients = (max_c as usize).clamp(1, HARD_MAX_CONTROL_CLIENTS);
        }
        if let Some(idle) = parse_opt_u64_alias(
            &ctrl,
            "idle_timeout_secs",
            "idle_timeout",
            "control.idle_timeout",
        )? {
            cfg.control.idle_timeout_secs = idle.clamp(1, 300);
        }

        Ok((cfg, warnings))
    }
}

fn parse_opt_bool(
    section: &fe_util::config::Section<'_>,
    key: &str,
    field: &'static str,
) -> Result<Option<bool>, ConfigValidationError> {
    let Some(raw) = section.get(key) else {
        return Ok(None);
    };
    section
        .get_bool(key)
        .map(Some)
        .ok_or_else(|| ConfigValidationError::new(field, format!("invalid boolean value '{raw}'")))
}

fn parse_opt_u64(
    section: &fe_util::config::Section<'_>,
    key: &str,
    field: &'static str,
) -> Result<Option<u64>, ConfigValidationError> {
    let Some(raw) = section.get(key).map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    raw.parse::<u64>()
        .map(Some)
        .map_err(|_| ConfigValidationError::new(field, format!("invalid integer '{raw}'")))
}

fn parse_opt_u64_alias(
    section: &fe_util::config::Section<'_>,
    primary: &str,
    alias: &str,
    field: &'static str,
) -> Result<Option<u64>, ConfigValidationError> {
    if let Some(v) = parse_opt_u64(section, primary, field)? {
        return Ok(Some(v));
    }
    parse_opt_u64(section, alias, field)
}

fn parse_opt_prefix_or_netmask(
    net: &fe_util::config::Section<'_>,
) -> Result<Option<u8>, ConfigValidationError> {
    if let Some(p_str) = net.get("prefix").map(str::trim).filter(|s| !s.is_empty()) {
        let p: u8 = p_str
            .parse()
            .map_err(|_| ConfigValidationError::new("network.prefix", "expected number 1 to 32"))?;
        if !(1..=32).contains(&p) {
            return Err(ConfigValidationError::new(
                "network.prefix",
                "prefix length must be between 1 and 32",
            ));
        }
        return Ok(Some(p));
    }
    if let Some(mask_str) = net.get("netmask").map(str::trim).filter(|s| !s.is_empty()) {
        let mask: Ipv4Addr = mask_str
            .parse()
            .map_err(|_| ConfigValidationError::new("network.netmask", "invalid IPv4 netmask"))?;
        let p = netmask_to_prefix(mask).ok_or_else(|| {
            ConfigValidationError::new("network.netmask", "netmask must have contiguous high bits")
        })?;
        if !(1..=32).contains(&p) {
            return Err(ConfigValidationError::new(
                "network.netmask",
                "netmask prefix length must be between 1 and 32",
            ));
        }
        return Ok(Some(p));
    }
    Ok(None)
}

fn parse_opt_u16(
    section: &fe_util::config::Section<'_>,
    key: &str,
    field: &'static str,
) -> Result<Option<u16>, ConfigValidationError> {
    let Some(raw) = section.get(key).map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    raw.parse::<u16>()
        .map(Some)
        .map_err(|_| ConfigValidationError::new(field, format!("invalid port number '{raw}'")))
}

/// Split a comma or whitespace separated list into non-empty items.
pub fn split_list(raw: &str) -> Vec<&str> {
    raw.split(|c: char| c == ',' || c.is_ascii_whitespace())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Parse an IPv4 CIDR string such as `192.0.2.10/24`.
pub fn parse_cidr(cidr: &str) -> Result<(Ipv4Addr, u8), ConfigValidationError> {
    let (ip_str, prefix_str) = cidr.split_once('/').ok_or_else(|| {
        ConfigValidationError::new("network.address", "expected IPv4/prefix notation")
    })?;
    let ip: Ipv4Addr = ip_str
        .trim()
        .parse()
        .map_err(|_| ConfigValidationError::new("network.address", "invalid IPv4 address"))?;
    let prefix: u8 = prefix_str
        .trim()
        .parse()
        .map_err(|_| ConfigValidationError::new("network.address", "invalid prefix length"))?;
    if !(1..=32).contains(&prefix) {
        return Err(ConfigValidationError::new(
            "network.address",
            "prefix length must be between 1 and 32",
        ));
    }
    Ok((ip, prefix))
}

/// Convert a contiguous IPv4 subnet mask to a CIDR prefix length (`0..=32`).
pub fn netmask_to_prefix(mask: Ipv4Addr) -> Option<u8> {
    let bits = u32::from(mask);
    let ones = bits.leading_ones();
    let expected = if ones == 0 {
        0u32
    } else {
        !0u32 << (32 - ones)
    };
    (bits == expected).then_some(ones as u8)
}

/// Convert a CIDR prefix length (`0..=32`) to an IPv4 subnet mask.
pub fn prefix_to_netmask(prefix: u8) -> Ipv4Addr {
    let bits = if prefix == 0 {
        0u32
    } else if prefix >= 32 {
        !0u32
    } else {
        !0u32 << (32 - prefix)
    };
    Ipv4Addr::from(bits)
}

/// True if `ip` is a usable unicast IPv4 address (matching `fe-net` rules).
pub fn is_usable_unicast(ip: Ipv4Addr) -> bool {
    !ip.is_unspecified() && !ip.is_loopback() && !ip.is_multicast() && !ip.is_broadcast()
}

/// True if `ip` is a usable IPv4 host address within `prefix`.
pub fn is_valid_host_ip(ip: Ipv4Addr, prefix: u8) -> bool {
    if !(1..=32).contains(&prefix) || !is_usable_unicast(ip) {
        return false;
    }
    if prefix < 31 {
        let host_mask = !0u32 >> prefix;
        let host_bits = u32::from(ip) & host_mask;
        if host_bits == 0 || host_bits == host_mask {
            return false;
        }
    }
    true
}

/// True if `a` and `b` share the network prefix of length `prefix`.
pub fn same_subnet(a: Ipv4Addr, b: Ipv4Addr, prefix: u8) -> bool {
    if prefix == 0 {
        return true;
    }
    let mask = u32::from(prefix_to_netmask(prefix));
    (u32::from(a) & mask) == (u32::from(b) & mask)
}

/// True if `gw` is a valid default gateway for host `ip/prefix`.
pub fn is_valid_gateway(gw: Ipv4Addr, ip: Ipv4Addr, prefix: u8) -> bool {
    gw != ip && is_valid_host_ip(gw, prefix) && same_subnet(gw, ip, prefix)
}

/// True if `ip` may be configured as a DNS nameserver.
pub fn is_valid_dns_ip(ip: Ipv4Addr) -> bool {
    !ip.is_unspecified() && !ip.is_multicast() && !ip.is_broadcast()
}

/// True if `name` is a valid interface name for Ferrite (`NetIf.name` is 16 bytes).
pub fn is_valid_iface_name(name: &str) -> bool {
    (1..=15).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// True if `name` is a valid local socket name for `fe_ulib::net::LocalListener`.
pub fn is_valid_socket_name(name: &str) -> bool {
    (1..=52).contains(&name.len())
        && name != "."
        && name != ".."
        && !name.contains(['/', '\0'])
        && name.bytes().all(|b| b.is_ascii_graphic())
}

/// True if `label` is a valid single DNS hostname label (1..=63 bytes).
pub fn is_valid_dns_label(label: &str) -> bool {
    let bytes = label.as_bytes();
    (1..=63).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes[bytes.len() - 1].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || b == b'-')
}

/// True if `name` is a valid machine hostname (matches `fe_ulib::sys::set_hostname`).
pub fn is_valid_hostname(name: &str) -> bool {
    (1..=63).contains(&name.len())
        && !name.ends_with('.')
        && name.split('.').all(is_valid_dns_label)
}

/// True if `name` is a valid multi-label DNS domain name (up to 253 chars).
pub fn is_valid_domain_name(name: &str) -> bool {
    let trimmed = name.strip_suffix('.').unwrap_or(name);
    (1..=253).contains(&trimmed.len()) && trimmed.split('.').all(is_valid_dns_label)
}

/// True if `spec` is a valid NTP server hostname or IPv4 address.
pub fn is_valid_server_spec(spec: &str) -> bool {
    if let Ok(ip) = spec.parse::<Ipv4Addr>() {
        return !ip.is_unspecified() && !ip.is_multicast() && !ip.is_broadcast();
    }
    is_valid_domain_name(spec)
}

/// True if `path` is a clean absolute filesystem path without control characters
/// or parent-directory (`..`) components.
pub fn is_safe_path(path: &str) -> bool {
    path.starts_with('/')
        && path.len() <= 256
        && !path.contains('\0')
        && path.bytes().all(|b| b >= 0x20 && b != 0x7f)
        && !path.split('/').any(|seg| seg == "..")
}

/// Sanitize a hostname into a valid single mDNS `.local` label (1..=63 ASCII bytes).
pub fn sanitize_mdns_label(raw: &str) -> String {
    let first = raw.split('.').next().unwrap_or("");
    let mut out = String::new();
    for b in first.bytes() {
        let c = b.to_ascii_lowercase();
        if (c.is_ascii_alphanumeric() || (c == b'-' && !out.is_empty())) && out.len() < 63 {
            out.push(c as char);
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        String::from("ferrite")
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_sane() {
        let (cfg, warnings) = NetdConfig::parse("").unwrap();
        assert!(warnings.is_empty());
        assert_eq!(cfg.network.interface, "eth0");
        assert_eq!(cfg.network.mode, AddressMode::Auto);
        assert!(cfg.network.write_resolv_conf);
        assert!(cfg.ntp.enabled);
        assert_eq!(cfg.ntp.servers.len(), 3);
        assert_eq!(cfg.ntp.poll_interval_secs, 3600);
        assert_eq!(cfg.ntp.step_threshold_ms, 1000);
        assert!(cfg.mdns.enabled);
        assert_eq!(cfg.mdns.port, 5353);
        assert_eq!(cfg.control.socket_name, "netd");
        assert_eq!(cfg.control.max_clients, 16);
    }

    #[test]
    fn parses_static_network_and_all_sections() {
        let text = r#"
# Ferrite machine configuration
hostname = lab-pi4
timezone = UTC

[network]
interface = eth0
mode = static
address = 192.0.2.50/24
gateway = 192.0.2.1
dns = 192.0.2.53, 198.51.100.53
search = lab.example
poll_interval = 5

[ntp]
enabled = yes
servers = ntp1.example.org, 192.0.2.123
initial_retry = 10
poll_interval = 1800
step_threshold_ms = 1500
max_slew_step_ms = 25

[mdns]
enabled = yes
host_ttl = 180
announce_ssh = yes
ssh_port = 2222
announce_rfb = no

[control]
socket = netd-test
max_clients = 8
idle_timeout = 15
"#;
        let (cfg, warnings) = NetdConfig::parse(text).unwrap();
        assert!(warnings.is_empty());
        assert_eq!(cfg.hostname.as_deref(), Some("lab-pi4"));
        assert_eq!(cfg.network.mode, AddressMode::Static);
        let st = cfg.network.static_cfg.as_ref().unwrap();
        assert_eq!(st.ip, Ipv4Addr::new(192, 0, 2, 50));
        assert_eq!(st.prefix, 24);
        assert_eq!(st.gateway, Some(Ipv4Addr::new(192, 0, 2, 1)));
        assert_eq!(
            cfg.network.dns,
            vec![
                Ipv4Addr::new(192, 0, 2, 53),
                Ipv4Addr::new(198, 51, 100, 53)
            ]
        );
        assert_eq!(cfg.network.search_domain.as_deref(), Some("lab.example"));
        assert_eq!(cfg.ntp.servers, vec!["ntp1.example.org", "192.0.2.123"]);
        assert_eq!(cfg.ntp.poll_interval_secs, 1800);
        assert_eq!(cfg.ntp.step_threshold_ms, 1500);
        assert_eq!(cfg.ntp.max_slew_step_ms, 25);
        assert_eq!(cfg.mdns.host_ttl, 180);
        assert_eq!(cfg.mdns.ssh_port, 2222);
        assert!(!cfg.mdns.announce_rfb);
        assert_eq!(cfg.control.socket_name, "netd-test");
        assert_eq!(cfg.control.max_clients, 8);
    }

    #[test]
    fn parses_dhcp_bool_and_netmask_fallback() {
        let text = r#"
[network]
dhcp = no
ip = 198.51.100.20
netmask = 255.255.255.0
gateway = 198.51.100.1
"#;
        let (cfg, _) = NetdConfig::parse(text).unwrap();
        assert_eq!(cfg.network.mode, AddressMode::Static);
        let st = cfg.network.static_cfg.unwrap();
        assert_eq!(st.ip, Ipv4Addr::new(198, 51, 100, 20));
        assert_eq!(st.prefix, 24);
        assert_eq!(st.gateway, Some(Ipv4Addr::new(198, 51, 100, 1)));
    }

    #[test]
    fn rejects_invalid_static_and_network_values() {
        // Static without address.
        let err = NetdConfig::parse("[network]\nmode = static\n").unwrap_err();
        assert_eq!(err.field, "network.address");

        // Network address as host.
        let err =
            NetdConfig::parse("[network]\nmode = static\naddress = 192.0.2.0/24\n").unwrap_err();
        assert_eq!(err.field, "network.address");

        // Broadcast address as host.
        let err =
            NetdConfig::parse("[network]\nmode = static\naddress = 192.0.2.255/24\n").unwrap_err();
        assert_eq!(err.field, "network.address");

        // Gateway outside subnet.
        let err = NetdConfig::parse(
            "[network]\nmode = static\naddress = 192.0.2.10/24\ngateway = 198.51.100.1\n",
        )
        .unwrap_err();
        assert_eq!(err.field, "network.gateway");

        // Multicast DNS server.
        let err = NetdConfig::parse("[network]\ndns = 224.0.0.251\n").unwrap_err();
        assert_eq!(err.field, "network.dns");

        // Non-contiguous netmask.
        assert_eq!(netmask_to_prefix(Ipv4Addr::new(255, 0, 255, 0)), None);
        assert_eq!(
            netmask_to_prefix(Ipv4Addr::new(255, 255, 255, 192)),
            Some(26)
        );
        assert_eq!(prefix_to_netmask(26), Ipv4Addr::new(255, 255, 255, 192));

        // Bad control socket name.
        let err = NetdConfig::parse("[control]\nsocket = ../escape\n").unwrap_err();
        assert_eq!(err.field, "control.socket");

        // Bad hostname.
        let err = NetdConfig::parse("hostname = -bad-\n").unwrap_err();
        assert_eq!(err.field, "hostname");
    }

    #[test]
    fn clamps_numeric_limits_and_sanitizes_mdns_label() {
        let text = r#"
[ntp]
poll_interval = 5
max_slew_step_ms = 99999

[control]
max_clients = 5000
"#;
        let (cfg, _) = NetdConfig::parse(text).unwrap();
        assert_eq!(cfg.ntp.poll_interval_secs, 60);
        assert_eq!(cfg.ntp.max_slew_step_ms, 500);
        assert_eq!(cfg.control.max_clients, HARD_MAX_CONTROL_CLIENTS);

        assert_eq!(sanitize_mdns_label("My-Pi4.local"), "my-pi4");
        assert_eq!(sanitize_mdns_label("---"), "ferrite");
        assert_eq!(sanitize_mdns_label("pi_test!@#"), "pitest");
    }

    #[test]
    fn accepts_secs_aliases_and_bare_ipv4_address_with_mask() {
        let text = r#"
[network]
mode = static
address = 192.0.2.44
netmask = 255.255.255.0
gateway = 192.0.2.1
poll_interval_secs = 7

[ntp]
initial_retry_secs = 12
poll_interval_secs = 900

[control]
idle_timeout_secs = 25
"#;
        let (cfg, warnings) = NetdConfig::parse(text).unwrap();
        assert!(warnings.is_empty());
        let st = cfg.network.static_cfg.as_ref().unwrap();
        assert_eq!(st.ip, Ipv4Addr::new(192, 0, 2, 44));
        assert_eq!(st.prefix, 24);
        assert_eq!(cfg.network.poll_interval_secs, 7);
        assert_eq!(cfg.ntp.initial_retry_secs, 12);
        assert_eq!(cfg.ntp.poll_interval_secs, 900);
        assert_eq!(cfg.control.idle_timeout_secs, 25);

        // Bare IPv4 address paired with `prefix` is also accepted.
        let text_prefix = "[network]
mode = static
address = 192.0.2.45
prefix = 25
";
        let (cfg2, _) = NetdConfig::parse(text_prefix).unwrap();
        let st2 = cfg2.network.static_cfg.as_ref().unwrap();
        assert_eq!(st2.ip, Ipv4Addr::new(192, 0, 2, 45));
        assert_eq!(st2.prefix, 25);

        // Bare IPv4 address without prefix or netmask is rejected.
        assert!(
            NetdConfig::parse(
                "[network]
mode = static
address = 192.0.2.46
"
            )
            .is_err()
        );
    }

    #[test]
    fn rejects_trailing_dot_and_oversized_hostnames_and_dotdot_paths() {
        assert!(!is_valid_hostname("ferrite."));
        assert!(!is_valid_hostname(&format!("{}.", "a".repeat(63))));
        assert!(!is_valid_hostname(&"a".repeat(64)));
        assert!(is_valid_hostname(&"a".repeat(63)));
        assert!(is_valid_hostname("pi4.lab"));

        assert!(!is_safe_path("/etc/../shadow"));
        assert!(!is_safe_path("/.."));
        assert!(!is_safe_path("/var/lib/.."));
        assert!(is_safe_path("/etc/resolv.conf"));
        assert!(is_safe_path("/var/lib/clock..bak"));
    }

    #[test]
    fn accepts_search_domain_alias_and_full_prefix_range() {
        let (cfg_alias, warnings) = NetdConfig::parse(
            "[network]
search_domain = corp.example
",
        )
        .unwrap();
        assert!(warnings.is_empty());
        assert_eq!(
            cfg_alias.network.search_domain.as_deref(),
            Some("corp.example")
        );

        let (cfg_domain, _) = NetdConfig::parse(
            "[network]
domain = legacy.example
",
        )
        .unwrap();
        assert_eq!(
            cfg_domain.network.search_domain.as_deref(),
            Some("legacy.example")
        );

        for prefix in [31u8, 32u8] {
            let text = format!(
                "[network]
mode = static
address = 192.0.2.10
prefix = {prefix}
"
            );
            let (cfg_p, _) = NetdConfig::parse(&text).unwrap();
            assert_eq!(cfg_p.network.static_cfg.as_ref().unwrap().prefix, prefix);
        }
    }
}
