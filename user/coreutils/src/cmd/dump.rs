//! `base64`, `hexdump`, `od`, `strings`: binary inspection and encoding.

use core::fmt::Write as _;

use fe_ulib::Errno;
use fe_ulib::io::SeekFrom;
use fe_ulib::prelude::*;
use fe_util::args::Command;

use crate::util::input::{self, BLOCK, Input};
use crate::util::{options, put, quote, size_arg, usage, warn};

const B64_ENC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// The `base64` command.
pub fn base64(args: &[String]) -> i32 {
    let command = Command::new("base64")
        .about("Base64 encode or decode FILE, or standard input, to standard output.")
        .flag('d', "decode", "Decode data")
        .flag(
            'i',
            "ignore-garbage",
            "When decoding, ignore non-alphabet characters",
        )
        .option(
            'w',
            "wrap",
            "COLS",
            "Wrap encoded lines after COLS character (default 76; 0 disables)",
        )
        .positional("FILE", "Input file (default: standard input)", 0, 1);
    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let decode = matches.flag("decode");
    let ignore_garbage = matches.flag("ignore-garbage");
    let wrap: usize = match matches.value("wrap") {
        Some(v) => match v.parse() {
            Ok(n) => n,
            Err(_) => return usage("base64", format_args!("invalid wrap size: {}", quote(v))),
        },
        None => 76,
    };

    let file = matches.positional(0).unwrap_or("-");
    let mut reader = match input::open(file) {
        Ok(r) => r,
        Err(e) => {
            warn!("base64", "{file}: {e}");
            return 1;
        }
    };

    if decode {
        base64_decode_stream(&mut reader, ignore_garbage)
    } else {
        base64_encode_stream(&mut reader, wrap)
    }
}

fn base64_encode_stream(reader: &mut impl Read, wrap: usize) -> i32 {
    let mut in_buf = vec![0u8; BLOCK];
    let mut out = Vec::with_capacity(BLOCK);
    let mut rem = [0u8; 3];
    let mut rem_len = 0usize;
    let mut col = 0usize;

    let mut emit_char = |out: &mut Vec<u8>, b: u8| {
        out.push(b);
        if wrap > 0 {
            col += 1;
            if col == wrap {
                out.push(b'\n');
                col = 0;
            }
        }
    };

    loop {
        let n = match reader.read(&mut in_buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(Errno::EINTR) => continue,
            Err(e) => {
                warn!("base64", "read error: {e}");
                return 1;
            }
        };
        let mut slice = &in_buf[..n];
        if rem_len > 0 {
            let need = 3 - rem_len;
            let take = need.min(slice.len());
            rem[rem_len..rem_len + take].copy_from_slice(&slice[..take]);
            rem_len += take;
            slice = &slice[take..];
            if rem_len == 3 {
                let bits = (u32::from(rem[0]) << 16) | (u32::from(rem[1]) << 8) | u32::from(rem[2]);
                emit_char(&mut out, B64_ENC[((bits >> 18) & 63) as usize]);
                emit_char(&mut out, B64_ENC[((bits >> 12) & 63) as usize]);
                emit_char(&mut out, B64_ENC[((bits >> 6) & 63) as usize]);
                emit_char(&mut out, B64_ENC[(bits & 63) as usize]);
                rem_len = 0;
            }
        }
        let full = (slice.len() / 3) * 3;
        for chunk in slice[..full].as_chunks::<3>().0 {
            let bits =
                (u32::from(chunk[0]) << 16) | (u32::from(chunk[1]) << 8) | u32::from(chunk[2]);
            emit_char(&mut out, B64_ENC[((bits >> 18) & 63) as usize]);
            emit_char(&mut out, B64_ENC[((bits >> 12) & 63) as usize]);
            emit_char(&mut out, B64_ENC[((bits >> 6) & 63) as usize]);
            emit_char(&mut out, B64_ENC[(bits & 63) as usize]);
        }
        let tail = &slice[full..];
        if !tail.is_empty() {
            rem[..tail.len()].copy_from_slice(tail);
            rem_len = tail.len();
        }
        if out.len() >= 16 * 1024 {
            put(&out);
            out.clear();
        }
    }

    if rem_len == 1 {
        let bits = u32::from(rem[0]) << 16;
        emit_char(&mut out, B64_ENC[((bits >> 18) & 63) as usize]);
        emit_char(&mut out, B64_ENC[((bits >> 12) & 63) as usize]);
        emit_char(&mut out, b'=');
        emit_char(&mut out, b'=');
    } else if rem_len == 2 {
        let bits = (u32::from(rem[0]) << 16) | (u32::from(rem[1]) << 8);
        emit_char(&mut out, B64_ENC[((bits >> 18) & 63) as usize]);
        emit_char(&mut out, B64_ENC[((bits >> 12) & 63) as usize]);
        emit_char(&mut out, B64_ENC[((bits >> 6) & 63) as usize]);
        emit_char(&mut out, b'=');
    }
    if wrap > 0 && col > 0 {
        out.push(b'\n');
    }
    if !out.is_empty() {
        put(&out);
    }
    0
}

const B64_PAD: u8 = 0xFF;

