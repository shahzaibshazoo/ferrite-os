//! System inspection, strict input validation, SSH authorized_keys, init control,
//! disk usage scanning, IANA time zones, and hardware/licence reporting.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use fe_abi::sys::text as abi_text;
use fe_ssh::{AuthorizedKeys, PublicKey};
use fe_ulib::Errno;
use fe_ulib::fs::{self, Permissions};
use fe_ulib::io::{Read, Seek, SeekFrom, Write};
use fe_ulib::net::LocalStream;
use fe_ulib::path;
use fe_ulib::poll;
use fe_ulib::sys;
use fe_ulib::time::{Instant, SystemTime};
use fe_users::{Database, PasswordState};
use fe_util::config::Config;

/// Maximum authorized_keys file size read into memory (256 KiB).
const MAX_AUTH_KEYS_BYTES: usize = 256 * 1024;
/// Maximum service log tail read into memory (64 KiB).
const MAX_LOG_TAIL_BYTES: usize = 64 * 1024;
/// Maximum entries walked per directory during "What uses space" scan.
const MAX_SCAN_ENTRIES: usize = 12_000;
/// Maximum recursion depth for directory space scan.
const MAX_SCAN_DEPTH: usize = 6;
/// Init control socket name.
pub const INIT_SOCKET: &str = "init";

/// Environment paths used for system reads (parameterized for sandboxed testing).
#[derive(Clone, Debug)]
pub struct SystemEnv {
    /// Filesystem root (`"/"` in production, sandbox dir in tests).
    pub root: String,
    /// Current user's home directory (`$HOME`).
    pub home: String,
    /// Current user's login name (`$USER` or UID lookup).
    pub current_user: String,
    /// Init control socket name (`"init"`).
    pub init_socket: String,
}

impl SystemEnv {
    /// Detects the active runtime environment.
    pub fn detect() -> SystemEnv {
        let home = fe_ulib::env::var("HOME").unwrap_or_else(|_| String::from("/home/user"));
        let uid = fe_ulib::process::getuid();
        let db = Database::system();
        let current_user = db
            .user_by_id(uid)
            .ok()
            .flatten()
            .map(|u| u.name)
            .or_else(|| fe_ulib::env::var("USER").ok())
            .unwrap_or_else(|| String::from("user"));
        SystemEnv {
            root: String::from("/"),
            home,
            current_user,
            init_socket: String::from(INIT_SOCKET),
        }
    }

    /// Resolves an absolute system path such as `"/etc/ferrite.conf"` under `self.root`.
    pub fn resolve(&self, abs: &str) -> String {
        if self.root == "/" || self.root.is_empty() {
            return String::from(abs);
        }
        let rel = abs.trim_start_matches('/');
        path::join(&self.root, rel)
    }
}

/// Summary of one network interface from `fe_ulib::net::interfaces()`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetInterfaceInfo {
    pub name: String,
    pub mac: String,
    pub ip: String,
    pub prefix: u8,
    pub gateway: String,
    pub dns: Vec<String>,
    pub up: bool,
    pub link_mbps: u32,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
}

/// Network configuration snapshot read from `/etc/ferrite.conf` and kernel interfaces.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NetworkConfigState {
    pub hostname: String,
    pub mode_static: bool,
    pub static_ip: String,
    pub static_prefix: String,
    pub static_gateway: String,
    pub static_dns: String,
    pub interfaces: Vec<NetInterfaceInfo>,
    pub interfaces_error: Option<String>,
}

impl NetworkConfigState {
    /// Best address for connecting from another computer over SSH.
    pub fn ssh_target_host(&self) -> String {
        for iface in &self.interfaces {
            if iface.up
                && !iface.ip.is_empty()
                && iface.ip != "0.0.0.0"
                && !iface.ip.starts_with("127.")
            {
                return iface.ip.clone();
            }
        }
        if !self.hostname.is_empty() {
            format!("{}.local", self.hostname)
        } else {
            String::from("ferrite.local")
        }
    }

    /// Exact SSH command to connect from another computer.
    pub fn ssh_command(&self, user: &str, port: u16) -> String {
        let host = self.ssh_target_host();
        if port == 22 || port == 0 {
            format!("ssh {user}@{host}")
        } else {
            format!("ssh -p {port} {user}@{host}")
        }
    }
}

/// Parsed SSH authorised key entry with SHA-256 fingerprint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthKeyEntry {
    pub algorithm: String,
    pub fingerprint: String,
    pub comment: String,
    pub raw_line: String,
}

/// Remote access (SSH + VNC/remoted) state snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteAccessSnapshot {
    pub ssh_port: u16,
    pub ssh_password_auth: bool,
    pub ssh_publickey_auth: bool,
    pub ssh_service_state: String,
    pub remoted_port: u16,
    pub remoted_listen: String,
    pub remoted_service_state: String,
    pub authorized_keys: Vec<AuthKeyEntry>,
    pub keys_error: Option<String>,
    pub ssh_host: String,
    pub current_user: String,
}

impl Default for RemoteAccessSnapshot {
    fn default() -> RemoteAccessSnapshot {
        RemoteAccessSnapshot {
            ssh_port: 22,
            ssh_password_auth: true,
            ssh_publickey_auth: true,
            ssh_service_state: String::from("unavailable"),
            remoted_port: 5900,
            remoted_listen: String::from("127.0.0.1"),
            remoted_service_state: String::from("unavailable"),
            authorized_keys: Vec::new(),
            keys_error: None,
            ssh_host: String::from("ferrite.local"),
            current_user: String::from("user"),
        }
    }
}

impl RemoteAccessSnapshot {
    /// Returns true if `remoted` only listens on loopback and therefore requires an SSH tunnel.
    pub fn remoted_is_loopback(&self) -> bool {
        let l = self.remoted_listen.trim();
        l.is_empty() || l == "127.0.0.1" || l == "localhost" || l == "::1"
    }

    /// Formats a standard VNC viewer `host:display` or `host::port` target.
    fn format_vnc_target(host: &str, port: u16) -> String {
        if (5900..=5999).contains(&port) {
            format!("{host}:{}", port - 5900)
        } else {
            format!("{host}::{port}")
        }
    }

    /// Exact VNC viewer command (via local tunnel when loopback-only, or direct host on LAN).
    pub fn vnc_connect_command(&self) -> String {
        if self.remoted_is_loopback() {
            format!(
                "vncviewer {}",
                Self::format_vnc_target("127.0.0.1", self.remoted_port)
            )
        } else {
            format!(
                "vncviewer {}",
                Self::format_vnc_target(&self.ssh_host, self.remoted_port)
            )
        }
    }

