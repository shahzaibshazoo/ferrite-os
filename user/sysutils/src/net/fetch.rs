//! HTTP/1.1 client for `fetch`, `wget` and `curl`.
//!
//! Supports GET, HEAD and POST, custom headers, file output, resume with HTTP
//! Range, redirects, chunked transfer decoding, streaming gzip decompression
//! using `miniz_oxide` with CRC-32 checks, progress reporting and timeouts.
//! HTTPS is rejected with a clear message because Ferrite does not have TLS yet.

use core::net::SocketAddr;
use core::time::Duration;

use fe_ulib::fs::{self, File, OpenOptions};
use fe_ulib::io::{Read, Write};
use fe_ulib::net::TcpStream;
use fe_ulib::prelude::*;
use fe_ulib::time::Instant;
use fe_ulib::{Errno, io, path};
use fe_util::args::Command;
use fe_util::text::crc::Crc32;
use fe_util::text::size::human_size;
use miniz_oxide::inflate::stream::{InflateState, inflate};
use miniz_oxide::{DataFormat, MZFlush, MZStatus};

use crate::common;
use crate::net::{parse_duration_secs, resolve_one};

const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const DEFAULT_IO_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_MAX_REDIRECTS: usize = 10;
const MAX_REDIRECTS_CAP: usize = 32;
const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_HEADERS: usize = 128;
const MAX_CHUNK_LINE: usize = 1024;
const MAX_TRAILER_BYTES: usize = 16 * 1024;
const MAX_GZIP_FIELD: usize = 16 * 1024;
const MAX_GZIP_OUTPUT: u64 = 2 * 1024 * 1024 * 1024;
const READ_BUF: usize = 16 * 1024;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(120);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Url {
    scheme: String,
    host: String,
    port: u16,
    path_and_query: String,
}

impl Url {
    fn parse(raw: &str) -> Result<Url, String> {
        let trimmed = raw.trim();
        if trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return Err(String::from("URL contains control characters"));
        }
        let Some((scheme_raw, rest)) = trimmed.split_once("://") else {
            return Err(format!(
                "missing scheme in URL '{}'",
                common::sanitize(trimmed)
            ));
        };
        let scheme = scheme_raw.to_ascii_lowercase();
        if scheme == "https" {
            return Err(String::from(
                "https is not supported yet (no TLS in Ferrite OS)",
            ));
        }
        if scheme != "http" {
            return Err(format!(
                "unsupported URL scheme '{}'",
                common::sanitize(&scheme)
            ));
        }
        let rest = rest.split('#').next().unwrap_or(rest);
        let (authority, path_part) = match rest.find(['/', '?']) {
            Some(idx) => {
                let (a, b) = rest.split_at(idx);
                if b.starts_with('?') {
                    (a, format!("/{b}"))
                } else {
                    (a, b.to_string())
                }
            }
            None => (rest, String::from("/")),
        };
        if authority.is_empty() || authority.contains('@') {
            return Err(format!(
                "invalid host in URL '{}'",
                common::sanitize(trimmed)
            ));
        }
        if authority.starts_with('[') {
            return Err(String::from("IPv6 URLs are not supported"));
        }
        let (host, port) = match authority.rsplit_once(':') {
            Some((h, p)) => {
                let port: u16 = p
                    .parse()
                    .ok()
                    .filter(|&n| n > 0)
                    .ok_or_else(|| format!("invalid port '{}'", common::sanitize(p)))?;
                (h, port)
            }
            None => (authority, 80),
        };
        if host.is_empty()
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
        {
            return Err(format!("invalid host '{}'", common::sanitize(host)));
        }
        if path_part.bytes().any(|b| b <= 0x20 || b == 0x7f) {
            return Err(String::from(
                "URL path contains whitespace or control characters",
            ));
        }
        Ok(Url {
            scheme,
            host: host.to_string(),
            port,
            path_and_query: path_part,
        })
    }

    fn host_header(&self) -> String {
        if self.port == 80 {
            self.host.clone()
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    fn resolve_redirect(&self, location: &str) -> Result<Url, String> {
        let loc = location.trim();
        if loc.is_empty() {
            return Err(String::from("empty Location header"));
        }
        if loc.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return Err(String::from(
                "redirect Location contains control characters",
            ));
        }
        if loc.contains("://") {
            return Url::parse(loc);
        }
        if let Some(rest) = loc.strip_prefix("//") {
            return Url::parse(&format!("{}://{rest}", self.scheme));
        }
        let new_path = if loc.starts_with('/') {
            loc.split('#').next().unwrap_or(loc).to_string()
        } else {
            let base_path = self.path_and_query.split('?').next().unwrap_or("/");
            let dir = match base_path.rfind('/') {
                Some(idx) => &base_path[..=idx],
                None => "/",
            };
            format!("{dir}{}", loc.split('#').next().unwrap_or(loc))
        };
        if new_path.bytes().any(|b| b <= 0x20 || b == 0x7f) {
            return Err(String::from(
                "redirect Location contains whitespace or control characters",
            ));
        }
        Ok(Url {
            scheme: self.scheme.clone(),
            host: self.host.clone(),
            port: self.port,
            path_and_query: new_path,
        })
    }

    /// Derive a safe single-component local filename for `-O` or `wget`.
    fn default_filename(&self) -> String {
        let just_path = self.path_and_query.split('?').next().unwrap_or("/");
        let trimmed = just_path.trim_end_matches('/');
        let base = path::file_name(trimmed).unwrap_or("");
        let clean: String = base
            .chars()
            .filter(|&c| !common::unsafe_char(c) && c != '/' && c != '\\' && c != '\0')
            .collect();
        if clean.is_empty() || clean.starts_with('.') {
            String::from("index.html")
        } else {
            clean
        }
    }
}

#[derive(Clone, Debug)]
enum OutputTarget {
    Stdout,
    File(String),
    RemoteName,
    Discard,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResumeMode {
    None,
    Auto,
    Offset(u64),
}

struct RequestConfig {
    prog: &'static str,
    url: String,
    method: String,
    headers: Vec<(String, String)>,
    body: Option<Vec<u8>>,
    output: OutputTarget,
    resume: ResumeMode,
    follow_redirects: bool,
    max_redirects: usize,
    head_only: bool,
    include_headers: bool,
    fail_on_http_error: bool,
    accept_gzip: bool,
    quiet: bool,
    verbose: bool,
    show_progress: bool,
    user_agent: String,
    connect_timeout: Duration,
    io_timeout: Duration,
    max_time: Option<Duration>,
}

struct ResponseHead {
    status: u16,
    reason: String,
    headers: Vec<(String, String)>,
}

impl ResponseHead {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .rev()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn is_chunked(&self) -> bool {
        self.headers.iter().any(|(k, v)| {
            k.eq_ignore_ascii_case("transfer-encoding")
                && v.split(',')
                    .any(|tok| tok.trim().eq_ignore_ascii_case("chunked"))
        })
    }

    fn is_gzip(&self) -> bool {
        self.header("content-encoding").is_some_and(|v| {
            v.trim().eq_ignore_ascii_case("gzip") || v.trim().eq_ignore_ascii_case("x-gzip")
        })
    }

    fn content_length(&self) -> Option<u64> {
        self.header("content-length")?.trim().parse().ok()
    }
}

struct BufferedSocket {
    stream: TcpStream,
    buf: Vec<u8>,
    pos: usize,
    deadline: Option<Instant>,
    io_timeout: Duration,
}

impl BufferedSocket {
    fn new(stream: TcpStream, io_timeout: Duration, deadline: Option<Instant>) -> BufferedSocket {
        BufferedSocket {
            stream,
            buf: Vec::with_capacity(READ_BUF),
            pos: 0,
            deadline,
            io_timeout,
        }
    }

    fn apply_timeout(&self) -> Result<(), String> {
        let timeout = match self.deadline {
            Some(dl) => {
                let left = dl.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(String::from("operation timed out"));
                }
                left.min(self.io_timeout).max(Duration::from_millis(1))
            }
            None => self.io_timeout,
        };
        self.stream
            .set_read_timeout(Some(timeout))
            .map_err(|e| format!("failed to set read timeout: {e}"))
    }

    fn fill(&mut self) -> Result<usize, String> {
        self.apply_timeout()?;
        self.buf.resize(READ_BUF, 0);
        loop {
            match self.stream.read(&mut self.buf) {
                Ok(n) => {
                    self.buf.truncate(n.min(READ_BUF));
                    self.pos = 0;
                    return Ok(n);
                }
                Err(Errno::EINTR) => continue,
                Err(Errno::EAGAIN | Errno::ETIMEDOUT) => {
                    return Err(String::from("read timed out"));
                }
                Err(e) => return Err(format!("read failed: {e}")),
            }
        }
    }

    fn read_chunk(&mut self, out: &mut [u8]) -> Result<usize, String> {
        if self.pos < self.buf.len() {
            let avail = self.buf.len() - self.pos;
            let take = avail.min(out.len());
            out[..take].copy_from_slice(&self.buf[self.pos..self.pos + take]);
            self.pos += take;
            return Ok(take);
        }
        self.apply_timeout()?;
        loop {
            match self.stream.read(out) {
                Ok(n) => return Ok(n.min(out.len())),
                Err(Errno::EINTR) => continue,
                Err(Errno::EAGAIN | Errno::ETIMEDOUT) => {
                    return Err(String::from("read timed out"));
                }
                Err(e) => return Err(format!("read failed: {e}")),
            }
        }
    }

    fn read_exact_bytes(&mut self, mut out: &mut [u8]) -> Result<(), String> {
        while !out.is_empty() {
            let n = self.read_chunk(out)?;
            if n == 0 {
                return Err(String::from("unexpected end of response"));
            }
            out = &mut out[n..];
        }
        Ok(())
    }

