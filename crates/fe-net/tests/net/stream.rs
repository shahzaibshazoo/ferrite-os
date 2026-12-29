//! TCP.

use std::time::Instant;

use fe_abi::Errno;
use fe_abi::fs::{POLLERR, POLLHUP, POLLIN, POLLOUT};
use fe_abi::net::{
    SHUT_RD, SHUT_RDWR, SHUT_WR, SO_ERROR, SO_KEEPALIVE, SO_NODELAY, SO_REUSEADDR, SOCK_STREAM,
    SockAddr, TcpState,
};
use fe_net::{Config, SocketId};

use crate::sim::*;

fn transfer(net: &mut Net, a: &Host, b: &Host, to: SockAddr, len: usize, limit_us: u64) {
    let (c, s) = connection(net, a, b, to);
    let mut up = Flow::new(a, c, b, s, pattern(len, 1));
    let mut down = Flow::new(b, s, a, c, pattern(len, 2));
    let done = net.until(limit_us, || up.step() & down.step());
    assert!(done, "stuck at {:?} {:?}", up.progress(), down.progress());
    a.stack.close(c).unwrap();
    b.stack.close(s).unwrap();
    net.run(15 * SECOND);
    assert_eq!(a.stack.memory_used(), 0);
    assert_eq!(b.stack.memory_used(), 0);
    assert!(a.stack.socket_list().is_empty());
}

#[test]
fn large_transfer_both_ways() {
    let (mut net, a, b) = Net::pair(Faults::NONE);
    transfer(&mut net, &a, &b, ip(2, 80), 8 << 20, 60 * SECOND);
}

#[test]
fn large_transfer_over_a_bad_wire() {
    let (mut net, a, b) = Net::pair(Faults::BAD);
    transfer(&mut net, &a, &b, ip(2, 80), 512 << 10, 900 * SECOND);
}

#[test]
fn large_transfer_over_loopback() {
    let mut net = Net::new(Faults::NONE);
    let a = net.add_fixed(1);
    transfer(&mut net, &a, &a, local(80), 4 << 20, 60 * SECOND);
    transfer(&mut net, &a, &a, ip(1, 81), 1 << 20, 60 * SECOND);
}

#[test]
fn throughput() {
    for (name, loopback) in [("two stacks", false), ("loopback", true)] {
        let (mut net, a, b) = Net::pair(Faults::NONE);
        let (b, to) = if loopback {
            (a.clone(), local(5001))
        } else {
            (b, ip(2, 5001))
        };
        let (c, s) = connection(&mut net, &a, &b, to);
        let total: usize = 64 << 20;
        let chunk = pattern(64 << 10, 3);
        let mut buffer = vec![0; 64 << 10];
        let (mut sent, mut received) = (0, 0);
        let start = Instant::now();
        let done = net.until(600 * SECOND, || {
            while sent < total {
                let n = chunk.len().min(total - sent);
                match a.stack.send(c, &chunk[..n]) {
                    Ok(n) => sent += n,
                    Err(e) => {
                        assert_eq!(e, Errno::EAGAIN);
                        break;
                    }
                }
            }
            while let Ok(n) = b.stack.recv(s, &mut buffer) {
                received += n;
            }
            received == total
        });
        assert!(done, "{received}");
        let secs = start.elapsed().as_secs_f64();
        println!(
            "throughput, {name}: {} MiB in {secs:.2} s, {:.0} Mbit/s",
            total >> 20,
            total as f64 * 8.0 / secs / 1e6
        );
    }
}