    /// Explicit SSH port-forward command for connecting securely to `remoted`.
    pub fn vnc_tunnel_command(&self) -> String {
        let port = self.remoted_port;
        if self.ssh_port == 22 || self.ssh_port == 0 {
            format!(
                "ssh -L {port}:127.0.0.1:{port} {}@{}",
                self.current_user, self.ssh_host
            )
        } else {
            format!(
                "ssh -p {} -L {port}:127.0.0.1:{port} {}@{}",
                self.ssh_port, self.current_user, self.ssh_host
            )
        }
    }
}

/// Account entry displayed on the Users page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserEntry {
    pub name: String,
    pub full_name: String,
    pub uid: u32,
    pub home: String,
    pub shell: String,
    pub is_admin: bool,
    pub password_state: String,
    pub is_current: bool,
}

/// Curated IANA time zone entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimeZoneEntry {
    pub name: &'static str,
    pub utc_offset_mins: i32,
    pub region: &'static str,
}

impl TimeZoneEntry {
    /// Formats the UTC offset as `UTC+05:00` or `UTC-08:00`.
    pub fn offset_label(self) -> String {
        let sign = if self.utc_offset_mins >= 0 { '+' } else { '-' };
        let abs = self.utc_offset_mins.unsigned_abs();
        format!("UTC{}{:02}:{:02}", sign, abs / 60, abs % 60)
    }
}

/// Built-in IANA time zone catalog covering global regions.
pub const TIMEZONES: &[TimeZoneEntry] = &[
    TimeZoneEntry {
        name: "UTC",
        utc_offset_mins: 0,
        region: "Universal",
    },
    TimeZoneEntry {
        name: "Pacific/Honolulu",
        utc_offset_mins: -600,
        region: "Pacific",
    },
    TimeZoneEntry {
        name: "America/Anchorage",
        utc_offset_mins: -540,
        region: "Americas",
    },
    TimeZoneEntry {
        name: "America/Los_Angeles",
        utc_offset_mins: -480,
        region: "Americas",
    },
    TimeZoneEntry {
        name: "America/Vancouver",
        utc_offset_mins: -480,
        region: "Americas",
    },
    TimeZoneEntry {
        name: "America/Denver",
        utc_offset_mins: -420,
        region: "Americas",
    },
    TimeZoneEntry {
        name: "America/Phoenix",
        utc_offset_mins: -420,
        region: "Americas",
    },
    TimeZoneEntry {
        name: "America/Chicago",
        utc_offset_mins: -360,
        region: "Americas",
    },
    TimeZoneEntry {
        name: "America/Mexico_City",
        utc_offset_mins: -360,
        region: "Americas",
    },
    TimeZoneEntry {
        name: "America/New_York",
        utc_offset_mins: -300,
        region: "Americas",
    },
    TimeZoneEntry {
        name: "America/Toronto",
        utc_offset_mins: -300,
        region: "Americas",
    },
    TimeZoneEntry {
        name: "America/Bogota",
        utc_offset_mins: -300,
        region: "Americas",
    },
    TimeZoneEntry {
        name: "America/Lima",
        utc_offset_mins: -300,
        region: "Americas",
    },
    TimeZoneEntry {
        name: "America/Halifax",
        utc_offset_mins: -240,
        region: "Americas",
    },
    TimeZoneEntry {
        name: "America/Santiago",
        utc_offset_mins: -240,
        region: "Americas",
    },
    TimeZoneEntry {
        name: "America/St_Johns",
        utc_offset_mins: -210,
        region: "Americas",
    },
    TimeZoneEntry {
        name: "America/Sao_Paulo",
        utc_offset_mins: -180,
        region: "Americas",
    },
    TimeZoneEntry {
        name: "America/Argentina/Buenos_Aires",
        utc_offset_mins: -180,
        region: "Americas",
    },
    TimeZoneEntry {
        name: "Atlantic/Reykjavik",
        utc_offset_mins: 0,
        region: "Europe",
    },
    TimeZoneEntry {
        name: "Europe/London",
        utc_offset_mins: 0,
        region: "Europe",
    },
    TimeZoneEntry {
        name: "Europe/Dublin",
        utc_offset_mins: 0,
        region: "Europe",
    },
    TimeZoneEntry {
        name: "Europe/Lisbon",
        utc_offset_mins: 0,
        region: "Europe",
    },
    TimeZoneEntry {
        name: "Africa/Casablanca",
        utc_offset_mins: 60,
        region: "Africa",
    },
    TimeZoneEntry {
        name: "Africa/Lagos",
        utc_offset_mins: 60,
        region: "Africa",
    },
    TimeZoneEntry {
        name: "Europe/Paris",
        utc_offset_mins: 60,
        region: "Europe",
    },
    TimeZoneEntry {
        name: "Europe/Berlin",
        utc_offset_mins: 60,
        region: "Europe",
    },
    TimeZoneEntry {
        name: "Europe/Amsterdam",
        utc_offset_mins: 60,
        region: "Europe",
    },
    TimeZoneEntry {
        name: "Europe/Brussels",
        utc_offset_mins: 60,
        region: "Europe",
    },
    TimeZoneEntry {
        name: "Europe/Madrid",
        utc_offset_mins: 60,
        region: "Europe",
    },
    TimeZoneEntry {
        name: "Europe/Rome",
        utc_offset_mins: 60,
        region: "Europe",
    },
    TimeZoneEntry {
        name: "Europe/Zurich",
        utc_offset_mins: 60,
        region: "Europe",
    },
    TimeZoneEntry {
        name: "Europe/Vienna",
        utc_offset_mins: 60,
        region: "Europe",
    },
    TimeZoneEntry {
        name: "Europe/Warsaw",
        utc_offset_mins: 60,
        region: "Europe",
    },
    TimeZoneEntry {
        name: "Europe/Stockholm",
        utc_offset_mins: 60,
        region: "Europe",
    },
    TimeZoneEntry {
        name: "Europe/Athens",
        utc_offset_mins: 120,
        region: "Europe",
    },
    TimeZoneEntry {
        name: "Europe/Helsinki",
        utc_offset_mins: 120,
        region: "Europe",
    },
    TimeZoneEntry {
        name: "Europe/Bucharest",
        utc_offset_mins: 120,
        region: "Europe",
    },
    TimeZoneEntry {
        name: "Europe/Kyiv",
        utc_offset_mins: 120,
        region: "Europe",
    },
    TimeZoneEntry {
        name: "Africa/Cairo",
        utc_offset_mins: 120,
        region: "Africa",
    },
    TimeZoneEntry {
        name: "Africa/Johannesburg",
        utc_offset_mins: 120,
        region: "Africa",
    },
    TimeZoneEntry {
        name: "Asia/Jerusalem",
        utc_offset_mins: 120,
        region: "Asia",
    },
    TimeZoneEntry {
        name: "Europe/Istanbul",
        utc_offset_mins: 180,
        region: "Europe",
    },
    TimeZoneEntry {
        name: "Europe/Moscow",
        utc_offset_mins: 180,
        region: "Europe",
    },
    TimeZoneEntry {
        name: "Asia/Riyadh",
        utc_offset_mins: 180,
        region: "Asia",
    },
    TimeZoneEntry {
        name: "Africa/Nairobi",
        utc_offset_mins: 180,
        region: "Africa",
    },
    TimeZoneEntry {
        name: "Asia/Tehran",
        utc_offset_mins: 210,
        region: "Asia",
    },
    TimeZoneEntry {
        name: "Asia/Dubai",
        utc_offset_mins: 240,
        region: "Asia",
    },
    TimeZoneEntry {
        name: "Asia/Kabul",
        utc_offset_mins: 270,
        region: "Asia",
    },
    TimeZoneEntry {
        name: "Asia/Karachi",
        utc_offset_mins: 300,
        region: "Asia",
    },
    TimeZoneEntry {
        name: "Asia/Tashkent",
        utc_offset_mins: 300,
        region: "Asia",
    },
    TimeZoneEntry {
        name: "Asia/Kolkata",
        utc_offset_mins: 330,
        region: "Asia",
    },
    TimeZoneEntry {
        name: "Asia/Kathmandu",
        utc_offset_mins: 345,
        region: "Asia",
    },
    TimeZoneEntry {
        name: "Asia/Dhaka",
        utc_offset_mins: 360,
        region: "Asia",
    },
    TimeZoneEntry {
        name: "Asia/Yangon",
        utc_offset_mins: 390,
        region: "Asia",
    },
    TimeZoneEntry {
        name: "Asia/Bangkok",
        utc_offset_mins: 420,
        region: "Asia",
    },
    TimeZoneEntry {
        name: "Asia/Jakarta",
        utc_offset_mins: 420,
        region: "Asia",
    },
    TimeZoneEntry {
        name: "Asia/Singapore",
        utc_offset_mins: 480,
        region: "Asia",
    },
    TimeZoneEntry {
        name: "Asia/Shanghai",
        utc_offset_mins: 480,
        region: "Asia",
    },
    TimeZoneEntry {
        name: "Asia/Hong_Kong",
        utc_offset_mins: 480,
        region: "Asia",
    },
    TimeZoneEntry {
        name: "Asia/Taipei",
        utc_offset_mins: 480,
        region: "Asia",
    },
    TimeZoneEntry {
        name: "Australia/Perth",
        utc_offset_mins: 480,
        region: "Oceania",
    },
    TimeZoneEntry {
        name: "Asia/Seoul",
        utc_offset_mins: 540,
        region: "Asia",
    },
    TimeZoneEntry {
        name: "Asia/Tokyo",
        utc_offset_mins: 540,
        region: "Asia",
    },
    TimeZoneEntry {
        name: "Australia/Adelaide",
        utc_offset_mins: 570,
        region: "Oceania",
    },
    TimeZoneEntry {
        name: "Australia/Sydney",
        utc_offset_mins: 600,
        region: "Oceania",
    },
    TimeZoneEntry {
        name: "Pacific/Auckland",
        utc_offset_mins: 720,
        region: "Oceania",
    },
];

