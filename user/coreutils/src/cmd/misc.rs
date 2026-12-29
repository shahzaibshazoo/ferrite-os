//! `clear`, `reset`, `true`, `false`, `seq`, `yes`, `sleep`, `tee`.

use core::fmt::Write as _;

use fe_ulib::abi::tty::Termios;
use fe_ulib::fs::{File, OpenOptions};
use fe_ulib::io::{stdin, stdout};
use fe_ulib::poll::OwnedFd;
use fe_ulib::prelude::*;
use fe_ulib::{Errno, signal, term, thread};
use fe_util::args::Command;

use crate::util::input::BLOCK;
use crate::util::{help_only, options, put, put_now, quote, usage, warn};

const TRUE_HELP: &str = "\
Usage: true
Exit with a status code indicating success.

Options:
      --help  Show this help and exit
";

const FALSE_HELP: &str = "\
Usage: false
Exit with a status code indicating failure.

Options:
      --help  Show this help and exit
";

const YES_HELP: &str = "\
Usage: yes [STRING]...
Repeatedly output a line with all specified STRING(s), or 'y'.

Options:
      --help  Show this help and exit
";

/// The `true` command.
pub fn true_(args: &[String]) -> i32 {
    if help_only(args, TRUE_HELP) {
        return 0;
    }
    0
}

/// The `false` command.
pub fn false_(args: &[String]) -> i32 {
    if help_only(args, FALSE_HELP) {
        return 0;
    }
    1
}

/// The `clear` command.
pub fn clear(args: &[String]) -> i32 {
    let command = Command::new("clear")
        .about("Clear the terminal screen.")
        .flag('x', "", "Do not attempt to clear the scrollback buffer")
        .option(
            'T',
            "",
            "TYPE",
            "Terminal type (accepted for compatibility)",
        );
    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let seq: &[u8] = if matches.flag("x") {
        b"\x1b[H\x1b[2J"
    } else {
        b"\x1b[H\x1b[2J\x1b[3J"
    };
    if let Err(e) = put_now(seq) {
        warn!("clear", "write error: {e}");
        return 1;
    }
    0
}

/// The `reset` command.
pub fn reset(args: &[String]) -> i32 {
    let command = Command::new("reset").about("Reset the terminal to a sane state.");
    if let Err(code) = options(&command, args) {
        return code;
    }
    let cooked = Termios::default();
    if term::is_terminal(&stdin()) {
        let _ = term::set_attributes(&stdin(), &cooked);
    } else if term::is_terminal(&stdout()) {
        let _ = term::set_attributes(&stdout(), &cooked);
    }
    if let Err(e) = put_now(b"\x1bc") {
        warn!("reset", "write error: {e}");
        return 1;
    }
    0
}

/// The `yes` command.
pub fn yes(args: &[String]) -> i32 {
    if help_only(args, YES_HELP) {
        return 0;
    }
    let args = if args.first().map(String::as_str) == Some("--") {
        &args[1..]
    } else {
        args
    };
    let mut line = Vec::new();
    if args.is_empty() {
        line.extend_from_slice(b"y\n");
    } else {
        for (i, arg) in args.iter().enumerate() {
            if i > 0 {
                line.push(b' ');
            }
            line.extend_from_slice(arg.as_bytes());
        }
        line.push(b'\n');
    }
    let target = 8 * 1024;
    let mut buf = Vec::with_capacity(target.max(line.len()));
    buf.extend_from_slice(&line);
    while buf.len() + line.len() <= target {
        buf.extend_from_slice(&line);
    }
    let mut out = stdout();
    loop {
        if let Err(e) = out.write_all(&buf) {
            warn!("yes", "standard output: {e}");
            return 1;
        }
    }
}

