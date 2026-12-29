//! `sort` and `uniq`: order lines and filter adjacent duplicates.

use alloc::collections::BinaryHeap;
use core::cmp::Ordering;

use fe_ulib::fs::{self, File, OpenOptions, Permissions};
use fe_ulib::io::BufWriter;
use fe_ulib::prelude::*;
use fe_ulib::{Errno, path as fe_path, rand};
use fe_util::args::Command;

use crate::util::input::{BLOCK, display_name, next_line, open_buffered, or_stdin};
use crate::util::{options, put, quote, usage, warn};

/// Ordering flags applicable globally or per `-k` key.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
struct OrderOpts {
    ignore_leading_blanks: bool,
    dictionary_order: bool,
    ignore_case: bool,
    general_numeric: bool,
    ignore_nonprinting: bool,
    month_sort: bool,
    human_numeric: bool,
    numeric: bool,
    version_sort: bool,
    reverse: bool,
}

impl OrderOpts {
    fn has_any(self) -> bool {
        self.ignore_leading_blanks
            || self.dictionary_order
            || self.ignore_case
            || self.general_numeric
            || self.ignore_nonprinting
            || self.month_sort
            || self.human_numeric
            || self.numeric
            || self.version_sort
            || self.reverse
    }
}

#[derive(Clone, Copy, Debug)]
struct KeySpec {
    start_field: usize,
    start_char: usize,
    start_ignore_blanks: bool,
    end_field: Option<usize>,
    end_char: usize,
    end_ignore_blanks: bool,
    opts: OrderOpts,
}

fn parse_key_part(part: &str, is_start: bool) -> Result<(usize, usize, OrderOpts, bool), String> {
    let bytes = part.as_bytes();
    let mut i = 0;
    let f_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == f_start {
        return Err(format!("invalid field number in key {}", quote(part)));
    }
    let field: usize = part[f_start..i]
        .parse()
        .map_err(|_| format!("invalid field number in key {}", quote(part)))?;
    if field == 0 {
        return Err(format!("field number is zero in key {}", quote(part)));
    }
    let mut char_pos = 0usize;
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        let c_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == c_start {
            return Err(format!("invalid character offset in key {}", quote(part)));
        }
        char_pos = part[c_start..i]
            .parse()
            .map_err(|_| format!("invalid character offset in key {}", quote(part)))?;
        if is_start && char_pos == 0 {
            return Err(format!("character offset is zero in key {}", quote(part)));
        }
    }
    let mut opts = OrderOpts::default();
    let mut has_b = false;
    while i < bytes.len() {
        match bytes[i] {
            b'b' => {
                opts.ignore_leading_blanks = true;
                has_b = true;
            }
            b'd' => opts.dictionary_order = true,
            b'f' => opts.ignore_case = true,
            b'g' => opts.general_numeric = true,
            b'h' => opts.human_numeric = true,
            b'i' => opts.ignore_nonprinting = true,
            b'M' => opts.month_sort = true,
            b'n' => opts.numeric = true,
            b'r' => opts.reverse = true,
            b'V' => opts.version_sort = true,
            other => {
                return Err(format!(
                    "invalid key option '{}' in {}",
                    other as char,
                    quote(part)
                ));
            }
        }
        i += 1;
    }
    Ok((field, char_pos, opts, has_b))
}

fn parse_key_spec(spec: &str, global: OrderOpts) -> Result<KeySpec, String> {
    let (start_part, end_part) = match spec.split_once(',') {
        Some((a, b)) => (a, Some(b)),
        None => (spec, None),
    };
    let (sf, sc, s_opts, s_b) = parse_key_part(start_part, true)?;
    let (ef, ec, e_opts, e_b) = match end_part {
        Some(ep) => {
            let (f, c, o, b) = parse_key_part(ep, false)?;
            (Some(f), c, o, b)
        }
        None => (None, 0, OrderOpts::default(), false),
    };
    let merged_local = OrderOpts {
        ignore_leading_blanks: s_opts.ignore_leading_blanks || e_opts.ignore_leading_blanks,
        dictionary_order: s_opts.dictionary_order || e_opts.dictionary_order,
        ignore_case: s_opts.ignore_case || e_opts.ignore_case,
        general_numeric: s_opts.general_numeric || e_opts.general_numeric,
        ignore_nonprinting: s_opts.ignore_nonprinting || e_opts.ignore_nonprinting,
        month_sort: s_opts.month_sort || e_opts.month_sort,
        human_numeric: s_opts.human_numeric || e_opts.human_numeric,
        numeric: s_opts.numeric || e_opts.numeric,
        version_sort: s_opts.version_sort || e_opts.version_sort,
        reverse: s_opts.reverse || e_opts.reverse,
    };
    let has_local_opts = merged_local.has_any();
    let opts = if has_local_opts { merged_local } else { global };
    Ok(KeySpec {
        start_field: sf,
        start_char: sc,
        start_ignore_blanks: if has_local_opts {
            s_b
        } else {
            global.ignore_leading_blanks
        },
        end_field: ef,
        end_char: ec,
        end_ignore_blanks: if has_local_opts {
            e_b
        } else {
            global.ignore_leading_blanks
        },
        opts,
    })
}

fn is_blank(b: u8) -> bool {
    b == b' ' || b == b'\t'
}

