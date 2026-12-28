//! DHCP, link local addresses, fixed addresses and link changes.

use fe_abi::Errno;
use fe_abi::net::{
    NETIF_DHCP, NETIF_LINK, NETIF_LINKLOCAL, NETIF_LOOPBACK, NETIF_UP, NetConfig, NetIf,
    SO_BROADCAST,
};
use fe_net::{Config, SocketId};
use smoltcp::wire::{DhcpMessageType, DhcpPacket, DhcpRepr, Ipv4Address};

use crate::sim::*;

fn eth0(host: &Host) -> NetIf {
    host.stack.interfaces()[1]
}

/// A small DHCP server on its own host at 10.0.0.1.
struct Server {
    host: Host,
    socket: SocketId,
    /// The address it hands out.
    offer: [u8; 4],
    router: [u8; 4],
    mask: [u8; 4],
    lease: u32,
    /// Message types received.
    seen: Vec<DhcpMessageType>,
    hostname: Vec<u8>,
}

impl Server {
    fn new(net: &mut Net) -> Server {
        let host = net.add_fixed(1);
        let socket = udp(&host, 67);
        host.stack.set_option(socket, SO_BROADCAST, 1).unwrap();
        Server {
            host,
            socket,
            offer: [10, 0, 0, 50],
            router: [10, 0, 0, 1],
            mask: [255, 255, 255, 0],
            lease: 3600,
            seen: Vec::new(),
            hostname: Vec::new(),
        }
    }

    fn serve(&mut self) {
        let mut buffer = [0; 1500];
        while let Ok(n) = self.host.stack.recv(self.socket, &mut buffer) {
            let packet = DhcpPacket::new_checked(&buffer[..n]).unwrap();
            let request = DhcpRepr::parse(&packet).unwrap();
            self.seen.push(request.message_type);
            if let Some(option) = packet.options().find(|o| o.kind == 12) {
                self.hostname = option.data.to_vec();
            }
            let message_type = match request.message_type {
                DhcpMessageType::Discover => DhcpMessageType::Offer,
                DhcpMessageType::Request => DhcpMessageType::Ack,
                _ => continue,
            };
            let server = Ipv4Address::new(10, 0, 0, 1);
            let reply = DhcpRepr {
                message_type,
                transaction_id: request.transaction_id,
                secs: 0,
                client_hardware_address: request.client_hardware_address,
                client_ip: Ipv4Address::UNSPECIFIED,
                your_ip: Ipv4Address::from(self.offer),
                server_ip: server,
                router: Some(Ipv4Address::from(self.router)),
                subnet_mask: Some(Ipv4Address::from(self.mask)),
                relay_agent_ip: Ipv4Address::UNSPECIFIED,
                broadcast: false,
                requested_ip: None,
                client_identifier: None,
                server_identifier: Some(server),
                parameter_request_list: None,
                dns_servers: Some([Ipv4Address::new(10, 0, 0, 53)].into_iter().collect()),
                max_size: None,
                lease_duration: Some(self.lease),
                renew_duration: None,
                rebind_duration: None,
                additional_options: &[],
            };
            let mut out = vec![0; reply.buffer_len()];
            reply
                .emit(&mut DhcpPacket::new_unchecked(&mut out[..]))
                .unwrap();
            let to = fe_abi::net::SockAddr::inet([255; 4], 68);
            self.host
                .stack
                .send_to(self.socket, &out, Some(&to))
                .unwrap();
        }
    }
}

fn until(net: &mut Net, server: &mut Server, limit: u64, mut done: impl FnMut() -> bool) -> bool {
    net.until(limit, || {
        server.serve();
        done()
    })
}

#[test]
fn dhcp_configures_renews_and_survives_a_link_change() {
    let mut net = Net::new(Faults::NONE);
    let mut server = Server::new(&mut net);
    server.lease = 40;
    let a = net.add_with(Config {
        hostname: String::from("ferrite-pi"),
        ..Config::default()
    });
    assert!(until(&mut net, &mut server, 5 * SECOND, || eth0(&a).flags
        & NETIF_DHCP
        != 0));
    let info = eth0(&a);
    assert_eq!(info.flags, NETIF_UP | NETIF_LINK | NETIF_DHCP);
    assert_eq!((info.ip, info.prefix), ([10, 0, 0, 50], 24));
    assert_eq!(info.gateway, [10, 0, 0, 1]);
    assert_eq!(info.dns, [[10, 0, 0, 53], [0; 4]]);
    assert_eq!(info.link_mbps, 1000);
    assert_eq!(server.hostname, b"ferrite-pi");

    // It renews before the lease runs out and keeps the address.
    server.seen.clear();
    a.stack.set_hostname("renamed").unwrap();
    until(&mut net, &mut server, 300 * SECOND, || false);
    let renewals = server
        .seen
        .iter()
        .filter(|&&m| m == DhcpMessageType::Request)
        .count();
    assert!(renewals >= 3, "{renewals} renewals");
    assert_eq!(server.hostname, b"renamed");
    assert_eq!(eth0(&a).flags & NETIF_DHCP, NETIF_DHCP);

    // The link goes away: the address stays, then DHCP starts over.
    net.wire.set_link(a.port, false);
    until(&mut net, &mut server, 2 * SECOND, || false);
    assert_eq!(eth0(&a).flags, NETIF_UP | NETIF_DHCP);
    assert_eq!(eth0(&a).ip, [10, 0, 0, 50]);
    server.offer = [10, 0, 0, 60];
    server.seen.clear();
    net.wire.set_link(a.port, true);
    assert!(until(&mut net, &mut server, 5 * SECOND, || eth0(&a).ip
        == [10, 0, 0, 60]));
    assert_eq!(server.seen.first(), Some(&DhcpMessageType::Discover));
}

