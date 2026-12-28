//! Network throughput measurement in the style of iperf.

use core::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use core::time::Duration;

use fe_ulib::io::{Read, Write};
use fe_ulib::net::{Shutdown, TcpListener, TcpStream};
use fe_ulib::poll;
use fe_ulib::prelude::*;
use fe_ulib::time::Instant;
use fe_ulib::{Errno, io, signal};
use fe_util::args::Command;
use fe_util::text::size::{human_size, parse_size};

use crate::common;
use crate::net::{parse_duration_secs, parse_port, resolve_one};

const MAGIC: [u8; 4] = *b"FSPD";
const PROTO_VERSION: u8 = 1;
const MODE_UPLOAD: u8 = 0;
const MODE_REVERSE: u8 = 1;

const DEFAULT_PORT: u16 = 5201;
const DEFAULT_TIME_SECS: u64 = 5;
const DEFAULT_BLOCK: usize = 64 * 1024;
const MIN_BLOCK: usize = 1024;
const MAX_BLOCK: usize = 1024 * 1024;
const MAX_DURATION_MS: u32 = 300_000;
const MAX_BYTES: u64 = 64 * 1024 * 1024 * 1024;
const POLL_STEP: Duration = Duration::from_millis(200);
const MAX_DEADLINE_SLACK: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Handshake {
    mode: u8,
    duration_ms: u32,
    block_size: u32,
    target_bytes: u64,
}

impl Handshake {
    fn encode(&self) -> [u8; 24] {
        let mut out = [0u8; 24];
        out[0..4].copy_from_slice(&MAGIC);
        out[4] = PROTO_VERSION;
        out[5] = self.mode;
        out[8..12].copy_from_slice(&self.duration_ms.to_le_bytes());
        out[12..16].copy_from_slice(&self.block_size.to_le_bytes());
        out[16..24].copy_from_slice(&self.target_bytes.to_le_bytes());
        out
    }