fn base64_decode_stream(reader: &mut impl Read, ignore_garbage: bool) -> i32 {
    let mut in_buf = vec![0u8; BLOCK];
    let mut out = Vec::with_capacity(BLOCK);
    let mut quantum = [0u8; 4];
    let mut qlen = 0usize;

    loop {
        let n = match reader.read(&mut in_buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(Errno::EINTR) => continue,
            Err(e) => {
                warn!("base64", "read error: {e}");
                return 1;
            }
        };
        for &b in &in_buf[..n] {
            if b == b'\n' || b == b'\r' {
                continue;
            }
            if b == b'=' {
                if qlen < 2 {
                    if !out.is_empty() {
                        put(&out);
                    }
                    warn!("base64", "invalid input");
                    return 1;
                }
                quantum[qlen] = B64_PAD;
                qlen += 1;
                if qlen == 4 {
                    if decode_quantum(&quantum, &mut out).is_err() {
                        if !out.is_empty() {
                            put(&out);
                        }
                        warn!("base64", "invalid input");
                        return 1;
                    }
                    qlen = 0;
                }
                continue;
            }
            if let Some(val) = b64_val(b) {
                if qlen == 3 && quantum[2] == B64_PAD {
                    if !out.is_empty() {
                        put(&out);
                    }
                    warn!("base64", "invalid input");
                    return 1;
                }
                quantum[qlen] = val;
                qlen += 1;
                if qlen == 4 {
                    if decode_quantum(&quantum, &mut out).is_err() {
                        if !out.is_empty() {
                            put(&out);
                        }
                        warn!("base64", "invalid input");
                        return 1;
                    }
                    qlen = 0;
                }
            } else if !ignore_garbage {
                if !out.is_empty() {
                    put(&out);
                }
                warn!("base64", "invalid input");
                return 1;
            }
        }
        if out.len() >= 16 * 1024 {
            put(&out);
            out.clear();
        }
    }

    if qlen != 0 {
        if qlen == 1 {
            if !out.is_empty() {
                put(&out);
            }
            warn!("base64", "invalid input");
            return 1;
        }
        if qlen == 2 {
            let bits = (u32::from(quantum[0]) << 18) | (u32::from(quantum[1]) << 12);
            out.push((bits >> 16) as u8);
        } else if qlen == 3 {
            if quantum[2] == B64_PAD {
                // Missing second `=` padding character.
                if !out.is_empty() {
                    put(&out);
                }
                warn!("base64", "invalid input");
                return 1;
            }
            let bits = (u32::from(quantum[0]) << 18)
                | (u32::from(quantum[1]) << 12)
                | (u32::from(quantum[2]) << 6);
            out.push((bits >> 16) as u8);
            out.push((bits >> 8) as u8);
        }
    }
    if !out.is_empty() {
        put(&out);
    }
    0
}

fn decode_quantum(q: &[u8; 4], out: &mut Vec<u8>) -> Result<(), ()> {
    if q[0] == B64_PAD || q[1] == B64_PAD {
        return Err(());
    }
    if q[2] == B64_PAD {
        if q[3] != B64_PAD {
            return Err(());
        }
        let bits = (u32::from(q[0]) << 18) | (u32::from(q[1]) << 12);
        out.push((bits >> 16) as u8);
    } else if q[3] == B64_PAD {
        let bits = (u32::from(q[0]) << 18) | (u32::from(q[1]) << 12) | (u32::from(q[2]) << 6);
        out.push((bits >> 16) as u8);
        out.push((bits >> 8) as u8);
    } else {
        let bits = (u32::from(q[0]) << 18)
            | (u32::from(q[1]) << 12)
            | (u32::from(q[2]) << 6)
            | u32::from(q[3]);
        out.push((bits >> 16) as u8);
        out.push((bits >> 8) as u8);
        out.push(bits as u8);
    }
    Ok(())
}

/// Concatenated stream across multiple files, continuing after errors.
struct MultiStream<'a> {
    name: &'a str,
    files: &'a [String],
    index: usize,
    current: Option<Input>,
    failed: bool,
    limit: Option<u64>,
    read_total: u64,
}

impl<'a> MultiStream<'a> {
    fn new(name: &'a str, files: &'a [String], limit: Option<u64>) -> MultiStream<'a> {
        MultiStream {
            name,
            files,
            index: 0,
            current: None,
            failed: false,
            limit,
            read_total: 0,
        }
    }

    fn open_next(&mut self) -> bool {
        while self.index < self.files.len() {
            let path = &self.files[self.index];
            self.index += 1;
            match input::open(path) {
                Ok(inp) => {
                    self.current = Some(inp);
                    return true;
                }
                Err(e) => {
                    warn!(self.name, "{path}: {e}");
                    self.failed = true;
                }
            }
        }
        false
    }

    fn skip(&mut self, mut to_skip: u64) -> bool {
        let mut discard = vec![0u8; BLOCK];
        while to_skip > 0 {
            if self.current.is_none() && !self.open_next() {
                break;
            }
            if let Some(Input::File(f)) = self.current.as_mut()
                && let Ok(meta) = f.metadata()
                && meta.is_file()
                && meta.len() > 0
            {
                let len = meta.len();
                if to_skip >= len {
                    to_skip -= len;
                    self.current = None;
                    continue;
                }
                if f.seek(SeekFrom::Start(to_skip)).is_ok() {
                    return true;
                }
            }
            let want = (to_skip.min(discard.len() as u64)) as usize;
            let Some(inp) = self.current.as_mut() else {
                continue;
            };
            match inp.read(&mut discard[..want]) {
                Ok(0) => self.current = None,
                Ok(n) => to_skip -= n as u64,
                Err(Errno::EINTR) => {}
                Err(e) => {
                    let path = &self.files[self.index.saturating_sub(1)];
                    warn!(self.name, "{path}: {e}");
                    self.failed = true;
                    self.current = None;
                }
            }
        }
        if to_skip > 0 {
            warn!(self.name, "cannot skip past end of combined input");
            self.failed = true;
            return false;
        }
        true
    }

    fn fill_line(&mut self, buf: &mut [u8]) -> usize {
        let mut got = 0;
        while got < buf.len() {
            if let Some(lim) = self.limit {
                let left = lim.saturating_sub(self.read_total);
                if left == 0 {
                    break;
                }
                let want = (buf.len() - got).min(left as usize);
                if want == 0 {
                    break;
                }
                let n = self.read_some(&mut buf[got..got + want]);
                if n == 0 {
                    break;
                }
                got += n;
                self.read_total += n as u64;
            } else {
                let n = self.read_some(&mut buf[got..]);
                if n == 0 {
                    break;
                }
                got += n;
                self.read_total += n as u64;
            }
        }
        got
    }

    fn read_some(&mut self, buf: &mut [u8]) -> usize {
        loop {
            if self.current.is_none() && !self.open_next() {
                return 0;
            }
            let Some(inp) = self.current.as_mut() else {
                return 0;
            };
            match inp.read(buf) {
                Ok(0) => self.current = None,
                Ok(n) => return n,
                Err(Errno::EINTR) => {}
                Err(e) => {
                    let path = &self.files[self.index.saturating_sub(1)];
                    warn!(self.name, "{path}: {e}");
                    self.failed = true;
                    self.current = None;
                }
            }
        }
    }
}