#[test]
fn a_lease_that_is_not_renewed_ends_in_a_link_local_address() {
    let mut net = Net::new(Faults::NONE);
    let mut server = Server::new(&mut net);
    server.lease = 60;
    let a = net.add();
    assert!(until(&mut net, &mut server, 5 * SECOND, || eth0(&a).flags
        & NETIF_DHCP
        != 0));
    // The server stops answering.
    assert!(net.until(90 * SECOND, || eth0(&a).flags & NETIF_DHCP == 0));
    assert!(net.until(20 * SECOND, || eth0(&a).flags & NETIF_LINKLOCAL != 0));
}

#[test]
fn unusable_offers_are_ignored() {
    for (offer, mask) in [
        ([127, 0, 0, 5], [255, 255, 255, 0]),
        ([10, 0, 0, 255], [255, 255, 255, 0]),
        ([10, 0, 0, 50], [0, 0, 0, 0]),
        ([10, 0, 0, 50], [255, 0, 255, 0]),
        ([224, 0, 0, 1], [255, 255, 255, 0]),
    ] {
        let mut net = Net::new(Faults::NONE);
        let mut server = Server::new(&mut net);
        server.offer = offer;
        server.mask = mask;
        let a = net.add();
        until(&mut net, &mut server, 6 * SECOND, || false);
        assert!(!server.seen.is_empty());
        assert_eq!(eth0(&a).ip, [0; 4], "{offer:?} {mask:?}");
    }
    // A router outside the subnet is not used, the address is.
    let mut net = Net::new(Faults::NONE);
    let mut server = Server::new(&mut net);
    server.router = [192, 168, 1, 1];
    let a = net.add();
    assert!(until(&mut net, &mut server, 5 * SECOND, || eth0(&a).ip
        == [10, 0, 0, 50]));
    assert_eq!(eth0(&a).gateway, [0; 4]);
}

#[test]
fn link_local_without_a_server() {
    let mut net = Net::new(Faults::NONE);
    let a = net.add();
    net.run(7 * SECOND);
    assert_eq!(eth0(&a).ip, [0; 4]);
    let start = net.wire.now();
    assert!(net.until(12 * SECOND, || eth0(&a).flags & NETIF_LINKLOCAL != 0));
    assert!(net.wire.now() - start >= 4 * SECOND, "probed too fast");
    let first = eth0(&a);
    assert_eq!((&first.ip[..2], first.prefix), (&[169, 254][..], 16));
    assert_eq!(first.gateway, [0; 4]);

    // The same card gets the same address, unless somebody has it.
    for taken in [false, true] {
        let mut net = Net::new(Faults::NONE);
        let a = net.add();
        let b = net.add();
        let mut fixed = NetConfig {
            mode: 1,
            ip: if taken { first.ip } else { [169, 254, 7, 7] },
            prefix: 16,
            ..NetConfig::default()
        };
        fixed.name[..4].copy_from_slice(b"eth0");
        b.stack.configure(&fixed).unwrap();
        assert!(net.until(40 * SECOND, || eth0(&a).flags & NETIF_LINKLOCAL != 0));
        assert_eq!(eth0(&a).ip == first.ip, !taken);
        assert_ne!(eth0(&a).ip, fixed.ip);
    }

    // A server that appears later takes over.
    let mut server = Server::new(&mut net);
    assert!(until(&mut net, &mut server, 30 * SECOND, || eth0(&a).flags
        & NETIF_DHCP
        != 0));
    assert_eq!(eth0(&a).flags & NETIF_LINKLOCAL, 0);
    assert_eq!(eth0(&a).ip, [10, 0, 0, 50]);
}

#[test]
fn two_machines_with_link_local_addresses_talk() {
    let mut net = Net::new(Faults {
        delay_us: 300,
        ..Faults::NONE
    });
    let a = net.add();
    let b = net.add();
    assert!(net.until(30 * SECOND, || eth0(&a).ip != [0; 4]
        && eth0(&b).ip != [0; 4]));
    assert_ne!(eth0(&a).ip, eth0(&b).ip);
    let to = fe_abi::net::SockAddr::inet(eth0(&b).ip, 80);
    let (c, s) = connection(&mut net, &a, &b, to);
    a.stack.send(c, b"hi").unwrap();
    assert!(net.until(SECOND, || drain(&b, s).0 == b"hi"));
}

