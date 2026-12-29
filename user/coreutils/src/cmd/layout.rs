//! `cut`, `paste`, `fold`, `fmt` and `column`.

use alloc::vec;

use fe_ulib::io::{BufReader, stdout};
use fe_ulib::prelude::*;
use fe_ulib::term;
use fe_util::args::Command;
use fe_util::text::width::{char_width, str_width};

use crate::util::input::{Input, display_name, next_line, open_buffered, or_stdin};
use crate::util::{options, put, quote, usage, warn};

/// A 1-based inclusive range `[start, end]` where `end == usize::MAX` means unbounded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Range1 {
    start: usize,
    end: usize,
}

fn parse_ranges(spec: &str) -> Result<Vec<Range1>, String> {
    if spec.is_empty() {
        return Err(String::from("list must not be empty"));
    }
    let mut ranges = Vec::new();
    for item in spec.split(',') {
        if item.is_empty() {
            return Err(format!("invalid range in {}", quote(spec)));
        }
        let range = if let Some((a, b)) = item.split_once('-') {
            if a.is_empty() && b.is_empty() {
                return Err(String::from("invalid range with no endpoint: '-'"));
            }
            let start = if a.is_empty() {
                1
            } else {
                let v: usize = a
                    .parse()
                    .map_err(|_| format!("invalid value {}", quote(a)))?;
                if v == 0 {
                    return Err(String::from("fields and positions are numbered from 1"));
                }
                v
            };
            let end = if b.is_empty() {
                usize::MAX
            } else {
                let v: usize = b
                    .parse()
                    .map_err(|_| format!("invalid value {}", quote(b)))?;
                if v == 0 {
                    return Err(String::from("fields and positions are numbered from 1"));
                }
                v
            };
            if start > end {
                return Err(format!("invalid decreasing range {}", quote(item)));
            }
            Range1 { start, end }
        } else {
            let v: usize = item
                .parse()
                .map_err(|_| format!("invalid value {}", quote(item)))?;
            if v == 0 {
                return Err(String::from("fields and positions are numbered from 1"));
            }
            Range1 { start: v, end: v }
        };
        ranges.push(range);
    }
    ranges.sort_by_key(|r| (r.start, r.end));
    let mut merged: Vec<Range1> = Vec::with_capacity(ranges.len());
    for r in ranges {
        if let Some(last) = merged.last_mut()
            && r.start <= last.end.saturating_add(1)
        {
            last.end = last.end.max(r.end);
            continue;
        }
        merged.push(r);
    }
    Ok(merged)
}

fn selected(pos1: usize, ranges: &[Range1], complement: bool) -> bool {
    let hit = ranges.iter().any(|r| pos1 >= r.start && pos1 <= r.end);
    hit != complement
}

enum CutMode {
    Bytes,
    Chars,
    Fields { delim: char, only_delimited: bool },
}