/// Parse an offset/length supporting `0x` hex, `0` octal, or `util::size_arg`.
fn parse_count(text: &str) -> Option<u64> {
    let s = text.trim();
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        return u64::from_str_radix(hex, 16).ok();
    }
    if s.starts_with('0') && s.len() > 1 && s.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
        return u64::from_str_radix(&s[1..], 8).ok();
    }
    size_arg(s)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HexMode {
    Canonical,
    TwoHex,
    OneOctal,
    OneChar,
    TwoDec,
    TwoOctal,
}

/// The `hexdump` command.
pub fn hexdump(args: &[String]) -> i32 {
    let command = Command::new("hexdump")
        .about("Display file contents in hexadecimal, decimal, octal, or ASCII.")
        .flag('C', "canonical", "Canonical hex+ASCII display")
        .flag('b', "one-byte-octal", "One-byte octal display")
        .flag('c', "one-byte-char", "One-byte character display")
        .flag('d', "two-bytes-decimal", "Two-byte decimal display")
        .flag('o', "two-bytes-octal", "Two-byte octal display")
        .flag('x', "two-bytes-hex", "Two-byte hexadecimal display")
        .flag('v', "no-squeezing", "Output identical lines")
        .option(
            'n',
            "length",
            "LENGTH",
            "Interpret only LENGTH bytes of input",
        )
        .option(
            's',
            "skip",
            "OFFSET",
            "Skip OFFSET bytes from the beginning",
        )
        .positional(
            "FILE",
            "Input files (default: standard input)",
            0,
            usize::MAX,
        );
    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let mode = match matches.last_of(&[
        "canonical",
        "one-byte-octal",
        "one-byte-char",
        "two-bytes-decimal",
        "two-bytes-octal",
        "two-bytes-hex",
    ]) {
        Some("canonical") => HexMode::Canonical,
        Some("one-byte-octal") => HexMode::OneOctal,
        Some("one-byte-char") => HexMode::OneChar,
        Some("two-bytes-decimal") => HexMode::TwoDec,
        Some("two-bytes-octal") => HexMode::TwoOctal,
        _ => HexMode::TwoHex,
    };
    let no_squeeze = matches.flag("no-squeezing");
    let skip = match matches.value("skip") {
        Some(v) => match parse_count(v) {
            Some(n) => n,
            None => return usage("hexdump", format_args!("invalid skip offset {}", quote(v))),
        },
        None => 0,
    };
    let limit = match matches.value("length") {
        Some(v) => match parse_count(v) {
            Some(n) => Some(n),
            None => return usage("hexdump", format_args!("invalid length {}", quote(v))),
        },
        None => None,
    };

    let files = input::or_stdin(matches.positionals());
    let mut stream = MultiStream::new("hexdump", &files, limit);
    if skip > 0 && !stream.skip(skip) {
        return 1;
    }

    let mut offset = skip;
    let mut line = [0u8; 16];
    let mut prev: Option<Vec<u8>> = None;
    let mut squeezed = false;
    let mut any_bytes = false;
    let mut out = String::with_capacity(8 * 1024);

    loop {
        let n = stream.fill_line(&mut line);
        if n == 0 {
            break;
        }
        any_bytes = true;
        let cur = &line[..n];
        if !no_squeeze && n == 16 && prev.as_deref() == Some(cur) {
            if !squeezed {
                out.push_str("*\n");
                squeezed = true;
            }
        } else {
            squeezed = false;
            prev = Some(cur.to_vec());
            format_hexdump_line(&mut out, mode, offset, cur);
        }
        offset = offset.wrapping_add(n as u64);
        if out.len() >= 8 * 1024 {
            put(out.as_bytes());
            out.clear();
        }
    }

    if any_bytes {
        if mode == HexMode::Canonical {
            let _ = writeln!(out, "{offset:08x}");
        } else {
            let _ = writeln!(out, "{offset:07x}");
        }
    }
    if !out.is_empty() {
        put(out.as_bytes());
    }
    i32::from(stream.failed)
}

