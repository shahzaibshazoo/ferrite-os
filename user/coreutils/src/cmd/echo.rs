//! `echo` and `printf`: print text and formatted values.

use core::fmt::Write as _;

use fe_ulib::prelude::*;
use fe_util::text::shell;

use crate::util::{help_only, put, usage, warn};

const ECHO_HELP: &str = "\
Usage: echo [OPTION]... [STRING]...
Write each STRING to standard output, separated by a space.

Options:
  -n          Do not output the trailing newline
  -e          Enable interpretation of backslash escapes
  -E          Disable interpretation of backslash escapes (default)
      --help  Show this help and exit
";

const PRINTF_HELP: &str = "\
Usage: printf FORMAT [ARGUMENT]...
Print ARGUMENT(s) according to FORMAT.

FORMAT interprets backslash escapes and % conversions:
  %% %b %c %d %i %u %o %x %X %f %F %e %E %g %G %q %s

Options:
      --help  Show this help and exit
";

/// Maximum field width or precision accepted by `printf` to bound memory use.
const MAX_WIDTH: usize = 1_000_000;

/// The `echo` command.
pub fn echo(args: &[String]) -> i32 {
    if help_only(args, ECHO_HELP) {
        return 0;
    }
    let mut newline = true;
    let mut escapes = false;
    let mut start = 0;

    while start < args.len() {
        let arg = &args[start];
        let Some(rest) = arg.strip_prefix('-') else {
            break;
        };
        if rest.is_empty() || !rest.bytes().all(|b| matches!(b, b'n' | b'e' | b'E')) {
            break;
        }
        for b in rest.bytes() {
            match b {
                b'n' => newline = false,
                b'e' => escapes = true,
                b'E' => escapes = false,
                _ => {}
            }
        }
        start += 1;
    }

    let mut out = Vec::new();
    for (idx, arg) in args[start..].iter().enumerate() {
        if idx > 0 {
            out.push(b' ');
        }
        if escapes {
            let un = shell::unescape(arg);
            out.extend_from_slice(&un.bytes);
            if un.stop {
                newline = false;
                break;
            }
        } else {
            out.extend_from_slice(arg.as_bytes());
        }
    }
    if newline {
        out.push(b'\n');
    }
    put(&out);
    0
}

/// The `printf` command.
pub fn printf(args: &[String]) -> i32 {
    if help_only(args, PRINTF_HELP) {
        return 0;
    }
    let args = if args.first().map(String::as_str) == Some("--") {
        &args[1..]
    } else {
        args
    };
    let Some((fmt, vals)) = args.split_first() else {
        return usage("printf", "missing operand");
    };

    let mut out = Vec::new();
    let mut exit_code = 0;
    let mut idx = 0usize;

    loop {
        let start_idx = idx;
        let mut flush = |buf: &mut Vec<u8>| {
            if buf.len() >= 8 * 1024 {
                put(buf);
                buf.clear();
            }
        };
        let stopped = match format_once(fmt, vals, &mut idx, &mut out, &mut exit_code, &mut flush) {
            Ok(stop) => stop,
            Err(msg) => {
                if !out.is_empty() {
                    put(&out);
                }
                warn!("printf", "{msg}");
                return 1;
            }
        };
        if !out.is_empty() {
            put(&out);
            out.clear();
        }
        if stopped || idx >= vals.len() || idx == start_idx {
            break;
        }
    }

    exit_code
}

/// Read up to `max` digits in `base` from `bytes[*pos..]`.
fn take_digits(bytes: &[u8], pos: &mut usize, base: u32, max: usize) -> Option<u32> {
    let mut val = None;
    for _ in 0..max {
        let Some(&b) = bytes.get(*pos) else {
            break;
        };
        let Some(d) = char::from(b).to_digit(base) else {
            break;
        };
        val = Some(val.unwrap_or(0u32).wrapping_mul(base).wrapping_add(d));
        *pos += 1;
    }
    val
}