/// The `cut` command.
pub fn cut(args: &[String]) -> i32 {
    let command = Command::new("cut")
        .about("Print selected parts of lines from each file.")
        .option('b', "bytes", "LIST", "Select only these bytes")
        .option('c', "characters", "LIST", "Select only these characters")
        .option(
            'd',
            "delimiter",
            "DELIM",
            "Use DELIM instead of TAB for field delimiter",
        )
        .option('f', "fields", "LIST", "Select only these fields")
        .flag('n', "", "Ignored for compatibility")
        .flag(
            None,
            "complement",
            "Complement the set of selected bytes, characters or fields",
        )
        .flag(
            's',
            "only-delimited",
            "Do not print lines not containing delimiters",
        )
        .option(
            None,
            "output-delimiter",
            "STRING",
            "Use STRING as the output delimiter",
        )
        .flag('z', "zero-terminated", "Line delimiter is NUL, not newline")
        .positional("FILE", "Input files", 0, usize::MAX);

    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let mode_count = usize::from(matches.flag("bytes"))
        + usize::from(matches.flag("characters"))
        + usize::from(matches.flag("fields"));
    if mode_count == 0 {
        return usage(
            "cut",
            "you must specify a list of bytes, characters or fields",
        );
    }
    if mode_count > 1 {
        return usage("cut", "only one type of list may be specified");
    }

    let (mode, spec) = if let Some(s) = matches.value("bytes") {
        (CutMode::Bytes, s)
    } else if let Some(s) = matches.value("characters") {
        (CutMode::Chars, s)
    } else if let Some(s) = matches.value("fields") {
        let delim = match matches.value("delimiter") {
            Some(d) => {
                let mut chars = d.chars();
                match (chars.next(), chars.next()) {
                    (Some(c), None) => c,
                    _ => return usage("cut", "the delimiter must be a single character"),
                }
            }
            None => '\t',
        };
        (
            CutMode::Fields {
                delim,
                only_delimited: matches.flag("only-delimited"),
            },
            s,
        )
    } else {
        return usage("cut", "missing list specification");
    };

    if !matches!(mode, CutMode::Fields { .. }) {
        if matches.flag("delimiter") {
            return usage(
                "cut",
                "an input delimiter may be specified only when operating on fields",
            );
        }
        if matches.flag("only-delimited") {
            return usage(
                "cut",
                "suppressing non-delimited lines makes sense only when operating on fields",
            );
        }
    }

    let ranges = match parse_ranges(spec) {
        Ok(r) => r,
        Err(msg) => return usage("cut", msg),
    };
    let complement = matches.flag("complement");
    let line_delim = if matches.flag("zero-terminated") {
        b'\0'
    } else {
        b'\n'
    };
    let out_delim: Option<String> = matches.value("output-delimiter").map(String::from);

    let mut failed = false;
    let mut line = Vec::new();
    let mut out = Vec::new();

    for name in or_stdin(matches.positionals()) {
        let mut reader = match open_buffered(&name) {
            Ok(r) => r,
            Err(e) => {
                warn!("cut", "{}: {e}", display_name(&name));
                failed = true;
                continue;
            }
        };
        loop {
            match next_line(&mut reader, line_delim, &mut line) {
                Ok(None) => break,
                Ok(Some(_)) => {
                    out.clear();
                    match mode {
                        CutMode::Bytes => {
                            let sep = out_delim.as_deref().unwrap_or("");
                            let mut prev_in = false;
                            let mut had_any = false;
                            for (i, &b) in line.iter().enumerate() {
                                let keep = selected(i + 1, &ranges, complement);
                                if keep {
                                    if !prev_in && had_any && !sep.is_empty() {
                                        out.extend_from_slice(sep.as_bytes());
                                    }
                                    out.push(b);
                                    had_any = true;
                                }
                                prev_in = keep;
                            }
                            out.push(line_delim);
                            put(&out);
                        }
                        CutMode::Chars => {
                            let text = String::from_utf8_lossy(&line);
                            let sep = out_delim.as_deref().unwrap_or("");
                            let mut prev_in = false;
                            let mut had_any = false;
                            let mut buf = [0u8; 4];
                            for (i, ch) in text.chars().enumerate() {
                                let keep = selected(i + 1, &ranges, complement);
                                if keep {
                                    if !prev_in && had_any && !sep.is_empty() {
                                        out.extend_from_slice(sep.as_bytes());
                                    }
                                    out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                                    had_any = true;
                                }
                                prev_in = keep;
                            }
                            out.push(line_delim);
                            put(&out);
                        }
                        CutMode::Fields {
                            delim,
                            only_delimited,
                        } => {
                            if delim.len_utf8() == 1 {
                                let dbyte = delim as u8;
                                if !line.contains(&dbyte) {
                                    if !only_delimited {
                                        out.extend_from_slice(&line);
                                        out.push(line_delim);
                                        put(&out);
                                    }
                                    continue;
                                }
                                let default_sep = [dbyte];
                                let sep: &[u8] = out_delim
                                    .as_deref()
                                    .map(str::as_bytes)
                                    .unwrap_or(&default_sep);
                                let mut first = true;
                                for (i, field) in line.split(|&b| b == dbyte).enumerate() {
                                    if selected(i + 1, &ranges, complement) {
                                        if !first {
                                            out.extend_from_slice(sep);
                                        }
                                        out.extend_from_slice(field);
                                        first = false;
                                    }
                                }
                                out.push(line_delim);
                                put(&out);
                            } else {
                                let text = String::from_utf8_lossy(&line);
                                if !text.contains(delim) {
                                    if !only_delimited {
                                        out.extend_from_slice(&line);
                                        out.push(line_delim);
                                        put(&out);
                                    }
                                    continue;
                                }
                                let mut sep_buf = [0u8; 4];
                                let sep = out_delim
                                    .as_deref()
                                    .unwrap_or_else(|| delim.encode_utf8(&mut sep_buf));
                                let mut first = true;
                                for (i, field) in text.split(delim).enumerate() {
                                    if selected(i + 1, &ranges, complement) {
                                        if !first {
                                            out.extend_from_slice(sep.as_bytes());
                                        }
                                        out.extend_from_slice(field.as_bytes());
                                        first = false;
                                    }
                                }
                                out.push(line_delim);
                                put(&out);
                            }
                        }
                    }
                }
                Err(e) => {
                    warn!("cut", "{}: {e}", display_name(&name));
                    failed = true;
                    break;
                }
            }
        }
    }
    i32::from(failed)
}