fn format_hexdump_line(out: &mut String, mode: HexMode, offset: u64, data: &[u8]) {
    match mode {
        HexMode::Canonical => {
            let _ = write!(out, "{offset:08x}  ");
            for i in 0..16 {
                if i == 8 {
                    out.push(' ');
                }
                if i < data.len() {
                    let _ = write!(out, "{:02x} ", data[i]);
                } else {
                    out.push_str("   ");
                }
            }
            out.push_str(" |");
            for &b in data {
                if (0x20..=0x7e).contains(&b) {
                    out.push(char::from(b));
                } else {
                    out.push('.');
                }
            }
            out.push_str("|\n");
        }
        HexMode::OneOctal => {
            let _ = write!(out, "{offset:07x}");
            for &b in data {
                let _ = write!(out, " {b:03o}");
            }
            out.push('\n');
        }
        HexMode::OneChar => {
            let _ = write!(out, "{offset:07x}");
            for &b in data {
                let tok = od_c_char(b);
                let _ = write!(out, " {tok:>3}");
            }
            out.push('\n');
        }
        HexMode::TwoHex | HexMode::TwoDec | HexMode::TwoOctal => {
            let _ = write!(out, "{offset:07x}");
            for chunk in data.chunks(2) {
                let lo = chunk[0];
                let hi = chunk.get(1).copied().unwrap_or(0);
                let val = u16::from_le_bytes([lo, hi]);
                match mode {
                    HexMode::TwoHex => {
                        let _ = write!(out, "    {val:04x}");
                    }
                    HexMode::TwoDec => {
                        let _ = write!(out, "   {val:05}");
                    }
                    HexMode::TwoOctal => {
                        let _ = write!(out, "  {val:06o}");
                    }
                    _ => {}
                }
            }
            out.push('\n');
        }
    }
}

#[derive(Clone, Copy)]
enum AddrRadix {
    Octal,
    Decimal,
    Hex,
    None,
}

#[derive(Clone, Copy)]
enum OdKind {
    Named,
    Char,
    Signed(usize),
    Unsigned(usize),
    Octal(usize),
    Hex(usize),
    Float(usize),
}

#[derive(Clone, Copy)]
struct OdFormat {
    kind: OdKind,
    show_ascii: bool,
}

fn parse_od_type_spec(spec: &str) -> Result<Vec<OdFormat>, String> {
    let bytes = spec.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    while i < bytes.len() {
        let c = bytes[i];
        i += 1;
        let kind = match c {
            b'a' => OdKind::Named,
            b'c' => OdKind::Char,
            b'd' | b'u' | b'o' | b'x' => {
                let size = if let Some(&s) = bytes.get(i) {
                    match s {
                        b'1' | b'C' => {
                            i += 1;
                            1
                        }
                        b'2' | b'S' => {
                            i += 1;
                            2
                        }
                        b'4' | b'I' => {
                            i += 1;
                            4
                        }
                        b'8' | b'L' => {
                            i += 1;
                            8
                        }
                        _ => 4,
                    }
                } else {
                    4
                };
                match c {
                    b'd' => OdKind::Signed(size),
                    b'u' => OdKind::Unsigned(size),
                    b'o' => OdKind::Octal(size),
                    b'x' => OdKind::Hex(size),
                    _ => unreachable!(),
                }
            }
            b'f' => {
                let size = if let Some(&s) = bytes.get(i) {
                    match s {
                        b'4' | b'F' => {
                            i += 1;
                            4
                        }
                        b'8' | b'D' | b'L' => {
                            i += 1;
                            8
                        }
                        _ => 4,
                    }
                } else {
                    4
                };
                OdKind::Float(size)
            }
            _ => return Err(format!("invalid type string {}", quote(spec))),
        };
        let show_ascii = if bytes.get(i) == Some(&b'z') {
            i += 1;
            true
        } else {
            false
        };
        out.push(OdFormat { kind, show_ascii });
    }
    if out.is_empty() {
        return Err(format!("invalid type string {}", quote(spec)));
    }
    Ok(out)
}

fn od_named_char(b: u8) -> &'static str {
    const NAMES: [&str; 33] = [
        "nul", "soh", "stx", "etx", "eot", "enq", "ack", "bel", "bs", "ht", "nl", "vt", "ff", "cr",
        "so", "si", "dle", "dc1", "dc2", "dc3", "dc4", "nak", "syn", "etb", "can", "em", "sub",
        "esc", "fs", "gs", "rs", "us", "sp",
    ];
    let b7 = b & 0x7f;
    if (b7 as usize) < NAMES.len() {
        NAMES[b7 as usize]
    } else if b7 == 0x7f {
        "del"
    } else {
        ""
    }
}

fn od_c_char(b: u8) -> String {
    match b {
        0 => String::from("\\0"),
        7 => String::from("\\a"),
        8 => String::from("\\b"),
        9 => String::from("\\t"),
        10 => String::from("\\n"),
        11 => String::from("\\v"),
        12 => String::from("\\f"),
        13 => String::from("\\r"),
        0x20..=0x7e => String::from(char::from(b)),
        _ => format!("{b:03o}"),
    }
}