#[test]
fn many_connections_at_once() {
    let mut net = Net::new(Faults {
        delay_us: 500,
        jitter_us: 500,
        loss: 5,
        ..Faults::NONE
    });
    let a = net.add_fixed(1);
    let b = net.add_fixed(2);
    net.run(1_000);
    let listen = listener(&b, 80, 128);
    let clients: Vec<SocketId> = (0..100).map(|_| client(&a, ip(2, 80))).collect();
    let mut sent = vec![false; clients.len()];
    let mut replies = vec![Vec::new(); clients.len()];
    let mut servers: Vec<(SocketId, Vec<u8>)> = Vec::new();
    let done = net.until(120 * SECOND, || {
        while let Ok((s, peer)) = b.stack.accept(listen) {
            assert_eq!(peer.ip, [10, 0, 0, 1]);
            servers.push((s, Vec::new()));
        }
        for (i, &c) in clients.iter().enumerate() {
            if !sent[i] && a.stack.connect_status(c).is_ok() {
                let message = pattern(3000, i as u64);
                assert_eq!(a.stack.send(c, &message), Ok(message.len()));
                sent[i] = true;
            }
            replies[i].extend(drain(&a, c).0);
        }
        for (s, seen) in &mut servers {
            let (data, _) = drain(&b, *s);
            if !data.is_empty() {
                assert_eq!(b.stack.send(*s, &data), Ok(data.len()));
                seen.extend(data);
            }
        }
        (0..clients.len()).all(|i| replies[i].len() == 3000)
    });
    assert!(done);
    for (i, reply) in replies.iter().enumerate() {
        assert_eq!(*reply, pattern(3000, i as u64), "connection {i}");
    }
    for c in clients {
        a.stack.close(c).unwrap();
    }
    for (s, _) in servers {
        b.stack.close(s).unwrap();
    }
    b.stack.close(listen).unwrap();
    net.run(90 * SECOND);
    assert_eq!(a.stack.socket_list().len(), 0);
    assert_eq!(b.stack.socket_list().len(), 0);
    assert_eq!(a.stack.memory_used() + b.stack.memory_used(), 0);
}

#[test]
fn full_backlog_delays_but_loses_nothing() {
    let (mut net, a, b) = Net::pair(Faults::NONE);
    let listen = listener(&b, 80, 2);
    let clients: Vec<SocketId> = (0..10).map(|_| client(&a, ip(2, 80))).collect();
    net.run(3 * SECOND);
    let waiting = b
        .stack
        .socket_list()
        .iter()
        .filter(|s| s.state == TcpState::Established)
        .count();
    assert_eq!(waiting, 2, "the accept queue holds the backlog");
    let mut accepted = Vec::new();
    let done = net.until(90 * SECOND, || {
        while let Ok((s, _)) = b.stack.accept(listen) {
            b.stack.send(s, b"hello").unwrap();
            accepted.push(s);
        }
        accepted.len() == clients.len()
    });
    assert!(done, "accepted {}", accepted.len());
    let mut got = vec![0; clients.len()];
    assert!(net.until(60 * SECOND, || {
        for (i, &c) in clients.iter().enumerate() {
            got[i] += drain(&a, c).0.len();
        }
        got.iter().all(|&n| n == 5)
    }));
    assert_eq!(b.stack.accept(listen), Err(Errno::EAGAIN));
}

#[test]
fn refused_and_unanswered_connections() {
    let (mut net, a, b) = Net::pair(Faults::NONE);
    for to in [ip(2, 81), local(81), ip(1, 81)] {
        let c = client(&a, to);
        assert_eq!(a.stack.connect(c, &to), Err(Errno::EALREADY));
        assert_eq!(a.stack.connect_status(c), Err(Errno::EAGAIN));
        assert_eq!(a.stack.readiness(c), 0);
        assert!(net.until(5 * SECOND, || a.stack.readiness(c) != 0));
        assert_eq!(a.stack.readiness(c), POLLIN | POLLOUT | POLLERR | POLLHUP);
        assert!(a.events.take(c));
        assert_eq!(
            a.stack.option(c, SO_ERROR),
            Ok(Errno::ECONNREFUSED as usize)
        );
        assert_eq!(a.stack.option(c, SO_ERROR), Ok(0));
        // Another attempt is possible.
        assert_eq!(a.stack.connect(c, &to), Err(Errno::EINPROGRESS));
        assert!(net.until(5 * SECOND, || a.stack.connect_status(c)
            != Err(Errno::EAGAIN)));
        a.stack.close(c).unwrap();
    }
    // Nobody has this address.
    let c = client(&a, ip(77, 80));
    let start = net.wire.now();
    assert!(net.until(60 * SECOND, || a.stack.connect_status(c)
        == Err(Errno::ETIMEDOUT)));
    let took = net.wire.now() - start;
    assert!((29 * SECOND..32 * SECOND).contains(&took), "{took}");
    assert_eq!(a.stack.send(c, b"x"), Err(Errno::ENOTCONN));
    a.stack.close(c).unwrap();
    assert_eq!(a.stack.memory_used(), 0);
    let _ = b;
}