/// Searches the built-in time zone catalog case-insensitively.
pub fn search_timezones(query: &str) -> Vec<TimeZoneEntry> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return TIMEZONES.to_vec();
    }
    TIMEZONES
        .iter()
        .copied()
        .filter(|tz| {
            tz.name.to_ascii_lowercase().contains(&q)
                || tz.region.to_ascii_lowercase().contains(&q)
                || tz.offset_label().to_ascii_lowercase().contains(&q)
        })
        .collect()
}

/// Date and time snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DateTimeSnapshot {
    pub timezone: String,
    pub ntp_enabled: bool,
    pub ntp_servers: String,
    pub utc_seconds: u64,
}

impl Default for DateTimeSnapshot {
    fn default() -> DateTimeSnapshot {
        DateTimeSnapshot {
            timezone: String::from("UTC"),
            ntp_enabled: true,
            ntp_servers: String::from("pool.ntp.org"),
            utc_seconds: 0,
        }
    }
}

/// Mounted filesystem usage summary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StorageMount {
    pub mount_point: String,
    pub fs_type: String,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub read_only: bool,
}

impl StorageMount {
    pub fn used_bytes(&self) -> u64 {
        self.total_bytes.saturating_sub(self.free_bytes)
    }

    pub fn used_fraction(&self) -> f32 {
        if self.total_bytes == 0 {
            return 0.0;
        }
        (self.used_bytes() as f64 / self.total_bytes as f64).clamp(0.0, 1.0) as f32
    }
}

/// One top-level directory entry in the "What uses space" breakdown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StorageUsageItem {
    pub label: String,
    pub path: String,
    pub bytes: u64,
    pub truncated: bool,
}

/// Supervised system service entry from `init`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceEntry {
    pub name: String,
    pub state: String,
    pub detail: String,
}

/// Hardware, OS, and licence snapshot for the About page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AboutSnapshot {
    pub os_name: String,
    pub os_release: String,
    pub os_version: String,
    pub machine: String,
    pub hostname: String,
    pub model: String,
    pub cpus: u32,
    pub cpu_hz: u64,
    pub mem_total: u64,
    pub mem_free: u64,
    pub mem_kernel: u64,
    pub temp_milli_c: i32,
    pub uptime_ns: u64,
    pub emulated: bool,
    pub sysinfo_error: Option<String>,
}

impl Default for AboutSnapshot {
    fn default() -> AboutSnapshot {
        AboutSnapshot {
            os_name: String::from("Ferrite OS"),
            os_release: String::from("Unavailable"),
            os_version: String::from("Unavailable"),
            machine: String::from("aarch64"),
            hostname: String::from("ferrite"),
            model: String::from("Unavailable"),
            cpus: 0,
            cpu_hz: 0,
            mem_total: 0,
            mem_free: 0,
            mem_kernel: 0,
            temp_milli_c: 0,
            uptime_ns: 0,
            emulated: false,
            sysinfo_error: None,
        }
    }
}

/// Static licence attributions matching the actual repository contents.
pub const LICENCES: &[(&str, &str, &str)] = &[
    (
        "Ferrite OS",
        "MIT / Apache-2.0",
        "Kernel, system libraries, desktop shell and applications written in pure Rust and AArch64 assembly.",
    ),
    (
        "IBM Plex Sans & IBM Plex Mono",
        "SIL Open Font License 1.1",
        "Bundled UI and monospace TrueType fonts (third_party/fonts/plex/LICENSE.txt).",
    ),
    (
        "Raspberry Pi Boot Firmware",
        "Broadcom Redistributable Licence",
        "VideoCore boot files start4.elf, fixup4.dat and device tree (third_party/firmware/LICENCE.broadcom).",
    ),
    (
        "Rust Pure-Rust Crate Dependencies",
        "MIT / Apache-2.0 / Zlib",
        "Workspace crates and approved no_std Rust crates listed in DESIGN.md (zero GPL, zero C/C++).",
    ),
];