/// Interpret one escape after `\` in a `printf` format string (`in_b == false`)
/// or `%b` argument (`in_b == true`). Returns `true` if `\c` stopped output.
fn push_escape(
    bytes: &[u8],
    pos: &mut usize,
    in_b: bool,
    out: &mut Vec<u8>,
) -> Result<bool, String> {
    let Some(&b) = bytes.get(*pos) else {
        out.push(b'\\');
        return Ok(false);
    };
    *pos += 1;
    match b {
        b'\\' => out.push(b'\\'),
        b'"' => out.push(b'"'),
        b'\'' => out.push(b'\''),
        b'a' => out.push(7),
        b'b' => out.push(8),
        b'e' => out.push(27),
        b'f' => out.push(12),
        b'n' => out.push(b'\n'),
        b'r' => out.push(b'\r'),
        b't' => out.push(b'\t'),
        b'v' => out.push(11),
        b'c' => return Ok(true),
        b'0' if in_b => {
            let v = take_digits(bytes, pos, 8, 3).unwrap_or(0);
            out.push(v as u8);
        }
        b'0'..=b'7' => {
            *pos -= 1;
            let v = take_digits(bytes, pos, 8, 3).unwrap_or(0);
            out.push(v as u8);
        }
        b'x' => {
            if let Some(v) = take_digits(bytes, pos, 16, 2) {
                out.push(v as u8);
            } else {
                return Err(String::from("missing hexadecimal number in escape"));
            }
        }
        b'u' | b'U' => {
            let digits = if b == b'u' { 4 } else { 8 };
            let start = *pos;
            let v = take_digits(bytes, pos, 16, digits);
            if *pos - start != digits {
                return Err(String::from("incomplete universal character name"));
            }
            let ch = v
                .and_then(char::from_u32)
                .ok_or_else(|| String::from("invalid universal character name"))?;
            let mut buf = [0u8; 4];
            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
        }
        other => {
            out.push(b'\\');
            out.push(other);
        }
    }
    Ok(false)
}

#[derive(Default)]
struct FmtSpec {
    left: bool,
    plus: bool,
    space: bool,
    alt: bool,
    zero: bool,
    width: Option<usize>,
    prec: Option<usize>,
}

fn next_arg<'a>(vals: &'a [String], idx: &mut usize) -> &'a str {
    let val = vals.get(*idx).map_or("", String::as_str);
    if *idx < vals.len() {
        *idx += 1;
    }
    val
}

fn parse_signed(s: &str, exit_code: &mut i32) -> i64 {
    if s.is_empty() {
        return 0;
    }
    if let Some(rest) = s.strip_prefix('\'').or_else(|| s.strip_prefix('"'))
        && let Some(ch) = rest.chars().next()
    {
        return i64::from(ch as u32);
    }
    let trimmed = s.trim_start();
    let (neg, body) = if let Some(r) = trimmed.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = trimmed.strip_prefix('+') {
        (false, r)
    } else {
        (false, trimmed)
    };
    let parsed = parse_radix_u128(body);
    match parsed {
        Some((mag, rest)) => {
            if !rest.is_empty() {
                warn!("printf", "'{}': value not completely converted", s);
                *exit_code = 1;
            }
            if neg {
                if mag > (i64::MAX as u128) + 1 {
                    warn!("printf", "'{}': numerical result out of range", s);
                    *exit_code = 1;
                    i64::MIN
                } else {
                    (mag as i128).wrapping_neg() as i64
                }
            } else if mag > i64::MAX as u128 {
                warn!("printf", "'{}': numerical result out of range", s);
                *exit_code = 1;
                i64::MAX
            } else {
                mag as i64
            }
        }
        None => {
            warn!("printf", "'{}': expected a numeric value", s);
            *exit_code = 1;
            0
        }
    }
}

fn parse_unsigned(s: &str, exit_code: &mut i32) -> u64 {
    if s.is_empty() {
        return 0;
    }
    if let Some(rest) = s.strip_prefix('\'').or_else(|| s.strip_prefix('"'))
        && let Some(ch) = rest.chars().next()
    {
        return u64::from(ch as u32);
    }
    let trimmed = s.trim_start();
    let (neg, body) = if let Some(r) = trimmed.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = trimmed.strip_prefix('+') {
        (false, r)
    } else {
        (false, trimmed)
    };
    match parse_radix_u128(body) {
        Some((mag, rest)) => {
            if !rest.is_empty() {
                warn!("printf", "'{}': value not completely converted", s);
                *exit_code = 1;
            }
            if mag > u64::MAX as u128 {
                warn!("printf", "'{}': numerical result out of range", s);
                *exit_code = 1;
                return u64::MAX;
            }
            let u = mag as u64;
            if neg { u.wrapping_neg() } else { u }
        }
        None => {
            warn!("printf", "'{}': expected a numeric value", s);
            *exit_code = 1;
            0
        }
    }
}

