//! Finding the addresses of a name: the hosts file, then multicast DNS for
//! names ending in `.local`, otherwise the DNS servers of the interfaces.

use alloc::vec::Vec;
use core::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4};
use core::time::Duration;

use super::dns::{self, Answer, Name};
use super::socket::{TcpStream, UdpSocket};
use crate::io::{Read, Write};
use crate::time::Instant;
use crate::{Errno, Result, back};

const DNS_PORT: u16 = 53;
const MDNS_GROUP: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(224, 0, 0, 251), 5353);
const HOSTS: &str = "/etc/hosts";
/// How long each round of questions waits. Lost packets are asked for again.
const ROUNDS: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(3),
];
/// Datagrams that are not the answer are ignored, but not without end.
const STRAY_MAX: usize = 64;

/// The IPv4 addresses of a host name. An address written as numbers is
/// returned as it is.
///
/// `ENOENT`: there is no such name or it has no IPv4 address. `ETIMEDOUT`: no
/// answer came. `ENETUNREACH`: no DNS server is known.
pub fn lookup_host(name: &str) -> Result<Vec<Ipv4Addr>> {
    if let Ok(ip) = name.parse::<Ipv4Addr>() {
        return Ok(alloc::vec![ip]);
    }
    if name.parse::<Ipv6Addr>().is_ok() {
        return Err(Errno::EAFNOSUPPORT);
    }
    let wire = dns::encode_name(name).ok_or(Errno::EINVAL)?;
    let name = name.strip_suffix('.').unwrap_or(name);
    // A missing hosts file only means there is nothing in it.
    let listed = crate::fs::read(HOSTS)
        .map(|hosts| from_hosts(&hosts, name))
        .unwrap_or_default();
    if !listed.is_empty() {
        return Ok(listed);
    }
    if name.eq_ignore_ascii_case("localhost") {
        return Ok(alloc::vec![Ipv4Addr::LOCALHOST]);
    }
    let local = name
        .rsplit_once('.')
        .is_some_and(|(_, last)| last.eq_ignore_ascii_case("local"));
    if local {
        multicast(MDNS_GROUP, &wire, &ROUNDS)
    } else {
        let servers: Vec<SocketAddrV4> = back::dns_servers()?
            .into_iter()
            .map(|ip| SocketAddrV4::new(ip.into(), DNS_PORT))
            .collect();
        ask_servers(&servers, &wire, &ROUNDS)
    }
}

/// The addresses that a hosts file gives for `name`.
fn from_hosts(hosts: &[u8], name: &str) -> Vec<Ipv4Addr> {
    let mut found = Vec::new();
    for line in hosts.split(|&b| b == b'\n') {
        let line = line.split(|&b| b == b'#').next().unwrap_or_default();
        let Ok(line) = core::str::from_utf8(line) else {
            continue;
        };
        let mut words = line.split_whitespace();
        let Some(Ok(ip)) = words.next().map(str::parse::<Ipv4Addr>) else {
            continue;
        };
        if words.any(|w| w.trim_end_matches('.').eq_ignore_ascii_case(name)) && !found.contains(&ip)
        {
            found.push(ip);
        }
    }
    found
}

fn random_id() -> u16 {
    crate::rand::u64() as u16
}

/// Receive until `deadline`, handing every datagram to `accept` until it
/// returns something. `None` when the time is up.
fn listen<T>(
    socket: &UdpSocket,
    deadline: Instant,
    mut accept: impl FnMut(&[u8], SocketAddr) -> Option<T>,
) -> Result<Option<T>> {
    let mut buf = alloc::vec![0; 4096];
    let mut strays = 0;
    while strays < STRAY_MAX {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        socket.set_read_timeout(Some(left))?;
        match socket.recv_from(&mut buf) {
            Ok((n, from)) => {
                if let Some(value) = accept(&buf[..n.min(buf.len())], from) {
                    return Ok(Some(value));
                }
                strays += 1;
            }
            Err(Errno::EAGAIN) => break,
            Err(Errno::EINTR) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(None)
}

/// One question to one server over UDP.
fn ask_udp(server: SocketAddrV4, name: &Name, wait: Duration) -> Result<Answer> {
    // A new socket each time gives a new source port. With the random number
    // that makes a forged answer hard to aim, and `connect` drops datagrams
    // from anyone else.
    let socket = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0))?;
    socket.connect(server)?;
    let id = random_id();
    socket.send(&dns::query(id, name, false))?;
    listen(&socket, Instant::now() + wait, |msg, _| {
        dns::parse(msg, id, name, false)
    })?
    .ok_or(Errno::ETIMEDOUT)
}