/// Return byte ranges `(start, end)` of each 1-based field in `line`.
fn split_fields(line: &[u8], sep: Option<u8>) -> Vec<(usize, usize)> {
    let mut fields = Vec::new();
    if let Some(delim) = sep {
        let mut start = 0usize;
        for (i, &b) in line.iter().enumerate() {
            if b == delim {
                fields.push((start, i));
                start = i + 1;
            }
        }
        fields.push((start, line.len()));
        return fields;
    }
    // POSIX blank-separated fields: each field starts at the blanks preceding a nonblank run.
    let mut i = 0usize;
    while i < line.len() {
        let start = i;
        while i < line.len() && is_blank(line[i]) {
            i += 1;
        }
        if i == line.len() {
            if fields.is_empty() {
                fields.push((start, i));
            }
            break;
        }
        while i < line.len() && !is_blank(line[i]) {
            i += 1;
        }
        fields.push((start, i));
    }
    fields
}

fn extract_key<'a>(line: &'a [u8], key: &KeySpec, sep: Option<u8>) -> &'a [u8] {
    let fields = split_fields(line, sep);
    let Some(&(mut s_pos, _)) = fields.get(key.start_field.saturating_sub(1)) else {
        return b"";
    };
    if key.start_ignore_blanks {
        while s_pos < line.len() && is_blank(line[s_pos]) {
            s_pos += 1;
        }
    }
    if key.start_char > 1 {
        s_pos = s_pos.saturating_add(key.start_char - 1).min(line.len());
    }

    let e_pos = match key.end_field {
        None => line.len(),
        Some(ef) => match fields.get(ef.saturating_sub(1)) {
            None => line.len(),
            Some(&(fs, fe)) => {
                if key.end_char == 0 {
                    fe
                } else {
                    let mut base = fs;
                    if key.end_ignore_blanks {
                        while base < fe && is_blank(line[base]) {
                            base += 1;
                        }
                    }
                    base.saturating_add(key.end_char).min(fe)
                }
            }
        },
    };

    if s_pos >= e_pos {
        b""
    } else {
        &line[s_pos..e_pos]
    }
}

/// Exact decimal representation of a leading numeric prefix, avoiding float rounding loss.
#[derive(PartialEq, Eq)]
struct NumericValue<'a> {
    neg: bool,
    int_digits: &'a [u8],
    frac_digits: &'a [u8],
}

fn parse_numeric_prefix(bytes: &[u8]) -> (NumericValue<'_>, usize) {
    let mut i = 0;
    while i < bytes.len() && is_blank(bytes[i]) {
        i += 1;
    }
    let mut neg = false;
    if i < bytes.len() && bytes[i] == b'-' {
        neg = true;
        i += 1;
    }
    let int_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    let int_raw = &bytes[int_start..i];
    let mut frac_raw: &[u8] = b"";
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        let frac_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        frac_raw = &bytes[frac_start..i];
    }
    // Strip leading zeros on integer part and trailing zeros on fractional part.
    let int_trimmed = match int_raw.iter().position(|&b| b != b'0') {
        Some(p) => &int_raw[p..],
        None => b"",
    };
    let frac_trimmed = match frac_raw.iter().rposition(|&b| b != b'0') {
        Some(p) => &frac_raw[..=p],
        None => b"",
    };
    let is_zero = int_trimmed.is_empty() && frac_trimmed.is_empty();
    if is_zero {
        neg = false;
    }
    (
        NumericValue {
            neg,
            int_digits: int_trimmed,
            frac_digits: frac_trimmed,
        },
        i,
    )
}

fn cmp_numeric_values(a: &NumericValue<'_>, b: &NumericValue<'_>) -> Ordering {
    match (a.neg, b.neg) {
        (true, false) => return Ordering::Less,
        (false, true) => return Ordering::Greater,
        _ => {}
    }
    let mag = a
        .int_digits
        .len()
        .cmp(&b.int_digits.len())
        .then_with(|| a.int_digits.cmp(b.int_digits))
        .then_with(|| a.frac_digits.cmp(b.frac_digits));
    if a.neg { mag.reverse() } else { mag }
}

fn cmp_numeric(a: &[u8], b: &[u8]) -> Ordering {
    let (va, _) = parse_numeric_prefix(a);
    let (vb, _) = parse_numeric_prefix(b);
    cmp_numeric_values(&va, &vb)
}

fn human_suffix_rank(b: u8) -> u8 {
    match b {
        b'k' | b'K' => 1,
        b'M' => 2,
        b'G' => 3,
        b'T' => 4,
        b'P' => 5,
        b'E' => 6,
        b'Z' => 7,
        b'Y' => 8,
        b'R' => 9,
        b'Q' => 10,
        _ => 0,
    }
}

fn cmp_human_numeric(a: &[u8], b: &[u8]) -> Ordering {
    let (va, ia) = parse_numeric_prefix(a);
    let (vb, ib) = parse_numeric_prefix(b);
    let a_zero = va.int_digits.is_empty() && va.frac_digits.is_empty();
    let b_zero = vb.int_digits.is_empty() && vb.frac_digits.is_empty();
    let rank_a = if a_zero {
        0
    } else {
        a.get(ia).copied().map_or(0, human_suffix_rank)
    };
    let rank_b = if b_zero {
        0
    } else {
        b.get(ib).copied().map_or(0, human_suffix_rank)
    };
    match (va.neg, vb.neg) {
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        (false, false) => rank_a
            .cmp(&rank_b)
            .then_with(|| cmp_numeric_values(&va, &vb)),
        (true, true) => rank_b
            .cmp(&rank_a)
            .then_with(|| cmp_numeric_values(&va, &vb)),
    }
}

