//! Local sockets.

use crate::{Check, check, ok};
use fe_abi::Errno;
use fe_abi::fs::{POLLHUP, POLLIN, POLLOUT};
use fe_ulib::net::{LocalListener, LocalStream};
use fe_ulib::poll::{self, pollfd};
use fe_ulib::prelude::*;
use fe_ulib::process::{Command, getuid};
use fe_ulib::time::{Duration, Instant};
use fe_ulib::{env, thread};

fn pair(name: &str) -> Result<(LocalStream, LocalStream), Errno> {
    let l = LocalListener::bind(name)?;
    let client = LocalStream::connect(name)?;
    let (server, _) = l.accept()?;
    Ok((client, server))
}

pub fn stream() -> Check {
    let (mut a, mut b) = ok!(pair("ktest"));
    let (uid, own) = (ok!(b.peer_uid()), getuid());
    check!(uid == own, "peer uid {uid}, own uid {own}");
    ok!(a.write_all(b"hi"));
    let mut two = [0; 2];
    ok!(b.read_exact(&mut two));
    check!(&two == b"hi", "got {two:?}");
    ok!(b.write_all(b"yo"));
    ok!(a.read_exact(&mut two));
    check!(&two == b"yo", "got {two:?}");
    ok!(b.set_read_timeout(Some(Duration::from_millis(20))));
    let start = Instant::now();
    let r = b.read(&mut two);
    let ms = start.elapsed().as_millis();
    check!(r == Err(Errno::EAGAIN), "read with a limit gave {r:?}");
    check!((19..500).contains(&ms), "it took {ms} ms");
    Ok(())
}

pub fn poll() -> Check {
    let l = ok!(LocalListener::bind("ktest"));
    let events = |fd: &dyn Fn() -> poll::PollFd| {
        let mut p = [fd()];
        let n = poll::poll(&mut p, Some(Duration::ZERO)).unwrap_or(99);
        (n, p[0].revents)
    };
    check!(events(&|| pollfd(&l, POLLIN)) == (0, 0));
    let mut a = ok!(LocalStream::connect("ktest"));
    check!(events(&|| pollfd(&l, POLLIN)) == (1, POLLIN));
    let (mut b, _) = ok!(l.accept());
    check!(events(&|| pollfd(&l, POLLIN)) == (0, 0));
    let r = events(&|| pollfd(&b, POLLIN | POLLOUT));
    check!(r == (1, POLLOUT), "{r:?}");
    // Data that arrives while somebody waits.
    let t = ok!(thread::Builder::new().spawn(move || {
        thread::sleep(Duration::from_millis(30));
        a.write_all(b"x").map(|()| a)
    }));
    check!(ok!(poll::wait_readable(&b, Some(Duration::from_secs(5)))));
    let a = ok!(t.join().map_err(|_| "the thread panicked"));
    let a = ok!(a);
    let mut one = [0];
    ok!(b.read_exact(&mut one));
    drop(a);
    let r = events(&|| pollfd(&b, POLLIN | POLLOUT));
    check!(r.1 & (POLLIN | POLLHUP) == POLLIN | POLLHUP, "{r:?}");
    Ok(())
}

pub fn close() -> Check {
    let (a, mut b) = ok!(pair("ktest"));
    drop(a);
    let mut buf = [0; 8];
    check!(b.read(&mut buf) == Ok(0));
    check!(b.write(b"lost") == Err(Errno::EPIPE));
    // A connection that nobody accepted ends with its listener.
    let l = ok!(LocalListener::bind("ktest"));
    let mut c = ok!(LocalStream::connect("ktest"));
    drop(l);
    check!(c.read(&mut buf) == Ok(0));
    check!(LocalStream::connect("ktest").err() == Some(Errno::ECONNREFUSED));
    Ok(())
}

pub fn bind_child(name: &str) -> i32 {
    match LocalListener::bind(name) {
        Ok(_) => 0,
        Err(e) => 100 + e as i32,
    }
}