fn parse_paste_delims(spec: &str) -> Vec<Option<u8>> {
    let mut out = Vec::new();
    let bytes = spec.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 1;
            match bytes[i] {
                b'n' => out.push(Some(b'\n')),
                b't' => out.push(Some(b'\t')),
                b'\\' => out.push(Some(b'\\')),
                b'0' => out.push(None),
                other => out.push(Some(other)),
            }
        } else {
            out.push(Some(bytes[i]));
        }
        i += 1;
    }
    if out.is_empty() {
        out.push(None);
    }
    out
}

/// The `paste` command.
pub fn paste(args: &[String]) -> i32 {
    let command = Command::new("paste")
        .about("Merge lines of files.")
        .option(
            'd',
            "delimiters",
            "LIST",
            "Reuse characters from LIST instead of TABs",
        )
        .flag(
            's',
            "serial",
            "Paste one file at a time instead of in parallel",
        )
        .flag('z', "zero-terminated", "Line delimiter is NUL, not newline")
        .positional("FILE", "Input files", 0, usize::MAX);

    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let delims = parse_paste_delims(matches.value("delimiters").unwrap_or("\t"));
    let serial = matches.flag("serial");
    let line_delim = if matches.flag("zero-terminated") {
        b'\0'
    } else {
        b'\n'
    };
    let inputs = or_stdin(matches.positionals());
    let mut failed = false;

    if serial {
        let mut line = Vec::new();
        let mut out = Vec::new();
        for name in inputs {
            let mut reader = match open_buffered(&name) {
                Ok(r) => r,
                Err(e) => {
                    warn!("paste", "{}: {e}", display_name(&name));
                    failed = true;
                    continue;
                }
            };
            out.clear();
            let mut count = 0usize;
            let mut file_err = false;
            loop {
                match next_line(&mut reader, line_delim, &mut line) {
                    Ok(None) => break,
                    Ok(Some(_)) => {
                        if count > 0
                            && let Some(sep) = delims[(count - 1) % delims.len()]
                        {
                            out.push(sep);
                        }
                        out.extend_from_slice(&line);
                        count += 1;
                    }
                    Err(e) => {
                        warn!("paste", "{}: {e}", display_name(&name));
                        failed = true;
                        file_err = true;
                        break;
                    }
                }
            }
            if count > 0 || !file_err {
                out.push(line_delim);
                put(&out);
            }
        }
        return i32::from(failed);
    }

    // Parallel mode: share a single buffered stdin reader if `-` is specified multiple times.
    let mut stdin_reader: Option<BufReader<Input>> = None;
    enum Slot {
        File(String, BufReader<Input>, bool),
        Stdin(bool),
    }
    let mut slots: Vec<Slot> = Vec::with_capacity(inputs.len());
    for name in inputs {
        if name == "-" {
            if stdin_reader.is_none() {
                match open_buffered("-") {
                    Ok(r) => stdin_reader = Some(r),
                    Err(e) => {
                        warn!("paste", "standard input: {e}");
                        return 1;
                    }
                }
            }
            slots.push(Slot::Stdin(false));
        } else {
            match open_buffered(&name) {
                Ok(r) => slots.push(Slot::File(name, r, false)),
                Err(e) => {
                    warn!("paste", "{}: {e}", display_name(&name));
                    return 1;
                }
            }
        }
    }

    let mut row: Vec<Vec<u8>> = vec![Vec::new(); slots.len()];
    let mut out = Vec::new();
    loop {
        let mut any_read = false;
        for (idx, slot) in slots.iter_mut().enumerate() {
            row[idx].clear();
            match slot {
                Slot::File(name, reader, done) => {
                    if *done {
                        continue;
                    }
                    match next_line(reader, line_delim, &mut row[idx]) {
                        Ok(Some(_)) => any_read = true,
                        Ok(None) => *done = true,
                        Err(e) => {
                            warn!("paste", "{}: {e}", display_name(name));
                            failed = true;
                            *done = true;
                        }
                    }
                }
                Slot::Stdin(done) => {
                    if *done {
                        continue;
                    }
                    if let Some(ref mut reader) = stdin_reader {
                        match next_line(reader, line_delim, &mut row[idx]) {
                            Ok(Some(_)) => any_read = true,
                            Ok(None) => *done = true,
                            Err(e) => {
                                warn!("paste", "standard input: {e}");
                                failed = true;
                                *done = true;
                            }
                        }
                    }
                }
            }
        }
        if !any_read {
            break;
        }
        out.clear();
        for (idx, piece) in row.iter().enumerate() {
            if idx > 0
                && let Some(sep) = delims[(idx - 1) % delims.len()]
            {
                out.push(sep);
            }
            out.extend_from_slice(piece);
        }
        out.push(line_delim);
        put(&out);
    }

    i32::from(failed)
}

