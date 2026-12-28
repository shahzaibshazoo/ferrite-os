//! `nslookup` and `host`: direct DNS queries with strict wire parsing.

use fe_ulib::io::{Read, Write};
use fe_ulib::net::{Ipv4Addr, Ipv6Addr, SocketAddrV4, TcpStream, UdpSocket};
use fe_ulib::prelude::*;
use fe_ulib::time::Instant;
use fe_ulib::{Errno, fs, rand};
use fe_util::args::Command;

use super::{dns_servers, parse_duration_secs, parse_port, resolve_one};
use crate::common;

const DNS_PORT: u16 = 53;
const CLASS_IN: u16 = 1;
const HEADER_LEN: usize = 12;
const NAME_WIRE_MAX: usize = 255;
const STRAY_MAX: usize = 64;
const MAX_RECORDS: usize = 256;

/// Supported DNS record types.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum QType {
    A = 1,
    Ns = 2,
    Cname = 5,
    Soa = 6,
    Ptr = 12,
    Mx = 15,
    Txt = 16,
    Aaaa = 28,
    Srv = 33,
    Any = 255,
}

impl QType {
    pub fn parse(name: &str) -> Option<QType> {
        match name.to_ascii_uppercase().as_str() {
            "A" => Some(QType::A),
            "NS" => Some(QType::Ns),
            "CNAME" => Some(QType::Cname),
            "SOA" => Some(QType::Soa),
            "PTR" => Some(QType::Ptr),
            "MX" => Some(QType::Mx),
            "TXT" => Some(QType::Txt),
            "AAAA" => Some(QType::Aaaa),
            "SRV" => Some(QType::Srv),
            "ANY" => Some(QType::Any),
            _ => None,
        }
    }

    pub fn code(self) -> u16 {
        self as u16
    }

    pub fn label(self) -> &'static str {
        match self {
            QType::A => "A",
            QType::Ns => "NS",
            QType::Cname => "CNAME",
            QType::Soa => "SOA",
            QType::Ptr => "PTR",
            QType::Mx => "MX",
            QType::Txt => "TXT",
            QType::Aaaa => "AAAA",
            QType::Srv => "SRV",
            QType::Any => "ANY",
        }
    }
}

/// Decoded resource record payload.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum RData {
    A(Ipv4Addr),
    Aaaa(Ipv6Addr),
    Ns(String),
    Cname(String),
    Ptr(String),
    Mx {
        pref: u16,
        exchange: String,
    },
    Txt(String),
    Soa {
        mname: String,
        rname: String,
        serial: u32,
        refresh: u32,
        retry: u32,
        expire: u32,
        minimum: u32,
    },
    Srv {
        priority: u16,
        weight: u16,
        port: u16,
        target: String,
    },
    Unknown {
        kind: u16,
        len: usize,
    },
}

/// One decoded DNS answer record.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Record {
    pub name: String,
    pub ttl: u32,
    pub data: RData,
}

/// Outcome of parsing a DNS response message.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Response {
    pub rcode: u8,
    pub truncated: bool,
    pub authoritative: bool,
    pub answers: Vec<Record>,
}

/// Reverse IPv4 address into `<d>.<c>.<b>.<a>.in-addr.arpa`.
pub fn reverse_ipv4(ip: Ipv4Addr) -> String {
    let [a, b, c, d] = ip.octets();
    format!("{d}.{c}.{b}.{a}.in-addr.arpa")
}

/// Encode a domain name into RFC 1035 wire labels.
pub fn encode_name(name: &str) -> Option<Vec<u8>> {
    let name = name.strip_suffix('.').unwrap_or(name);
    if name.is_empty() {
        return Some(vec![0]);
    }
    let mut out = Vec::with_capacity(name.len() + 2);
    for label in name.split('.') {
        if !(1..=63).contains(&label.len()) || !label.bytes().all(|b| b.is_ascii_graphic()) {
            return None;
        }
        out.push(label.len() as u8);
        out.extend(label.bytes());
    }
    out.push(0);
    (out.len() <= NAME_WIRE_MAX).then_some(out)
}

