//! Output and input builtins: `echo`, `printf`, and `read`.

use alloc::collections::BTreeMap;
use core::fmt::Write;
use fe_ulib::abi::tty::{ECHO, ICANON, Termios};
use fe_ulib::prelude::*;
use fe_ulib::{Errno, term};

use crate::escape::{self, Style};
use crate::os;
use crate::parse::is_name;
use crate::shell::{Exec, Shell};

use super::{parse_i64, write_out};

/// `echo [-neE] [arg ...]`
///
/// Follows bash/POSIX option parsing: leading arguments consisting solely of
/// `-` followed by one or more of `n`, `e`, `E` toggle flags. Any other token
/// (including `--` and `-`) ends option parsing and is printed literally.
pub fn echo(shell: &mut Shell, args: &[String]) -> Exec<i32> {
    let mut newline = true;
    let mut escapes = false;
    let mut idx = 0;

    while idx < args.len() {
        let arg = &args[idx];
        let bytes = arg.as_bytes();
        if bytes.len() > 1
            && bytes[0] == b'-'
            && bytes[1..].iter().all(|&b| matches!(b, b'n' | b'e' | b'E'))
        {
            for &b in &bytes[1..] {
                match b {
                    b'n' => newline = false,
                    b'e' => escapes = true,
                    b'E' => escapes = false,
                    _ => {}
                }
            }
            idx += 1;
        } else {
            break;
        }
    }

    let mut out = Vec::new();
    let mut stopped = false;
    for (i, arg) in args[idx..].iter().enumerate() {
        if i > 0 {
            out.push(b' ');
        }
        if escapes {
            let decoded = escape::decode(arg, Style::Echo);
            out.extend_from_slice(&decoded.bytes);
            if decoded.stop {
                stopped = true;
                break;
            }
        } else {
            out.extend_from_slice(arg.as_bytes());
        }
    }

    if newline && !stopped {
        out.push(b'\n');
    }

    if write_out(shell, "echo", &out).is_err() {
        return Ok(1);
    }
    Ok(0)
}

// `printf`

/// Shell-quote a string for `printf %q`.
pub(super) fn printf_quote(s: &str) -> String {
    if s.is_empty() {
        return "''".into();
    }
    let is_safe = |c: char| c.is_ascii_alphanumeric() || "_./:@%+=,-".contains(c);
    if s.chars().all(is_safe) {
        return s.into();
    }
    let has_ctrl = s.chars().any(|c| c.is_ascii_control());
    if has_ctrl {
        let mut out = String::from("$'");
        for c in s.chars() {
            match c {
                '\'' => out.push_str("\\'"),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                '\x07' => out.push_str("\\a"),
                '\x08' => out.push_str("\\b"),
                '\x0c' => out.push_str("\\f"),
                '\x0b' => out.push_str("\\v"),
                '\x1b' => out.push_str("\\E"),
                c if c.is_ascii_control() => {
                    let b = c as u8;
                    out.push_str(&format!("\\{:03o}", b));
                }
                c => out.push(c),
            }
        }
        out.push('\'');
        return out;
    }
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        if c == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

/// Parse the shared prefix and unsigned magnitude for `printf` integer
/// conversions (`%d`, `%i`, `%u`, `%o`, `%x`, `%X`).
///
/// Supports decimal, `0x`/`0X` hex, leading-`0` octal, and `'c`/`"c` character
/// constants. Clamps magnitude to `limit_for_sign(neg)` on overflow.
fn parse_printf_int_core(
    shell: &Shell,
    s: &str,
    status: &mut i32,
    limit_for_sign: impl FnOnce(bool) -> u64,
) -> Option<(bool, u64, bool)> {
    if s.is_empty() {
        return Some((false, 0, false));
    }
    if (s.starts_with('\'') || s.starts_with('"')) && s.len() > 1 {
        let mut chars = s[1..].chars();
        if let Some(ch) = chars.next() {
            return Some((false, u64::from(ch as u32), false));
        }
    }
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Some((false, 0, false));
    }
    let (neg, rest) = if let Some(r) = trimmed.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = trimmed.strip_prefix('+') {
        (false, r)
    } else {
        (false, trimmed)
    };
    let (radix, digits) =
        if let Some(h) = rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X")) {
            (16, h)
        } else if rest.len() > 1 && rest.starts_with('0') {
            (8, &rest[1..])
        } else {
            (10, rest)
        };
    if digits.is_empty() {
        shell.error(&format!("printf: {s}: invalid number"));
        *status = 1;
        return None;
    }
    let limit = limit_for_sign(neg);
    let mut val: u64 = 0;
    let mut parsed_any = false;
    let mut had_junk = false;
    let mut overflow = false;
    for (idx, ch) in digits.char_indices() {
        if let Some(d) = ch.to_digit(radix) {
            parsed_any = true;
            if !overflow {
                match val
                    .checked_mul(u64::from(radix))
                    .and_then(|v| v.checked_add(u64::from(d)))
                {
                    Some(next) if next <= limit => val = next,
                    _ => {
                        overflow = true;
                        val = limit;
                    }
                }
            }
        } else {
            if !digits[idx..].trim().is_empty() {
                had_junk = true;
            }
            break;
        }
    }
    if !parsed_any || had_junk {
        shell.error(&format!("printf: {s}: invalid number"));
        *status = 1;
        if !parsed_any {
            return None;
        }
    } else if overflow {
        shell.error(&format!("printf: {s}: numerical result out of range"));
        *status = 1;
    }
    Some((neg, val, overflow))
}