/// The same over TCP, for answers that do not fit a datagram.
fn ask_tcp(server: SocketAddrV4, name: &Name, wait: Duration) -> Result<Answer> {
    let deadline = Instant::now() + wait;
    let mut stream = TcpStream::connect_timeout(&server.into(), wait)?;
    stream.set_write_timeout(Some(wait))?;
    let id = random_id();
    let query = dns::query(id, name, false);
    let mut framed = Vec::with_capacity(query.len() + 2);
    framed.extend_from_slice(&(query.len() as u16).to_be_bytes());
    framed.extend_from_slice(&query);
    stream.write_all(&framed)?;

    // The limit is for the whole answer, so that a server cannot keep us
    // waiting by sending a byte now and then.
    let mut read_all = |mut buf: &mut [u8]| -> Result<()> {
        while !buf.is_empty() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Errno::ETIMEDOUT);
            }
            stream.set_read_timeout(Some(left))?;
            match stream.read(buf) {
                Ok(0) => return Err(Errno::EPROTO),
                Ok(n) => buf = &mut buf[n..],
                Err(Errno::EINTR) => {}
                Err(Errno::EAGAIN) => return Err(Errno::ETIMEDOUT),
                Err(e) => return Err(e),
            }
        }
        Ok(())
    };
    let mut length = [0; 2];
    read_all(&mut length)?;
    let mut answer = alloc::vec![0; usize::from(u16::from_be_bytes(length))];
    read_all(&mut answer)?;
    dns::parse(&answer, id, name, false).ok_or(Errno::EPROTO)
}

/// Ask the servers in turn, in rounds with growing patience.
fn ask_servers(
    servers: &[SocketAddrV4],
    name: &Name,
    rounds: &[Duration],
) -> Result<Vec<Ipv4Addr>> {
    if servers.is_empty() {
        return Err(Errno::ENETUNREACH);
    }
    let mut error = Errno::ETIMEDOUT;
    for &wait in rounds {
        for &server in servers {
            let answer = match ask_udp(server, name, wait) {
                Ok(Answer::Truncated(partial)) => match ask_tcp(server, name, wait) {
                    Ok(Answer::Truncated(more)) => Ok(Answer::Found(more)),
                    Err(_) if !partial.is_empty() => Ok(Answer::Found(partial)),
                    other => other,
                },
                other => other,
            };
            match answer {
                Ok(Answer::Found(addresses)) if addresses.is_empty() => return Err(Errno::ENOENT),
                Ok(Answer::Found(addresses)) => return Ok(addresses),
                Ok(Answer::NoSuchName) => return Err(Errno::ENOENT),
                Ok(Answer::Refused | Answer::Truncated(_)) => error = Errno::EIO,
                Err(e) => error = e,
            }
        }
    }
    Err(error)
}

/// Ask everyone on the local network. The answer comes from whoever owns the
/// name, so the socket cannot be connected.
fn multicast(group: SocketAddrV4, name: &Name, rounds: &[Duration]) -> Result<Vec<Ipv4Addr>> {
    let socket = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0))?;
    socket.set_ttl(255)?;
    for &wait in rounds {
        let id = random_id();
        socket.send_to(&dns::query(id, name, true), group)?;
        let found = listen(&socket, Instant::now() + wait, |msg, from| {
            // Responders answer from the mDNS port.
            if from.port() != group.port() {
                return None;
            }
            match dns::parse(msg, id, name, true)? {
                Answer::Found(a) | Answer::Truncated(a) if !a.is_empty() => Some(a),
                _ => None,
            }
        })?;
        if let Some(addresses) = found {
            return Ok(addresses);
        }
    }
    Err(Errno::ETIMEDOUT)
}

#[cfg(test)]
mod tests {
    use super::super::dns::tests::response;
    use super::super::socket::TcpListener;
    use super::*;
    use crate::thread;

    const SHORT: [Duration; 2] = [Duration::from_millis(150), Duration::from_millis(400)];

    fn loopback() -> (UdpSocket, SocketAddrV4) {
        let s = UdpSocket::bind("127.0.0.1:0").unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let SocketAddr::V4(a) = s.local_addr().unwrap() else {
            panic!("not IPv4")
        };
        (s, a)
    }

    fn id_of(query: &[u8]) -> u16 {
        u16::from_be_bytes([query[0], query[1]])
    }

    fn answer(id: u16, name: &[u8], flags: u16, last: u8) -> Vec<u8> {
        response(
            id,
            flags,
            Some(name),
            &[(&[0xC0, 12], 1, &[10, 1, 2, last])],
        )
    }

    #[test]
    fn hosts_file_lines() {
        let hosts = b"# comment\n127.0.0.1 localhost\n::1 localhost\n\
                      10.0.0.5  Printer printer.lan # the printer\n\
                      \xff\xfe junk\n10.0.0.6 printer\nnot-an-address printer\n";
        assert_eq!(
            from_hosts(hosts, "PRINTER"),
            [Ipv4Addr::new(10, 0, 0, 5), Ipv4Addr::new(10, 0, 0, 6)]
        );
        assert_eq!(
            from_hosts(hosts, "printer.lan"),
            [Ipv4Addr::new(10, 0, 0, 5)]
        );
        assert!(from_hosts(hosts, "comment").is_empty());
    }