pub fn names() -> Check {
    let l = ok!(LocalListener::bind("ktest-root"));
    check!(LocalListener::bind("ktest-root").err() == Some(Errno::EADDRINUSE));
    drop(l);
    drop(ok!(LocalListener::bind("ktest-root")));
    if getuid() != 0 {
        return Ok(());
    }
    // A name of root stays with root, other names are free for all.
    let program = env::args().next().unwrap_or_default();
    let as_user = |name| {
        Command::new(&program)
            .args(["child-bind", name])
            .uid(1234)
            .gid(1234)
            .status()
    };
    let r = ok!(as_user("ktest-root"));
    check!(
        r.code() == Some(100 + Errno::EACCES as i32),
        "{:?}",
        r.status()
    );
    let r = ok!(as_user("ktest-user"));
    check!(r.code() == Some(0), "{:?}", r.status());
    Ok(())
}

/// Many clients that send much at the same time.
pub fn load() -> Check {
    const CLIENTS: usize = 6;
    const BYTES: usize = 300_000;
    let l = ok!(LocalListener::bind("ktest"));
    let clients: Vec<_> = (0..CLIENTS)
        .map(|i| {
            thread::spawn(move || -> Result<(), Errno> {
                let mut s = LocalStream::connect("ktest")?;
                let data = vec![i as u8; 7919];
                let mut left = BYTES;
                while left > 0 {
                    let n = left.min(data.len());
                    s.write_all(&data[..n])?;
                    left -= n;
                }
                let mut answer = [0];
                s.read_exact(&mut answer)?;
                if answer[0] == i as u8 {
                    Ok(())
                } else {
                    Err(Errno::EPROTO)
                }
            })
        })
        .collect();
    let mut servers = Vec::new();
    for _ in 0..CLIENTS {
        let (mut s, _) = ok!(l.accept());
        servers.push(thread::spawn(move || -> Result<usize, Errno> {
            let mut buf = vec![0; 10_000];
            let (mut total, mut first) = (0, None);
            while total < BYTES {
                let n = s.read(&mut buf)?;
                let own = *first.get_or_insert(buf[0]);
                if n == 0 || buf[..n].iter().any(|&b| b != own) {
                    return Err(Errno::EPROTO);
                }
                total += n;
            }
            s.write_all(&[first.unwrap_or(255)])?;
            Ok(total)
        }));
    }
    for s in servers {
        let n = ok!(ok!(s.join().map_err(|_| "a server panicked")));
        check!(n == BYTES, "{n} bytes");
    }
    for c in clients {
        ok!(ok!(c.join().map_err(|_| "a client panicked")));
    }
    Ok(())
}

/// Verifies `WRITE` on a datagram socket rejects payloads larger than 64 KiB with EMSGSIZE.
pub fn dgram_msgsize() -> Check {
    use crate::raw::call;
    use fe_abi::net::{AF_INET, SOCK_DGRAM, SockAddr};
    use fe_abi::nr;

    let fd = ok!(call(
        nr::SOCKET,
        [AF_INET as usize, SOCK_DGRAM as usize, 0, 0, 0, 0]
    ));
    let dst = SockAddr::inet([127, 0, 0, 1], 9999);
    let conn = call(
        nr::CONNECT,
        [
            fd,
            &dst as *const SockAddr as usize,
            core::mem::size_of::<SockAddr>(),
            0,
            0,
            0,
        ],
    );
    if let Err(e) = conn {
        let _ = call(nr::CLOSE, [fd, 0, 0, 0, 0, 0]);
        return Err(format!("connect dgram failed: {e}"));
    }
    let big = vec![0x42u8; 65_537];
    let r = call(nr::WRITE, [fd, big.as_ptr() as usize, big.len(), 0, 0, 0]);
    let _ = call(nr::CLOSE, [fd, 0, 0, 0, 0, 0]);
    check!(
        r == Err(Errno::EMSGSIZE),
        "oversized dgram WRITE returned {r:?}, expected EMSGSIZE"
    );
    Ok(())
}
