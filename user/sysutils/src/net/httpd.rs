//! Small static HTTP/1.1 file server with safe path handling and optional
//! directory listings.

use core::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use core::sync::atomic::{AtomicUsize, Ordering};
use core::time::Duration;

use fe_ulib::fs::{self, File};
use fe_ulib::io::{Read, Seek, SeekFrom, Write};
use fe_ulib::net::{TcpListener, TcpStream};
use fe_ulib::prelude::*;
use fe_ulib::time::Instant;
use fe_ulib::{Errno, io, path, poll, signal, thread};
use fe_util::args::Command;
use fe_util::text::size::human_size;

use crate::common;
use crate::net::{parse_duration_secs, parse_port};

const DEFAULT_PORT: u16 = 8080;
const DEFAULT_TIMEOUT_SECS: u64 = 10;
const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_HEADERS: usize = 64;
const MAX_TARGET_LEN: usize = 2048;
const MAX_DIR_ENTRIES: usize = 4096;
const MAX_WORKERS: usize = 16;
const FILE_CHUNK: usize = 32 * 1024;
const POLL_STEP: Duration = Duration::from_millis(200);
const OVERLOAD_WRITE_TIMEOUT: Duration = Duration::from_millis(200);

#[derive(Clone)]
struct ServerConfig {
    root: String,
    allow_listing: bool,
    quiet: bool,
    timeout: Duration,
}

#[derive(Debug, PartialEq, Eq)]
struct Request {
    method: String,
    target: String,
    range: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
enum ByteRange {
    Span(u64, u64),
    Unsatisfiable,
}

fn command() -> Command {
    Command::new("httpd")
        .about("Serve static files from a directory over HTTP/1.1")
        .usage("httpd [OPTION]... [DIRECTORY]")
        .option(
            'b',
            "bind",
            "ADDR",
            "IPv4 address to bind (default 0.0.0.0)",
        )
        .option('p', "port", "PORT", "TCP port to listen on (default 8080)")
        .option(
            't',
            "timeout",
            "SECS",
            "Per-connection I/O timeout (default 10)",
        )
        .flag(None, "no-index", "Disable generated directory listings")
        .flag('q', "quiet", "Do not log requests")
        .positional("DIRECTORY", "Root directory to serve (default .)", 0, 1)
}

fn interrupted() -> bool {
    matches!(signal::take(), Some(signal::SIGINT | signal::SIGTERM))
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Strictly percent-decode a URL path, rejecting invalid escapes, NUL bytes,
/// backslashes and ASCII control characters.
fn decode_url_path(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = hex_val(bytes[i + 1])?;
            let lo = hex_val(bytes[i + 2])?;
            i += 3;
            (hi << 4) | lo
        } else {
            let v = bytes[i];
            i += 1;
            v
        };
        if b == 0 || b == b'\\' || b < 0x20 || b == 0x7f {
            return None;
        }
        out.push(b);
    }
    String::from_utf8(out).ok()
}

/// Percent-encode a path component for links and Location headers.
fn encode_path_component(s: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        let safe = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if safe {
            out.push(char::from(b));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(b >> 4)]));
            out.push(char::from(HEX[usize::from(b & 0x0f)]));
        }
    }
    out
}

/// Escape text for safe insertion into HTML body or attributes.
fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c if common::unsafe_char(c) => out.push('?'),
            c => out.push(c),
        }
    }
    out
}