/// Validates an RFC-1123 style hostname (1 to 63 ASCII letters, digits, `-` or `.`,
/// no leading/trailing dot or hyphen).
pub fn validate_hostname(name: &str) -> Result<(), String> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > 63 {
        return Err(String::from(
            "Computer name must be between 1 and 63 characters.",
        ));
    }
    if trimmed.starts_with('-')
        || trimmed.ends_with('-')
        || trimmed.starts_with('.')
        || trimmed.ends_with('.')
        || trimmed.contains("..")
    {
        return Err(String::from(
            "Computer name cannot start or end with a dash or dot.",
        ));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
    {
        return Err(String::from(
            "Computer name may only contain letters, numbers, dashes and dots.",
        ));
    }
    Ok(())
}

/// Parses a dotted IPv4 address strictly (`a.b.c.d`, each 0..=255, no leading/trailing junk).
pub fn parse_ipv4(text: &str) -> Result<[u8; 4], String> {
    let s = text.trim();
    let mut parts = s.split('.');
    let mut out = [0u8; 4];
    for slot in &mut out {
        let Some(p) = parts.next() else {
            return Err(format!("'{s}' is not a valid IPv4 address."));
        };
        if p.is_empty() || p.len() > 3 || !p.bytes().all(|b| b.is_ascii_digit()) {
            return Err(format!("'{s}' is not a valid IPv4 address."));
        }
        *slot = p
            .parse::<u8>()
            .map_err(|_| format!("'{s}' is not a valid IPv4 address."))?;
    }
    if parts.next().is_some() {
        return Err(format!("'{s}' is not a valid IPv4 address."));
    }
    Ok(out)
}

/// Formats four IPv4 octets as `a.b.c.d`.
pub fn format_ipv4(octets: [u8; 4]) -> String {
    format!("{}.{}.{}.{}", octets[0], octets[1], octets[2], octets[3])
}

/// Validates static network configuration fields before applying.
pub fn validate_static_network(
    ip: &str,
    prefix: &str,
    gateway: &str,
    dns_list: &str,
) -> Result<(String, u8, String, Vec<String>), String> {
    let ip_oct = parse_ipv4(ip)?;
    if ip_oct == [0, 0, 0, 0] || ip_oct[0] == 127 || ip_oct[0] >= 224 {
        return Err(String::from(
            "IP address must be a unicast host address (not loopback, zero or multicast).",
        ));
    }
    let pfx: u8 = prefix
        .trim()
        .parse()
        .map_err(|_| String::from("Prefix length must be a number from 1 to 32."))?;
    if !(1..=32).contains(&pfx) {
        return Err(String::from("Prefix length must be between 1 and 32."));
    }
    let gw_clean = if gateway.trim().is_empty() {
        String::new()
    } else {
        let gw_oct = parse_ipv4(gateway)?;
        if gw_oct == [0, 0, 0, 0] {
            return Err(String::from("Gateway cannot be 0.0.0.0."));
        }
        format_ipv4(gw_oct)
    };
    let mut dns_out = Vec::new();
    for raw in dns_list.split([',', ';', ' ']) {
        let item = raw.trim();
        if item.is_empty() {
            continue;
        }
        let d = parse_ipv4(item)?;
        dns_out.push(format_ipv4(d));
    }
    Ok((format_ipv4(ip_oct), pfx, gw_clean, dns_out))
}

/// Validates an IANA time zone name (safe characters, no `..`, max 64 chars).
pub fn validate_timezone(name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err(String::from("Time zone name must not be empty."));
    }
    if let Some(entry) = TIMEZONES
        .iter()
        .find(|tz| tz.name.eq_ignore_ascii_case(trimmed))
    {
        return Ok(String::from(entry.name));
    }
    Err(format!(
        "Unknown time zone '{trimmed}'. Choose a valid IANA time zone from the list."
    ))
}

/// Validates a service name (`1..=48` ASCII letters, digits, `-` or `_`).
pub fn validate_service_name(name: &str) -> Result<String, String> {
    let s = name.trim();
    if s.is_empty()
        || s.len() > 48
        || !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(format!("'{s}' is not a valid service name."));
    }
    Ok(s.to_string())
}

/// Parses `YYYY-MM-DD HH:MM:SS` (UTC) strictly into Unix epoch seconds.
pub fn parse_datetime_utc(text: &str) -> Result<u64, String> {
    let s = text.trim();
    let bytes = s.as_bytes();
    if bytes.len() != 19
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || (bytes[10] != b' ' && bytes[10] != b'T')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return Err(String::from(
            "Date and time must use YYYY-MM-DD HH:MM:SS format.",
        ));
    }
    let year: i64 = s[0..4]
        .parse()
        .map_err(|_| String::from("Invalid year in date and time."))?;
    let month: u32 = s[5..7]
        .parse()
        .map_err(|_| String::from("Invalid month in date and time."))?;
    let day: u32 = s[8..10]
        .parse()
        .map_err(|_| String::from("Invalid day in date and time."))?;
    let hour: u32 = s[11..13]
        .parse()
        .map_err(|_| String::from("Invalid hour in date and time."))?;
    let minute: u32 = s[14..16]
        .parse()
        .map_err(|_| String::from("Invalid minute in date and time."))?;
    let second: u32 = s[17..19]
        .parse()
        .map_err(|_| String::from("Invalid second in date and time."))?;

    if !(2020..=2099).contains(&year) {
        return Err(String::from("Year must be between 2020 and 2099."));
    }
    if !(1..=12).contains(&month) {
        return Err(String::from("Month must be between 01 and 12."));
    }
    let dim = days_in_month(year, month);
    if !(1..=dim).contains(&day) {
        return Err(format!(
            "Day must be between 01 and {dim:02} for that month."
        ));
    }
    if hour > 23 || minute > 59 || second > 59 {
        return Err(String::from("Time must be between 00:00:00 and 23:59:59."));
    }

    let days = days_from_civil(year, month, day);
    if days < 0 {
        return Err(String::from("Date cannot be before 1970-01-01."));
    }
    let secs = (days as u64) * 86_400 + (hour as u64) * 3600 + (minute as u64) * 60 + second as u64;
    Ok(secs)
}

/// Formats Unix seconds + timezone offset (minutes) into human-readable date and time.
pub fn format_datetime(utc_secs: u64, offset_mins: i32, clock_24h: bool) -> (String, String) {
    let shifted = (utc_secs as i64).saturating_add((offset_mins as i64) * 60);
    let total_secs = shifted.max(0) as u64;
    let days = (total_secs / 86_400) as i64;
    let rem = total_secs % 86_400;
    let hour = (rem / 3600) as u32;
    let minute = ((rem % 3600) / 60) as u32;
    let second = (rem % 60) as u32;
    let (y, m, d) = civil_from_days(days);
    let date = format!("{y:04}-{m:02}-{d:02}");
    let time = if clock_24h {
        format!("{hour:02}:{minute:02}:{second:02}")
    } else {
        let suffix = if hour >= 12 { "PM" } else { "AM" };
        let h12 = match hour % 12 {
            0 => 12,
            h => h,
        };
        format!("{h12:02}:{minute:02}:{second:02} {suffix}")
    };
    (date, time)
}