/// Parse a duration argument like `2`, `0.5`, `1.5m`, `2h`, `1d`, or `inf`.
fn parse_duration(text: &str) -> Option<Option<Duration>> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let (num_str, factor) = match text.as_bytes().last() {
        Some(b's') => (&text[..text.len() - 1], 1.0_f64),
        Some(b'm') => (&text[..text.len() - 1], 60.0_f64),
        Some(b'h') => (&text[..text.len() - 1], 3600.0_f64),
        Some(b'd') => (&text[..text.len() - 1], 86400.0_f64),
        _ => (text, 1.0_f64),
    };
    if num_str.eq_ignore_ascii_case("inf") || num_str.eq_ignore_ascii_case("infinity") {
        return Some(None);
    }
    let value: f64 = num_str.parse().ok()?;
    if value.is_nan() || value.is_sign_negative() {
        return None;
    }
    if value.is_infinite() {
        return Some(None);
    }
    let secs = value * factor;
    if !secs.is_finite() || secs >= u64::MAX as f64 {
        return Some(None);
    }
    let whole = secs as u64;
    let frac_nanos = ((secs - whole as f64) * 1_000_000_000.0) as u32;
    Some(Some(Duration::new(whole, frac_nanos.min(999_999_999))))
}

/// The `sleep` command.
pub fn sleep(args: &[String]) -> i32 {
    let command = Command::new("sleep")
        .about("Pause for NUMBER seconds. SUFFIX may be 's', 'm', 'h', or 'd'.")
        .positional("NUMBER", "Duration(s) to pause", 1, usize::MAX);
    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let mut total = Duration::ZERO;
    let mut infinite = false;
    for arg in matches.positionals() {
        match parse_duration(arg) {
            Some(Some(d)) => total = total.saturating_add(d),
            Some(None) => infinite = true,
            None => {
                return usage(
                    "sleep",
                    format_args!("invalid time interval {}", quote(arg)),
                );
            }
        }
    }

    if infinite {
        loop {
            thread::sleep(Duration::from_secs(3600));
        }
    } else if !total.is_zero() {
        thread::sleep(total);
    }
    0
}

/// Parse a plain decimal number (no exponent) into `(scaled_i128, fractional_digits)`.
fn parse_fixed_decimal(text: &str) -> Option<(i128, u32)> {
    let s = text.trim();
    if s.is_empty() {
        return None;
    }
    let (neg, body) = if let Some(r) = s.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = s.strip_prefix('+') {
        (false, r)
    } else {
        (false, s)
    };
    if body.is_empty() || body.contains(['e', 'E']) {
        return None;
    }
    let (int_part, frac_part) = match body.split_once('.') {
        Some((i, f)) => (i, f),
        None => (body, ""),
    };
    if (int_part.is_empty() && frac_part.is_empty())
        || !int_part.bytes().all(|b| b.is_ascii_digit())
        || !frac_part.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let scale = u32::try_from(frac_part.len()).ok()?;
    if scale > 18 {
        return None;
    }
    let mut value: i128 = 0;
    for b in int_part.bytes().chain(frac_part.bytes()) {
        let digit = i128::from(b - b'0');
        value = if neg {
            value.checked_mul(10)?.checked_sub(digit)?
        } else {
            value.checked_mul(10)?.checked_add(digit)?
        };
    }
    Some((value, scale))
}

fn pow10_i128(exp: u32) -> Option<i128> {
    10_i128.checked_pow(exp)
}

fn format_fixed_value(val: i128, scale: u32, width: usize) -> String {
    let neg = val < 0;
    let abs = val.unsigned_abs();
    let mut body = if scale == 0 {
        format!("{abs}")
    } else {
        let div = 10_u128.pow(scale);
        let whole = abs / div;
        let frac = abs % div;
        format!("{whole}.{frac:0prec$}", prec = scale as usize)
    };
    let len = body.len() + usize::from(neg);
    let pad = width.saturating_sub(len);
    let mut out = String::with_capacity(len + pad);
    if neg {
        out.push('-');
    }
    for _ in 0..pad {
        out.push('0');
    }
    out.push_str(&body);
    body.clear();
    out
}