    fn read_line_bounded(&mut self, max_len: usize) -> Result<Vec<u8>, String> {
        let mut line = Vec::new();
        loop {
            if self.pos >= self.buf.len() {
                let n = self.fill()?;
                if n == 0 {
                    return Err(String::from("unexpected end of response"));
                }
            }
            if let Some(rel) = self.buf[self.pos..].iter().position(|&b| b == b'\n') {
                let end = self.pos + rel + 1;
                if line.len().saturating_add(end - self.pos) > max_len {
                    return Err(String::from("response line too long"));
                }
                line.extend_from_slice(&self.buf[self.pos..end]);
                self.pos = end;
                return Ok(line);
            }
            let take = self.buf.len() - self.pos;
            if line.len().saturating_add(take) > max_len {
                return Err(String::from("response line too long"));
            }
            line.extend_from_slice(&self.buf[self.pos..]);
            self.pos = self.buf.len();
        }
    }
}

fn read_response_head(sock: &mut BufferedSocket) -> Result<ResponseHead, String> {
    let mut raw = Vec::with_capacity(1024);
    let header_end = loop {
        if sock.pos >= sock.buf.len() {
            let n = sock.fill()?;
            if n == 0 {
                return Err(String::from("empty or truncated HTTP response"));
            }
        }
        let avail = &sock.buf[sock.pos..];
        let old_len = raw.len();
        let take = avail.len().min(MAX_HEADER_BYTES.saturating_sub(old_len));
        raw.extend_from_slice(&avail[..take]);
        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            let consumed_from_avail = (pos + 4).saturating_sub(old_len);
            sock.pos += consumed_from_avail;
            break pos;
        }
        sock.pos += take;
        if raw.len() >= MAX_HEADER_BYTES {
            return Err(String::from("response headers exceed 64 KiB limit"));
        }
    };

    let head_bytes = &raw[..header_end];
    let head_str = String::from_utf8_lossy(head_bytes);
    let mut lines = head_str.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| String::from("missing HTTP status line"))?;
    let mut parts = status_line.splitn(3, ' ');
    let proto = parts.next().unwrap_or("");
    let code_str = parts.next().unwrap_or("");
    let reason = parts.next().unwrap_or("");
    if !proto.starts_with("HTTP/1.") {
        return Err(format!(
            "unsupported response protocol '{}'",
            common::sanitize(proto)
        ));
    }
    let status: u16 = code_str
        .parse()
        .ok()
        .filter(|&c| (100..=599).contains(&c))
        .ok_or_else(|| format!("invalid HTTP status '{}'", common::sanitize(code_str)))?;

    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        if headers.len() >= MAX_HEADERS {
            return Err(String::from("too many response headers"));
        }
        if let Some((name, val)) = line.split_once(':') {
            headers.push((name.trim().to_string(), val.trim().to_string()));
        }
    }

    Ok(ResponseHead {
        status,
        reason: reason.to_string(),
        headers,
    })
}

/// Streaming sink that writes either to a file, filtered stdout, discard, or a
/// test memory buffer.
enum BodyWriter {
    Stdout(common::Stdout),
    File(File),
    Discard,
    #[cfg(test)]
    Memory(Vec<u8>),
}

impl BodyWriter {
    fn write_all(&mut self, data: &[u8]) -> Result<(), String> {
        match self {
            BodyWriter::Stdout(out) => out
                .write(data)
                .map_err(|e| format!("failed to write stdout: {e}")),
            BodyWriter::File(f) => f
                .write_all(data)
                .map_err(|e| format!("failed to write file: {e}")),
            BodyWriter::Discard => Ok(()),
            #[cfg(test)]
            BodyWriter::Memory(buf) => {
                buf.extend_from_slice(data);
                Ok(())
            }
        }
    }

    fn finish(&mut self) -> Result<(), String> {
        match self {
            BodyWriter::Stdout(out) => out
                .finish()
                .map_err(|e| format!("failed to flush stdout: {e}")),
            BodyWriter::File(f) => f.flush().map_err(|e| format!("failed to flush file: {e}")),
            BodyWriter::Discard => Ok(()),
            #[cfg(test)]
            BodyWriter::Memory(_) => Ok(()),
        }
    }
}

fn progress_percent(done: u64, total: u64) -> u64 {
    if total == 0 {
        return 0;
    }
    ((u128::from(done.min(total)) * 100) / u128::from(total)).min(100) as u64
}

struct Progress {
    enabled: bool,
    start: Instant,
    last_draw: Instant,
    base_bytes: u64,
    total_bytes: Option<u64>,
    transferred: u64,
    drawn: bool,
}

impl Progress {
    fn new(enabled: bool, base_bytes: u64, total_bytes: Option<u64>) -> Progress {
        let now = Instant::now();
        Progress {
            enabled,
            start: now,
            last_draw: now,
            base_bytes,
            total_bytes,
            transferred: 0,
            drawn: false,
        }
    }

    fn add(&mut self, n: u64) {
        self.transferred = self.transferred.saturating_add(n);
        if self.enabled && self.last_draw.elapsed() >= PROGRESS_INTERVAL {
            self.draw();
        }
    }

    fn draw(&mut self) {
        self.last_draw = Instant::now();
        self.drawn = true;
        let done = self.base_bytes.saturating_add(self.transferred);
        let secs = self.start.elapsed().as_secs_f64().max(0.001);
        let rate = (self.transferred as f64) / secs;
        let rate_str = format!("{}/s", human_size(rate as u64));
        if let Some(total) = self.total_bytes.filter(|&t| t > 0) {
            let pct = progress_percent(done, total);
            let width = 20usize;
            let filled = ((pct as usize) * width) / 100;
            let mut bar = String::with_capacity(width);
            for i in 0..width {
                bar.push(if i < filled { '#' } else { '-' });
            }
            eprint!(
                "\r[{bar}] {pct:3}% {} / {} ({rate_str})   ",
                human_size(done),
                human_size(total)
            );
        } else {
            eprint!("\r{} ({rate_str})   ", human_size(done));
        }
    }

    fn finish(&mut self) {
        if self.enabled {
            self.draw();
            if self.drawn {
                eprintln!();
            }
        }
    }
}

/// Streaming RFC 1952 gzip decoder backed by `miniz_oxide` and `fe-util` CRC-32.
struct GzipDecoder {
    stage: GzipStage,
    header_buf: Vec<u8>,
    flags: u8,
    extra_remaining: usize,
    field_seen: usize,
    hcrc_remaining: usize,
    state: Box<InflateState>,
    crc: Crc32,
    out_bytes: u64,
    trailer: [u8; 8],
    trailer_len: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GzipStage {
    FixedHeader,
    ExtraLen,
    ExtraData,
    FName,
    FComment,
    FHcrc,
    Deflate,
    Trailer,
    Done,
}

impl GzipDecoder {
    fn new() -> GzipDecoder {
        GzipDecoder {
            stage: GzipStage::FixedHeader,
            header_buf: Vec::with_capacity(10),
            flags: 0,
            extra_remaining: 0,
            field_seen: 0,
            hcrc_remaining: 0,
            state: InflateState::new_boxed(DataFormat::Raw),
            crc: Crc32::new(),
            out_bytes: 0,
            trailer: [0u8; 8],
            trailer_len: 0,
        }
    }

    fn next_after_header(&mut self) {
        if self.flags & 0x04 != 0 {
            self.flags &= !0x04;
            self.header_buf.clear();
            self.stage = GzipStage::ExtraLen;
        } else if self.flags & 0x08 != 0 {
            self.flags &= !0x08;
            self.field_seen = 0;
            self.stage = GzipStage::FName;
        } else if self.flags & 0x10 != 0 {
            self.flags &= !0x10;
            self.field_seen = 0;
            self.stage = GzipStage::FComment;
        } else if self.flags & 0x02 != 0 {
            self.flags &= !0x02;
            self.hcrc_remaining = 2;
            self.stage = GzipStage::FHcrc;
        } else {
            self.stage = GzipStage::Deflate;
        }
    }

