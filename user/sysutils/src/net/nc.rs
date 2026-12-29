//! Netcat: raw TCP and UDP client and listener.

use core::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use core::time::Duration;

use fe_ulib::io::{Read, Write};
use fe_ulib::net::{Shutdown, TcpListener, TcpStream, UdpSocket};
use fe_ulib::poll::{self, POLLERR, POLLHUP, POLLIN, RawFd};
use fe_ulib::prelude::*;
use fe_ulib::time::Instant;
use fe_ulib::{Errno, io, signal};
use fe_util::args::Command;

use crate::common;
use crate::net::{parse_duration_secs, parse_port, resolve_one};

const TCP_BUF: usize = 16 * 1024;
const UDP_BUF: usize = 65_535;
const MAX_UDP_PAYLOAD: usize = 65_507;
const UDP_SEND_CHUNK: usize = 8192;
const _: () = assert!(UDP_SEND_CHUNK <= MAX_UDP_PAYLOAD);
const POLL_STEP: Duration = Duration::from_millis(200);
const STDIN_FD: RawFd = 0;

struct Options {
    listen: bool,
    udp: bool,
    zero_io: bool,
    keep_listening: bool,
    verbose: bool,
    crlf: bool,
    source_addr: Option<Ipv4Addr>,
    local_port: Option<u16>,
    timeout: Option<Duration>,
    quit_after: Option<Duration>,
    host: Option<String>,
    port: Option<u16>,
}

fn command() -> Command {
    Command::new("nc")
        .about("Read and write data across TCP or UDP connections")
        .usage("nc [OPTION]... [HOST] [PORT]")
        .flag('l', "listen", "Listen for an incoming connection")
        .flag('u', "udp", "Use UDP instead of TCP")
        .flag(
            'z',
            "zero",
            "Check whether a port accepts connections without sending data",
        )
        .flag(
            'k',
            "keep-open",
            "Keep listening after each connection closes",
        )
        .flag('v', "verbose", "Print connection status to standard error")
        .flag('C', "crlf", "Send CRLF instead of LF for line endings")
        .option('p', "port", "PORT", "Local port to bind")
        .option('s', "source", "ADDR", "Local IPv4 address to bind")
        .option(
            'w',
            "timeout",
            "SECS",
            "Connection and idle timeout in seconds",
        )
        .option(
            'q',
            "quit-after",
            "SECS",
            "Quit SECS after end of standard input",
        )
        .positional("HOST", "Remote host or bind address", 0, 1)
        .positional("PORT", "Remote or listen port", 0, 1)
}