/// Parse a signed 64-bit integer argument for `printf` (`%d`, `%i`).
///
/// Enforces `i64::MIN..=i64::MAX`, reporting an overflow diagnostic and clamping
/// to the boundary when out of range.
fn parse_printf_signed(shell: &Shell, s: &str, status: &mut i32) -> i64 {
    let Some((neg, val, _overflow)) = parse_printf_int_core(shell, s, status, |neg| {
        if neg {
            i64::MIN.unsigned_abs()
        } else {
            i64::MAX as u64
        }
    }) else {
        return 0;
    };
    if neg {
        if val == i64::MIN.unsigned_abs() {
            i64::MIN
        } else {
            -(val as i64)
        }
    } else {
        val as i64
    }
}

/// Parse an unsigned 64-bit integer argument for `printf` (`%u`, `%o`, `%x`, `%X`).
///
/// Parses directly on `u64`, wrapping non-overflowing negative values like
/// `strtoull` and clamping to `u64::MAX` with status 1 on overflow.
fn parse_printf_unsigned(shell: &Shell, s: &str, status: &mut i32) -> u64 {
    let Some((neg, val, overflow)) = parse_printf_int_core(shell, s, status, |_| u64::MAX) else {
        return 0;
    };
    if overflow {
        u64::MAX
    } else if neg {
        val.wrapping_neg()
    } else {
        val
    }
}

fn parse_printf_float(shell: &Shell, s: &str, status: &mut i32) -> f64 {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return 0.0;
    }
    if (trimmed.starts_with('\'') || trimmed.starts_with('"'))
        && trimmed.len() > 1
        && let Some(ch) = trimmed[1..].chars().next()
    {
        return f64::from(ch as u32);
    }
    match trimmed.parse::<f64>() {
        Ok(v) => v,
        Err(_) => {
            shell.error(&format!("printf: {s}: invalid number"));
            *status = 1;
            0.0
        }
    }
}

/// Format a finite non-negative float in C/POSIX scientific notation (`e+00`, `E-05`).
fn format_printf_exp(mag: f64, prec: usize, upper: bool, alt: bool) -> String {
    let raw = format!("{mag:.prec$e}");
    let (mant, exp_str) = raw.split_once('e').unwrap_or((raw.as_str(), "0"));
    let exp: i32 = exp_str.parse().unwrap_or(0);
    let mut out = String::from(mant);
    if alt && !out.contains('.') {
        out.push('.');
    }
    let e_ch = if upper { 'E' } else { 'e' };
    let exp_sign = if exp < 0 { '-' } else { '+' };
    let _ = write!(out, "{e_ch}{exp_sign}{:02}", exp.unsigned_abs());
    out
}

