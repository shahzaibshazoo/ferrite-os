//! `ip`, `ifconfig` and `wol`.

use fe_ulib::net::{
    self, Ipv4Addr, NETIF_DHCP, NETIF_LINK, NETIF_LINKLOCAL, NETIF_LOOPBACK, NETIF_UP, NetConfig,
    NetIf, SocketAddrV4, UdpSocket,
};
use fe_ulib::prelude::*;
use fe_util::args::Command;
use fe_util::text::size::human_size;

use super::{
    broadcast_addr, format_mac, if_name, netmask, network_addr, parse_cidr, parse_mac, parse_port,
    resolve_one,
};
use crate::common;

/// Text list of interface flags.
fn flag_names(flags: u32) -> String {
    let mut parts = Vec::new();
    if flags & NETIF_UP != 0 {
        parts.push("UP");
    }
    if flags & NETIF_LOOPBACK != 0 {
        parts.push("LOOPBACK");
    }
    if flags & NETIF_LINK != 0 {
        parts.push("LOWER_UP");
    }
    if flags & NETIF_DHCP != 0 {
        parts.push("DHCP");
    }
    if flags & NETIF_LINKLOCAL != 0 {
        parts.push("LINKLOCAL");
    }
    parts.join(",")
}

/// State label for `ip`.
fn state_name(flags: u32) -> &'static str {
    if flags & NETIF_UP == 0 {
        "DOWN"
    } else if flags & NETIF_LOOPBACK != 0 {
        "UNKNOWN"
    } else if flags & NETIF_LINK != 0 {
        "UP"
    } else {
        "NO-CARRIER"
    }
}

/// Format `ip link` lines for a slice of interfaces.
fn format_links(ifaces: &[NetIf], with_stats: bool) -> Vec<String> {
    let mut out = Vec::new();
    for (idx, iface) in ifaces.iter().enumerate() {
        let name = if_name(iface);
        let speed = if iface.link_mbps > 0 {
            format!(" speed {} Mb/s", iface.link_mbps)
        } else {
            String::new()
        };
        out.push(format!(
            "{}: {}: <{}> state {}{speed}",
            idx + 1,
            name,
            flag_names(iface.flags),
            state_name(iface.flags)
        ));
        let kind = if iface.flags & NETIF_LOOPBACK != 0 {
            "link/loopback"
        } else {
            "link/ether"
        };
        out.push(format!("    {kind} {}", format_mac(iface.mac)));
        if with_stats {
            out.push(format!(
                "    RX: bytes {} ({}) packets {} errors {}",
                iface.rx_bytes,
                human_size(iface.rx_bytes),
                iface.rx_packets,
                iface.rx_errors
            ));
            out.push(format!(
                "    TX: bytes {} ({}) packets {} errors {}",
                iface.tx_bytes,
                human_size(iface.tx_bytes),
                iface.tx_packets,
                iface.tx_errors
            ));
        }
    }
    out
}