#[test]
fn destinations_that_cannot_be_reached() {
    let mut net = Net::new(Faults::NONE);
    let a = net.add_fixed(1);
    let s = a.stack.socket(SOCK_STREAM).unwrap();
    // The link has not been looked at yet.
    assert_eq!(a.stack.connect(s, &ip(2, 80)), Err(Errno::ENETDOWN));
    net.run(1_000);
    let outside = SockAddr::inet([192, 0, 2, 1], 80);
    assert_eq!(a.stack.connect(s, &outside), Err(Errno::ENETUNREACH));
    let broadcast = SockAddr::inet([10, 0, 0, 255], 80);
    assert_eq!(a.stack.connect(s, &broadcast), Err(Errno::ENETUNREACH));
    assert_eq!(a.stack.connect(s, &ip(2, 0)), Err(Errno::ECONNREFUSED));
    net.wire.set_link(a.port, false);
    net.run(SECOND);
    assert_eq!(a.stack.connect(s, &ip(2, 80)), Err(Errno::ENETDOWN));
    // Loopback works without a link.
    let (c, server) = connection(&mut net, &a, &a, ip(1, 80));
    a.stack.send(c, b"x").unwrap();
    assert!(net.until(SECOND, || drain(&a, server).0 == b"x"));
}

#[test]
fn half_close_and_end_of_stream() {
    let (mut net, a, b) = Net::pair(Faults::NONE);
    let (c, s) = connection(&mut net, &a, &b, ip(2, 80));
    assert_eq!(a.stack.readiness(c), POLLOUT);
    assert_eq!(b.stack.recv(s, &mut [0; 4]), Err(Errno::EAGAIN));
    a.stack.send(c, b"question").unwrap();
    a.stack.shutdown(c, SHUT_WR).unwrap();
    assert_eq!(a.stack.send(c, b"more"), Err(Errno::EPIPE));
    net.run(SECOND);
    assert_eq!(b.stack.readiness(s), POLLIN | POLLOUT);
    assert_eq!(drain(&b, s), (b"question".to_vec(), Ok(0)));
    b.stack.send(s, b"answer").unwrap();
    b.stack.close(s).unwrap();
    net.run(SECOND);
    assert_eq!(a.stack.readiness(c), POLLIN | POLLOUT | POLLHUP);
    assert_eq!(drain(&a, c), (b"answer".to_vec(), Ok(0)));
    // Long after both sides closed, the end is still an ordinary end.
    net.run(30 * SECOND);
    assert_eq!(drain(&a, c), (Vec::new(), Ok(0)));
    a.stack.close(c).unwrap();
    assert_eq!(a.stack.recv(c, &mut [0; 4]), Err(Errno::EBADF));
    assert_eq!(a.stack.close(c), Err(Errno::EBADF));
}

#[test]
fn data_is_kept_when_the_other_side_has_long_gone() {
    let (mut net, a, b) = Net::pair(Faults::NONE);
    let (c, s) = connection(&mut net, &a, &b, ip(2, 80));
    a.stack.shutdown(c, SHUT_WR).unwrap();
    net.run(SECOND);
    b.stack.send(s, b"last words").unwrap();
    b.stack.close(s).unwrap();
    // Past the TIME-WAIT of the client, which drops smoltcp's buffer.
    net.run(30 * SECOND);
    assert_eq!(drain(&a, c), (b"last words".to_vec(), Ok(0)));
}