fn content_type(file_path: &str) -> &'static str {
    let ext = path::extension(file_path).unwrap_or("");
    if ext.eq_ignore_ascii_case("html") || ext.eq_ignore_ascii_case("htm") {
        "text/html; charset=utf-8"
    } else if ext.eq_ignore_ascii_case("css") {
        "text/css; charset=utf-8"
    } else if ext.eq_ignore_ascii_case("js") || ext.eq_ignore_ascii_case("mjs") {
        "application/javascript; charset=utf-8"
    } else if ext.eq_ignore_ascii_case("json") {
        "application/json; charset=utf-8"
    } else if ext.eq_ignore_ascii_case("txt")
        || ext.eq_ignore_ascii_case("md")
        || ext.eq_ignore_ascii_case("rs")
        || ext.eq_ignore_ascii_case("toml")
        || ext.eq_ignore_ascii_case("log")
        || ext.eq_ignore_ascii_case("sh")
    {
        "text/plain; charset=utf-8"
    } else if ext.eq_ignore_ascii_case("svg") {
        "image/svg+xml"
    } else if ext.eq_ignore_ascii_case("png") {
        "image/png"
    } else if ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg") {
        "image/jpeg"
    } else if ext.eq_ignore_ascii_case("gif") {
        "image/gif"
    } else if ext.eq_ignore_ascii_case("ico") {
        "image/x-icon"
    } else if ext.eq_ignore_ascii_case("wasm") {
        "application/wasm"
    } else if ext.eq_ignore_ascii_case("pdf") {
        "application/pdf"
    } else if ext.eq_ignore_ascii_case("gz") {
        "application/gzip"
    } else if ext.eq_ignore_ascii_case("tar") {
        "application/x-tar"
    } else {
        "application/octet-stream"
    }
}

/// Parse a single `Range: bytes=...` header value against a file of `total` bytes.
fn parse_range(header: &str, total: u64) -> Option<ByteRange> {
    let spec = header.trim().strip_prefix("bytes=")?;
    if spec.contains(',') {
        return None;
    }
    if total == 0 {
        return Some(ByteRange::Unsatisfiable);
    }
    let (start_s, end_s) = spec.split_once('-')?;
    let start_s = start_s.trim();
    let end_s = end_s.trim();
    if start_s.is_empty() && end_s.is_empty() {
        return None;
    }
    if start_s.is_empty() {
        let suffix: u64 = end_s.parse().ok()?;
        if suffix == 0 {
            return Some(ByteRange::Unsatisfiable);
        }
        let start = total.saturating_sub(suffix);
        return Some(ByteRange::Span(start, total - 1));
    }
    let start: u64 = start_s.parse().ok()?;
    if start >= total {
        return Some(ByteRange::Unsatisfiable);
    }
    let end = if end_s.is_empty() {
        total - 1
    } else {
        let parsed: u64 = end_s.parse().ok()?;
        if parsed < start {
            return Some(ByteRange::Unsatisfiable);
        }
        parsed.min(total - 1)
    };
    Some(ByteRange::Span(start, end))
}

fn is_within_root(canonical: &str, canonical_root: &str) -> bool {
    if canonical == canonical_root {
        return true;
    }
    if canonical_root == "/" {
        return canonical.starts_with('/');
    }
    canonical
        .strip_prefix(canonical_root)
        .is_some_and(|rest| rest.starts_with('/'))
}

#[derive(Debug, PartialEq, Eq)]
enum PathError {
    BadRequest,
    Forbidden,
    NotFound,
}

/// Resolve an HTTP request target to a canonical path guaranteed to stay inside
/// `canonical_root`. Returns `(canonical_path, cleaned_url_path, trailing_slash)`.
fn resolve_safe_path(
    canonical_root: &str,
    raw_target: &str,
) -> Result<(String, String, bool), PathError> {
    if raw_target.len() > MAX_TARGET_LEN || !raw_target.starts_with('/') {
        return Err(PathError::BadRequest);
    }
    let without_frag = raw_target.split('#').next().unwrap_or(raw_target);
    let path_only = without_frag.split('?').next().unwrap_or(without_frag);
    let trailing_slash = path_only.ends_with('/');
    let decoded = decode_url_path(path_only).ok_or(PathError::BadRequest)?;
    if !decoded.starts_with('/') {
        return Err(PathError::BadRequest);
    }

    let mut segments: Vec<&str> = Vec::new();
    for seg in decoded.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(PathError::Forbidden);
        }
        segments.push(seg);
    }

    let mut candidate = canonical_root.to_string();
    let mut url_path = String::from("/");
    for (idx, seg) in segments.iter().enumerate() {
        if !candidate.ends_with('/') {
            candidate.push('/');
        }
        candidate.push_str(seg);
        if idx > 0 {
            url_path.push('/');
        }
        url_path.push_str(seg);
    }
    if trailing_slash && !url_path.ends_with('/') {
        url_path.push('/');
    }

    let canonical = match fs::canonicalize(&candidate) {
        Ok(p) => p,
        Err(Errno::ENOENT | Errno::ENOTDIR) => return Err(PathError::NotFound),
        Err(Errno::EACCES) => return Err(PathError::Forbidden),
        Err(_) => return Err(PathError::NotFound),
    };

    if !is_within_root(&canonical, canonical_root) {
        return Err(PathError::Forbidden);
    }

    Ok((canonical, url_path, trailing_slash))
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4)
}