/// Format a finite non-negative float for `%g` / `%G` per POSIX/ISO C rules.
///
/// Uses `p = prec.max(1)` significant digits, switching to `%e`/`%E` when the
/// base-10 exponent `exp < -4` or `exp >= p`, and fixed-point with `p - 1 - exp`
/// fractional digits otherwise. Strips trailing fractional zeros and a trailing
/// decimal point unless the `#` (`alt`) flag is set.
fn format_printf_g(mag: f64, prec: usize, upper: bool, alt: bool) -> String {
    let p = prec.max(1);
    let raw = format!("{mag:.*e}", p - 1);
    let (mant, exp_str) = raw.split_once('e').unwrap_or((raw.as_str(), "0"));
    let exp: i32 = exp_str.parse().unwrap_or(0);

    if exp < -4 || exp >= p as i32 {
        let mut body = if alt {
            let mut s = String::from(mant);
            if !s.contains('.') {
                s.push('.');
            }
            s
        } else if mant.contains('.') {
            mant.trim_end_matches('0').trim_end_matches('.').into()
        } else {
            String::from(mant)
        };
        let e_ch = if upper { 'E' } else { 'e' };
        let exp_sign = if exp < 0 { '-' } else { '+' };
        let _ = write!(body, "{e_ch}{exp_sign}{:02}", exp.unsigned_abs());
        return body;
    }

    let digits: String = mant.chars().filter(|&c| c != '.').collect();
    if exp >= 0 {
        let int_len = ((exp as usize) + 1).min(digits.len());
        let int_part = &digits[..int_len];
        let frac_part = &digits[int_len..];
        if alt {
            format!("{int_part}.{frac_part}")
        } else {
            let trimmed = frac_part.trim_end_matches('0');
            if trimmed.is_empty() {
                String::from(int_part)
            } else {
                format!("{int_part}.{trimmed}")
            }
        }
    } else {
        let leading_zeros = (-exp - 1) as usize;
        let mut frac = String::with_capacity(leading_zeros + digits.len());
        for _ in 0..leading_zeros {
            frac.push('0');
        }
        frac.push_str(&digits);
        if alt {
            format!("0.{frac}")
        } else {
            let trimmed = frac.trim_end_matches('0');
            if trimmed.is_empty() {
                String::from("0")
            } else {
                format!("0.{trimmed}")
            }
        }
    }
}

#[derive(Default)]
struct FmtSpec {
    left: bool,
    plus: bool,
    space: bool,
    alt: bool,
    zero: bool,
    width: usize,
    precision: Option<usize>,
}

fn pad_bytes(out: &mut Vec<u8>, content: &[u8], width: usize, left: bool, pad: u8) {
    if content.len() >= width {
        out.extend_from_slice(content);
        return;
    }
    let gap = width - content.len();
    if left {
        out.extend_from_slice(content);
        for _ in 0..gap {
            out.push(b' ');
        }
    } else {
        for _ in 0..gap {
            out.push(pad);
        }
        out.extend_from_slice(content);
    }
}

fn format_int_field(out: &mut Vec<u8>, prefix: &str, digits: &str, spec: &FmtSpec) {
    let min_digits = spec.precision.unwrap_or(1);
    let zero_pad_prec = min_digits.saturating_sub(digits.len());
    let zero_pad_width = if spec.zero && !spec.left && spec.precision.is_none() {
        spec.width
            .saturating_sub(prefix.len() + zero_pad_prec + digits.len())
    } else {
        0
    };
    let mut assembled =
        Vec::with_capacity(prefix.len() + zero_pad_prec + zero_pad_width + digits.len());
    assembled.extend_from_slice(prefix.as_bytes());
    assembled.resize(assembled.len() + zero_pad_prec + zero_pad_width, b'0');
    assembled.extend_from_slice(digits.as_bytes());
    pad_bytes(out, &assembled, spec.width, spec.left, b' ');
}