#[test]
fn close_in_every_order() {
    let (mut net, a, b) = Net::pair(Faults::BAD);
    let listen = listener(&b, 80, 8);
    for order in 0..6 {
        let c = client(&a, ip(2, 80));
        let mut server = None;
        assert!(net.until(30 * SECOND, || {
            server = server.or_else(|| b.stack.accept(listen).ok().map(|(s, _)| s));
            server.is_some() && a.stack.connect_status(c).is_ok()
        }));
        let s = server.unwrap();
        match order {
            0 => {
                a.stack.close(c).unwrap();
                assert!(net.until(30 * SECOND, || b.stack.recv(s, &mut [0; 1]) == Ok(0)));
                b.stack.close(s).unwrap();
            }
            1 => {
                b.stack.close(s).unwrap();
                assert!(net.until(30 * SECOND, || a.stack.recv(c, &mut [0; 1]) == Ok(0)));
                a.stack.close(c).unwrap();
            }
            2 => {
                a.stack.close(c).unwrap();
                b.stack.close(s).unwrap();
            }
            3 => {
                a.stack.shutdown(c, SHUT_RDWR).unwrap();
                b.stack.shutdown(s, SHUT_RDWR).unwrap();
                net.run(5 * SECOND);
                assert_eq!(a.stack.recv(c, &mut [0; 1]), Ok(0));
                a.stack.close(c).unwrap();
                b.stack.close(s).unwrap();
            }
            4 => {
                // Close with data still on the way: it must arrive.
                let data = pattern(100_000, 9);
                assert_eq!(a.stack.send(c, &data), Ok(data.len()));
                a.stack.close(c).unwrap();
                let mut got = Vec::new();
                assert!(net.until(120 * SECOND, || {
                    let (more, end) = drain(&b, s);
                    got.extend(more);
                    end == Ok(0)
                }));
                assert!(got == data);
                b.stack.close(s).unwrap();
            }
            _ => {
                // Close with unread input: the sender must learn of the loss.
                a.stack.send(c, b"never read").unwrap();
                assert!(net.until(30 * SECOND, || b.stack.readiness(s) & POLLIN != 0));
                b.stack.close(s).unwrap();
                assert!(net.until(60 * SECOND, || a.stack.readiness(c) & POLLERR != 0));
                assert_eq!(a.stack.recv(c, &mut [0; 1]), Err(Errno::ECONNRESET));
                a.stack.close(c).unwrap();
            }
        }
        net.run(100 * SECOND);
        let left = a.stack.socket_list();
        assert!(left.is_empty(), "order {order}: {left:?}");
        assert_eq!(b.stack.socket_list().len(), 1, "order {order}");
        assert_eq!(a.stack.memory_used() + b.stack.memory_used(), 0);
    }
}

#[test]
fn closing_a_listener_or_a_pending_connect() {
    let (mut net, a, b) = Net::pair(Faults::NONE);
    let listen = listener(&b, 80, 4);
    let c = client(&a, ip(2, 80));
    net.run(SECOND);
    assert_eq!(a.stack.connect_status(c), Ok(()));
    assert_eq!(b.stack.readiness(listen), POLLIN);
    // Never accepted, so it is reset.
    b.stack.close(listen).unwrap();
    assert!(net.until(5 * SECOND, || a.stack.readiness(c) & POLLERR != 0));
    assert_eq!(a.stack.send(c, b"x"), Err(Errno::ECONNRESET));
    a.stack.close(c).unwrap();

    // The port is free again.
    let listen = listener(&b, 80, 4);
    let c = client(&a, ip(2, 80));
    a.stack.close(c).unwrap();
    let c2 = client(&a, ip(2, 80));
    a.stack.shutdown(c2, SHUT_RDWR).unwrap();
    assert_eq!(a.stack.connect_status(c2), Err(Errno::ECONNABORTED));
    a.stack.close(c2).unwrap();
    net.run(SECOND);
    assert_eq!(b.stack.accept(listen), Err(Errno::EAGAIN));
    assert!(a.stack.socket_list().is_empty());
    assert_eq!(a.stack.memory_used() + b.stack.memory_used(), 0);
}

