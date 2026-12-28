//! Network configuration, diagnostics, file transfer and small servers.

pub mod config;
pub mod dns;
pub mod fetch;
pub mod httpd;
pub mod nc;
pub mod netspeed;
pub mod ping;
pub mod sockets;

use fe_ulib::net::{self, Ipv4Addr, NetIf};
use fe_ulib::prelude::*;
use fe_ulib::{Errno, abi};

use crate::common;

/// Sanitised name of an interface.
pub fn if_name(iface: &NetIf) -> String {
    common::sanitize(abi::sys::text(&iface.name))
}

/// Parse an IPv4 address with a prefix length, such as `192.168.1.5/24`.
pub fn parse_cidr(text: &str) -> Option<(Ipv4Addr, u8)> {
    let (ip, prefix) = text.split_once('/')?;
    let ip: Ipv4Addr = ip.parse().ok()?;
    let prefix: u8 = prefix.parse().ok()?;
    (prefix <= 32).then_some((ip, prefix))
}

/// Subnet mask for a prefix length from 0 to 32.
pub fn netmask(prefix: u8) -> Ipv4Addr {
    let bits = if prefix == 0 {
        0
    } else {
        u32::MAX
            .checked_shl(32 - u32::from(prefix.min(32)))
            .unwrap_or(0)
    };
    Ipv4Addr::from(bits)
}

/// Network address for an IPv4 address and prefix length.
pub fn network_addr(ip: Ipv4Addr, prefix: u8) -> Ipv4Addr {
    Ipv4Addr::from(u32::from(ip) & u32::from(netmask(prefix)))
}

/// Broadcast address for a subnet with prefix length at most 30.
pub fn broadcast_addr(ip: Ipv4Addr, prefix: u8) -> Option<Ipv4Addr> {
    (prefix <= 30).then(|| Ipv4Addr::from(u32::from(ip) | !u32::from(netmask(prefix))))
}

/// Hardware address as six colon separated hex pairs.
pub fn format_mac(mac: [u8; 6]) -> String {
    format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
    )
}

/// Parse a hardware address separated by `:` or `-`.
pub fn parse_mac(text: &str) -> Option<[u8; 6]> {
    let sep = if text.contains(':') {
        ':'
    } else if text.contains('-') {
        '-'
    } else {
        return None;
    };
    let mut out = [0u8; 6];
    let mut parts = text.split(sep);
    for slot in &mut out {
        let part = parts.next()?;
        if part.len() != 2 || !part.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        *slot = u8::from_str_radix(part, 16).ok()?;
    }
    parts.next().is_none().then_some(out)
}

/// Parse a positive duration in seconds, such as `1`, `0.2` or `2.5`.
pub fn parse_duration_secs(text: &str, min_ms: u64, max_secs: u64) -> Option<Duration> {
    let text = text.trim();
    if text.is_empty() || text.starts_with('-') || text.starts_with('+') {
        return None;
    }
    let (whole, frac) = text.split_once('.').unwrap_or((text, ""));
    if (whole.is_empty() && frac.is_empty())
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || !frac.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let secs: u64 = if whole.is_empty() {
        0
    } else {
        whole.parse().ok()?
    };
    let mut nanos: u32 = 0;
    let mut scale: u32 = 100_000_000;
    for b in frac.bytes().take(9) {
        nanos += u32::from(b - b'0') * scale;
        scale /= 10;
    }
    let d = Duration::new(secs, nanos);
    if d < Duration::from_millis(min_ms) || d > Duration::from_secs(max_secs) {
        return None;
    }
    Some(d)
}

/// Parse a port number from 1 to 65535.
pub fn parse_port(text: &str) -> Option<u16> {
    let port: u16 = text.parse().ok()?;
    (port > 0).then_some(port)
}

/// Resolve a host name or IPv4 literal to its first IPv4 address.
pub fn resolve_one(host: &str) -> fe_ulib::Result<Ipv4Addr> {
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        return Ok(ip);
    }
    net::lookup_host(host)?
        .into_iter()
        .next()
        .ok_or(Errno::ENOENT)
}

/// Collect configured DNS servers from the active network interfaces.
pub fn dns_servers() -> Vec<Ipv4Addr> {
    let mut out = Vec::new();
    if let Ok(ifaces) = net::interfaces() {
        for iface in ifaces {
            for raw in iface.dns {
                let ip = Ipv4Addr::from(raw);
                if !ip.is_unspecified() && !out.contains(&ip) {
                    out.push(ip);
                }
            }
        }
    }
    out
}

/// Square root for non-negative `f64` values without libm.
pub fn sqrt_f64(value: f64) -> f64 {
    if value <= 0.0 || !value.is_finite() {
        return 0.0;
    }
    let mut x = value;
    for _ in 0..40 {
        let next = 0.5 * (x + value / x);
        if (next - x).abs() <= 1e-12 * x.max(1.0) {
            return next;
        }
        x = next;
    }
    x
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cidr_and_subnet_math() {
        assert_eq!(
            parse_cidr("192.168.1.5/24"),
            Some((Ipv4Addr::new(192, 168, 1, 5), 24))
        );
        assert_eq!(parse_cidr("192.168.1.5/33"), None);
        assert_eq!(parse_cidr("192.168.1.5"), None);
        assert_eq!(netmask(24), Ipv4Addr::new(255, 255, 255, 0));
        assert_eq!(netmask(0), Ipv4Addr::new(0, 0, 0, 0));
        assert_eq!(netmask(32), Ipv4Addr::new(255, 255, 255, 255));
        assert_eq!(
            network_addr(Ipv4Addr::new(192, 168, 1, 5), 24),
            Ipv4Addr::new(192, 168, 1, 0)
        );
        assert_eq!(
            broadcast_addr(Ipv4Addr::new(192, 168, 1, 5), 24),
            Some(Ipv4Addr::new(192, 168, 1, 255))
        );
        assert_eq!(broadcast_addr(Ipv4Addr::new(10, 0, 0, 1), 31), None);
    }

    #[test]
    fn mac_and_duration_parsing() {
        assert_eq!(
            parse_mac("aa:BB:cc:01:23:45"),
            Some([0xaa, 0xbb, 0xcc, 0x01, 0x23, 0x45])
        );
        assert_eq!(
            parse_mac("00-11-22-33-44-55"),
            Some([0x00, 0x11, 0x22, 0x33, 0x44, 0x55])
        );
        assert_eq!(format_mac([0, 0x0a, 0xff, 1, 2, 3]), "00:0a:ff:01:02:03");
        for bad in [
            "",
            "aa:bb",
            "aa:bb:cc:dd:ee:gg",
            "aa:bb:cc:dd:ee:1",
            "aa:bb-cc:dd:ee:ff",
        ] {
            assert_eq!(parse_mac(bad), None, "{bad}");
        }
        assert_eq!(
            parse_duration_secs("0.25", 10, 60),
            Some(Duration::from_millis(250))
        );
        assert_eq!(
            parse_duration_secs("2", 10, 60),
            Some(Duration::from_secs(2))
        );
        assert_eq!(parse_duration_secs("0", 10, 60), None);
        assert_eq!(parse_duration_secs("-1", 10, 60), None);
        assert_eq!(parse_duration_secs("99", 10, 60), None);
        assert!((sqrt_f64(9.0) - 3.0).abs() < 1e-9);
    }
}