fn read_request(stream: &mut TcpStream, timeout: Duration) -> Result<Option<Request>, u16> {
    let deadline = Instant::now() + timeout;
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 2048];
    let header_end = loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(408);
        }
        let _ = stream.set_read_timeout(Some(remaining.max(Duration::from_millis(1))));
        match stream.read(&mut chunk) {
            Ok(0) => {
                if buf.is_empty() {
                    return Ok(None);
                }
                return Err(400);
            }
            Ok(n) => {
                let take = n.min(chunk.len());
                if buf.len().saturating_add(take) > MAX_HEADER_BYTES {
                    return Err(431);
                }
                buf.extend_from_slice(&chunk[..take]);
                if let Some(end) = find_header_end(&buf) {
                    break end;
                }
                if Instant::now() >= deadline {
                    return Err(408);
                }
            }
            Err(Errno::EINTR) => continue,
            Err(Errno::EAGAIN | Errno::ETIMEDOUT) => return Err(408),
            Err(_) => return Err(400),
        }
    };

    let head = core::str::from_utf8(&buf[..header_end - 4]).map_err(|_| 400u16)?;
    let mut lines = head.split("\r\n");
    let first = lines.next().ok_or(400u16)?;
    let mut parts = first.split(' ');
    let method = parts.next().ok_or(400u16)?;
    let target = parts.next().ok_or(400u16)?;
    let version = parts.next().ok_or(400u16)?;
    if parts.next().is_some()
        || method.is_empty()
        || target.is_empty()
        || (version != "HTTP/1.1" && version != "HTTP/1.0")
    {
        return Err(400);
    }

    let mut range = None;
    let mut count = 0usize;
    for line in lines {
        if line.is_empty() {
            break;
        }
        count += 1;
        if count > MAX_HEADERS {
            return Err(431);
        }
        let Some((name, val)) = line.split_once(':') else {
            return Err(400);
        };
        if name.trim().eq_ignore_ascii_case("range") {
            range = Some(val.trim().to_string());
        }
    }

    Ok(Some(Request {
        method: method.to_string(),
        target: target.to_string(),
        range,
    }))
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        206 => "Partial Content",
        301 => "Moved Permanently",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        416 => "Range Not Satisfiable",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Error",
    }
}

fn send_simple(
    stream: &mut TcpStream,
    status: u16,
    extra_headers: &str,
    head_only: bool,
) -> io::Result<()> {
    let reason = reason_phrase(status);
    let body = format!("{status} {reason}\n");
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n{extra_headers}\r\n",
        body.len()
    );
    stream.write_all(response.as_bytes())?;
    if !head_only {
        stream.write_all(body.as_bytes())?;
    }
    Ok(())
}