/// Formats Unix UTC seconds strictly as `YYYY-MM-DD HH:MM:SS`.
pub fn format_datetime_input_utc(utc_secs: u64) -> String {
    let (d, t) = format_datetime(utc_secs, 0, true);
    format!("{d} {t}")
}

/// Finds the UTC offset in minutes for a known IANA timezone name (defaults to 0).
pub fn timezone_offset_mins(name: &str) -> i32 {
    TIMEZONES
        .iter()
        .find(|tz| tz.name.eq_ignore_ascii_case(name.trim()))
        .map_or(0, |tz| tz.utc_offset_mins)
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

/// Howard Hinnant's civil-to-days algorithm (days since 1970-01-01).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u64;
    let m = month as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + (day as u64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

/// Howard Hinnant's days-to-civil algorithm.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}

/// Reads network interfaces and `/etc/ferrite.conf` network settings.
pub fn load_network(env: &SystemEnv) -> NetworkConfigState {
    let mut out = NetworkConfigState::default();
    let cfg_path = env.resolve("/etc/ferrite.conf");
    if let Ok(text) = fs::read_to_string(&cfg_path) {
        let cfg = Config::parse(&text);
        if let Some(h) = cfg.get("hostname").map(str::trim).filter(|s| !s.is_empty()) {
            out.hostname = h.to_string();
        }
        let net = cfg.section("network");
        let mode = net.str_or("mode", "auto").trim();
        out.mode_static =
            matches!(mode, "static" | "fixed" | "manual") || net.get_bool("dhcp") == Some(false);
        if let Some(ip) = net.get("address").or_else(|| net.get("ip")) {
            let trimmed = ip.trim();
            if let Some((addr, pfx)) = trimmed.split_once('/') {
                out.static_ip = addr.trim().to_string();
                out.static_prefix = pfx.trim().to_string();
            } else {
                out.static_ip = trimmed.to_string();
            }
        }
        if let Some(pfx) = net.get("prefix")
            && out.static_prefix.is_empty()
        {
            out.static_prefix = pfx.trim().to_string();
        }
        if let Some(gw) = net.get("gateway") {
            out.static_gateway = gw.trim().to_string();
        }
        if let Some(dns) = net.get("dns") {
            out.static_dns = dns.trim().to_string();
        }
    }
    if out.hostname.is_empty() {
        out.hostname = sys::hostname().unwrap_or_else(|_| String::from("ferrite"));
    }
    if out.static_prefix.is_empty() {
        out.static_prefix = String::from("24");
    }

    match fe_ulib::net::interfaces() {
        Ok(list) => {
            for nif in list {
                let name = abi_text(&nif.name).to_string();
                let mac = format!(
                    "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
                    nif.mac[0], nif.mac[1], nif.mac[2], nif.mac[3], nif.mac[4], nif.mac[5]
                );
                let mut dns = Vec::new();
                for d in nif.dns {
                    if d != [0, 0, 0, 0] {
                        dns.push(format_ipv4(d));
                    }
                }
                let up = (nif.flags & 1) != 0;
                out.interfaces.push(NetInterfaceInfo {
                    name,
                    mac,
                    ip: format_ipv4(nif.ip),
                    prefix: nif.prefix,
                    gateway: if nif.gateway == [0, 0, 0, 0] {
                        String::new()
                    } else {
                        format_ipv4(nif.gateway)
                    },
                    dns,
                    up,
                    link_mbps: nif.link_mbps,
                    rx_bytes: nif.rx_bytes,
                    tx_bytes: nif.tx_bytes,
                });
            }
        }
        Err(e) => {
            out.interfaces_error = Some(format!("Network interface list unavailable ({e})."));
        }
    }
    out
}

/// Reads a regular, non-symlink file into memory up to `limit` bytes.
fn read_regular_text_bounded(file_path: &str, limit: usize) -> Result<Option<String>, String> {
    let meta = match fs::symlink_metadata(file_path) {
        Ok(m) => m,
        Err(Errno::ENOENT) => return Ok(None),
        Err(e) => return Err(format!("Could not inspect '{file_path}': {e}")),
    };
    if meta.is_symlink() {
        return Err(format!("Refusing to read symbolic link '{file_path}'."));
    }
    if !meta.is_file() {
        return Err(format!("'{file_path}' is not a regular file."));
    }
    if meta.len() > limit as u64 {
        return Err(format!("'{file_path}' exceeds {} KiB limit.", limit / 1024));
    }
    let mut file =
        fs::File::open(file_path).map_err(|e| format!("Could not open '{file_path}': {e}"))?;
    let mut raw = Vec::with_capacity((meta.len() as usize).min(limit));
    let mut chunk = [0u8; 4096];
    loop {
        let n = match file.read(&mut chunk) {
            Ok(n) => n,
            Err(Errno::EINTR) => continue,
            Err(e) => return Err(format!("Could not read '{file_path}': {e}")),
        };
        if n == 0 {
            break;
        }
        if raw.len().saturating_add(n) > limit {
            return Err(format!("'{file_path}' exceeds {} KiB limit.", limit / 1024));
        }
        raw.extend_from_slice(&chunk[..n]);
    }
    String::from_utf8(raw)
        .map(Some)
        .map_err(|_| format!("'{file_path}' is not valid UTF-8."))
}

/// Ensures `~/.ssh` is not a symbolic link or non-directory when present.
fn check_ssh_dir_safe(ssh_dir: &str) -> Result<(), String> {
    match fs::symlink_metadata(ssh_dir) {
        Ok(meta) => {
            if meta.is_symlink() {
                return Err(format!("Refusing to use symbolic link '{ssh_dir}'."));
            }
            if !meta.is_dir() {
                return Err(format!("'{ssh_dir}' is not a directory."));
            }
            Ok(())
        }
        Err(Errno::ENOENT) => Ok(()),
        Err(e) => Err(format!("Could not inspect '{ssh_dir}': {e}")),
    }
}

/// Reads `~/.ssh/authorized_keys` and extracts algorithm, comment and SHA-256 fingerprint.
pub fn load_authorized_keys(home: &str) -> Result<Vec<AuthKeyEntry>, String> {
    let ssh_dir = path::join(home, ".ssh");
    check_ssh_dir_safe(&ssh_dir)?;
    let auth_path = path::join(&ssh_dir, "authorized_keys");
    let Some(text) = read_regular_text_bounded(&auth_path, MAX_AUTH_KEYS_BYTES)? else {
        return Ok(Vec::new());
    };
    let parsed = AuthorizedKeys::parse(&text);
    let mut entries = Vec::new();
    for entry in parsed.entries() {
        entries.push(AuthKeyEntry {
            algorithm: entry.key.algorithm().to_string(),
            fingerprint: entry.key.fingerprint(),
            comment: entry.comment.clone(),
            raw_line: entry.key.to_line(&entry.comment),
        });
    }
    Ok(entries)
}

/// Validates and adds one SSH public key line to `~/.ssh/authorized_keys` (0700 dir, 0600 file).
pub fn add_authorized_key(home: &str, line: &str) -> Result<AuthKeyEntry, String> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.contains('\n') || trimmed.contains('\r') {
        return Err(String::from("Paste a single SSH public key line."));
    }
    let (key, comment) = PublicKey::from_line(trimmed)
        .map_err(|_| String::from("Not a valid OpenSSH public key (supported: ssh-ed25519)."))?;
    let fp = key.fingerprint();
    let canonical = key.to_line(comment);

    let mut existing = load_authorized_keys(home)?;
    if existing.iter().any(|e| e.fingerprint == fp) {
        return Err(String::from("That SSH key is already authorised."));
    }
    let added = AuthKeyEntry {
        algorithm: key.algorithm().to_string(),
        fingerprint: fp,
        comment: comment.to_string(),
        raw_line: canonical,
    };
    existing.push(added.clone());
    save_authorized_keys(home, &existing)?;
    Ok(added)
}

/// Removes an SSH key by its SHA-256 fingerprint from `~/.ssh/authorized_keys`.
pub fn remove_authorized_key(home: &str, fingerprint: &str) -> Result<bool, String> {
    let mut existing = load_authorized_keys(home)?;
    let before = existing.len();
    existing.retain(|e| e.fingerprint != fingerprint);
    if existing.len() == before {
        return Ok(false);
    }
    save_authorized_keys(home, &existing)?;
    Ok(true)
}

/// Atomically writes `~/.ssh/authorized_keys` with strict `0700` / `0600` permissions.
pub fn save_authorized_keys(home: &str, entries: &[AuthKeyEntry]) -> Result<(), String> {
    let ssh_dir = path::join(home, ".ssh");
    check_ssh_dir_safe(&ssh_dir)?;
    fs::create_dir_all(&ssh_dir).map_err(|e| format!("Could not create '{ssh_dir}': {e}"))?;
    check_ssh_dir_safe(&ssh_dir)?;
    fs::set_permissions(&ssh_dir, Permissions::from_mode(0o700))
        .map_err(|e| format!("Could not set 0700 permissions on '{ssh_dir}': {e}"))?;

    let auth_path = path::join(&ssh_dir, "authorized_keys");
    match fs::symlink_metadata(&auth_path) {
        Ok(meta) => {
            if meta.is_symlink() || !meta.is_file() {
                return Err(format!(
                    "Refusing to overwrite non-regular file or symbolic link '{auth_path}'."
                ));
            }
        }
        Err(Errno::ENOENT) => {}
        Err(e) => {
            return Err(format!("Could not inspect '{auth_path}': {e}"));
        }
    }
    let mut body = String::new();
    for entry in entries {
        body.push_str(&entry.raw_line);
        body.push('\n');
    }
    fs::write_atomic_mode(&auth_path, body.as_bytes(), 0o600)
        .map_err(|e| format!("Could not update authorized_keys: {e}"))?;
    Ok(())
}

/// Loads SSH and remote desktop configuration plus authorised keys and service states.
pub fn load_remote_access(
    env: &SystemEnv,
    net: &NetworkConfigState,
    services: &[ServiceEntry],
) -> RemoteAccessSnapshot {
    let mut out = RemoteAccessSnapshot {
        ssh_host: net.ssh_target_host(),
        current_user: env.current_user.clone(),
        ..RemoteAccessSnapshot::default()
    };

    if let Ok(text) = fs::read_to_string(&env.resolve("/etc/sshd.conf")) {
        let cfg = Config::parse(&text);
        if let Some(p) = cfg.get("port").and_then(|v| v.trim().parse::<u16>().ok())
            && p > 0
        {
            out.ssh_port = p;
        }
        out.ssh_password_auth = cfg
            .get_bool("password_auth")
            .or_else(|| cfg.get_bool("password_login"))
            .unwrap_or(true);
        out.ssh_publickey_auth = cfg.bool_or("publickey_auth", true);
    }

    if let Ok(text) = fs::read_to_string(&env.resolve("/etc/remoted.conf")) {
        let cfg = Config::parse(&text);
        if let Some(p) = cfg.get("port").and_then(|v| v.trim().parse::<u16>().ok())
            && p > 0
        {
            out.remoted_port = p;
        }
        if let Some(listen) = cfg.get("listen") {
            out.remoted_listen = listen.trim().to_string();
        }
    }

    for svc in services {
        if svc.name == "sshd" {
            out.ssh_service_state = svc.state.clone();
        } else if svc.name == "remoted" {
            out.remoted_service_state = svc.state.clone();
        }
    }

    match load_authorized_keys(&env.home) {
        Ok(keys) => out.authorized_keys = keys,
        Err(e) => out.keys_error = Some(e),
    }

    out
}

/// Loads user accounts from `fe-users`.
pub fn load_users(env: &SystemEnv) -> Result<Vec<UserEntry>, String> {
    let db = Database::at(&env.root);
    let users = db
        .users()
        .map_err(|e| format!("User account database unavailable ({e})."))?;
    let mut out = Vec::new();
    for u in users {
        // Show root and regular user accounts (UID >= 1000 or current user).
        if u.uid != 0 && u.uid < 1000 && u.name != env.current_user {
            continue;
        }
        let is_admin = u.uid == 0 || db.is_admin(&u).unwrap_or(false);
        let pw_state = match db.password_state(&u.name) {
            Ok(PasswordState::Set) => "Password set",
            Ok(PasswordState::Locked) => "Locked",
            Ok(PasswordState::None) => "No password",
            Err(_) => "Unknown",
        };
        out.push(UserEntry {
            is_current: u.name == env.current_user,
            name: u.name,
            full_name: u.full_name,
            uid: u.uid,
            home: u.home,
            shell: u.shell,
            is_admin,
            password_state: String::from(pw_state),
        });
    }
    Ok(out)
}

/// Loads timezone, NTP state and current system clock.
pub fn load_datetime(env: &SystemEnv) -> DateTimeSnapshot {
    let mut out = DateTimeSnapshot::default();
    if let Ok(tz) = fs::read_to_string(&env.resolve("/etc/timezone")) {
        let trimmed = tz.trim();
        if !trimmed.is_empty() {
            out.timezone = trimmed.to_string();
        }
    }
    if let Ok(text) = fs::read_to_string(&env.resolve("/etc/ferrite.conf")) {
        let cfg = Config::parse(&text);
        if out.timezone == "UTC"
            && let Some(tz) = cfg.get("timezone").map(str::trim).filter(|s| !s.is_empty())
        {
            out.timezone = tz.to_string();
        }
        let ntp = cfg.section("ntp");
        out.ntp_enabled = ntp.bool_or("enabled", true);
        if let Some(s) = ntp.get("servers").or_else(|| ntp.get("server")) {
            out.ntp_servers = s.trim().to_string();
        }
    }
    out.utc_seconds = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    out
}

/// Probes mounted Ferrite filesystems via `statfs`.
pub fn load_storage_mounts(env: &SystemEnv) -> Vec<StorageMount> {
    let candidates = ["/", "/boot", "/data", "/home", "/tmp"];
    let mut mounts = Vec::new();
    let mut seen_stats: Vec<(u64, u64, String)> = Vec::new();

    for mp in candidates {
        let target = env.resolve(mp);
        if let Ok(st) = fs::statfs(&target) {
            let fs_type = abi_text(&st.fs_type);
            let fs_name = if fs_type.is_empty() {
                String::from("filesystem")
            } else {
                fs_type.to_string()
            };
            // Avoid duplicate rows when /home or /data lives on the same root filesystem.
            let key = (st.total_bytes, st.free_bytes, fs_name.clone());
            if mp != "/" && seen_stats.contains(&key) {
                continue;
            }
            seen_stats.push(key);
            mounts.push(StorageMount {
                mount_point: String::from(mp),
                fs_type: fs_name,
                total_bytes: st.total_bytes,
                free_bytes: st.free_bytes,
                read_only: (st.flags & 1) != 0,
            });
        }
    }
    mounts
}

/// Scans top-level user/system folders with bounded depth and entry count to show what uses space.
pub fn scan_storage_breakdown(env: &SystemEnv) -> Vec<StorageUsageItem> {
    let never_cancel = AtomicBool::new(false);
    scan_storage_breakdown_cancellable(env, &never_cancel)
}

/// Cancellable variant of [`scan_storage_breakdown`] used by the background worker on shutdown.
pub fn scan_storage_breakdown_cancellable(
    env: &SystemEnv,
    cancel: &AtomicBool,
) -> Vec<StorageUsageItem> {
    let targets = [
        ("Home folder", env.home.clone()),
        ("System files (/usr)", env.resolve("/usr")),
        ("Logs and cache (/var)", env.resolve("/var")),
        ("Temporary files (/tmp)", env.resolve("/tmp")),
        ("Configuration (/etc)", env.resolve("/etc")),
    ];
    let mut out = Vec::new();
    for (label, dir) in targets {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        if let Ok(meta) = fs::symlink_metadata(&dir)
            && !meta.is_symlink()
            && meta.is_dir()
        {
            let mut visited = 0usize;
            let mut truncated = false;
            let bytes = dir_size_bounded(&dir, 0, &mut visited, &mut truncated, cancel);
            out.push(StorageUsageItem {
                label: String::from(label),
                path: dir,
                bytes,
                truncated,
            });
        }
    }
    out.sort_by_key(|a| core::cmp::Reverse(a.bytes));
    out
}

fn dir_size_bounded(
    dir: &str,
    depth: usize,
    visited: &mut usize,
    truncated: &mut bool,
    cancel: &AtomicBool,
) -> u64 {
    if cancel.load(Ordering::Relaxed) || depth >= MAX_SCAN_DEPTH || *visited >= MAX_SCAN_ENTRIES {
        *truncated = true;
        return 0;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries {
        if cancel.load(Ordering::Relaxed) || *visited >= MAX_SCAN_ENTRIES {
            *truncated = true;
            break;
        }
        let Ok(entry) = entry else {
            continue;
        };
        let name = entry.file_name();
        if name == "." || name == ".." {
            continue;
        }
        *visited += 1;
        let child = path::join(dir, &name);
        let Ok(meta) = fs::symlink_metadata(&child) else {
            continue;
        };
        if meta.is_symlink() {
            continue;
        }
        if meta.is_dir() {
            total = total.saturating_add(dir_size_bounded(
                &child,
                depth + 1,
                visited,
                truncated,
                cancel,
            ));
        } else {
            total = total.saturating_add(meta.len());
        }
    }
    total
}

/// Sends one line command to the `init` control socket with a strict timeout.
pub fn init_control_request(
    socket_name: &str,
    command: &str,
    timeout: Duration,
) -> Result<Vec<String>, String> {
    let mut stream = LocalStream::connect(socket_name)
        .map_err(|e| format!("Init service manager is unavailable ({e})."))?;
    stream
        .set_write_timeout(Some(timeout))
        .and_then(|()| stream.write_all(format!("{command}\n").as_bytes()))
        .map_err(|e| format!("Could not contact init ({e})."))?;

    let deadline = Instant::now() + timeout;
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    let settle = Duration::from_millis(80);
    loop {
        let finished = parse_init_outcome(&raw);
        let now = Instant::now();
        if now >= deadline {
            if finished.is_some() {
                break;
            }
            return Err(String::from("Timed out waiting for init response."));
        }
        let remaining = deadline.saturating_duration_since(now);
        let wait = if finished.is_some() {
            settle.min(remaining)
        } else {
            remaining
        };
        let ready = match poll::wait_readable(&stream, Some(wait)) {
            Ok(r) => r,
            Err(Errno::EINTR) => continue,
            Err(e) => return Err(format!("Init read failed ({e}).")),
        };
        if !ready {
            if finished.is_some() {
                break;
            }
            return Err(String::from("Timed out waiting for init response."));
        }
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&buf[..n]),
            Err(Errno::EINTR | Errno::EAGAIN) => {}
            Err(Errno::ECONNRESET) if finished.is_some() => break,
            Err(e) => return Err(format!("Init read error ({e}).")),
        }
        if raw.len() > 256 * 1024 {
            return Err(String::from("Init response exceeded size limit."));
        }
    }
    match parse_init_outcome(&raw) {
        Some(Ok(())) => {
            let text = String::from_utf8_lossy(&raw);
            let mut lines: Vec<String> = text.lines().map(ToString::to_string).collect();
            if lines.last().is_some_and(|l| l == "ok") {
                lines.pop();
            }
            Ok(lines)
        }
        Some(Err(reason)) => Err(reason),
        None => Err(String::from("Incomplete response from init.")),
    }
}

