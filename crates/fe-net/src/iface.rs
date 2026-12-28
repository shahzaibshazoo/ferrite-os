//! Addresses of the interfaces: DHCP, the link local fallback, fixed
//! configuration, and the interface list.

use alloc::boxed::Box;
use alloc::format;
use alloc::vec::Vec;
use core::net::Ipv4Addr;

use fe_abi::net::{
    NETIF_DHCP, NETIF_LINK, NETIF_LINKLOCAL, NETIF_LOOPBACK, NETIF_UP, NetConfig, NetIf,
};
use fe_abi::{Errno, Result};
use fe_hal::{Level, LinkState, NetStats};
use smoltcp::iface::SocketHandle;
use smoltcp::socket::dhcpv4;
use smoltcp::time::Duration;
use smoltcp::wire::{DhcpOption, IpCidr};

use crate::linklocal::{Action, LinkLocal};
use crate::port::{ARP_REPLY, ARP_REQUEST, Arp};
use crate::socket::LOCALHOST;
use crate::stack::Core;

/// Without an answer from a DHCP server this long after the link came up, a
/// link local address is chosen.
const FALLBACK_AFTER: u64 = 8_000_000;
const DISCOVER_EVERY: u64 = 4_000_000;
/// Distinct host names that can be set, each is kept in memory for good.
const HOSTNAMES: usize = 16;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Source {
    Fixed,
    Dhcp,
    LinkLocal,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Address {
    pub source: Source,
    pub ip: Ipv4Addr,
    pub prefix: u8,
    pub gateway: Option<Ipv4Addr>,
    pub dns: [Ipv4Addr; 2],
}

pub(crate) struct Addressing {
    pub current: Option<Address>,
    fixed: bool,
    dhcp: Option<SocketHandle>,
    /// The server has answered since the link came up.
    answered: bool,
    /// Since when the link is up without an answer.
    waiting_since: u64,
    link_local: LinkLocal,
    pub mbps: u32,
    hostname: Option<&'static [DhcpOption<'static>]>,
    hostnames: Vec<(&'static [u8], &'static [DhcpOption<'static>])>,
}

impl Addressing {
    pub fn new(mac: [u8; 6], seed: u64) -> Addressing {
        Addressing {
            current: None,
            fixed: false,
            dhcp: None,
            answered: false,
            waiting_since: 0,
            link_local: LinkLocal::new(mac, seed),
            mbps: 0,
            hostname: None,
            hostnames: Vec::new(),
        }
    }
}

/// An address a host may have: not zero, loopback, multicast or broadcast.
fn usable(ip: Ipv4Addr) -> bool {
    ip.octets()[0] != 0 && !ip.is_loopback() && !ip.is_multicast() && ip.octets()[0] < 240
}

fn mask(prefix: u8) -> u32 {
    u32::MAX.checked_shl(32 - u32::from(prefix)).unwrap_or(0)
}

fn same_subnet(a: Ipv4Addr, b: Ipv4Addr, prefix: u8) -> bool {
    (u32::from(a) ^ u32::from(b)) & mask(prefix) == 0
}

/// The directed broadcast address of a subnet, if it has one.
fn broadcast_of(ip: Ipv4Addr, prefix: u8) -> Option<Ipv4Addr> {
    (prefix <= 30).then(|| Ipv4Addr::from(u32::from(ip) | !mask(prefix)))
}

/// Whether `ip` can be the address of a host in a subnet of this size.
fn host_address(ip: Ipv4Addr, prefix: u8) -> bool {
    if !usable(ip) || !(1..=32).contains(&prefix) {
        return false;
    }
    let host = u32::from(ip) & !mask(prefix);
    prefix > 30 || (host != 0 && host != !mask(prefix))
}

impl Core {
    pub(crate) fn start_dhcp(&mut self) {
        if !self.has_card || self.addressing.dhcp.is_some() {
            return;
        }
        let mut socket = dhcpv4::Socket::new();
        let mut retry = dhcpv4::RetryConfig::default();
        retry.discover_timeout = Duration::from_micros(DISCOVER_EVERY);
        socket.set_retry_config(retry);
        if let Some(options) = self.addressing.hostname {
            socket.set_outgoing_options(options);
        }
        // A new socket reports that it has no configuration, which is not news.
        let _ = socket.poll();
        self.addressing.dhcp = Some(self.set.add(socket));
    }

    fn stop_dhcp(&mut self) {
        if let Some(handle) = self.addressing.dhcp.take() {
            self.set.remove(handle);
        }
    }

    pub(crate) fn set_hostname(&mut self, name: &str) {
        let name = name.as_bytes();
        let options = if name.is_empty() {
            None
        } else if let Some((_, o)) = self.addressing.hostnames.iter().find(|(n, _)| *n == name) {
            Some(*o)
        } else if self.addressing.hostnames.len() < HOSTNAMES {
            // smoltcp wants the option for as long as the socket lives.
            let data: &'static [u8] = Box::leak(Box::from(name));
            let option = DhcpOption { kind: 12, data };
            let options: &'static [DhcpOption<'static>] = Box::leak(Box::new([option]));
            self.addressing.hostnames.push((data, options));
            Some(options)
        } else {
            self.log(Level::Warn, "net: too many host name changes".into());
            return;
        };
        self.addressing.hostname = options;
        if let Some(handle) = self.addressing.dhcp {
            let socket = self.set.get_mut::<dhcpv4::Socket>(handle);
            socket.set_outgoing_options(options.unwrap_or(&[]));
        }
    }

    pub(crate) fn link_changed(&mut self, link: LinkState) {
        self.addressing.mbps = if link.up { link.mbps } else { 0 };
        if link.up == self.port.tx.link_up {
            return;
        }
        self.port.tx.link_up = link.up;
        self.addressing.link_local.stop();
        if !link.up {
            self.log(Level::Info, "net: link down".into());
            return;
        }
        self.log(Level::Info, format!("net: link up, {} Mbit/s", link.mbps));
        // The address stays for now, so that connections survive a short
        // interruption. DHCP or the fallback replace it if need be.
        self.addressing.answered = false;
        self.addressing.waiting_since = self.now;
        if let Some(handle) = self.addressing.dhcp {
            let socket = self.set.get_mut::<dhcpv4::Socket>(handle);
            socket.reset();
            let _ = socket.poll();
        }
        self.announce();
    }

    /// Tell the network which hardware address our address belongs to.
    fn announce(&mut self) {
        if let Some(address) = self.addressing.current
            && address.source != Source::LinkLocal
        {
            let arp = Arp {
                operation: ARP_REQUEST,
                sender_mac: self.port.tx.mac,
                sender_ip: address.ip,
                target_mac: [0; 6],
                target_ip: address.ip,
            };
            self.port.tx.send_wire(&arp.frame([0xFF; 6]));
        }
    }

    /// Put a new address on the card, or take it away.
    fn apply(&mut self, new: Option<Address>) {
        let old = self.addressing.current;
        if old == new {
            return;
        }
        self.addressing.current = new;
        let changed = old.map(|a| (a.ip, a.prefix)) != new.map(|a| (a.ip, a.prefix));
        if changed {
            if let Some(old) = old
                && new.is_none_or(|n| n.ip != old.ip)
            {
                self.drop_address(old.ip);
            }
            self.port.tx.address = new.map(|a| a.ip);
            self.port.tx.broadcast = new.and_then(|a| broadcast_of(a.ip, a.prefix));
            // The update below empties the neighbour cache.
            self.seed_at = 0;
            self.iface.update_ip_addrs(|list| {
                list.clear();
                // The card comes first: smoltcp takes the first address for
                // destinations outside every subnet. Both fit by configuration.
                if let Some(a) = new {
                    let _ = list.push(IpCidr::new(a.ip.into(), a.prefix));
                }
                let _ = list.push(IpCidr::new(LOCALHOST.into(), 8));
            });
        }
        let routes = self.iface.routes_mut();
        routes.remove_default_ipv4_route();
        if let Some(gateway) = new.and_then(|a| a.gateway) {
            // The table has room for this one route.
            let _ = routes.add_default_ipv4_route(gateway);
        }
        match new {
            Some(a) => {
                let how = match a.source {
                    Source::Fixed => "fixed",
                    Source::Dhcp => "from DHCP",
                    Source::LinkLocal => "link local",
                };
                self.log(
                    Level::Info,
                    format!("net: eth0 address {}/{} {how}", a.ip, a.prefix),
                );
                if changed {
                    self.announce();
                }
            }
            None => self.log(Level::Info, "net: eth0 has no address".into()),
        }
        for id in self.table.ids() {
            self.check(id);
        }
    }

    fn dhcp_events(&mut self) {
        let Some(handle) = self.addressing.dhcp else {
            return;
        };
        let event = self.set.get_mut::<dhcpv4::Socket>(handle).poll();
        match event {
            None => {}
            Some(dhcpv4::Event::Deconfigured) => {
                self.addressing.answered = false;
                self.addressing.waiting_since = self.now;
                if self.addressing.current.map(|a| a.source) == Some(Source::Dhcp) {
                    self.apply(None);
                }
            }
            Some(dhcpv4::Event::Configured(config)) => {
                let ip = config.address.address();
                let prefix = config.address.prefix_len();
                if !(1..=30).contains(&prefix) || !host_address(ip, prefix) {
                    self.log(
                        Level::Warn,
                        format!("net: DHCP server offered the unusable address {ip}/{prefix}"),
                    );
                    return;
                }
                // A router outside the subnet could not be reached.
                let gateway = config
                    .router
                    .filter(|&r| r != ip && host_address(r, prefix) && same_subnet(r, ip, prefix));
                let mut dns = [Ipv4Addr::UNSPECIFIED; 2];
                for (slot, server) in dns
                    .iter_mut()
                    .zip(config.dns_servers.iter().copied().filter(|&d| usable(d)))
                {
                    *slot = server;
                }
                self.addressing.answered = true;
                self.addressing.link_local.stop();
                self.apply(Some(Address {
                    source: Source::Dhcp,
                    ip,
                    prefix,
                    gateway,
                    dns,
                }));
            }
        }
    }

    fn link_local_actions(&mut self, actions: Vec<Action>) {
        for action in actions {
            match action {
                Action::Send(arp) => self.port.tx.send_wire(&arp.frame([0xFF; 6])),
                Action::Claim(ip) => {
                    if !self.addressing.answered {
                        self.apply(Some(Address {
                            source: Source::LinkLocal,
                            ip,
                            prefix: 16,
                            gateway: None,
                            dns: [Ipv4Addr::UNSPECIFIED; 2],
                        }));
                    }
                }
                Action::Lose => {
                    if self.addressing.current.map(|a| a.source) == Some(Source::LinkLocal) {
                        self.apply(None);
                    }
                }
            }
        }
    }

    /// Somebody asks whether an address is free by asking for it without
    /// having one (RFC 5227). smoltcp ignores such questions, so ours are
    /// answered here.
    pub(crate) fn answer_probe(&mut self, arp: &Arp) {
        let Some(a) = self.addressing.current else {
            return;
        };
        if arp.operation != ARP_REQUEST
            || !arp.sender_ip.is_unspecified()
            || arp.target_ip != a.ip
            || arp.sender_mac == self.port.tx.mac
        {
            return;
        }
        let reply = Arp {
            operation: ARP_REPLY,
            sender_mac: self.port.tx.mac,
            sender_ip: a.ip,
            target_mac: arp.sender_mac,
            target_ip: arp.sender_ip,
        };
        // RFC 3927 wants everybody to hear about link local addresses.
        let to = if a.source == Source::LinkLocal {
            [0xFF; 6]
        } else {
            arp.sender_mac
        };
        self.port.tx.send_wire(&reply.frame(to));
    }

    /// An ARP message from the wire, for conflict detection.
    pub(crate) fn link_local_arp(&mut self, arp: &Arp) {
        let mut actions = Vec::new();
        self.addressing
            .link_local
            .on_arp(self.now, arp, &mut actions);
        self.link_local_actions(actions);
    }

    /// Run configuration. Returns when it wants to run again.
    pub(crate) fn configure_tick(&mut self) -> Option<u64> {
        self.dhcp_events();
        if self.addressing.fixed || !self.has_card || !self.port.tx.link_up {
            return None;
        }
        let fall_back_at = self.addressing.waiting_since.saturating_add(FALLBACK_AFTER);
        let waiting = !self.addressing.answered && !self.addressing.link_local.active();
        if waiting && self.now >= fall_back_at {
            self.addressing.link_local.start(self.now);
        }
        let mut actions = Vec::new();
        self.addressing.link_local.tick(self.now, &mut actions);
        self.link_local_actions(actions);
        let probe = self.addressing.link_local.deadline();
        let waiting = !self.addressing.answered && !self.addressing.link_local.active();
        probe.or(waiting.then_some(fall_back_at))
    }

    pub(crate) fn configure(&mut self, config: &NetConfig) -> Result<()> {
        let end = config.name.iter().position(|&b| b == 0).unwrap_or(16);
        if !self.has_card || !matches!(&config.name[..end], b"" | b"eth0") {
            return Err(Errno::ENODEV);
        }
        match config.mode {
            0 => {
                if self.addressing.fixed {
                    self.addressing.fixed = false;
                    self.apply(None);
                    self.addressing.answered = false;
                    self.addressing.waiting_since = self.now;
                    self.start_dhcp();
                }
            }
            1 => {
                let ip = Ipv4Addr::from(config.ip);
                let prefix = config.prefix;
                if !host_address(ip, prefix) {
                    return Err(Errno::EINVAL);
                }
                let gateway = Some(Ipv4Addr::from(config.gateway)).filter(|g| !g.is_unspecified());
                if let Some(g) = gateway
                    && (g == ip || !usable(g) || !same_subnet(g, ip, prefix))
                {
                    return Err(Errno::EINVAL);
                }
                let dns = config.dns.map(Ipv4Addr::from);
                if dns.iter().any(|d| !d.is_unspecified() && d.is_multicast()) {
                    return Err(Errno::EINVAL);
                }
                self.addressing.fixed = true;
                self.addressing.link_local.stop();
                self.stop_dhcp();
                self.apply(Some(Address {
                    source: Source::Fixed,
                    ip,
                    prefix,
                    gateway,
                    dns,
                }));
            }
            _ => return Err(Errno::EINVAL),
        }
        self.pending.wake = true;
        Ok(())
    }

    pub(crate) fn interfaces(&self, stats: Option<NetStats>) -> Vec<NetIf> {
        let name = |text: &[u8]| {
            let mut name = [0; 16];
            name[..text.len()].copy_from_slice(text);
            name
        };
        let lo = &self.port.tx.loopback;
        let mut list = Vec::new();
        list.push(NetIf {
            name: name(b"lo"),
            prefix: 8,
            ip: LOCALHOST.octets(),
            flags: NETIF_UP | NETIF_LINK | NETIF_LOOPBACK,
            rx_bytes: lo.bytes,
            tx_bytes: lo.bytes,
            rx_packets: lo.packets,
            tx_packets: lo.packets,
            tx_errors: lo.dropped,
            ..NetIf::default()
        });
        if let Some(stats) = stats {
            let mut eth = NetIf {
                name: name(b"eth0"),
                mac: self.port.tx.mac,
                flags: NETIF_UP,
                link_mbps: self.addressing.mbps,
                rx_bytes: stats.rx_bytes,
                tx_bytes: stats.tx_bytes,
                rx_packets: stats.rx_packets,
                tx_packets: stats.tx_packets,
                rx_errors: stats.rx_errors,
                tx_errors: stats.tx_errors.saturating_add(self.port.tx.dropped),
                ..NetIf::default()
            };
            if self.port.tx.link_up {
                eth.flags |= NETIF_LINK;
            }
            if let Some(a) = self.addressing.current {
                eth.ip = a.ip.octets();
                eth.prefix = a.prefix;
                eth.gateway = a.gateway.map_or([0; 4], |g| g.octets());
                eth.dns = a.dns.map(|d| d.octets());
                eth.flags |= match a.source {
                    Source::Fixed => 0,
                    Source::Dhcp => NETIF_DHCP,
                    Source::LinkLocal => NETIF_LINKLOCAL,
                };
            }
            list.push(eth);
        }
        list
    }

    /// Whether packets to this address go to everybody on the subnet.
    pub(crate) fn is_broadcast(&self, ip: Ipv4Addr) -> bool {
        ip.is_broadcast() || self.port.tx.broadcast == Some(ip)
    }

    /// The source address for packets to `destination`, from a socket bound to
    /// `bound`.
    pub(crate) fn source_for(&self, destination: Ipv4Addr, bound: Ipv4Addr) -> Result<Ipv4Addr> {
        if destination == LOCALHOST {
            return Ok(if bound.is_unspecified() {
                LOCALHOST
            } else {
                bound
            });
        }
        if self.port.tx.address == Some(destination) {
            return Ok(if bound.is_unspecified() {
                destination
            } else {
                bound
            });
        }
        if !self.has_card || bound.is_loopback() {
            return Err(Errno::ENETUNREACH);
        }
        if !self.port.tx.link_up {
            return Err(Errno::ENETDOWN);
        }
        let Some(a) = self.addressing.current else {
            return Err(Errno::ENETUNREACH);
        };
        let direct = destination.is_multicast()
            || destination.is_broadcast()
            || same_subnet(destination, a.ip, a.prefix);
        if !direct && a.gateway.is_none() {
            return Err(Errno::ENETUNREACH);
        }
        Ok(a.ip)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn address_checks() {
        let ip = |a, b, c, d| Ipv4Addr::new(a, b, c, d);
        assert!(host_address(ip(192, 168, 1, 2), 24));
        assert!(!host_address(ip(192, 168, 1, 0), 24));
        assert!(!host_address(ip(192, 168, 1, 255), 24));
        assert!(host_address(ip(192, 168, 0, 255), 23));
        assert!(!host_address(ip(192, 168, 1, 255), 23));
        assert!(host_address(ip(10, 0, 0, 1), 32));
        assert!(!host_address(ip(10, 0, 0, 1), 0));
        assert!(!host_address(ip(10, 0, 0, 1), 33));
        assert!(!host_address(ip(0, 0, 0, 0), 24));
        assert!(!host_address(ip(127, 0, 0, 2), 8));
        assert!(!host_address(ip(224, 0, 0, 1), 24));
        assert!(!host_address(ip(255, 255, 255, 255), 24));
        assert_eq!(broadcast_of(ip(10, 1, 2, 3), 16), Some(ip(10, 1, 255, 255)));
        assert_eq!(broadcast_of(ip(10, 1, 2, 3), 31), None);
        assert!(same_subnet(ip(10, 1, 2, 3), ip(10, 9, 9, 9), 8));
        assert!(!same_subnet(ip(10, 1, 2, 3), ip(11, 1, 2, 3), 8));
    }
}