    fn push(&mut self, mut input: &[u8], out: &mut BodyWriter) -> Result<(), String> {
        let mut scratch = [0u8; 8192];
        while !input.is_empty() {
            match self.stage {
                GzipStage::FixedHeader => {
                    let need = 10 - self.header_buf.len();
                    let take = need.min(input.len());
                    self.header_buf.extend_from_slice(&input[..take]);
                    input = &input[take..];
                    if self.header_buf.len() == 10 {
                        if self.header_buf[0] != 0x1f || self.header_buf[1] != 0x8b {
                            return Err(String::from("invalid gzip magic"));
                        }
                        if self.header_buf[2] != 8 {
                            return Err(String::from("unsupported gzip compression method"));
                        }
                        self.flags = self.header_buf[3];
                        if self.flags & 0xE0 != 0 {
                            return Err(String::from("invalid reserved gzip header flags"));
                        }
                        self.header_buf.clear();
                        self.next_after_header();
                    }
                }
                GzipStage::ExtraLen => {
                    let need = 2 - self.header_buf.len();
                    let take = need.min(input.len());
                    self.header_buf.extend_from_slice(&input[..take]);
                    input = &input[take..];
                    if self.header_buf.len() == 2 {
                        let len = usize::from(u16::from_le_bytes([
                            self.header_buf[0],
                            self.header_buf[1],
                        ]));
                        if len > MAX_GZIP_FIELD {
                            return Err(String::from("gzip extra field too large"));
                        }
                        self.extra_remaining = len;
                        self.header_buf.clear();
                        if len == 0 {
                            self.next_after_header();
                        } else {
                            self.stage = GzipStage::ExtraData;
                        }
                    }
                }
                GzipStage::ExtraData => {
                    let take = self.extra_remaining.min(input.len());
                    self.extra_remaining -= take;
                    input = &input[take..];
                    if self.extra_remaining == 0 {
                        self.next_after_header();
                    }
                }
                GzipStage::FName | GzipStage::FComment => {
                    if let Some(pos) = input.iter().position(|&b| b == 0) {
                        self.field_seen = self.field_seen.saturating_add(pos);
                        if self.field_seen > MAX_GZIP_FIELD {
                            return Err(String::from("gzip header text field too long"));
                        }
                        input = &input[pos + 1..];
                        self.next_after_header();
                    } else {
                        self.field_seen = self.field_seen.saturating_add(input.len());
                        if self.field_seen > MAX_GZIP_FIELD {
                            return Err(String::from("gzip header text field too long"));
                        }
                        input = &[];
                    }
                }
                GzipStage::FHcrc => {
                    let take = self.hcrc_remaining.min(input.len());
                    self.hcrc_remaining -= take;
                    input = &input[take..];
                    if self.hcrc_remaining == 0 {
                        self.next_after_header();
                    }
                }
                GzipStage::Deflate => {
                    let res = inflate(&mut self.state, input, &mut scratch, MZFlush::None);
                    if res.bytes_written > 0 {
                        let written = &scratch[..res.bytes_written];
                        self.out_bytes = self.out_bytes.saturating_add(written.len() as u64);
                        if self.out_bytes > MAX_GZIP_OUTPUT {
                            return Err(String::from("gzip output exceeds safety limit"));
                        }
                        self.crc.update(written);
                        out.write_all(written)?;
                    }
                    input = &input[res.bytes_consumed.min(input.len())..];
                    match res.status {
                        Ok(MZStatus::Ok) => {
                            if res.bytes_consumed == 0 && res.bytes_written == 0 {
                                break;
                            }
                        }
                        Ok(MZStatus::StreamEnd) => {
                            self.stage = GzipStage::Trailer;
                        }
                        Ok(MZStatus::NeedDict) => {
                            return Err(String::from("unexpected dictionary in gzip stream"));
                        }
                        Err(_) => {
                            return Err(String::from("corrupt gzip data"));
                        }
                    }
                }
                GzipStage::Trailer => {
                    let need = 8 - self.trailer_len;
                    let take = need.min(input.len());
                    self.trailer[self.trailer_len..self.trailer_len + take]
                        .copy_from_slice(&input[..take]);
                    self.trailer_len += take;
                    input = &input[take..];
                    if self.trailer_len == 8 {
                        let expected_crc = u32::from_le_bytes([
                            self.trailer[0],
                            self.trailer[1],
                            self.trailer[2],
                            self.trailer[3],
                        ]);
                        let expected_size = u32::from_le_bytes([
                            self.trailer[4],
                            self.trailer[5],
                            self.trailer[6],
                            self.trailer[7],
                        ]);
                        if self.crc.finish() != expected_crc {
                            return Err(String::from("gzip CRC-32 mismatch"));
                        }
                        if (self.out_bytes as u32) != expected_size {
                            return Err(String::from("gzip length mismatch"));
                        }
                        self.stage = GzipStage::Done;
                    }
                }
                GzipStage::Done => {
                    // Ignore any trailing padding after a verified gzip member.
                    break;
                }
            }
        }
        Ok(())
    }

    fn finish(&mut self, out: &mut BodyWriter) -> Result<(), String> {
        if self.stage == GzipStage::Deflate {
            let mut scratch = [0u8; 8192];
            loop {
                let res = inflate(&mut self.state, &[], &mut scratch, MZFlush::Finish);
                if res.bytes_written > 0 {
                    let written = &scratch[..res.bytes_written];
                    self.out_bytes = self.out_bytes.saturating_add(written.len() as u64);
                    if self.out_bytes > MAX_GZIP_OUTPUT {
                        return Err(String::from("gzip output exceeds safety limit"));
                    }
                    self.crc.update(written);
                    out.write_all(written)?;
                }
                match res.status {
                    Ok(MZStatus::StreamEnd) => {
                        self.stage = GzipStage::Trailer;
                        break;
                    }
                    Ok(MZStatus::Ok) if res.bytes_written > 0 => continue,
                    _ => return Err(String::from("truncated gzip stream")),
                }
            }
        }
        if self.stage != GzipStage::Done {
            return Err(String::from("truncated gzip stream or missing trailer"));
        }
        Ok(())
    }
}

enum BodySink {
    Plain(BodyWriter),
    Gzip(GzipDecoder, BodyWriter),
}

impl BodySink {
    fn new(writer: BodyWriter, gzip: bool) -> BodySink {
        if gzip {
            BodySink::Gzip(GzipDecoder::new(), writer)
        } else {
            BodySink::Plain(writer)
        }
    }

    fn write(&mut self, data: &[u8]) -> Result<(), String> {
        match self {
            BodySink::Plain(w) => w.write_all(data),
            BodySink::Gzip(dec, w) => dec.push(data, w),
        }
    }

    fn finish(&mut self) -> Result<(), String> {
        match self {
            BodySink::Plain(w) => w.finish(),
            BodySink::Gzip(dec, w) => {
                dec.finish(w)?;
                w.finish()
            }
        }
    }
}

fn read_chunked_body(
    sock: &mut BufferedSocket,
    sink: &mut BodySink,
    progress: &mut Progress,
) -> Result<(), String> {
    let mut buf = vec![0u8; READ_BUF];
    loop {
        let line_bytes = sock.read_line_bounded(MAX_CHUNK_LINE)?;
        let line = core::str::from_utf8(&line_bytes)
            .map_err(|_| String::from("invalid chunk header"))?
            .trim_end_matches(['\r', '\n']);
        let size_part = line.split(';').next().unwrap_or("").trim();
        if size_part.is_empty() {
            return Err(String::from("empty chunk size"));
        }
        let mut remaining = u64::from_str_radix(size_part, 16)
            .map_err(|_| String::from("invalid hexadecimal chunk size"))?;
        if remaining == 0 {
            let mut trailer_bytes = 0usize;
            loop {
                let trailer = sock.read_line_bounded(MAX_CHUNK_LINE)?;
                trailer_bytes = trailer_bytes.saturating_add(trailer.len());
                if trailer_bytes > MAX_TRAILER_BYTES {
                    return Err(String::from("chunked trailers too large"));
                }
                if trailer == b"\r\n" || trailer == b"\n" {
                    return Ok(());
                }
            }
        }
        while remaining > 0 {
            let want = usize::try_from(remaining).unwrap_or(READ_BUF).min(READ_BUF);
            let n = sock.read_chunk(&mut buf[..want])?;
            if n == 0 {
                return Err(String::from("unexpected EOF in chunked body"));
            }
            sink.write(&buf[..n])?;
            progress.add(n as u64);
            remaining -= n as u64;
        }
        let mut crlf = [0u8; 2];
        sock.read_exact_bytes(&mut crlf)?;
        if crlf != *b"\r\n" {
            return Err(String::from("missing CRLF after chunk"));
        }
    }
}

fn read_fixed_body(
    sock: &mut BufferedSocket,
    mut remaining: u64,
    sink: &mut BodySink,
    progress: &mut Progress,
) -> Result<(), String> {
    let mut buf = vec![0u8; READ_BUF];
    while remaining > 0 {
        let want = usize::try_from(remaining).unwrap_or(READ_BUF).min(READ_BUF);
        let n = sock.read_chunk(&mut buf[..want])?;
        if n == 0 {
            return Err(String::from("response truncated before Content-Length"));
        }
        sink.write(&buf[..n])?;
        progress.add(n as u64);
        remaining -= n as u64;
    }
    Ok(())
}

fn read_eof_body(
    sock: &mut BufferedSocket,
    sink: &mut BodySink,
    progress: &mut Progress,
) -> Result<(), String> {
    let mut buf = vec![0u8; READ_BUF];
    loop {
        let n = sock.read_chunk(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        sink.write(&buf[..n])?;
        progress.add(n as u64);
    }
}

/// Parse `Content-Range: bytes START-END/TOTAL` or `bytes */TOTAL`.
fn parse_content_range(value: &str) -> Option<(Option<u64>, Option<u64>)> {
    let rest = value.trim().strip_prefix("bytes ")?;
    let (span, total_s) = rest.split_once('/')?;
    let total = if total_s.trim() == "*" {
        None
    } else {
        Some(total_s.trim().parse::<u64>().ok()?)
    };
    if span.trim() == "*" {
        return Some((None, total));
    }
    let (start_s, _end_s) = span.split_once('-')?;
    let start: u64 = start_s.trim().parse().ok()?;
    Some((Some(start), total))
}

fn validate_header_value(field: &str, value: &str) -> Result<(), String> {
    if value.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(format!("{field} must not contain control characters"));
    }
    Ok(())
}

fn validate_header_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(format!("invalid header name '{}'", common::sanitize(name)));
    }
    Ok(())
}

fn validate_header(raw: &str) -> Result<(String, String), String> {
    validate_header_value("header", raw)?;
    let Some((name, val)) = raw.split_once(':') else {
        return Err(format!(
            "header '{}' needs 'Name: Value'",
            common::sanitize(raw)
        ));
    };
    let name = name.trim();
    validate_header_name(name)?;
    Ok((name.to_string(), val.trim().to_string()))
}

fn validate_user_agent(raw: &str) -> Result<String, String> {
    validate_header_value("user-agent", raw)?;
    Ok(raw.to_string())
}

fn is_sensitive_header(name: &str) -> bool {
    name.eq_ignore_ascii_case("authorization")
        || name.eq_ignore_ascii_case("proxy-authorization")
        || name.eq_ignore_ascii_case("cookie")
}

fn safe_remote_filename(url: &Url) -> Result<String, String> {
    let name = url.default_filename();
    if name.is_empty() || name.starts_with('.') || name.contains(['/', '\\', '\0']) {
        return Err(String::from("refusing unsafe remote filename"));
    }
    Ok(name)
}

