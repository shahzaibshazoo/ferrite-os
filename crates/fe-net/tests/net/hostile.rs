//! Input from a network that means harm.

use fe_abi::Errno;
use fe_abi::net::{SO_JOIN_GROUP, SOCK_DGRAM, SOCK_PING, TcpState};
use smoltcp::phy::ChecksumCapabilities;
use smoltcp::wire::{
    IpAddress, IpProtocol, Ipv4Address, Ipv4Packet, Ipv4Repr, TcpControl, TcpPacket, TcpRepr,
    TcpSeqNumber,
};

use crate::sim::*;

/// A frame with one TCP segment.
#[allow(clippy::too_many_arguments)]
fn segment(
    to: usize,
    from_ip: [u8; 4],
    from_port: u16,
    control: TcpControl,
    seq: i32,
    ack: Option<TcpSeqNumber>,
    payload: &[u8],
) -> Vec<u8> {
    let source = Ipv4Address::from(from_ip);
    let destination = Ipv4Address::new(10, 0, 0, 2);
    let tcp = TcpRepr {
        src_port: from_port,
        dst_port: 80,
        control,
        seq_number: TcpSeqNumber(seq),
        ack_number: ack,
        window_len: 4096,
        window_scale: None,
        max_seg_size: (control == TcpControl::Syn).then_some(1460),
        sack_permitted: false,
        sack_ranges: [None; 3],
        timestamp: None,
        payload,
    };
    let ip = Ipv4Repr {
        src_addr: source,
        dst_addr: destination,
        next_header: IpProtocol::Tcp,
        payload_len: tcp.buffer_len(),
        hop_limit: 64,
    };
    let mut frame = vec![0; 14 + 20 + tcp.buffer_len()];
    frame[..6].copy_from_slice(&Port::mac_of(to));
    frame[6..12].copy_from_slice(&[2, 0, 0, 0, 0, 99]);
    frame[12] = 0x08;
    let checksums = ChecksumCapabilities::default();
    let mut packet = Ipv4Packet::new_unchecked(&mut frame[14..]);
    ip.emit(&mut packet, &checksums);
    tcp.emit(
        &mut TcpPacket::new_unchecked(&mut frame[34..]),
        &IpAddress::Ipv4(source),
        &IpAddress::Ipv4(destination),
        &checksums,
    );
    frame
}

/// Parse a captured TCP frame: destination port, sequence, acknowledgement.
fn tcp_of(frame: &[u8]) -> Option<(u16, TcpSeqNumber, TcpControl)> {
    if frame.len() < 54 || frame[12..14] != [8, 0] || frame[23] != 6 {
        return None;
    }
    let packet = TcpPacket::new_checked(&frame[34..]).ok()?;
    let control = if packet.syn() {
        TcpControl::Syn
    } else {
        TcpControl::None
    };
    Some((packet.dst_port(), packet.seq_number(), control))
}

#[test]
fn a_flood_of_connection_requests() {
    let (mut net, a, b) = Net::pair(Faults::NONE);
    let listen = listener(&b, 80, 8);
    for i in 0..3000u32 {
        // Spoofed sources that never answer.
        let from = [10, 0, 0, 100 + (i % 100) as u8];
        let port = 1024 + (i % 30000) as u16;
        net.wire.inject(
            b.port,
            segment(b.port, from, port, TcpControl::Syn, 1, None, &[]),
        );
        if i % 100 == 99 {
            net.run(300_000);
        }
    }
    net.run(SECOND);
    let half_open = b
        .stack
        .socket_list()
        .iter()
        .filter(|s| s.state == TcpState::SynReceived)
        .count();
    assert!(half_open <= 8, "{half_open} half open");
    assert!(b.stack.memory_used() < 4 << 20);
    // A real client still gets through.
    let c = client(&a, ip(2, 80));
    assert!(net.until(30 * SECOND, || a.stack.connect_status(c).is_ok()
        && b.stack.accept(listen).is_ok()));
    net.run(60 * SECOND);
    assert!(
        b.stack
            .socket_list()
            .iter()
            .all(|s| s.state != TcpState::SynReceived)
    );
}

