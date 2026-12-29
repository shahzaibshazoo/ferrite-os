//! End-to-end integration tests for `netd`.
//!
//! Covers the full `NetdCore` multi-subsystem lifecycle on `MockSystem`, real
//! loopback UDP exchanges for SNTP and mDNS (including `fe-ulib` legacy unicast
//! queries), and real local socket IPC testing client limits, credentials and
//! malformed commands.

use core::net::{Ipv4Addr, SocketAddr, SocketAddrV4};

use fe_ulib::Errno;
use fe_ulib::abi::net::{
    NETIF_DHCP, NETIF_LINK, NETIF_LOOPBACK, NETIF_UP, SOCK_STREAM, SockAddr, SocketInfo, TcpState,
};
use fe_ulib::io::{Read, Write};
use fe_ulib::net::{LocalStream, UdpSocket};
use fe_ulib::prelude::*;
use fe_ulib::thread;

use crate::config::{AddressMode, NetdConfig};
use crate::control::ControlServer;
use crate::daemon::NetdCore;
use crate::dhcp::{DHCP_SERVER_PORT, DhcpState, MessageType};
use crate::mdns::{
    DnsMessage, DnsQuestion, DnsRecord, MDNS_MULTICAST_IP, MdnsResponder, MdnsState, TYPE_A,
    TYPE_AAAA, TYPE_ANY, TYPE_NSEC, TYPE_PTR, build_test_query_a, encode_name, encode_probe,
};
use crate::sntp::{NTP_PACKET_LEN, SntpClient, unix_ns_to_ntp};
use crate::sys_if::NetSystem;
use crate::sys_if::mock::MockSystem;

const NS_PER_SEC: u64 = 1_000_000_000;

#[allow(clippy::too_many_arguments)]
fn build_dhcp_server_packet(
    xid: u32,
    mac: [u8; 6],
    msg_type: MessageType,
    yiaddr: Ipv4Addr,
    server_id: Ipv4Addr,
    lease_secs: u32,
    dns: Ipv4Addr,
    ntp: Ipv4Addr,
) -> Vec<u8> {
    let mut p = vec![0u8; 240];
    p[0] = 2; // BOOTREPLY
    p[1] = 1; // Ethernet
    p[2] = 6; // HLEN
    p[4..8].copy_from_slice(&xid.to_be_bytes());
    p[16..20].copy_from_slice(&yiaddr.octets());
    p[28..34].copy_from_slice(&mac);
    p[236..240].copy_from_slice(&[99, 130, 83, 99]);
    p.extend_from_slice(&[53, 1, msg_type as u8]);
    p.push(54);
    p.push(4);
    p.extend_from_slice(&server_id.octets());
    p.extend_from_slice(&[1, 4, 255, 255, 255, 0]);
    p.push(3);
    p.push(4);
    p.extend_from_slice(&server_id.octets());
    p.push(6);
    p.push(4);
    p.extend_from_slice(&dns.octets());
    p.push(42);
    p.push(4);
    p.extend_from_slice(&ntp.octets());
    p.push(51);
    p.push(4);
    p.extend_from_slice(&lease_secs.to_be_bytes());
    p.push(255);
    p
}