/// Build a standard recursive DNS query packet.
pub fn build_query(id: u16, wire_name: &[u8], qtype: QType) -> Vec<u8> {
    let mut out = Vec::with_capacity(16 + wire_name.len());
    // Standard query with Recursion Desired (RD = 0x0100).
    for word in [id, 0x0100u16, 1, 0, 0, 0] {
        out.extend_from_slice(&word.to_be_bytes());
    }
    out.extend_from_slice(wire_name);
    out.extend_from_slice(&qtype.code().to_be_bytes());
    out.extend_from_slice(&CLASS_IN.to_be_bytes());
    out
}

fn read_u16(msg: &[u8], at: usize) -> Option<u16> {
    let b = msg.get(at..at.checked_add(2)?)?;
    Some(u16::from_be_bytes([b[0], b[1]]))
}

fn read_u32(msg: &[u8], at: usize) -> Option<u32> {
    let b = msg.get(at..at.checked_add(4)?)?;
    Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

/// Read a compressed DNS name safely: pointers must move strictly backwards.
fn read_name(msg: &[u8], start: usize) -> Option<(String, usize)> {
    let mut labels = Vec::new();
    let mut wire_len = 0usize;
    let mut at = start;
    let mut end = None;
    let mut lowest = start;
    loop {
        let len = *msg.get(at)?;
        match len & 0xC0 {
            0x00 if len == 0 => {
                let text = if labels.is_empty() {
                    ".".into()
                } else {
                    labels.join(".")
                };
                return Some((text, end.unwrap_or(at + 1)));
            }
            0x00 => {
                let next = at.checked_add(1)?.checked_add(usize::from(len))?;
                let bytes = msg.get(at + 1..next)?;
                wire_len = wire_len.checked_add(1 + bytes.len())?;
                if wire_len + 1 > NAME_WIRE_MAX {
                    return None;
                }
                labels.push(common::sanitize_bytes(bytes));
                at = next;
            }
            0xC0 => {
                let ptr = usize::from(read_u16(msg, at)? & 0x3FFF);
                if ptr < HEADER_LEN || ptr >= lowest {
                    return None;
                }
                end.get_or_insert(at + 2);
                lowest = ptr;
                at = ptr;
            }
            _ => return None,
        }
    }
}

fn parse_rdata(msg: &[u8], kind: u16, start: usize, end: usize) -> Option<RData> {
    let slice = msg.get(start..end)?;
    match kind {
        1 => {
            let octets: [u8; 4] = slice.try_into().ok()?;
            Some(RData::A(Ipv4Addr::from(octets)))
        }
        2 => {
            let (name, pos) = read_name(msg, start)?;
            (pos == end).then_some(RData::Ns(name))
        }
        5 => {
            let (name, pos) = read_name(msg, start)?;
            (pos == end).then_some(RData::Cname(name))
        }
        6 => {
            let (mname, at) = read_name(msg, start)?;
            let (rname, at) = read_name(msg, at)?;
            if at.checked_add(20)? != end {
                return None;
            }
            Some(RData::Soa {
                mname,
                rname,
                serial: read_u32(msg, at)?,
                refresh: read_u32(msg, at + 4)?,
                retry: read_u32(msg, at + 8)?,
                expire: read_u32(msg, at + 12)?,
                minimum: read_u32(msg, at + 16)?,
            })
        }
        12 => {
            let (name, pos) = read_name(msg, start)?;
            (pos == end).then_some(RData::Ptr(name))
        }
        15 => {
            let pref = read_u16(msg, start)?;
            let (exchange, pos) = read_name(msg, start.checked_add(2)?)?;
            (pos == end).then_some(RData::Mx { pref, exchange })
        }
        16 => {
            let mut text = String::new();
            let mut at = start;
            while at < end {
                let len = usize::from(*msg.get(at)?);
                let next = at.checked_add(1)?.checked_add(len)?;
                if next > end {
                    return None;
                }
                text.push_str(&common::sanitize_bytes(&msg[at + 1..next]));
                at = next;
            }
            Some(RData::Txt(text))
        }
        28 => {
            let octets: [u8; 16] = slice.try_into().ok()?;
            Some(RData::Aaaa(Ipv6Addr::from(octets)))
        }
        33 => {
            let priority = read_u16(msg, start)?;
            let weight = read_u16(msg, start.checked_add(2)?)?;
            let port = read_u16(msg, start.checked_add(4)?)?;
            let (target, pos) = read_name(msg, start.checked_add(6)?)?;
            (pos == end).then_some(RData::Srv {
                priority,
                weight,
                port,
                target,
            })
        }
        _ => Some(RData::Unknown {
            kind,
            len: slice.len(),
        }),
    }
}

/// Parse and validate a DNS reply matching `id`.
pub fn parse_response(msg: &[u8], id: u16) -> Option<Response> {
    if msg.len() < 12 || msg.len() > usize::from(u16::MAX) {
        return None;
    }
    if read_u16(msg, 0)? != id {
        return None;
    }
    let flags = read_u16(msg, 2)?;
    // Must be a standard response (QR=1, Opcode=0).
    if flags & 0x8000 == 0 || flags & 0x7800 != 0 {
        return None;
    }
    let qdcount = usize::from(read_u16(msg, 4)?);
    let ancount = usize::from(read_u16(msg, 6)?);
    if qdcount > 16 {
        return None;
    }
    let mut at = 12;
    for _ in 0..qdcount {
        let (_, next) = read_name(msg, at)?;
        at = next.checked_add(4)?;
        if at > msg.len() {
            return None;
        }
    }
    let rcode = (flags & 0x000F) as u8;
    let truncated = flags & 0x0200 != 0;
    let authoritative = flags & 0x0400 != 0;
    let mut answers = Vec::new();
    for _ in 0..ancount.min(MAX_RECORDS) {
        if at >= msg.len() {
            if truncated {
                break;
            }
            return None;
        }
        let (name, pos) = match read_name(msg, at) {
            Some(v) => v,
            None if truncated => break,
            None => return None,
        };
        let (kind, ttl, rdlen) = match (
            read_u16(msg, pos),
            read_u32(msg, pos + 4),
            read_u16(msg, pos + 8),
        ) {
            (Some(k), Some(t), Some(l)) => (k, t, usize::from(l)),
            _ if truncated => break,
            _ => return None,
        };
        let data_start = pos + 10;
        let data_end = data_start.checked_add(rdlen)?;
        if data_end > msg.len() {
            if truncated {
                break;
            }
            return None;
        }
        if let Some(data) = parse_rdata(msg, kind, data_start, data_end) {
            answers.push(Record { name, ttl, data });
        } else if !truncated {
            return None;
        }
        at = data_end;
    }
    Some(Response {
        rcode,
        truncated,
        authoritative,
        answers,
    })
}

fn rcode_name(rcode: u8) -> &'static str {
    match rcode {
        0 => "NOERROR",
        1 => "FORMERR",
        2 => "SERVFAIL",
        3 => "NXDOMAIN",
        4 => "NOTIMP",
        5 => "REFUSED",
        _ => "ERROR",
    }
}