fn build_listing_html(url_path: &str, dir_path: &str) -> io::Result<String> {
    let mut entries: Vec<(bool, String, u64)> = Vec::new();
    for item in fs::read_dir(dir_path)? {
        if entries.len() >= MAX_DIR_ENTRIES {
            break;
        }
        let Ok(entry) = item else { continue };
        let name = entry.file_name();
        if name == "." || name == ".." {
            continue;
        }
        let meta = entry.metadata().ok();
        let is_dir = meta.as_ref().is_some_and(fs::Metadata::is_dir);
        let size = meta.as_ref().map_or(0, fs::Metadata::len);
        entries.push((is_dir, name, size));
    }
    entries.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    let title = html_escape(url_path);
    let mut html = format!(
        "<!doctype html>\n<html><head><meta charset=\"utf-8\"><title>Index of {title}</title></head>\n<body><h1>Index of {title}</h1><ul>\n"
    );
    if url_path != "/" {
        html.push_str("<li><a href=\"../\">../</a></li>\n");
    }
    for (is_dir, name, size) in entries {
        let encoded = encode_path_component(&name);
        let escaped = html_escape(&name);
        if is_dir {
            html.push_str(&format!("<li><a href=\"{encoded}/\">{escaped}/</a></li>\n"));
        } else {
            let sz = human_size(size);
            html.push_str(&format!(
                "<li><a href=\"{encoded}\">{escaped}</a> ({sz})</li>\n"
            ));
        }
    }
    html.push_str("</ul></body></html>\n");
    Ok(html)
}