fn parse_general_float(bytes: &[u8]) -> Option<f64> {
    let mut i = 0;
    while i < bytes.len() && is_blank(bytes[i]) {
        i += 1;
    }
    let tb = &bytes[i..];
    // Scan ASCII float prefix byte-by-byte so trailing non-UTF-8 bytes (e.g. "42\xff")
    // do not reject a valid leading number.
    let mut end = 0;
    if end < tb.len() && matches!(tb[end], b'+' | b'-') {
        end += 1;
    }
    let after_sign = &tb[end..];
    if after_sign.len() >= 8 && after_sign[..8].eq_ignore_ascii_case(b"infinity") {
        end += 8;
        return core::str::from_utf8(&tb[..end]).ok()?.parse::<f64>().ok();
    }
    if after_sign.len() >= 3
        && (after_sign[..3].eq_ignore_ascii_case(b"inf")
            || after_sign[..3].eq_ignore_ascii_case(b"nan"))
    {
        end += 3;
        return core::str::from_utf8(&tb[..end]).ok()?.parse::<f64>().ok();
    }
    let mut has_digit = false;
    while end < tb.len() && tb[end].is_ascii_digit() {
        has_digit = true;
        end += 1;
    }
    if end < tb.len() && tb[end] == b'.' {
        end += 1;
        while end < tb.len() && tb[end].is_ascii_digit() {
            has_digit = true;
            end += 1;
        }
    }
    if !has_digit {
        return None;
    }
    if end < tb.len() && matches!(tb[end], b'e' | b'E') {
        let save = end;
        end += 1;
        if end < tb.len() && matches!(tb[end], b'+' | b'-') {
            end += 1;
        }
        let exp_start = end;
        while end < tb.len() && tb[end].is_ascii_digit() {
            end += 1;
        }
        if end == exp_start {
            end = save;
        }
    }
    core::str::from_utf8(&tb[..end]).ok()?.parse::<f64>().ok()
}

fn cmp_general_numeric(a: &[u8], b: &[u8]) -> Ordering {
    match (parse_general_float(a), parse_general_float(b)) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Less,
        (Some(_), None) => Ordering::Greater,
        (Some(fa), Some(fb)) => match (fa.is_nan(), fb.is_nan()) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            (false, false) => fa.partial_cmp(&fb).unwrap_or(Ordering::Equal),
        },
    }
}

fn parse_month(bytes: &[u8]) -> u8 {
    let mut i = 0;
    while i < bytes.len() && is_blank(bytes[i]) {
        i += 1;
    }
    if i + 3 > bytes.len() {
        return 0;
    }
    let tri = [
        bytes[i].to_ascii_uppercase(),
        bytes[i + 1].to_ascii_uppercase(),
        bytes[i + 2].to_ascii_uppercase(),
    ];
    match &tri {
        b"JAN" => 1,
        b"FEB" => 2,
        b"MAR" => 3,
        b"APR" => 4,
        b"MAY" => 5,
        b"JUN" => 6,
        b"JUL" => 7,
        b"AUG" => 8,
        b"SEP" => 9,
        b"OCT" => 10,
        b"NOV" => 11,
        b"DEC" => 12,
        _ => 0,
    }
}

fn cmp_lex_filtered(a: &[u8], b: &[u8], opts: OrderOpts) -> Ordering {
    let mut ia = 0usize;
    let mut ib = 0usize;
    if opts.ignore_leading_blanks {
        while ia < a.len() && is_blank(a[ia]) {
            ia += 1;
        }
        while ib < b.len() && is_blank(b[ib]) {
            ib += 1;
        }
    }
    let keep = |c: u8| -> bool {
        if opts.dictionary_order && !(c.is_ascii_alphanumeric() || is_blank(c)) {
            return false;
        }
        if opts.ignore_nonprinting && !(32..=126).contains(&c) {
            return false;
        }
        true
    };
    let norm = |c: u8| -> u8 {
        if opts.ignore_case {
            c.to_ascii_uppercase()
        } else {
            c
        }
    };
    loop {
        while ia < a.len() && !keep(a[ia]) {
            ia += 1;
        }
        while ib < b.len() && !keep(b[ib]) {
            ib += 1;
        }
        match (a.get(ia), b.get(ib)) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(&ca), Some(&cb)) => {
                let ord = norm(ca).cmp(&norm(cb));
                if ord != Ordering::Equal {
                    return ord;
                }
                ia += 1;
                ib += 1;
            }
        }
    }
}

/// Strip trailing file extensions matching `(\.[A-Za-z~][A-Za-z0-9~]*)*$`
/// per GNU `filevercmp` so version stems compare before extension suffixes.
fn match_version_prefix_len(s: &[u8]) -> usize {
    let mut len = s.len();
    let mut i = 0;
    let mut ext_start: Option<usize> = None;
    while i < s.len() {
        if s[i] == b'.' {
            let mut j = i + 1;
            if j < s.len() && (s[j].is_ascii_alphabetic() || s[j] == b'~') {
                j += 1;
                while j < s.len() && (s[j].is_ascii_alphanumeric() || s[j] == b'~') {
                    j += 1;
                }
                if ext_start.is_none() {
                    ext_start = Some(i);
                }
                i = j;
                continue;
            }
        }
        ext_start = None;
        i += 1;
    }
    if let Some(start) = ext_start
        && start > 0
    {
        len = start;
    }
    len
}