/// Validate and apply a printf-style floating-point format string for `seq -f`.
fn validate_seq_format(fmt: &str) -> Result<(String, SeqConv, String), String> {
    let bytes = fmt.as_bytes();
    let mut i = 0;
    let mut prefix = String::new();
    let mut conv: Option<SeqConv> = None;
    let mut suffix = String::new();

    while i < bytes.len() {
        if bytes[i] != b'%' {
            let ch = fmt[i..].chars().next().unwrap_or('\0');
            if conv.is_none() {
                prefix.push(ch);
            } else {
                suffix.push(ch);
            }
            i += ch.len_utf8();
            continue;
        }
        i += 1;
        if bytes.get(i) == Some(&b'%') {
            if conv.is_none() {
                prefix.push('%');
            } else {
                suffix.push('%');
            }
            i += 1;
            continue;
        }
        if conv.is_some() {
            return Err(format!("format {} has too many % directives", quote(fmt)));
        }
        let mut left = false;
        let mut plus = false;
        let mut space = false;
        let mut alt = false;
        let mut zero = false;
        while let Some(&b) = bytes.get(i) {
            match b {
                b'-' => left = true,
                b'+' => plus = true,
                b' ' => space = true,
                b'#' => alt = true,
                b'0' => zero = true,
                _ => break,
            }
            i += 1;
        }
        let mut width = None;
        if bytes.get(i).is_some_and(u8::is_ascii_digit) {
            let mut w = 0usize;
            while let Some(&b) = bytes.get(i) {
                if !b.is_ascii_digit() {
                    break;
                }
                w = w
                    .saturating_mul(10)
                    .saturating_add(usize::from(b - b'0'))
                    .min(4096);
                i += 1;
            }
            width = Some(w);
        }
        let mut prec = None;
        if bytes.get(i) == Some(&b'.') {
            i += 1;
            let mut p = 0usize;
            while let Some(&b) = bytes.get(i) {
                if !b.is_ascii_digit() {
                    break;
                }
                p = p
                    .saturating_mul(10)
                    .saturating_add(usize::from(b - b'0'))
                    .min(512);
                i += 1;
            }
            prec = Some(p);
        }
        let Some(&spec) = bytes.get(i) else {
            return Err(format!("format {} ends in %", quote(fmt)));
        };
        if !matches!(spec, b'f' | b'F' | b'e' | b'E' | b'g' | b'G') {
            return Err(format!(
                "format {} has unknown %{} directive",
                quote(fmt),
                char::from(spec)
            ));
        }
        i += 1;
        conv = Some(SeqConv {
            left,
            plus,
            space,
            alt,
            zero,
            width,
            prec,
            spec,
        });
    }
    let Some(c) = conv else {
        return Err(format!("format {} has no % directive", quote(fmt)));
    };
    Ok((prefix, c, suffix))
}

struct SeqConv {
    left: bool,
    plus: bool,
    space: bool,
    alt: bool,
    zero: bool,
    width: Option<usize>,
    prec: Option<usize>,
    spec: u8,
}