    fn decode(raw: &[u8; 24]) -> Option<Handshake> {
        if raw[0..4] != MAGIC || raw[4] != PROTO_VERSION {
            return None;
        }
        let mode = raw[5];
        if mode != MODE_UPLOAD && mode != MODE_REVERSE {
            return None;
        }
        let duration_ms = u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]);
        let block_size = u32::from_le_bytes([raw[12], raw[13], raw[14], raw[15]]);
        let target_bytes = u64::from_le_bytes([
            raw[16], raw[17], raw[18], raw[19], raw[20], raw[21], raw[22], raw[23],
        ]);
        if block_size < MIN_BLOCK as u32 || block_size > MAX_BLOCK as u32 {
            return None;
        }
        if duration_ms > MAX_DURATION_MS || target_bytes > MAX_BYTES {
            return None;
        }
        if duration_ms == 0 && target_bytes == 0 {
            return None;
        }
        Some(Handshake {
            mode,
            duration_ms,
            block_size,
            target_bytes,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Summary {
    bytes: u64,
    elapsed_ns: u64,
}

impl Summary {
    fn encode(&self) -> [u8; 16] {
        let mut out = [0u8; 16];
        out[0..8].copy_from_slice(&self.bytes.to_le_bytes());
        out[8..16].copy_from_slice(&self.elapsed_ns.to_le_bytes());
        out
    }

    fn decode(raw: &[u8; 16]) -> Summary {
        Summary {
            bytes: u64::from_le_bytes([
                raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
            ]),
            elapsed_ns: u64::from_le_bytes([
                raw[8], raw[9], raw[10], raw[11], raw[12], raw[13], raw[14], raw[15],
            ]),
        }
    }

    fn mbit_per_sec(&self) -> f64 {
        if self.elapsed_ns == 0 {
            return 0.0;
        }
        let secs = (self.elapsed_ns as f64) / 1_000_000_000.0;
        ((self.bytes as f64) * 8.0) / secs / 1_000_000.0
    }
}

fn command() -> Command {
    Command::new("netspeed")
        .about("Measure TCP throughput between a client and server in Mbit/s")
        .usage("netspeed -s [OPTION]... | netspeed [OPTION]... HOST")
        .flag('s', "server", "Run in server mode")
        .flag('1', "one-off", "Exit server mode after one client finishes")
        .flag('R', "reverse", "Server sends and client receives")
        .option(
            'b',
            "bind",
            "ADDR",
            "Address to bind in server mode (default 0.0.0.0)",
        )
        .option('p', "port", "PORT", "TCP port (default 5201)")
        .option('t', "time", "SECS", "Test duration in seconds (default 5)")
        .option(
            'n',
            "bytes",
            "SIZE",
            "Total bytes to transfer instead of duration",
        )
        .option(
            'B',
            "block",
            "SIZE",
            "Transfer chunk size in bytes (default 64K)",
        )
        .option(
            'W',
            "timeout",
            "SECS",
            "Connect and I/O timeout in seconds (default 10)",
        )
        .positional("HOST", "Server host name or IPv4 address", 0, 1)
}

fn interrupted() -> bool {
    matches!(signal::take(), Some(signal::SIGINT | signal::SIGTERM))
}

fn format_rate(summary: Summary) -> String {
    let secs = (summary.elapsed_ns as f64) / 1_000_000_000.0;
    format!(
        "{} in {:.2} s ({:.2} Mbit/s)",
        human_size(summary.bytes),
        secs,
        summary.mbit_per_sec()
    )
}

fn send_stream(
    stream: &mut TcpStream,
    block_size: usize,
    duration: Option<Duration>,
    target_bytes: Option<u64>,
) -> io::Result<Summary> {
    let payload = vec![0x5Au8; block_size];
    let start = Instant::now();
    let mut sent: u64 = 0;

    loop {
        if interrupted() {
            break;
        }
        if let Some(limit) = duration
            && start.elapsed() >= limit
        {
            break;
        }
        let to_send = match target_bytes {
            Some(total) => {
                if sent >= total {
                    break;
                }
                usize::try_from(total - sent)
                    .unwrap_or(block_size)
                    .min(block_size)
            }
            None => block_size,
        };
        match stream.write(&payload[..to_send]) {
            Ok(0) => return Err(Errno::EPIPE),
            Ok(n) => sent = sent.saturating_add(n as u64),
            Err(Errno::EINTR) => continue,
            Err(e) => return Err(e),
        }
    }

    let elapsed_ns = u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
    Ok(Summary {
        bytes: sent,
        elapsed_ns: elapsed_ns.max(1),
    })
}

fn recv_deadline(req: &Handshake, io_timeout: Duration, start: Instant) -> Instant {
    let slack = io_timeout.min(MAX_DEADLINE_SLACK);
    let base_ms = if req.duration_ms > 0 {
        u64::from(req.duration_ms)
    } else {
        u64::from(MAX_DURATION_MS)
    };
    start + Duration::from_millis(base_ms).saturating_add(slack)
}

fn recv_stream(
    stream: &mut TcpStream,
    block_size: usize,
    max_bytes: u64,
    io_timeout: Duration,
    deadline: Option<Instant>,
) -> io::Result<Summary> {
    let mut buf = vec![0u8; block_size];
    let start = Instant::now();
    let mut got: u64 = 0;

    loop {
        if interrupted() {
            break;
        }
        if let Some(dl) = deadline {
            let left = dl.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Errno::ETIMEDOUT);
            }
            stream.set_read_timeout(Some(left.min(io_timeout).max(Duration::from_millis(1))))?;
        }
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                got = got.saturating_add(n as u64);
                if got > max_bytes {
                    return Err(Errno::EFBIG);
                }
                if let Some(dl) = deadline
                    && Instant::now() >= dl
                {
                    return Err(Errno::ETIMEDOUT);
                }
            }
            Err(Errno::EINTR) => continue,
            Err(Errno::EAGAIN | Errno::ETIMEDOUT) => return Err(Errno::ETIMEDOUT),
            Err(e) => return Err(e),
        }
    }

    let elapsed_ns = u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
    Ok(Summary {
        bytes: got,
        elapsed_ns: elapsed_ns.max(1),
    })
}