fn has_header(headers: &[(String, String)], name: &str) -> bool {
    headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(name))
}

fn print_headers(head: &ResponseHead, to_stderr: bool) {
    let status_line = format!(
        "HTTP/1.1 {} {}",
        head.status,
        common::sanitize(&head.reason)
    );
    if to_stderr {
        eprintln!("< {status_line}");
        for (k, v) in &head.headers {
            eprintln!("< {}: {}", common::sanitize(k), common::sanitize(v));
        }
        eprintln!("<");
    } else {
        println!("{status_line}");
        for (k, v) in &head.headers {
            println!("{}: {}", common::sanitize(k), common::sanitize(v));
        }
        println!();
    }
}

fn execute(cfg: &RequestConfig, test_sink: Option<&mut Vec<u8>>) -> Result<u16, String> {
    let mut url = Url::parse(&cfg.url)?;
    validate_user_agent(&cfg.user_agent)?;
    if cfg.method.is_empty() || !cfg.method.bytes().all(|b| b.is_ascii_alphabetic()) {
        return Err(format!(
            "invalid HTTP method '{}'",
            common::sanitize(&cfg.method)
        ));
    }
    for (k, v) in &cfg.headers {
        validate_header_name(k)?;
        validate_header_value("header", v)?;
    }
    let remote_name = safe_remote_filename(&url)?;
    let mut method = cfg.method.clone();
    let mut headers = cfg.headers.clone();
    let mut body = cfg.body.clone();
    let deadline = cfg.max_time.map(|d| Instant::now() + d);

    let mut redirects = 0usize;
    loop {
        let resume_offset = match (&cfg.output, cfg.resume) {
            (_, ResumeMode::Offset(n)) => Some(n),
            (OutputTarget::File(p), ResumeMode::Auto) => {
                fs::metadata(p).ok().map(|m| m.len()).filter(|&n| n > 0)
            }
            (OutputTarget::RemoteName, ResumeMode::Auto) => fs::metadata(&remote_name)
                .ok()
                .map(|m| m.len())
                .filter(|&n| n > 0),
            _ => None,
        };

        let ip = resolve_one(&url.host)
            .map_err(|e| format!("could not resolve '{}': {e}", common::sanitize(&url.host)))?;
        let addr = SocketAddr::from((ip, url.port));
        let connect_wait = match deadline {
            Some(dl) => {
                let left = dl.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(String::from("operation timed out"));
                }
                left.min(cfg.connect_timeout).max(Duration::from_millis(1))
            }
            None => cfg.connect_timeout,
        };
        let mut stream = TcpStream::connect_timeout(&addr, connect_wait)
            .map_err(|e| format!("could not connect to {addr}: {e}"))?;
        let write_wait = match deadline {
            Some(dl) => dl
                .saturating_duration_since(Instant::now())
                .min(cfg.io_timeout)
                .max(Duration::from_millis(1)),
            None => cfg.io_timeout,
        };
        let _ = stream.set_write_timeout(Some(write_wait));

        let mut req_text = format!(
            "{} {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n",
            method,
            url.path_and_query,
            url.host_header()
        );
        if !has_header(&headers, "user-agent") {
            req_text.push_str(&format!("User-Agent: {}\r\n", cfg.user_agent));
        }
        if !has_header(&headers, "accept") {
            req_text.push_str("Accept: */*\r\n");
        }
        if cfg.accept_gzip && resume_offset.is_none() && !has_header(&headers, "accept-encoding") {
            req_text.push_str("Accept-Encoding: gzip\r\n");
        }
        if let Some(offset) = resume_offset
            && !has_header(&headers, "range")
        {
            req_text.push_str(&format!("Range: bytes={offset}-\r\n"));
        }
        if let Some(ref payload) = body {
            if !has_header(&headers, "content-type") {
                req_text.push_str("Content-Type: application/x-www-form-urlencoded\r\n");
            }
            if !has_header(&headers, "content-length") {
                req_text.push_str(&format!("Content-Length: {}\r\n", payload.len()));
            }
        }
        for (k, v) in &headers {
            req_text.push_str(&format!("{k}: {v}\r\n"));
        }
        req_text.push_str("\r\n");

        if cfg.verbose {
            for line in req_text.split("\r\n") {
                if !line.is_empty() {
                    eprintln!("> {}", common::sanitize(line));
                }
            }
            eprintln!(">");
        }

        stream
            .write_all(req_text.as_bytes())
            .map_err(|e| format!("failed to send request: {e}"))?;
        if let Some(ref payload) = body {
            stream
                .write_all(payload)
                .map_err(|e| format!("failed to send request body: {e}"))?;
        }

        let mut sock = BufferedSocket::new(stream, cfg.io_timeout, deadline);
        let head = read_response_head(&mut sock)?;

        if cfg.verbose {
            print_headers(&head, true);
        }

        if cfg.follow_redirects
            && matches!(head.status, 301 | 302 | 303 | 307 | 308)
            && let Some(loc) = head.header("location")
        {
            if redirects >= cfg.max_redirects {
                return Err(format!("too many redirects (limit {})", cfg.max_redirects));
            }
            redirects += 1;
            let next_url = url.resolve_redirect(loc)?;
            if next_url.scheme != url.scheme
                || !next_url.host.eq_ignore_ascii_case(&url.host)
                || next_url.port != url.port
            {
                headers.retain(|(k, _)| !is_sensitive_header(k));
            }
            url = next_url;
            if matches!(head.status, 301..=303) && method == "POST" {
                method = String::from("GET");
                body = None;
            }
            continue;
        }

        if cfg.head_only || cfg.include_headers {
            print_headers(&head, false);
        }

        if head.status == 416
            && let Some(offset) = resume_offset
            && let Some((None, Some(total))) =
                head.header("content-range").and_then(parse_content_range)
            && total == offset
        {
            if !cfg.quiet {
                eprintln!("{}: file is already complete ({} bytes)", cfg.prog, total);
            }
            return Ok(200);
        }

        if cfg.fail_on_http_error && head.status >= 400 {
            return Err(format!(
                "HTTP {} {}",
                head.status,
                common::sanitize(&head.reason)
            ));
        }

        if cfg.head_only || method == "HEAD" || head.status == 204 || head.status == 304 {
            return Ok(head.status);
        }

        let append_mode = if let Some(offset) = resume_offset {
            if head.status == 206 {
                match head.header("content-range").and_then(parse_content_range) {
                    Some((Some(start), _)) if start == offset => true,
                    _ => {
                        return Err(String::from(
                            "server returned unexpected Content-Range for resume",
                        ));
                    }
                }
            } else {
                false
            }
        } else {
            false
        };

        let writer = if test_sink.is_some() {
            #[cfg(test)]
            {
                BodyWriter::Memory(Vec::new())
            }
            #[cfg(not(test))]
            {
                BodyWriter::Discard
            }
        } else {
            match &cfg.output {
                OutputTarget::Stdout => BodyWriter::Stdout(common::Stdout::new()),
                OutputTarget::Discard => BodyWriter::Discard,
                OutputTarget::File(p) => open_output_file(p, append_mode)?,
                OutputTarget::RemoteName => open_output_file(&remote_name, append_mode)?,
            }
        };

        let total_size = if append_mode {
            head.header("content-range")
                .and_then(parse_content_range)
                .and_then(|(_, total)| total)
                .or_else(|| {
                    head.content_length()
                        .map(|cl| cl.saturating_add(resume_offset.unwrap_or(0)))
                })
        } else {
            head.content_length()
        };

        let base = if append_mode {
            resume_offset.unwrap_or(0)
        } else {
            0
        };
        let mut progress = Progress::new(cfg.show_progress && !cfg.quiet, base, total_size);
        let decode_gzip = cfg.accept_gzip && !append_mode && head.is_gzip();
        let mut sink = BodySink::new(writer, decode_gzip);

        let body_res = if head.is_chunked() {
            read_chunked_body(&mut sock, &mut sink, &mut progress)
        } else if let Some(len) = head.content_length() {
            read_fixed_body(&mut sock, len, &mut sink, &mut progress)
        } else {
            read_eof_body(&mut sock, &mut sink, &mut progress)
        };
        progress.finish();
        body_res?;
        sink.finish()?;

        #[cfg(test)]
        if let Some(dest) = test_sink {
            let mem = match sink {
                BodySink::Plain(BodyWriter::Memory(v))
                | BodySink::Gzip(_, BodyWriter::Memory(v)) => v,
                _ => Vec::new(),
            };
            *dest = mem;
        }

        return Ok(head.status);
    }
}

fn open_output_file(file_path: &str, append: bool) -> Result<BodyWriter, String> {
    let mut opts = OpenOptions::new();
    opts.write(true).create(true);
    if append {
        opts.append(true);
    } else {
        opts.truncate(true);
    }
    let file = opts
        .open(file_path)
        .map_err(|e| format!("cannot open '{}': {e}", common::sanitize(file_path)))?;
    Ok(BodyWriter::File(file))
}

fn load_data_arg(raw: &str) -> Result<Vec<u8>, String> {
    if let Some(file_path) = raw.strip_prefix('@') {
        fs::read(file_path)
            .map_err(|e| format!("cannot read '{}': {e}", common::sanitize(file_path)))
    } else {
        Ok(raw.as_bytes().to_vec())
    }
}