fn parse_init_outcome(answer: &[u8]) -> Option<Result<(), String>> {
    let body = answer.strip_suffix(b"\n")?;
    let start = body.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    let last = &body[start..];
    if last == b"ok" {
        Some(Ok(()))
    } else if last == b"error" {
        Some(Err(String::from("Init refused the request.")))
    } else {
        let reason = last.strip_prefix(b"error ")?;
        Some(Err(String::from_utf8_lossy(reason).into_owned()))
    }
}

/// Lists services from `init`, falling back honestly to `/etc/services/*.conf` (with
/// `"unavailable"` runtime state) when init is not running.
pub fn load_services(env: &SystemEnv) -> (Vec<ServiceEntry>, Option<String>) {
    match init_control_request(&env.init_socket, "list", Duration::from_secs(2)) {
        Ok(lines) => {
            let mut out = Vec::new();
            for line in lines {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.is_empty() {
                    continue;
                }
                let name = parts[0].to_string();
                let state = parts.get(1).copied().unwrap_or("unknown").to_string();
                let detail = if parts.len() > 2 {
                    parts[2..].join(" ")
                } else {
                    String::new()
                };
                out.push(ServiceEntry {
                    name,
                    state,
                    detail,
                });
            }
            (out, None)
        }
        Err(err) => {
            // Also list configured service definitions if present, clearly noting init is offline.
            let mut out = Vec::new();
            let svc_dir = env.resolve("/etc/services");
            if let Ok(entries) = fs::read_dir(&svc_dir) {
                for entry in entries.flatten() {
                    let fname = entry.file_name();
                    if let Some(stem) = fname.strip_suffix(".conf") {
                        out.push(ServiceEntry {
                            name: stem.to_string(),
                            state: String::from("unavailable"),
                            detail: String::from("init not reachable"),
                        });
                    }
                }
            }
            out.sort_by(|a, b| a.name.cmp(&b.name));
            (out, Some(err))
        }
    }
}