/// The `od` command.
pub fn od(args: &[String]) -> i32 {
    let command = Command::new("od")
        .about(
            "Write an unambiguous representation of FILE, or standard input, to standard output.",
        )
        .option(
            'A',
            "address-radix",
            "RADIX",
            "Output format for file offsets: d, o, x, or n",
        )
        .option('j', "skip-bytes", "BYTES", "Skip BYTES input bytes first")
        .option(
            'N',
            "read-bytes",
            "BYTES",
            "Limit dump to BYTES input bytes",
        )
        .option('t', "format", "TYPE", "Select output format or formats")
        .flag(
            'v',
            "output-duplicates",
            "Do not use * to mark line suppression",
        )
        .optional_value(
            'w',
            "width",
            "BYTES",
            "Output BYTES bytes per output line (default 16)",
        )
        .flag('a', "", "Same as -t a (named characters)")
        .flag('b', "", "Same as -t o1 (octal bytes)")
        .flag('c', "", "Same as -t c (ASCII / backslash escapes)")
        .flag('d', "", "Same as -t u2 (unsigned decimal 2-byte units)")
        .flag('f', "", "Same as -t f4 (single-precision floats)")
        .flag('i', "", "Same as -t d4 (decimal 4-byte integers)")
        .flag('l', "", "Same as -t d8 (decimal 8-byte integers)")
        .flag('o', "", "Same as -t o2 (octal 2-byte units)")
        .flag('s', "", "Same as -t d2 (decimal 2-byte integers)")
        .flag('x', "", "Same as -t x2 (hexadecimal 2-byte units)")
        .positional(
            "FILE",
            "Input files (default: standard input)",
            0,
            usize::MAX,
        );
    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let radix = match matches.value("address-radix").unwrap_or("o") {
        "o" => AddrRadix::Octal,
        "d" => AddrRadix::Decimal,
        "x" => AddrRadix::Hex,
        "n" => AddrRadix::None,
        other => {
            return usage(
                "od",
                format_args!("invalid output address radix {}", quote(other)),
            );
        }
    };
    let skip = match matches.value("skip-bytes") {
        Some(v) => match parse_count(v) {
            Some(n) => n,
            None => return usage("od", format_args!("invalid skip count {}", quote(v))),
        },
        None => 0,
    };
    let limit = match matches.value("read-bytes") {
        Some(v) => match parse_count(v) {
            Some(n) => Some(n),
            None => return usage("od", format_args!("invalid read count {}", quote(v))),
        },
        None => None,
    };
    let width: usize = if matches.flag("width") {
        match matches.value("width") {
            Some(v) => match v.parse::<usize>() {
                Ok(n) if n > 0 && n <= 65536 => n,
                _ => return usage("od", format_args!("invalid width {}", quote(v))),
            },
            None => 32,
        }
    } else {
        16
    };
    let output_duplicates = matches.flag("output-duplicates");

    let mut formats = Vec::new();
    for (opt, val) in matches.in_order() {
        match opt.as_str() {
            "format" => {
                if let Some(spec) = val {
                    match parse_od_type_spec(spec) {
                        Ok(fs) => formats.extend(fs),
                        Err(e) => return usage("od", e),
                    }
                }
            }
            "a" => formats.push(OdFormat {
                kind: OdKind::Named,
                show_ascii: false,
            }),
            "b" => formats.push(OdFormat {
                kind: OdKind::Octal(1),
                show_ascii: false,
            }),
            "c" => formats.push(OdFormat {
                kind: OdKind::Char,
                show_ascii: false,
            }),
            "d" => formats.push(OdFormat {
                kind: OdKind::Unsigned(2),
                show_ascii: false,
            }),
            "f" => formats.push(OdFormat {
                kind: OdKind::Float(4),
                show_ascii: false,
            }),
            "i" => formats.push(OdFormat {
                kind: OdKind::Signed(4),
                show_ascii: false,
            }),
            "l" => formats.push(OdFormat {
                kind: OdKind::Signed(8),
                show_ascii: false,
            }),
            "o" => formats.push(OdFormat {
                kind: OdKind::Octal(2),
                show_ascii: false,
            }),
            "s" => formats.push(OdFormat {
                kind: OdKind::Signed(2),
                show_ascii: false,
            }),
            "x" => formats.push(OdFormat {
                kind: OdKind::Hex(2),
                show_ascii: false,
            }),
            _ => {}
        }
    }
    if formats.is_empty() {
        formats.push(OdFormat {
            kind: OdKind::Octal(2),
            show_ascii: false,
        });
    }

    let files = input::or_stdin(matches.positionals());
    let mut stream = MultiStream::new("od", &files, limit);
    if skip > 0 && !stream.skip(skip) {
        return 1;
    }

    let mut offset = skip;
    let mut line = vec![0u8; width];
    let mut prev: Option<Vec<u8>> = None;
    let mut squeezed = false;
    let mut out = String::with_capacity(8 * 1024);

    loop {
        let n = stream.fill_line(&mut line);
        if n == 0 {
            break;
        }
        let cur = &line[..n];
        if !output_duplicates && n == width && prev.as_deref() == Some(cur) {
            if !squeezed {
                out.push_str("*\n");
                squeezed = true;
            }
        } else {
            squeezed = false;
            prev = Some(cur.to_vec());
            format_od_line(&mut out, radix, offset, cur, width, &formats);
        }
        offset = offset.wrapping_add(n as u64);
        if out.len() >= 8 * 1024 {
            put(out.as_bytes());
            out.clear();
        }
    }

    match radix {
        AddrRadix::Octal => {
            let _ = writeln!(out, "{offset:07o}");
        }
        AddrRadix::Decimal => {
            let _ = writeln!(out, "{offset:07}");
        }
        AddrRadix::Hex => {
            let _ = writeln!(out, "{offset:06x}");
        }
        AddrRadix::None => {}
    }
    if !out.is_empty() {
        put(out.as_bytes());
    }
    i32::from(stream.failed)
}