fn fetch_command() -> Command {
    Command::new("fetch")
        .about("Download or send data over HTTP/1.1")
        .usage("fetch [OPTION]... URL")
        .option(
            'X',
            "request",
            "METHOD",
            "HTTP method (default GET, or POST with -d)",
        )
        .option(
            'H',
            "header",
            "HEADER",
            "Send a custom request header (repeatable)",
        )
        .option(
            'd',
            "data",
            "DATA",
            "Send a POST body (use @FILE to read from a file)",
        )
        .option('o', "output", "FILE", "Write body to FILE")
        .flag(
            'O',
            "remote-name",
            "Write body to a file named from the URL",
        )
        .flag('c', "continue", "Resume an interrupted file download")
        .flag(
            'I',
            "head",
            "Send a HEAD request and print response headers",
        )
        .flag('i', "include", "Print response headers before the body")
        .flag('f', "fail", "Exit non-zero on HTTP 4xx or 5xx responses")
        .flag('q', "quiet", "Suppress progress output")
        .flag(
            'v',
            "verbose",
            "Show request and response headers on standard error",
        )
        .flag(None, "no-redirect", "Do not follow HTTP redirects")
        .flag(None, "no-gzip", "Do not ask for or decode gzip compression")
        .flag(
            None,
            "progress",
            "Always show the progress bar on standard error",
        )
        .option('A', "user-agent", "STRING", "Set the User-Agent header")
        .option(
            None,
            "max-redirects",
            "N",
            "Maximum redirects to follow (default 10)",
        )
        .option(
            None,
            "connect-timeout",
            "SECS",
            "Connect timeout in seconds (default 15)",
        )
        .option(
            'T',
            "timeout",
            "SECS",
            "Read and write timeout in seconds (default 30)",
        )
        .option('m', "max-time", "SECS", "Maximum total time in seconds")
        .positional("URL", "HTTP URL to request", 1, 1)
}