fn version_char_order(c: Option<u8>) -> i32 {
    match c {
        None => 0,
        Some(b'~') => -1,
        Some(b) if b.is_ascii_digit() => 0,
        Some(b) if b.is_ascii_alphabetic() => i32::from(b),
        Some(b) => i32::from(b) + 256,
    }
}

fn verrevcmp(a: &[u8], b: &[u8]) -> Ordering {
    let mut ia = 0usize;
    let mut ib = 0usize;
    while ia < a.len() || ib < b.len() {
        while (ia < a.len() && !a[ia].is_ascii_digit()) || (ib < b.len() && !b[ib].is_ascii_digit())
        {
            let ca = a.get(ia).copied().filter(|c| !c.is_ascii_digit());
            let cb = b.get(ib).copied().filter(|c| !c.is_ascii_digit());
            let ord = version_char_order(ca).cmp(&version_char_order(cb));
            if ord != Ordering::Equal {
                return ord;
            }
            if ca.is_some() {
                ia += 1;
            }
            if cb.is_some() {
                ib += 1;
            }
        }
        while ia < a.len() && a[ia] == b'0' {
            ia += 1;
        }
        while ib < b.len() && b[ib] == b'0' {
            ib += 1;
        }
        let mut first_diff = Ordering::Equal;
        while ia < a.len() && a[ia].is_ascii_digit() && ib < b.len() && b[ib].is_ascii_digit() {
            if first_diff == Ordering::Equal && a[ia] != b[ib] {
                first_diff = a[ia].cmp(&b[ib]);
            }
            ia += 1;
            ib += 1;
        }
        if ia < a.len() && a[ia].is_ascii_digit() {
            return Ordering::Greater;
        }
        if ib < b.len() && b[ib].is_ascii_digit() {
            return Ordering::Less;
        }
        if first_diff != Ordering::Equal {
            return first_diff;
        }
    }
    Ordering::Equal
}

/// GNU `filevercmp`-compatible version comparison (letters sort before `-`, `~` sorts first).
fn cmp_version(a: &[u8], b: &[u8]) -> Ordering {
    if a == b {
        return Ordering::Equal;
    }
    if a.is_empty() {
        return Ordering::Less;
    }
    if b.is_empty() {
        return Ordering::Greater;
    }
    if a == b"." {
        return Ordering::Less;
    }
    if b == b"." {
        return Ordering::Greater;
    }
    if a == b".." {
        return Ordering::Less;
    }
    if b == b".." {
        return Ordering::Greater;
    }
    match (a[0] == b'.', b[0] == b'.') {
        (true, false) => return Ordering::Less,
        (false, true) => return Ordering::Greater,
        _ => {}
    }
    let a_rest = if a[0] == b'.' { &a[1..] } else { a };
    let b_rest = if b[0] == b'.' { &b[1..] } else { b };
    let a_stem = &a_rest[..match_version_prefix_len(a_rest)];
    let b_stem = &b_rest[..match_version_prefix_len(b_rest)];
    let ord = verrevcmp(a_stem, b_stem);
    if ord != Ordering::Equal {
        return ord;
    }
    let ord_full = verrevcmp(a_rest, b_rest);
    if ord_full != Ordering::Equal {
        return ord_full;
    }
    a.cmp(b)
}

fn cmp_slice_with_opts(a: &[u8], b: &[u8], opts: OrderOpts) -> Ordering {
    let ord = if opts.numeric {
        cmp_numeric(a, b)
    } else if opts.human_numeric {
        cmp_human_numeric(a, b)
    } else if opts.general_numeric {
        cmp_general_numeric(a, b)
    } else if opts.month_sort {
        parse_month(a).cmp(&parse_month(b))
    } else if opts.version_sort {
        cmp_version(a, b)
    } else {
        cmp_lex_filtered(a, b, opts)
    };
    if opts.reverse { ord.reverse() } else { ord }
}

struct SortConfig {
    global: OrderOpts,
    keys: Vec<KeySpec>,
    sep: Option<u8>,
    unique: bool,
    stable: bool,
    delim: u8,
}

impl SortConfig {
    fn cmp_keys(&self, a: &[u8], b: &[u8]) -> Ordering {
        if self.keys.is_empty() {
            return cmp_slice_with_opts(a, b, self.global);
        }
        for key in &self.keys {
            let ka = extract_key(a, key, self.sep);
            let kb = extract_key(b, key, self.sep);
            let ord = cmp_slice_with_opts(ka, kb, key.opts);
            if ord != Ordering::Equal {
                return ord;
            }
        }
        Ordering::Equal
    }

    fn cmp_lines(&self, a: &[u8], b: &[u8]) -> Ordering {
        let ord = self.cmp_keys(a, b);
        if ord != Ordering::Equal || self.stable || self.unique {
            return ord;
        }
        let tie = a.cmp(b);
        if self.global.reverse {
            tie.reverse()
        } else {
            tie
        }
    }
}