#[test]
fn a_program_that_waits_for_events_gets_all_of_them() {
    // Like the kernel, this only tries again after the socket was reported.
    let (mut net, a, b) = Net::pair(Faults {
        delay_us: 100,
        ..Faults::NONE
    });
    let listen = listener(&b, 80, 4);
    let c = client(&a, ip(2, 80));
    let data = pattern(1 << 20, 4);
    let (mut server, mut sent, mut got) = (None, 0, Vec::new());
    let (mut send_blocked, mut recv_blocked, mut accept_blocked) = (true, false, false);
    let done = net.until(60 * SECOND, || {
        if (!send_blocked || a.events.take(c)) && sent < data.len() {
            send_blocked = false;
            match a.stack.send(c, &data[sent..]) {
                Ok(n) => sent += n,
                Err(e) => {
                    assert!(matches!(e, Errno::EAGAIN), "{e:?}");
                    send_blocked = true;
                }
            }
        }
        match server {
            None => {
                if !accept_blocked || b.events.take(listen) {
                    server = b.stack.accept(listen).ok().map(|(s, _)| s);
                    accept_blocked = server.is_none();
                }
            }
            Some(s) => {
                if !recv_blocked || b.events.take(s) {
                    let mut buffer = [0; 3000];
                    recv_blocked = false;
                    match b.stack.recv(s, &mut buffer) {
                        Ok(n) => got.extend_from_slice(&buffer[..n]),
                        Err(_) => recv_blocked = true,
                    }
                }
            }
        }
        got.len() == data.len()
    });
    assert!(done, "sent {sent}, got {}", got.len());
    assert!(got == data);
}