fn parse_options(args: &[String]) -> Result<Options, i32> {
    let matches = common::parse(&command(), args)?;

    let listen = matches.flag("listen");
    let udp = matches.flag("udp");
    let zero_io = matches.flag("zero");
    let keep_listening = matches.flag("keep-open");
    let verbose = matches.flag("verbose");
    let crlf = matches.flag("crlf");

    let local_port = match matches.value("port") {
        Some(raw) => match parse_port(raw) {
            Some(p) => Some(p),
            None => {
                return Err(common::usage(
                    "nc",
                    format!("invalid port '{}'", common::sanitize(raw)),
                ));
            }
        },
        None => None,
    };

    let source_addr = match matches.value("source") {
        Some(raw) => match raw.parse::<Ipv4Addr>() {
            Ok(ip) => Some(ip),
            Err(_) => {
                return Err(common::usage(
                    "nc",
                    format!("invalid source address '{}'", common::sanitize(raw)),
                ));
            }
        },
        None => None,
    };

    let timeout = match matches.value("timeout") {
        Some(raw) => match parse_duration_secs(raw, 10, 86_400) {
            Some(d) => Some(d),
            None => {
                return Err(common::usage(
                    "nc",
                    format!("invalid timeout '{}'", common::sanitize(raw)),
                ));
            }
        },
        None => None,
    };

    let quit_after = match matches.value("quit-after") {
        Some(raw) => match parse_duration_secs(raw, 0, 86_400) {
            Some(d) => Some(d),
            None => {
                return Err(common::usage(
                    "nc",
                    format!("invalid quit delay '{}'", common::sanitize(raw)),
                ));
            }
        },
        None => None,
    };

    let pos = matches.positionals();
    let (host, port) = if listen {
        match pos.len() {
            0 => {
                if local_port.is_none() {
                    return Err(common::usage("nc", "listen mode needs a port"));
                }
                (None, local_port)
            }
            1 => {
                if let Some(p) = parse_port(&pos[0]) {
                    (None, Some(p))
                } else if local_port.is_some() {
                    (Some(pos[0].clone()), local_port)
                } else {
                    return Err(common::usage(
                        "nc",
                        format!("invalid port '{}'", common::sanitize(&pos[0])),
                    ));
                }
            }
            2 => {
                let p = match parse_port(&pos[1]) {
                    Some(p) => p,
                    None => {
                        return Err(common::usage(
                            "nc",
                            format!("invalid port '{}'", common::sanitize(&pos[1])),
                        ));
                    }
                };
                (Some(pos[0].clone()), Some(p))
            }
            _ => return Err(common::usage("nc", "too many arguments")),
        }
    } else {
        if pos.len() != 2 {
            return Err(common::usage("nc", "connect mode needs HOST and PORT"));
        }
        let p = match parse_port(&pos[1]) {
            Some(p) => p,
            None => {
                return Err(common::usage(
                    "nc",
                    format!("invalid port '{}'", common::sanitize(&pos[1])),
                ));
            }
        };
        (Some(pos[0].clone()), Some(p))
    };

    if zero_io && listen {
        return Err(common::usage("nc", "-z cannot be combined with -l"));
    }

    Ok(Options {
        listen,
        udp,
        zero_io,
        keep_listening,
        verbose,
        crlf,
        source_addr,
        local_port,
        timeout,
        quit_after,
        host,
        port,
    })
}

fn interrupted() -> bool {
    matches!(signal::take(), Some(signal::SIGINT | signal::SIGTERM))
}

fn expand_crlf(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 16);
    let mut prev = 0u8;
    for &b in data {
        if b == b'\n' && prev != b'\r' {
            out.push(b'\r');
        }
        out.push(b);
        prev = b;
    }
    out
}