/// Format `ip addr` lines for a slice of interfaces.
fn format_addrs(ifaces: &[NetIf]) -> Vec<String> {
    let mut out = Vec::new();
    for (idx, iface) in ifaces.iter().enumerate() {
        let name = if_name(iface);
        let speed = if iface.link_mbps > 0 {
            format!(" speed {} Mb/s", iface.link_mbps)
        } else {
            String::new()
        };
        out.push(format!(
            "{}: {}: <{}> state {}{speed}",
            idx + 1,
            name,
            flag_names(iface.flags),
            state_name(iface.flags)
        ));
        let kind = if iface.flags & NETIF_LOOPBACK != 0 {
            "link/loopback"
        } else {
            "link/ether"
        };
        out.push(format!("    {kind} {}", format_mac(iface.mac)));
        let ip = Ipv4Addr::from(iface.ip);
        if !ip.is_unspecified() {
            let mut line = format!("    inet {ip}/{}", iface.prefix);
            if iface.flags & NETIF_LOOPBACK == 0
                && let Some(bcast) = broadcast_addr(ip, iface.prefix)
            {
                line.push_str(&format!(" brd {bcast}"));
            }
            let scope = if iface.flags & NETIF_LOOPBACK != 0 {
                "host"
            } else if iface.flags & NETIF_LINKLOCAL != 0 {
                "link"
            } else {
                "global"
            };
            line.push_str(&format!(" scope {scope}"));
            if iface.flags & NETIF_DHCP != 0 {
                line.push_str(" dynamic");
            }
            out.push(line);
        }
        let gw = Ipv4Addr::from(iface.gateway);
        if !gw.is_unspecified() {
            out.push(format!("    gateway {gw}"));
        }
        let dns: Vec<String> = iface
            .dns
            .iter()
            .map(|&raw| Ipv4Addr::from(raw))
            .filter(|a| !a.is_unspecified())
            .map(|a| a.to_string())
            .collect();
        if !dns.is_empty() {
            out.push(format!("    dns {}", dns.join(" ")));
        }
    }
    out
}

/// Format `ip route` lines derived from the interface list.
fn format_routes(ifaces: &[NetIf]) -> Vec<String> {
    let mut out = Vec::new();
    for iface in ifaces {
        let name = if_name(iface);
        let gw = Ipv4Addr::from(iface.gateway);
        if !gw.is_unspecified() {
            out.push(format!("default via {gw} dev {name}"));
        }
    }
    for iface in ifaces {
        let ip = Ipv4Addr::from(iface.ip);
        if ip.is_unspecified() {
            continue;
        }
        let name = if_name(iface);
        let net = network_addr(ip, iface.prefix);
        let scope = if iface.flags & NETIF_LOOPBACK != 0 {
            "host"
        } else {
            "link"
        };
        out.push(format!(
            "{net}/{} dev {name} scope {scope} src {ip}",
            iface.prefix
        ));
    }
    out
}

/// Write an interface name into the 16-byte ABI buffer.
fn set_if_name(name: &str) -> Result<[u8; 16], String> {
    let bytes = name.as_bytes();
    if bytes.len() > 16 || bytes.contains(&0) {
        return Err(format!(
            "invalid interface name '{}'",
            common::sanitize(name)
        ));
    }
    let mut buf = [0u8; 16];
    buf[..bytes.len()].copy_from_slice(bytes);
    Ok(buf)
}