#[test]
fn socket_states_and_argument_checks() {
    let (mut net, a, b) = Net::pair(Faults::NONE);
    let s = a.stack.socket(SOCK_STREAM).unwrap();
    assert_eq!(a.stack.socket(9), Err(Errno::EPROTONOSUPPORT));
    assert_eq!(a.stack.accept(s), Err(Errno::EINVAL));
    assert_eq!(a.stack.send(s, b"x"), Err(Errno::ENOTCONN));
    assert_eq!(a.stack.recv(s, &mut [0; 1]), Err(Errno::ENOTCONN));
    assert_eq!(a.stack.shutdown(s, SHUT_WR), Err(Errno::ENOTCONN));
    assert_eq!(a.stack.shutdown(s, 7), Err(Errno::EINVAL));
    assert_eq!(a.stack.peer_address(s), Err(Errno::ENOTCONN));
    assert_eq!(a.stack.bind(s, &ip(2, 80)), Err(Errno::EADDRNOTAVAIL));
    let wrong = SockAddr {
        family: 1,
        ..local(80)
    };
    assert_eq!(a.stack.bind(s, &wrong), Err(Errno::EAFNOSUPPORT));
    a.stack.bind(s, &local(0)).unwrap();
    let port = a.stack.local_address(s).unwrap().port;
    assert!(port >= 49152);
    assert_eq!(a.stack.bind(s, &local(0)), Err(Errno::EINVAL));
    let other = a.stack.socket(SOCK_STREAM).unwrap();
    assert_eq!(a.stack.bind(other, &local(port)), Err(Errno::EADDRINUSE));
    a.stack.listen(s, 1).unwrap();
    assert_eq!(a.stack.connect(s, &local(80)), Err(Errno::EOPNOTSUPP));
    let selfish = a.stack.socket(SOCK_STREAM).unwrap();
    a.stack.bind(selfish, &local(5000)).unwrap();
    assert_eq!(
        a.stack.connect(selfish, &local(5000)),
        Err(Errno::ECONNREFUSED)
    );
    a.stack.close(selfish).unwrap();
    assert_eq!(a.stack.send(s, b"x"), Err(Errno::ENOTCONN));

    // Listening on one address does not answer on another.
    let c = client(&b, ip(1, port));
    assert!(net.until(5 * SECOND, || b.stack.connect_status(c)
        == Err(Errno::ECONNREFUSED)));
    let c = client(&a, local(port));
    let mut server = None;
    assert!(net.until(SECOND, || {
        server = server.or_else(|| a.stack.accept(s).ok().map(|(s, _)| s));
        server.is_some()
    }));
    let server = server.unwrap();
    assert_eq!(a.stack.connect(c, &local(port)), Err(Errno::EISCONN));
    assert_eq!(a.stack.peer_address(c).unwrap().port, port);
    assert_eq!(
        a.stack.peer_address(server).unwrap(),
        a.stack.local_address(c).unwrap()
    );
    a.stack.set_owner(server, 42).unwrap();
    assert!(a.stack.socket_list().iter().any(|i| i.pid == 42));
    a.stack.set_option(c, SO_NODELAY, 1).unwrap();
    assert_eq!(a.stack.option(c, SO_NODELAY), Ok(1));
    a.stack.set_option(c, SO_KEEPALIVE, 5).unwrap();
    assert_eq!(a.stack.option(c, SO_KEEPALIVE), Ok(5));
    assert_eq!(a.stack.set_option(c, 99, 1), Err(Errno::EINVAL));

    // SHUT_RD: nothing more is read, and the sender is not blocked.
    a.stack.shutdown(server, SHUT_RD).unwrap();
    assert_eq!(a.stack.recv(server, &mut [0; 1]), Ok(0));
    let mut sent = 0;
    let chunk = [7; 4096];
    assert!(net.until(30 * SECOND, || {
        while let Ok(n) = a.stack.send(c, &chunk) {
            sent += n;
            if sent > 1 << 20 {
                return true;
            }
        }
        false
    }));
}

#[test]
fn reuse_of_a_port_in_time_wait() {
    let (mut net, a, b) = Net::pair(Faults::NONE);
    let (c, s) = connection(&mut net, &a, &b, ip(2, 80));
    b.stack.close(s).unwrap();
    net.run(SECOND);
    a.stack.close(c).unwrap();
    net.run(SECOND);
    let again = b.stack.socket(SOCK_STREAM).unwrap();
    assert_eq!(b.stack.bind(again, &ip(2, 80)), Err(Errno::EADDRINUSE));
    b.stack.set_option(again, SO_REUSEADDR, 1).unwrap();
    b.stack.bind(again, &ip(2, 80)).unwrap();
    b.stack.listen(again, 1).unwrap();
}

#[test]
fn a_silent_peer_ends_the_connection() {
    let (mut net, a, b) = Net::pair(Faults::NONE);
    let (c, _s) = connection(&mut net, &a, &b, ip(2, 80));
    let (quiet, _s2) = connection(&mut net, &a, &b, ip(2, 81));
    let (alive, _s3) = connection(&mut net, &a, &b, ip(2, 82));
    a.stack.set_option(alive, SO_KEEPALIVE, 3).unwrap();
    net.run(400 * SECOND);
    assert_eq!(a.stack.readiness(alive), POLLOUT, "keepalive answered");
    net.wire.set_link(b.port, false);
    a.stack.send(c, b"anyone there").unwrap();
    assert!(net.until(200 * SECOND, || a.stack.readiness(c) & POLLERR != 0));
    assert_eq!(a.stack.recv(c, &mut [0; 1]), Err(Errno::ETIMEDOUT));
    assert_eq!(a.stack.recv(alive, &mut [0; 1]), Err(Errno::ETIMEDOUT));
    // Without data or keepalive there is nothing to notice.
    assert_eq!(a.stack.readiness(quiet), POLLOUT);
}