/// Fetches recent log lines for `service` via `init` socket or `/var/log/<service>.log`.
pub fn load_service_log(env: &SystemEnv, service: &str) -> Result<String, String> {
    let valid = validate_service_name(service)?;
    if let Ok(lines) = init_control_request(
        &env.init_socket,
        &format!("log {valid}"),
        Duration::from_secs(2),
    ) {
        if lines.is_empty() {
            return Ok(String::from("(No log entries recorded yet.)"));
        }
        return Ok(lines.join("\n"));
    }
    let log_path = env.resolve(&format!("/var/log/{valid}.log"));
    let meta = fs::symlink_metadata(&log_path).map_err(|_| {
        format!(
            "No log available for '{valid}' (init socket unreachable and '{log_path}' not found)."
        )
    })?;
    if meta.is_symlink() || !meta.is_file() {
        return Err(format!(
            "Refusing to read non-regular log file '{log_path}'."
        ));
    }
    let mut file =
        fs::File::open(&log_path).map_err(|e| format!("Could not open log '{log_path}': {e}"))?;
    let start_offset = meta.len().saturating_sub(MAX_LOG_TAIL_BYTES as u64);
    if start_offset > 0 {
        let _ = file.seek(SeekFrom::Start(start_offset));
    }
    let mut bytes =
        Vec::with_capacity((meta.len() - start_offset).min(MAX_LOG_TAIL_BYTES as u64) as usize);
    let mut chunk = [0u8; 4096];
    while bytes.len() < MAX_LOG_TAIL_BYTES {
        let want = (MAX_LOG_TAIL_BYTES - bytes.len()).min(chunk.len());
        match file.read(&mut chunk[..want]) {
            Ok(0) => break,
            Ok(n) => bytes.extend_from_slice(&chunk[..n]),
            Err(Errno::EINTR) => continue,
            Err(e) => return Err(format!("Could not read log '{log_path}': {e}")),
        }
    }
    let tail = String::from_utf8_lossy(&bytes).into_owned();
    if tail.trim().is_empty() {
        Ok(String::from("(Log file is empty.)"))
    } else {
        Ok(tail)
    }
}