/// Entry point for `fetch`.
pub fn fetch(args: &[String]) -> i32 {
    let matches = match common::parse(&fetch_command(), args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let Some(url) = matches.positional(0) else {
        return common::usage("fetch", "missing URL");
    };

    let mut headers = Vec::new();
    for raw in matches.values("header") {
        match validate_header(raw) {
            Ok(pair) => headers.push(pair),
            Err(e) => return common::usage("fetch", e),
        }
    }

    let body = match matches.value("data") {
        Some(raw) => match load_data_arg(raw) {
            Ok(b) => Some(b),
            Err(e) => return common::fail("fetch", raw, e),
        },
        None => None,
    };

    let head_only = matches.flag("head");
    let method = match matches.value("request") {
        Some(m) => {
            if m.is_empty() || !m.bytes().all(|b| b.is_ascii_alphabetic()) {
                return common::usage(
                    "fetch",
                    format!("invalid HTTP method '{}'", common::sanitize(m)),
                );
            }
            m.to_ascii_uppercase()
        }
        None if head_only => String::from("HEAD"),
        None if body.is_some() => String::from("POST"),
        None => String::from("GET"),
    };

    let output = if let Some(path) = matches.value("output") {
        if path == "-" {
            OutputTarget::Stdout
        } else {
            OutputTarget::File(path.to_string())
        }
    } else if matches.flag("remote-name") {
        OutputTarget::RemoteName
    } else {
        OutputTarget::Stdout
    };

    let max_redirects = match matches.value("max-redirects") {
        Some(raw) => match raw.parse::<usize>() {
            Ok(n) if n <= MAX_REDIRECTS_CAP => n,
            _ => {
                return common::usage(
                    "fetch",
                    format!("--max-redirects must be between 0 and {MAX_REDIRECTS_CAP}"),
                );
            }
        },
        None => DEFAULT_MAX_REDIRECTS,
    };

    let connect_timeout = match matches.value("connect-timeout") {
        Some(raw) => match parse_duration_secs(raw, 50, 3600) {
            Some(d) => d,
            None => {
                return common::usage(
                    "fetch",
                    format!("invalid connect timeout '{}'", common::sanitize(raw)),
                );
            }
        },
        None => DEFAULT_CONNECT_TIMEOUT,
    };

    let io_timeout = match matches.value("timeout") {
        Some(raw) => match parse_duration_secs(raw, 50, 3600) {
            Some(d) => d,
            None => {
                return common::usage(
                    "fetch",
                    format!("invalid timeout '{}'", common::sanitize(raw)),
                );
            }
        },
        None => DEFAULT_IO_TIMEOUT,
    };

    let max_time = match matches.value("max-time") {
        Some(raw) => match parse_duration_secs(raw, 50, 86_400) {
            Some(d) => Some(d),
            None => {
                return common::usage(
                    "fetch",
                    format!("invalid max-time '{}'", common::sanitize(raw)),
                );
            }
        },
        None => None,
    };

    let show_progress = matches.flag("progress")
        || (!matches.flag("quiet")
            && io::stderr().is_terminal()
            && !matches!(output, OutputTarget::Stdout));

    let cfg = RequestConfig {
        prog: "fetch",
        url: url.to_string(),
        method,
        headers,
        body,
        output,
        resume: if matches.flag("continue") {
            ResumeMode::Auto
        } else {
            ResumeMode::None
        },
        follow_redirects: !matches.flag("no-redirect"),
        max_redirects,
        head_only,
        include_headers: matches.flag("include"),
        fail_on_http_error: matches.flag("fail"),
        accept_gzip: !matches.flag("no-gzip"),
        quiet: matches.flag("quiet"),
        verbose: matches.flag("verbose"),
        show_progress,
        user_agent: match validate_user_agent(
            matches.value("user-agent").unwrap_or("ferrite-fetch/1.0"),
        ) {
            Ok(ua) => ua,
            Err(e) => return common::usage("fetch", e),
        },
        connect_timeout,
        io_timeout,
        max_time,
    };

    match execute(&cfg, None) {
        Ok(_) => 0,
        Err(msg) => {
            eprintln!("fetch: {msg}");
            1
        }
    }
}

fn wget_command() -> Command {
    Command::new("wget")
        .about("Download files over HTTP/1.1 (compatible interface to fetch)")
        .usage("wget [OPTION]... URL")
        .option(
            'O',
            "output-document",
            "FILE",
            "Write body to FILE (use - for standard output)",
        )
        .flag(
            'c',
            "continue",
            "Resume getting a partially downloaded file",
        )
        .flag('q', "quiet", "Turn off progress and status output")
        .flag('S', "server-response", "Print server response headers")
        .flag(
            None,
            "spider",
            "Send a HEAD request without downloading the body",
        )
        .option(
            'T',
            "timeout",
            "SECS",
            "Connect and read timeout in seconds",
        )
        .option('U', "user-agent", "STRING", "Set the User-Agent header")
        .option(
            None,
            "header",
            "HEADER",
            "Send a custom request header (repeatable)",
        )
        .option(
            None,
            "post-data",
            "DATA",
            "Send DATA as a POST request body",
        )
        .option(
            None,
            "max-redirect",
            "N",
            "Maximum redirects to follow (default 10)",
        )
        .positional("URL", "HTTP URL to download", 1, 1)
}

/// Entry point for `wget`.
pub fn wget(args: &[String]) -> i32 {
    let matches = match common::parse(&wget_command(), args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let Some(url) = matches.positional(0) else {
        return common::usage("wget", "missing URL");
    };

    let mut headers = Vec::new();
    for raw in matches.values("header") {
        match validate_header(raw) {
            Ok(pair) => headers.push(pair),
            Err(e) => return common::usage("wget", e),
        }
    }

    let body = matches.value("post-data").map(|s| s.as_bytes().to_vec());
    let spider = matches.flag("spider");
    let method = if spider {
        String::from("HEAD")
    } else if body.is_some() {
        String::from("POST")
    } else {
        String::from("GET")
    };

    let output = if spider {
        OutputTarget::Discard
    } else if let Some(path) = matches.value("output-document") {
        if path == "-" {
            OutputTarget::Stdout
        } else {
            OutputTarget::File(path.to_string())
        }
    } else {
        OutputTarget::RemoteName
    };

    let timeout = match matches.value("timeout") {
        Some(raw) => match parse_duration_secs(raw, 50, 3600) {
            Some(d) => d,
            None => {
                return common::usage(
                    "wget",
                    format!("invalid timeout '{}'", common::sanitize(raw)),
                );
            }
        },
        None => DEFAULT_IO_TIMEOUT,
    };

    let max_redirects = match matches.value("max-redirect") {
        Some(raw) => match raw.parse::<usize>() {
            Ok(n) if n <= MAX_REDIRECTS_CAP => n,
            _ => return common::usage("wget", "invalid --max-redirect value"),
        },
        None => DEFAULT_MAX_REDIRECTS,
    };

    let quiet = matches.flag("quiet");
    let show_progress =
        !quiet && io::stderr().is_terminal() && !matches!(output, OutputTarget::Stdout);

    let cfg = RequestConfig {
        prog: "wget",
        url: url.to_string(),
        method,
        headers,
        body,
        output,
        resume: if matches.flag("continue") {
            ResumeMode::Auto
        } else {
            ResumeMode::None
        },
        follow_redirects: max_redirects > 0,
        max_redirects,
        head_only: spider,
        include_headers: false,
        fail_on_http_error: true,
        accept_gzip: true,
        quiet,
        verbose: matches.flag("server-response"),
        show_progress,
        user_agent: match validate_user_agent(
            matches.value("user-agent").unwrap_or("ferrite-wget/1.0"),
        ) {
            Ok(ua) => ua,
            Err(e) => return common::usage("wget", e),
        },
        connect_timeout: timeout,
        io_timeout: timeout,
        max_time: None,
    };

    match execute(&cfg, None) {
        Ok(_) => 0,
        Err(msg) => {
            if !quiet {
                eprintln!("wget: {msg}");
            }
            1
        }
    }
}

fn curl_command() -> Command {
    Command::new("curl")
        .about("Transfer data over HTTP/1.1 (compatible interface to fetch)")
        .usage("curl [OPTION]... URL")
        .option('X', "request", "METHOD", "HTTP request method")
        .option('H', "header", "HEADER", "Send a custom header (repeatable)")
        .option(
            'd',
            "data",
            "DATA",
            "HTTP POST data (use @FILE to read from a file)",
        )
        .option(
            'o',
            "output",
            "FILE",
            "Write output to FILE instead of standard output",
        )
        .flag(
            'O',
            "remote-name",
            "Write output to a file named from the URL",
        )
        .option(
            'C',
            "continue-at",
            "OFFSET",
            "Resume transfer at OFFSET, or - for automatic",
        )
        .flag('I', "head", "Fetch the headers only")
        .flag('i', "include", "Include response headers in output")
        .flag('L', "location", "Follow HTTP redirects")
        .flag(
            'f',
            "fail",
            "Fail with non-zero exit code on HTTP 4xx or 5xx",
        )
        .flag('s', "silent", "Silent mode")
        .flag('S', "show-error", "Show errors even when -s is used")
        .flag(
            'v',
            "verbose",
            "Show request and response headers on standard error",
        )
        .flag(
            None,
            "compressed",
            "Request and decode gzip compressed responses",
        )
        .option('A', "user-agent", "STRING", "Set the User-Agent header")
        .option(
            None,
            "max-redirs",
            "N",
            "Maximum redirects to follow (default 10)",
        )
        .option(
            None,
            "connect-timeout",
            "SECS",
            "Connect timeout in seconds",
        )
        .option('m', "max-time", "SECS", "Maximum total time in seconds")
        .positional("URL", "HTTP URL to request", 1, 1)
}

/// Entry point for `curl`.
pub fn curl(args: &[String]) -> i32 {
    let matches = match common::parse(&curl_command(), args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let Some(url) = matches.positional(0) else {
        return common::usage("curl", "missing URL");
    };

    let mut headers = Vec::new();
    for raw in matches.values("header") {
        match validate_header(raw) {
            Ok(pair) => headers.push(pair),
            Err(e) => return common::usage("curl", e),
        }
    }

    let body = match matches.value("data") {
        Some(raw) => match load_data_arg(raw) {
            Ok(b) => Some(b),
            Err(e) => return common::fail("curl", raw, e),
        },
        None => None,
    };

    let head_only = matches.flag("head");
    let method = match matches.value("request") {
        Some(m) => {
            if m.is_empty() || !m.bytes().all(|b| b.is_ascii_alphabetic()) {
                return common::usage(
                    "curl",
                    format!("invalid HTTP method '{}'", common::sanitize(m)),
                );
            }
            m.to_ascii_uppercase()
        }
        None if head_only => String::from("HEAD"),
        None if body.is_some() => String::from("POST"),
        None => String::from("GET"),
    };

    let output = if let Some(path) = matches.value("output") {
        if path == "-" {
            OutputTarget::Stdout
        } else {
            OutputTarget::File(path.to_string())
        }
    } else if matches.flag("remote-name") {
        OutputTarget::RemoteName
    } else {
        OutputTarget::Stdout
    };

    let resume = match matches.value("continue-at") {
        None => ResumeMode::None,
        Some("-") => ResumeMode::Auto,
        Some(raw) => match raw.parse::<u64>() {
            Ok(n) => ResumeMode::Offset(n),
            Err(_) => {
                return common::usage(
                    "curl",
                    format!("invalid resume offset '{}'", common::sanitize(raw)),
                );
            }
        },
    };

    let max_redirects = match matches.value("max-redirs") {
        Some(raw) => match raw.parse::<usize>() {
            Ok(n) if n <= MAX_REDIRECTS_CAP => n,
            _ => return common::usage("curl", "invalid --max-redirs value"),
        },
        None => DEFAULT_MAX_REDIRECTS,
    };

    let connect_timeout = match matches.value("connect-timeout") {
        Some(raw) => match parse_duration_secs(raw, 50, 3600) {
            Some(d) => d,
            None => {
                return common::usage(
                    "curl",
                    format!("invalid connect timeout '{}'", common::sanitize(raw)),
                );
            }
        },
        None => DEFAULT_CONNECT_TIMEOUT,
    };

    let max_time = match matches.value("max-time") {
        Some(raw) => match parse_duration_secs(raw, 50, 86_400) {
            Some(d) => Some(d),
            None => {
                return common::usage(
                    "curl",
                    format!("invalid max-time '{}'", common::sanitize(raw)),
                );
            }
        },
        None => None,
    };

    let silent = matches.flag("silent");
    let show_error = !silent || matches.flag("show-error");
    let show_progress =
        !silent && io::stderr().is_terminal() && !matches!(output, OutputTarget::Stdout);

    let cfg = RequestConfig {
        prog: "curl",
        url: url.to_string(),
        method,
        headers,
        body,
        output,
        resume,
        follow_redirects: matches.flag("location"),
        max_redirects,
        head_only,
        include_headers: matches.flag("include"),
        fail_on_http_error: matches.flag("fail"),
        accept_gzip: matches.flag("compressed"),
        quiet: silent,
        verbose: matches.flag("verbose"),
        show_progress,
        user_agent: match validate_user_agent(
            matches.value("user-agent").unwrap_or("ferrite-curl/1.0"),
        ) {
            Ok(ua) => ua,
            Err(e) => return common::usage("curl", e),
        },
        connect_timeout,
        io_timeout: DEFAULT_IO_TIMEOUT,
        max_time,
    };

    match execute(&cfg, None) {
        Ok(_) => 0,
        Err(msg) => {
            if show_error {
                eprintln!("curl: {msg}");
            }
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::net::{Ipv4Addr, SocketAddrV4};
    use fe_ulib::net::TcpListener;
    use fe_ulib::{env, thread};
    use miniz_oxide::deflate::compress_to_vec;

    fn gzip_compress(data: &[u8]) -> Vec<u8> {
        let mut out = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3];
        out.extend_from_slice(&compress_to_vec(data, 6));
        let crc = fe_util::text::crc::crc32(data);
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out
    }

    fn base_cfg(url: String) -> RequestConfig {
        RequestConfig {
            prog: "fetch",
            url,
            method: String::from("GET"),
            headers: Vec::new(),
            body: None,
            output: OutputTarget::Discard,
            resume: ResumeMode::None,
            follow_redirects: true,
            max_redirects: 5,
            head_only: false,
            include_headers: false,
            fail_on_http_error: true,
            accept_gzip: true,
            quiet: true,
            verbose: false,
            show_progress: false,
            user_agent: String::from("test-agent"),
            connect_timeout: Duration::from_secs(2),
            io_timeout: Duration::from_secs(2),
            max_time: Some(Duration::from_secs(5)),
        }
    }

    fn spawn_one_shot(response: Vec<u8>) -> (u16, thread::JoinHandle<String>) {
        let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
            let mut req = Vec::new();
            let mut tmp = [0u8; 1024];
            let mut content_len = 0usize;
            let mut header_end = None;
            loop {
                match s.read(&mut tmp) {
                    Ok(0) => break,
                    Ok(n) => {
                        req.extend_from_slice(&tmp[..n]);
                        if header_end.is_none()
                            && let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n")
                        {
                            header_end = Some(pos + 4);
                            let head = String::from_utf8_lossy(&req[..pos]);
                            for line in head.split("\r\n") {
                                if let Some((k, v)) = line.split_once(':')
                                    && k.trim().eq_ignore_ascii_case("content-length")
                                {
                                    content_len = v.trim().parse().unwrap_or(0);
                                }
                            }
                        }
                        if let Some(end) = header_end
                            && req.len() >= end + content_len
                        {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let _ = s.write_all(&response);
            String::from_utf8_lossy(&req).into_owned()
        });
        (port, handle)
    }

    #[test]
    fn url_parse_and_https_rejection() {
        let u = Url::parse("http://127.0.0.1:8080/a/b.txt?x=1#frag").unwrap();
        assert_eq!(u.host, "127.0.0.1");
        assert_eq!(u.port, 8080);
        assert_eq!(u.path_and_query, "/a/b.txt?x=1");
        assert_eq!(u.default_filename(), "b.txt");

        let err = Url::parse("https://example.com/file").unwrap_err();
        assert!(err.contains("https is not supported yet"));

        assert_eq!(
            Url::parse("http://127.0.0.1/").unwrap().default_filename(),
            "index.html"
        );
        assert_eq!(
            Url::parse("http://127.0.0.1/..")
                .unwrap()
                .default_filename(),
            "index.html"
        );
    }

    #[test]
    fn header_validation_blocks_crlf_injection() {
        assert!(validate_header("X-Test: value").is_ok());
        assert!(validate_header("X-Bad: a\r\nInjected: b").is_err());
        assert!(validate_header("NoColon").is_err());
    }

    #[test]
    fn get_post_and_custom_headers() {
        let resp = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello".to_vec();
        let (port, srv) = spawn_one_shot(resp);

        let mut cfg = base_cfg(format!("http://127.0.0.1:{port}/submit"));
        cfg.method = String::from("POST");
        cfg.headers
            .push((String::from("X-Custom"), String::from("abc")));
        cfg.body = Some(b"k=v".to_vec());

        let mut got = Vec::new();
        let status = execute(&cfg, Some(&mut got)).unwrap();
        let seen_req = srv.join().unwrap();

        assert_eq!(status, 200);
        assert_eq!(got, b"hello");
        assert!(seen_req.starts_with("POST /submit HTTP/1.1\r\n"));
        assert!(seen_req.contains("X-Custom: abc\r\n"));
        assert!(seen_req.ends_with("\r\n\r\nk=v"));
    }

    #[test]
    fn chunked_and_gzip_decoding() {
        let payload = b"Ferrite OS streaming chunked gzip verification payload! ".repeat(64);
        let gz = gzip_compress(&payload);
        // Split gzip stream into two HTTP chunks with an extension and a trailer.
        let mid = gz.len() / 2;
        let mut resp = Vec::new();
        resp.extend_from_slice(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Encoding: gzip\r\n\r\n",
        );
        resp.extend_from_slice(format!("{:x};ext=1\r\n", mid).as_bytes());
        resp.extend_from_slice(&gz[..mid]);
        resp.extend_from_slice(b"\r\n");
        resp.extend_from_slice(format!("{:x}\r\n", gz.len() - mid).as_bytes());
        resp.extend_from_slice(&gz[mid..]);
        resp.extend_from_slice(b"\r\n0\r\nX-Trailer: ok\r\n\r\n");

        let (port, srv) = spawn_one_shot(resp);
        let cfg = base_cfg(format!("http://127.0.0.1:{port}/gz"));
        let mut got = Vec::new();
        let status = execute(&cfg, Some(&mut got)).unwrap();
        let _ = srv.join();

        assert_eq!(status, 200);
        assert_eq!(got, payload);
    }

    #[test]
    fn corrupt_gzip_crc_is_rejected() {
        let mut gz = gzip_compress(b"hello world");
        let last = gz.len() - 6;
        gz[last] ^= 0xff;
        let mut resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\n\r\n",
            gz.len()
        )
        .into_bytes();
        resp.extend_from_slice(&gz);

        let (port, srv) = spawn_one_shot(resp);
        let cfg = base_cfg(format!("http://127.0.0.1:{port}/badgz"));
        let mut got = Vec::new();
        let err = execute(&cfg, Some(&mut got)).unwrap_err();
        let _ = srv.join();
        assert!(err.contains("CRC-32"));
    }

    #[test]
    fn redirects_and_https_redirect_error() {
        let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let srv = thread::spawn(move || {
            for _ in 0..2 {
                let (mut s, _) = listener.accept().unwrap();
                let mut buf = [0u8; 1024];
                let n = s.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                if req.starts_with("GET /start ") {
                    let _ = s.write_all(
                        b"HTTP/1.1 302 Found\r\nLocation: /final\r\nContent-Length: 0\r\n\r\n",
                    );
                } else {
                    let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\ndone");
                }
            }
        });
        let cfg = base_cfg(format!("http://127.0.0.1:{port}/start"));
        let mut got = Vec::new();
        let status = execute(&cfg, Some(&mut got)).unwrap();
        let _ = srv.join();
        assert_eq!(status, 200);
        assert_eq!(got, b"done");

        // Redirect to HTTPS must produce the clear unsupported error.
        let resp = b"HTTP/1.1 301 Moved Permanently\r\nLocation: https://example.com/\r\nContent-Length: 0\r\n\r\n".to_vec();
        let (p2, s2) = spawn_one_shot(resp);
        let cfg2 = base_cfg(format!("http://127.0.0.1:{p2}/"));
        let err = execute(&cfg2, None).unwrap_err();
        let _ = s2.join();
        assert!(err.contains("https is not supported yet"));
    }

    #[test]
    fn file_output_and_resume_with_wget_and_curl() {
        let dir = path::join(
            &env::temp_dir(),
            &format!(
                "ferrite-fetch-{}-{}",
                fe_ulib::process::id(),
                fe_ulib::rand::u64()
            ),
        );
        fs::create_dir_all(&dir).unwrap();
        let out_file = path::join(&dir, "data.bin");
        fs::write(&out_file, b"01234").unwrap();

        let resp = b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 5-9/10\r\nContent-Length: 5\r\n\r\n56789".to_vec();
        let (port, srv) = spawn_one_shot(resp);

        let code = fetch(&[
            String::from("-q"),
            String::from("-c"),
            String::from("-o"),
            out_file.clone(),
            format!("http://127.0.0.1:{port}/data.bin"),
        ]);
        let req = srv.join().unwrap();
        assert_eq!(code, 0);
        assert!(req.contains("Range: bytes=5-\r\n"));
        assert_eq!(fs::read(&out_file).unwrap(), b"0123456789");

        // Test wget -q -O <file>
        let wget_file = path::join(&dir, "wget.txt");
        let (p2, s2) = spawn_one_shot(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nwget".to_vec());
        let code_w = wget(&[
            String::from("-q"),
            String::from("-O"),
            wget_file.clone(),
            format!("http://127.0.0.1:{p2}/w"),
        ]);
        let _ = s2.join();
        assert_eq!(code_w, 0);
        assert_eq!(fs::read(&wget_file).unwrap(), b"wget");

        // Test curl -s -o <file>
        let curl_file = path::join(&dir, "curl.txt");
        let (p3, s3) = spawn_one_shot(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\ncurl".to_vec());
        let code_c = curl(&[
            String::from("-s"),
            String::from("-o"),
            curl_file.clone(),
            format!("http://127.0.0.1:{p3}/c"),
        ]);
        let _ = s3.join();
        assert_eq!(code_c, 0);
        assert_eq!(fs::read(&curl_file).unwrap(), b"curl");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn timeout_triggers_against_stalling_server() {
        let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let srv = thread::spawn(move || {
            let (_s, _) = listener.accept().unwrap();
            thread::sleep(Duration::from_millis(600));
        });
        let mut cfg = base_cfg(format!("http://127.0.0.1:{port}/slow"));
        cfg.io_timeout = Duration::from_millis(120);
        cfg.max_time = Some(Duration::from_millis(250));
        let err = execute(&cfg, None).unwrap_err();
        let _ = srv.join();
        assert!(err.contains("timed out"));
    }

    #[test]
    fn gzip_optional_header_fields_decode_cleanly() {
        let payload = b"gzip with FEXTRA, FNAME, FCOMMENT and FHCRC";
        let mut gz = vec![0x1f, 0x8b, 8, 0x04 | 0x08 | 0x10 | 0x02, 0, 0, 0, 0, 0, 3];
        // FEXTRA: 4 bytes
        gz.extend_from_slice(&4u16.to_le_bytes());
        gz.extend_from_slice(b"ABCD");
        // FNAME
        gz.extend_from_slice(b"sample.txt\0");
        // FCOMMENT
        gz.extend_from_slice(b"comment text\0");
        // FHCRC (2 bytes)
        gz.extend_from_slice(&[0x12, 0x34]);
        gz.extend_from_slice(&compress_to_vec(payload, 6));
        gz.extend_from_slice(&fe_util::text::crc::crc32(payload).to_le_bytes());
        gz.extend_from_slice(&(payload.len() as u32).to_le_bytes());

        let mut resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\n\r\n",
            gz.len()
        )
        .into_bytes();
        resp.extend_from_slice(&gz);

        let (port, srv) = spawn_one_shot(resp);
        let cfg = base_cfg(format!("http://127.0.0.1:{port}/opt"));
        let mut got = Vec::new();
        assert_eq!(execute(&cfg, Some(&mut got)).unwrap(), 200);
        let _ = srv.join();
        assert_eq!(got, payload);
    }

    #[test]
    fn redirect_loop_and_oversized_headers_fail_safely() {
        let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let srv = thread::spawn(move || {
            for _ in 0..3 {
                if !fe_ulib::poll::wait_readable(&listener, Some(Duration::from_secs(3)))
                    .unwrap_or(false)
                {
                    break;
                }
                let Ok((mut s, _)) = listener.accept() else {
                    break;
                };
                let mut buf = [0u8; 512];
                let _ = s.read(&mut buf);
                let _ = s.write_all(
                    b"HTTP/1.1 302 Found\r\nLocation: /loop\r\nContent-Length: 0\r\n\r\n",
                );
            }
        });
        let mut cfg = base_cfg(format!("http://127.0.0.1:{port}/loop"));
        cfg.max_redirects = 2;
        let err = execute(&cfg, None).unwrap_err();
        let _ = srv.join();
        assert!(err.contains("too many redirects"), "got: {err}");

        let huge = format!(
            "HTTP/1.1 200 OK\r\nX-Huge: {}\r\n\r\n",
            "z".repeat(MAX_HEADER_BYTES + 128)
        )
        .into_bytes();
        let (p2, s2) = spawn_one_shot(huge);
        let cfg2 = base_cfg(format!("http://127.0.0.1:{p2}/huge"));
        let err2 = execute(&cfg2, None).unwrap_err();
        let _ = s2.join();
        assert!(err2.contains("64 KiB"), "got: {err2}");
    }

    #[test]
    fn fetch_end_to_end_against_local_httpd() {
        let dir = path::join(
            &env::temp_dir(),
            &format!(
                "ferrite-e2e-{}-{}",
                fe_ulib::process::id(),
                fe_ulib::rand::u64()
            ),
        );
        fs::create_dir_all(&dir).unwrap();
        let root = fs::canonicalize(&dir).unwrap();
        let data = b"0123456789abcdefghij";
        fs::write(&path::join(&root, "payload.bin"), data).unwrap();
        let sub = path::join(&root, "dir");
        fs::create_dir(&sub).unwrap();
        fs::write(&path::join(&sub, "index.html"), b"hello-index").unwrap();

        let (port, srv) = crate::net::httpd::spawn_test_server(root.clone(), true, 5);

        let code_head = fetch(&[
            String::from("-q"),
            String::from("-I"),
            format!("http://127.0.0.1:{port}/payload.bin"),
        ]);
        assert_eq!(code_head, 0);

        let dl = path::join(&root, "dl.bin");
        fs::write(&dl, &data[..6]).unwrap();
        let code_res = fetch(&[
            String::from("-q"),
            String::from("-c"),
            String::from("-o"),
            dl.clone(),
            format!("http://127.0.0.1:{port}/payload.bin"),
        ]);
        assert_eq!(code_res, 0);
        assert_eq!(fs::read(&dl).unwrap(), data);

        let code_done = fetch(&[
            String::from("-q"),
            String::from("-c"),
            String::from("-o"),
            dl.clone(),
            format!("http://127.0.0.1:{port}/payload.bin"),
        ]);
        assert_eq!(code_done, 0);
        assert_eq!(fs::read(&dl).unwrap(), data);

        let idx_out = path::join(&root, "idx.html");
        let code_redir = curl(&[
            String::from("-s"),
            String::from("-L"),
            String::from("-o"),
            idx_out.clone(),
            format!("http://127.0.0.1:{port}/dir"),
        ]);
        assert_eq!(code_redir, 0);
        assert_eq!(fs::read(&idx_out).unwrap(), b"hello-index");

        let _ = srv.join();

        assert_eq!(fetch(&[String::from("https://127.0.0.1/")]), 1);
        assert_eq!(
            wget(&[String::from("-q"), String::from("https://127.0.0.1/")]),
            1
        );
        assert_eq!(
            curl(&[String::from("-s"), String::from("https://127.0.0.1/")]),
            1
        );

        let _ = fs::remove_dir_all(&root);
    }
    #[test]
    fn progress_large_totals_do_not_overflow() {
        let done = 200_000_000_000_000_000u64;
        let total = 200_000_000_000_000_002u64;
        assert_eq!(progress_percent(done, total), 99);
        assert_eq!(progress_percent(total, total), 100);
        assert_eq!(progress_percent(u64::MAX, u64::MAX), 100);
        assert_eq!(progress_percent(0, 0), 0);
        let mut prog = Progress::new(true, done, Some(total));
        prog.draw();
    }

    #[test]
    fn rejects_header_injection_and_raw_spaces_in_url_and_location() {
        assert!(validate_header("X-Ctrl: bad\x07val").is_err());
        assert!(Url::parse("http://127.0.0.1/path with space").is_err());
        let base = Url::parse("http://127.0.0.1/start").unwrap();
        assert!(base.resolve_redirect("/next path").is_err());
        assert!(
            base.resolve_redirect("http://127.0.0.1/other path")
                .is_err()
        );

        let resp = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok".to_vec();
        let (port, srv) = spawn_one_shot(resp);
        let mut cfg = base_cfg(format!("http://127.0.0.1:{port}/ua"));
        cfg.user_agent = String::from("bad-ua\r\nX-Injected: yes");
        assert!(execute(&cfg, None).is_err());
        assert_eq!(
            fetch(&[
                String::from("-A"),
                String::from("bad\r\nInject: 1"),
                format!("http://127.0.0.1:{port}/ua"),
            ]),
            2
        );
        assert_eq!(
            wget(&[
                String::from("-U"),
                String::from("bad\nInject: 1"),
                format!("http://127.0.0.1:{port}/ua"),
            ]),
            2
        );
        assert_eq!(
            curl(&[
                String::from("-A"),
                String::from("bad\x7fagent"),
                format!("http://127.0.0.1:{port}/ua"),
            ]),
            2
        );
        // Clean up listener thread by making one valid connection if still waiting.
        let _ = TcpStream::connect(SocketAddr::from((Ipv4Addr::LOCALHOST, port)));
        let _ = srv.join();
    }

    #[test]
    fn remote_name_redirect_never_writes_dotfile() {
        assert!(
            !Url::parse("http://127.0.0.1/.evil_dotfile")
                .unwrap()
                .default_filename()
                .starts_with('.')
        );

        struct DirGuard {
            prev: String,
            dir: String,
        }
        impl Drop for DirGuard {
            fn drop(&mut self) {
                let _ = env::set_current_dir(&self.prev);
                let _ = fs::remove_dir_all(&self.dir);
            }
        }

        let prev = env::current_dir().unwrap();
        let dir = path::join(
            &env::temp_dir(),
            &format!(
                "ferrite-fetch-dot-{}-{}",
                fe_ulib::process::id(),
                fe_ulib::rand::u64()
            ),
        );
        fs::create_dir_all(&dir).unwrap();
        let _guard = DirGuard {
            prev,
            dir: dir.clone(),
        };
        env::set_current_dir(&dir).unwrap();

        let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let srv = thread::spawn(move || {
            for _ in 0..6 {
                let Ok((mut s, _)) = listener.accept() else {
                    break;
                };
                let mut buf = [0u8; 1024];
                let n = s.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                if req.starts_with("GET /safe.txt ") {
                    let _ = s.write_all(
                        b"HTTP/1.1 302 Found\r\nLocation: /.evil_dotfile\r\nContent-Length: 0\r\n\r\n",
                    );
                } else {
                    let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\n\r\npayload");
                }
            }
        });

        let url = format!("http://127.0.0.1:{port}/safe.txt");
        let safe_path = path::join(&dir, "safe.txt");
        let evil_path = path::join(&dir, ".evil_dotfile");

        assert_eq!(
            fetch(&[String::from("-q"), String::from("-O"), url.clone()]),
            0
        );
        assert!(fs::metadata(&evil_path).is_err());
        assert_eq!(fs::read(&safe_path).unwrap(), b"payload");
        let _ = fs::remove_file(&safe_path);

        assert_eq!(wget(&[String::from("-q"), url.clone()]), 0);
        assert!(fs::metadata(&evil_path).is_err());
        assert_eq!(fs::read(&safe_path).unwrap(), b"payload");
        let _ = fs::remove_file(&safe_path);

        assert_eq!(
            curl(&[
                String::from("-s"),
                String::from("-L"),
                String::from("-O"),
                url,
            ]),
            0
        );
        assert!(fs::metadata(&evil_path).is_err());
        assert_eq!(fs::read(&safe_path).unwrap(), b"payload");

        let _ = srv.join();
    }

    #[test]
    fn cross_origin_redirect_strips_sensitive_headers() {
        let resp_b = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok".to_vec();
        let (port_b, srv_b) = spawn_one_shot(resp_b);
        let resp_a = format!(
            "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{port_b}/target\r\nContent-Length: 0\r\n\r\n"
        )
        .into_bytes();
        let (port_a, srv_a) = spawn_one_shot(resp_a);

        let mut cfg = base_cfg(format!("http://127.0.0.1:{port_a}/start"));
        cfg.headers.push((
            String::from("Authorization"),
            String::from("Bearer topsecret"),
        ));
        cfg.headers.push((
            String::from("Proxy-Authorization"),
            String::from("Basic c2VjcmV0"),
        ));
        cfg.headers
            .push((String::from("Cookie"), String::from("sid=xyz123")));
        cfg.headers
            .push((String::from("X-Keep"), String::from("present")));

        let mut got = Vec::new();
        let status = execute(&cfg, Some(&mut got)).unwrap();
        let seen_a = srv_a.join().unwrap();
        let seen_b = srv_b.join().unwrap();

        assert_eq!(status, 200);
        assert_eq!(got, b"ok");
        assert!(seen_a.contains("Authorization: Bearer topsecret"));
        assert!(seen_a.contains("Proxy-Authorization: Basic c2VjcmV0"));
        assert!(seen_a.contains("Cookie: sid=xyz123"));
        assert!(seen_a.contains("X-Keep: present"));

        let lower_b = seen_b.to_ascii_lowercase();
        assert!(!lower_b.contains("authorization:"));
        assert!(!lower_b.contains("proxy-authorization:"));
        assert!(!lower_b.contains("cookie:"));
        assert!(seen_b.contains("X-Keep: present"));
    }

    #[test]
    fn no_gzip_and_resume_preserve_raw_gzip_bytes() {
        let payload = b"raw-gzip-preservation-test-payload-0123456789";
        let gz = gzip_compress(payload);
        let mut resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\n\r\n",
            gz.len()
        )
        .into_bytes();
        resp.extend_from_slice(&gz);

        let (port, srv) = spawn_one_shot(resp.clone());
        let mut cfg = base_cfg(format!("http://127.0.0.1:{port}/raw.gz"));
        cfg.accept_gzip = false;
        let mut got = Vec::new();
        let status = execute(&cfg, Some(&mut got)).unwrap();
        let _ = srv.join();
        assert_eq!(status, 200);
        assert_eq!(got, gz);

        let dir = path::join(
            &env::temp_dir(),
            &format!(
                "ferrite-fetch-gz-{}-{}",
                fe_ulib::process::id(),
                fe_ulib::rand::u64()
            ),
        );
        fs::create_dir_all(&dir).unwrap();
        let out_file = path::join(&dir, "raw.gz");
        let (p2, s2) = spawn_one_shot(resp);
        let code = fetch(&[
            String::from("-q"),
            String::from("--no-gzip"),
            String::from("-o"),
            out_file.clone(),
            format!("http://127.0.0.1:{p2}/raw.gz"),
        ]);
        let _ = s2.join();
        assert_eq!(code, 0);
        assert_eq!(fs::read(&out_file).unwrap(), gz);

        // Partial 206 resume with Content-Encoding: gzip must append raw bytes.
        let split = 10usize;
        let resume_file = path::join(&dir, "resume.gz");
        fs::write(&resume_file, &gz[..split]).unwrap();
        let mut resp_206 = format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Encoding: gzip\r\nContent-Range: bytes {}-{}/{}\r\nContent-Length: {}\r\n\r\n",
            split,
            gz.len() - 1,
            gz.len(),
            gz.len() - split
        )
        .into_bytes();
        resp_206.extend_from_slice(&gz[split..]);
        let (p3, s3) = spawn_one_shot(resp_206);
        let code_r = fetch(&[
            String::from("-q"),
            String::from("-c"),
            String::from("-o"),
            resume_file.clone(),
            format!("http://127.0.0.1:{p3}/resume.gz"),
        ]);
        let _ = s3.join();
        assert_eq!(code_r, 0);
        assert_eq!(fs::read(&resume_file).unwrap(), gz);

        let _ = fs::remove_dir_all(&dir);
    }
}