#[test]
fn end_to_end_daemon_lifecycle_dhcp_sntp_mdns_reload_and_shutdown() {
    let conf_text = r#"
hostname = ferrite-node

[network]
interface = eth0
mode = dhcp-userspace
poll_interval = 2

[ntp]
enabled = yes
servers = 192.0.2.123
initial_retry = 5
poll_interval = 3600
step_threshold_ms = 1000
max_slew_step_ms = 50

[mdns]
enabled = yes
announce_ssh = yes
announce_rfb = yes
"#;
    let (cfg, _) = NetdConfig::parse(conf_text).unwrap();
    let mut sys = MockSystem::default();
    sys.files.insert(
        String::from("/etc/ferrite.conf"),
        conf_text.as_bytes().to_vec(),
    );
    sys.files.insert(
        String::from("/etc/passwd"),
        b"root:x:0:0::/root:/bin/sh\nalice:x:1000:1000::/home/alice:/bin/sh\n".to_vec(),
    );
    sys.files.insert(
        String::from("/etc/group"),
        b"root:x:0:\nadmin:x:27:\n".to_vec(),
    );

    let mac = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];
    sys.ifaces = vec![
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
            mac,
            Ipv4Addr::UNSPECIFIED,
            0,
            Ipv4Addr::UNSPECIFIED,
            [[0; 4]; 2],
            NETIF_UP | NETIF_LINK,
        ),
    ];
    // Simulate sshd listening on port 22 and remoted running as a process.
    sys.sockets.push(SocketInfo {
        local: SockAddr::inet([0, 0, 0, 0], 22),
        remote: SockAddr::default(),
        kind: SOCK_STREAM,
        pid: 42,
        state: TcpState::Listen,
        _pad: [0; 7],
    });
    sys.procs.push(MockSystem::make_proc(43, "remoted"));

    // Start local wall clock 20 seconds slow.
    let true_t0 = 1_798_461_296_i64 * 1_000_000_000;
    sys.real_ns = true_t0 - 20_000_000_000;

    let mut daemon = NetdCore::new(sys, cfg, String::from("/etc/ferrite.conf"), false);

    // 1. Startup discovers link up and emits DHCPDISCOVER.
    let out = daemon.startup();
    assert_eq!(daemon.dhcp().state(), DhcpState::Selecting);
    assert_eq!(out.dhcp.len(), 1);
    assert_eq!(
        out.dhcp[0].0,
        SocketAddrV4::new(Ipv4Addr::BROADCAST, DHCP_SERVER_PORT)
    );
    let xid = u32::from_be_bytes(out.dhcp[0].1[4..8].try_into().unwrap());

    // 2. Complete DHCP Offer -> Request -> Ack.
    let srv_ip = Ipv4Addr::new(192, 0, 2, 1);
    let leased_ip = Ipv4Addr::new(192, 0, 2, 77);
    let dns_ip = Ipv4Addr::new(192, 0, 2, 53);
    let ntp_ip = Ipv4Addr::new(192, 0, 2, 123);

    let offer = build_dhcp_server_packet(
        xid,
        mac,
        MessageType::Offer,
        leased_ip,
        srv_ip,
        300,
        dns_ip,
        ntp_ip,
    );
    let out = daemon.handle_dhcp_packet(&offer);
    assert_eq!(daemon.dhcp().state(), DhcpState::Requesting);
    assert_eq!(out.dhcp.len(), 1);

    let ack = build_dhcp_server_packet(
        xid,
        mac,
        MessageType::Ack,
        leased_ip,
        srv_ip,
        300,
        dns_ip,
        ntp_ip,
    );
    let _ = daemon.handle_dhcp_packet(&ack);
    assert_eq!(daemon.dhcp().state(), DhcpState::Bound);
    // Interface configured and /etc/resolv.conf written atomically.
    assert_eq!(
        daemon.sys().configured.last().unwrap().ip,
        leased_ip.octets()
    );
    assert_eq!(
        daemon.sys().read_to_string("/etc/resolv.conf").unwrap(),
        "# Generated by netd\nnameserver 192.0.2.53\n"
    );

    // Reflect kernel applying the IP to eth0.
    daemon.sys_mut().ifaces[1].ip = leased_ip.octets();
    daemon.sys_mut().ifaces[1].prefix = 24;
    daemon.sys_mut().ifaces[1].flags = NETIF_UP | NETIF_LINK | NETIF_DHCP;

    // 3. Drive mDNS probes -> Running and SNTP sync.
    for _ in 0..8 {
        daemon.sys_mut().advance_ns(300_000_000);
        let out = daemon.tick();
        if !out.sntp.is_empty() {
            daemon.sys_mut().advance_ns(10_000_000);
            for send in out.sntp {
                let nonce = u64::from_be_bytes(send.payload[40..48].try_into().unwrap());
                let mut pkt = [0u8; NTP_PACKET_LEN];
                pkt[0] = (4 << 3) | 4;
                pkt[1] = 2;
                pkt[12..16].copy_from_slice(b"GPS\0");
                pkt[24..32].copy_from_slice(&nonce.to_be_bytes());
                let srv_t = (daemon.sys().real_ns as i128) + 20_000_000_000;
                pkt[32..40].copy_from_slice(&unix_ns_to_ntp(srv_t).to_be_bytes());
                pkt[40..48].copy_from_slice(&unix_ns_to_ntp(srv_t + 1_000_000).to_be_bytes());
                daemon.handle_sntp_packet(send.dest, &pkt);
            }
        }
    }
    // Wait out 2s poll + 1s announce so both SNTP and mDNS finish.
    daemon.sys_mut().advance_secs(5);
    let out = daemon.tick();
    for send in out.sntp {
        daemon.sys_mut().advance_ns(10_000_000);
        let nonce = u64::from_be_bytes(send.payload[40..48].try_into().unwrap());
        let mut pkt = [0u8; NTP_PACKET_LEN];
        pkt[0] = (4 << 3) | 4;
        pkt[1] = 2;
        pkt[12..16].copy_from_slice(b"GPS\0");
        pkt[24..32].copy_from_slice(&nonce.to_be_bytes());
        let srv_t = (daemon.sys().real_ns as i128) + 20_000_000_000;
        pkt[32..40].copy_from_slice(&unix_ns_to_ntp(srv_t).to_be_bytes());
        pkt[40..48].copy_from_slice(&unix_ns_to_ntp(srv_t + 1_000_000).to_be_bytes());
        daemon.handle_sntp_packet(send.dest, &pkt);
    }

    assert!(daemon.sntp().status().synced);
    assert_eq!(daemon.mdns().state(), MdnsState::Running);
    assert!(daemon.mdns().status().services.ssh);
    assert!(daemon.mdns().status().services.rfb);

    // 4. Control IPC credential checks: unprivileged user can read status, cannot mutate.
    let (reply, _) = daemon.handle_control_command(1000, "status\n");
    assert!(reply.contains("ntp_synced yes\n"));
    assert!(reply.contains("mdns_fqdn ferrite-node.local\n"));
    assert!(reply.ends_with("ok\n"));

    let (denied, _) = daemon.handle_control_command(1000, "reload\n");
    assert_eq!(denied, "error permission denied\n");
    let (denied_static, _) =
        daemon.handle_control_command(1000, "set-static eth0 198.51.100.10/24\n");
    assert_eq!(denied_static, "error permission denied\n");

    // Root can switch to static config and reload.
    let (ok_static, out_static) = daemon.handle_control_command(
        0,
        "set-static eth0 198.51.100.10/24 via 198.51.100.1 dns 198.51.100.53\n",
    );
    assert_eq!(ok_static, "ok\n");
    assert_eq!(daemon.config().network.mode, AddressMode::Static);
    assert!(!out_static.mdns.is_empty()); // Goodbye sent for old address.
    assert_eq!(
        daemon.sys().read_to_string("/etc/resolv.conf").unwrap(),
        "# Generated by netd\nnameserver 198.51.100.53\n"
    );

    // 5. Graceful shutdown emits mDNS goodbye and persists clock.
    daemon.sys_mut().advance_secs(2);
    let _ = daemon.tick();
    let bye = daemon.shutdown();
    assert!(!bye.mdns.is_empty());
    let bye_msg = DnsMessage::parse(&bye.mdns[0].payload).unwrap();
    assert_eq!(bye_msg.answers[0].ttl, 0);
    assert!(daemon.sys().files.contains_key("/var/lib/clock"));
}

#[test]
fn real_local_control_socket_enforces_client_limit_and_serves_commands() {
    let sock_name = format!("netd-test-{}", fe_ulib::process::id());
    let mut cfg = NetdConfig::default();
    cfg.control.socket_name = sock_name.clone();
    cfg.control.max_clients = 2;
    cfg.control.idle_timeout_secs = 2;

    let mut srv = ControlServer::bind(&cfg.control).unwrap();

    // Connect 2 idle clients up to limit, plus a 3rd client waiting in the listen backlog.
    let mut c1 = LocalStream::connect(&sock_name).unwrap();
    let c2 = LocalStream::connect(&sock_name).unwrap();
    let mut c3 = LocalStream::connect(&sock_name).unwrap();

    srv.accept(10 * NS_PER_SEC, |_| true);
    srv.service_clients(10 * NS_PER_SEC, |_uid, line| {
        if line.trim() == "ping" {
            String::from("pong\nok\n")
        } else {
            String::from("error bad\n")
        }
    });
    assert_eq!(srv.client_count(), 2);
    // At capacity, accept() is skipped so listener does not busy-spin.
    let mut fds = Vec::new();
    srv.register_pollfds(&mut fds);
    assert_eq!(fds.len(), 2);

    let mut buf = [0u8; 128];
    // Client 1 sends `ping\n` and gets `pong\nok\n`, freeing a slot.
    c1.write_all(b"ping\n").unwrap();
    srv.accept(10 * NS_PER_SEC + 100_000, |_| true);
    srv.service_clients(10 * NS_PER_SEC + 100_000, |_uid, line| {
        if line.trim() == "ping" {
            String::from("pong\nok\n")
        } else {
            String::from("error bad\n")
        }
    });
    c1.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    let n = c1.read(&mut buf).unwrap();
    assert_eq!(&buf[..n], b"pong\nok\n");
    assert_eq!(srv.client_count(), 1);

    // Once a slot frees, c3 is accepted and served cleanly.
    c3.write_all(b"ping\n").unwrap();
    srv.accept(10 * NS_PER_SEC + 200_000, |_| true);
    srv.service_clients(10 * NS_PER_SEC + 200_000, |_uid, line| {
        if line.trim() == "ping" {
            String::from("pong\nok\n")
        } else {
            String::from("error bad\n")
        }
    });
    c3.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    let n = c3.read(&mut buf).unwrap();
    assert_eq!(&buf[..n], b"pong\nok\n");

    // Client 2 sits idle past timeout and is evicted cleanly.
    srv.service(13 * NS_PER_SEC, |_uid, _line| String::from("ok\n"));
    assert_eq!(srv.client_count(), 0);
    drop(c2);
}