fn write_sorted_output(
    lines: &[Vec<u8>],
    cfg: &SortConfig,
    output_path: Option<&str>,
) -> fe_ulib::Result<()> {
    let write_to = |writer: &mut dyn Write| -> fe_ulib::Result<()> {
        let mut prev: Option<&[u8]> = None;
        for line in lines {
            if cfg.unique
                && let Some(p) = prev
                && cfg.cmp_keys(p, line) == Ordering::Equal
            {
                continue;
            }
            writer.write_all(line)?;
            writer.write_all(&[cfg.delim])?;
            prev = Some(line.as_slice());
        }
        writer.flush()
    };

    if let Some(path) = output_path {
        let mut buf = Vec::new();
        write_to(&mut buf)?;
        fs::write_atomic(path, &buf)?;
        Ok(())
    } else {
        let mut out = BufWriter::with_capacity(BLOCK, fe_ulib::io::stdout());
        write_to(&mut out)
    }
}

struct MergeItem<'a> {
    line: Vec<u8>,
    source_idx: usize,
    cfg: &'a SortConfig,
}

impl PartialEq for MergeItem<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for MergeItem<'_> {}

impl PartialOrd for MergeItem<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for MergeItem<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        // Reverse because `BinaryHeap` is a max-heap and we want the smallest line first.
        self.cfg
            .cmp_lines(&other.line, &self.line)
            .then_with(|| other.source_idx.cmp(&self.source_idx))
    }
}