/// Parse an unsigned C-style integer prefix (hex `0x`, octal `0`, or decimal).
fn parse_radix_u128(s: &str) -> Option<(u128, &str)> {
    let (radix, digits) = if let Some(r) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        (16u32, r)
    } else if s.starts_with('0') && s.len() > 1 && s.as_bytes()[1].is_ascii_digit() {
        (8u32, &s[1..])
    } else {
        (10u32, s)
    };
    let mut end = 0;
    let mut val = 0u128;
    let mut overflow = false;
    for (i, b) in digits.bytes().enumerate() {
        let Some(d) = char::from(b).to_digit(radix) else {
            break;
        };
        end = i + 1;
        match val
            .checked_mul(u128::from(radix))
            .and_then(|v| v.checked_add(u128::from(d)))
        {
            Some(v) => val = v,
            None => overflow = true,
        }
    }
    if end == 0 {
        if radix == 16 && s.starts_with('0') {
            return Some((0, &s[1..]));
        }
        return None;
    }
    if overflow {
        val = u128::MAX;
    }
    Some((val, &digits[end..]))
}

fn parse_float(s: &str, exit_code: &mut i32) -> f64 {
    if s.is_empty() {
        return 0.0;
    }
    if let Some(rest) = s.strip_prefix('\'').or_else(|| s.strip_prefix('"'))
        && let Some(ch) = rest.chars().next()
    {
        return f64::from(ch as u32);
    }
    let trimmed = s.trim_start();
    if let Ok(v) = trimmed.parse::<f64>() {
        return v;
    }
    // Try C-style prefix parse for partial numeric values.
    let bytes = trimmed.as_bytes();
    let mut end = 0;
    if bytes.get(end).is_some_and(|&b| b == b'+' || b == b'-') {
        end += 1;
    }
    let mut has_digits = false;
    while bytes.get(end).is_some_and(u8::is_ascii_digit) {
        has_digits = true;
        end += 1;
    }
    if bytes.get(end) == Some(&b'.') {
        end += 1;
        while bytes.get(end).is_some_and(u8::is_ascii_digit) {
            has_digits = true;
            end += 1;
        }
    }
    if has_digits && bytes.get(end).is_some_and(|&b| b == b'e' || b == b'E') {
        let save = end;
        end += 1;
        if bytes.get(end).is_some_and(|&b| b == b'+' || b == b'-') {
            end += 1;
        }
        let exp_start = end;
        while bytes.get(end).is_some_and(u8::is_ascii_digit) {
            end += 1;
        }
        if end == exp_start {
            end = save;
        }
    }
    if has_digits && let Ok(v) = trimmed[..end].parse::<f64>() {
        warn!("printf", "'{}': value not completely converted", s);
        *exit_code = 1;
        return v;
    }
    warn!("printf", "'{}': expected a numeric value", s);
    *exit_code = 1;
    0.0
}

fn pad_bytes(out: &mut Vec<u8>, content: &[u8], width: Option<usize>, left: bool, fill: u8) {
    let w = width.unwrap_or(0);
    let pad = w.saturating_sub(content.len());
    if !left {
        out.extend(core::iter::repeat_n(fill, pad));
    }
    out.extend_from_slice(content);
    if left {
        out.extend(core::iter::repeat_n(b' ', pad));
    }
}

fn format_int_body(out: &mut Vec<u8>, prefix: &str, digits: &str, spec: &FmtSpec, is_zero: bool) {
    let body = if is_zero && spec.prec == Some(0) {
        ""
    } else {
        digits
    };
    let min_digits = spec.prec.unwrap_or(0);
    let zeros = min_digits.saturating_sub(body.len());
    let total = prefix.len() + zeros + body.len();
    let width = spec.width.unwrap_or(0);
    let pad = width.saturating_sub(total);
    let zero_pad = spec.zero && !spec.left && spec.prec.is_none();

    if !spec.left && !zero_pad {
        out.extend(core::iter::repeat_n(b' ', pad));
    }
    out.extend_from_slice(prefix.as_bytes());
    if zero_pad {
        out.extend(core::iter::repeat_n(b'0', pad));
    }
    out.extend(core::iter::repeat_n(b'0', zeros));
    out.extend_from_slice(body.as_bytes());
    if spec.left {
        out.extend(core::iter::repeat_n(b' ', pad));
    }
}