#[test]
fn real_loopback_udp_mdns_answers_legacy_unicast_client() {
    let server = UdpSocket::bind("127.0.0.1:0").unwrap();
    let SocketAddr::V4(srv_addr) = server.local_addr().unwrap() else {
        panic!("expected IPv4");
    };
    server
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();

    let mut cfg = NetdConfig::default().mdns;
    cfg.port = srv_addr.port();
    let mut responder = MdnsResponder::new(cfg, "loopback-pi");
    responder.set_address(Some(Ipv4Addr::new(192, 0, 2, 88)), 0);
    let mut now = 0u64;
    for _ in 0..8 {
        let _ = responder.tick(now);
        if responder.state() == MdnsState::Running {
            break;
        }
        now = responder.next_deadline_ns().unwrap();
    }
    assert_eq!(responder.state(), MdnsState::Running);

    let srv_thread = thread::spawn(move || {
        let mut buf = [0u8; 1500];
        let (n, SocketAddr::V4(from)) = server.recv_from(&mut buf).unwrap() else {
            panic!("expected IPv4 peer");
        };
        let replies = responder.handle_packet(from, &buf[..n], now);
        assert_eq!(replies.len(), 1);
        server
            .send_to(&replies[0].payload, replies[0].dest)
            .unwrap();
    });

    let client = UdpSocket::bind("127.0.0.1:0").unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let wire = encode_name("loopback-pi.local").unwrap();
    let q = build_test_query_a(0x7788, &wire);
    client.send_to(&q, srv_addr).unwrap();

    let mut rbuf = [0u8; 1500];
    let (rn, _) = client.recv_from(&mut rbuf).unwrap();
    let parsed = DnsMessage::parse(&rbuf[..rn]).unwrap();
    assert!(parsed.is_response);
    assert_eq!(parsed.id, 0x7788);
    assert_eq!(parsed.answers.len(), 1);
    assert_eq!(parsed.answers[0].rtype, TYPE_A);
    assert_eq!(parsed.answers[0].rdata, [192, 0, 2, 88]);
    assert_ne!(MDNS_MULTICAST_IP, Ipv4Addr::UNSPECIFIED);
    assert_eq!(TYPE_PTR, 12);

    srv_thread.join().unwrap();
}

#[test]
fn reload_preserves_state_on_invalid_config_and_applies_valid_reload() {
    let initial_conf = "\
hostname = stable-pi

[network]
mode = static
interface = eth0
address = 192.0.2.20/24
gateway = 192.0.2.1
dns = 192.0.2.53

[ntp]
enabled = false

[mdns]
enabled = true
";
    let (cfg, _) = NetdConfig::parse(initial_conf).unwrap();
    let mut sys = MockSystem::default();
    sys.write_atomic("/etc/ferrite.conf", initial_conf.as_bytes())
        .unwrap();
    sys.ifaces = vec![MockSystem::make_iface(
        "eth0",
        [0x02, 0xAA, 0xBB, 0xCC, 0xDD, 0x01],
        Ipv4Addr::new(192, 0, 2, 20),
        24,
        Ipv4Addr::new(192, 0, 2, 1),
        [[192, 0, 2, 53], [0; 4]],
        NETIF_UP | NETIF_LINK,
    )];

    let mut daemon = NetdCore::new(sys, cfg, String::from("/etc/ferrite.conf"), false);
    let _ = daemon.startup();
    assert_eq!(
        daemon.ifaces().effective_dns(),
        &[Ipv4Addr::new(192, 0, 2, 53)]
    );

    // Overwrite /etc/ferrite.conf with invalid static CIDR -> reload must fail and keep old config.
    daemon
        .sys_mut()
        .write_atomic(
            "/etc/ferrite.conf",
            b"[network]\nmode = static\naddress = 999.0.0.1/24\n",
        )
        .unwrap();
    let (reply, _) = daemon.handle_control_command(0, "reload\n");
    assert!(reply.starts_with("error invalid config:"));
    assert_eq!(daemon.config().hostname.as_deref(), Some("stable-pi"));
    assert_eq!(
        daemon.ifaces().effective_dns(),
        &[Ipv4Addr::new(192, 0, 2, 53)]
    );

    // Now write a valid updated config with new hostname and DNS.
    let updated_conf = "\
hostname = updated-pi

[network]
mode = static
interface = eth0
address = 198.51.100.20/24
gateway = 198.51.100.1
dns = 198.51.100.53, 203.0.113.53

[ntp]
enabled = false

[mdns]
enabled = true
";
    daemon
        .sys_mut()
        .write_atomic("/etc/ferrite.conf", updated_conf.as_bytes())
        .unwrap();
    let (reply, _) = daemon.handle_control_command(0, "reload\n");
    assert_eq!(reply, "ok\n");
    assert_eq!(daemon.config().hostname.as_deref(), Some("updated-pi"));
    assert_eq!(
        daemon.sys().read_to_string("/etc/resolv.conf").unwrap(),
        "# Generated by netd\nnameserver 198.51.100.53\nnameserver 203.0.113.53\n"
    );
    let (status, _) = daemon.handle_control_command(1000, "status\n");
    assert!(status.contains("hostname updated-pi\n"));
}