/// Send one DNS query over UDP.
fn query_udp(
    server: SocketAddrV4,
    wire: &[u8],
    qtype: QType,
    timeout: Duration,
) -> fe_ulib::Result<Response> {
    let socket = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0))?;
    socket.connect(server)?;
    let id = rand::u64() as u16;
    let pkt = build_query(id, wire, qtype);
    socket.send(&pkt)?;
    let deadline = Instant::now() + timeout;
    let mut buf = vec![0u8; 4096];
    let mut strays = 0;
    while strays < STRAY_MAX {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(Errno::ETIMEDOUT);
        }
        socket.set_read_timeout(Some(left))?;
        match socket.recv(&mut buf) {
            Ok(n) => {
                if let Some(resp) = parse_response(&buf[..n.min(buf.len())], id) {
                    return Ok(resp);
                }
                strays += 1;
            }
            Err(Errno::EAGAIN) => return Err(Errno::ETIMEDOUT),
            Err(Errno::EINTR) => {}
            Err(e) => return Err(e),
        }
    }
    Err(Errno::ETIMEDOUT)
}

/// Send one DNS query over TCP with RFC 1035 2-byte length framing.
fn query_tcp(
    server: SocketAddrV4,
    wire: &[u8],
    qtype: QType,
    timeout: Duration,
) -> fe_ulib::Result<Response> {
    let deadline = Instant::now() + timeout;
    let mut stream = TcpStream::connect_timeout(&server.into(), timeout)?;
    stream.set_write_timeout(Some(timeout))?;
    let id = rand::u64() as u16;
    let pkt = build_query(id, wire, qtype);
    let len = u16::try_from(pkt.len()).map_err(|_| Errno::EMSGSIZE)?;
    let mut framed = Vec::with_capacity(pkt.len() + 2);
    framed.extend_from_slice(&len.to_be_bytes());
    framed.extend_from_slice(&pkt);
    stream.write_all(&framed)?;

    let mut read_exact_deadline = |mut out: &mut [u8]| -> fe_ulib::Result<()> {
        while !out.is_empty() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Errno::ETIMEDOUT);
            }
            stream.set_read_timeout(Some(left))?;
            match stream.read(out) {
                Ok(0) => return Err(Errno::EPROTO),
                Ok(n) => out = &mut out[n..],
                Err(Errno::EINTR) => {}
                Err(Errno::EAGAIN) => return Err(Errno::ETIMEDOUT),
                Err(e) => return Err(e),
            }
        }
        Ok(())
    };
    let mut header = [0u8; 2];
    read_exact_deadline(&mut header)?;
    let body_len = usize::from(u16::from_be_bytes(header));
    let mut body = vec![0u8; body_len];
    read_exact_deadline(&mut body)?;
    parse_response(&body, id).ok_or(Errno::EPROTO)
}