fn next_col(col: usize, ch: char, bytes_mode: bool) -> usize {
    if bytes_mode {
        return col + ch.len_utf8();
    }
    match ch {
        '\x08' => col.saturating_sub(1),
        '\r' => 0,
        '\t' => col + (8 - (col % 8)),
        _ => col + char_width(ch),
    }
}

fn fold_line(
    line: &str,
    width: usize,
    bytes_mode: bool,
    spaces: bool,
    ended: bool,
    out: &mut Vec<u8>,
) {
    if line.is_empty() {
        if ended {
            out.push(b'\n');
        }
        return;
    }
    let mut cur = String::new();
    let mut col = 0usize;
    for ch in line.chars() {
        let next = next_col(col, ch, bytes_mode);
        if next > width && !cur.is_empty() {
            if spaces && let Some(pos) = cur.rfind([' ', '\t']) {
                let split_at = pos + 1;
                out.extend_from_slice(&cur.as_bytes()[..split_at]);
                out.push(b'\n');
                let rem = String::from(&cur[split_at..]);
                cur = rem;
                col = 0;
                for rc in cur.chars() {
                    col = next_col(col, rc, bytes_mode);
                }
                let next2 = next_col(col, ch, bytes_mode);
                if next2 > width && !cur.is_empty() {
                    out.extend_from_slice(cur.as_bytes());
                    out.push(b'\n');
                    cur.clear();
                    col = 0;
                }
            } else {
                out.extend_from_slice(cur.as_bytes());
                out.push(b'\n');
                cur.clear();
                col = 0;
            }
        }
        cur.push(ch);
        col = next_col(col, ch, bytes_mode);
    }
    out.extend_from_slice(cur.as_bytes());
    if ended {
        out.push(b'\n');
    }
}

fn fold_line_bytes(line: &[u8], width: usize, spaces: bool, ended: bool, out: &mut Vec<u8>) {
    if line.is_empty() {
        if ended {
            out.push(b'\n');
        }
        return;
    }
    let mut cur: Vec<u8> = Vec::with_capacity(width);
    for &b in line {
        if cur.len() + 1 > width && !cur.is_empty() {
            if spaces && let Some(pos) = cur.iter().rposition(|&x| x == b' ' || x == b'\t') {
                let split_at = pos + 1;
                out.extend_from_slice(&cur[..split_at]);
                out.push(b'\n');
                let rem = cur[split_at..].to_vec();
                cur = rem;
                if cur.len() + 1 > width && !cur.is_empty() {
                    out.extend_from_slice(&cur);
                    out.push(b'\n');
                    cur.clear();
                }
            } else {
                out.extend_from_slice(&cur);
                out.push(b'\n');
                cur.clear();
            }
        }
        cur.push(b);
    }
    out.extend_from_slice(&cur);
    if ended {
        out.push(b'\n');
    }
}