#[test]
fn live_hostname_change_and_link_flap_recover_dhcp_and_mdns() {
    let conf = "\
hostname = pi-one

[network]
mode = dhcp-userspace
interface = eth0
poll_interval_secs = 1

[ntp]
enabled = false

[mdns]
enabled = true
";
    let (cfg, _) = NetdConfig::parse(conf).unwrap();
    let mac = [0x02, 0x33, 0x44, 0x55, 0x66, 0x77];
    let sys = MockSystem {
        ifaces: vec![MockSystem::make_iface(
            "eth0",
            mac,
            Ipv4Addr::UNSPECIFIED,
            0,
            Ipv4Addr::UNSPECIFIED,
            [[0; 4]; 2],
            NETIF_UP | NETIF_LINK,
        )],
        ..Default::default()
    };

    let mut daemon = NetdCore::new(sys, cfg, String::from("/etc/ferrite.conf"), false);
    let out = daemon.startup();
    let xid = u32::from_be_bytes(out.dhcp[0].1[4..8].try_into().unwrap());
    let srv = Ipv4Addr::new(192, 0, 2, 1);
    let ip1 = Ipv4Addr::new(192, 0, 2, 60);
    let dns = Ipv4Addr::new(192, 0, 2, 53);
    let offer = build_dhcp_server_packet(xid, mac, MessageType::Offer, ip1, srv, 120, dns, srv);
    let _ = daemon.handle_dhcp_packet(&offer);
    let ack = build_dhcp_server_packet(xid, mac, MessageType::Ack, ip1, srv, 120, dns, srv);
    let _ = daemon.handle_dhcp_packet(&ack);
    assert_eq!(daemon.dhcp().state(), DhcpState::Bound);

    daemon.sys_mut().ifaces[0].ip = ip1.octets();
    daemon.sys_mut().ifaces[0].prefix = 24;
    for _ in 0..8 {
        daemon.sys_mut().advance_ns(300_000_000);
        let _ = daemon.tick();
    }
    daemon.sys_mut().advance_secs(2);
    let _ = daemon.tick();
    assert_eq!(daemon.mdns().state(), MdnsState::Running);
    assert_eq!(daemon.mdns().fqdn(), "pi-one.local");

    // External hostname change (e.g. `hostname pi-two`) triggers goodbye + re-probe.
    daemon.sys_mut().set_hostname("pi-two").unwrap();
    daemon.sys_mut().advance_secs(2);
    let out = daemon.tick();
    assert!(!out.mdns.is_empty());
    assert_eq!(daemon.mdns().fqdn(), "pi-two.local");

    // Link goes down -> DHCP lease cleared and mDNS returns to Idle with goodbye.
    daemon.sys_mut().ifaces[0].flags = NETIF_UP;
    daemon.sys_mut().ifaces[0].ip = [0; 4];
    daemon.sys_mut().advance_secs(2);
    let _ = daemon.tick();
    assert_eq!(daemon.dhcp().state(), DhcpState::LinkDown);
    assert_eq!(daemon.mdns().state(), MdnsState::Idle);

    // Link comes back up -> DHCP restarts DISCOVER automatically.
    daemon.sys_mut().ifaces[0].flags = NETIF_UP | NETIF_LINK;
    daemon.sys_mut().advance_secs(2);
    let out = daemon.tick();
    assert_eq!(daemon.dhcp().state(), DhcpState::Selecting);
    assert!(!out.dhcp.is_empty());
}

#[test]
fn admin_group_credentials_and_control_commands_enforced() {
    let mut sys = MockSystem::default();
    sys.write_atomic(
        "/etc/passwd",
        b"root:x:0:0:root:/root:/bin/sh\nalice:x:1001:1001:Alice:/home/alice:/bin/sh\nbob:x:1002:1002:Bob:/home/bob:/bin/sh\n",
    )
    .unwrap();
    sys.write_atomic(
        "/etc/group",
        b"root:x:0:\nadmin:x:27:alice\nusers:x:100:bob\n",
    )
    .unwrap();
    sys.ifaces = vec![MockSystem::make_iface(
        "eth0",
        [0x02, 0x01, 0x02, 0x03, 0x04, 0x05],
        Ipv4Addr::new(192, 0, 2, 15),
        24,
        Ipv4Addr::new(192, 0, 2, 1),
        [[192, 0, 2, 53], [0; 4]],
        NETIF_UP | NETIF_LINK | NETIF_DHCP,
    )];

    let mut daemon = NetdCore::new(
        sys,
        NetdConfig::default(),
        String::from("/etc/ferrite.conf"),
        false,
    );
    let _ = daemon.startup();

    // Non-admin bob (1002) can read all diagnostic commands, denied mutations.
    for cmd in ["ping\n", "status\n", "interfaces\n", "time\n", "mdns\n"] {
        let (reply, _) = daemon.handle_control_command(1002, cmd);
        assert!(
            reply.ends_with("ok\n"),
            "expected ok for {cmd}, got {reply}"
        );
    }
    for cmd in [
        "reload\n",
        "sync-now\n",
        "set-hostname bobbox\n",
        "set-auto eth0\n",
    ] {
        let (reply, _) = daemon.handle_control_command(1002, cmd);
        assert_eq!(reply, "error permission denied\n");
    }

    // Admin group member alice (1001) can run write commands.
    let (r, _) = daemon.handle_control_command(1001, "set-hostname alice-pi\n");
    assert_eq!(r, "ok\n");
    assert_eq!(daemon.sys().hostname().unwrap(), "alice-pi");

    let (r, _) = daemon.handle_control_command(1001, "set-auto eth0\n");
    assert_eq!(r, "ok\n");

    let (r, _) = daemon.handle_control_command(1001, "sync-now\n");
    assert_eq!(r, "ok\n");

    // Malformed / oversized / unknown commands return clean error without panicking.
    let (r, _) = daemon.handle_control_command(0, "no-such-cmd\n");
    assert!(r.starts_with("error "));
    let huge = format!("{}\n", "a".repeat(600));
    let (r, _) = daemon.handle_control_command(0, &huge);
    assert!(r.starts_with("error "));
}

#[test]
fn real_loopback_udp_sntp_exchange() {
    let srv = UdpSocket::bind("127.0.0.1:0").unwrap();
    let SocketAddr::V4(srv_addr) = srv.local_addr().unwrap() else {
        panic!("expected IPv4");
    };
    srv.set_read_timeout(Some(Duration::from_secs(2))).unwrap();

    let true_wall_ns = 1_798_461_296_i64 * 1_000_000_000;
    let srv_thread = thread::spawn(move || {
        let mut req = [0u8; 64];
        let (n, peer) = srv.recv_from(&mut req).unwrap();
        assert_eq!(n, NTP_PACKET_LEN);
        let nonce = u64::from_be_bytes(req[40..48].try_into().unwrap());
        let mut resp = [0u8; NTP_PACKET_LEN];
        resp[0] = (4 << 3) | 4; // VN=4, Mode=4 (server)
        resp[1] = 2; // Stratum 2
        resp[12..16].copy_from_slice(b"GPS\0");
        resp[24..32].copy_from_slice(&nonce.to_be_bytes());
        resp[32..40].copy_from_slice(&unix_ns_to_ntp(i128::from(true_wall_ns)).to_be_bytes());
        resp[40..48]
            .copy_from_slice(&unix_ns_to_ntp(i128::from(true_wall_ns) + 500_000).to_be_bytes());
        srv.send_to(&resp, peer).unwrap();
    });

    let cli_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    cli_sock
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();

    let mut ntp_cfg = NetdConfig::default().ntp;
    ntp_cfg.servers = vec![String::from("127.0.0.1")];
    ntp_cfg.port = srv_addr.port();

    // Local wall clock starts 12 seconds slow.
    let mut sys = MockSystem {
        real_ns: true_wall_ns - 12_000_000_000,
        ..Default::default()
    };
    let mut sntp = SntpClient::new(ntp_cfg, sys.monotonic_ns());
    let (sends, _) = sntp.tick(&mut sys, true);
    assert_eq!(sends.len(), 1);
    assert_eq!(sends[0].dest, srv_addr);

    cli_sock.send_to(&sends[0].payload, sends[0].dest).unwrap();
    let mut rbuf = [0u8; 64];
    let (rn, SocketAddr::V4(from)) = cli_sock.recv_from(&mut rbuf).unwrap() else {
        panic!("expected IPv4");
    };
    sys.advance_ns(4_000_000);
    let _ = sntp.handle_reply(from, &rbuf[..rn], &mut sys);
    // Finish round after wait window.
    sys.advance_secs(3);
    let _ = sntp.tick(&mut sys, true);

    assert!(sntp.status().synced);
    assert!((sntp.status().last_offset_ms - 12_000).abs() <= 20);
    assert!((sys.real_ns - (true_wall_ns + 3_004_000_000)).abs() <= 20_000_000);

    srv_thread.join().unwrap();
}