    #[test]
    fn numbers_and_nonsense_need_no_network() {
        assert_eq!(
            lookup_host("192.0.2.1").unwrap(),
            [Ipv4Addr::new(192, 0, 2, 1)]
        );
        assert_eq!(lookup_host("::1"), Err(Errno::EAFNOSUPPORT));
        assert_eq!(lookup_host("bad name"), Err(Errno::EINVAL));
        assert_eq!(lookup_host(""), Err(Errno::EINVAL));
        assert!(
            lookup_host("localhost")
                .unwrap()
                .contains(&Ipv4Addr::LOCALHOST)
        );
    }

    #[test]
    fn asks_again_and_ignores_forgeries() {
        let (server, addr) = loopback();
        let name = dns::encode_name("x.example").unwrap();
        let wire = name.clone();
        let t = thread::spawn(move || {
            let mut buf = [0; 512];
            // The first question gets lost.
            server.recv_from(&mut buf).unwrap();
            let (n, from) = server.recv_from(&mut buf).unwrap();
            let id = id_of(&buf[..n]);
            server.send_to(b"garbage", from).unwrap();
            let forged = answer(id.wrapping_add(1), &wire, 0x8180, 66);
            server.send_to(&forged, from).unwrap();
            server.send_to(&answer(id, &wire, 0x8180, 7), from).unwrap();
        });
        assert_eq!(
            ask_servers(&[addr], &name, &SHORT),
            Ok(alloc::vec![Ipv4Addr::new(10, 1, 2, 7)])
        );
        t.join().unwrap();
    }

    #[test]
    fn no_such_name_and_silence() {
        let (server, addr) = loopback();
        let name = dns::encode_name("no.example").unwrap();
        let wire = name.clone();
        let t = thread::spawn(move || {
            let mut buf = [0; 512];
            let (n, from) = server.recv_from(&mut buf).unwrap();
            let m = response(id_of(&buf[..n]), 0x8183, Some(&wire), &[]);
            server.send_to(&m, from).unwrap();
        });
        assert_eq!(ask_servers(&[addr], &name, &SHORT), Err(Errno::ENOENT));
        t.join().unwrap();

        let (_silent, addr) = loopback();
        let start = Instant::now();
        assert_eq!(ask_servers(&[addr], &name, &SHORT), Err(Errno::ETIMEDOUT));
        assert!(start.elapsed() >= Duration::from_millis(550));
        assert_eq!(ask_servers(&[], &name, &SHORT), Err(Errno::ENETUNREACH));
    }

    #[test]
    fn a_truncated_answer_is_asked_for_over_tcp() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let SocketAddr::V4(addr) = listener.local_addr().unwrap() else {
            panic!("not IPv4")
        };
        let udp = UdpSocket::bind(addr).unwrap();
        udp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let name = dns::encode_name("big.example").unwrap();
        let wire = name.clone();
        let t = thread::spawn(move || {
            let mut buf = [0; 512];
            let (n, from) = udp.recv_from(&mut buf).unwrap();
            let cut = response(id_of(&buf[..n]), 0x8380, Some(&wire), &[]);
            udp.send_to(&cut, from).unwrap();

            let (mut stream, _) = listener.accept().unwrap();
            let mut length = [0; 2];
            stream.read_exact(&mut length).unwrap();
            let mut q = alloc::vec![0; usize::from(u16::from_be_bytes(length))];
            stream.read_exact(&mut q).unwrap();
            let full = answer(id_of(&q), &wire, 0x8180, 9);
            stream
                .write_all(&(full.len() as u16).to_be_bytes())
                .unwrap();
            // In two pieces, as TCP may deliver it.
            stream.write_all(&full[..5]).unwrap();
            thread::sleep(Duration::from_millis(10));
            stream.write_all(&full[5..]).unwrap();
        });
        assert_eq!(
            ask_servers(&[addr], &name, &SHORT),
            Ok(alloc::vec![Ipv4Addr::new(10, 1, 2, 9)])
        );
        t.join().unwrap();
    }

    #[test]
    fn multicast_takes_the_answer_from_the_right_port() {
        let (responder, group) = loopback();
        let (stranger, _) = loopback();
        let name = dns::encode_name("box.local").unwrap();
        let wire = name.clone();
        let t = thread::spawn(move || {
            let mut buf = [0; 512];
            let (n, from) = responder.recv_from(&mut buf).unwrap();
            let id = id_of(&buf[..n]);
            stranger
                .send_to(&answer(id, &wire, 0x8400, 66), from)
                .unwrap();
            responder
                .send_to(&answer(id, &wire, 0x8400, 4), from)
                .unwrap();
        });
        assert_eq!(
            multicast(group, &name, &SHORT),
            Ok(alloc::vec![Ipv4Addr::new(10, 1, 2, 4)])
        );
        t.join().unwrap();
    }
}