fn read_format_escape(bytes: &[u8], pos: &mut usize, out: &mut Vec<u8>) {
    if *pos >= bytes.len() {
        out.push(b'\\');
        return;
    }
    let ch = bytes[*pos];
    *pos += 1;
    match ch {
        b'a' => out.push(7),
        b'b' => out.push(8),
        b'e' | b'E' => out.push(27),
        b'f' => out.push(12),
        b'n' => out.push(b'\n'),
        b'r' => out.push(b'\r'),
        b't' => out.push(b'\t'),
        b'v' => out.push(11),
        b'\\' => out.push(b'\\'),
        b'\'' => out.push(b'\''),
        b'"' => out.push(b'"'),
        b'?' => out.push(b'?'),
        b'0'..=b'7' => {
            let mut val = u32::from(ch - b'0');
            for _ in 0..2 {
                if *pos < bytes.len() && (b'0'..=b'7').contains(&bytes[*pos]) {
                    val = val * 8 + u32::from(bytes[*pos] - b'0');
                    *pos += 1;
                } else {
                    break;
                }
            }
            out.push(val as u8);
        }
        b'x' => {
            let start = *pos;
            let mut val = 0u32;
            for _ in 0..2 {
                if *pos < bytes.len()
                    && let Some(d) = (bytes[*pos] as char).to_digit(16)
                {
                    val = val * 16 + d;
                    *pos += 1;
                } else {
                    break;
                }
            }
            if *pos == start {
                out.extend_from_slice(b"\\x");
            } else {
                out.push(val as u8);
            }
        }
        b'u' | b'U' => {
            let max_digits = if ch == b'u' { 4 } else { 8 };
            let start = *pos;
            let mut val = 0u32;
            for _ in 0..max_digits {
                if *pos < bytes.len()
                    && let Some(d) = (bytes[*pos] as char).to_digit(16)
                {
                    val = val * 16 + d;
                    *pos += 1;
                } else {
                    break;
                }
            }
            if *pos == start {
                out.push(b'\\');
                out.push(ch);
            } else {
                let c = char::from_u32(val).unwrap_or('\u{fffd}');
                let mut buf = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
        }
        other => {
            out.push(b'\\');
            out.push(other);
        }
    }
}

/// Assign a value to either `name` or `name[index]`.
fn assign_var_target(shell: &mut Shell, builtin: &str, target: &str, value: String) -> Exec<i32> {
    if let Some((base, rest)) = target.split_once('[')
        && let Some(idx_expr) = rest.strip_suffix(']')
        && is_name(base)
    {
        let idx = shell.arithmetic_text(idx_expr)?;
        let res = shell.vars.set_element(base, idx, value);
        shell.after_set(base, res)?;
        return Ok(0);
    }
    if !is_name(target) {
        shell.error(&format!("{builtin}: `{target}': not a valid identifier"));
        return Ok(2);
    }
    shell.set_var(target, value)?;
    Ok(0)
}

/// `printf [-v var] format [arguments ...]`
pub fn printf(shell: &mut Shell, args: &[String]) -> Exec<i32> {
    let mut target_var: Option<&str> = None;
    let mut idx = 0;

    while idx < args.len() {
        let arg = &args[idx];
        if arg == "--" {
            idx += 1;
            break;
        }
        if arg == "-v" {
            idx += 1;
            let Some(var) = args.get(idx) else {
                shell.error("printf: -v: option requires an argument");
                return Ok(2);
            };
            target_var = Some(var.as_str());
            idx += 1;
            continue;
        }
        if let Some(rest) = arg.strip_prefix("-v") {
            target_var = Some(rest);
            idx += 1;
            continue;
        }
        if arg.starts_with('-') && arg.len() > 1 {
            shell.error(&format!("printf: {arg}: invalid option"));
            return Ok(2);
        }
        break;
    }

    let Some(format_str) = args.get(idx) else {
        shell.error("printf: usage: printf [-v var] format [arguments]");
        return Ok(2);
    };
    let values = &args[idx + 1..];

    let mut out = Vec::new();
    let mut status = 0;
    let mut arg_idx = 0;
    let mut stop_all = false;
    let fmt_bytes = format_str.as_bytes();

    loop {
        let start_arg = arg_idx;
        let mut pos = 0;
        while pos < fmt_bytes.len() && !stop_all {
            let b = fmt_bytes[pos];
            if b == b'\\' {
                pos += 1;
                read_format_escape(fmt_bytes, &mut pos, &mut out);
                continue;
            }
            if b != b'%' {
                out.push(b);
                pos += 1;
                continue;
            }
            pos += 1;
            if pos >= fmt_bytes.len() {
                out.push(b'%');
                break;
            }
            if fmt_bytes[pos] == b'%' {
                out.push(b'%');
                pos += 1;
                continue;
            }

            let mut spec = FmtSpec::default();
            while pos < fmt_bytes.len() {
                match fmt_bytes[pos] {
                    b'-' => spec.left = true,
                    b'+' => spec.plus = true,
                    b' ' => spec.space = true,
                    b'#' => spec.alt = true,
                    b'0' => spec.zero = true,
                    _ => break,
                }
                pos += 1;
            }

            if pos < fmt_bytes.len() && fmt_bytes[pos] == b'*' {
                pos += 1;
                let w_str = values.get(arg_idx).map(String::as_str).unwrap_or("");
                arg_idx += 1;
                let w = parse_printf_signed(shell, w_str, &mut status);
                if w < 0 {
                    spec.left = true;
                    spec.width = w.unsigned_abs().min(1_000_000) as usize;
                } else {
                    spec.width = (w as usize).min(1_000_000);
                }
            } else {
                let mut w = 0usize;
                while pos < fmt_bytes.len() && fmt_bytes[pos].is_ascii_digit() {
                    w = w
                        .saturating_mul(10)
                        .saturating_add((fmt_bytes[pos] - b'0') as usize);
                    pos += 1;
                }
                spec.width = w.min(1_000_000);
            }

            if pos < fmt_bytes.len() && fmt_bytes[pos] == b'.' {
                pos += 1;
                if pos < fmt_bytes.len() && fmt_bytes[pos] == b'*' {
                    pos += 1;
                    let p_str = values.get(arg_idx).map(String::as_str).unwrap_or("");
                    arg_idx += 1;
                    let p = parse_printf_signed(shell, p_str, &mut status);
                    if p >= 0 {
                        spec.precision = Some((p as usize).min(1_000_000));
                    }
                } else {
                    let mut p = 0usize;
                    while pos < fmt_bytes.len() && fmt_bytes[pos].is_ascii_digit() {
                        p = p
                            .saturating_mul(10)
                            .saturating_add((fmt_bytes[pos] - b'0') as usize);
                        pos += 1;
                    }
                    spec.precision = Some(p.min(1_000_000));
                }
            }

            // Skip optional length modifiers (`l`, `h`, `j`, `t`, `z`) for compatibility.
            while pos < fmt_bytes.len()
                && matches!(fmt_bytes[pos], b'l' | b'h' | b'j' | b't' | b'z')
            {
                pos += 1;
            }

            if pos >= fmt_bytes.len() {
                shell.error("printf: missing format character");
                status = 1;
                break;
            }

            let conv = fmt_bytes[pos];
            pos += 1;
            let raw_arg = values.get(arg_idx).map(String::as_str).unwrap_or("");
            arg_idx += 1;

            match conv {
                b's' => {
                    let slice = match spec.precision {
                        Some(p) => &raw_arg.as_bytes()[..raw_arg.len().min(p)],
                        None => raw_arg.as_bytes(),
                    };
                    pad_bytes(&mut out, slice, spec.width, spec.left, b' ');
                }
                b'b' => {
                    let decoded = escape::decode(raw_arg, Style::Echo);
                    let slice = match spec.precision {
                        Some(p) => &decoded.bytes[..decoded.bytes.len().min(p)],
                        None => &decoded.bytes,
                    };
                    pad_bytes(&mut out, slice, spec.width, spec.left, b' ');
                    if decoded.stop {
                        stop_all = true;
                    }
                }
                b'c' => {
                    let mut buf = [0u8; 4];
                    let slice: &[u8] = match raw_arg.chars().next() {
                        Some(ch) => ch.encode_utf8(&mut buf).as_bytes(),
                        None => &[0u8],
                    };
                    pad_bytes(&mut out, slice, spec.width, spec.left, b' ');
                }
                b'q' => {
                    let quoted = printf_quote(raw_arg);
                    let slice = match spec.precision {
                        Some(p) => &quoted.as_bytes()[..quoted.len().min(p)],
                        None => quoted.as_bytes(),
                    };
                    pad_bytes(&mut out, slice, spec.width, spec.left, b' ');
                }
                b'd' | b'i' => {
                    let n = parse_printf_signed(shell, raw_arg, &mut status);
                    let prefix = if n < 0 {
                        "-"
                    } else if spec.plus {
                        "+"
                    } else if spec.space {
                        " "
                    } else {
                        ""
                    };
                    let digits = if n == 0 && spec.precision == Some(0) {
                        String::new()
                    } else {
                        n.unsigned_abs().to_string()
                    };
                    format_int_field(&mut out, prefix, &digits, &spec);
                }
                b'u' => {
                    let n = parse_printf_unsigned(shell, raw_arg, &mut status);
                    let digits = if n == 0 && spec.precision == Some(0) {
                        String::new()
                    } else {
                        n.to_string()
                    };
                    format_int_field(&mut out, "", &digits, &spec);
                }
                b'o' => {
                    let n = parse_printf_unsigned(shell, raw_arg, &mut status);
                    let mut digits = if n == 0 && spec.precision == Some(0) {
                        String::new()
                    } else {
                        format!("{n:o}")
                    };
                    if spec.alt && !digits.starts_with('0') {
                        digits.insert(0, '0');
                    }
                    format_int_field(&mut out, "", &digits, &spec);
                }
                b'x' | b'X' => {
                    let n = parse_printf_unsigned(shell, raw_arg, &mut status);
                    let prefix = if spec.alt && n != 0 {
                        if conv == b'x' { "0x" } else { "0X" }
                    } else {
                        ""
                    };
                    let digits = if n == 0 && spec.precision == Some(0) {
                        String::new()
                    } else if conv == b'x' {
                        format!("{n:x}")
                    } else {
                        format!("{n:X}")
                    };
                    format_int_field(&mut out, prefix, &digits, &spec);
                }
                b'f' | b'F' | b'e' | b'E' | b'g' | b'G' => {
                    let v = parse_printf_float(shell, raw_arg, &mut status);
                    let prec = spec.precision.unwrap_or(6);
                    let upper = conv.is_ascii_uppercase();
                    let sign = if v.is_sign_negative() && !v.is_nan() {
                        "-"
                    } else if spec.plus {
                        "+"
                    } else if spec.space {
                        " "
                    } else {
                        ""
                    };
                    let mag = v.abs();
                    let body = if mag.is_nan() {
                        String::from(if upper { "NAN" } else { "nan" })
                    } else if mag.is_infinite() {
                        String::from(if upper { "INF" } else { "inf" })
                    } else {
                        match conv {
                            b'f' | b'F' => {
                                let mut s = format!("{mag:.prec$}");
                                if spec.alt && !s.contains('.') {
                                    s.push('.');
                                }
                                s
                            }
                            b'e' => format_printf_exp(mag, prec, false, spec.alt),
                            b'E' => format_printf_exp(mag, prec, true, spec.alt),
                            b'g' => format_printf_g(mag, prec, false, spec.alt),
                            b'G' => format_printf_g(mag, prec, true, spec.alt),
                            _ => unreachable!(),
                        }
                    };
                    let pad = if spec.zero && !spec.left && mag.is_finite() {
                        b'0'
                    } else {
                        b' '
                    };
                    if pad == b'0' {
                        let mut assembled = Vec::new();
                        assembled.extend_from_slice(sign.as_bytes());
                        let gap = spec.width.saturating_sub(sign.len() + body.len());
                        assembled.resize(assembled.len() + gap, b'0');
                        assembled.extend_from_slice(body.as_bytes());
                        out.extend_from_slice(&assembled);
                    } else {
                        let full = format!("{sign}{body}");
                        pad_bytes(&mut out, full.as_bytes(), spec.width, spec.left, b' ');
                    }
                }
                other => {
                    shell.error(&format!(
                        "printf: %{}: invalid format character",
                        other as char
                    ));
                    status = 1;
                    stop_all = true;
                }
            }
        }

        if stop_all || arg_idx >= values.len() || arg_idx == start_arg {
            break;
        }
    }

    if let Some(var) = target_var {
        let text = String::from_utf8_lossy(&out).into_owned();
        let assign_code = assign_var_target(shell, "printf", var, text)?;
        if assign_code != 0 {
            return Ok(assign_code);
        }
    } else if write_out(shell, "printf", &out).is_err() {
        return Ok(1);
    }

    Ok(status)
}

// `read`

/// Guard that restores saved terminal attributes on drop.
struct TermGuard {
    fd: i32,
    saved: Termios,
}

impl Drop for TermGuard {
    fn drop(&mut self) {
        let _ = term::set_attributes(&self.fd, &self.saved);
    }
}

/// Read one byte from `fd`, retrying `EINTR`. Returns `Ok(None)` on EOF.
fn read_byte(fd: i32) -> Result<Option<u8>, Errno> {
    let mut byte = [0u8; 1];
    loop {
        match os::read(fd, &mut byte) {
            Ok(0) => return Ok(None),
            Ok(_) => return Ok(Some(byte[0])),
            Err(Errno::EINTR) => continue,
            Err(e) => return Err(e),
        }
    }
}

/// Convert raw `(byte, escaped)` pairs into `(char, escaped)` pairs using lossy
/// UTF-8 decoding while preserving escape flags on ASCII bytes.
fn decode_marked_chars(raw: &[(u8, bool)]) -> Vec<(char, bool)> {
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        let (b, esc) = raw[i];
        if b < 0x80 {
            out.push((b as char, esc));
            i += 1;
            continue;
        }
        // Collect consecutive non-ASCII bytes for UTF-8 decoding.
        let start = i;
        let mut buf = Vec::new();
        while i < raw.len() && raw[i].0 >= 0x80 {
            buf.push(raw[i].0);
            i += 1;
        }
        let any_esc = raw[start..i].iter().any(|&(_, e)| e);
        for ch in String::from_utf8_lossy(&buf).chars() {
            out.push((ch, any_esc));
        }
    }
    out
}