/// The `fold` command.
pub fn fold(args: &[String]) -> i32 {
    let command = Command::new("fold")
        .about("Wrap each input line to fit in specified width.")
        .flag('b', "bytes", "Count bytes rather than columns")
        .flag('s', "spaces", "Break at spaces")
        .option('w', "width", "WIDTH", "Use WIDTH columns instead of 80")
        .positional("FILE", "Input files", 0, usize::MAX);

    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let width = match matches.parsed::<usize>("width") {
        Ok(Some(0)) => return usage("fold", "invalid width '0'"),
        Ok(Some(w)) => w,
        Ok(None) => 80,
        Err(e) => {
            eprintln!("{e}");
            return e.exit_code();
        }
    };
    let bytes_mode = matches.flag("bytes");
    let spaces = matches.flag("spaces");

    let mut failed = false;
    let mut line = Vec::new();
    let mut out = Vec::new();
    for name in or_stdin(matches.positionals()) {
        let mut reader = match open_buffered(&name) {
            Ok(r) => r,
            Err(e) => {
                warn!("fold", "{}: {e}", display_name(&name));
                failed = true;
                continue;
            }
        };
        loop {
            match next_line(&mut reader, b'\n', &mut line) {
                Ok(None) => break,
                Ok(Some(ended)) => {
                    out.clear();
                    if bytes_mode {
                        fold_line_bytes(&line, width, spaces, ended, &mut out);
                    } else {
                        let text = String::from_utf8_lossy(&line);
                        fold_line(&text, width, false, spaces, ended, &mut out);
                    }
                    put(&out);
                }
                Err(e) => {
                    warn!("fold", "{}: {e}", display_name(&name));
                    failed = true;
                    break;
                }
            }
        }
    }
    i32::from(failed)
}

fn leading_ws(s: &str) -> &str {
    let end = s.find(|c: char| c != ' ' && c != '\t').unwrap_or(s.len());
    &s[..end]
}

fn ends_sentence(word: &str) -> bool {
    let trimmed = word.trim_end_matches([')', ']', '"', '\'']);
    trimmed.ends_with(['.', '!', '?'])
}

struct FmtStyle<'a> {
    prefix: &'a str,
    width: usize,
    goal: usize,
    uniform: bool,
}

fn emit_paragraph(
    words: &[(String, bool)],
    first_indent: &str,
    body_indent: &str,
    style: &FmtStyle<'_>,
    out: &mut Vec<u8>,
) {
    let n = words.len();
    if n == 0 {
        return;
    }
    let first_prefix = format!("{}{}", style.prefix, first_indent);
    let body_prefix = format!("{}{}", style.prefix, body_indent);
    let first_w = str_width(&first_prefix);
    let body_w = str_width(&body_prefix);
    let word_w: Vec<usize> = words.iter().map(|(w, _)| str_width(w)).collect();

    // Knuth-Plass / GNU fmt style dynamic programming minimizing squared deviation
    // from goal width plus consecutive-line raggedness.
    let mut best_cost = vec![u128::MAX; n + 1];
    let mut best_next = vec![n; n + 1];
    let mut best_len = vec![0usize; n + 1];
    best_cost[n] = 0;

    for i in (0..n).rev() {
        let indent_w = if i == 0 { first_w } else { body_w };
        let mut line_w = indent_w;
        for j in (i + 1)..=n {
            if j == i + 1 {
                line_w = line_w.saturating_add(word_w[j - 1]);
            } else {
                let sep_w = if style.uniform && words[j - 2].1 {
                    2
                } else {
                    1
                };
                line_w = line_w.saturating_add(sep_w).saturating_add(word_w[j - 1]);
            }
            if j > i + 1 && line_w > style.width {
                break;
            }
            let cost = if j == n {
                0u128
            } else {
                let diff = (style.goal as i128 - line_w as i128).saturating_mul(10);
                let short_cost = diff.unsigned_abs().saturating_mul(diff.unsigned_abs());
                let rdiff = (line_w as i128 - best_len[j] as i128).saturating_mul(10);
                let rag_cost = rdiff.unsigned_abs().saturating_mul(rdiff.unsigned_abs()) / 2;
                short_cost
                    .saturating_add(rag_cost)
                    .saturating_add(best_cost[j])
            };
            if cost < best_cost[i] {
                best_cost[i] = cost;
                best_next[i] = j;
                best_len[i] = line_w;
            }
        }
    }

    let mut i = 0usize;
    while i < n {
        let j = best_next[i];
        let line_prefix = if i == 0 { &first_prefix } else { &body_prefix };
        out.extend_from_slice(line_prefix.as_bytes());
        for k in i..j {
            if k > i {
                if style.uniform && words[k - 1].1 {
                    out.extend_from_slice(b"  ");
                } else {
                    out.push(b' ');
                }
            }
            out.extend_from_slice(words[k].0.as_bytes());
        }
        out.push(b'\n');
        i = j;
    }
}