/// Parse `ip addr set IP/PREFIX [dev IFACE] [via GATEWAY] [dns DNS1 [DNS2]]`.
fn parse_addr_set(args: &[String]) -> Result<NetConfig, String> {
    if args.is_empty() {
        return Err("missing address, expected IP/PREFIX".into());
    }
    let mut config = NetConfig {
        mode: 1,
        ..NetConfig::default()
    };
    let mut has_ip = false;
    let mut dns_count = 0usize;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "dev" => {
                i += 1;
                let dev = args.get(i).ok_or("dev needs an interface name")?;
                config.name = set_if_name(dev)?;
            }
            "via" | "gw" | "gateway" => {
                i += 1;
                let text = args.get(i).ok_or("via needs a gateway address")?;
                let gw: Ipv4Addr = text
                    .parse()
                    .map_err(|_| format!("invalid gateway '{}'", common::sanitize(text)))?;
                config.gateway = gw.octets();
            }
            "dns" => {
                i += 1;
                let first = args.get(i).ok_or("dns needs an address")?;
                for part in first.split(',') {
                    if dns_count >= 2 {
                        return Err("at most two DNS servers are supported".into());
                    }
                    let ip: Ipv4Addr = part
                        .parse()
                        .map_err(|_| format!("invalid DNS address '{}'", common::sanitize(part)))?;
                    config.dns[dns_count] = ip.octets();
                    dns_count += 1;
                }
                while let Some(next) = args.get(i + 1) {
                    if let Ok(ip) = next.parse::<Ipv4Addr>() {
                        if dns_count >= 2 {
                            return Err("at most two DNS servers are supported".into());
                        }
                        config.dns[dns_count] = ip.octets();
                        dns_count += 1;
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
            other if !has_ip => {
                if let Some((ip, prefix)) = parse_cidr(other) {
                    config.ip = ip.octets();
                    config.prefix = prefix;
                    has_ip = true;
                } else if i == 0 && args.get(1).is_some_and(|next| parse_cidr(next).is_some()) {
                    config.name = set_if_name(other)?;
                } else {
                    return Err(format!(
                        "invalid address '{}', expected IP/PREFIX",
                        common::sanitize(other)
                    ));
                }
            }
            other => {
                return Err(format!("unexpected argument '{}'", common::sanitize(other)));
            }
        }
        i += 1;
    }
    if !has_ip {
        return Err("missing address, expected IP/PREFIX".into());
    }
    Ok(config)
}

/// Parse `ip addr auto [dev IFACE | IFACE]`.
fn parse_addr_auto(args: &[String]) -> Result<NetConfig, String> {
    let mut config = NetConfig {
        mode: 0,
        ..NetConfig::default()
    };
    match args {
        [] => {}
        [dev] => config.name = set_if_name(dev)?,
        [kw, dev] if kw == "dev" => config.name = set_if_name(dev)?,
        _ => return Err("too many arguments for ip addr auto".into()),
    }
    Ok(config)
}

fn ip_help() {
    println!("Usage: ip [OPTION]... OBJECT [COMMAND [ARGUMENT]...]");
    println!("Show or configure network interfaces, addresses and routes.");
    println!();
    println!("Objects:");
    println!("  addr [show [IFACE]]");
    println!("  addr set IP/PREFIX [dev IFACE] [via GATEWAY] [dns DNS1 [DNS2]]");
    println!("  addr auto [dev IFACE]");
    println!("  link [show [IFACE]]");
    println!("  route [show]");
    println!();
    println!("Options:");
    println!("  -s, --stats     Show interface counters with link");
    println!("      --help      Show this help and exit");
}

fn filter_iface(ifaces: Vec<NetIf>, wanted: Option<&str>) -> Result<Vec<NetIf>, i32> {
    let Some(name) = wanted else {
        return Ok(ifaces);
    };
    let filtered: Vec<NetIf> = ifaces.into_iter().filter(|i| if_name(i) == name).collect();
    if filtered.is_empty() {
        return Err(common::fail("ip", name, "no such interface"));
    }
    Ok(filtered)
}

pub fn ip(args: &[String]) -> i32 {
    let mut stats = false;
    let mut at = 0;
    while let Some(arg) = args.get(at).map(String::as_str) {
        match arg {
            "--help" | "-h" => {
                ip_help();
                return 0;
            }
            "-s" | "--stats" | "-statistics" => stats = true,
            "-4" => {}
            "--" => {
                at += 1;
                break;
            }
            a if a.starts_with('-') => {
                return common::usage("ip", format!("unknown option '{}'", common::sanitize(a)));
            }
            _ => break,
        }
        at += 1;
    }
    let rest = &args[at..];
    let Some(object) = rest.first().map(String::as_str) else {
        ip_help();
        return 2;
    };
    let sub = &rest[1..];
    if sub.iter().any(|a| a == "--help") {
        ip_help();
        return 0;
    }
    match object {
        "a" | "addr" | "address" => match sub.first().map(String::as_str) {
            None => show_addrs(None),
            Some("show" | "list") => {
                let target = match &sub[1..] {
                    [] => None,
                    [dev] => Some(dev.as_str()),
                    [kw, dev] if kw == "dev" => Some(dev.as_str()),
                    _ => return common::usage("ip", "too many arguments for ip addr show"),
                };
                show_addrs(target)
            }
            Some("set") => match parse_addr_set(&sub[1..]) {
                Ok(cfg) => match net::configure(&cfg) {
                    Ok(()) => 0,
                    Err(e) => common::fail("ip", "addr set", e),
                },
                Err(msg) => common::usage("ip", msg),
            },
            Some("auto") => match parse_addr_auto(&sub[1..]) {
                Ok(cfg) => match net::configure(&cfg) {
                    Ok(()) => 0,
                    Err(e) => common::fail("ip", "addr auto", e),
                },
                Err(msg) => common::usage("ip", msg),
            },
            Some("dev") if sub.len() == 2 => show_addrs(Some(&sub[1])),
            Some(other) => common::usage(
                "ip",
                format!("unknown addr action '{}'", common::sanitize(other)),
            ),
        },
        "l" | "link" => {
            let target = match sub {
                [] => None,
                [action] if action == "show" || action == "list" => None,
                [action, dev] if action == "show" || action == "list" => Some(dev.as_str()),
                [action, kw, dev] if (action == "show" || action == "list") && kw == "dev" => {
                    Some(dev.as_str())
                }
                [kw, dev] if kw == "dev" => Some(dev.as_str()),
                _ => return common::usage("ip", "expected: ip link [show [IFACE]]"),
            };
            let ifaces = match net::interfaces() {
                Ok(list) => list,
                Err(e) => return common::fail("ip", "cannot list interfaces", e),
            };
            let ifaces = match filter_iface(ifaces, target) {
                Ok(list) => list,
                Err(code) => return code,
            };
            for line in format_links(&ifaces, stats) {
                println!("{line}");
            }
            0
        }
        "r" | "route" => {
            if !sub.is_empty() && !(sub.len() == 1 && (sub[0] == "show" || sub[0] == "list")) {
                return common::usage("ip", "expected: ip route [show]");
            }
            let ifaces = match net::interfaces() {
                Ok(list) => list,
                Err(e) => return common::fail("ip", "cannot list routes", e),
            };
            for line in format_routes(&ifaces) {
                println!("{line}");
            }
            0
        }
        other => common::usage(
            "ip",
            format!("unknown object '{}'", common::sanitize(other)),
        ),
    }
}

fn show_addrs(target: Option<&str>) -> i32 {
    let ifaces = match net::interfaces() {
        Ok(list) => list,
        Err(e) => return common::fail("ip", "cannot list interfaces", e),
    };
    let ifaces = match filter_iface(ifaces, target) {
        Ok(list) => list,
        Err(code) => return code,
    };
    for line in format_addrs(&ifaces) {
        println!("{line}");
    }
    0
}

/// Format read-only `ifconfig` blocks.
fn format_ifconfig(ifaces: &[NetIf]) -> Vec<String> {
    let mut out = Vec::new();
    for (idx, iface) in ifaces.iter().enumerate() {
        if idx > 0 {
            out.push(String::new());
        }
        let name = if_name(iface);
        out.push(format!("{name}: flags=<{}>", flag_names(iface.flags)));
        let ip = Ipv4Addr::from(iface.ip);
        if !ip.is_unspecified() {
            let mask = netmask(iface.prefix);
            let mut line = format!("        inet {ip}  netmask {mask}");
            if iface.flags & NETIF_LOOPBACK == 0
                && let Some(bcast) = broadcast_addr(ip, iface.prefix)
            {
                line.push_str(&format!("  broadcast {bcast}"));
            }
            out.push(line);
        }
        if iface.flags & NETIF_LOOPBACK != 0 {
            out.push("        loop  (Local Loopback)".into());
        } else {
            let mut line = format!("        ether {}", format_mac(iface.mac));
            if iface.link_mbps > 0 {
                line.push_str(&format!("  speed {} Mb/s", iface.link_mbps));
            }
            out.push(line);
        }
        let gw = Ipv4Addr::from(iface.gateway);
        if !gw.is_unspecified() {
            out.push(format!("        gateway {gw}"));
        }
        out.push(format!(
            "        RX packets {}  bytes {} ({})  errors {}",
            iface.rx_packets,
            iface.rx_bytes,
            human_size(iface.rx_bytes),
            iface.rx_errors
        ));
        out.push(format!(
            "        TX packets {}  bytes {} ({})  errors {}",
            iface.tx_packets,
            iface.tx_bytes,
            human_size(iface.tx_bytes),
            iface.tx_errors
        ));
    }
    out
}

fn select_ifconfig_interfaces(
    ifaces: Vec<NetIf>,
    wanted: Option<&str>,
    show_all: bool,
) -> Result<Vec<NetIf>, String> {
    match wanted {
        Some(name) => {
            let found: Vec<NetIf> = ifaces.into_iter().filter(|i| if_name(i) == name).collect();
            if found.is_empty() {
                Err(name.to_string())
            } else {
                Ok(found)
            }
        }
        None => {
            if show_all {
                Ok(ifaces)
            } else {
                Ok(ifaces
                    .into_iter()
                    .filter(|i| i.flags & NETIF_UP != 0)
                    .collect())
            }
        }
    }
}

pub fn ifconfig(args: &[String]) -> i32 {
    let command = Command::new("ifconfig")
        .about(
            "Show network interfaces in a read-only view. Use 'ip addr set' to change addresses.",
        )
        .flag('a', "all", "Show all interfaces including down ones")
        .positional("IFACE", "Only this interface", 0, 1);
    let m = match common::parse(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let ifaces = match net::interfaces() {
        Ok(list) => list,
        Err(e) => return common::fail("ifconfig", "cannot list interfaces", e),
    };
    let selected = match select_ifconfig_interfaces(ifaces, m.positional(0), m.flag("all")) {
        Ok(list) => list,
        Err(wanted) => return common::fail("ifconfig", &wanted, "no such interface"),
    };
    for line in format_ifconfig(&selected) {
        println!("{line}");
    }
    0
}

/// Build the 102-byte Wake-on-LAN magic packet for `mac`.
pub fn magic_packet(mac: [u8; 6]) -> [u8; 102] {
    let mut packet = [0xFFu8; 102];
    for i in 0..16 {
        let at = 6 + i * 6;
        packet[at..at + 6].copy_from_slice(&mac);
    }
    packet
}

fn wol_send_all<F>(
    macs: &[[u8; 6]],
    count: usize,
    dest_ip: Ipv4Addr,
    port: u16,
    mut send: F,
) -> (i32, Vec<String>)
where
    F: FnMut(&[u8; 102]) -> fe_ulib::io::Result<()>,
{
    let mut code = 0;
    let mut messages = Vec::new();
    for &mac in macs {
        let packet = magic_packet(mac);
        let label = format_mac(mac);
        let mut ok = true;
        for _ in 0..count {
            if let Err(e) = send(&packet) {
                code = common::fail("wol", &label, e);
                ok = false;
                break;
            }
        }
        if ok {
            messages.push(format!("Sent magic packet to {label} via {dest_ip}:{port}"));
        }
    }
    (code, messages)
}

pub fn wol(args: &[String]) -> i32 {
    let command = Command::new("wol")
        .about("Send a Wake-on-LAN magic packet to one or more hardware addresses.")
        .option(
            'b',
            "broadcast",
            "ADDR",
            "Destination address (default 255.255.255.255)",
        )
        .option('p', "port", "PORT", "UDP port (default 9)")
        .option(
            'n',
            "count",
            "N",
            "Send N packets per address (default 1, max 10)",
        )
        .positional(
            "MAC",
            "Hardware address such as aa:bb:cc:dd:ee:ff",
            1,
            usize::MAX,
        );
    let m = match common::parse(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let port = match m.value("port") {
        Some(p) => match parse_port(p) {
            Some(port) => port,
            None => return common::usage("wol", format!("invalid port '{}'", common::sanitize(p))),
        },
        None => 9,
    };
    let count = match m.parsed::<usize>("count") {
        Ok(Some(n)) if (1..=10).contains(&n) => n,
        Ok(None) => 1,
        Ok(Some(_)) => return common::usage("wol", "count must be between 1 and 10"),
        Err(e) => return common::usage("wol", e),
    };
    let dest_ip = match m.value("broadcast") {
        Some(addr) => match resolve_one(addr) {
            Ok(ip) => ip,
            Err(e) => return common::fail("wol", addr, e),
        },
        None => Ipv4Addr::BROADCAST,
    };
    let mut macs = Vec::new();
    for raw in m.positionals() {
        match parse_mac(raw) {
            Some(mac) => macs.push(mac),
            None => {
                return common::usage(
                    "wol",
                    format!("invalid hardware address '{}'", common::sanitize(raw)),
                );
            }
        }
    }
    let socket = match UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)) {
        Ok(s) => s,
        Err(e) => return common::fail("wol", "cannot open UDP socket", e),
    };
    let _ = socket.set_broadcast(true);
    let target = SocketAddrV4::new(dest_ip, port);
    let (code, messages) = wol_send_all(&macs, count, dest_ip, port, |pkt| {
        socket.send_to(pkt, target).map(|_| ())
    });
    for msg in messages {
        println!("{msg}");
    }
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_ifaces() -> Vec<NetIf> {
        let mut lo = NetIf::default();
        lo.name[..2].copy_from_slice(b"lo");
        lo.ip = [127, 0, 0, 1];
        lo.prefix = 8;
        lo.flags = NETIF_UP | NETIF_LINK | NETIF_LOOPBACK;

        let mut eth = NetIf::default();
        eth.name[..4].copy_from_slice(b"eth0");
        eth.mac = [0xdc, 0xa6, 0x32, 0x01, 0x02, 0x03];
        eth.ip = [192, 168, 1, 5];
        eth.prefix = 24;
        eth.gateway = [192, 168, 1, 1];
        eth.dns = [[1, 1, 1, 1], [8, 8, 8, 8]];
        eth.flags = NETIF_UP | NETIF_LINK | NETIF_DHCP;
        eth.link_mbps = 1000;
        eth.rx_bytes = 2048;
        eth.tx_bytes = 4096;
        eth.rx_packets = 10;
        eth.tx_packets = 20;
        vec![lo, eth]
    }

    #[test]
    fn ip_formats_addr_link_and_route() {
        let ifaces = sample_ifaces();
        let addrs = format_addrs(&ifaces).join("\n");
        assert!(addrs.contains("inet 192.168.1.5/24 brd 192.168.1.255 scope global dynamic"));
        assert!(addrs.contains("gateway 192.168.1.1"));
        assert!(addrs.contains("dns 1.1.1.1 8.8.8.8"));

        let links = format_links(&ifaces, true).join("\n");
        assert!(links.contains("dc:a6:32:01:02:03"));
        assert!(links.contains("RX: bytes 2048"));

        let routes = format_routes(&ifaces);
        assert_eq!(
            routes,
            [
                "default via 192.168.1.1 dev eth0",
                "127.0.0.0/8 dev lo scope host src 127.0.0.1",
                "192.168.1.0/24 dev eth0 scope link src 192.168.1.5",
            ]
        );
    }

    #[test]
    fn ip_addr_set_and_auto_parsing() {
        let owned = |xs: &[&str]| xs.iter().map(ToString::to_string).collect::<Vec<_>>();
        let cfg = parse_addr_set(&owned(&[
            "192.168.1.5/24",
            "via",
            "192.168.1.1",
            "dns",
            "1.1.1.1",
        ]))
        .unwrap();
        assert_eq!(cfg.mode, 1);
        assert_eq!(cfg.ip, [192, 168, 1, 5]);
        assert_eq!(cfg.prefix, 24);
        assert_eq!(cfg.gateway, [192, 168, 1, 1]);
        assert_eq!(cfg.dns[0], [1, 1, 1, 1]);

        let cfg2 = parse_addr_set(&owned(&[
            "10.0.0.2/16",
            "dev",
            "eth0",
            "dns",
            "9.9.9.9",
            "1.1.1.1",
        ]))
        .unwrap();
        assert_eq!(&cfg2.name[..4], b"eth0");
        assert_eq!(cfg2.dns, [[9, 9, 9, 9], [1, 1, 1, 1]]);

        let auto = parse_addr_auto(&owned(&["dev", "eth0"])).unwrap();
        assert_eq!(auto.mode, 0);
        assert_eq!(&auto.name[..4], b"eth0");
        assert!(parse_addr_set(&owned(&["bad"])).is_err());
        assert!(parse_addr_set(&owned(&["192.168.1.5/24", "via", "nope"])).is_err());
    }

    #[test]
    fn ifconfig_read_only_format() {
        let text = format_ifconfig(&sample_ifaces()).join("\n");
        assert!(text.contains("eth0: flags=<UP,LOWER_UP,DHCP>"));
        assert!(text.contains("inet 192.168.1.5  netmask 255.255.255.0  broadcast 192.168.1.255"));
        assert!(text.contains("ether dc:a6:32:01:02:03  speed 1000 Mb/s"));
    }

    #[test]
    fn wol_magic_packet_sends_to_local_udp() {
        let mac = [0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff];
        let pkt = magic_packet(mac);
        assert_eq!(&pkt[..6], &[0xFF; 6]);
        for i in 0..16 {
            assert_eq!(&pkt[6 + i * 6..12 + i * 6], &mac);
        }

        let listener = UdpSocket::bind("127.0.0.1:0").unwrap();
        listener
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let args: Vec<String> = [
            "-b",
            "127.0.0.1",
            "-p",
            &port.to_string(),
            "aa:bb:cc:dd:ee:ff",
        ]
        .iter()
        .map(ToString::to_string)
        .collect();
        assert_eq!(wol(&args), 0);
        let mut buf = [0u8; 256];
        let (n, _) = listener.recv_from(&mut buf).unwrap();
        assert_eq!(n, 102);
        assert_eq!(&buf[..102], &pkt);
    }
    #[test]
    fn ifconfig_all_flag_controls_down_interfaces() {
        let mut ifaces = sample_ifaces();
        let mut down = NetIf::default();
        down.name[..4].copy_from_slice(b"eth1");
        down.flags = 0;
        ifaces.push(down);

        let default_view = select_ifconfig_interfaces(ifaces.clone(), None, false).unwrap();
        assert_eq!(default_view.len(), 2);
        assert!(default_view.iter().all(|i| if_name(i) != "eth1"));

        let all_view = select_ifconfig_interfaces(ifaces.clone(), None, true).unwrap();
        assert_eq!(all_view.len(), 3);
        assert!(all_view.iter().any(|i| if_name(i) == "eth1"));

        let named_view = select_ifconfig_interfaces(ifaces, Some("eth1"), false).unwrap();
        assert_eq!(named_view.len(), 1);
        assert_eq!(if_name(&named_view[0]), "eth1");
    }

    #[test]
    fn wol_reports_later_mac_success_after_earlier_failure() {
        let macs = [
            [0x11, 0x22, 0x33, 0x44, 0x55, 0x66],
            [0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff],
        ];
        let mut calls = 0usize;
        let (code, messages) = wol_send_all(&macs, 1, Ipv4Addr::LOCALHOST, 9, |_| {
            calls += 1;
            if calls == 1 {
                Err(fe_ulib::Errno::EIO)
            } else {
                Ok(())
            }
        });
        assert_eq!(code, 1);
        assert_eq!(messages.len(), 1);
        assert_eq!(
            messages[0],
            "Sent magic packet to aa:bb:cc:dd:ee:ff via 127.0.0.1:9"
        );
    }
}