fn is_ifs_ws(ch: char, ifs: &str) -> bool {
    matches!(ch, ' ' | '\t' | '\n') && ifs.contains(ch)
}

fn is_ifs_nonws(ch: char, ifs: &str) -> bool {
    !matches!(ch, ' ' | '\t' | '\n') && ifs.contains(ch)
}

/// Split marked characters into all fields for `read -a`.
fn split_read_all(chars: &[(char, bool)], ifs: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut i = 0;
    let n = chars.len();

    while i < n && !chars[i].1 && is_ifs_ws(chars[i].0, ifs) {
        i += 1;
    }

    while i < n {
        let mut field = String::new();
        while i < n && (chars[i].1 || !ifs.contains(chars[i].0)) {
            field.push(chars[i].0);
            i += 1;
        }
        fields.push(field);

        while i < n && !chars[i].1 && is_ifs_ws(chars[i].0, ifs) {
            i += 1;
        }
        if i < n && !chars[i].1 && is_ifs_nonws(chars[i].0, ifs) {
            i += 1;
            while i < n && !chars[i].1 && is_ifs_ws(chars[i].0, ifs) {
                i += 1;
            }
        }
    }
    fields
}

/// Split marked characters into `count` fields for `read v1 v2 ... vk`.
fn split_read_vars(chars: &[(char, bool)], ifs: &str, count: usize) -> Vec<String> {
    if count == 0 {
        return Vec::new();
    }
    let mut result = Vec::with_capacity(count);
    let mut i = 0;
    let n = chars.len();

    // Trim leading unescaped IFS whitespace.
    while i < n && !chars[i].1 && is_ifs_ws(chars[i].0, ifs) {
        i += 1;
    }

    for _ in 0..(count - 1) {
        if i >= n {
            result.push(String::new());
            continue;
        }
        let mut field = String::new();
        while i < n && (chars[i].1 || !ifs.contains(chars[i].0)) {
            field.push(chars[i].0);
            i += 1;
        }
        result.push(field);

        while i < n && !chars[i].1 && is_ifs_ws(chars[i].0, ifs) {
            i += 1;
        }
        if i < n && !chars[i].1 && is_ifs_nonws(chars[i].0, ifs) {
            i += 1;
            while i < n && !chars[i].1 && is_ifs_ws(chars[i].0, ifs) {
                i += 1;
            }
        }
    }

    // Last variable receives the remainder with trailing unescaped IFS
    // whitespace removed. If only a single trailing non-whitespace IFS
    // delimiter follows the last field with no extra fields, strip it too.
    let mut end = n;
    while end > i && !chars[end - 1].1 && is_ifs_ws(chars[end - 1].0, ifs) {
        end -= 1;
    }
    if end > i && !chars[end - 1].1 && is_ifs_nonws(chars[end - 1].0, ifs) {
        let earlier_delim = chars[i..end - 1]
            .iter()
            .any(|&(ch, esc)| !esc && ifs.contains(ch));
        if !earlier_delim {
            end -= 1;
            while end > i && !chars[end - 1].1 && is_ifs_ws(chars[end - 1].0, ifs) {
                end -= 1;
            }
        }
    }

    let last: String = chars[i..end].iter().map(|&(ch, _)| ch).collect();
    result.push(last);
    result
}

