//! UDP and ping.

use fe_abi::Errno;
use fe_abi::fs::{POLLERR, POLLIN, POLLOUT};
use fe_abi::net::{
    SHUT_RD, SO_BROADCAST, SO_ERROR, SO_JOIN_GROUP, SO_REUSEADDR, SOCK_DGRAM, SOCK_PING, SockAddr,
};
use fe_net::{MAX_DATAGRAM, SocketId};

use crate::sim::*;

fn receive(net: &mut Net, host: &Host, s: SocketId) -> (Vec<u8>, SockAddr) {
    let mut buffer = vec![0; 70_000];
    let mut got = None;
    let arrived = net.until(10 * SECOND, || {
        got = host.stack.recv_from(s, &mut buffer).ok();
        got.is_some()
    });
    assert!(arrived, "no datagram");
    let (n, from) = got.unwrap();
    buffer.truncate(n);
    (buffer, from)
}

fn nothing_arrives(net: &mut Net, host: &Host, s: SocketId) {
    net.run(2 * SECOND);
    assert_eq!(host.stack.recv(s, &mut [0; 64]), Err(Errno::EAGAIN));
}

#[test]
fn datagrams_between_hosts() {
    let (mut net, a, b) = Net::pair(Faults::NONE);
    let server = udp(&b, 53);
    let c = a.stack.socket(SOCK_DGRAM).unwrap();
    assert_eq!(a.stack.send(c, b"x"), Err(Errno::EDESTADDRREQ));
    assert_eq!(a.stack.readiness(c), POLLOUT);
    assert_eq!(a.stack.send_to(c, b"query", Some(&ip(2, 53))), Ok(5));
    assert!(net.until(SECOND, || b.stack.readiness(server) & POLLIN != 0));
    assert!(b.events.take(server));
    let (data, from) = receive(&mut net, &b, server);
    assert_eq!(data, b"query");
    assert_eq!(from.ip, [10, 0, 0, 1]);
    assert_eq!(from.port, a.stack.local_address(c).unwrap().port);
    b.stack.send_to(server, b"reply", Some(&from)).unwrap();
    assert_eq!(receive(&mut net, &a, c), (b"reply".to_vec(), ip(2, 53)));

    // A short buffer cuts the datagram off.
    a.stack
        .send_to(c, b"long datagram", Some(&ip(2, 53)))
        .unwrap();
    a.stack.send_to(c, b"next", Some(&ip(2, 53))).unwrap();
    assert!(net.until(SECOND, || b.stack.readiness(server) & POLLIN != 0));
    let mut short = [0; 4];
    assert_eq!(b.stack.recv(server, &mut short), Ok(4));
    assert_eq!(&short, b"long");
    assert_eq!(receive(&mut net, &b, server).0, b"next");
}

#[test]
fn large_datagrams_from_several_sockets() {
    let (mut net, a, b) = Net::pair(Faults::NONE);
    let server = udp(&b, 9);
    let senders: Vec<SocketId> = (0..3).map(|_| udp(&a, 0)).collect();
    // Learn the hardware address first, so that all go out in one round.
    a.stack.send_to(senders[0], b"x", Some(&ip(2, 9))).unwrap();
    receive(&mut net, &b, server);
    for (i, &s) in senders.iter().enumerate() {
        let data = pattern(MAX_DATAGRAM - i, i as u64);
        assert_eq!(a.stack.send_to(s, &data, Some(&ip(2, 9))), Ok(data.len()));
    }
    let mut got: Vec<Vec<u8>> = (0..3).map(|_| receive(&mut net, &b, server).0).collect();
    got.sort_by_key(|d| std::cmp::Reverse(d.len()));
    for (i, data) in got.iter().enumerate() {
        assert!(*data == pattern(MAX_DATAGRAM - i, i as u64), "datagram {i}");
    }
    let too_long = vec![0; MAX_DATAGRAM + 1];
    assert_eq!(
        a.stack.send_to(senders[0], &too_long, Some(&ip(2, 9))),
        Err(Errno::EMSGSIZE)
    );
    // And over loopback.
    let l = udp(&a, 10);
    let data = pattern(MAX_DATAGRAM, 7);
    a.stack
        .send_to(senders[0], &data, Some(&local(10)))
        .unwrap();
    assert!(receive(&mut net, &a, l).0 == data);
}