#[test]
fn mdns_known_answer_suppression_aaaa_nsec_and_probe_tiebreak() {
    let cfg = NetdConfig::default().mdns;
    let our_ip = Ipv4Addr::new(192, 0, 2, 50);
    let mut responder = MdnsResponder::new(cfg.clone(), "node");
    responder.set_address(Some(our_ip), 0);

    // Simultaneous probe tie-break while Probing:
    // 1. Peer with lexicographically smaller IP (192.0.2.10 < 192.0.2.50) loses; we keep "node".
    let host_wire = encode_name("node.local").unwrap();
    let losing_probe = encode_probe(
        &[DnsQuestion {
            name: host_wire.clone(),
            qtype: TYPE_ANY,
            qclass: 1,
            unicast_response: true,
        }],
        &[DnsRecord {
            name: host_wire.clone(),
            rtype: TYPE_A,
            rclass: 1,
            cache_flush: false,
            ttl: 120,
            rdata: vec![192, 0, 2, 10],
        }],
    );
    let peer = SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 10), cfg.port);
    let _ = responder.handle_packet(peer, &losing_probe, 100);
    assert_eq!(responder.fqdn(), "node.local");

    // 2. Peer with lexicographically larger IP (192.0.2.99 > 192.0.2.50) wins; we rename to node-2.
    let winning_probe = encode_probe(
        &[DnsQuestion {
            name: host_wire.clone(),
            qtype: TYPE_ANY,
            qclass: 1,
            unicast_response: true,
        }],
        &[DnsRecord {
            name: host_wire,
            rtype: TYPE_A,
            rclass: 1,
            cache_flush: false,
            ttl: 120,
            rdata: vec![192, 0, 2, 99],
        }],
    );
    let _ = responder.handle_packet(peer, &winning_probe, 200);
    assert_eq!(responder.fqdn(), "node-2.local");

    // Advance into Running state.
    let mut now = 200u64;
    for _ in 0..8 {
        let _ = responder.tick(now);
        if responder.state() == MdnsState::Running {
            break;
        }
        now = responder.next_deadline_ns().unwrap();
    }
    assert_eq!(responder.state(), MdnsState::Running);

    let wire2 = encode_name("node-2.local").unwrap();

    // 3. AAAA query gets a negative NSEC response (no AAAA stall for dual-stack clients).
    let mut q_aaaa = Vec::new();
    q_aaaa.extend_from_slice(&[0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    q_aaaa.extend_from_slice(&wire2);
    q_aaaa.extend_from_slice(&TYPE_AAAA.to_be_bytes());
    q_aaaa.extend_from_slice(&1u16.to_be_bytes());
    let replies = responder.handle_packet(peer, &q_aaaa, now);
    assert_eq!(replies.len(), 1);
    let parsed = DnsMessage::parse(&replies[0].payload).unwrap();
    assert_eq!(parsed.answers.len(), 1);
    assert_eq!(parsed.answers[0].rtype, TYPE_NSEC);

    // 4. Known-Answer Suppression (RFC 6762 section 7.1):
    // Multicast A query already carrying fresh A record (TTL = 100 >= 120/2) is suppressed.
    let mut q_ka_fresh = Vec::new();
    q_ka_fresh.extend_from_slice(&[0, 0, 0, 0, 0, 1, 0, 1, 0, 0, 0, 0]);
    q_ka_fresh.extend_from_slice(&wire2);
    q_ka_fresh.extend_from_slice(&TYPE_A.to_be_bytes());
    q_ka_fresh.extend_from_slice(&1u16.to_be_bytes());
    // Known answer with TTL = 100
    q_ka_fresh.extend_from_slice(&wire2);
    q_ka_fresh.extend_from_slice(&TYPE_A.to_be_bytes());
    q_ka_fresh.extend_from_slice(&1u16.to_be_bytes());
    q_ka_fresh.extend_from_slice(&100u32.to_be_bytes());
    q_ka_fresh.extend_from_slice(&4u16.to_be_bytes());
    q_ka_fresh.extend_from_slice(&our_ip.octets());
    assert!(responder.handle_packet(peer, &q_ka_fresh, now).is_empty());

    // Known answer with stale TTL = 30 (< 120/2) still triggers a multicast answer.
    let mut q_ka_stale = q_ka_fresh.clone();
    let ttl_pos = q_ka_stale.len() - 10;
    q_ka_stale[ttl_pos..ttl_pos + 4].copy_from_slice(&30u32.to_be_bytes());
    let replies = responder.handle_packet(peer, &q_ka_stale, now);
    assert_eq!(replies.len(), 1);
    let parsed = DnsMessage::parse(&replies[0].payload).unwrap();
    assert_eq!(parsed.answers[0].rtype, TYPE_A);
    assert_eq!(parsed.answers[0].rdata, our_ip.octets());
}

#[test]
fn clear_lease_clears_dhcp_ntp_servers_and_deconfigures_kernel_ip() {
    let mut cfg = NetdConfig::default();
    cfg.network.mode = AddressMode::DhcpUserspace;
    cfg.ntp.servers.clear(); // rely solely on DHCP option 42 NTP servers

    let mut sys = MockSystem::default();
    let mac = [0x02, 0xFE, 0x00, 0x01, 0x02, 0x10];
    sys.ifaces.push(MockSystem::make_iface(
        "eth0",
        mac,
        Ipv4Addr::UNSPECIFIED,
        0,
        Ipv4Addr::UNSPECIFIED,
        [[0; 4]; 2],
        NETIF_UP | NETIF_LINK,
    ));

    let mut daemon = NetdCore::new(sys, cfg, String::from("/etc/ferrite.conf"), false);
    let out = daemon.startup();
    assert_eq!(out.dhcp.len(), 1);
    let xid = u32::from_be_bytes(out.dhcp[0].1[4..8].try_into().unwrap());
    let lease_ip = Ipv4Addr::new(192, 0, 2, 60);
    let dhcp_srv = Ipv4Addr::new(192, 0, 2, 1);
    let dhcp_ntp = Ipv4Addr::new(192, 0, 2, 123);

    let offer = build_dhcp_server_packet(
        xid,
        mac,
        MessageType::Offer,
        lease_ip,
        dhcp_srv,
        120,
        dhcp_srv,
        dhcp_ntp,
    );
    let _ = daemon.handle_dhcp_packet(&offer);
    let ack = build_dhcp_server_packet(
        xid,
        mac,
        MessageType::Ack,
        lease_ip,
        dhcp_srv,
        120,
        dhcp_srv,
        dhcp_ntp,
    );
    let _ = daemon.handle_dhcp_packet(&ack);

    // Update mock kernel interface to reflect applied lease IP.
    daemon.sys_mut().ifaces[0].ip = lease_ip.octets();
    daemon.sys_mut().ifaces[0].prefix = 24;
    daemon.sys_mut().advance_secs(2);
    let _ = daemon.tick();
    let (_, sync_active) = daemon.handle_control_command(0, "sync-now\n");
    assert!(
        sync_active.sntp.iter().any(|s| *s.dest.ip() == dhcp_ntp),
        "DHCP option 42 NTP server should be queried while lease is active"
    );

    let cfg_count_before = daemon.sys().configured.len();
    // Simulate link down -> ClearLease.
    daemon.sys_mut().ifaces[0].flags = NETIF_UP;
    daemon.sys_mut().advance_secs(3);
    let _ = daemon.tick();

    // Kernel must have received an auto/clear NetConfig (mode == 0) to drop the stale fixed IP.
    assert!(
        daemon.sys().configured.len() > cfg_count_before
            && daemon.sys().configured.last().unwrap().mode == 0,
        "ClearLease must deconfigure stale kernel IPv4 address via mode=0 NetConfig"
    );

    // Bring link back up with a non-DHCP address and verify stale DHCP NTP server is NOT queried.
    daemon.sys_mut().ifaces[0].flags = NETIF_UP | NETIF_LINK;
    daemon.sys_mut().ifaces[0].ip = [192, 0, 2, 70];
    daemon.sys_mut().advance_secs(3);
    let _ = daemon.tick();
    let (_, sync_out) = daemon.handle_control_command(0, "sync-now\n");
    assert!(
        sync_out.sntp.is_empty(),
        "ClearLease must clear DHCP-learned NTP servers from SNTP client"
    );
}

#[test]
fn reload_handles_dhcp_mode_transitions_and_set_static_mirrors_config_and_gates_mdns() {
    let mut cfg = NetdConfig::default();
    cfg.network.mode = AddressMode::Auto;
    cfg.ntp.enabled = false;

    let mut sys = MockSystem::default();
    let mac = [0x02, 0xFE, 0x00, 0x01, 0x02, 0x20];
    sys.ifaces.push(MockSystem::make_iface(
        "eth0",
        mac,
        Ipv4Addr::new(192, 0, 2, 30),
        24,
        Ipv4Addr::new(192, 0, 2, 1),
        [[192, 0, 2, 1], [0; 4]],
        NETIF_UP | NETIF_LINK,
    ));
    sys.ifaces.push(MockSystem::make_iface(
        "eth1",
        [0x02, 0xFE, 0x00, 0x01, 0x02, 0x21],
        Ipv4Addr::new(198, 51, 100, 2),
        24,
        Ipv4Addr::UNSPECIFIED,
        [[0; 4]; 2],
        NETIF_UP | NETIF_LINK,
    ));

    let mut daemon = NetdCore::new(sys, cfg, String::from("/etc/ferrite.conf"), false);
    let _ = daemon.startup();

    // 1. SetStatic on non-primary interface `eth1` must NOT overwrite mDNS primary IP!
    let (reply, _) = daemon.handle_control_command(0, "set-static eth1 198.51.100.5/24\n");
    assert!(reply.ends_with("ok\n"), "unexpected reply: {reply}");
    let (mdns_before, _) = daemon.handle_control_command(0, "mdns\n");
    assert!(
        mdns_before.contains("ip 192.0.2.30"),
        "set-static on non-primary iface must not clobber mDNS IP: {mdns_before}"
    );

    // 2. SetStatic on primary `eth0` mirrors settings into config.network and updates mDNS IP.
    let (reply, _) = daemon.handle_control_command(
        0,
        "set-static eth0 192.0.2.88/24 via 192.0.2.1 dns 1.1.1.1\n",
    );
    assert!(reply.ends_with("ok\n"));
    assert_eq!(daemon.config().network.mode, AddressMode::Static);
    assert_eq!(
        daemon
            .config()
            .network
            .static_cfg
            .as_ref()
            .map(|s| (s.ip, s.prefix)),
        Some((Ipv4Addr::new(192, 0, 2, 88), 24))
    );
    assert_eq!(daemon.config().network.dns, vec![Ipv4Addr::new(1, 1, 1, 1)]);
    let (mdns_after, _) = daemon.handle_control_command(0, "mdns\n");
    assert!(mdns_after.contains("ip 192.0.2.88"));

    // 3. SetAuto mirrors settings into config.network (clearing static_cfg).
    let (reply, _) = daemon.handle_control_command(0, "set-auto eth0\n");
    assert!(reply.ends_with("ok\n"));
    assert_eq!(daemon.config().network.mode, AddressMode::Auto);
    assert!(daemon.config().network.static_cfg.is_none());

    // 4. Reload entering DhcpUserspace while link is up must immediately emit DHCPDISCOVER.
    daemon.sys_mut().files.insert(
        String::from("/etc/ferrite.conf"),
        b"[network]\ninterface = eth0\nmode = dhcp-userspace\n[ntp]\nenabled = false\n".to_vec(),
    );
    let out = daemon.reload_config().expect("reload to dhcp-userspace");
    assert!(
        !out.dhcp.is_empty(),
        "entering DhcpUserspace with link up must trigger dhcp.on_link_up and emit DHCPDISCOVER"
    );

    // Acquire a lease, then reload leaving DhcpUserspace -> must emit DHCPRELEASE + ClearLease!
    let xid = u32::from_be_bytes(out.dhcp[0].1[4..8].try_into().unwrap());
    let lease_ip = Ipv4Addr::new(192, 0, 2, 95);
    let dhcp_srv = Ipv4Addr::new(192, 0, 2, 1);
    let offer = build_dhcp_server_packet(
        xid,
        mac,
        MessageType::Offer,
        lease_ip,
        dhcp_srv,
        120,
        dhcp_srv,
        dhcp_srv,
    );
    let _ = daemon.handle_dhcp_packet(&offer);
    let ack = build_dhcp_server_packet(
        xid,
        mac,
        MessageType::Ack,
        lease_ip,
        dhcp_srv,
        120,
        dhcp_srv,
        dhcp_srv,
    );
    let _ = daemon.handle_dhcp_packet(&ack);

    daemon.sys_mut().files.insert(
        String::from("/etc/ferrite.conf"),
        b"[network]\ninterface = eth0\nmode = auto\n[ntp]\nenabled = false\n".to_vec(),
    );
    let leave_out = daemon
        .reload_config()
        .expect("reload leaving dhcp-userspace");
    assert!(
        leave_out
            .dhcp
            .iter()
            .any(|(dest, _)| *dest.ip() == dhcp_srv),
        "leaving DhcpUserspace with active lease must emit DHCPRELEASE to lease server"
    );
}

#[test]
fn reconcile_runtime_opens_and_closes_sntp_socket_and_updates_control_limits() {
    use crate::daemon::{DaemonSockets, reconcile_runtime};

    let sock_name = format!("netd-reconcile-{}", fe_ulib::process::id());
    let mut cfg = NetdConfig::default();
    cfg.ntp.enabled = false;
    cfg.mdns.enabled = false;
    cfg.network.mode = AddressMode::Auto;
    cfg.control.socket_name = sock_name;
    cfg.control.max_clients = 4;

    let mut ctrl = ControlServer::bind(&cfg.control).unwrap();
    let mut sockets = DaemonSockets::default();
    reconcile_runtime(&mut sockets, Some(&mut ctrl), &cfg, Default::default());
    assert!(sockets.sntp.is_none());
    assert!(sockets.mdns.is_none());
    assert!(sockets.dhcp.is_none());
    assert_eq!(ctrl.admin_reserved_slots(), 1);

    // Reload enables SNTP and increases control max_clients to 16.
    cfg.ntp.enabled = true;
    cfg.control.max_clients = 16;
    reconcile_runtime(&mut sockets, Some(&mut ctrl), &cfg, Default::default());
    assert!(sockets.sntp.is_some());
    assert_eq!(ctrl.admin_reserved_slots(), 4);

    // Reload disables SNTP -> socket is closed.
    cfg.ntp.enabled = false;
    reconcile_runtime(&mut sockets, Some(&mut ctrl), &cfg, Default::default());
    assert!(sockets.sntp.is_none());
}

#[allow(clippy::too_many_arguments)]
fn build_dhcp_server_packet_opt_ntp(
    xid: u32,
    mac: [u8; 6],
    msg_type: MessageType,
    yiaddr: Ipv4Addr,
    server_id: Ipv4Addr,
    lease_secs: u32,
    dns: Ipv4Addr,
    ntp: Option<Ipv4Addr>,
) -> Vec<u8> {
    let mut p = vec![0u8; 240];
    p[0] = 2; // BOOTREPLY
    p[1] = 1; // Ethernet
    p[2] = 6; // HLEN
    p[4..8].copy_from_slice(&xid.to_be_bytes());
    p[16..20].copy_from_slice(&yiaddr.octets());
    p[28..34].copy_from_slice(&mac);
    p[236..240].copy_from_slice(&[99, 130, 83, 99]);
    p.extend_from_slice(&[53, 1, msg_type as u8]);
    p.push(54);
    p.push(4);
    p.extend_from_slice(&server_id.octets());
    p.extend_from_slice(&[1, 4, 255, 255, 255, 0]);
    p.push(3);
    p.push(4);
    p.extend_from_slice(&server_id.octets());
    p.push(6);
    p.push(4);
    p.extend_from_slice(&dns.octets());
    if let Some(ntp_ip) = ntp {
        p.push(42);
        p.push(4);
        p.extend_from_slice(&ntp_ip.octets());
    }
    p.push(51);
    p.push(4);
    p.extend_from_slice(&lease_secs.to_be_bytes());
    p.push(255);
    p
}

#[test]
fn failed_set_static_set_auto_and_reload_preserve_active_dhcp_state() {
    let mut cfg = NetdConfig::default();
    cfg.network.mode = AddressMode::DhcpUserspace;
    cfg.ntp.enabled = true;
    cfg.ntp.servers = Vec::new();
    cfg.mdns.enabled = false;

    let mut sys = MockSystem::default();
    let mac = [0x02, 0xFE, 0x00, 0x01, 0x03, 0x10];
    sys.ifaces.push(MockSystem::make_iface(
        "eth0",
        mac,
        Ipv4Addr::UNSPECIFIED,
        0,
        Ipv4Addr::UNSPECIFIED,
        [[0; 4]; 2],
        NETIF_UP | NETIF_LINK,
    ));

    let mut daemon = NetdCore::new(sys, cfg, String::from("/etc/ferrite.conf"), false);
    let out = daemon.startup();
    assert_eq!(out.dhcp.len(), 1);
    let xid = u32::from_be_bytes(out.dhcp[0].1[4..8].try_into().unwrap());
    let lease_ip = Ipv4Addr::new(192, 0, 2, 61);
    let dhcp_srv = Ipv4Addr::new(192, 0, 2, 1);
    let dhcp_ntp = Ipv4Addr::new(192, 0, 2, 123);

    let offer = build_dhcp_server_packet(
        xid,
        mac,
        MessageType::Offer,
        lease_ip,
        dhcp_srv,
        120,
        dhcp_srv,
        dhcp_ntp,
    );
    let _ = daemon.handle_dhcp_packet(&offer);
    let ack = build_dhcp_server_packet(
        xid,
        mac,
        MessageType::Ack,
        lease_ip,
        dhcp_srv,
        120,
        dhcp_srv,
        dhcp_ntp,
    );
    let _ = daemon.handle_dhcp_packet(&ack);

    daemon.sys_mut().ifaces[0].ip = lease_ip.octets();
    daemon.sys_mut().ifaces[0].prefix = 24;
    daemon.sys_mut().advance_secs(2);
    let _ = daemon.tick();
    assert_eq!(daemon.dhcp().state(), DhcpState::Bound);
    assert!(daemon.dhcp().lease().is_some());

    // Simulate kernel configure failure (e.g. EIO) for SetStatic, SetAuto, and reload_config.
    daemon.sys_mut().configure_err = Some(Errno::EIO);

    // 1. Failed SetStatic must preserve active DHCP lease, state, and DHCP NTP server.
    let (reply, static_out) = daemon.handle_control_command(
        0,
        "set-static eth0 192.0.2.88/24 via 192.0.2.1
",
    );
    assert!(
        reply.starts_with("error "),
        "expected error on failed set-static, got {reply}"
    );
    assert!(
        static_out.dhcp.is_empty(),
        "failed set-static must not emit DHCPRELEASE"
    );
    assert_eq!(daemon.config().network.mode, AddressMode::DhcpUserspace);
    assert_eq!(daemon.dhcp().state(), DhcpState::Bound);
    assert!(daemon.dhcp().lease().is_some());
    let (_, sync_after_static) = daemon.handle_control_command(
        0,
        "sync-now
",
    );
    assert!(
        sync_after_static
            .sntp
            .iter()
            .any(|s| *s.dest.ip() == dhcp_ntp),
        "failed set-static must preserve DHCP NTP servers"
    );

    // 2. Failed SetAuto must preserve active DHCP lease, state, and DHCP NTP server.
    let (reply, auto_out) = daemon.handle_control_command(
        0,
        "set-auto eth0
",
    );
    assert!(
        reply.starts_with("error "),
        "expected error on failed set-auto, got {reply}"
    );
    assert!(
        auto_out.dhcp.is_empty(),
        "failed set-auto must not emit DHCPRELEASE"
    );
    assert_eq!(daemon.config().network.mode, AddressMode::DhcpUserspace);
    assert_eq!(daemon.dhcp().state(), DhcpState::Bound);
    assert!(daemon.dhcp().lease().is_some());
    let (_, sync_after_auto) = daemon.handle_control_command(
        0,
        "sync-now
",
    );
    assert!(
        sync_after_auto
            .sntp
            .iter()
            .any(|s| *s.dest.ip() == dhcp_ntp),
        "failed set-auto must preserve DHCP NTP servers"
    );

    // 3. Failed reload_config leaving DhcpUserspace must preserve active DHCP lease and NTP server.
    daemon.sys_mut().files.insert(
        String::from("/etc/ferrite.conf"),
        b"[network]
interface = eth0
mode = static
address = 192.0.2.99/24
[ntp]
enabled = true
servers =
[mdns]
enabled = false
"
        .to_vec(),
    );
    assert!(
        daemon.reload_config().is_err(),
        "reload_config must fail when kernel configure returns EIO"
    );
    assert_eq!(daemon.config().network.mode, AddressMode::DhcpUserspace);
    assert_eq!(daemon.dhcp().state(), DhcpState::Bound);
    assert!(daemon.dhcp().lease().is_some());
    let (_, sync_after_reload) = daemon.handle_control_command(
        0,
        "sync-now
",
    );
    assert!(
        sync_after_reload
            .sntp
            .iter()
            .any(|s| *s.dest.ip() == dhcp_ntp),
        "failed reload_config must preserve DHCP NTP servers"
    );

    // 4. Once configure succeeds, reload_config transitions to static, emits DHCPRELEASE,
    //    clears DHCP NTP servers, and leaves the newly installed static config intact.
    daemon.sys_mut().configure_err = None;
    let ok_out = daemon
        .reload_config()
        .expect("reload_config should succeed once configure_err is cleared");
    assert!(
        ok_out.dhcp.iter().any(|(dest, _)| *dest.ip() == dhcp_srv),
        "successful reload leaving DhcpUserspace must emit DHCPRELEASE"
    );
    assert_eq!(daemon.config().network.mode, AddressMode::Static);
    assert_eq!(daemon.dhcp().state(), DhcpState::LinkDown);
    assert!(daemon.dhcp().lease().is_none());
    let last_cfg = daemon
        .sys()
        .configured
        .last()
        .expect("static NetConfig applied");
    assert_eq!(
        last_cfg.mode, 1,
        "DHCP teardown on reload to static must not clobber newly applied static NetConfig"
    );
    assert_eq!(last_cfg.ip, [192, 0, 2, 99]);
    let (_, sync_final) = daemon.handle_control_command(
        0,
        "sync-now
",
    );
    assert!(
        sync_final.sntp.is_empty(),
        "successful reload leaving DhcpUserspace must clear DHCP NTP servers"
    );
}

#[test]
fn renewed_dhcp_lease_without_option42_clears_stale_dhcp_ntp_servers() {
    let mut cfg = NetdConfig::default();
    cfg.network.mode = AddressMode::DhcpUserspace;
    cfg.ntp.enabled = true;
    cfg.ntp.servers = Vec::new();
    cfg.mdns.enabled = false;

    let mut sys = MockSystem::default();
    let mac = [0x02, 0xFE, 0x00, 0x01, 0x03, 0x20];
    sys.ifaces.push(MockSystem::make_iface(
        "eth0",
        mac,
        Ipv4Addr::UNSPECIFIED,
        0,
        Ipv4Addr::UNSPECIFIED,
        [[0; 4]; 2],
        NETIF_UP | NETIF_LINK,
    ));

    let mut daemon = NetdCore::new(sys, cfg, String::from("/etc/ferrite.conf"), false);
    let out = daemon.startup();
    let xid = u32::from_be_bytes(out.dhcp[0].1[4..8].try_into().unwrap());
    let lease_ip = Ipv4Addr::new(192, 0, 2, 62);
    let dhcp_srv = Ipv4Addr::new(192, 0, 2, 1);
    let dhcp_ntp = Ipv4Addr::new(192, 0, 2, 123);

    let offer = build_dhcp_server_packet_opt_ntp(
        xid,
        mac,
        MessageType::Offer,
        lease_ip,
        dhcp_srv,
        120,
        dhcp_srv,
        Some(dhcp_ntp),
    );
    let _ = daemon.handle_dhcp_packet(&offer);
    let ack = build_dhcp_server_packet_opt_ntp(
        xid,
        mac,
        MessageType::Ack,
        lease_ip,
        dhcp_srv,
        120,
        dhcp_srv,
        Some(dhcp_ntp),
    );
    let _ = daemon.handle_dhcp_packet(&ack);

    daemon.sys_mut().ifaces[0].ip = lease_ip.octets();
    daemon.sys_mut().ifaces[0].prefix = 24;
    daemon.sys_mut().advance_secs(2);
    let _ = daemon.tick();
    let (_, sync_before) = daemon.handle_control_command(
        0,
        "sync-now
",
    );
    assert!(
        sync_before.sntp.iter().any(|s| *s.dest.ip() == dhcp_ntp),
        "initial DHCP lease Option 42 NTP server must be queried"
    );

    // Advance past T1 (60 s for a 120 s lease) to trigger renewal REQUEST.
    daemon.sys_mut().advance_secs(65);
    let renew_out = daemon.tick();
    assert!(
        !renew_out.dhcp.is_empty(),
        "expected DHCP renewal REQUEST after T1"
    );
    let renew_xid = u32::from_be_bytes(renew_out.dhcp[0].1[4..8].try_into().unwrap());
    assert_eq!(daemon.dhcp().state(), DhcpState::Renewing);

    // Server renews lease WITHOUT Option 42.
    let renew_ack = build_dhcp_server_packet_opt_ntp(
        renew_xid,
        mac,
        MessageType::Ack,
        lease_ip,
        dhcp_srv,
        120,
        dhcp_srv,
        None,
    );
    let _ = daemon.handle_dhcp_packet(&renew_ack);
    assert_eq!(daemon.dhcp().state(), DhcpState::Bound);

    let (_, sync_after) = daemon.handle_control_command(
        0,
        "sync-now
",
    );
    assert!(
        sync_after.sntp.is_empty(),
        "renewed DHCP lease omitting Option 42 must clear stale DHCP NTP servers"
    );
}
