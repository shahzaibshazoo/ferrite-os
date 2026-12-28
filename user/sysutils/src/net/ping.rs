//! `ping`: send ICMP echo requests and report round-trip statistics.

use fe_ulib::net::{Ipv4Addr, PingSocket};
use fe_ulib::prelude::*;
use fe_ulib::time::Instant;
use fe_ulib::{Errno, io, poll, rand, signal};
use fe_util::args::Command;

use super::{parse_duration_secs, resolve_one, sqrt_f64};
use crate::common;

const ICMP_ECHO_REPLY: u8 = 0;
const ICMP_ECHO_REQUEST: u8 = 8;
const MAX_PAYLOAD: usize = 16_384;

/// RFC 1071 internet checksum.
pub fn icmp_checksum(data: &[u8]) -> u16 {
    let mut sum = 0u32;
    let (chunks, rem) = data.as_chunks::<2>();
    for pair in chunks {
        sum += u32::from(u16::from_be_bytes(*pair));
    }
    if let Some(&last) = rem.first() {
        sum += u32::from(last) << 8;
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

/// Build an ICMP echo request with `id`, `seq`, `nonce` and `payload_len` bytes.
pub fn build_echo_request(id: u16, seq: u16, nonce: u64, payload_len: usize) -> Vec<u8> {
    let mut packet = vec![0u8; 8 + payload_len];
    packet[0] = ICMP_ECHO_REQUEST;
    packet[1] = 0;
    packet[4..6].copy_from_slice(&id.to_be_bytes());
    packet[6..8].copy_from_slice(&seq.to_be_bytes());
    let nonce_bytes = nonce.to_be_bytes();
    for i in 0..payload_len {
        packet[8 + i] = if i < 8 {
            nonce_bytes[i]
        } else {
            (i & 0xFF) as u8
        };
    }
    let csum = icmp_checksum(&packet);
    packet[2..4].copy_from_slice(&csum.to_be_bytes());
    packet
}

/// Check whether `packet` is a valid echo reply for `(seq, expected_payload)`.
pub fn match_echo_reply(packet: &[u8], expected_seq: u16, expected_payload: &[u8]) -> bool {
    if packet.len() < 8 || packet[0] != ICMP_ECHO_REPLY || packet[1] != 0 {
        return false;
    }
    let seq = u16::from_be_bytes([packet[6], packet[7]]);
    seq == expected_seq && &packet[8..] == expected_payload
}

/// Running round-trip statistics in microseconds.
#[derive(Default, Debug)]
pub struct Stats {
    pub sent: u64,
    pub received: u64,
    min_us: u64,
    max_us: u64,
    sum_us: f64,
    sum_sq_us: f64,
}

impl Stats {
    pub fn record(&mut self, rtt: Duration) {
        let us = u64::try_from(rtt.as_micros()).unwrap_or(u64::MAX);
        if self.received == 0 {
            self.min_us = us;
            self.max_us = us;
        } else {
            self.min_us = self.min_us.min(us);
            self.max_us = self.max_us.max(us);
        }
        self.received += 1;
        let f = us as f64;
        self.sum_us += f;
        self.sum_sq_us += f * f;
    }

    pub fn loss_percent(&self) -> u64 {
        (self.sent.saturating_sub(self.received) * 100)
            .checked_div(self.sent)
            .unwrap_or(0)
    }

    /// `(min_ms, avg_ms, max_ms, mdev_ms)` when at least one reply arrived.
    pub fn rtt_ms(&self) -> Option<(f64, f64, f64, f64)> {
        if self.received == 0 {
            return None;
        }
        let n = self.received as f64;
        let avg = self.sum_us / n;
        let var = (self.sum_sq_us / n - avg * avg).max(0.0);
        let mdev = sqrt_f64(var);
        Some((
            self.min_us as f64 / 1000.0,
            avg / 1000.0,
            self.max_us as f64 / 1000.0,
            mdev / 1000.0,
        ))
    }
}

fn sleep_interruptible(duration: Duration) -> bool {
    let deadline = Instant::now() + duration;
    loop {
        if signal::take().is_some() {
            return true;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return false;
        }
        let step = left.min(Duration::from_millis(100));
        let mut empty: [poll::PollFd; 0] = [];
        if let Err(Errno::EINTR) = poll::poll(&mut empty, Some(step)) {
            return true;
        }
    }
}

pub fn main(args: &[String]) -> i32 {
    let command = Command::new("ping")
        .about("Send ICMP echo requests to a network host.")
        .option('c', "count", "COUNT", "Stop after sending COUNT packets")
        .option(
            'i',
            "interval",
            "SECONDS",
            "Wait SECONDS between packets (default 1)",
        )
        .option('s', "size", "BYTES", "Payload bytes to send (default 56)")
        .option(
            'W',
            "timeout",
            "SECONDS",
            "Time to wait for each reply (default 1)",
        )
        .option('t', "ttl", "TTL", "Time to live (1 to 255)")
        .flag('q', "quiet", "Only print the summary lines")
        .positional("HOST", "Host name or IPv4 address", 1, 1);
    let m = match common::parse(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let count = match m.parsed::<u64>("count") {
        Ok(Some(0)) => return common::usage("ping", "count must be at least 1"),
        Ok(c) => c,
        Err(e) => return common::usage("ping", e),
    };
    let interval = match m.value("interval") {
        Some(v) => match parse_duration_secs(v, 10, 3600) {
            Some(d) => d,
            None => return common::usage("ping", "interval must be between 0.01 and 3600 seconds"),
        },
        None => Duration::from_secs(1),
    };
    let size = match m.parsed::<usize>("size") {
        Ok(Some(s)) if s > MAX_PAYLOAD => {
            return common::usage("ping", format!("size must be at most {MAX_PAYLOAD}"));
        }
        Ok(Some(s)) => s,
        Ok(None) => 56,
        Err(e) => return common::usage("ping", e),
    };
    let timeout = match m.value("timeout") {
        Some(v) => match parse_duration_secs(v, 10, 3600) {
            Some(d) => d,
            None => return common::usage("ping", "timeout must be between 0.01 and 3600 seconds"),
        },
        None => Duration::from_secs(1),
    };
    let ttl = match m.parsed::<u32>("ttl") {
        Ok(Some(t)) if (1..=255).contains(&t) => Some(t),
        Ok(None) => None,
        Ok(Some(_)) => return common::usage("ping", "ttl must be between 1 and 255"),
        Err(e) => return common::usage("ping", e),
    };
    let quiet = m.flag("quiet");
    let host = m.positional(0).unwrap_or("");
    let target: Ipv4Addr = match resolve_one(host) {
        Ok(ip) => ip,
        Err(e) => return common::fail("ping", host, e),
    };
    let socket = match PingSocket::new() {
        Ok(s) => s,
        Err(e) => return common::fail("ping", "cannot open ping socket", e),
    };
    if let Some(t) = ttl
        && let Err(e) = socket.set_ttl(t)
    {
        return common::fail("ping", "cannot set ttl", e);
    }

    let _ = signal::notify(signal::SIGINT);
    let _ = signal::notify(signal::SIGTERM);

    let safe_host = common::sanitize(host);
    println!(
        "PING {safe_host} ({target}) {size}({}) bytes of data.",
        size + 28
    );
    let _ = io::Write::flush(&mut io::stdout());

    let id = (rand::u64() as u16).max(1);
    let total_start = Instant::now();
    let mut stats = Stats::default();
    let mut recv_buf = vec![0u8; (size + 64).max(128)];

    let limit = count.unwrap_or(u64::MAX);
    for seq_idx in 1..=limit {
        if signal::take().is_some() {
            break;
        }
        let seq = (seq_idx & 0xFFFF) as u16;
        let nonce = rand::u64();
        let req = build_echo_request(id, seq, nonce, size);
        let sent_at = Instant::now();
        match socket.send_to(&req, target) {
            Ok(_) => stats.sent += 1,
            Err(Errno::EINTR) => break,
            Err(e) => {
                common::fail("ping", host, e);
                break;
            }
        }

        let deadline = sent_at + timeout;
        let mut got_reply = false;
        let mut interrupted = false;
        loop {
            if signal::take().is_some() {
                interrupted = true;
                break;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let wait = left.min(Duration::from_millis(100));
            match poll::wait_readable(&socket, Some(wait)) {
                Ok(true) => match socket.recv_from(&mut recv_buf) {
                    Ok((n, from)) => {
                        let pkt = &recv_buf[..n.min(recv_buf.len())];
                        if from == target && match_echo_reply(pkt, seq, &req[8..]) {
                            let rtt = sent_at.elapsed();
                            stats.record(rtt);
                            got_reply = true;
                            if !quiet {
                                let ms = rtt.as_micros() as f64 / 1000.0;
                                println!(
                                    "{n} bytes from {from}: icmp_seq={seq_idx} time={ms:.2} ms"
                                );
                                let _ = io::Write::flush(&mut io::stdout());
                            }
                            break;
                        }
                    }
                    Err(Errno::EAGAIN) => {}
                    Err(Errno::EINTR) => {
                        interrupted = true;
                        break;
                    }
                    Err(_) => break,
                },
                Ok(false) => {}
                Err(Errno::EINTR) => {
                    interrupted = true;
                    break;
                }
                Err(_) => break,
            }
        }
        let _ = got_reply;
        if interrupted || seq_idx == limit {
            break;
        }
        let elapsed = sent_at.elapsed();
        if elapsed < interval && sleep_interruptible(interval - elapsed) {
            break;
        }
    }

    let total_ms = total_start.elapsed().as_millis();
    println!();
    println!("--- {safe_host} ping statistics ---");
    println!(
        "{} packets transmitted, {} received, {}% packet loss, time {total_ms}ms",
        stats.sent,
        stats.received,
        stats.loss_percent()
    );
    if let Some((min, avg, max, mdev)) = stats.rtt_ms() {
        println!("rtt min/avg/max/mdev = {min:.3}/{avg:.3}/{max:.3}/{mdev:.3} ms");
    }
    if stats.received > 0 { 0 } else { 1 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksum_and_packet_round_trip() {
        let req = build_echo_request(0x1234, 7, 0x0102_0304_0506_0708, 56);
        assert_eq!(req.len(), 64);
        assert_eq!(req[0], ICMP_ECHO_REQUEST);
        assert_eq!(icmp_checksum(&req), 0);

        let mut reply = req.clone();
        reply[0] = ICMP_ECHO_REPLY;
        reply[2..4].copy_from_slice(&[0, 0]);
        let csum = icmp_checksum(&reply);
        reply[2..4].copy_from_slice(&csum.to_be_bytes());
        assert_eq!(icmp_checksum(&reply), 0);
        assert!(match_echo_reply(&reply, 7, &req[8..]));
        assert!(!match_echo_reply(&reply, 8, &req[8..]));
        assert!(!match_echo_reply(&reply[..4], 7, &req[8..]));
    }

    #[test]
    fn statistics_calculation() {
        let mut s = Stats {
            sent: 4,
            ..Stats::default()
        };
        s.record(Duration::from_millis(10));
        s.record(Duration::from_millis(20));
        s.record(Duration::from_millis(30));
        assert_eq!(s.loss_percent(), 25);
        let (min, avg, max, mdev) = s.rtt_ms().unwrap();
        assert!((min - 10.0).abs() < 0.01);
        assert!((avg - 20.0).abs() < 0.01);
        assert!((max - 30.0).abs() < 0.01);
        assert!((mdev - 8.165).abs() < 0.05);
    }

    #[test]
    fn ping_loopback_if_permitted() {
        if matches!(PingSocket::new(), Err(Errno::EACCES | Errno::EPERM)) {
            return;
        }
        let args: Vec<String> = ["-c", "2", "-i", "0.05", "-s", "32", "-W", "1", "127.0.0.1"]
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(main(&args), 0);
    }
}