fn handle_client(mut stream: TcpStream, io_timeout: Duration) -> io::Result<(Handshake, Summary)> {
    stream.set_read_timeout(Some(io_timeout))?;
    stream.set_write_timeout(Some(io_timeout))?;
    let _ = stream.set_nodelay(true);

    let mut raw = [0u8; 24];
    stream.read_exact(&mut raw)?;
    let Some(req) = Handshake::decode(&raw) else {
        let mut ack = [0u8; 8];
        ack[0..4].copy_from_slice(&MAGIC);
        ack[4] = 1;
        let _ = stream.write_all(&ack);
        return Err(Errno::EINVAL);
    };

    let mut ack = [0u8; 8];
    ack[0..4].copy_from_slice(&MAGIC);
    ack[4] = 0;
    stream.write_all(&ack)?;

    let block = req.block_size as usize;
    let summary = if req.mode == MODE_UPLOAD {
        let cap = if req.target_bytes > 0 {
            req.target_bytes.saturating_add(block as u64).min(MAX_BYTES)
        } else {
            MAX_BYTES
        };
        let dl = recv_deadline(&req, io_timeout, Instant::now());
        let stats = recv_stream(&mut stream, block, cap, io_timeout, Some(dl))?;
        stream.write_all(&stats.encode())?;
        stats
    } else {
        let duration =
            (req.duration_ms > 0).then(|| Duration::from_millis(u64::from(req.duration_ms)));
        let target = (req.target_bytes > 0).then_some(req.target_bytes);
        let stats = send_stream(&mut stream, block, duration, target)?;
        let _ = stream.shutdown(Shutdown::Write);
        stats
    };

    Ok((req, summary))
}

fn run_client_addr(target: SocketAddr, req: Handshake, timeout: Duration) -> io::Result<Summary> {
    let mut stream = TcpStream::connect_timeout(&target, timeout)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    let _ = stream.set_nodelay(true);

    stream.write_all(&req.encode())?;
    let mut ack = [0u8; 8];
    stream.read_exact(&mut ack)?;
    if ack[0..4] != MAGIC || ack[4] != 0 {
        return Err(Errno::EPROTO);
    }

    let block = req.block_size as usize;
    if req.mode == MODE_UPLOAD {
        let duration =
            (req.duration_ms > 0).then(|| Duration::from_millis(u64::from(req.duration_ms)));
        let target_bytes = (req.target_bytes > 0).then_some(req.target_bytes);
        let local = send_stream(&mut stream, block, duration, target_bytes)?;
        let _ = stream.shutdown(Shutdown::Write);
        let mut raw = [0u8; 16];
        match stream.read_exact(&mut raw) {
            Ok(()) => Ok(Summary::decode(&raw)),
            Err(_) => Ok(local),
        }
    } else {
        let cap = if req.target_bytes > 0 {
            req.target_bytes.saturating_add(block as u64).min(MAX_BYTES)
        } else {
            MAX_BYTES
        };
        let dl = (req.duration_ms > 0).then(|| recv_deadline(&req, timeout, Instant::now()));
        recv_stream(&mut stream, block, cap, timeout, dl)
    }
}

fn run_server(bind_ip: Ipv4Addr, port: u16, one_off: bool, timeout: Duration) -> i32 {
    let bind_addr = SocketAddrV4::new(bind_ip, port);
    let listener = match TcpListener::bind(bind_addr) {
        Ok(l) => l,
        Err(e) => return common::fail("netspeed", &bind_addr.to_string(), e),
    };
    let _ = listener.set_nonblocking(true);
    let local = listener.local_addr().unwrap_or(bind_addr.into());
    println!("netspeed: listening on {local}");

    loop {
        if interrupted() {
            return 0;
        }
        match poll::wait_readable(&listener, Some(POLL_STEP)) {
            Ok(false) => continue,
            Ok(true) => {}
            Err(Errno::EINTR) => continue,
            Err(e) => return common::fail("netspeed", "poll", e),
        }
        match listener.accept() {
            Ok((stream, peer)) => {
                match handle_client(stream, timeout) {
                    Ok((req, summary)) => {
                        let dir = if req.mode == MODE_UPLOAD {
                            "received from"
                        } else {
                            "sent to"
                        };
                        println!("netspeed: {dir} {peer}: {}", format_rate(summary));
                    }
                    Err(e) => {
                        eprintln!("netspeed: {peer}: {e}");
                    }
                }
                if one_off {
                    return 0;
                }
            }
            Err(Errno::EAGAIN | Errno::EINTR) => continue,
            Err(e) => return common::fail("netspeed", "accept", e),
        }
    }
}