fn od_addr_width(radix: AddrRadix) -> usize {
    match radix {
        AddrRadix::Octal | AddrRadix::Decimal => 7,
        AddrRadix::Hex => 6,
        AddrRadix::None => 0,
    }
}

fn od_alignment(formats: &[OdFormat]) -> (usize, usize) {
    let lcm_bytes = formats
        .iter()
        .map(|f| od_field_width(f.kind).0)
        .max()
        .unwrap_or(1);
    let block_cols = formats
        .iter()
        .map(|f| {
            let (unit, cell) = od_field_width(f.kind);
            (lcm_bytes / unit) * cell
        })
        .max()
        .unwrap_or(1);
    (lcm_bytes, block_cols)
}

fn format_od_line(
    out: &mut String,
    radix: AddrRadix,
    offset: u64,
    data: &[u8],
    line_width: usize,
    formats: &[OdFormat],
) {
    let aw = od_addr_width(radix);
    let (lcm_bytes, block_cols) = od_alignment(formats);
    for (fi, fmt) in formats.iter().enumerate() {
        if fi == 0 {
            match radix {
                AddrRadix::Octal => {
                    let _ = write!(out, "{offset:07o}");
                }
                AddrRadix::Decimal => {
                    let _ = write!(out, "{offset:07}");
                }
                AddrRadix::Hex => {
                    let _ = write!(out, "{offset:06x}");
                }
                AddrRadix::None => {}
            }
        } else {
            for _ in 0..aw {
                out.push(' ');
            }
        }
        let body_start = out.len();
        format_od_fields(out, fmt.kind, data, lcm_bytes, block_cols);
        if fmt.show_ascii {
            // Align `>ascii<` to a full line's aligned field width.
            let full_len = line_width.div_ceil(lcm_bytes) * block_cols;
            let used = out.len() - body_start;
            for _ in used..full_len {
                out.push(' ');
            }
            out.push_str("  >");
            for &b in data {
                if (0x20..=0x7e).contains(&b) {
                    out.push(char::from(b));
                } else {
                    out.push('.');
                }
            }
            out.push('<');
        }
        out.push('\n');
    }
}

fn od_field_width(kind: OdKind) -> (usize, usize) {
    match kind {
        OdKind::Named | OdKind::Char => (1, 4),
        OdKind::Octal(1) => (1, 4),
        OdKind::Octal(2) => (2, 7),
        OdKind::Octal(4) => (4, 12),
        OdKind::Octal(_) => (8, 23),
        OdKind::Hex(1) => (1, 3),
        OdKind::Hex(2) => (2, 5),
        OdKind::Hex(4) => (4, 9),
        OdKind::Hex(_) => (8, 17),
        OdKind::Unsigned(1) => (1, 4),
        OdKind::Unsigned(2) => (2, 6),
        OdKind::Unsigned(4) => (4, 11),
        OdKind::Unsigned(_) => (8, 21),
        OdKind::Signed(1) => (1, 5),
        OdKind::Signed(2) => (2, 7),
        OdKind::Signed(4) => (4, 12),
        OdKind::Signed(_) => (8, 21),
        OdKind::Float(4) => (4, 15),
        OdKind::Float(_) => (8, 24),
    }
}

fn read_le_bytes(chunk: &[u8]) -> [u8; 8] {
    let mut b = [0u8; 8];
    b[..chunk.len().min(8)].copy_from_slice(&chunk[..chunk.len().min(8)]);
    b
}

fn format_od_fields(
    out: &mut String,
    kind: OdKind,
    data: &[u8],
    lcm_bytes: usize,
    block_cols: usize,
) {
    let (unit, cell) = od_field_width(kind);
    let inner = cell - 1;
    let items_per_block = (lcm_bytes / unit).max(1);
    for (idx, chunk) in data.chunks(unit).enumerate() {
        let pos = idx % items_per_block;
        let slot =
            ((pos + 1) * block_cols) / items_per_block - (pos * block_cols) / items_per_block;
        for _ in 0..slot.saturating_sub(cell) {
            out.push(' ');
        }
        let b = read_le_bytes(chunk);
        match kind {
            OdKind::Named => {
                let s = od_named_char(b[0]);
                if s.is_empty() {
                    let _ = write!(out, " {:>inner$}", char::from(b[0] & 0x7f));
                } else {
                    let _ = write!(out, " {s:>inner$}");
                }
            }
            OdKind::Char => {
                let s = od_c_char(b[0]);
                let _ = write!(out, " {s:>inner$}");
            }
            OdKind::Octal(1) => {
                let _ = write!(out, " {:03o}", b[0]);
            }
            OdKind::Octal(2) => {
                let v = u16::from_le_bytes([b[0], b[1]]);
                let _ = write!(out, " {v:06o}");
            }
            OdKind::Octal(4) => {
                let v = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                let _ = write!(out, " {v:011o}");
            }
            OdKind::Octal(_) => {
                let v = u64::from_le_bytes(b);
                let _ = write!(out, " {v:022o}");
            }
            OdKind::Hex(1) => {
                let _ = write!(out, " {:02x}", b[0]);
            }
            OdKind::Hex(2) => {
                let v = u16::from_le_bytes([b[0], b[1]]);
                let _ = write!(out, " {v:04x}");
            }
            OdKind::Hex(4) => {
                let v = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                let _ = write!(out, " {v:08x}");
            }
            OdKind::Hex(_) => {
                let v = u64::from_le_bytes(b);
                let _ = write!(out, " {v:016x}");
            }
            OdKind::Unsigned(1) => {
                let _ = write!(out, " {:>inner$}", b[0]);
            }
            OdKind::Unsigned(2) => {
                let v = u16::from_le_bytes([b[0], b[1]]);
                let _ = write!(out, " {v:>inner$}");
            }
            OdKind::Unsigned(4) => {
                let v = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                let _ = write!(out, " {v:>inner$}");
            }
            OdKind::Unsigned(_) => {
                let v = u64::from_le_bytes(b);
                let _ = write!(out, " {v:>inner$}");
            }
            OdKind::Signed(1) => {
                let _ = write!(out, " {:>inner$}", b[0] as i8);
            }
            OdKind::Signed(2) => {
                let v = i16::from_le_bytes([b[0], b[1]]);
                let _ = write!(out, " {v:>inner$}");
            }
            OdKind::Signed(4) => {
                let v = i32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                let _ = write!(out, " {v:>inner$}");
            }
            OdKind::Signed(_) => {
                let v = i64::from_le_bytes(b);
                let _ = write!(out, " {v:>inner$}");
            }
            OdKind::Float(4) => {
                let v = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                let _ = write!(out, " {v:>inner$}");
            }
            OdKind::Float(_) => {
                let v = f64::from_le_bytes(b);
                let _ = write!(out, " {v:>inner$}");
            }
        }
    }
}