/// The `sort` command: sort lines of text files.
pub fn sort(args: &[String]) -> i32 {
    let cmd = Command::new("sort")
        .about("Write sorted concatenation of all files to standard output")
        .flag('b', "ignore-leading-blanks", "Ignore leading blanks")
        .flag(
            'd',
            "dictionary-order",
            "Consider only blanks and alphanumeric characters",
        )
        .flag(
            'f',
            "ignore-case",
            "Fold lower case to upper case characters",
        )
        .flag(
            'g',
            "general-numeric-sort",
            "Compare according to general numerical value",
        )
        .flag(
            'i',
            "ignore-nonprinting",
            "Consider only printable characters",
        )
        .flag('M', "month-sort", "Compare month names (JAN to DEC)")
        .flag(
            'h',
            "human-numeric-sort",
            "Compare human readable numbers (e.g. 2K 1G)",
        )
        .flag(
            'n',
            "numeric-sort",
            "Compare according to string numerical value",
        )
        .flag(
            'V',
            "version-sort",
            "Natural sort of version numbers within text",
        )
        .flag('r', "reverse", "Reverse the result of comparisons")
        .flag('c', "check", "Check for sorted input, do not sort")
        .flag('C', "", "Like -c, but do not report first bad line")
        .option('k', "key", "KEYDEF", "Sort via a key")
        .flag('m', "merge", "Merge already sorted files, do not sort")
        .option(
            'o',
            "output",
            "FILE",
            "Write result to FILE instead of standard output",
        )
        .flag(
            's',
            "stable",
            "Stabilize sort by disabling last-resort comparison",
        )
        .option(
            't',
            "field-separator",
            "SEP",
            "Use SEP instead of non-blank to blank transition",
        )
        .flag('u', "unique", "Output only the first of an equal run")
        .flag('z', "zero-terminated", "Line delimiter is NUL, not newline")
        .positional(
            "FILE",
            "Input files, or - for standard input",
            0,
            usize::MAX,
        );
    let m = match options(&cmd, args) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let global = OrderOpts {
        ignore_leading_blanks: m.flag("ignore-leading-blanks"),
        dictionary_order: m.flag("dictionary-order"),
        ignore_case: m.flag("ignore-case"),
        general_numeric: m.flag("general-numeric-sort"),
        ignore_nonprinting: m.flag("ignore-nonprinting"),
        month_sort: m.flag("month-sort"),
        human_numeric: m.flag("human-numeric-sort"),
        numeric: m.flag("numeric-sort"),
        version_sort: m.flag("version-sort"),
        reverse: m.flag("reverse"),
    };

    let sep = match m.value("field-separator") {
        None => None,
        Some(s) => {
            let bytes = s.as_bytes();
            if bytes.len() != 1 {
                return usage("sort", format!("multi-character tab {}", quote(s)));
            }
            Some(bytes[0])
        }
    };

    let mut keys = Vec::new();
    for spec in m.values("key") {
        match parse_key_spec(spec, global) {
            Ok(k) => keys.push(k),
            Err(msg) => return usage("sort", msg),
        }
    }

    let cfg = SortConfig {
        global,
        keys,
        sep,
        unique: m.flag("unique"),
        stable: m.flag("stable"),
        delim: if m.flag("zero-terminated") {
            b'\0'
        } else {
            b'\n'
        },
    };

    let files = or_stdin(m.positionals());
    let check_only = m.flag("check") || m.flag("C");
    let quiet_check = m.flag("C") && !m.flag("check");

    if check_only {
        if files.len() > 1 {
            return usage("sort", format!("extra operand {}", quote(&files[1])));
        }
        let path = &files[0];
        let mut reader = match open_buffered(path) {
            Ok(r) => r,
            Err(e) => {
                warn!("sort", "cannot read {}: {e}", display_name(path));
                return 2;
            }
        };
        let mut prev: Option<Vec<u8>> = None;
        let mut line = Vec::new();
        let mut line_no: u64 = 0;
        loop {
            match next_line(&mut reader, cfg.delim, &mut line) {
                Ok(Some(_)) => {
                    line_no += 1;
                    if let Some(ref p) = prev {
                        let ord = cfg.cmp_lines(p, &line);
                        let bad = if cfg.unique {
                            ord != Ordering::Less
                        } else {
                            ord == Ordering::Greater
                        };
                        if bad {
                            if !quiet_check {
                                let sample = String::from_utf8_lossy(&line);
                                warn!(
                                    "sort",
                                    "{}:{line_no}: disorder: {sample}",
                                    display_name(path)
                                );
                            }
                            return 1;
                        }
                    }
                    prev = Some(line.clone());
                }
                Ok(None) => return 0,
                Err(e) => {
                    warn!("sort", "{}: {e}", display_name(path));
                    return 2;
                }
            }
        }
    }

    if m.flag("merge") {
        let mut readers = Vec::with_capacity(files.len());
        for path in &files {
            match open_buffered(path) {
                Ok(r) => readers.push(r),
                Err(e) => {
                    warn!("sort", "cannot read {}: {e}", display_name(path));
                    return 2;
                }
            }
        }
        let mut heap: BinaryHeap<MergeItem<'_>> = BinaryHeap::new();
        for (idx, reader) in readers.iter_mut().enumerate() {
            let mut line = Vec::new();
            match next_line(reader, cfg.delim, &mut line) {
                Ok(Some(_)) => heap.push(MergeItem {
                    line,
                    source_idx: idx,
                    cfg: &cfg,
                }),
                Ok(None) => {}
                Err(e) => {
                    warn!("sort", "{}: {e}", display_name(&files[idx]));
                    return 2;
                }
            }
        }
        // Stream `-m -o` through a unique temp file in the destination directory instead
        // of buffering the entire merged output in memory.
        enum MergeSink {
            Stdout(BufWriter<fe_ulib::io::Stdout>),
            TempFile {
                writer: BufWriter<File>,
                temp_path: String,
                target: String,
                mode: u32,
            },
        }
        let mut sink = if let Some(out_path) = m.value("output") {
            let target = match fs::canonicalize(out_path) {
                Ok(c) => c,
                Err(_) => String::from(out_path),
            };
            let existing_mode = fs::metadata(&target)
                .ok()
                .map(|meta| meta.mode())
                .unwrap_or(0o644);
            let dir = match fe_path::parent(&target) {
                Some("") | None => ".",
                Some(d) => d,
            };
            let base = fe_path::file_name(&target).unwrap_or("sort");
            let mut keep = base.len().min(200);
            while !base.is_char_boundary(keep) {
                keep -= 1;
            }
            let (temp_path, file) = loop {
                let candidate = fe_path::join(
                    dir,
                    &format!(".{}.sort.{:016x}.tmp", &base[..keep], rand::u64()),
                );
                match OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&candidate)
                {
                    Ok(f) => break (candidate, f),
                    Err(Errno::EEXIST) => {}
                    Err(e) => {
                        warn!("sort", "{out_path}: {e}");
                        return 2;
                    }
                }
            };
            MergeSink::TempFile {
                writer: BufWriter::with_capacity(BLOCK, file),
                temp_path,
                target,
                mode: existing_mode,
            }
        } else {
            MergeSink::Stdout(BufWriter::with_capacity(BLOCK, fe_ulib::io::stdout()))
        };

        let mut prev: Option<Vec<u8>> = None;
        let mut merge_err: Option<Errno> = None;
        while let Some(item) = heap.pop() {
            let emit = !matches!(&prev, Some(p) if cfg.unique && cfg.cmp_keys(p, &item.line) == Ordering::Equal);
            if emit {
                let write_res = match &mut sink {
                    MergeSink::Stdout(w) => w
                        .write_all(&item.line)
                        .and_then(|()| w.write_all(&[cfg.delim])),
                    MergeSink::TempFile { writer, .. } => writer
                        .write_all(&item.line)
                        .and_then(|()| writer.write_all(&[cfg.delim])),
                };
                if let Err(e) = write_res {
                    merge_err = Some(e);
                    break;
                }
                prev = Some(item.line);
            }
            let mut next = Vec::new();
            match next_line(&mut readers[item.source_idx], cfg.delim, &mut next) {
                Ok(Some(_)) => heap.push(MergeItem {
                    line: next,
                    source_idx: item.source_idx,
                    cfg: &cfg,
                }),
                Ok(None) => {}
                Err(e) => {
                    if let MergeSink::TempFile { temp_path, .. } = sink {
                        let _ = fs::remove_file(&temp_path);
                    }
                    warn!("sort", "{}: {e}", display_name(&files[item.source_idx]));
                    return 2;
                }
            }
        }
        // Drop input readers before finalizing rename on platforms sensitive to open files.
        drop(readers);

        match sink {
            MergeSink::Stdout(mut w) => {
                let res = match merge_err {
                    Some(e) => Err(e),
                    None => w.flush(),
                };
                match res {
                    Ok(()) | Err(Errno::EPIPE) => return 0,
                    Err(e) => {
                        warn!("sort", "write failed: {e}");
                        return 2;
                    }
                }
            }
            MergeSink::TempFile {
                mut writer,
                temp_path,
                target,
                mode,
            } => {
                let res = match merge_err {
                    Some(e) => Err(e),
                    None => writer.flush().and_then(|()| {
                        let _ = fs::set_permissions(&temp_path, Permissions::from_mode(mode));
                        fs::rename(&temp_path, &target)
                    }),
                };
                if let Err(e) = res {
                    let _ = fs::remove_file(&temp_path);
                    warn!("sort", "{target}: {e}");
                    return 2;
                }
                return 0;
            }
        }
    }

    let mut lines: Vec<Vec<u8>> = Vec::new();
    let mut line = Vec::new();
    for path in &files {
        let mut reader = match open_buffered(path) {
            Ok(r) => r,
            Err(e) => {
                warn!("sort", "cannot read {}: {e}", display_name(path));
                return 2;
            }
        };
        loop {
            match next_line(&mut reader, cfg.delim, &mut line) {
                Ok(Some(_)) => lines.push(line.clone()),
                Ok(None) => break,
                Err(e) => {
                    warn!("sort", "{}: {e}", display_name(path));
                    return 2;
                }
            }
        }
    }

    lines.sort_by(|a, b| cfg.cmp_lines(a, b));
    if let Err(e) = write_sorted_output(&lines, &cfg, m.value("output")) {
        warn!("sort", "write failed: {e}");
        return 2;
    }
    0
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AllRepeated {
    None,
    Prepend,
    Separate,
}