impl SeqConv {
    fn format(&self, val: f64, out: &mut String) {
        let upper = matches!(self.spec, b'E'..=b'G');
        let neg = val.is_sign_negative();
        let sign = if neg {
            "-"
        } else if self.plus {
            "+"
        } else if self.space {
            " "
        } else {
            ""
        };
        let abs = val.abs();
        let prec = self.prec.unwrap_or(6);
        let mut body = String::new();
        if val.is_nan() {
            body.push_str(if upper { "NAN" } else { "nan" });
        } else if val.is_infinite() {
            body.push_str(if upper { "INF" } else { "inf" });
        } else {
            match self.spec {
                b'f' | b'F' => {
                    let _ = write!(body, "{abs:.prec$}");
                    if self.alt && prec == 0 && !body.contains('.') {
                        body.push('.');
                    }
                }
                b'e' | b'E' => {
                    let mut raw = String::new();
                    let _ = write!(raw, "{abs:.prec$e}");
                    if self.alt
                        && prec == 0
                        && let Some((m, e)) = raw.split_once('e')
                    {
                        raw = format!("{m}.e{e}");
                    }
                    body = format_exp(&raw, upper);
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
                        if !self.alt && mant.contains('.') {
                            while mant.ends_with('0') {
                                mant.pop();
                            }
                            if mant.ends_with('.') {
                                mant.pop();
                            }
                        } else if self.alt && !mant.contains('.') {
                            mant.push('.');
                        }
                        body = format_exp(&format!("{mant}e{e}"), upper);
                    } else {
                        let frac = (p as i32 - 1 - exp).max(0) as usize;
                        let _ = write!(body, "{abs:.frac$}");
                        if !self.alt && body.contains('.') {
                            while body.ends_with('0') {
                                body.pop();
                            }
                            if body.ends_with('.') {
                                body.pop();
                            }
                        } else if self.alt && !body.contains('.') {
                            body.push('.');
                        }
                    }
                }
                _ => {}
            }
        }
        let pad = self
            .width
            .unwrap_or(0)
            .saturating_sub(sign.len() + body.len());
        let zero_pad = self.zero && !self.left && val.is_finite();
        if !self.left && !zero_pad {
            for _ in 0..pad {
                out.push(' ');
            }
        }
        out.push_str(sign);
        if zero_pad {
            for _ in 0..pad {
                out.push('0');
            }
        }
        out.push_str(&body);
        if self.left {
            for _ in 0..pad {
                out.push(' ');
            }
        }
    }
}