fn write_all_stream(
    stream: &mut TcpStream,
    mut data: &[u8],
    timeout: Option<Duration>,
) -> io::Result<()> {
    let deadline = timeout.map(|t| Instant::now() + t);
    while !data.is_empty() {
        if interrupted() {
            return Err(Errno::EINTR);
        }
        let step = match deadline {
            Some(dl) => {
                let left = dl.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(Errno::ETIMEDOUT);
                }
                left.min(POLL_STEP)
            }
            None => POLL_STEP,
        };
        match poll::wait_writable(stream, Some(step)) {
            Ok(false) => continue,
            Ok(true) => {}
            Err(Errno::EINTR) => continue,
            Err(e) => return Err(e),
        }
        match stream.write(data) {
            Ok(0) => return Err(Errno::EPIPE),
            Ok(n) => data = &data[n.min(data.len())..],
            Err(Errno::EAGAIN | Errno::EINTR) => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Relay bytes between an input fd, an output writer, and a connected TCP stream.
fn relay_tcp_fds(
    stream: &mut TcpStream,
    in_fd: RawFd,
    out: &mut impl FnMut(&[u8]) -> io::Result<()>,
    timeout: Option<Duration>,
    quit_after: Option<Duration>,
    crlf: bool,
) -> io::Result<()> {
    stream.set_nonblocking(true)?;
    let mut buf = vec![0u8; TCP_BUF];
    let mut stdin_open = true;
    let mut stdin_closed_at: Option<Instant> = None;
    let mut last_activity = Instant::now();

    loop {
        if interrupted() {
            return Ok(());
        }
        if let Some(limit) = timeout
            && last_activity.elapsed() >= limit
        {
            return Err(Errno::ETIMEDOUT);
        }
        if let (Some(closed_at), Some(q)) = (stdin_closed_at, quit_after)
            && closed_at.elapsed() >= q
        {
            return Ok(());
        }

        let mut fds = Vec::with_capacity(2);
        fds.push(poll::pollfd(stream, POLLIN));
        if stdin_open {
            fds.push(poll::pollfd(&in_fd, POLLIN));
        }

        let mut wait = POLL_STEP;
        if let Some(limit) = timeout {
            let left = limit.saturating_sub(last_activity.elapsed());
            wait = wait.min(left.max(Duration::from_millis(1)));
        }
        if let (Some(closed_at), Some(q)) = (stdin_closed_at, quit_after) {
            let left = q.saturating_sub(closed_at.elapsed());
            wait = wait.min(left.max(Duration::from_millis(1)));
        }

        match poll::poll(&mut fds, Some(wait)) {
            Ok(0) => continue,
            Ok(_) => {}
            Err(Errno::EINTR) => continue,
            Err(e) => return Err(e),
        }

        let sock_rev = fds[0].revents;
        if sock_rev & (POLLIN | POLLHUP | POLLERR) != 0 {
            match stream.read(&mut buf) {
                Ok(0) => return Ok(()),
                Ok(n) => {
                    last_activity = Instant::now();
                    out(&buf[..n.min(buf.len())])?;
                }
                Err(Errno::EAGAIN | Errno::EINTR) => {}
                Err(e) => return Err(e),
            }
        }

        if stdin_open && fds.len() > 1 && fds[1].revents & (POLLIN | POLLHUP | POLLERR) != 0 {
            match read_raw_stdin(in_fd, &mut buf) {
                Ok(0) => {
                    stdin_open = false;
                    stdin_closed_at = Some(Instant::now());
                    let _ = stream.shutdown(Shutdown::Write);
                    if quit_after == Some(Duration::ZERO) {
                        return Ok(());
                    }
                }
                Ok(n) => {
                    last_activity = Instant::now();
                    let slice = &buf[..n.min(buf.len())];
                    if crlf {
                        let expanded = expand_crlf(slice);
                        write_all_stream(stream, &expanded, timeout)?;
                    } else {
                        write_all_stream(stream, slice, timeout)?;
                    }
                }
                Err(Errno::EAGAIN | Errno::EINTR) => {}
                Err(e) => return Err(e),
            }
        }
    }
}

fn read_raw_stdin(fd: RawFd, buf: &mut [u8]) -> io::Result<usize> {
    if fd == STDIN_FD {
        io::stdin().read(buf)
    } else {
        // Used in tests with an arbitrary pipe or socket descriptor via AsFd.
        Err(Errno::EBADF)
    }
}

fn relay_tcp_stdio(stream: &mut TcpStream, opts: &Options) -> io::Result<()> {
    let mut stdout = common::Stdout::new();
    let res = relay_tcp_fds(
        stream,
        STDIN_FD,
        &mut |chunk| stdout.write(chunk),
        opts.timeout,
        opts.quit_after,
        opts.crlf,
    );
    let _ = stdout.finish();
    res
}

fn send_udp_datagram(
    socket: &UdpSocket,
    chunk: &[u8],
    target: SocketAddr,
    timeout: Option<Duration>,
) -> io::Result<()> {
    let deadline = timeout.map(|t| Instant::now() + t);
    loop {
        if interrupted() {
            return Err(Errno::EINTR);
        }
        match socket.send_to(chunk, target) {
            Ok(_) => return Ok(()),
            Err(Errno::EINTR) => continue,
            Err(Errno::EAGAIN) => {
                let step = match deadline {
                    Some(dl) => {
                        let left = dl.saturating_duration_since(Instant::now());
                        if left.is_zero() {
                            return Err(Errno::ETIMEDOUT);
                        }
                        left.min(POLL_STEP)
                    }
                    None => POLL_STEP,
                };
                match poll::wait_writable(socket, Some(step)) {
                    Ok(_) | Err(Errno::EINTR) => continue,
                    Err(e) => return Err(e),
                }
            }
            Err(e) => return Err(e),
        }
    }
}

fn send_udp_chunked(
    socket: &UdpSocket,
    data: &[u8],
    target: SocketAddr,
    crlf: bool,
    timeout: Option<Duration>,
) -> io::Result<()> {
    if crlf {
        let expanded = expand_crlf(data);
        for chunk in expanded.chunks(UDP_SEND_CHUNK) {
            send_udp_datagram(socket, chunk, target, timeout)?;
        }
    } else {
        for chunk in data.chunks(UDP_SEND_CHUNK) {
            send_udp_datagram(socket, chunk, target, timeout)?;
        }
    }
    Ok(())
}

fn relay_udp_fds(
    socket: &UdpSocket,
    initial_peer: Option<SocketAddr>,
    in_fd: RawFd,
    read_in: &mut impl FnMut(&mut [u8]) -> io::Result<usize>,
    out: &mut impl FnMut(&[u8]) -> io::Result<()>,
    opts: &Options,
) -> io::Result<()> {
    socket.set_nonblocking(true)?;
    let mut recv_buf = vec![0u8; UDP_BUF];
    let mut send_buf = vec![0u8; UDP_SEND_CHUNK];
    let mut peer = initial_peer;
    let mut stdin_open = true;
    let mut stdin_closed_at: Option<Instant> = None;
    let mut last_activity = Instant::now();

    loop {
        if interrupted() {
            return Ok(());
        }
        if let Some(limit) = opts.timeout
            && last_activity.elapsed() >= limit
        {
            return Err(Errno::ETIMEDOUT);
        }
        if let (Some(closed_at), Some(q)) = (stdin_closed_at, opts.quit_after)
            && closed_at.elapsed() >= q
        {
            return Ok(());
        }

        let mut fds = Vec::with_capacity(2);
        fds.push(poll::pollfd(socket, POLLIN));
        if stdin_open {
            fds.push(poll::pollfd(&in_fd, POLLIN));
        }

        let wait = match opts.timeout {
            Some(limit) => limit
                .saturating_sub(last_activity.elapsed())
                .min(POLL_STEP)
                .max(Duration::from_millis(1)),
            None => POLL_STEP,
        };

        match poll::poll(&mut fds, Some(wait)) {
            Ok(0) => continue,
            Ok(_) => {}
            Err(Errno::EINTR) => continue,
            Err(e) => return Err(e),
        }

        if fds[0].revents & (POLLIN | POLLHUP | POLLERR) != 0 {
            match socket.recv_from(&mut recv_buf) {
                Ok((n, from)) => {
                    last_activity = Instant::now();
                    if peer.is_none() {
                        peer = Some(from);
                        if opts.verbose {
                            eprintln!("nc: UDP peer {from}");
                        }
                    }
                    out(&recv_buf[..n.min(recv_buf.len())])?;
                }
                Err(Errno::EAGAIN | Errno::EINTR) => {}
                Err(e) => return Err(e),
            }
        }

        if stdin_open && fds.len() > 1 && fds[1].revents & (POLLIN | POLLHUP | POLLERR) != 0 {
            match read_in(&mut send_buf) {
                Ok(0) => {
                    stdin_open = false;
                    stdin_closed_at = Some(Instant::now());
                    if opts.quit_after == Some(Duration::ZERO) {
                        return Ok(());
                    }
                }
                Ok(n) => {
                    last_activity = Instant::now();
                    if let Some(target) = peer {
                        let slice = &send_buf[..n.min(send_buf.len())];
                        send_udp_chunked(socket, slice, target, opts.crlf, opts.timeout)?;
                    }
                }
                Err(Errno::EAGAIN | Errno::EINTR) => {}
                Err(e) => return Err(e),
            }
        }
    }
}

fn relay_udp_stdio(
    socket: &UdpSocket,
    initial_peer: Option<SocketAddr>,
    opts: &Options,
) -> io::Result<()> {
    let mut stdout = common::Stdout::new();
    let res = relay_udp_fds(
        socket,
        initial_peer,
        STDIN_FD,
        &mut |buf| io::stdin().read(buf),
        &mut |chunk| stdout.write(chunk),
        opts,
    );
    let _ = stdout.finish();
    res
}

fn accept_with_timeout(
    listener: &TcpListener,
    timeout: Option<Duration>,
) -> io::Result<Option<(TcpStream, SocketAddr)>> {
    let deadline = timeout.map(|t| Instant::now() + t);
    loop {
        if interrupted() {
            return Ok(None);
        }
        let step = match deadline {
            Some(dl) => {
                let left = dl.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(Errno::ETIMEDOUT);
                }
                left.min(POLL_STEP)
            }
            None => POLL_STEP,
        };
        match poll::wait_readable(listener, Some(step)) {
            Ok(false) => continue,
            Ok(true) => match listener.accept() {
                Ok(pair) => return Ok(Some(pair)),
                Err(Errno::EAGAIN | Errno::EINTR) => continue,
                Err(e) => return Err(e),
            },
            Err(Errno::EINTR) => continue,
            Err(e) => return Err(e),
        }
    }
}

fn tcp_connect(addr: SocketAddr, timeout: Option<Duration>) -> io::Result<TcpStream> {
    match timeout {
        Some(limit) => TcpStream::connect_timeout(&addr, limit),
        None => TcpStream::connect(addr),
    }
}

fn run_listen(opts: &Options) -> i32 {
    let bind_ip = match (&opts.source_addr, &opts.host) {
        (Some(ip), _) => *ip,
        (None, Some(h)) => match resolve_one(h) {
            Ok(ip) => ip,
            Err(e) => return common::fail("nc", h, e),
        },
        (None, None) => Ipv4Addr::UNSPECIFIED,
    };
    let port = opts.port.or(opts.local_port).unwrap_or(0);
    let bind_addr = SocketAddrV4::new(bind_ip, port);

    if opts.udp {
        let socket = match UdpSocket::bind(bind_addr) {
            Ok(s) => s,
            Err(e) => return common::fail("nc", &bind_addr.to_string(), e),
        };
        if opts.verbose {
            let local = socket.local_addr().unwrap_or(bind_addr.into());
            eprintln!("nc: listening on UDP {local}");
        }
        match relay_udp_stdio(&socket, None, opts) {
            Ok(()) => 0,
            Err(e) => common::fail("nc", "udp", e),
        }
    } else {
        let listener = match TcpListener::bind(bind_addr) {
            Ok(l) => l,
            Err(e) => return common::fail("nc", &bind_addr.to_string(), e),
        };
        let _ = listener.set_nonblocking(true);
        if opts.verbose {
            let local = listener.local_addr().unwrap_or(bind_addr.into());
            eprintln!("nc: listening on TCP {local}");
        }
        loop {
            match accept_with_timeout(&listener, opts.timeout) {
                Ok(Some((mut stream, peer))) => {
                    if opts.verbose {
                        eprintln!("nc: connection from {peer}");
                    }
                    if let Err(e) = relay_tcp_stdio(&mut stream, opts) {
                        if !opts.keep_listening {
                            return common::fail("nc", &peer.to_string(), e);
                        }
                        if opts.verbose {
                            eprintln!("nc: {peer}: {e}");
                        }
                    }
                    if !opts.keep_listening {
                        return 0;
                    }
                }
                Ok(None) => return 0,
                Err(e) => return common::fail("nc", "accept", e),
            }
        }
    }
}

fn run_connect(opts: &Options) -> i32 {
    let host = match &opts.host {
        Some(h) => h.as_str(),
        None => return common::usage("nc", "missing host"),
    };
    let port = match opts.port {
        Some(p) => p,
        None => return common::usage("nc", "missing port"),
    };
    let ip = match resolve_one(host) {
        Ok(ip) => ip,
        Err(e) => return common::fail("nc", host, e),
    };
    let target = SocketAddr::from((ip, port));

    if opts.udp {
        let bind_ip = opts.source_addr.unwrap_or(Ipv4Addr::UNSPECIFIED);
        let bind_port = opts.local_port.unwrap_or(0);
        let socket = match UdpSocket::bind(SocketAddrV4::new(bind_ip, bind_port)) {
            Ok(s) => s,
            Err(e) => return common::fail("nc", "bind", e),
        };
        if let Err(e) = socket.connect(target) {
            return common::fail("nc", host, e);
        }
        if opts.zero_io {
            if let Err(e) = socket.send(&[]) {
                return common::fail("nc", host, e);
            }
            if opts.verbose {
                eprintln!(
                    "nc: UDP probe sent to {} ({target})",
                    common::sanitize(host)
                );
            }
            return 0;
        }
        if opts.verbose {
            eprintln!("nc: connected UDP to {} ({target})", common::sanitize(host));
        }
        match relay_udp_stdio(&socket, Some(target), opts) {
            Ok(()) => 0,
            Err(e) => common::fail("nc", host, e),
        }
    } else {
        let mut stream = match tcp_connect(target, opts.timeout) {
            Ok(s) => s,
            Err(e) => return common::fail("nc", &format!("{host}:{port}"), e),
        };
        if opts.verbose {
            eprintln!("nc: connected to {} ({target})", common::sanitize(host));
        }
        if opts.zero_io {
            return 0;
        }
        match relay_tcp_stdio(&mut stream, opts) {
            Ok(()) => 0,
            Err(e) => common::fail("nc", host, e),
        }
    }
}

/// Entry point for `nc`.
pub fn main(args: &[String]) -> i32 {
    let opts = match parse_options(args) {
        Ok(o) => o,
        Err(code) => return code,
    };
    let _ = signal::notify(signal::SIGINT);
    let _ = signal::notify(signal::SIGTERM);
    if opts.listen {
        run_listen(&opts)
    } else {
        run_connect(&opts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fe_ulib::thread;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn parse_connect_and_listen_args() {
        let opts = parse_options(&args(&["-v", "-w", "2.5", "127.0.0.1", "8080"])).unwrap();
        assert!(!opts.listen);
        assert!(!opts.udp);
        assert!(opts.verbose);
        assert_eq!(opts.host.as_deref(), Some("127.0.0.1"));
        assert_eq!(opts.port, Some(8080));
        assert_eq!(opts.timeout, Some(Duration::from_millis(2500)));

        let listen = parse_options(&args(&["-l", "-u", "-p", "9000"])).unwrap();
        assert!(listen.listen);
        assert!(listen.udp);
        assert_eq!(listen.port, Some(9000));

        assert_eq!(parse_options(&args(&["-l", "-z", "8080"])).err(), Some(2));
        assert_eq!(parse_options(&args(&["127.0.0.1", "0"])).err(), Some(2));
    }

    #[test]
    fn crlf_expansion_preserves_existing_crlf() {
        assert_eq!(expand_crlf(b"a\nb\r\nc\n"), b"a\r\nb\r\nc\r\n");
    }

    #[test]
    fn zero_io_scan_open_and_closed_port() {
        let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let _ = listener.accept();
        });
        let code = main(&args(&["-z", "-w", "2", "127.0.0.1", &port.to_string()]));
        let _ = server.join();
        assert_eq!(code, 0);

        // Pick a port that is no longer listening.
        let closed = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
        let closed_port = closed.local_addr().unwrap().port();
        drop(closed);
        let fail_code = main(&args(&[
            "-z",
            "-w",
            "1",
            "127.0.0.1",
            &closed_port.to_string(),
        ]));
        assert_eq!(fail_code, 1);
    }

    #[test]
    fn accept_timeout_expires() {
        let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let res = accept_with_timeout(&listener, Some(Duration::from_millis(60)));
        assert_eq!(res.unwrap_err(), Errno::ETIMEDOUT);
    }

    #[test]
    fn tcp_write_and_read_loopback() {
        let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = [0u8; 64];
            let n = s.read(&mut buf).unwrap();
            s.write_all(&buf[..n]).unwrap();
            let _ = s.shutdown(Shutdown::Write);
        });
        let mut client = tcp_connect(addr, Some(Duration::from_secs(2))).unwrap();
        write_all_stream(&mut client, b"hello netcat\n", Some(Duration::from_secs(2))).unwrap();
        let _ = client.shutdown(Shutdown::Write);
        let mut got = Vec::new();
        client.read_to_end(&mut got).unwrap();
        let _ = server.join();
        assert_eq!(got, b"hello netcat\n");
    }

    #[test]
    fn udp_loopback_exchange() {
        let srv = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = srv.local_addr().unwrap();
        srv.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let handle = thread::spawn(move || {
            let mut buf = [0u8; 64];
            let (n, peer) = srv.recv_from(&mut buf).unwrap();
            srv.send_to(&buf[..n], peer).unwrap();
        });
        let cli = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
        cli.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        cli.connect(addr).unwrap();
        cli.send(b"ping-udp").unwrap();
        let mut reply = [0u8; 64];
        let n = cli.recv(&mut reply).unwrap();
        let _ = handle.join();
        assert_eq!(&reply[..n], b"ping-udp");
    }

    #[test]
    fn udp_zero_io_and_listen_timeout_cli() {
        let srv = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = srv.local_addr().unwrap().port();
        assert_eq!(
            main(&args(&["-u", "-z", "127.0.0.1", &port.to_string()])),
            0
        );
        // Listen with short timeout on an unused ephemeral port expires cleanly.
        let probe = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
        let free_port = probe.local_addr().unwrap().port();
        drop(probe);
        assert_eq!(
            main(&args(&[
                "-l",
                "-w",
                "0.05",
                "127.0.0.1",
                &free_port.to_string(),
            ])),
            1
        );
    }
    #[test]
    fn udp_large_70k_stream_and_crlf_do_not_fail_with_emsgsize() {
        use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use fe_ulib::alloc::sync::Arc;
        use fe_ulib::poll::AsFd;
        use fe_ulib::{env, fs, path};

        for (crlf, fill_byte, expected_len) in
            [(false, b'A', 70_000usize), (true, b'\n', 140_000usize)]
        {
            let tmp = path::join(
                &env::temp_dir(),
                &format!(
                    "ferrite-nc-udp-{}-{}-{}",
                    fe_ulib::process::id(),
                    fe_ulib::rand::u64(),
                    usize::from(crlf)
                ),
            );
            fs::write(&tmp, vec![fill_byte; 70_000]).unwrap();
            let mut input = fs::File::open(&tmp).unwrap();
            let in_fd = input.as_raw_fd();

            let srv = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
            let target = srv.local_addr().unwrap();
            srv.set_read_timeout(Some(Duration::from_millis(200)))
                .unwrap();

            let ready = Arc::new(AtomicBool::new(false));
            let received_bytes = Arc::new(AtomicUsize::new(0));
            let ready_rx = Arc::clone(&ready);
            let received_rx = Arc::clone(&received_bytes);

            let recv_handle = thread::spawn(move || {
                let mut total = 0usize;
                let mut rbuf = vec![0u8; UDP_BUF];
                let deadline = Instant::now() + Duration::from_secs(15);
                ready_rx.store(true, Ordering::Release);
                while total < expected_len && Instant::now() < deadline {
                    match srv.recv_from(&mut rbuf) {
                        Ok((n, _)) => {
                            total += n;
                            received_rx.store(total, Ordering::Release);
                        }
                        Err(Errno::EINTR | Errno::EAGAIN | Errno::ETIMEDOUT) => continue,
                        Err(_) => break,
                    }
                }
                total
            });

            // Wait until the receiver thread is scheduled before blasting datagrams.
            let ready_deadline = Instant::now() + Duration::from_secs(5);
            while !ready.load(Ordering::Acquire) && Instant::now() < ready_deadline {
                thread::sleep(Duration::from_millis(1));
            }

            let cli = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
            let opts = Options {
                listen: false,
                udp: true,
                zero_io: false,
                keep_listening: false,
                verbose: false,
                crlf,
                source_addr: None,
                local_port: None,
                timeout: Some(Duration::from_secs(15)),
                quit_after: Some(Duration::ZERO),
                host: None,
                port: None,
            };
            let mut out = Vec::new();
            let mut sent_wire = 0usize;
            let expansion = if crlf { 2usize } else { 1usize };
            let res = relay_udp_fds(
                &cli,
                Some(target),
                in_fd,
                &mut |b| {
                    // Keep at most 32 KiB in flight so loaded hosts do not drop loopback UDP.
                    let wait_deadline = Instant::now() + Duration::from_secs(15);
                    while sent_wire.saturating_sub(received_bytes.load(Ordering::Acquire))
                        >= 32 * 1024
                        && Instant::now() < wait_deadline
                    {
                        thread::sleep(Duration::from_millis(1));
                    }
                    let n = input.read(b)?;
                    sent_wire += n * expansion;
                    Ok(n)
                },
                &mut |chunk| {
                    out.extend_from_slice(chunk);
                    Ok(())
                },
                &opts,
            );
            let _ = fs::remove_file(&tmp);
            res.unwrap();
            let received = recv_handle.join().unwrap();
            assert_eq!(received, expected_len);
        }
    }
}