/// Normalize Rust's `{:e}` exponent (`e5`, `e-5`) to POSIX (`e+05`, `e-05`).
fn normalize_exp(s: &str, upper: bool) -> String {
    let Some((mant, exp_str)) = s.split_once('e') else {
        return String::from(s);
    };
    let (sign, digits) = if let Some(r) = exp_str.strip_prefix('-') {
        ('-', r)
    } else if let Some(r) = exp_str.strip_prefix('+') {
        ('+', r)
    } else {
        ('+', exp_str)
    };
    let e_ch = if upper { 'E' } else { 'e' };
    if digits.len() < 2 {
        format!("{mant}{e_ch}{sign}0{digits}")
    } else {
        format!("{mant}{e_ch}{sign}{digits}")
    }
}

fn format_float(out: &mut Vec<u8>, val: f64, conv: u8, spec: &FmtSpec) {
    let upper = matches!(conv, b'E'..=b'G');
    let neg = val.is_sign_negative();
    let sign = if neg {
        "-"
    } else if spec.plus {
        "+"
    } else if spec.space {
        " "
    } else {
        ""
    };

    if val.is_nan() || val.is_infinite() {
        let word = if val.is_nan() {
            if upper { "NAN" } else { "nan" }
        } else if upper {
            "INF"
        } else {
            "inf"
        };
        let mut combined = String::with_capacity(4);
        if !(val.is_nan() && !neg && !spec.plus && !spec.space) {
            combined.push_str(sign);
        }
        combined.push_str(word);
        pad_bytes(out, combined.as_bytes(), spec.width, spec.left, b' ');
        return;
    }

    let abs = val.abs();
    let prec = spec.prec.unwrap_or(6).min(512);
    let mut body = String::new();
    match conv {
        b'f' | b'F' => {
            let _ = write!(body, "{abs:.prec$}");
            if spec.alt && prec == 0 && !body.contains('.') {
                body.push('.');
            }
        }
        b'e' | b'E' => {
            let mut raw = String::new();
            let _ = write!(raw, "{abs:.prec$e}");
            if spec.alt
                && prec == 0
                && let Some((m, e)) = raw.split_once('e')
            {
                raw = format!("{m}.e{e}");
            }
            body = normalize_exp(&raw, upper);
        }
        b'g' | b'G' => {
            let p = prec.max(1);
            let mut sci = String::new();
            let _ = write!(sci, "{abs:.sci_prec$e}", sci_prec = p - 1);
            let exp: i32 = sci
                .split_once('e')
                .and_then(|(_, e)| e.parse().ok())
                .unwrap_or(0);
            if exp < -4 || exp >= p as i32 {
                let (m, e) = sci.split_once('e').unwrap_or((&sci, "0"));
                let mut mant = String::from(m);
                if !spec.alt && mant.contains('.') {
                    while mant.ends_with('0') {
                        mant.pop();
                    }
                    if mant.ends_with('.') {
                        mant.pop();
                    }
                } else if spec.alt && !mant.contains('.') {
                    mant.push('.');
                }
                let raw = format!("{mant}e{e}");
                body = normalize_exp(&raw, upper);
            } else {
                let frac = (p as i32 - 1 - exp).max(0) as usize;
                let _ = write!(body, "{abs:.frac$}");
                if !spec.alt && body.contains('.') {
                    while body.ends_with('0') {
                        body.pop();
                    }
                    if body.ends_with('.') {
                        body.pop();
                    }
                } else if spec.alt && !body.contains('.') {
                    body.push('.');
                }
            }
        }
        _ => {}
    }

    let total = sign.len() + body.len();
    let pad = spec.width.unwrap_or(0).saturating_sub(total);
    let zero_pad = spec.zero && !spec.left;
    if !spec.left && !zero_pad {
        out.extend(core::iter::repeat_n(b' ', pad));
    }
    out.extend_from_slice(sign.as_bytes());
    if zero_pad {
        out.extend(core::iter::repeat_n(b'0', pad));
    }
    out.extend_from_slice(body.as_bytes());
    if spec.left {
        out.extend(core::iter::repeat_n(b' ', pad));
    }
}