/// Run a query against `servers`, retrying once over UDP and falling back to TCP if truncated.
pub fn query_servers(
    servers: &[SocketAddrV4],
    name: &str,
    qtype: QType,
    timeout: Duration,
    force_tcp: bool,
) -> fe_ulib::Result<(SocketAddrV4, Response)> {
    let wire = encode_name(name).ok_or(Errno::EINVAL)?;
    if servers.is_empty() {
        return Err(Errno::ENETUNREACH);
    }
    let mut last_err = Errno::ETIMEDOUT;
    for &server in servers {
        let res = if force_tcp {
            query_tcp(server, &wire, qtype, timeout)
        } else {
            match query_udp(server, &wire, qtype, timeout) {
                Ok(resp) if resp.truncated => match query_tcp(server, &wire, qtype, timeout) {
                    Ok(full) => Ok(full),
                    Err(_) => Ok(resp),
                },
                Err(Errno::ETIMEDOUT) => query_udp(server, &wire, qtype, timeout),
                other => other,
            }
        };
        match res {
            Ok(resp) => return Ok((server, resp)),
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

/// Discover default DNS servers from interfaces or `/etc/resolv.conf`.
fn default_servers(port: u16) -> Vec<SocketAddrV4> {
    let mut ips = dns_servers();
    if ips.is_empty()
        && let Ok(text) = fs::read_to_string("/etc/resolv.conf")
    {
        for line in text.lines() {
            let mut words = line.split_whitespace();
            if words.next() == Some("nameserver")
                && let Some(Ok(ip)) = words.next().map(str::parse::<Ipv4Addr>)
                && !ips.contains(&ip)
            {
                ips.push(ip);
            }
        }
    }
    ips.into_iter()
        .map(|ip| SocketAddrV4::new(ip, port))
        .collect()
}

/// Parse an explicit server argument `HOST` or `HOST:PORT`.
fn parse_server(text: &str, default_port: u16) -> fe_ulib::Result<SocketAddrV4> {
    if let Some((host, port_str)) = text.rsplit_once(':')
        && let Some(port) = parse_port(port_str)
    {
        let ip = resolve_one(host)?;
        return Ok(SocketAddrV4::new(ip, port));
    }
    let ip = resolve_one(text)?;
    Ok(SocketAddrV4::new(ip, default_port))
}

fn resolve_target_and_type(query: &str, explicit_type: Option<QType>) -> (String, QType) {
    if let Ok(ip) = query.parse::<Ipv4Addr>()
        && explicit_type.is_none()
    {
        return (reverse_ipv4(ip), QType::Ptr);
    }
    (query.to_string(), explicit_type.unwrap_or(QType::A))
}

fn format_nslookup(
    server: SocketAddrV4,
    query: &str,
    qtype: QType,
    resp: &Response,
) -> Vec<String> {
    let mut out = vec![
        format!("Server:\t\t{}", server.ip()),
        format!("Address:\t{}#{}", server.ip(), server.port()),
        String::new(),
    ];
    if resp.rcode != 0 {
        out.push(format!(
            "server cannot find {}: {}",
            common::sanitize(query),
            rcode_name(resp.rcode)
        ));
        return out;
    }
    if !resp.authoritative {
        out.push("Non-authoritative answer:".into());
    }
    if resp.answers.is_empty() {
        out.push(format!(
            "No {} records found for {}",
            qtype.label(),
            common::sanitize(query)
        ));
        return out;
    }
    for rec in &resp.answers {
        match &rec.data {
            RData::A(ip) => {
                out.push(format!("Name:\t{}", rec.name));
                out.push(format!("Address: {ip}"));
            }
            RData::Aaaa(ip) => {
                out.push(format!("Name:\t{}", rec.name));
                out.push(format!("Address: {ip}"));
            }
            RData::Cname(target) => out.push(format!("{}\tcanonical name = {target}.", rec.name)),
            RData::Ns(ns) => out.push(format!("{}\tnameserver = {ns}.", rec.name)),
            RData::Ptr(ptr) => out.push(format!("{}\tname = {ptr}.", rec.name)),
            RData::Mx { pref, exchange } => {
                out.push(format!("{}\tmail exchanger = {pref} {exchange}.", rec.name))
            }
            RData::Txt(text) => out.push(format!("{}\ttext = \"{text}\"", rec.name)),
            RData::Soa {
                mname,
                rname,
                serial,
                refresh,
                retry,
                expire,
                minimum,
            } => {
                out.push(format!("{}\torigin = {mname}", rec.name));
                out.push(format!("\tmail addr = {rname}"));
                out.push(format!("\tserial = {serial}"));
                out.push(format!("\trefresh = {refresh}"));
                out.push(format!("\tretry = {retry}"));
                out.push(format!("\texpire = {expire}"));
                out.push(format!("\tminimum = {minimum}"));
            }
            RData::Srv {
                priority,
                weight,
                port,
                target,
            } => out.push(format!(
                "{}\tservice = {priority} {weight} {port} {target}.",
                rec.name
            )),
            RData::Unknown { kind, len } => {
                out.push(format!("{}\ttype {kind} ({len} bytes)", rec.name))
            }
        }
    }
    out
}

fn format_host(query: &str, qtype: QType, resp: &Response, verbose: bool) -> Vec<String> {
    let mut out = Vec::new();
    if verbose {
        out.push(format!(
            "Status: {}, answers: {}",
            rcode_name(resp.rcode),
            resp.answers.len()
        ));
    }
    if resp.rcode != 0 {
        out.push(format!(
            "Host {} not found: {}({})",
            common::sanitize(query),
            resp.rcode,
            rcode_name(resp.rcode)
        ));
        return out;
    }
    if resp.answers.is_empty() {
        out.push(format!(
            "{} has no {} record",
            common::sanitize(query),
            qtype.label()
        ));
        return out;
    }
    for rec in &resp.answers {
        match &rec.data {
            RData::A(ip) => out.push(format!("{} has address {ip}", rec.name)),
            RData::Aaaa(ip) => out.push(format!("{} has IPv6 address {ip}", rec.name)),
            RData::Cname(target) => out.push(format!("{} is an alias for {target}.", rec.name)),
            RData::Ns(ns) => out.push(format!("{} name server {ns}.", rec.name)),
            RData::Ptr(ptr) => out.push(format!("{} domain name pointer {ptr}.", rec.name)),
            RData::Mx { pref, exchange } => out.push(format!(
                "{} mail is handled by {pref} {exchange}.",
                rec.name
            )),
            RData::Txt(text) => out.push(format!("{} descriptive text \"{text}\"", rec.name)),
            RData::Soa {
                mname,
                rname,
                serial,
                refresh,
                retry,
                expire,
                minimum,
            } => out.push(format!(
                "{} has SOA record {mname} {rname} {serial} {refresh} {retry} {expire} {minimum}",
                rec.name
            )),
            RData::Srv {
                priority,
                weight,
                port,
                target,
            } => out.push(format!(
                "{} has SRV record {priority} {weight} {port} {target}.",
                rec.name
            )),
            RData::Unknown { kind, len } => {
                out.push(format!("{} has type {kind} record ({len} bytes)", rec.name))
            }
        }
    }
    out
}

/// Normalize traditional `-type=MX` or `-port=53` forms used with `nslookup`.
fn normalize_nslookup_args(args: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len());
    for arg in args {
        if let Some(rest) = arg
            .strip_prefix("-type=")
            .or_else(|| arg.strip_prefix("-query="))
        {
            out.push("--type".into());
            out.push(rest.into());
        } else if let Some(rest) = arg.strip_prefix("-port=") {
            out.push("--port".into());
            out.push(rest.into());
        } else if let Some(rest) = arg.strip_prefix("-timeout=") {
            out.push("--timeout".into());
            out.push(rest.into());
        } else {
            out.push(arg.clone());
        }
    }
    out
}

pub fn nslookup(args: &[String]) -> i32 {
    let normalized = normalize_nslookup_args(args);
    let command = Command::new("nslookup")
        .about("Look up DNS records for a domain name or IPv4 address.")
        .option(
            't',
            "type",
            "TYPE",
            "Record type: A, AAAA, CNAME, MX, NS, PTR, TXT, SOA, SRV, ANY",
        )
        .option('p', "port", "PORT", "DNS server port (default 53)")
        .option(
            'W',
            "timeout",
            "SECONDS",
            "Query timeout in seconds (default 3)",
        )
        .flag('T', "tcp", "Query over TCP instead of UDP")
        .positional("NAME", "Domain name or IPv4 address", 1, 1)
        .positional("SERVER", "Optional DNS server (HOST or HOST:PORT)", 0, 1);
    let m = match common::parse(&command, &normalized) {
        Ok(m) => m,
        Err(code) => return code,
    };
    run_dns("nslookup", &m, false)
}

pub fn host(args: &[String]) -> i32 {
    let command = Command::new("host")
        .about("Look up DNS records and print a short summary.")
        .option(
            't',
            "type",
            "TYPE",
            "Record type: A, AAAA, CNAME, MX, NS, PTR, TXT, SOA, SRV, ANY",
        )
        .option('p', "port", "PORT", "DNS server port (default 53)")
        .option(
            'W',
            "timeout",
            "SECONDS",
            "Query timeout in seconds (default 3)",
        )
        .flag('T', "tcp", "Query over TCP instead of UDP")
        .flag('v', "verbose", "Print status and answer count")
        .positional("NAME", "Domain name or IPv4 address", 1, 1)
        .positional("SERVER", "Optional DNS server (HOST or HOST:PORT)", 0, 1);
    let m = match common::parse(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    run_dns("host", &m, true)
}

fn run_dns(prog: &str, m: &fe_util::args::Matches, short_mode: bool) -> i32 {
    let qtype = match m.value("type") {
        Some(t) => match QType::parse(t) {
            Some(q) => Some(q),
            None => {
                return common::usage(
                    prog,
                    format!("unsupported record type '{}'", common::sanitize(t)),
                );
            }
        },
        None => None,
    };
    let port = match m.value("port") {
        Some(p) => match parse_port(p) {
            Some(port) => port,
            None => return common::usage(prog, format!("invalid port '{}'", common::sanitize(p))),
        },
        None => DNS_PORT,
    };
    let timeout = match m.value("timeout") {
        Some(v) => match parse_duration_secs(v, 50, 120) {
            Some(d) => d,
            None => return common::usage(prog, "timeout must be between 0.05 and 120 seconds"),
        },
        None => Duration::from_secs(3),
    };
    let force_tcp = m.flag("tcp");
    let verbose = short_mode && m.flag("verbose");
    let raw_name = m.positional(0).unwrap_or("");
    let (target_name, effective_type) = resolve_target_and_type(raw_name, qtype);
    let servers = match m.positional(1) {
        Some(s) => match parse_server(s, port) {
            Ok(addr) => vec![addr],
            Err(e) => return common::fail(prog, s, e),
        },
        None => default_servers(port),
    };
    let (server, resp) =
        match query_servers(&servers, &target_name, effective_type, timeout, force_tcp) {
            Ok(pair) => pair,
            Err(e) => return common::fail(prog, raw_name, e),
        };
    let lines = if short_mode {
        format_host(&target_name, effective_type, &resp, verbose)
    } else {
        format_nslookup(server, &target_name, effective_type, &resp)
    };
    for line in lines {
        println!("{line}");
    }
    if resp.rcode == 0 && !resp.answers.is_empty() {
        0
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fe_ulib::net::TcpListener;
    use fe_ulib::thread;

    fn build_reply(
        id: u16,
        flags: u16,
        qname: &[u8],
        qtype: u16,
        records: &[(&[u8], u16, &[u8])],
    ) -> Vec<u8> {
        let mut msg = Vec::new();
        for w in [id, flags, 1u16, records.len() as u16, 0, 0] {
            msg.extend_from_slice(&w.to_be_bytes());
        }
        msg.extend_from_slice(qname);
        msg.extend_from_slice(&qtype.to_be_bytes());
        msg.extend_from_slice(&CLASS_IN.to_be_bytes());
        for &(owner, kind, rdata) in records {
            msg.extend_from_slice(owner);
            msg.extend_from_slice(&kind.to_be_bytes());
            msg.extend_from_slice(&CLASS_IN.to_be_bytes());
            msg.extend_from_slice(&60u32.to_be_bytes());
            msg.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
            msg.extend_from_slice(rdata);
        }
        msg
    }

    #[test]
    fn parses_records_and_rejects_malicious_packets() {
        let qname = encode_name("example.test").unwrap();
        let target = encode_name("mail.example.test").unwrap();
        let mut mx = vec![0, 10];
        mx.extend_from_slice(&target);
        let txt = b"\x0chello\x1b[2Jtxt";
        let msg = build_reply(
            0x4242,
            0x8180,
            &qname,
            QType::Any.code(),
            &[
                (&[0xC0, 12], QType::A.code(), &[127, 0, 0, 9]),
                (&[0xC0, 12], QType::Mx.code(), &mx),
                (&[0xC0, 12], QType::Txt.code(), txt),
            ],
        );
        let resp = parse_response(&msg, 0x4242).unwrap();
        assert_eq!(resp.rcode, 0);
        assert_eq!(resp.answers.len(), 3);
        assert_eq!(resp.answers[0].data, RData::A(Ipv4Addr::new(127, 0, 0, 9)));
        assert_eq!(
            resp.answers[1].data,
            RData::Mx {
                pref: 10,
                exchange: "mail.example.test".into()
            }
        );
        // Control characters in TXT records are sanitized.
        assert_eq!(resp.answers[2].data, RData::Txt("hello?[2Jtxt".into()));

        // Pointer loop must be rejected.
        let mut bad = msg.clone();
        let ptr_at = 12 + qname.len() + 4;
        bad[ptr_at] = 0xC0;
        bad[ptr_at + 1] = ptr_at as u8;
        assert!(parse_response(&bad, 0x4242).is_none());
        assert!(parse_response(&msg, 0x1111).is_none());
    }

    #[test]
    fn queries_local_udp_and_tcp_dns_servers() {
        let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
        udp.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let fe_ulib::net::SocketAddr::V4(addr) = udp.local_addr().unwrap() else {
            panic!("not ipv4")
        };
        let qname = encode_name("demo.local").unwrap();
        let qname_clone = qname.clone();
        let server = thread::spawn(move || {
            let mut buf = [0u8; 512];
            let (n, from) = udp.recv_from(&mut buf).unwrap();
            let id = u16::from_be_bytes([buf[0], buf[1]]);
            let reply = build_reply(
                id,
                0x8580,
                &qname_clone,
                QType::A.code(),
                &[(&[0xC0, 12], QType::A.code(), &[127, 0, 0, 42])],
            );
            udp.send_to(&reply, from).unwrap();
            n
        });
        let (used, resp) = query_servers(
            &[addr],
            "demo.local",
            QType::A,
            Duration::from_secs(2),
            false,
        )
        .unwrap();
        assert_eq!(used, addr);
        assert_eq!(resp.answers[0].data, RData::A(Ipv4Addr::new(127, 0, 0, 42)));
        assert!(server.join().unwrap() > 12);

        // TCP DNS test on 127.0.0.1:0.
        let tcp = TcpListener::bind("127.0.0.1:0").unwrap();
        let fe_ulib::net::SocketAddr::V4(tcp_addr) = tcp.local_addr().unwrap() else {
            panic!("not ipv4")
        };
        let ptr_name = encode_name(&reverse_ipv4(Ipv4Addr::LOCALHOST)).unwrap();
        let ptr_target = encode_name("localhost.test").unwrap();
        let tcp_server = thread::spawn(move || {
            let (mut stream, _) = tcp.accept().unwrap();
            let mut len_buf = [0u8; 2];
            stream.read_exact(&mut len_buf).unwrap();
            let len = usize::from(u16::from_be_bytes(len_buf));
            let mut req = vec![0u8; len];
            stream.read_exact(&mut req).unwrap();
            let id = u16::from_be_bytes([req[0], req[1]]);
            let reply = build_reply(
                id,
                0x8180,
                &ptr_name,
                QType::Ptr.code(),
                &[(&[0xC0, 12], QType::Ptr.code(), &ptr_target)],
            );
            stream
                .write_all(&(reply.len() as u16).to_be_bytes())
                .unwrap();
            stream.write_all(&reply).unwrap();
        });
        let (_, resp) = query_servers(
            &[tcp_addr],
            &reverse_ipv4(Ipv4Addr::LOCALHOST),
            QType::Ptr,
            Duration::from_secs(2),
            true,
        )
        .unwrap();
        assert_eq!(resp.answers[0].data, RData::Ptr("localhost.test".into()));
        tcp_server.join().unwrap();
    }
    #[test]
    fn rejects_compression_pointer_into_dns_header() {
        let qname = encode_name("example.test").unwrap();
        // Byte 4 of the 12-byte DNS header is the high byte of QDCOUNT (0x00),
        // which looks like a root label terminator if header pointers are not rejected.
        let msg = build_reply(
            0x4242,
            0x8180,
            &qname,
            QType::A.code(),
            &[(&[0xC0, 4], QType::A.code(), &[127, 0, 0, 1])],
        );
        let owner_at = 12 + qname.len() + 4;
        assert!(read_name(&msg, owner_at).is_none());
        assert!(parse_response(&msg, 0x4242).is_none());

        // Pointer to byte 11 (last byte of header) must also be rejected.
        let msg11 = build_reply(
            0x4242,
            0x8180,
            &qname,
            QType::A.code(),
            &[(&[0xC0, 11], QType::A.code(), &[127, 0, 0, 1])],
        );
        assert!(read_name(&msg11, owner_at).is_none());
        assert!(parse_response(&msg11, 0x4242).is_none());
    }
}