#[test]
fn memory_is_bounded() {
    let mut net = Net::new(Faults::NONE);
    let config = Config {
        max_memory: 1 << 20,
        max_sockets: 8,
        ..Config::default()
    };
    let a = net.add_with(config);
    let b = net.add_fixed(2);
    fix(&a, 1);
    net.run(1_000);
    let listen = listener(&b, 80, 16);
    let mut sockets = Vec::new();
    let mut failed = None;
    for _ in 0..7 {
        let s = a.stack.socket(SOCK_STREAM).unwrap();
        match a.stack.connect(s, &ip(2, 80)) {
            Err(Errno::EINPROGRESS) => {}
            other => failed = Some(other),
        }
        sockets.push(s);
        assert!(a.stack.memory_used() <= 1 << 20);
    }
    assert_eq!(failed, Some(Err(Errno::ENOBUFS)));
    a.stack.socket(SOCK_STREAM).unwrap();
    assert_eq!(a.stack.socket(SOCK_STREAM), Err(Errno::ENFILE));
    for s in sockets {
        a.stack.close(s).unwrap();
    }
    net.run(100 * SECOND);
    assert_eq!(a.stack.memory_used(), 0);
    let _ = listen;
}

#[test]
fn a_reader_that_pauses_keeps_its_connection() {
    let (mut net, a, b) = Net::pair(Faults::NONE);
    let (c, s) = connection(&mut net, &a, &b, ip(2, 80));
    let data = pattern(1 << 20, 11);
    let mut sent = 0;
    net.until(SECOND, || {
        while let Ok(n) = a.stack.send(c, &data[sent..]) {
            sent += n;
        }
        false
    });
    assert!(sent > 128 << 10 && sent < data.len(), "{sent}");
    assert_eq!(a.stack.readiness(c), 0);
    // Far longer than the timeout for a silent peer.
    net.run(900 * SECOND);
    assert_eq!(a.stack.readiness(c), 0);
    let mut up = Vec::new();
    assert!(net.until(300 * SECOND, || {
        while sent < data.len() {
            let Ok(n) = a.stack.send(c, &data[sent..]) else {
                break;
            };
            sent += n;
        }
        up.extend(drain(&b, s).0);
        up.len() == data.len()
    }));
    assert!(up == data);
}

#[test]
fn a_cable_pulled_in_the_middle_of_a_transfer() {
    let (mut net, a, b) = Net::pair(Faults::NONE);
    let (c, s) = connection(&mut net, &a, &b, ip(2, 80));
    let mut up = Flow::new(&a, c, &b, s, pattern(8 << 20, 12));
    assert!(net.until(10 * SECOND, || {
        up.step();
        up.progress().1 > 1 << 20
    }));
    net.wire.set_link(b.port, false);
    net.until(20 * SECOND, || up.step());
    assert!(!up.finished);
    net.wire.set_link(b.port, true);
    assert!(net.until(200 * SECOND, || up.step()), "{:?}", up.progress());
}

/// A stack with nothing to do must let the processor sleep.
#[test]
fn an_idle_stack_sleeps() {
    let (mut net, a, b) = Net::pair(Faults::NONE);
    let (c, s) = connection(&mut net, &a, &b, ip(2, 80));
    let _listen = listener(&b, 81, 4);
    a.stack.send(c, b"x").unwrap();
    net.run(5 * SECOND);
    assert_eq!(drain(&b, s).0, b"x");
    // Things that wait for an answer that never comes.
    let _pending = client(&a, ip(77, 80));
    let lost = udp(&a, 0);
    a.stack.send_to(lost, b"x", Some(&ip(78, 9))).unwrap();
    net.run(SECOND);
    for host in [&a, &b] {
        let mut now = net.wire.now();
        let mut polls = 0;
        let end = now + 10 * SECOND;
        while now < end {
            now = host.stack.poll(now).max(now);
            net.wire.set_now(now);
            polls += 1;
            assert!(polls < 200, "busy at {now}");
        }
    }
}