#[test]
fn a_port_that_is_closed_and_a_host_that_is_not_there() {
    let (mut net, a, b) = Net::pair(Faults::NONE);
    for to in [ip(2, 99), local(99)] {
        let c = a.stack.socket(SOCK_DGRAM).unwrap();
        a.stack.connect(c, &to).unwrap();
        a.stack.send(c, b"x").unwrap();
        assert!(net.until(5 * SECOND, || a.stack.readiness(c) & POLLERR != 0));
        assert_eq!(a.stack.recv(c, &mut [0; 1]), Err(Errno::ECONNREFUSED));
        assert_eq!(a.stack.recv(c, &mut [0; 1]), Err(Errno::EAGAIN));
    }

    // A datagram that cannot go out does not block the others for ever.
    let server = udp(&b, 7);
    let c = udp(&a, 0);
    a.stack.send_to(c, b"lost", Some(&ip(77, 7))).unwrap();
    a.stack
        .send_to(c, b"stuck behind", Some(&ip(2, 7)))
        .unwrap();
    assert!(net.until(8 * SECOND, || a.stack.readiness(c) & POLLERR != 0));
    assert_eq!(
        a.stack.option(c, SO_ERROR),
        Ok(Errno::EHOSTUNREACH as usize)
    );
    a.stack.send_to(c, b"after", Some(&ip(2, 7))).unwrap();
    assert_eq!(receive(&mut net, &b, server).0, b"after");
}

#[test]
fn connected_sockets_only_hear_their_peer() {
    let (mut net, a, b) = Net::pair(Faults::NONE);
    let receiver = udp(&a, 1000);
    let friend = udp(&b, 2000);
    let stranger = udp(&b, 3000);
    b.stack
        .send_to(stranger, b"early", Some(&ip(1, 1000)))
        .unwrap();
    net.run(SECOND);
    a.stack.connect(receiver, &ip(2, 2000)).unwrap();
    assert_eq!(a.stack.readiness(receiver), POLLOUT);
    b.stack
        .send_to(stranger, b"noise", Some(&ip(1, 1000)))
        .unwrap();
    nothing_arrives(&mut net, &a, receiver);
    assert_eq!(a.stack.readiness(receiver), POLLOUT);
    a.events.take(receiver);
    b.stack
        .send_to(friend, b"wanted", Some(&ip(1, 1000)))
        .unwrap();
    assert!(net.until(SECOND, || a.events.take(receiver)));
    assert_eq!(receive(&mut net, &a, receiver).0, b"wanted");
    assert_eq!(a.stack.peer_address(receiver), Ok(ip(2, 2000)));
    a.stack.shutdown(receiver, SHUT_RD).unwrap();
    assert_eq!(a.stack.recv(receiver, &mut [0; 1]), Ok(0));
}

#[test]
fn ports_are_not_shared_without_reuse() {
    let (_net, a, _b) = Net::pair(Faults::NONE);
    let first = udp(&a, 500);
    let second = a.stack.socket(SOCK_DGRAM).unwrap();
    assert_eq!(a.stack.bind(second, &ip(1, 500)), Err(Errno::EADDRINUSE));
    a.stack.close(first).unwrap();
    a.stack.bind(second, &ip(1, 500)).unwrap();
    let third = a.stack.socket(SOCK_DGRAM).unwrap();
    a.stack.set_option(second, SO_REUSEADDR, 1).unwrap();
    a.stack.set_option(third, SO_REUSEADDR, 1).unwrap();
    a.stack.bind(third, &ip(1, 500)).unwrap();
}

#[test]
fn broadcast_needs_permission_and_reaches_everybody() {
    let mut net = Net::new(Faults::NONE);
    let a = net.add_fixed(1);
    let b = net.add_fixed(2);
    let c = net.add_fixed(3);
    net.run(1_000);
    let hearers = [udp(&a, 67), udp(&b, 67), udp(&c, 67)];
    let s = udp(&a, 0);
    for destination in [[255; 4], [10, 0, 0, 255]] {
        let to = SockAddr::inet(destination, 67);
        assert_eq!(a.stack.send_to(s, b"who", Some(&to)), Err(Errno::EACCES));
    }
    a.stack.set_option(s, SO_BROADCAST, 1).unwrap();
    for destination in [[255; 4], [10, 0, 0, 255]] {
        let to = SockAddr::inet(destination, 67);
        a.stack.send_to(s, b"who", Some(&to)).unwrap();
        for (host, hearer) in [&a, &b, &c].into_iter().zip(hearers) {
            let (data, from) = receive(&mut net, host, hearer);
            assert_eq!((data.as_slice(), from.ip), (&b"who"[..], [10, 0, 0, 1]));
        }
    }
}