/// `read [-ers] [-a array] [-d delim] [-n nchars] [-N nchars] [-p prompt] [-u fd] [name ...]`
pub fn read(shell: &mut Shell, args: &[String]) -> Exec<i32> {
    let mut raw = false;
    let mut silent = false;
    let mut prompt: Option<&str> = None;
    let mut delim: Option<u8> = Some(b'\n');
    let mut nchars: Option<usize> = None;
    let mut ignore_delim = false;
    let mut array_name: Option<&str> = None;
    let mut fd: i32 = 0;

    let mut idx = 0;
    while idx < args.len() {
        let arg = &args[idx];
        if arg == "--" {
            idx += 1;
            break;
        }
        if !arg.starts_with('-') || arg == "-" {
            break;
        }
        let mut chars = arg[1..].chars();
        idx += 1;
        while let Some(ch) = chars.next() {
            match ch {
                'r' => raw = true,
                's' => silent = true,
                'e' => {}
                'p' | 'd' | 'n' | 'N' | 'a' | 'u' => {
                    let rest: &str = chars.as_str();
                    let val: &str = if !rest.is_empty() {
                        rest
                    } else if let Some(next) = args.get(idx) {
                        idx += 1;
                        next.as_str()
                    } else {
                        shell.error(&format!("read: -{ch}: option requires an argument"));
                        return Ok(2);
                    };
                    match ch {
                        'p' => prompt = Some(val),
                        'd' => delim = Some(val.as_bytes().first().copied().unwrap_or(0)),
                        'n' | 'N' => {
                            let Some(n) = parse_i64(val).filter(|&v| v >= 0) else {
                                shell.error(&format!("read: {val}: invalid number"));
                                return Ok(2);
                            };
                            nchars = Some(n as usize);
                            ignore_delim = ch == 'N';
                        }
                        'a' => array_name = Some(val),
                        'u' => {
                            let Some(f) =
                                parse_i64(val).filter(|&v| v >= 0 && v <= i32::MAX as i64)
                            else {
                                shell.error(&format!("read: {val}: invalid file descriptor"));
                                return Ok(2);
                            };
                            fd = f as i32;
                        }
                        _ => {}
                    }
                    break;
                }
                _ => {
                    shell.error(&format!("read: -{ch}: invalid option"));
                    return Ok(2);
                }
            }
        }
    }

    let names = &args[idx..];
    if let Some(arr) = array_name {
        if !is_name(arr) {
            shell.error(&format!("read: `{arr}': not a valid identifier"));
            return Ok(2);
        }
    } else {
        for name in names {
            if !is_name(name) {
                shell.error(&format!("read: `{name}': not a valid identifier"));
                return Ok(2);
            }
        }
    }

    let is_tty = term::is_terminal(&fd);
    if let Some(p) = prompt
        && is_tty
    {
        let _ = os::write_all(2, p.as_bytes());
    }

    let _guard = if is_tty && (silent || nchars.is_some()) {
        if let Ok(saved) = term::attributes(&fd) {
            let mut mode = saved;
            if silent {
                mode.lflag &= !ECHO;
            }
            if nchars.is_some() {
                mode.lflag &= !ICANON;
            }
            if term::set_attributes(&fd, &mode).is_ok() {
                Some(TermGuard { fd, saved })
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };

    let mut raw_bytes: Vec<(u8, bool)> = Vec::new();
    let mut eof = false;
    let mut escaped = false;
    let stop_byte = if ignore_delim { None } else { delim };

    if nchars != Some(0) {
        loop {
            match read_byte(fd) {
                Ok(None) => {
                    eof = true;
                    break;
                }
                Ok(Some(b)) => {
                    if escaped {
                        escaped = false;
                        if stop_byte == Some(b'\n') && b == b'\n' {
                            continue;
                        }
                        raw_bytes.push((b, true));
                    } else if !raw && b == b'\\' {
                        escaped = true;
                        continue;
                    } else if stop_byte == Some(b) {
                        break;
                    } else {
                        raw_bytes.push((b, false));
                    }
                    if let Some(limit) = nchars
                        && raw_bytes.len() >= limit
                    {
                        break;
                    }
                }
                Err(e) => {
                    shell.error(&format!("read: {e}"));
                    return Ok(1);
                }
            }
        }
    }

    if is_tty && silent {
        let _ = os::write_all(2, b"\n");
    }

    let chars = decode_marked_chars(&raw_bytes);
    let ifs = shell.ifs();

    if let Some(arr) = array_name {
        let fields = split_read_all(&chars, &ifs);
        let mut map = BTreeMap::new();
        for (i, field) in fields.into_iter().enumerate() {
            map.insert(i as i64, field);
        }
        let res = shell.vars.set_array(arr, map);
        shell.after_set(arr, res)?;
    } else if names.is_empty() {
        // Assigning to default REPLY does not strip IFS whitespace.
        let line: String = chars.iter().map(|&(ch, _)| ch).collect();
        shell.set_var("REPLY", line)?;
    } else {
        let fields = split_read_vars(&chars, &ifs, names.len());
        for (name, value) in names.iter().zip(fields) {
            shell.set_var(name, value)?;
        }
    }

    Ok(if eof { 1 } else { 0 })
}