#[test]
fn data_outside_the_window() {
    let (mut net, _a, b) = Net::pair(Faults::NONE);
    let listen = listener(&b, 80, 8);
    net.wire.record();
    let from = [10, 0, 0, 100];
    let syn = segment(b.port, from, 4000, TcpControl::Syn, 1000, None, &[]);
    // The server must learn our hardware address to answer.
    let mut arp = vec![0; 42];
    arp[..6].copy_from_slice(&[0xFF; 6]);
    arp[6..12].copy_from_slice(&[2, 0, 0, 0, 0, 99]);
    arp[12..22].copy_from_slice(&[8, 6, 0, 1, 8, 0, 6, 4, 0, 1]);
    arp[22..28].copy_from_slice(&[2, 0, 0, 0, 0, 99]);
    arp[28..32].copy_from_slice(&from);
    arp[38..42].copy_from_slice(&[10, 0, 0, 2]);
    net.wire.inject(b.port, arp);
    net.wire.inject(b.port, syn);
    net.run(500_000);
    let server_seq = net.wire.recorded().iter().find_map(|(_, f)| {
        tcp_of(f)
            .filter(|t| t.0 == 4000 && t.2 == TcpControl::Syn)
            .map(|t| t.1)
    });
    let ack = Some(server_seq.expect("no SYN ACK") + 1);
    let data = [0x41; 1400];
    // Straight after the handshake, data far beyond any honest window.
    for offset in [
        0,
        65_000,
        130_000,
        131_000,
        131_071,
        200_000,
        262_000,
        1 << 24,
    ] {
        net.wire.inject(
            b.port,
            segment(
                b.port,
                from,
                4000,
                TcpControl::None,
                1001 + offset + 1,
                ack,
                &data,
            ),
        );
        net.run(100_000);
    }
    let mut server = None;
    assert!(net.until(5 * SECOND, || {
        server = server.or_else(|| b.stack.accept(listen).ok().map(|(s, _)| s));
        server.is_some()
    }));
    // Nothing is readable, the first byte is still missing.
    assert_eq!(
        b.stack.recv(server.unwrap(), &mut [0; 8]),
        Err(Errno::EAGAIN)
    );
}

#[test]
fn spoofed_addresses_of_the_machine_are_dropped() {
    let (mut net, a, b) = Net::pair(Faults::NONE);
    let listen = listener(&b, 80, 8);
    for from in [[127, 0, 0, 1], [10, 0, 0, 2]] {
        net.wire.inject(
            b.port,
            segment(b.port, from, 4000, TcpControl::Syn, 1, None, &[]),
        );
    }
    net.run(SECOND);
    assert_eq!(b.stack.socket_list().len(), 1);
    // An ARP claim for our address does not break talking to ourselves.
    let mut arp = vec![0; 42];
    arp[..6].copy_from_slice(&Port::mac_of(b.port));
    arp[6..12].copy_from_slice(&[2, 0, 0, 0, 0, 99]);
    arp[12..22].copy_from_slice(&[8, 6, 0, 1, 8, 0, 6, 4, 0, 2]);
    arp[22..28].copy_from_slice(&[2, 0, 0, 0, 0, 99]);
    arp[28..32].copy_from_slice(&[10, 0, 0, 2]);
    arp[32..38].copy_from_slice(&Port::mac_of(b.port));
    arp[38..42].copy_from_slice(&[10, 0, 0, 2]);
    net.wire.inject(b.port, arp);
    net.run(SECOND);
    let (c, s) = connection(&mut net, &b, &b, ip(2, 81));
    b.stack.send(c, b"me").unwrap();
    assert!(net.until(SECOND, || drain(&b, s).0 == b"me"));
    let _ = (a, listen);
}

/// Random bytes, and real frames with random damage, some with the checksums
/// repaired so that they get deep into the stack.
#[test]
fn garbage_never_panics() {
    let (mut net, a, b) = Net::pair(Faults::NONE);
    // Capture ordinary traffic of every kind.
    net.wire.record();
    let server = udp(&b, 53);
    b.stack
        .set_option(server, SO_JOIN_GROUP, 0xE000_00FB)
        .unwrap();
    let (c, s) = connection(&mut net, &a, &b, ip(2, 80));
    let listen = listener(&b, 81, 4);
    let pending = client(&a, ip(2, 81));
    let sender = a.stack.socket(SOCK_DGRAM).unwrap();
    let ping = a.stack.socket(SOCK_PING).unwrap();
    a.stack.send(c, &pattern(4000, 1)).unwrap();
    a.stack
        .send_to(sender, &pattern(3000, 2), Some(&ip(2, 53)))
        .unwrap();
    a.stack.send_to(sender, b"x", Some(&ip(2, 54))).unwrap();
    a.stack
        .send_to(ping, &[8, 0, 0, 0, 0, 0, 0, 1, 9, 9], Some(&ip(2, 0)))
        .unwrap();
    net.run(SECOND);
    a.stack.close(pending).unwrap();
    net.run(SECOND);
    let samples: Vec<Vec<u8>> = net.wire.recorded().into_iter().map(|(_, f)| f).collect();
    assert!(samples.len() > 15);

    let mut r = Random(99);
    for round in 0..40_000u32 {
        let mut frame = if r.below(8) == 0 {
            let len = r.below(1515) as usize;
            let mut f = pattern(len, u64::from(round));
            if len >= 14 && r.below(2) == 0 {
                f[..6].copy_from_slice(&Port::mac_of(b.port));
                f[12..14].copy_from_slice(&[8, if r.below(2) == 0 { 0 } else { 6 }]);
            }
            f
        } else {
            let mut f = samples[r.below(samples.len() as u64) as usize].clone();
            for _ in 0..=r.below(6) {
                if f.is_empty() {
                    break;
                }
                // Headers are the interesting part.
                let at = r.below(f.len().min(60) as u64) as usize;
                match r.below(4) {
                    0 => f[at] ^= 1 << r.below(8),
                    1 => f[at] = r.next() as u8,
                    2 => f[at] = 0xFF,
                    _ => f.truncate(at),
                }
            }
            f
        };
        if frame.len() >= 54
            && frame[12..14] == [8, 0]
            && r.below(2) == 0
            && let Ok(mut ip) = Ipv4Packet::new_checked(&mut frame[14..])
        {
            ip.fill_checksum();
            let (src, dst) = (ip.src_addr(), ip.dst_addr());
            if ip.next_header() == IpProtocol::Tcp
                && let Ok(mut tcp) = TcpPacket::new_checked(ip.payload_mut())
            {
                tcp.fill_checksum(&src.into(), &dst.into());
            } else if ip.next_header() == IpProtocol::Udp && ip.payload_mut().len() >= 8 {
                // Zero means that there is none.
                ip.payload_mut()[6..8].fill(0);
            }
        }
        let to = if r.below(5) == 0 { a.port } else { b.port };
        net.wire.inject(to, frame);
        if round % 64 == 63 {
            net.run(10_000);
            // Keep using the sockets while it happens.
            let _ = drain(&b, s);
            let _ = drain(&b, server);
            let _ = b.stack.accept(listen);
            let _ = a.stack.send(c, b"still here");
        }
    }
    net.run(10 * SECOND);
    // Both stacks still work.
    let (c, s) = connection(&mut net, &a, &b, ip(2, 82));
    a.stack.send(c, b"alive").unwrap();
    assert!(net.until(20 * SECOND, || drain(&b, s).0 == b"alive"));
    assert!(b.stack.memory_used() < 16 << 20);
}