fn format_once(
    fmt: &str,
    vals: &[String],
    idx: &mut usize,
    out: &mut Vec<u8>,
    exit_code: &mut i32,
    on_flush: &mut impl FnMut(&mut Vec<u8>),
) -> Result<bool, String> {
    let bytes = fmt.as_bytes();
    let mut pos = 0;

    while pos < bytes.len() {
        match bytes[pos] {
            b'\\' => {
                pos += 1;
                if push_escape(bytes, &mut pos, false, out)? {
                    return Ok(true);
                }
            }
            b'%' => {
                pos += 1;
                if bytes.get(pos) == Some(&b'%') {
                    out.push(b'%');
                    pos += 1;
                    continue;
                }
                let mut spec = FmtSpec::default();
                while let Some(&b) = bytes.get(pos) {
                    match b {
                        b'-' => spec.left = true,
                        b'+' => spec.plus = true,
                        b' ' => spec.space = true,
                        b'#' => spec.alt = true,
                        b'0' => spec.zero = true,
                        _ => break,
                    }
                    pos += 1;
                }
                if bytes.get(pos) == Some(&b'*') {
                    pos += 1;
                    let w = parse_signed(next_arg(vals, idx), exit_code);
                    let abs_w = w.unsigned_abs();
                    if abs_w > MAX_WIDTH as u64 {
                        return Err(format!("invalid field width: {w}"));
                    }
                    if w < 0 {
                        spec.left = true;
                    }
                    spec.width = Some(abs_w as usize);
                } else if bytes.get(pos).is_some_and(u8::is_ascii_digit) {
                    let mut w = 0usize;
                    let mut overflow = false;
                    while let Some(&b) = bytes.get(pos) {
                        if !b.is_ascii_digit() {
                            break;
                        }
                        match w
                            .checked_mul(10)
                            .and_then(|v| v.checked_add(usize::from(b - b'0')))
                        {
                            Some(next) if next <= MAX_WIDTH => w = next,
                            _ => overflow = true,
                        }
                        pos += 1;
                    }
                    if overflow {
                        return Err(String::from("field width too large"));
                    }
                    spec.width = Some(w);
                }
                if bytes.get(pos) == Some(&b'.') {
                    pos += 1;
                    if bytes.get(pos) == Some(&b'*') {
                        pos += 1;
                        let p = parse_signed(next_arg(vals, idx), exit_code);
                        if p >= 0 {
                            if (p as u64) > MAX_WIDTH as u64 {
                                return Err(format!("invalid precision: {p}"));
                            }
                            spec.prec = Some(p as usize);
                        }
                    } else {
                        let mut p = 0usize;
                        let mut overflow = false;
                        while let Some(&b) = bytes.get(pos) {
                            if !b.is_ascii_digit() {
                                break;
                            }
                            match p
                                .checked_mul(10)
                                .and_then(|v| v.checked_add(usize::from(b - b'0')))
                            {
                                Some(next) if next <= MAX_WIDTH => p = next,
                                _ => overflow = true,
                            }
                            pos += 1;
                        }
                        if overflow {
                            return Err(String::from("precision too large"));
                        }
                        spec.prec = Some(p);
                    }
                }
                // Skip optional C length modifiers.
                while bytes
                    .get(pos)
                    .is_some_and(|&b| matches!(b, b'h' | b'l' | b'j' | b't' | b'z' | b'L'))
                {
                    pos += 1;
                }
                let Some(&conv) = bytes.get(pos) else {
                    return Err(String::from("incomplete format specifier"));
                };
                pos += 1;
                match conv {
                    b's' => {
                        let arg = next_arg(vals, idx);
                        let raw = arg.as_bytes();
                        let slice = match spec.prec {
                            Some(p) => &raw[..raw.len().min(p)],
                            None => raw,
                        };
                        pad_bytes(out, slice, spec.width, spec.left, b' ');
                    }
                    b'b' => {
                        let arg = next_arg(vals, idx);
                        let mut expanded = Vec::new();
                        let b_bytes = arg.as_bytes();
                        let mut bp = 0;
                        let mut stop = false;
                        while bp < b_bytes.len() {
                            if b_bytes[bp] == b'\\' {
                                bp += 1;
                                if push_escape(b_bytes, &mut bp, true, &mut expanded)? {
                                    stop = true;
                                    break;
                                }
                            } else {
                                expanded.push(b_bytes[bp]);
                                bp += 1;
                            }
                        }
                        let slice = match spec.prec {
                            Some(p) => &expanded[..expanded.len().min(p)],
                            None => &expanded[..],
                        };
                        pad_bytes(out, slice, spec.width, spec.left, b' ');
                        if stop {
                            return Ok(true);
                        }
                    }
                    b'q' => {
                        let arg = next_arg(vals, idx);
                        let quoted = shell::quote(arg);
                        let raw = quoted.as_bytes();
                        let slice = match spec.prec {
                            Some(p) => &raw[..raw.len().min(p)],
                            None => raw,
                        };
                        pad_bytes(out, slice, spec.width, spec.left, b' ');
                    }
                    b'c' => {
                        let arg = next_arg(vals, idx);
                        let ch = arg.as_bytes().first().copied().unwrap_or(0);
                        pad_bytes(out, &[ch], spec.width, spec.left, b' ');
                    }
                    b'd' | b'i' => {
                        let v = parse_signed(next_arg(vals, idx), exit_code);
                        let prefix = if v < 0 {
                            "-"
                        } else if spec.plus {
                            "+"
                        } else if spec.space {
                            " "
                        } else {
                            ""
                        };
                        let digits = format!("{}", v.unsigned_abs());
                        format_int_body(out, prefix, &digits, &spec, v == 0);
                    }
                    b'u' => {
                        let v = parse_unsigned(next_arg(vals, idx), exit_code);
                        let digits = format!("{v}");
                        format_int_body(out, "", &digits, &spec, v == 0);
                    }
                    b'o' => {
                        let v = parse_unsigned(next_arg(vals, idx), exit_code);
                        let digits = format!("{v:o}");
                        let prefix = if spec.alt && (v != 0 || spec.prec == Some(0)) {
                            "0"
                        } else {
                            ""
                        };
                        // In POSIX `%#o`, leading `0` counts toward precision.
                        let mut adjusted = spec;
                        if !prefix.is_empty()
                            && let Some(p) = adjusted.prec
                        {
                            adjusted.prec = Some(p.saturating_sub(1));
                        }
                        format_int_body(out, prefix, &digits, &adjusted, v == 0);
                    }
                    b'x' | b'X' => {
                        let v = parse_unsigned(next_arg(vals, idx), exit_code);
                        let digits = if conv == b'X' {
                            format!("{v:X}")
                        } else {
                            format!("{v:x}")
                        };
                        let prefix = if spec.alt && v != 0 {
                            if conv == b'X' { "0X" } else { "0x" }
                        } else {
                            ""
                        };
                        format_int_body(out, prefix, &digits, &spec, v == 0);
                    }
                    b'f' | b'F' | b'e' | b'E' | b'g' | b'G' => {
                        let v = parse_float(next_arg(vals, idx), exit_code);
                        format_float(out, v, conv, &spec);
                    }
                    other => {
                        return Err(format!(
                            "%{}: invalid conversion specification",
                            char::from(other)
                        ));
                    }
                }
            }
            other => {
                out.push(other);
                pos += 1;
            }
        }
        on_flush(out);
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_printf(fmt: &str, vals: &[&str]) -> (String, i32) {
        let vals: Vec<String> = vals.iter().map(|s| String::from(*s)).collect();
        let mut out = Vec::new();
        let mut code = 0;
        let mut idx = 0;
        loop {
            let start = idx;
            let mut noop = |_: &mut Vec<u8>| {};
            let stop = format_once(fmt, &vals, &mut idx, &mut out, &mut code, &mut noop).unwrap();
            if stop || idx >= vals.len() || idx == start {
                break;
            }
        }
        (String::from_utf8_lossy(&out).into_owned(), code)
    }

    #[test]
    fn printf_formats_strings_and_numbers() {
        assert_eq!(run_printf("%s=%d\n", &["a", "42"]), ("a=42\n".into(), 0));
        assert_eq!(
            run_printf("%05d %#x %#X %o", &["7", "255", "255", "64"]),
            ("00007 0xff 0XFF 100".into(), 0)
        );
        assert_eq!(
            run_printf("%-5s|%.3s", &["hi", "abcdef"]),
            ("hi   |abc".into(), 0)
        );
        assert_eq!(
            run_printf("%d ", &["'A", "0x10", "010"]),
            ("65 16 8 ".into(), 0)
        );
        assert_eq!(
            run_printf(
                "%.2f %.2e %g %g",
                &["3.14159", "1234.5", "1.500", "0.000012"]
            ),
            ("3.14 1.23e+03 1.5 1.2e-05".into(), 0)
        );
        assert_eq!(
            run_printf("%*.*s", &["6", "3", "hello"]),
            ("   hel".into(), 0)
        );
        assert_eq!(run_printf("hi%bbye", &["\\n1\\c2"]), ("hi\n1".into(), 0));
    }

    #[test]
    fn printf_invalid_numbers_warn_and_continue() {
        let (out, code) = run_printf("%d", &["notnum"]);
        assert_eq!(out, "0");
        assert_eq!(code, 1);
    }

    #[test]
    fn echo_help_returns_zero() {
        assert_eq!(echo(&[String::from("--help")]), 0);
        assert_eq!(printf(&[String::from("--help")]), 0);
    }
}