#[derive(Clone, Copy)]
enum StringsEncoding {
    Ascii7,
    Ascii8,
    Utf16Be,
    Utf16Le,
    Utf32Be,
    Utf32Le,
}

impl StringsEncoding {
    fn unit_size(self) -> usize {
        match self {
            StringsEncoding::Ascii7 | StringsEncoding::Ascii8 => 1,
            StringsEncoding::Utf16Be | StringsEncoding::Utf16Le => 2,
            StringsEncoding::Utf32Be | StringsEncoding::Utf32Le => 4,
        }
    }

    fn printable(self, bytes: &[u8]) -> Option<u8> {
        let code: u32 = match self {
            StringsEncoding::Ascii7 => {
                let b = bytes[0];
                return ((0x20..=0x7e).contains(&b) || b == b'\t').then_some(b);
            }
            StringsEncoding::Ascii8 => {
                let b = bytes[0];
                return ((0x20..=0x7e).contains(&b) || b == b'\t' || b >= 0x80).then_some(b);
            }
            StringsEncoding::Utf16Be => u32::from(u16::from_be_bytes([bytes[0], bytes[1]])),
            StringsEncoding::Utf16Le => u32::from(u16::from_le_bytes([bytes[0], bytes[1]])),
            StringsEncoding::Utf32Be => {
                u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
            }
            StringsEncoding::Utf32Le => {
                u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
            }
        };
        if (0x20..=0x7e).contains(&code) || code == u32::from(b'\t') {
            Some(code as u8)
        } else {
            None
        }
    }
}

/// The `strings` command.
pub fn strings(args: &[String]) -> i32 {
    // Support traditional `-NUMBER` shorthand before `--`, without rewriting option values.
    let mut normalized = Vec::with_capacity(args.len());
    let mut after_dd = false;
    let mut takes_value = false;
    for arg in args {
        if after_dd {
            normalized.push(arg.clone());
            continue;
        }
        if takes_value {
            takes_value = false;
            normalized.push(arg.clone());
            continue;
        }
        if arg == "--" {
            after_dd = true;
            normalized.push(arg.clone());
            continue;
        }
        if let Some(digits) = arg.strip_prefix('-')
            && !digits.is_empty()
            && digits.bytes().all(|b| b.is_ascii_digit())
        {
            normalized.push(String::from("-n"));
            normalized.push(String::from(digits));
            continue;
        }
        if matches!(
            arg.as_str(),
            "--bytes" | "--radix" | "--encoding" | "--output-separator"
        ) {
            takes_value = true;
        } else if let Some(short) = arg.strip_prefix('-')
            && !short.starts_with('-')
            && !short.is_empty()
        {
            let mut chars = short.chars();
            while let Some(c) = chars.next() {
                if matches!(c, 'n' | 't' | 'e' | 's') {
                    if chars.as_str().is_empty() {
                        takes_value = true;
                    }
                    break;
                }
            }
        }
        normalized.push(arg.clone());
    }

    let command = Command::new("strings")
        .about("Print the sequences of printable characters in files.")
        .flag('a', "all", "Scan the entire file (default)")
        .flag(
            'f',
            "print-file-name",
            "Print the name of the file before each string",
        )
        .option(
            'n',
            "bytes",
            "MIN-LEN",
            "Locate and print any sequence of at least MIN-LEN characters (default 4)",
        )
        .option(
            't',
            "radix",
            "FORMAT",
            "Print the location of the string in base o, d, or x",
        )
        .flag('o', "", "Alias for -t o (octal offset)")
        .option(
            'e',
            "encoding",
            "ENC",
            "Select character size and endianness: s, S, b, l, B, L",
        )
        .option(
            's',
            "output-separator",
            "STRING",
            "String used to separate strings in output (default newline)",
        )
        .positional(
            "FILE",
            "Input files (default: standard input)",
            0,
            usize::MAX,
        );
    let matches = match options(&command, &normalized) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let min_len: usize = match matches.value("bytes") {
        Some(v) => match v.parse::<usize>() {
            Ok(n) if n >= 1 => n,
            _ => {
                return usage(
                    "strings",
                    format_args!("invalid minimum string length {}", quote(v)),
                );
            }
        },
        None => 4,
    };
    let radix = if let Some(r) = matches.value("radix") {
        match r {
            "o" => Some(AddrRadix::Octal),
            "d" => Some(AddrRadix::Decimal),
            "x" => Some(AddrRadix::Hex),
            _ => return usage("strings", format_args!("invalid radix {}", quote(r))),
        }
    } else if matches.flag("o") {
        Some(AddrRadix::Octal)
    } else {
        None
    };
    let encoding = match matches.value("encoding").unwrap_or("s") {
        "s" => StringsEncoding::Ascii7,
        "S" => StringsEncoding::Ascii8,
        "b" => StringsEncoding::Utf16Be,
        "l" => StringsEncoding::Utf16Le,
        "B" => StringsEncoding::Utf32Be,
        "L" => StringsEncoding::Utf32Le,
        other => return usage("strings", format_args!("invalid encoding {}", quote(other))),
    };
    let print_name = matches.flag("print-file-name");
    let sep = matches.value("output-separator").unwrap_or("\n");

    let files = input::or_stdin(matches.positionals());
    let mut failed = false;
    for file in &files {
        let display = if file == "-" {
            "{standard input}"
        } else {
            file
        };
        let mut reader = match input::open(file) {
            Ok(r) => r,
            Err(e) => {
                warn!("strings", "{file}: {e}");
                failed = true;
                continue;
            }
        };
        if let Err(e) = scan_strings(
            &mut reader,
            display,
            print_name,
            min_len,
            radix,
            encoding,
            sep,
        ) {
            warn!("strings", "{file}: {e}");
            failed = true;
        }
    }
    i32::from(failed)
}