/// One datagram of `length` payload bytes in IP fragments.
fn fragments(to: usize, ident: u16, length: usize) -> Vec<Vec<u8>> {
    let mut udp = vec![0; 8];
    udp[..2].copy_from_slice(&4000u16.to_be_bytes());
    udp[2..4].copy_from_slice(&7u16.to_be_bytes());
    udp[4..6].copy_from_slice(&((length + 8) as u16).to_be_bytes());
    udp.extend(pattern(length, u64::from(ident)));
    udp.chunks(1480)
        .enumerate()
        .map(|(i, chunk)| {
            let mut frame = vec![0; 34 + chunk.len()];
            frame[..6].copy_from_slice(&Port::mac_of(to));
            frame[6..12].copy_from_slice(&[2, 0, 0, 0, 0, 99]);
            frame[12] = 8;
            let ip = &mut frame[14..34];
            ip[0] = 0x45;
            ip[2..4].copy_from_slice(&((20 + chunk.len()) as u16).to_be_bytes());
            ip[4..6].copy_from_slice(&ident.to_be_bytes());
            let more = (i * 1480 + chunk.len() < udp.len()) as u16;
            ip[6..8].copy_from_slice(&((more << 13) | (i * 185) as u16).to_be_bytes());
            ip[8] = 64;
            ip[9] = 17;
            ip[12..16].copy_from_slice(&[10, 0, 0, 1]);
            ip[16..20].copy_from_slice(&[10, 0, 0, 2]);
            Ipv4Packet::new_unchecked(&mut frame[14..]).fill_checksum();
            frame[34..].copy_from_slice(chunk);
            frame
        })
        .collect()
}

#[test]
fn large_fragmented_datagrams_arrive() {
    let (mut net, _a, b) = Net::pair(Faults::NONE);
    let server = udp(&b, 7);
    let mut buffer = vec![0; 70_000];
    for (ident, length) in [(1, 65_507), (2, 65_507), (3, 30_000), (4, 65_507)] {
        for frame in fragments(b.port, ident, length) {
            net.wire.inject(b.port, frame);
        }
        net.run(100_000);
        assert_eq!(b.stack.recv(server, &mut buffer), Ok(length), "{ident}");
        assert!(buffer[..length] == pattern(length, u64::from(ident)));
    }
    // Half a datagram, many times over, neither panics nor fills memory.
    for ident in 100..200 {
        let mut some = fragments(b.port, ident, 20_000);
        some.remove(3);
        for frame in some {
            net.wire.inject(b.port, frame);
        }
    }
    net.run(SECOND);
    assert_eq!(b.stack.recv(server, &mut buffer), Err(Errno::EAGAIN));
}

#[test]
fn a_question_whether_our_address_is_free_is_answered() {
    let (mut net, a, _b) = Net::pair(Faults::NONE);
    net.wire.record();
    let mut probe = vec![0; 42];
    probe[..6].copy_from_slice(&[0xFF; 6]);
    probe[6..12].copy_from_slice(&[2, 0, 0, 0, 0, 99]);
    probe[12..22].copy_from_slice(&[8, 6, 0, 1, 8, 0, 6, 4, 0, 1]);
    probe[22..28].copy_from_slice(&[2, 0, 0, 0, 0, 99]);
    probe[38..42].copy_from_slice(&[10, 0, 0, 1]);
    net.wire.inject(a.port, probe);
    net.run(SECOND);
    let answered = net.wire.recorded().iter().any(|(from, f)| {
        *from == a.port
            && f[12..14] == [8, 6]
            && f[..6] == [2, 0, 0, 0, 0, 99]
            && f[20..22] == [0, 2]
            && f[28..32] == [10, 0, 0, 1]
    });
    assert!(answered);
}