fn format_exp(s: &str, upper: bool) -> String {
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

/// The `seq` command.
pub fn seq(args: &[String]) -> i32 {
    let command = Command::new("seq")
        .about("Print numbers from FIRST to LAST, in steps of INCREMENT.")
        .allow_negative_numbers()
        .option(
            'f',
            "format",
            "FORMAT",
            "Use printf style floating-point FORMAT",
        )
        .option(
            's',
            "separator",
            "STRING",
            "Use STRING to separate numbers (default: \\n)",
        )
        .flag(
            'w',
            "equal-width",
            "Equalize width by padding with leading zeroes",
        )
        .positional("NUMBER", "[FIRST [INCREMENT]] LAST", 1, 3);
    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let fmt_opt = matches.value("format");
    let equal_width = matches.flag("equal-width");
    if fmt_opt.is_some() && equal_width {
        return usage(
            "seq",
            "format string may not be specified when printing equal width strings",
        );
    }
    let sep = matches.value("separator").unwrap_or("\n");
    let nums = matches.positionals();
    let (first_s, inc_s, last_s) = match nums.len() {
        1 => ("1", "1", nums[0].as_str()),
        2 => (nums[0].as_str(), "1", nums[1].as_str()),
        3 => (nums[0].as_str(), nums[1].as_str(), nums[2].as_str()),
        _ => return usage("seq", "invalid number of operands"),
    };

    let parsed_fmt = if let Some(f) = fmt_opt {
        match validate_seq_format(f) {
            Ok(v) => Some(v),
            Err(e) => {
                warn!("seq", "{e}");
                return 1;
            }
        }
    } else {
        None
    };

    // Fast exact fixed-point path when no `-f` is given and all operands are decimal.
    if parsed_fmt.is_none()
        && let (Some((f_raw, f_sc)), Some((i_raw, i_sc)), Some((l_raw, l_sc))) = (
            parse_fixed_decimal(first_s),
            parse_fixed_decimal(inc_s),
            parse_fixed_decimal(last_s),
        )
    {
        if i_raw == 0 {
            warn!("seq", "invalid Zero increment value: {}", quote(inc_s));
            return 1;
        }
        let max_sc = f_sc.max(i_sc).max(l_sc);
        // Display precision matches GNU seq: max fractional digits of first & increment.
        let disp_sc = f_sc.max(i_sc);
        if let (Some(fm), Some(im), Some(lm)) = (
            pow10_i128(max_sc - f_sc).and_then(|p| f_raw.checked_mul(p)),
            pow10_i128(max_sc - i_sc).and_then(|p| i_raw.checked_mul(p)),
            pow10_i128(max_sc - l_sc).and_then(|p| l_raw.checked_mul(p)),
        ) {
            if (im > 0 && fm > lm) || (im < 0 && fm < lm) {
                return 0;
            }
            let step_abs = im.unsigned_abs();
            let steps = lm.abs_diff(fm) / step_abs;
            let delta = steps.checked_mul(step_abs);
            let last_val_opt = delta.and_then(|d| {
                if im > 0 {
                    fm.checked_add_unsigned(d)
                } else {
                    fm.checked_sub_unsigned(d)
                }
            });
            if let Some(last_val) = last_val_opt {
                let scale_div = pow10_i128(max_sc - disp_sc).unwrap_or(1);
                let width = if equal_width {
                    let w1 = format_fixed_value(fm / scale_div, disp_sc, 0).len();
                    let w2 = format_fixed_value(last_val / scale_div, disp_sc, 0).len();
                    w1.max(w2)
                } else {
                    0
                };
                let mut out = Vec::with_capacity(8 * 1024);
                let mut cur = fm;
                for k in 0..=steps {
                    if k > 0 {
                        out.extend_from_slice(sep.as_bytes());
                    }
                    let s = format_fixed_value(cur / scale_div, disp_sc, width);
                    out.extend_from_slice(s.as_bytes());
                    if out.len() >= 8 * 1024 {
                        put(&out);
                        out.clear();
                    }
                    if k < steps {
                        cur = if im > 0 {
                            cur.wrapping_add_unsigned(step_abs)
                        } else {
                            cur.wrapping_sub_unsigned(step_abs)
                        };
                    }
                }
                out.push(b'\n');
                put(&out);
                return 0;
            }
        }
    }

    // Floating-point path (handles scientific notation, `-f`, and very large numbers).
    let parse_f = |s: &str| -> Result<f64, i32> {
        match s.trim().parse::<f64>() {
            Ok(v) if !v.is_nan() => Ok(v),
            _ => Err(usage(
                "seq",
                format_args!("invalid floating point argument: {}", quote(s)),
            )),
        }
    };
    let first = match parse_f(first_s) {
        Ok(v) => v,
        Err(c) => return c,
    };
    let inc = match parse_f(inc_s) {
        Ok(v) => v,
        Err(c) => return c,
    };
    let last = match parse_f(last_s) {
        Ok(v) => v,
        Err(c) => return c,
    };
    if inc == 0.0 {
        warn!("seq", "invalid Zero increment value: {}", quote(inc_s));
        return 1;
    }
    if (inc > 0.0 && first > last) || (inc < 0.0 && first < last) {
        return 0;
    }

    let mut out = Vec::with_capacity(8 * 1024);
    let mut item = String::new();
    let mut k = 0u64;
    let mut printed = false;
    loop {
        let val = if k == 0 {
            first
        } else {
            first + (k as f64) * inc
        };
        if val.is_nan() || (inc > 0.0 && val > last) || (inc < 0.0 && val < last) {
            break;
        }
        if printed {
            out.extend_from_slice(sep.as_bytes());
        }
        item.clear();
        if let Some((prefix, conv, suffix)) = &parsed_fmt {
            item.push_str(prefix);
            conv.format(val, &mut item);
            item.push_str(suffix);
        } else {
            let _ = write!(item, "{val}");
        }
        out.extend_from_slice(item.as_bytes());
        printed = true;
        if out.len() >= 8 * 1024 {
            put(&out);
            out.clear();
        }
        let Some(next_k) = k.checked_add(1) else {
            break;
        };
        k = next_k;
        let next_val = first + (k as f64) * inc;
        if next_val.is_nan() || val == next_val {
            break;
        }
    }
    if printed {
        out.push(b'\n');
        put(&out);
    }
    0
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TeeOutputError {
    Default,
    Warn,
    WarnNoPipe,
    Exit,
    ExitNoPipe,
}

impl TeeOutputError {
    fn ignore_sigpipe(self) -> bool {
        !matches!(self, Self::Default)
    }

    fn ignore_epipe(self) -> bool {
        matches!(self, Self::WarnNoPipe | Self::ExitNoPipe)
    }

    fn exit_on_error(self) -> bool {
        matches!(self, Self::Exit | Self::ExitNoPipe)
    }
}

enum TeeTarget {
    File(String, File),
    Stdout,
}

fn dup_raw_stdout() -> Result<File, Errno> {
    // SAFETY: fd 1 is standard output. We duplicate it and immediately drop
    // ownership of the original fd 1 via `into_raw_fd` so fd 1 is never closed.
    let raw = unsafe { OwnedFd::from_raw_fd(1) };
    let dup = raw.try_clone();
    let _ = raw.into_raw_fd();
    dup.map(File::from)
}

/// The `tee` command.
pub fn tee(args: &[String]) -> i32 {
    // Allow optional-argument `--output-error` (defaulting to `warn-nopipe`)
    // before handing arguments to the standard parser.
    let mut norm: Vec<String> = Vec::with_capacity(args.len());
    let mut after_dd = false;
    for a in args {
        if !after_dd && a == "--" {
            after_dd = true;
            norm.push(a.clone());
        } else if !after_dd && a == "--output-error" {
            norm.push(String::from("--output-error=warn-nopipe"));
        } else {
            norm.push(a.clone());
        }
    }

    let command = Command::new("tee")
        .about("Copy standard input to each FILE, and also to standard output.")
        .flag('a', "append", "Append to the given FILEs, do not overwrite")
        .flag('i', "ignore-interrupts", "Ignore interrupt signals")
        .flag('p', "", "Diagnose errors writing to non-pipes")
        .option(
            None,
            "output-error",
            "MODE",
            "Set behavior on write error (warn, warn-nopipe, exit, exit-nopipe)",
        )
        .positional("FILE", "Output files", 0, usize::MAX);
    let matches = match options(&command, &norm) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let mode = if let Some(val) = matches.value("output-error") {
        match val {
            "warn" => TeeOutputError::Warn,
            "warn-nopipe" => TeeOutputError::WarnNoPipe,
            "exit" => TeeOutputError::Exit,
            "exit-nopipe" => TeeOutputError::ExitNoPipe,
            _ => {
                return usage(
                    "tee",
                    format_args!("invalid argument {} for '--output-error'", quote(val)),
                );
            }
        }
    } else if matches.flag("p") {
        TeeOutputError::WarnNoPipe
    } else {
        TeeOutputError::Default
    };

    if matches.flag("ignore-interrupts") {
        let _ = signal::ignore(signal::SIGINT);
    }
    if mode.ignore_sigpipe() {
        let _ = signal::ignore(signal::SIGPIPE);
    }

    let append = matches.flag("append");
    let mut failed = false;
    let mut targets: Vec<Option<TeeTarget>> = Vec::new();
    for name in matches.positionals() {
        if name == "-" {
            targets.push(Some(TeeTarget::Stdout));
            continue;
        }
        let opened = OpenOptions::new()
            .write(true)
            .create(true)
            .append(append)
            .truncate(!append)
            .open(name);
        match opened {
            Ok(file) => targets.push(Some(TeeTarget::File(name.clone(), file))),
            Err(e) => {
                warn!("tee", "{}: {e}", name);
                if mode.exit_on_error() {
                    return 1;
                }
                failed = true;
            }
        }
    }

    // Write directly to a duplicated raw fd 1 so EPIPE returns Err(EPIPE)
    // instead of aborting inside `write_stream` before remaining files finish.
    let mut raw_stdout = match dup_raw_stdout() {
        Ok(f) => Some(f),
        Err(e) => {
            warn!("tee", "standard output: {e}");
            if mode.exit_on_error() {
                return 1;
            }
            failed = true;
            None
        }
    };
    let mut stdout_open = raw_stdout.is_some();

    let mut buf = vec![0u8; BLOCK];
    let mut input = stdin();
    loop {
        if !stdout_open && targets.iter().all(Option::is_none) {
            break;
        }
        let n = match input.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(Errno::EINTR) => continue,
            Err(e) => {
                warn!("tee", "standard input: {e}");
                failed = true;
                break;
            }
        };
        let chunk = &buf[..n];
        if stdout_open
            && let Some(out_file) = raw_stdout.as_mut()
            && let Err(e) = out_file.write_all(chunk)
        {
            stdout_open = false;
            raw_stdout = None;
            if !(e == Errno::EPIPE && mode.ignore_epipe()) {
                warn!("tee", "standard output: {e}");
                failed = true;
                if mode.exit_on_error() {
                    return 1;
                }
            }
        }
        for slot in &mut targets {
            let Some(target) = slot.as_mut() else {
                continue;
            };
            let res = match target {
                TeeTarget::File(_, f) => f.write_all(chunk),
                TeeTarget::Stdout => {
                    if let Some(out_file) = raw_stdout.as_mut() {
                        out_file.write_all(chunk)
                    } else {
                        *slot = None;
                        continue;
                    }
                }
            };
            if let Err(e) = res {
                let is_stdout = matches!(target, TeeTarget::Stdout);
                if !(e == Errno::EPIPE && mode.ignore_epipe()) {
                    match target {
                        TeeTarget::File(name, _) => warn!("tee", "{name}: {e}"),
                        TeeTarget::Stdout => warn!("tee", "standard output: {e}"),
                    }
                    failed = true;
                    if mode.exit_on_error() {
                        return 1;
                    }
                }
                if is_stdout {
                    stdout_open = false;
                    raw_stdout = None;
                }
                *slot = None;
            }
        }
    }

    i32::from(failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn true_and_false_exit_codes() {
        assert_eq!(true_(&[]), 0);
        assert_eq!(true_(&[String::from("ignored")]), 0);
        assert_eq!(false_(&[]), 1);
        assert_eq!(false_(&[String::from("ignored")]), 1);
    }

    #[test]
    fn sleep_duration_parsing() {
        assert_eq!(parse_duration("0"), Some(Some(Duration::ZERO)));
        assert_eq!(
            parse_duration("0.5"),
            Some(Some(Duration::from_millis(500)))
        );
        assert_eq!(parse_duration("2s"), Some(Some(Duration::from_secs(2))));
        assert_eq!(parse_duration("1.5m"), Some(Some(Duration::from_secs(90))));
        assert_eq!(parse_duration("1h"), Some(Some(Duration::from_secs(3600))));
        assert_eq!(parse_duration("1d"), Some(Some(Duration::from_secs(86400))));
        assert_eq!(parse_duration("inf"), Some(None));
        assert_eq!(parse_duration("-1"), None);
        assert_eq!(parse_duration("abc"), None);
    }

    #[test]
    fn fixed_decimal_seq_helpers() {
        assert_eq!(parse_fixed_decimal("0.25"), Some((25, 2)));
        assert_eq!(parse_fixed_decimal("-1.5"), Some((-15, 1)));
        assert_eq!(format_fixed_value(5, 0, 3), "005");
        assert_eq!(format_fixed_value(-5, 0, 3), "-05");
        assert_eq!(format_fixed_value(25, 2, 0), "0.25");
    }

    #[test]
    fn help_flags_work() {
        for f in [clear, reset, true_, false_, seq, yes, sleep, tee] {
            assert_eq!(f(&[String::from("--help")]), 0);
        }
    }
}