/// Entry point for `netspeed`.
pub fn main(args: &[String]) -> i32 {
    let matches = match common::parse(&command(), args) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let server_mode = matches.flag("server");
    let one_off = matches.flag("one-off");
    let reverse = matches.flag("reverse");

    let port = match matches.value("port") {
        Some(raw) => match parse_port(raw) {
            Some(p) => p,
            None => {
                return common::usage(
                    "netspeed",
                    format!("invalid port '{}'", common::sanitize(raw)),
                );
            }
        },
        None => DEFAULT_PORT,
    };

    let timeout = match matches.value("timeout") {
        Some(raw) => match parse_duration_secs(raw, 100, 3600) {
            Some(d) => d,
            None => {
                return common::usage(
                    "netspeed",
                    format!("invalid timeout '{}'", common::sanitize(raw)),
                );
            }
        },
        None => Duration::from_secs(10),
    };

    let _ = signal::notify(signal::SIGINT);
    let _ = signal::notify(signal::SIGTERM);

    if server_mode {
        let bind_ip = match matches.value("bind") {
            Some(raw) => match raw.parse::<Ipv4Addr>() {
                Ok(ip) => ip,
                Err(_) => {
                    return common::usage(
                        "netspeed",
                        format!("invalid bind address '{}'", common::sanitize(raw)),
                    );
                }
            },
            None => Ipv4Addr::UNSPECIFIED,
        };
        return run_server(bind_ip, port, one_off, timeout);
    }

    let Some(host) = matches.positional(0) else {
        return common::usage("netspeed", "missing HOST (or use -s for server mode)");
    };

    let block_size = match matches.value("block") {
        Some(raw) => match parse_size(raw) {
            Some(sz) if (MIN_BLOCK as u64..=MAX_BLOCK as u64).contains(&sz) => sz as usize,
            _ => {
                return common::usage(
                    "netspeed",
                    format!(
                        "block size '{}' must be between {} and {}",
                        common::sanitize(raw),
                        MIN_BLOCK,
                        MAX_BLOCK
                    ),
                );
            }
        },
        None => DEFAULT_BLOCK,
    };

    let (duration_ms, target_bytes) = if let Some(raw_bytes) = matches.value("bytes") {
        match parse_size(raw_bytes) {
            Some(b) if b > 0 && b <= MAX_BYTES => (0u32, b),
            _ => {
                return common::usage(
                    "netspeed",
                    format!("invalid byte count '{}'", common::sanitize(raw_bytes)),
                );
            }
        }
    } else {
        let dur = match matches.value("time") {
            Some(raw) => match parse_duration_secs(raw, 100, u64::from(MAX_DURATION_MS / 1000)) {
                Some(d) => d,
                None => {
                    return common::usage(
                        "netspeed",
                        format!("invalid duration '{}'", common::sanitize(raw)),
                    );
                }
            },
            None => Duration::from_secs(DEFAULT_TIME_SECS),
        };
        let ms = u32::try_from(dur.as_millis())
            .unwrap_or(MAX_DURATION_MS)
            .max(1);
        (ms, 0u64)
    };

    let ip = match resolve_one(host) {
        Ok(ip) => ip,
        Err(e) => return common::fail("netspeed", host, e),
    };
    let target = SocketAddr::from((ip, port));

    let req = Handshake {
        mode: if reverse { MODE_REVERSE } else { MODE_UPLOAD },
        duration_ms,
        block_size: block_size as u32,
        target_bytes,
    };

    match run_client_addr(target, req, timeout) {
        Ok(summary) => {
            let dir = if reverse {
                "download from"
            } else {
                "upload to"
            };
            println!(
                "netspeed: {dir} {} ({target}): {}",
                common::sanitize(host),
                format_rate(summary)
            );
            0
        }
        Err(e) => common::fail("netspeed", &format!("{host}:{port}"), e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fe_ulib::thread;

    #[test]
    fn handshake_roundtrip_and_validation() {
        let req = Handshake {
            mode: MODE_UPLOAD,
            duration_ms: 2000,
            block_size: 65_536,
            target_bytes: 0,
        };
        let raw = req.encode();
        assert_eq!(Handshake::decode(&raw), Some(req));

        // Corrupt magic
        let mut bad = raw;
        bad[0] = b'X';
        assert_eq!(Handshake::decode(&bad), None);

        // Zero duration and zero bytes
        let empty = Handshake {
            mode: MODE_UPLOAD,
            duration_ms: 0,
            block_size: 65_536,
            target_bytes: 0,
        };
        assert_eq!(Handshake::decode(&empty.encode()), None);

        // Oversized block
        let big = Handshake {
            mode: MODE_REVERSE,
            duration_ms: 1000,
            block_size: (MAX_BLOCK as u32) + 1,
            target_bytes: 0,
        };
        assert_eq!(Handshake::decode(&big.encode()), None);
    }

    #[test]
    fn summary_rate_math() {
        let s = Summary {
            bytes: 12_500_000,
            elapsed_ns: 1_000_000_000,
        };
        assert!((s.mbit_per_sec() - 100.0).abs() < 1e-6);
        assert!(format_rate(s).contains("100.00 Mbit/s"));
    }

    #[test]
    fn loopback_upload_and_reverse() {
        for mode in [MODE_UPLOAD, MODE_REVERSE] {
            let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
            let addr = listener.local_addr().unwrap();
            let srv = thread::spawn(move || {
                let (stream, _) = listener.accept().unwrap();
                handle_client(stream, Duration::from_secs(5)).unwrap()
            });

            let target_bytes = 256 * 1024u64;
            let req = Handshake {
                mode,
                duration_ms: 0,
                block_size: 16 * 1024,
                target_bytes,
            };
            let client_summary = run_client_addr(addr, req, Duration::from_secs(5)).unwrap();
            let (_, srv_summary) = srv.join().unwrap();

            assert_eq!(client_summary.bytes, target_bytes);
            assert_eq!(srv_summary.bytes, target_bytes);
            assert!(client_summary.mbit_per_sec() > 0.0);
        }
    }

    #[test]
    fn cli_upload_and_reverse_against_local_server() {
        for extra in [Vec::<String>::new(), vec![String::from("-R")]] {
            let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
            let port = listener.local_addr().unwrap().port();
            let srv = thread::spawn(move || {
                let (s, _) = listener.accept().unwrap();
                handle_client(s, Duration::from_secs(5)).unwrap()
            });
            let mut argv = vec![
                String::from("-p"),
                port.to_string(),
                String::from("-n"),
                String::from("64K"),
                String::from("-B"),
                String::from("16K"),
            ];
            argv.extend(extra);
            argv.push(String::from("127.0.0.1"));
            let code = main(&argv);
            let (_, stats) = srv.join().unwrap();
            assert_eq!(code, 0);
            assert_eq!(stats.bytes, 65_536);
        }
        assert_eq!(main(&[]), 2);
        assert_eq!(
            main(&[
                String::from("-p"),
                String::from("0"),
                String::from("127.0.0.1")
            ]),
            2
        );
    }
    #[test]
    fn slow_drip_upload_client_is_cut_off_at_deadline() {
        let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let started = Instant::now();
            let res = handle_client(stream, Duration::from_millis(250));
            (res, started.elapsed())
        });

        let mut cli = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
        let _ = cli.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = cli.set_write_timeout(Some(Duration::from_millis(250)));
        let req = Handshake {
            mode: MODE_UPLOAD,
            duration_ms: 150,
            block_size: 4096,
            target_bytes: 0,
        };
        cli.write_all(&req.encode()).unwrap();
        let mut ack = [0u8; 8];
        cli.read_exact(&mut ack).unwrap();
        assert_eq!(&ack[0..4], &MAGIC);
        assert_eq!(ack[4], 0);

        for _ in 0..30 {
            thread::sleep(Duration::from_millis(40));
            if cli.write_all(&[0x5Au8]).is_err() {
                break;
            }
        }
        drop(cli);

        let (res, elapsed) = srv.join().unwrap();
        assert_eq!(res.unwrap_err(), Errno::ETIMEDOUT);
        assert!(
            elapsed < Duration::from_millis(900),
            "server took too long: {elapsed:?}"
        );

        // Legitimate duration-mode upload finishes cleanly within the deadline.
        let listener2 = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let srv2 = thread::spawn(move || {
            let (stream, _) = listener2.accept().unwrap();
            handle_client(stream, Duration::from_secs(2)).unwrap()
        });
        let req2 = Handshake {
            mode: MODE_UPLOAD,
            duration_ms: 80,
            block_size: 4096,
            target_bytes: 0,
        };
        let cli_summary = run_client_addr(addr2, req2, Duration::from_secs(2)).unwrap();
        let (_, srv_summary) = srv2.join().unwrap();
        assert!(cli_summary.bytes > 0);
        assert_eq!(cli_summary.bytes, srv_summary.bytes);
    }
}
