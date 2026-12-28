use super::*;
use crate::Errno;
use crate::io::{BufRead, BufReader, Read, Write};
use crate::poll::{AsFd, OwnedFd, POLLIN, pollfd};
use crate::thread;
use crate::time::{Duration, Instant};
use alloc::string::String;
use alloc::vec::Vec;

#[test]
fn tcp_echo_with_half_close() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (mut stream, peer) = listener.accept().unwrap();
        assert_eq!(peer, stream.peer_addr().unwrap());
        let mut all = Vec::new();
        stream.read_to_end(&mut all).unwrap();
        stream.write_all(&all).unwrap();
    });
    let mut client = TcpStream::connect(addr).unwrap();
    client.set_nodelay(true).unwrap();
    client.set_keepalive(Some(Duration::from_secs(60))).unwrap();
    assert_eq!(client.peer_addr(), Ok(addr));
    client.write_all(b"ping pong").unwrap();
    client.shutdown(Shutdown::Write).unwrap();
    let mut back = String::new();
    client.read_to_string(&mut back).unwrap();
    assert_eq!(back, "ping pong");
    server.join().unwrap();
}

#[test]
fn time_limits_and_nonblocking_sockets() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    assert_eq!(listener.accept().err(), Some(Errno::EAGAIN));
    let addr = listener.local_addr().unwrap();
    let mut client = TcpStream::connect_timeout(&addr, Duration::from_secs(5)).unwrap();
    listener.set_nonblocking(false).unwrap();
    let (server, _) = listener.accept().unwrap();

    let mut buf = [0; 16];
    let limit = Duration::from_millis(40);
    client.set_read_timeout(Some(limit)).unwrap();
    assert_eq!(client.read_timeout(), Ok(Some(limit)));
    assert_eq!(
        client.set_read_timeout(Some(Duration::ZERO)),
        Err(Errno::EINVAL)
    );
    let start = Instant::now();
    assert_eq!(client.read(&mut buf), Err(Errno::EAGAIN));
    assert!(start.elapsed() >= limit);

    // A full send buffer runs into the write limit.
    client.set_write_timeout(Some(limit)).unwrap();
    let block = alloc::vec![0; 1 << 20];
    let error = loop {
        if let Err(e) = client.write_all(&block) {
            break e;
        }
    };
    assert_eq!(error, Errno::EAGAIN);

    // The clone shares the limits.
    let mut clone = client.try_clone().unwrap();
    clone.set_read_timeout(None).unwrap();
    assert_eq!(client.read_timeout(), Ok(None));
    client.set_write_timeout(None).unwrap();
    client.set_nonblocking(true).unwrap();
    assert_eq!(clone.read(&mut buf), Err(Errno::EAGAIN));
    client.set_nonblocking(false).unwrap();
    let t = thread::spawn(move || {
        thread::sleep(Duration::from_millis(20));
        (&server).write_all(b"late").unwrap();
        server
    });
    assert_eq!(clone.read(&mut buf), Ok(4));
    drop(t.join().unwrap());
}

#[test]
fn connecting_to_nothing_is_refused() {
    // A port that was free a moment ago.
    let addr = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    assert_eq!(TcpStream::connect(addr).err(), Some(Errno::ECONNREFUSED));
    assert_eq!(
        TcpStream::connect_timeout(&addr, Duration::from_secs(2)).err(),
        Some(Errno::ECONNREFUSED)
    );
    assert_eq!(
        TcpStream::connect("[::1]:1").err(),
        Some(Errno::EAFNOSUPPORT)
    );
    assert_eq!(TcpStream::connect("nocolon").err(), Some(Errno::EINVAL));
}

#[test]
fn udp_datagrams_and_poll() {
    let a = UdpSocket::bind("127.0.0.1:0").unwrap();
    let b = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let b_addr = b.local_addr().unwrap();
    let mut fds = [pollfd(&b, POLLIN)];
    assert_eq!(
        crate::poll::poll(&mut fds, Some(Duration::from_millis(10))),
        Ok(0)
    );
    assert_eq!(a.send_to(b"one", b_addr), Ok(3));
    assert_eq!(
        crate::poll::poll(&mut fds, Some(Duration::from_secs(5))),
        Ok(1)
    );
    assert_eq!(fds[0].revents, POLLIN);
    let mut buf = [0; 16];
    assert_eq!(b.recv_from(&mut buf), Ok((3, a.local_addr().unwrap())));
    a.connect(b_addr).unwrap();
    b.connect(a.local_addr().unwrap()).unwrap();
    a.send(b"two").unwrap();
    assert_eq!(b.recv(&mut buf), Ok(3));
    assert_eq!(&buf[..3], b"two");
    a.set_broadcast(true).unwrap();
    a.set_ttl(7).unwrap();
    assert_eq!(
        a.join_multicast_v4(&Ipv4Addr::new(10, 0, 0, 1), &Ipv4Addr::UNSPECIFIED),
        Err(Errno::EINVAL)
    );
}

#[test]
fn multicast_group_can_be_joined() {
    let socket = UdpSocket::bind_reuse("0.0.0.0:0").unwrap();
    // Without a network interface there is nothing to join on.
    match socket.join_multicast_v4(&Ipv4Addr::new(224, 0, 0, 251), &Ipv4Addr::UNSPECIFIED) {
        Ok(()) | Err(Errno::ENODEV) => {}
        Err(e) => panic!("{e}"),
    }
}