/// The `fmt` command.
pub fn fmt(args: &[String]) -> i32 {
    let command = Command::new("fmt")
        .about("Simple optimal text formatter.")
        .flag(
            'c',
            "crown-margin",
            "Preserve indentation of first two lines",
        )
        .option(
            'p',
            "prefix",
            "STRING",
            "Reformat only lines beginning with STRING",
        )
        .flag('s', "split-only", "Split long lines, do not refill")
        .flag(
            't',
            "tagged-paragraph",
            "Indentation of first line different from second",
        )
        .flag(
            'u',
            "uniform-spacing",
            "One space between words, two after sentences",
        )
        .option('w', "width", "WIDTH", "Maximum line width (default 75)")
        .option('g', "goal", "WIDTH", "Goal width (default 93% of width)")
        .positional("FILE", "Input files", 0, usize::MAX);

    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let opt_w = match matches.parsed::<usize>("width") {
        Ok(Some(0)) => return usage("fmt", "invalid width '0'"),
        Ok(v) => v,
        Err(e) => {
            eprintln!("{e}");
            return e.exit_code();
        }
    };
    let opt_g = match matches.parsed::<usize>("goal") {
        Ok(Some(0)) => return usage("fmt", "invalid goal width '0'"),
        Ok(v) => v,
        Err(e) => {
            eprintln!("{e}");
            return e.exit_code();
        }
    };
    let (width, goal) = match (opt_w, opt_g) {
        (Some(w), Some(g)) if g > w => {
            return usage("fmt", "goal width cannot exceed maximum width");
        }
        (Some(w), Some(g)) => (w, g),
        (Some(w), None) => (w, (w.saturating_mul(187) / 200).max(1)),
        (None, Some(g)) => (g, g),
        (None, None) => (75, 75 * 187 / 200),
    };

    let prefix_filter = matches.value("prefix").unwrap_or("");
    let split_only = matches.flag("split-only");
    let uniform = matches.flag("uniform-spacing");
    let crown = matches.flag("crown-margin");
    let tagged = matches.flag("tagged-paragraph");
    let style = FmtStyle {
        prefix: prefix_filter,
        width,
        goal,
        uniform,
    };

    let mut failed = false;
    let mut raw_line = Vec::new();
    let mut out = Vec::new();

    for name in or_stdin(matches.positionals()) {
        let mut reader = match open_buffered(&name) {
            Ok(r) => r,
            Err(e) => {
                warn!("fmt", "{}: {e}", display_name(&name));
                failed = true;
                continue;
            }
        };

        let mut para_words: Vec<(String, bool)> = Vec::new();
        let mut first_indent = String::new();
        let mut body_indent = String::new();
        let mut para_lines = 0usize;

        let flush_para = |words: &mut Vec<(String, bool)>,
                          fi: &mut String,
                          bi: &mut String,
                          pl: &mut usize,
                          out: &mut Vec<u8>| {
            if !words.is_empty() {
                let effective_body = if *pl <= 1 { fi.as_str() } else { bi.as_str() };
                emit_paragraph(words, fi, effective_body, &style, out);
                put(out);
                out.clear();
                words.clear();
                fi.clear();
                bi.clear();
                *pl = 0;
            }
        };

        loop {
            match next_line(&mut reader, b'\n', &mut raw_line) {
                Ok(None) => {
                    flush_para(
                        &mut para_words,
                        &mut first_indent,
                        &mut body_indent,
                        &mut para_lines,
                        &mut out,
                    );
                    break;
                }
                Ok(Some(_)) => {
                    let text = String::from_utf8_lossy(&raw_line);
                    let rest = if !prefix_filter.is_empty() {
                        match text.strip_prefix(prefix_filter) {
                            Some(r) => r,
                            None => {
                                flush_para(
                                    &mut para_words,
                                    &mut first_indent,
                                    &mut body_indent,
                                    &mut para_lines,
                                    &mut out,
                                );
                                out.extend_from_slice(&raw_line);
                                out.push(b'\n');
                                put(&out);
                                out.clear();
                                continue;
                            }
                        }
                    } else {
                        text.as_ref()
                    };

                    if rest.trim().is_empty() {
                        flush_para(
                            &mut para_words,
                            &mut first_indent,
                            &mut body_indent,
                            &mut para_lines,
                            &mut out,
                        );
                        out.extend_from_slice(&raw_line);
                        out.push(b'\n');
                        put(&out);
                        out.clear();
                        continue;
                    }

                    let ind = leading_ws(rest);
                    if split_only {
                        let words: Vec<(String, bool)> = rest
                            .split_whitespace()
                            .map(|w| (String::from(w), ends_sentence(w)))
                            .collect();
                        emit_paragraph(&words, ind, ind, &style, &mut out);
                        put(&out);
                        out.clear();
                        continue;
                    }

                    // Determine if this line starts a new paragraph based on indentation rules.
                    let starts_new = if para_lines == 0 {
                        false
                    } else if crown {
                        para_lines >= 2 && ind != body_indent
                    } else if tagged {
                        (para_lines == 1 && ind == first_indent)
                            || (para_lines >= 2 && ind != body_indent)
                    } else {
                        ind != first_indent
                    };

                    if starts_new {
                        flush_para(
                            &mut para_words,
                            &mut first_indent,
                            &mut body_indent,
                            &mut para_lines,
                            &mut out,
                        );
                    }

                    if para_lines == 0 {
                        first_indent = String::from(ind);
                        body_indent = String::from(ind);
                    } else if para_lines == 1 && (crown || tagged) {
                        body_indent = String::from(ind);
                    }
                    para_lines += 1;

                    for w in rest.split_whitespace() {
                        para_words.push((String::from(w), ends_sentence(w)));
                    }
                }
                Err(e) => {
                    warn!("fmt", "{}: {e}", display_name(&name));
                    failed = true;
                    break;
                }
            }
        }
    }
    i32::from(failed)
}