fn uniq_key(
    line: &[u8],
    skip_fields: usize,
    skip_chars: usize,
    check_chars: Option<usize>,
) -> &[u8] {
    let mut i = 0;
    for _ in 0..skip_fields {
        while i < line.len() && is_blank(line[i]) {
            i += 1;
        }
        while i < line.len() && !is_blank(line[i]) {
            i += 1;
        }
    }
    let slice = &line[i..];
    if let Ok(text) = core::str::from_utf8(slice) {
        let start = text
            .char_indices()
            .nth(skip_chars)
            .map_or(text.len(), |(idx, _)| idx);
        let rest = &text[start..];
        let end = match check_chars {
            Some(limit) => rest
                .char_indices()
                .nth(limit)
                .map_or(rest.len(), |(idx, _)| idx),
            None => rest.len(),
        };
        return &rest.as_bytes()[..end];
    }
    let start = skip_chars.min(slice.len());
    let rest = &slice[start..];
    let end = check_chars.map_or(rest.len(), |limit| limit.min(rest.len()));
    &rest[..end]
}

fn uniq_equal(
    a: &[u8],
    b: &[u8],
    skip_fields: usize,
    skip_chars: usize,
    check_chars: Option<usize>,
    ignore_case: bool,
) -> bool {
    let ka = uniq_key(a, skip_fields, skip_chars, check_chars);
    let kb = uniq_key(b, skip_fields, skip_chars, check_chars);
    if ignore_case {
        ka.eq_ignore_ascii_case(kb)
    } else {
        ka == kb
    }
}