#[test]
fn ping_the_loopback_address() {
    let socket = match PingSocket::new() {
        Ok(s) => s,
        // The laptop does not allow ping sockets for this user.
        Err(Errno::EACCES) => return,
        Err(e) => panic!("{e}"),
    };
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    // Echo request: type 8, code 0, checksum, id, sequence, payload.
    let mut message = [8, 0, 0, 0, 0, 0, 0, 1, b'h', b'i'];
    let sum: u32 = message
        .chunks(2)
        .map(|c| u32::from(u16::from_be_bytes([c[0], c[1]])))
        .sum();
    let sum = !((sum & 0xFFFF) + (sum >> 16)) as u16;
    message[2..4].copy_from_slice(&sum.to_be_bytes());
    socket.send_to(&message, Ipv4Addr::LOCALHOST).unwrap();
    let mut buf = [0; 64];
    let (n, from) = socket.recv_from(&mut buf).unwrap();
    assert_eq!(from, Ipv4Addr::LOCALHOST);
    assert_eq!((buf[0], &buf[8..n]), (0, &b"hi"[..]));
}

fn local_name() -> String {
    alloc::format!("ulib-test-{:x}", crate::rand::u64())
}

#[test]
fn local_sockets_by_name() {
    let name = local_name();
    assert_eq!(LocalStream::connect(&name).err(), Some(Errno::ECONNREFUSED));
    let listener = LocalListener::bind(&name).unwrap();
    assert_eq!(LocalListener::bind(&name).err(), Some(Errno::EADDRINUSE));
    let mut client = LocalStream::connect(&name).unwrap();
    // The probe of the second bind is in the queue before the client.
    let (probe, _) = listener.accept().unwrap();
    drop(probe);
    let (server, _) = listener.accept().unwrap();
    assert_eq!(server.peer_uid(), Ok(crate::process::getuid()));
    assert_eq!(client.peer_uid(), Ok(crate::process::getuid()));
    client.write_all(b"hello\n").unwrap();
    let mut line = String::new();
    BufReader::new(&server).read_line(&mut line).unwrap();
    assert_eq!(line, "hello\n");
    drop(server);
    assert_eq!(client.read(&mut [0; 4]), Ok(0));
    assert_eq!(client.write_all(b"x"), Err(Errno::EPIPE));

    drop(listener);
    assert_eq!(LocalStream::connect(&name).err(), Some(Errno::ECONNREFUSED));
}

#[test]
fn a_left_over_name_is_taken_over() {
    let name = local_name();
    let listener = LocalListener::bind(&name).unwrap();
    let clone = listener.try_clone().unwrap();
    drop(listener);
    // Still in use by the clone.
    LocalStream::connect(&name).unwrap();
    // What a killed server leaves behind: the file without anyone listening.
    let path = crate::back::local_path(&name).unwrap();
    let kept = path.clone() + ".kept";
    crate::fs::hard_link(&path, &kept).unwrap();
    drop(clone);
    crate::fs::rename(&kept, &path).unwrap();
    let again = LocalListener::bind(&name).unwrap();
    LocalStream::connect(&name).unwrap();
    drop(again);
    assert!(!crate::fs::exists(&path));
}

#[test]
fn a_busy_server_keeps_its_name() {
    let name = local_name();
    let listener = LocalListener::bind(&name).unwrap();
    // More connections than the queue holds, none of them accepted.
    let waiting: Vec<LocalStream> = (0..129)
        .map(|_| LocalStream::connect(&name).unwrap())
        .collect();
    let (done, answer) = crate::sync::mpsc::channel();
    let second = name.clone();
    thread::spawn(move || done.send(LocalListener::bind(&second).err()));
    // A second server must be turned away, not wait for the queue to move.
    let answer = answer.recv_timeout(Duration::from_secs(5));
    drop(waiting);
    drop(listener);
    assert_eq!(answer, Ok(Some(Errno::EADDRINUSE)));
}

#[test]
fn a_time_limit_does_not_follow_the_descriptor() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    // Handed on, for example to a child, it must block like any other.
    let fd = OwnedFd::from(client);
    assert_eq!(nonblocking(&fd), 0);
    // Unless that was asked for.
    let client = TcpStream::from(fd);
    client.set_nonblocking(true).unwrap();
    assert_ne!(nonblocking(&OwnedFd::from(client)), 0);
}

fn nonblocking(fd: &OwnedFd) -> u32 {
    let flags = crate::back::fdflags(fd.as_raw_fd(), 0, 0).unwrap();
    flags & crate::abi::fs::open::NONBLOCK
}

#[test]
fn local_names_are_checked() {
    for bad in ["", "a/b", "..", "a\0"] {
        assert_eq!(
            LocalListener::bind(bad).err(),
            Some(Errno::EINVAL),
            "{bad:?}"
        );
    }
    assert_eq!(
        LocalStream::connect(&"n".repeat(53)).err(),
        Some(Errno::ENAMETOOLONG)
    );
}

#[test]
fn interfaces_and_sockets_of_the_laptop() {
    let all = interfaces().unwrap();
    let lo = all
        .iter()
        .find(|n| n.flags & NETIF_LOOPBACK != 0)
        .expect("no loopback interface");
    assert_eq!((lo.ip, lo.prefix), ([127, 0, 0, 1], 8));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    assert!(
        socket_list()
            .unwrap()
            .iter()
            .any(|s| s.local.port == port && s.state == TcpState::Listen)
    );
    let config = NetConfig::default();
    assert_eq!(configure(&config), Err(Errno::EOPNOTSUPP));
    let bad = NetConfig {
        prefix: 33,
        ..NetConfig::default()
    };
    assert_eq!(configure(&bad), Err(Errno::EINVAL));
}