/// Kernel threads have 32 KiB of stack. The test itself and the simulated
/// card need some too, so this also leaves a margin.
#[test]
#[cfg_attr(debug_assertions, ignore = "run with --release, like the kernel")]
fn works_on_a_small_stack() {
    std::thread::Builder::new()
        .stack_size(24 << 10)
        .spawn(|| {
            let (mut net, a, b) = Net::pair(Faults::BAD);
            let (c, s) = connection(&mut net, &a, &b, ip(2, 80));
            let data = pattern(64 << 10, 1);
            let (mut sent, mut received) = (0, 0);
            assert!(net.until(300 * SECOND, || {
                sent += a.stack.send(c, &data[sent..]).unwrap_or(0);
                let mut buffer = [0; 1024];
                while let Ok(n) = b.stack.recv(s, &mut buffer) {
                    assert!(buffer[..n] == data[received..received + n]);
                    received += n;
                }
                received == data.len()
            }));
            let ping = a.stack.socket(fe_abi::net::SOCK_PING).unwrap();
            let request = [8, 0, 0, 0, 0, 0, 0, 1];
            a.stack.send_to(ping, &request, Some(&ip(2, 0))).unwrap();
            udp(&b, 7);
            let sender = udp(&a, 0);
            let datagram = pattern(4000, 2);
            a.stack.send_to(sender, &datagram, Some(&ip(2, 7))).unwrap();
            a.stack.close(c).unwrap();
            net.run(20 * SECOND);
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn accept_enforces_max_sockets() {
    let mut net = Net::new(Faults::NONE);
    let server = net.add_with(Config {
        max_sockets: 2,
        ..Config::default()
    });
    let client = net.add_fixed(1);
    fix(&server, 2);
    net.run(1_000);

    let l = listener(&server, 80, 4);
    let c1 = client.stack.socket(SOCK_STREAM).unwrap();
    let _ = client.stack.connect(c1, &ip(2, 80));
    let mut s1 = None;
    assert!(net.until(5 * SECOND, || {
        if let Ok((s, _)) = server.stack.accept(l) {
            s1 = Some(s);
            true
        } else {
            false
        }
    }));
    // Server now holds 2 user sockets (listener + s1) == max_sockets.
    let c2 = client.stack.socket(SOCK_STREAM).unwrap();
    let _ = client.stack.connect(c2, &ip(2, 80));
    net.run(SECOND);
    assert_eq!(server.stack.accept(l), Err(Errno::ENFILE));
    // Closing s1 frees a slot so the waiting connection can be accepted.
    server.stack.close(s1.unwrap()).unwrap();
    let (s2, _) = server.stack.accept(l).unwrap();
    server.stack.close(s2).unwrap();
    server.stack.close(l).unwrap();
    client.stack.close(c1).unwrap();
    client.stack.close(c2).unwrap();
}

#[test]
fn leftover_bytes_stay_accounted_until_read_or_closed() {
    let (mut net, a, b) = Net::pair(Faults::NONE);
    let (c, s) = connection(&mut net, &a, &b, ip(2, 80));
    let payload = pattern(16 << 10, 7);
    let mut sent = 0;
    assert!(net.until(5 * SECOND, || {
        sent += a.stack.send(c, &payload[sent..]).unwrap_or(0);
        sent == payload.len()
    }));
    a.stack.close(c).unwrap();
    // Close our write half too so the connection finishes and detaches while unread data stays in leftover.
    b.stack.shutdown(s, SHUT_WR).unwrap();
    net.run(180 * SECOND);
    assert_eq!(b.stack.memory_used(), payload.len());
    let mut got = Vec::new();
    let mut buf = [0u8; 4096];
    while let Ok(n) = b.stack.recv(s, &mut buf) {
        if n == 0 {
            break;
        }
        got.extend_from_slice(&buf[..n]);
    }
    assert_eq!(got, payload);
    assert_eq!(b.stack.memory_used(), 0);
    b.stack.close(s).unwrap();
}