fn serve_file(
    stream: &mut TcpStream,
    file_path: &str,
    range_header: Option<&str>,
    head_only: bool,
) -> io::Result<u16> {
    let mut file = File::open(file_path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        send_simple(stream, 403, "", head_only)?;
        return Ok(403);
    }
    let total = meta.len();
    let mime = content_type(file_path);

    let (status, start, len, extra) = match range_header.and_then(|r| parse_range(r, total)) {
        Some(ByteRange::Unsatisfiable) => {
            let hdr = format!("Content-Range: bytes */{total}\r\nAccept-Ranges: bytes\r\n");
            send_simple(stream, 416, &hdr, head_only)?;
            return Ok(416);
        }
        Some(ByteRange::Span(s, e)) => {
            let len = e - s + 1;
            let hdr = format!("Content-Range: bytes {s}-{e}/{total}\r\nAccept-Ranges: bytes\r\n");
            (206u16, s, len, hdr)
        }
        None => (
            200u16,
            0u64,
            total,
            String::from("Accept-Ranges: bytes\r\n"),
        ),
    };

    let reason = reason_phrase(status);
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {mime}\r\nContent-Length: {len}\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n{extra}\r\n"
    );
    stream.write_all(header.as_bytes())?;
    if head_only {
        return Ok(status);
    }

    if start > 0 {
        file.seek(SeekFrom::Start(start))?;
    }
    let mut remaining = len;
    let mut buf = vec![0u8; FILE_CHUNK];
    while remaining > 0 {
        let want = usize::try_from(remaining)
            .unwrap_or(FILE_CHUNK)
            .min(FILE_CHUNK);
        match file.read(&mut buf[..want]) {
            Ok(0) => break,
            Ok(n) => {
                let got = n.min(want);
                stream.write_all(&buf[..got])?;
                remaining = remaining.saturating_sub(got as u64);
            }
            Err(Errno::EINTR) => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(status)
}

fn handle_connection(mut stream: TcpStream, peer: SocketAddr, cfg: &ServerConfig) {
    let _ = stream.set_read_timeout(Some(cfg.timeout));
    let _ = stream.set_write_timeout(Some(cfg.timeout));

    let req = match read_request(&mut stream, cfg.timeout) {
        Ok(Some(r)) => r,
        Ok(None) => return,
        Err(status) => {
            let _ = send_simple(&mut stream, status, "", false);
            return;
        }
    };

    let head_only = req.method == "HEAD";
    let status = if req.method != "GET" && !head_only {
        let _ = send_simple(&mut stream, 405, "Allow: GET, HEAD\r\n", false);
        405
    } else {
        match resolve_safe_path(&cfg.root, &req.target) {
            Err(PathError::BadRequest) => {
                let _ = send_simple(&mut stream, 400, "", head_only);
                400
            }
            Err(PathError::Forbidden) => {
                let _ = send_simple(&mut stream, 403, "", head_only);
                403
            }
            Err(PathError::NotFound) => {
                let _ = send_simple(&mut stream, 404, "", head_only);
                404
            }
            Ok((canonical, url_path, trailing_slash)) => match fs::metadata(&canonical) {
                Ok(meta) if meta.is_dir() => {
                    if !trailing_slash {
                        let encoded_loc = url_path
                            .split('/')
                            .filter(|s| !s.is_empty())
                            .map(encode_path_component)
                            .collect::<Vec<_>>()
                            .join("/");
                        let loc = if encoded_loc.is_empty() {
                            String::from("/")
                        } else {
                            format!("/{encoded_loc}/")
                        };
                        let hdr = format!("Location: {loc}\r\n");
                        let _ = send_simple(&mut stream, 301, &hdr, head_only);
                        301
                    } else {
                        let index_path = path::join(&canonical, "index.html");
                        if let Ok(canon_idx) = fs::canonicalize(&index_path)
                            && is_within_root(&canon_idx, &cfg.root)
                            && fs::metadata(&canon_idx).is_ok_and(|m| m.is_file())
                        {
                            serve_file(&mut stream, &canon_idx, req.range.as_deref(), head_only)
                                .unwrap_or(500)
                        } else if cfg.allow_listing {
                            match build_listing_html(&url_path, &canonical) {
                                Ok(html) => {
                                    let hdr = format!(
                                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n",
                                        html.len()
                                    );
                                    if stream.write_all(hdr.as_bytes()).is_ok() && !head_only {
                                        let _ = stream.write_all(html.as_bytes());
                                    }
                                    200
                                }
                                Err(_) => {
                                    let _ = send_simple(&mut stream, 500, "", head_only);
                                    500
                                }
                            }
                        } else {
                            let _ = send_simple(&mut stream, 403, "", head_only);
                            403
                        }
                    }
                }
                Ok(meta) if meta.is_file() => {
                    serve_file(&mut stream, &canonical, req.range.as_deref(), head_only)
                        .unwrap_or(500)
                }
                Ok(_) => {
                    let _ = send_simple(&mut stream, 403, "", head_only);
                    403
                }
                Err(_) => {
                    let _ = send_simple(&mut stream, 404, "", head_only);
                    404
                }
            },
        }
    };

    if !cfg.quiet {
        println!(
            "{peer} {} {} {status}",
            common::sanitize(&req.method),
            common::sanitize(&req.target)
        );
    }
}

/// Entry point for `httpd`.
pub fn main(args: &[String]) -> i32 {
    let matches = match common::parse(&command(), args) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let bind_ip = match matches.value("bind") {
        Some(raw) => match raw.parse::<Ipv4Addr>() {
            Ok(ip) => ip,
            Err(_) => {
                return common::usage(
                    "httpd",
                    format!("invalid bind address '{}'", common::sanitize(raw)),
                );
            }
        },
        None => Ipv4Addr::UNSPECIFIED,
    };

    let port = match matches.value("port") {
        Some(raw) => match parse_port(raw) {
            Some(p) => p,
            None => {
                return common::usage("httpd", format!("invalid port '{}'", common::sanitize(raw)));
            }
        },
        None => DEFAULT_PORT,
    };

    let timeout = match matches.value("timeout") {
        Some(raw) => match parse_duration_secs(raw, 100, 3600) {
            Some(d) => d,
            None => {
                return common::usage(
                    "httpd",
                    format!("invalid timeout '{}'", common::sanitize(raw)),
                );
            }
        },
        None => Duration::from_secs(DEFAULT_TIMEOUT_SECS),
    };

    let dir_arg = matches.positional(0).unwrap_or(".");
    let root = match fs::canonicalize(dir_arg) {
        Ok(p) => p,
        Err(e) => return common::fail("httpd", dir_arg, e),
    };
    match fs::metadata(&root) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => return common::fail("httpd", dir_arg, "not a directory"),
        Err(e) => return common::fail("httpd", dir_arg, e),
    }

    let cfg = Arc::new(ServerConfig {
        root: root.clone(),
        allow_listing: !matches.flag("no-index"),
        quiet: matches.flag("quiet"),
        timeout,
    });

    let bind_addr = SocketAddrV4::new(bind_ip, port);
    let listener = match TcpListener::bind(bind_addr) {
        Ok(l) => l,
        Err(e) => return common::fail("httpd", &bind_addr.to_string(), e),
    };
    let _ = listener.set_nonblocking(true);

    let _ = signal::notify(signal::SIGINT);
    let _ = signal::notify(signal::SIGTERM);

    if !cfg.quiet {
        let local = listener.local_addr().unwrap_or(bind_addr.into());
        println!(
            "httpd: serving {} on http://{local}/",
            common::sanitize(&root)
        );
    }

    let active = Arc::new(AtomicUsize::new(0));
    loop {
        if interrupted() {
            return 0;
        }
        match poll::wait_readable(&listener, Some(POLL_STEP)) {
            Ok(false) => continue,
            Ok(true) => {}
            Err(Errno::EINTR) => continue,
            Err(e) => return common::fail("httpd", "poll", e),
        }
        match listener.accept() {
            Ok((mut stream, peer)) => {
                let prev = active.fetch_add(1, Ordering::AcqRel);
                if prev >= MAX_WORKERS {
                    active.fetch_sub(1, Ordering::AcqRel);
                    let _ = stream.set_write_timeout(Some(cfg.timeout.min(OVERLOAD_WRITE_TIMEOUT)));
                    let _ = send_simple(&mut stream, 503, "", false);
                    continue;
                }
                let cfg_c = cfg.clone();
                let active_c = active.clone();
                if thread::Builder::new()
                    .spawn(move || {
                        handle_connection(stream, peer, &cfg_c);
                        active_c.fetch_sub(1, Ordering::AcqRel);
                    })
                    .is_err()
                {
                    active.fetch_sub(1, Ordering::AcqRel);
                }
            }
            Err(Errno::EAGAIN | Errno::EINTR) => continue,
            Err(e) => return common::fail("httpd", "accept", e),
        }
    }
}

