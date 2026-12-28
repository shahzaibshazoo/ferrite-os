//! TCP and UDP, inside the machine.

use crate::{Check, check, ok};
use fe_abi::Errno;
use fe_abi::fs::{POLLIN, POLLOUT};
use fe_ulib::net::{Shutdown, TcpListener, TcpStream, UdpSocket, interfaces, socket_list};
use fe_ulib::poll::{self, pollfd};
use fe_ulib::prelude::*;
use fe_ulib::process::{Command, Stdio, id};
use fe_ulib::time::{Duration, Instant};
use fe_ulib::{env, thread};

const LOCAL: &str = "127.0.0.1:0";

fn pair() -> Result<(TcpStream, TcpStream), Errno> {
    let l = TcpListener::bind(LOCAL)?;
    let a = TcpStream::connect(l.local_addr()?)?;
    let (b, _) = l.accept()?;
    Ok((a, b))
}

pub fn tcp() -> Check {
    let (mut a, mut b) = ok!(pair());
    check!(ok!(a.local_addr()) == ok!(b.peer_addr()));
    check!(ok!(b.local_addr()) == ok!(a.peer_addr()));
    ok!(a.write_all(b"hello"));
    let mut five = [0; 5];
    ok!(b.read_exact(&mut five));
    check!(&five == b"hello");
    // A limit for the wait, and no wait at all.
    ok!(b.set_read_timeout(Some(Duration::from_millis(30))));
    let start = Instant::now();
    check!(b.read(&mut five) == Err(Errno::EAGAIN));
    let ms = start.elapsed().as_millis();
    check!((29..1000).contains(&ms), "it took {ms} ms");
    ok!(b.set_nonblocking(true));
    check!(b.read(&mut five) == Err(Errno::EAGAIN));
    ok!(b.set_nonblocking(false));
    ok!(b.set_read_timeout(None));
    // One direction ends, the other goes on.
    ok!(a.shutdown(Shutdown::Write));
    check!(b.read(&mut five) == Ok(0));
    ok!(b.write_all(b"still"));
    ok!(a.read_exact(&mut five));
    check!(&five == b"still");
    drop(b);
    check!(a.read(&mut five) == Ok(0));
    Ok(())
}

pub fn errors() -> Check {
    // Nobody listens there.
    let free = {
        let l = ok!(TcpListener::bind(LOCAL));
        ok!(l.local_addr())
    };
    let r = TcpStream::connect(free).err();
    check!(r == Some(Errno::ECONNREFUSED), "{r:?}");
    let l = ok!(TcpListener::bind(LOCAL));
    let r = TcpListener::bind(ok!(l.local_addr())).err();
    check!(r == Some(Errno::EADDRINUSE), "{r:?}");
    // Low ports are for root. The child gives up root first.
    let program = env::args().next().unwrap_or_default();
    let status = ok!(Command::new(&program)
        .arg("child-port")
        .uid(1000)
        .stdout(Stdio::Inherit)
        .status());
    check!(status.code() == Some(0), "{status:?}");
    // The list shows who owns the socket.
    let port = ok!(l.local_addr()).port();
    let list = ok!(socket_list());
    let mine = list
        .iter()
        .any(|s| s.local.port == port && s.pid == id() as i32);
    check!(mine, "the own socket is missing among {}", list.len());
    Ok(())
}

pub fn port_child() -> i32 {
    let low = TcpListener::bind("127.0.0.1:81").err();
    let high = TcpListener::bind(LOCAL).err();
    if (low, high) == (Some(Errno::EACCES), None) {
        return 0;
    }
    println!("low port: {low:?}, high port: {high:?}");
    1
}

pub fn load() -> Check {
    println!();
    // Several connections at once, every byte is compared.
    for connections in [1usize, 8] {
        let each = (8 << 20) / connections;
        let start = Instant::now();
        let l = ok!(TcpListener::bind(LOCAL));
        let to = ok!(l.local_addr());
        let senders: Vec<_> = (0..connections)
            .map(|n| {
                thread::spawn(move || -> Result<(), Errno> {
                    let mut s = TcpStream::connect(to)?;
                    let block: Vec<u8> = (0..60_000usize).map(|i| (i * 7 + n) as u8).collect();
                    s.write_all(&[n as u8])?;
                    let mut left = each;
                    while left > 0 {
                        let part = left.min(block.len());
                        s.write_all(&block[..part])?;
                        left -= part;
                    }
                    Ok(())
                })
            })
            .collect();
        let mut readers = Vec::new();
        for _ in 0..connections {
            let (mut s, _) = ok!(l.accept());
            readers.push(thread::spawn(move || -> Result<bool, Errno> {
                let mut n = [0];
                s.read_exact(&mut n)?;
                let mut data = Vec::new();
                s.read_to_end(&mut data)?;
                let right =
                    |(i, b): (usize, &u8)| *b == ((i % 60_000) * 7 + usize::from(n[0])) as u8;
                Ok(data.len() == each && data.iter().enumerate().all(right))
            }));
        }
        for t in senders {
            ok!(ok!(t.join().map_err(|_| "a sender panicked")));
        }
        for t in readers {
            check!(
                ok!(ok!(t.join().map_err(|_| "a reader panicked"))),
                "wrong data"
            );
        }
        let mbit = 8.0 * 8.388_608 / start.elapsed().as_secs_f64();
        println!("  {connections} connections: {mbit:.0} Mbit/s");
    }
    // A thread that waits in accept wakes up for a connection.
    let l = ok!(TcpListener::bind(LOCAL));
    let to = ok!(l.local_addr());
    let t = thread::spawn(move || l.accept().map(|_| ()));
    thread::sleep(Duration::from_millis(50));
    let _s = ok!(TcpStream::connect(to));
    ok!(ok!(t.join().map_err(|_| "the thread panicked")));
    Ok(())
}

pub fn udp() -> Check {
    let a = ok!(UdpSocket::bind(LOCAL));
    let b = ok!(UdpSocket::bind(LOCAL));
    let (to_a, to_b) = (ok!(a.local_addr()), ok!(b.local_addr()));
    check!(ok!(poll::wait_readable(&b, Some(Duration::ZERO))) == false);
    ok!(a.send_to(b"one", to_b));
    ok!(a.send_to(b"", to_b));
    ok!(a.send_to(&[7; 3000], to_b));
    let mut buf = [0; 4000];
    check!(ok!(b.recv_from(&mut buf)) == (3, to_a));
    check!(&buf[..3] == b"one");
    check!(ok!(b.recv_from(&mut buf)) == (0, to_a));
    check!(ok!(b.recv_from(&mut buf)) == (3000, to_a));
    let mut p = [pollfd(&b, POLLIN | POLLOUT)];
    ok!(poll::poll(&mut p, Some(Duration::ZERO)));
    check!(p[0].revents == POLLOUT, "{:x}", p[0].revents);
    let cards = ok!(interfaces());
    check!(!cards.is_empty());
    Ok(())
}