/// The `uniq` command: report or omit repeated lines.
pub fn uniq(args: &[String]) -> i32 {
    let cmd = Command::new("uniq")
        .about("Filter adjacent matching lines from input")
        .flag('c', "count", "Prefix lines by the number of occurrences")
        .flag(
            'd',
            "repeated",
            "Only print duplicate lines, one for each group",
        )
        .optional_value(
            'D',
            "all-repeated",
            "METHOD",
            "Print all duplicate lines (none, prepend, separate)",
        )
        .option(
            'f',
            "skip-fields",
            "N",
            "Avoid comparing the first N fields",
        )
        .flag(
            'i',
            "ignore-case",
            "Ignore differences in case when comparing",
        )
        .option(
            's',
            "skip-chars",
            "N",
            "Avoid comparing the first N characters",
        )
        .flag('u', "unique", "Only print unique lines")
        .option(
            'w',
            "check-chars",
            "N",
            "Compare no more than N characters in lines",
        )
        .flag('z', "zero-terminated", "Line delimiter is NUL, not newline")
        .positional("FILE", "Optional input file and output file", 0, 2);
    let m = match options(&cmd, args) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let count_flag = m.flag("count");
    let repeated_only = m.flag("repeated");
    let unique_only = m.flag("unique");
    let ignore_case = m.flag("ignore-case");
    let delim = if m.flag("zero-terminated") {
        b'\0'
    } else {
        b'\n'
    };

    let all_repeated = if m.flag("all-repeated") {
        if count_flag {
            return usage(
                "uniq",
                "printing all duplicated lines and repeat counts is meaningless",
            );
        }
        match m.value("all-repeated") {
            None | Some("") | Some("none") => Some(AllRepeated::None),
            Some("prepend") => Some(AllRepeated::Prepend),
            Some("separate") => Some(AllRepeated::Separate),
            Some(other) => {
                return usage(
                    "uniq",
                    format!("invalid argument {} for --all-repeated", quote(other)),
                );
            }
        }
    } else {
        None
    };

    let skip_fields: usize = match m.value("skip-fields") {
        None => 0,
        Some(s) => match s.parse() {
            Ok(v) => v,
            Err(_) => {
                return usage(
                    "uniq",
                    format!("invalid number of fields to skip: {}", quote(s)),
                );
            }
        },
    };
    let skip_chars: usize = match m.value("skip-chars") {
        None => 0,
        Some(s) => match s.parse() {
            Ok(v) => v,
            Err(_) => {
                return usage(
                    "uniq",
                    format!("invalid number of bytes to skip: {}", quote(s)),
                );
            }
        },
    };
    let check_chars: Option<usize> = match m.value("check-chars") {
        None => None,
        Some(s) => match s.parse() {
            Ok(v) => Some(v),
            Err(_) => {
                return usage(
                    "uniq",
                    format!("invalid number of bytes to compare: {}", quote(s)),
                );
            }
        },
    };

    let pos = m.positionals();
    let in_path = pos.first().map_or("-", String::as_str);
    let out_path = pos.get(1).map(String::as_str);

    let mut reader = match open_buffered(in_path) {
        Ok(r) => r,
        Err(e) => {
            warn!("uniq", "{}: {e}", display_name(in_path));
            return 1;
        }
    };

    let mut out_file = match out_path {
        Some(p) if p != "-" => match File::create(p) {
            Ok(f) => Some(BufWriter::with_capacity(BLOCK, f)),
            Err(e) => {
                warn!("uniq", "{p}: {e}");
                return 1;
            }
        },
        _ => None,
    };

    let mut emit_bytes = |bytes: &[u8]| -> fe_ulib::Result<()> {
        if let Some(ref mut f) = out_file {
            f.write_all(bytes)
        } else {
            put(bytes);
            Ok(())
        }
    };

    let mut prev: Option<Vec<u8>> = None;
    let mut group_count: u64 = 0;
    let mut group_lines: Vec<Vec<u8>> = Vec::new();
    let mut emitted_groups: u64 = 0;
    let mut line = Vec::new();

    let flush_group = |first: &[u8],
                       count: u64,
                       members: &[Vec<u8>],
                       emitted_groups: &mut u64,
                       emit: &mut dyn FnMut(&[u8]) -> fe_ulib::Result<()>|
     -> fe_ulib::Result<()> {
        if let Some(mode) = all_repeated {
            if count > 1 {
                let start = usize::from(unique_only);
                if start < members.len() {
                    if (mode == AllRepeated::Prepend)
                        || (mode == AllRepeated::Separate && *emitted_groups > 0)
                    {
                        emit(&[delim])?;
                    }
                    for item in &members[start..] {
                        emit(item)?;
                        emit(&[delim])?;
                    }
                    *emitted_groups += 1;
                }
            }
            return Ok(());
        }
        let show = match (repeated_only, unique_only) {
            (true, true) => false,
            (true, false) => count > 1,
            (false, true) => count == 1,
            (false, false) => true,
        };
        if show {
            if count_flag {
                let prefix = format!("{count:>7} ");
                emit(prefix.as_bytes())?;
            }
            emit(first)?;
            emit(&[delim])?;
            *emitted_groups += 1;
        }
        Ok(())
    };

    loop {
        match next_line(&mut reader, delim, &mut line) {
            Ok(Some(_)) => {
                if let Some(ref p) = prev {
                    if uniq_equal(p, &line, skip_fields, skip_chars, check_chars, ignore_case) {
                        group_count += 1;
                        if all_repeated.is_some() {
                            group_lines.push(line.clone());
                        }
                        continue;
                    }
                    if let Err(e) = flush_group(
                        p,
                        group_count,
                        &group_lines,
                        &mut emitted_groups,
                        &mut emit_bytes,
                    ) {
                        warn!("uniq", "write error: {e}");
                        return 1;
                    }
                }
                group_count = 1;
                if all_repeated.is_some() {
                    group_lines.clear();
                    group_lines.push(line.clone());
                }
                prev = Some(line.clone());
            }
            Ok(None) => {
                if let Some(ref p) = prev
                    && let Err(e) = flush_group(
                        p,
                        group_count,
                        &group_lines,
                        &mut emitted_groups,
                        &mut emit_bytes,
                    )
                {
                    warn!("uniq", "write error: {e}");
                    return 1;
                }
                break;
            }
            Err(e) => {
                warn!("uniq", "{}: {e}", display_name(in_path));
                return 1;
            }
        }
    }

    if let Some(ref mut f) = out_file
        && let Err(e) = f.flush()
    {
        warn!("uniq", "write error: {e}");
        return 1;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeric_and_human_comparisons() {
        assert_eq!(cmp_numeric(b"-10", b"-2"), Ordering::Less);
        assert_eq!(cmp_numeric(b"2.5", b"2.50"), Ordering::Equal);
        assert_eq!(
            cmp_numeric(b"999999999999999999991", b"999999999999999999992"),
            Ordering::Less
        );

        assert_eq!(cmp_human_numeric(b"500", b"1K"), Ordering::Less);
        assert_eq!(cmp_human_numeric(b"2K", b"1M"), Ordering::Less);
        assert_eq!(cmp_human_numeric(b"1G", b"500M"), Ordering::Greater);
        assert_eq!(cmp_human_numeric(b"-2K", b"-500"), Ordering::Less);
    }

    #[test]
    fn key_extraction_and_months() {
        let k = parse_key_spec("2,2n", OrderOpts::default()).unwrap();
        assert_eq!(extract_key(b"a:20:x", &k, Some(b':')), b"20");
        assert_eq!(extract_key(b"alpha   12  beta", &k, None), b"   12");
        assert_eq!(parse_month(b"jan"), 1);
        assert_eq!(parse_month(b"  DEC"), 12);
        assert_eq!(parse_month(b"foo"), 0);
    }

    #[test]
    fn uniq_skip_and_case_matching() {
        assert!(uniq_equal(b"one foo", b"two FOO", 1, 0, None, true));
        assert!(!uniq_equal(b"one foo", b"two FOO", 1, 0, None, false));
        assert!(uniq_equal(b"abcdef", b"abcxyz", 0, 0, Some(3), false));
    }
}