fn scan_strings(
    reader: &mut impl Read,
    display: &str,
    print_name: bool,
    min_len: usize,
    radix: Option<AddrRadix>,
    encoding: StringsEncoding,
    sep: &str,
) -> Result<(), Errno> {
    let unit = encoding.unit_size();
    let mut in_buf = vec![0u8; BLOCK];
    let mut out = Vec::with_capacity(8 * 1024);
    let mut pending = Vec::with_capacity(min_len.min(4096));
    let mut in_run = false;
    let mut run_offset = 0u64;
    let mut offset = 0u64;
    let mut unit_buf = [0u8; 4];
    let mut unit_len = 0usize;

    let emit_prefix = |out: &mut Vec<u8>, off: u64| {
        if print_name {
            out.extend_from_slice(display.as_bytes());
            out.extend_from_slice(b": ");
        }
        if let Some(r) = radix {
            let mut s = String::new();
            match r {
                AddrRadix::Octal => {
                    let _ = write!(s, "{off:7o} ");
                }
                AddrRadix::Decimal => {
                    let _ = write!(s, "{off:7} ");
                }
                AddrRadix::Hex => {
                    let _ = write!(s, "{off:7x} ");
                }
                AddrRadix::None => {}
            }
            out.extend_from_slice(s.as_bytes());
        }
    };

    loop {
        let n = match reader.read(&mut in_buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(Errno::EINTR) => continue,
            Err(e) => return Err(e),
        };
        for &byte in &in_buf[..n] {
            unit_buf[unit_len] = byte;
            unit_len += 1;
            if unit_len < unit {
                continue;
            }
            let cur_off = offset;
            offset += unit as u64;
            unit_len = 0;

            if let Some(ch) = encoding.printable(&unit_buf[..unit]) {
                if in_run {
                    out.push(ch);
                    if out.len() >= 8 * 1024 {
                        put(&out);
                        out.clear();
                    }
                } else {
                    if pending.is_empty() {
                        run_offset = cur_off;
                    }
                    pending.push(ch);
                    if pending.len() >= min_len {
                        emit_prefix(&mut out, run_offset);
                        out.extend_from_slice(&pending);
                        pending.clear();
                        in_run = true;
                    }
                }
            } else {
                if in_run {
                    out.extend_from_slice(sep.as_bytes());
                    in_run = false;
                    if out.len() >= 8 * 1024 {
                        put(&out);
                        out.clear();
                    }
                }
                pending.clear();
            }
        }
    }

    if in_run {
        out.extend_from_slice(sep.as_bytes());
    }
    if !out.is_empty() {
        put(&out);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hexdump_canonical_formatting() {
        let mut out = String::new();
        format_hexdump_line(&mut out, HexMode::Canonical, 0, b"Hello, world!\n");
        assert_eq!(
            out,
            "00000000  48 65 6c 6c 6f 2c 20 77  6f 72 6c 64 21 0a        |Hello, world!.|\n"
        );
    }

    #[test]
    fn od_type_spec_parsing() {
        let parsed = parse_od_type_spec("x1z").unwrap();
        assert_eq!(parsed.len(), 1);
        assert!(parsed[0].show_ascii);
        assert!(parse_od_type_spec("q").is_err());
    }

    #[test]
    fn help_flags_return_zero() {
        for f in [base64, hexdump, od, strings] {
            assert_eq!(f(&[String::from("--help")]), 0);
        }
    }
}