#[cfg(test)]
pub(crate) fn spawn_test_server(
    root: String,
    allow_listing: bool,
    requests: usize,
) -> (u16, thread::JoinHandle<()>) {
    let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let cfg = ServerConfig {
        root,
        allow_listing,
        quiet: true,
        timeout: Duration::from_secs(3),
    };
    let handle = thread::spawn(move || {
        for _ in 0..requests {
            let Ok((s, peer)) = listener.accept() else {
                break;
            };
            handle_connection(s, peer, &cfg);
        }
    });
    (port, handle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use fe_ulib::env;

    fn make_temp_dir(label: &str) -> String {
        let dir = path::join(
            &env::temp_dir(),
            &format!(
                "ferrite-httpd-{label}-{}-{}",
                fe_ulib::process::id(),
                fe_ulib::rand::u64()
            ),
        );
        fs::create_dir_all(&dir).unwrap();
        fs::canonicalize(&dir).unwrap()
    }

    fn raw_exchange(addr: SocketAddr, req: &str) -> String {
        let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        s.write_all(req.as_bytes()).unwrap();
        let mut resp = Vec::new();
        s.read_to_end(&mut resp).unwrap();
        String::from_utf8_lossy(&resp).into_owned()
    }

    #[test]
    fn decode_and_escape_reject_dangerous_inputs() {
        assert_eq!(
            decode_url_path("/hello%20world.txt").as_deref(),
            Some("/hello world.txt")
        );
        assert_eq!(decode_url_path("/bad%00null"), None);
        assert_eq!(decode_url_path("/bad%0d%0a"), None);
        assert_eq!(decode_url_path("/bad%5cslash"), None);
        assert_eq!(decode_url_path("/bad%ZZ"), None);
        assert_eq!(
            html_escape("<script>&\"'a\x1bb</script>"),
            "&lt;script&gt;&amp;&quot;&#39;a?b&lt;/script&gt;"
        );
    }

    #[test]
    fn range_parsing_cases() {
        assert_eq!(parse_range("bytes=0-3", 10), Some(ByteRange::Span(0, 3)));
        assert_eq!(parse_range("bytes=5-", 10), Some(ByteRange::Span(5, 9)));
        assert_eq!(parse_range("bytes=-4", 10), Some(ByteRange::Span(6, 9)));
        assert_eq!(
            parse_range("bytes=10-12", 10),
            Some(ByteRange::Unsatisfiable)
        );
        assert_eq!(parse_range("bytes=5-2", 10), Some(ByteRange::Unsatisfiable));
    }

    #[test]
    fn safe_path_blocks_traversal_and_symlink_escape() {
        let root = make_temp_dir("safe");
        let outside = make_temp_dir("outside");
        let secret = path::join(&outside, "secret.txt");
        fs::write(&secret, b"top-secret").unwrap();
        let ok_file = path::join(&root, "ok.txt");
        fs::write(&ok_file, b"public").unwrap();
        let escape_link = path::join(&root, "link.txt");
        let _ = fs::symlink(&secret, &escape_link);

        assert!(resolve_safe_path(&root, "/ok.txt").is_ok());
        assert_eq!(
            resolve_safe_path(&root, "/../secret.txt"),
            Err(PathError::Forbidden)
        );
        assert_eq!(
            resolve_safe_path(&root, "/%2e%2e/secret.txt"),
            Err(PathError::Forbidden)
        );
        assert_eq!(
            resolve_safe_path(&root, "/link.txt"),
            Err(PathError::Forbidden)
        );
        assert_eq!(
            resolve_safe_path(&root, "/missing.txt"),
            Err(PathError::NotFound)
        );

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn serve_files_ranges_listing_and_errors_over_loopback() {
        let root = make_temp_dir("serve");
        fs::write(&path::join(&root, "hello.txt"), b"0123456789").unwrap();
        fs::write(&path::join(&root, "a<b>.txt"), b"x").unwrap();
        let sub = path::join(&root, "sub");
        fs::create_dir(&sub).unwrap();
        fs::write(&path::join(&sub, "index.html"), b"<h1>hi</h1>").unwrap();

        let cfg = ServerConfig {
            root: root.clone(),
            allow_listing: true,
            quiet: true,
            timeout: Duration::from_secs(2),
        };

        let run_one = |req: &str, cfg: ServerConfig| -> String {
            let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
            let addr = listener.local_addr().unwrap();
            let t = thread::spawn(move || {
                let (s, peer) = listener.accept().unwrap();
                handle_connection(s, peer, &cfg);
            });
            let out = raw_exchange(addr, req);
            let _ = t.join();
            out
        };

        let r_get = run_one(
            "GET /hello.txt HTTP/1.1\r\nHost: localhost\r\n\r\n",
            cfg.clone(),
        );
        assert!(r_get.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(r_get.ends_with("\r\n\r\n0123456789"));

        let r_head = run_one(
            "HEAD /hello.txt HTTP/1.1\r\nHost: localhost\r\n\r\n",
            cfg.clone(),
        );
        assert!(r_head.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(r_head.contains("Content-Length: 10\r\n"));
        assert!(r_head.ends_with("\r\n\r\n"));

        let r_range = run_one(
            "GET /hello.txt HTTP/1.1\r\nHost: localhost\r\nRange: bytes=2-5\r\n\r\n",
            cfg.clone(),
        );
        assert!(r_range.starts_with("HTTP/1.1 206 Partial Content\r\n"));
        assert!(r_range.contains("Content-Range: bytes 2-5/10\r\n"));
        assert!(r_range.ends_with("\r\n\r\n2345"));

        let r_bad_range = run_one(
            "GET /hello.txt HTTP/1.1\r\nHost: localhost\r\nRange: bytes=50-60\r\n\r\n",
            cfg.clone(),
        );
        assert!(r_bad_range.starts_with("HTTP/1.1 416 Range Not Satisfiable\r\n"));

        let r_list = run_one("GET / HTTP/1.1\r\nHost: localhost\r\n\r\n", cfg.clone());
        assert!(r_list.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(r_list.contains("a&lt;b&gt;.txt"));
        assert!(!r_list.contains("a<b>.txt"));

        let r_sub_redir = run_one("GET /sub HTTP/1.1\r\nHost: localhost\r\n\r\n", cfg.clone());
        assert!(r_sub_redir.starts_with("HTTP/1.1 301 Moved Permanently\r\n"));
        assert!(r_sub_redir.contains("Location: /sub/\r\n"));

        let r_sub_idx = run_one("GET /sub/ HTTP/1.1\r\nHost: localhost\r\n\r\n", cfg.clone());
        assert!(r_sub_idx.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(r_sub_idx.ends_with("\r\n\r\n<h1>hi</h1>"));

        let mut no_idx = cfg.clone();
        no_idx.allow_listing = false;
        let r_no_idx = run_one("GET / HTTP/1.1\r\nHost: localhost\r\n\r\n", no_idx);
        assert!(r_no_idx.starts_with("HTTP/1.1 403 Forbidden\r\n"));

        let r_trav = run_one(
            "GET /../etc/passwd HTTP/1.1\r\nHost: localhost\r\n\r\n",
            cfg.clone(),
        );
        assert!(r_trav.starts_with("HTTP/1.1 403 Forbidden\r\n"));

        let r_post = run_one("POST /hello.txt HTTP/1.1\r\nHost: localhost\r\n\r\n", cfg);
        assert!(r_post.starts_with("HTTP/1.1 405 Method Not Allowed\r\n"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_oversized_headers_malformed_request_and_bad_cli() {
        let root = make_temp_dir("edge");
        let file = path::join(&root, "f.txt");
        fs::write(&file, b"ok").unwrap();

        let (port, srv) = spawn_test_server(root.clone(), true, 2);
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));

        let bad_req = raw_exchange(addr, "BADLINE\r\n\r\n");
        assert!(bad_req.starts_with("HTTP/1.1 400 Bad Request\r\n"));

        let huge_hdr = format!(
            "GET /f.txt HTTP/1.1\r\nHost: localhost\r\nX-Big: {}\r\n\r\n",
            "a".repeat(MAX_HEADER_BYTES + 64)
        );
        let big_resp = raw_exchange(addr, &huge_hdr);
        assert!(big_resp.starts_with("HTTP/1.1 431 Request Header Fields Too Large\r\n"));
        let _ = srv.join();

        assert_eq!(main(&[String::from("-p"), String::from("0")]), 2);
        assert_eq!(main(core::slice::from_ref(&file)), 1);
        assert_eq!(main(&[path::join(&root, "no-such-dir")]), 1);

        let _ = fs::remove_dir_all(&root);
    }
    #[test]
    fn slowloris_drip_returns_408_request_timeout() {
        let root = make_temp_dir("slowloris");
        fs::write(&path::join(&root, "index.html"), b"hi").unwrap();
        let cfg = ServerConfig {
            root: root.clone(),
            allow_listing: false,
            quiet: true,
            timeout: Duration::from_millis(200),
        };
        let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = thread::spawn(move || {
            let (s, peer) = listener.accept().unwrap();
            handle_connection(s, peer, &cfg);
        });

        let started = fe_ulib::time::Instant::now();
        let mut cli = TcpStream::connect(addr).unwrap();
        let _ = cli.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = cli.set_write_timeout(Some(Duration::from_secs(1)));
        cli.write_all(b"GET / HTTP/1.1\r\n").unwrap();

        let mut got_response = false;
        for _ in 0..16 {
            if poll::wait_readable(&cli, Some(Duration::from_millis(45))).unwrap_or(false) {
                got_response = true;
                break;
            }
            if cli.write_all(b"X-Drip: a\r\n").is_err() {
                got_response = true;
                break;
            }
        }
        if !got_response {
            let _ = cli.shutdown(fe_ulib::net::Shutdown::Write);
        }
        let mut resp = Vec::new();
        let _ = cli.read_to_end(&mut resp);
        let elapsed = started.elapsed();
        let _ = srv.join();
        let _ = fs::remove_dir_all(&root);

        let text = String::from_utf8_lossy(&resp);
        assert!(
            text.starts_with("HTTP/1.1 408 Request Timeout\r\n"),
            "expected 408, got: {text:?} after {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_millis(750),
            "slowloris timeout took too long: {elapsed:?}"
        );
    }
}