#[test]
fn fixed_configuration() {
    let mut net = Net::new(Faults::NONE);
    let mut server = Server::new(&mut net);
    let a = net.add();
    let good = {
        let mut c = NetConfig {
            mode: 1,
            ip: [10, 0, 0, 9],
            gateway: [10, 0, 0, 1],
            dns: [[9, 9, 9, 9], [0; 4]],
            prefix: 24,
            ..NetConfig::default()
        };
        c.name[..4].copy_from_slice(b"eth0");
        c
    };
    let invalid = [
        NetConfig { mode: 2, ..good },
        NetConfig {
            ip: [10, 0, 0, 255],
            ..good
        },
        NetConfig {
            ip: [127, 0, 0, 1],
            ..good
        },
        NetConfig { prefix: 0, ..good },
        NetConfig { prefix: 33, ..good },
        NetConfig {
            gateway: [10, 0, 1, 1],
            ..good
        },
        NetConfig {
            gateway: [10, 0, 0, 9],
            ..good
        },
    ];
    for config in invalid {
        assert_eq!(a.stack.configure(&config), Err(Errno::EINVAL), "{config:?}");
    }
    let mut wrong_name = good;
    wrong_name.name[..4].copy_from_slice(b"wlan");
    assert_eq!(a.stack.configure(&wrong_name), Err(Errno::ENODEV));

    a.stack.configure(&good).unwrap();
    let info = eth0(&a);
    assert_eq!(info.flags & (NETIF_DHCP | NETIF_LINKLOCAL), 0);
    assert_eq!((info.ip, info.gateway), ([10, 0, 0, 9], [10, 0, 0, 1]));
    assert_eq!(info.dns[0], [9, 9, 9, 9]);
    server.seen.clear();
    until(&mut net, &mut server, 20 * SECOND, || false);
    assert!(server.seen.is_empty(), "DHCP runs despite a fixed address");
    assert_eq!(eth0(&a).ip, [10, 0, 0, 9]);

    // A connection from the old address does not survive the change.
    let (c, _s) = connection(&mut net, &a, &server.host.clone(), ip(1, 80));
    let automatic = NetConfig { mode: 0, ..good };
    a.stack.configure(&automatic).unwrap();
    assert_eq!(a.stack.recv(c, &mut [0; 1]), Err(Errno::ECONNABORTED));
    a.stack.close(c).unwrap();
    assert!(until(&mut net, &mut server, 5 * SECOND, || eth0(&a).ip
        == [10, 0, 0, 50]));
    assert!(
        a.events
            .logs
            .lock()
            .unwrap()
            .iter()
            .any(|l| l == "Info net: eth0 address 10.0.0.50/24 from DHCP")
    );
}

#[test]
fn interface_list_and_statistics() {
    let (mut net, a, b) = Net::pair(Faults::NONE);
    let list = a.stack.interfaces();
    assert_eq!(list.len(), 2);
    assert_eq!(&list[0].name[..3], b"lo\0");
    assert_eq!((list[0].ip, list[0].prefix), ([127, 0, 0, 1], 8));
    assert_eq!(list[0].flags, NETIF_UP | NETIF_LINK | NETIF_LOOPBACK);
    assert_eq!(&list[1].name[..5], b"eth0\0");
    assert_eq!(list[1].mac, Port::mac_of(a.port));

    let server = udp(&a, 7);
    let wire_before = eth0(&a).tx_packets;
    let s = udp(&a, 0);
    a.stack.send_to(s, b"x", Some(&local(7))).unwrap();
    a.stack.send_to(s, b"y", Some(&ip(1, 7))).unwrap();
    net.run(SECOND);
    assert_eq!(drain(&a, server).0, b"xy");
    assert!(a.stack.interfaces()[0].rx_packets >= 2);
    assert_eq!(eth0(&a).tx_packets, wire_before, "own traffic on the wire");

    a.stack.send_to(s, b"z", Some(&ip(2, 7))).unwrap();
    net.run(SECOND);
    assert!(eth0(&a).tx_packets > wire_before);
    assert!(eth0(&b).rx_bytes > 0);
}

#[test]
fn the_stack_can_be_shared_between_threads() {
    fn check<T: Send + Sync>() {}
    check::<Stack>();
}

#[test]
fn without_a_card() {
    let events = std::sync::Arc::new(Events::default());
    let stack = std::sync::Arc::new(Stack::loopback_only(
        Config::default(),
        random_source(1),
        events.clone(),
    ));
    assert_eq!(stack.interfaces().len(), 1);
    assert!(!stack.interrupt());
    let s = stack.socket(fe_abi::net::SOCK_DGRAM).unwrap();
    assert_eq!(
        stack.send_to(s, b"x", Some(&ip(2, 7))),
        Err(Errno::ENETUNREACH)
    );
    stack.bind(s, &local(7)).unwrap();
    stack.send_to(s, b"self", Some(&local(7))).unwrap();
    let mut now = 1;
    let mut buffer = [0; 16];
    for _ in 0..10 {
        now = stack.poll(now).max(now + 1);
    }
    assert_eq!(stack.recv(s, &mut buffer), Ok(4));
}