#[test]
fn multicast_membership() {
    let mut net = Net::new(Faults::NONE);
    let a = net.add_fixed(1);
    let b = net.add_fixed(2);
    net.run(1_000);
    let group = [224, 0, 0, 251];
    let value = u32::from_be_bytes(group) as usize;
    let to = SockAddr::inet(group, 5353);
    let sender = udp(&a, 0);
    let receiver = udp(&b, 5353);
    let own = udp(&a, 5353);

    a.stack.send_to(sender, b"before", Some(&to)).unwrap();
    nothing_arrives(&mut net, &b, receiver);

    assert_eq!(
        b.stack.set_option(receiver, SO_JOIN_GROUP, 0x0A00_0001),
        Err(Errno::EINVAL)
    );
    b.stack.set_option(receiver, SO_JOIN_GROUP, value).unwrap();
    assert_eq!(
        b.stack.set_option(receiver, SO_JOIN_GROUP, value),
        Err(Errno::EADDRINUSE)
    );
    a.stack.set_option(own, SO_JOIN_GROUP, value).unwrap();
    net.wire.record();
    a.stack.send_to(sender, b"hello group", Some(&to)).unwrap();
    assert_eq!(receive(&mut net, &b, receiver).0, b"hello group");
    // Members on the sending machine hear it too.
    assert_eq!(receive(&mut net, &a, own).0, b"hello group");
    let frame = net.wire.recorded().pop().unwrap().1;
    assert_eq!(&frame[..6], &[0x01, 0, 0x5E, 0, 0, 251]);

    b.stack.close(receiver).unwrap();
    let again = udp(&b, 5353);
    a.stack.send_to(sender, b"gone", Some(&to)).unwrap();
    nothing_arrives(&mut net, &b, again);
}

/// An echo request with an identifier and checksum that must be replaced.
fn echo_request(sequence: u16, payload: &[u8]) -> Vec<u8> {
    let mut packet = vec![8, 0, 0xAB, 0xCD, 0x55, 0x55];
    packet.extend_from_slice(&sequence.to_be_bytes());
    packet.extend_from_slice(payload);
    packet
}

#[test]
fn ping() {
    let (mut net, a, b) = Net::pair(Faults::NONE);
    let s = a.stack.socket(SOCK_PING).unwrap();
    let ident = a.stack.local_address(s).unwrap().port;
    let targets = [
        (ip(2, 0), [10, 0, 0, 2]),
        (ip(1, 0), [10, 0, 0, 1]),
        (local(0), [127, 0, 0, 1]),
        (SockAddr::inet([127, 9, 9, 9], 0), [127, 0, 0, 1]),
    ];
    for (i, (to, from)) in targets.into_iter().enumerate() {
        for length in [0, 56, 2000] {
            let payload = pattern(length, i as u64);
            let request = echo_request(i as u16, &payload);
            a.stack.send_to(s, &request, Some(&to)).unwrap();
            let (reply, source) = receive(&mut net, &a, s);
            assert_eq!(source.ip, from, "target {i}");
            assert_eq!(reply[0], 0);
            assert_eq!(u16::from_be_bytes([reply[4], reply[5]]), ident);
            assert_eq!(&reply[6..8], &(i as u16).to_be_bytes());
            assert!(reply[8..] == payload, "length {length}");
        }
    }
    nothing_arrives(&mut net, &a, s);
    for bad in [&b"short"[..], &[0, 0, 0, 0, 0, 0, 0, 0]] {
        assert_eq!(a.stack.send_to(s, bad, Some(&ip(2, 0))), Err(Errno::EINVAL));
    }

    // Two sockets do not get each other's replies.
    let other = a.stack.socket(SOCK_PING).unwrap();
    a.stack
        .send_to(other, &echo_request(1, b"mine"), Some(&ip(2, 0)))
        .unwrap();
    assert_eq!(&receive(&mut net, &a, other).0[8..], b"mine");
    nothing_arrives(&mut net, &a, s);
    a.stack.close(s).unwrap();
    a.stack.close(other).unwrap();
    assert_eq!(a.stack.memory_used(), 0);
    let _ = b;
}