/// Loads OS version, hardware details, memory, temperature and uptime for the About page.
pub fn load_about(env: &SystemEnv) -> AboutSnapshot {
    let mut out = AboutSnapshot::default();
    if let Ok(u) = sys::uname() {
        out.os_name = if u.sysname.is_empty() {
            String::from("Ferrite OS")
        } else {
            u.sysname
        };
        out.os_release = u.release;
        out.os_version = u.version;
        out.machine = u.machine;
        out.hostname = u.hostname;
    } else {
        out.hostname = fs::read_to_string(&env.resolve("/etc/ferrite.conf"))
            .ok()
            .and_then(|t| {
                Config::parse(&t)
                    .get("hostname")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
            })
            .unwrap_or_else(|| String::from("ferrite"));
    }

    match sys::info() {
        Ok(info) => {
            out.cpus = info.cpus;
            out.cpu_hz = info.cpu_hz;
            out.mem_total = info.mem_total;
            out.mem_free = info.mem_free;
            out.mem_kernel = info.mem_kernel;
            out.temp_milli_c = info.temp_milli_c;
            out.uptime_ns = info.uptime_ns;
            out.emulated = (info.flags & 1) != 0;
            out.model = decode_board_model(info.board_revision, out.emulated);
        }
        Err(e) => {
            out.sysinfo_error = Some(format!("System telemetry unavailable ({e})."));
        }
    }
    out
}

/// Decodes Raspberry Pi new-style board revision code honestly.
pub fn decode_board_model(rev: u32, emulated: bool) -> String {
    if rev == 0 {
        return if emulated {
            String::from("QEMU Emulator (board revision unavailable)")
        } else {
            String::from("Unavailable (host or unprobed board)")
        };
    }
    let model_id = (rev >> 4) & 0xFF;
    let base = match model_id {
        0x11 => "Raspberry Pi 4 Model B",
        0x13 => "Raspberry Pi 400",
        0x14 => "Raspberry Pi Compute Module 4",
        0x0D => "Raspberry Pi 3 Model B+",
        0x08 => "Raspberry Pi 3 Model B",
        _ => "Raspberry Pi (custom revision)",
    };
    if emulated {
        format!("{base} (QEMU emulator, rev 0x{rev:x})")
    } else {
        format!("{base} (rev 0x{rev:x})")
    }
}

/// Formats byte sizes concisely in B, KiB, MiB, or GiB.
pub fn format_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * 1024 * 1024;
    if bytes >= GIB {
        let tenths = (bytes * 10) / GIB;
        format!("{}.{} GiB", tenths / 10, tenths % 10)
    } else if bytes >= MIB {
        let tenths = (bytes * 10) / MIB;
        format!("{}.{} MiB", tenths / 10, tenths % 10)
    } else if bytes >= KIB {
        format!("{} KiB", bytes / KIB)
    } else {
        format!("{bytes} B")
    }
}

/// Formats uptime nanoseconds into `Xd Xh Xm`.
pub fn format_uptime(uptime_ns: u64) -> String {
    if uptime_ns == 0 {
        return String::from("Unavailable");
    }
    let secs = uptime_ns / 1_000_000_000;
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3600;
    let mins = (secs % 3600) / 60;
    if days > 0 {
        format!("{days}d {hours}h {mins}m")
    } else if hours > 0 {
        format!("{hours}h {mins}m")
    } else {
        format!("{mins}m {}s", secs % 60)
    }
}