fn split_table_fields<'a>(line: &'a str, sep: Option<&str>, keep_empty: bool) -> Vec<&'a str> {
    match sep {
        None => line.split_whitespace().collect(),
        Some(chars) => {
            let mut out = Vec::new();
            let mut start = 0usize;
            for (idx, c) in line.char_indices() {
                if chars.contains(c) {
                    if keep_empty || idx > start {
                        out.push(&line[start..idx]);
                    }
                    start = idx + c.len_utf8();
                }
            }
            if keep_empty || start < line.len() {
                out.push(&line[start..]);
            }
            out
        }
    }
}

/// The `column` command.
pub fn column(args: &[String]) -> i32 {
    let command = Command::new("column")
        .about("Columnate lists into tables or columns.")
        .option(
            'c',
            "output-width",
            "WIDTH",
            "Output is formatted for a display WIDTH wide",
        )
        .flag('t', "table", "Create a table by aligning columns")
        .option(
            's',
            "separator",
            "CHARS",
            "Specify possible input column delimiters for -t",
        )
        .option(
            'o',
            "output-separator",
            "STRING",
            "Specify output column separator for -t (default two spaces)",
        )
        .flag(
            'n',
            "",
            "Do not merge multiple adjacent delimiters in -t mode",
        )
        .flag('x', "fillrows", "Fill rows before filling columns")
        .positional("FILE", "Input files", 0, usize::MAX);

    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let width = match matches.parsed::<usize>("output-width") {
        Ok(Some(0)) => return usage("column", "invalid output width '0'"),
        Ok(Some(w)) => w,
        Ok(None) => term::size(&stdout())
            .ok()
            .map(|s| usize::from(s.cols))
            .filter(|&c| c > 0)
            .unwrap_or(80),
        Err(e) => {
            eprintln!("{e}");
            return e.exit_code();
        }
    };

    let table_mode = matches.flag("table");
    let sep = matches.value("separator");
    let out_sep = matches.value("output-separator").unwrap_or("  ");
    let keep_empty = matches.flag("n");
    let fill_rows = matches.flag("fillrows");

    let mut lines: Vec<String> = Vec::new();
    let mut failed = false;
    let mut buf = Vec::new();

    for name in or_stdin(matches.positionals()) {
        let mut reader = match open_buffered(&name) {
            Ok(r) => r,
            Err(e) => {
                warn!("column", "{}: {e}", display_name(&name));
                failed = true;
                continue;
            }
        };
        loop {
            match next_line(&mut reader, b'\n', &mut buf) {
                Ok(None) => break,
                Ok(Some(_)) => {
                    let s = String::from_utf8_lossy(&buf).into_owned();
                    if !s.is_empty() || table_mode {
                        lines.push(s);
                    }
                }
                Err(e) => {
                    warn!("column", "{}: {e}", display_name(&name));
                    failed = true;
                    break;
                }
            }
        }
    }

    if lines.is_empty() {
        return i32::from(failed);
    }

    if table_mode {
        let mut rows: Vec<Vec<String>> = Vec::with_capacity(lines.len());
        let mut widths: Vec<usize> = Vec::new();
        for line in &lines {
            let fields: Vec<String> = split_table_fields(line, sep, keep_empty)
                .into_iter()
                .map(String::from)
                .collect();
            for (col, f) in fields.iter().enumerate() {
                let w = str_width(f);
                if col >= widths.len() {
                    widths.push(w);
                } else {
                    widths[col] = widths[col].max(w);
                }
            }
            rows.push(fields);
        }
        let mut out = String::new();
        for row in rows {
            out.clear();
            for (col, field) in row.iter().enumerate() {
                if col > 0 {
                    out.push_str(out_sep);
                }
                out.push_str(field);
                if col + 1 < row.len() {
                    let pad = widths[col].saturating_sub(str_width(field));
                    for _ in 0..pad {
                        out.push(' ');
                    }
                }
            }
            out.push('\n');
            put(out.as_bytes());
        }
        return i32::from(failed);
    }

    // Fill-columns mode.
    let max_w = lines.iter().map(|s| str_width(s)).max().unwrap_or(0);
    let col_w = max_w + 2;
    let ncols = (width / col_w.max(1)).max(1);
    let nrows = lines.len().div_ceil(ncols);
    let mut out = String::new();

    if fill_rows {
        for chunk in lines.chunks(ncols) {
            out.clear();
            for (i, item) in chunk.iter().enumerate() {
                out.push_str(item);
                if i + 1 < chunk.len() {
                    let pad = col_w.saturating_sub(str_width(item));
                    for _ in 0..pad {
                        out.push(' ');
                    }
                }
            }
            out.push('\n');
            put(out.as_bytes());
        }
    } else {
        for r in 0..nrows {
            out.clear();
            let mut last_col = 0usize;
            for c in 0..ncols {
                if c * nrows + r < lines.len() {
                    last_col = c;
                }
            }
            for c in 0..=last_col {
                let idx = c * nrows + r;
                if let Some(item) = lines.get(idx) {
                    out.push_str(item);
                    if c < last_col {
                        let pad = col_w.saturating_sub(str_width(item));
                        for _ in 0..pad {
                            out.push(' ');
                        }
                    }
                }
            }
            out.push('\n');
            put(out.as_bytes());
        }
    }

    i32::from(failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cut_ranges_merge_and_validate() {
        assert_eq!(
            parse_ranges("3,1-2,5-"),
            Ok(vec![
                Range1 { start: 1, end: 3 },
                Range1 {
                    start: 5,
                    end: usize::MAX
                }
            ])
        );
        assert!(parse_ranges("0").is_err());
        assert!(parse_ranges("4-2").is_err());
        assert!(parse_ranges("-").is_err());
    }

    #[test]
    fn paste_delims_parse_escapes() {
        assert_eq!(
            parse_paste_delims(",\\t\\0:"),
            vec![Some(b','), Some(b'\t'), None, Some(b':')]
        );
    }

    #[test]
    fn fold_spaces_and_columns() {
        let mut out = Vec::new();
        fold_line("hello world foo", 11, false, true, true, &mut out);
        assert_eq!(String::from_utf8(out).unwrap(), "hello \nworld foo\n");
    }

    #[test]
    fn table_field_splitting() {
        assert_eq!(
            split_table_fields("a  b\tc", None, false),
            vec!["a", "b", "c"]
        );
        assert_eq!(
            split_table_fields("a::b:", Some(":"), false),
            vec!["a", "b"]
        );
        assert_eq!(
            split_table_fields("a::b:", Some(":"), true),
            vec!["a", "", "b", ""]
        );
    }

    #[test]
    fn fold_bytes_preserves_non_utf8_and_fmt_balances_lines() {
        let mut folded = Vec::new();
        fold_line_bytes(b"\xff\xfe \xfd\xfc\xfb", 4, true, true, &mut folded);
        assert_eq!(folded, b"\xff\xfe \n\xfd\xfc\xfb\n");

        let words: Vec<(String, bool)> = ["aaa", "bbb", "ccc", "ddd"]
            .into_iter()
            .map(|w| (String::from(w), false))
            .collect();
        let style = FmtStyle {
            prefix: "",
            width: 12,
            goal: 11,
            uniform: false,
        };
        let mut out = Vec::new();
        emit_paragraph(&words, "", "", &style, &mut out);
        assert_eq!(String::from_utf8(out).unwrap(), "aaa bbb\nccc ddd\n");
    }
}
