//! `cmp` and `diff`: compare files byte by byte or line by line.

use alloc::collections::BTreeSet;

use fe_ulib::fs;
use fe_ulib::io::stdout;
use fe_ulib::prelude::*;
use fe_util::args::Command;
use fe_util::text::diff::{Change, Tag, diff as myers_diff};

use crate::util::input::{BLOCK, Input, display_name, open, read_all};
use crate::util::{join, list_dir, options, put, quote, size_arg, usage, warn};

fn parse_cmp_skips(spec: &str) -> Option<(u64, u64)> {
    if let Some((a, b)) = spec.split_once(':') {
        Some((size_arg(a)?, size_arg(b)?))
    } else {
        let s = size_arg(spec)?;
        Some((s, s))
    }
}

fn format_visible_byte(b: u8) -> String {
    match b {
        0..=31 => format!("^{}", (b + 64) as char),
        32..=126 => format!("{}", b as char),
        127 => String::from("^?"),
        128..=159 => format!("M-^{}", (b - 128 + 64) as char),
        160..=254 => format!("M-{}", (b - 128) as char),
        255 => String::from("M-^?"),
    }
}

fn skip_bytes(input: &mut Input, mut skip: u64) -> fe_ulib::Result<u64> {
    if skip == 0 {
        return Ok(0);
    }
    let mut skipped: u64 = 0;
    let mut buf = vec![0u8; BLOCK];
    while skip > 0 {
        let want = usize::try_from(skip.min(BLOCK as u64)).unwrap_or(BLOCK);
        let n = input.read(&mut buf[..want])?;
        if n == 0 {
            break;
        }
        skip -= n as u64;
        skipped += n as u64;
    }
    Ok(skipped)
}

fn fill_chunk(input: &mut Input, buf: &mut [u8]) -> fe_ulib::Result<usize> {
    let mut got = 0;
    while got < buf.len() {
        let n = input.read(&mut buf[got..])?;
        if n == 0 {
            break;
        }
        got += n;
    }
    Ok(got)
}

/// The `cmp` command: compare two files byte by byte.
pub fn cmp(args: &[String]) -> i32 {
    let cmd = Command::new("cmp")
        .about("Compare two files byte by byte")
        .flag('b', "print-bytes", "Print differing bytes")
        .option(
            'i',
            "ignore-initial",
            "SKIP[:SKIP2]",
            "Skip first SKIP bytes of both inputs",
        )
        .flag(
            'l',
            "verbose",
            "Output byte numbers and differing byte values",
        )
        .option('n', "bytes", "LIMIT", "Compare at most LIMIT bytes")
        .flag('s', "quiet", "Suppress all normal output")
        .flag(None, "silent", "Same as --quiet")
        .positional("FILE", "Files to compare, and optional skip counts", 1, 4);
    let m = match options(&cmd, args) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let quiet = m.flag("quiet") || m.flag("silent");
    let verbose = m.flag("verbose");
    let print_bytes = m.flag("print-bytes");
    if quiet && verbose {
        return usage("cmp", "options -l and -s are incompatible");
    }

    let (mut skip1, mut skip2) = match m.value("ignore-initial") {
        Some(raw) => match parse_cmp_skips(raw) {
            Some(pair) => pair,
            None => {
                return usage(
                    "cmp",
                    format!("invalid --ignore-initial value {}", quote(raw)),
                );
            }
        },
        None => (0, 0),
    };
    let limit = match m.value("bytes") {
        Some(raw) => match size_arg(raw) {
            Some(v) => Some(v),
            None => return usage("cmp", format!("invalid --bytes value {}", quote(raw))),
        },
        None => None,
    };

    let pos = m.positionals();
    let path1 = pos[0].as_str();
    let path2 = pos.get(1).map_or("-", String::as_str);
    if let Some(s1) = pos.get(2) {
        match size_arg(s1) {
            Some(v) => skip1 = v,
            None => return usage("cmp", format!("invalid skip value {}", quote(s1))),
        }
    }
    if let Some(s2) = pos.get(3) {
        match size_arg(s2) {
            Some(v) => skip2 = v,
            None => return usage("cmp", format!("invalid skip value {}", quote(s2))),
        }
    }

    if path1 == "-" && path2 == "-" {
        return 0;
    }

    let mut in1 = match open(path1) {
        Ok(i) => i,
        Err(e) => {
            if !quiet {
                warn!("cmp", "{}: {e}", display_name(path1));
            }
            return 2;
        }
    };
    let mut in2 = match open(path2) {
        Ok(i) => i,
        Err(e) => {
            if !quiet {
                warn!("cmp", "{}: {e}", display_name(path2));
            }
            return 2;
        }
    };

    if let Err(e) = skip_bytes(&mut in1, skip1) {
        if !quiet {
            warn!("cmp", "{}: {e}", display_name(path1));
        }
        return 2;
    }
    if let Err(e) = skip_bytes(&mut in2, skip2) {
        if !quiet {
            warn!("cmp", "{}: {e}", display_name(path2));
        }
        return 2;
    }

    let mut b1 = vec![0u8; BLOCK];
    let mut b2 = vec![0u8; BLOCK];
    let mut byte_pos: u64 = 0;
    let mut line_no: u64 = 1;
    let mut differed = false;

    loop {
        let max_read = match limit {
            Some(lim) => {
                if byte_pos >= lim {
                    break;
                }
                usize::try_from((lim - byte_pos).min(BLOCK as u64)).unwrap_or(BLOCK)
            }
            None => BLOCK,
        };
        let n1 = match fill_chunk(&mut in1, &mut b1[..max_read]) {
            Ok(n) => n,
            Err(e) => {
                if !quiet {
                    warn!("cmp", "{}: {e}", display_name(path1));
                }
                return 2;
            }
        };
        let n2 = match fill_chunk(&mut in2, &mut b2[..max_read]) {
            Ok(n) => n,
            Err(e) => {
                if !quiet {
                    warn!("cmp", "{}: {e}", display_name(path2));
                }
                return 2;
            }
        };

        let common = n1.min(n2);
        for i in 0..common {
            byte_pos += 1;
            let x = b1[i];
            let y = b2[i];
            if x != y {
                differed = true;
                if quiet {
                    return 1;
                }
                if verbose {
                    let line = if print_bytes {
                        format!(
                            "{byte_pos} {:3o} {:<4} {:3o} {}\n",
                            x,
                            format_visible_byte(x),
                            y,
                            format_visible_byte(y)
                        )
                    } else {
                        format!("{byte_pos} {:3o} {:3o}\n", x, y)
                    };
                    put(line.as_bytes());
                } else {
                    let msg = if print_bytes {
                        format!(
                            "{path1} {path2} differ: byte {byte_pos}, line {line_no} is {:3o} {} {:3o} {}\n",
                            x,
                            format_visible_byte(x),
                            y,
                            format_visible_byte(y)
                        )
                    } else {
                        format!("{path1} {path2} differ: byte {byte_pos}, line {line_no}\n")
                    };
                    put(msg.as_bytes());
                    return 1;
                }
            }
            if x == b'\n' {
                line_no += 1;
            }
        }

        if n1 != n2 {
            if !quiet {
                let shorter = if n1 < n2 { path1 } else { path2 };
                if byte_pos == 0 {
                    warn!("cmp", "EOF on {shorter} which is empty");
                } else {
                    warn!("cmp", "EOF on {shorter} after byte {byte_pos}");
                }
            }
            return 1;
        }
        if common == 0 {
            break;
        }
    }

    i32::from(differed)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DiffFormat {
    Normal,
    Unified(usize),
    Context(usize),
}

#[derive(Clone, Copy)]
struct DiffOpts {
    format: DiffFormat,
    brief: bool,
    report_identical: bool,
    ignore_case: bool,
    ignore_space_change: bool,
    ignore_all_space: bool,
    ignore_blank_lines: bool,
    text: bool,
    recursive: bool,
    new_file: bool,
    color: bool,
}

#[derive(Clone)]
struct DiffLine {
    raw: Vec<u8>,
    has_nl: bool,
    key: Vec<u8>,
}

fn normalize_diff_line(raw: &[u8], opts: DiffOpts) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len());
    let mut in_space = false;
    for &b in raw {
        let ws = matches!(b, b' ' | b'\t' | b'\r');
        if opts.ignore_all_space && ws {
            continue;
        }
        if opts.ignore_space_change {
            if ws {
                if !in_space {
                    out.push(b' ');
                    in_space = true;
                }
                continue;
            }
            in_space = false;
        }
        out.push(if opts.ignore_case {
            b.to_ascii_lowercase()
        } else {
            b
        });
    }
    if opts.ignore_space_change && out.last() == Some(&b' ') {
        out.pop();
    }
    out
}

fn split_diff_lines(data: &[u8], opts: DiffOpts) -> Vec<DiffLine> {
    if data.is_empty() {
        return Vec::new();
    }
    let mut lines = Vec::new();
    let mut start = 0;
    for (i, &b) in data.iter().enumerate() {
        if b == b'\n' {
            let raw = &data[start..i];
            lines.push(DiffLine {
                raw: raw.to_vec(),
                has_nl: true,
                key: normalize_diff_line(raw, opts),
            });
            start = i + 1;
        }
    }
    if start < data.len() {
        let raw = &data[start..];
        lines.push(DiffLine {
            raw: raw.to_vec(),
            has_nl: false,
            key: normalize_diff_line(raw, opts),
        });
    }
    lines
}

fn is_blank_line(raw: &[u8]) -> bool {
    raw.is_empty()
}

fn change_is_blank_only(c: &Change, old: &[DiffLine], new: &[DiffLine]) -> bool {
    match c.tag {
        Tag::Equal => true,
        Tag::Delete => c.old.clone().all(|i| is_blank_line(&old[i].raw)),
        Tag::Insert => c.new.clone().all(|i| is_blank_line(&new[i].raw)),
    }
}

fn emit_colored(out: &mut Vec<u8>, color: bool, code: &str, prefix: &[u8], body: &[u8], nl: bool) {
    if color {
        out.extend_from_slice(code.as_bytes());
    }
    out.extend_from_slice(prefix);
    out.extend_from_slice(body);
    if color {
        out.extend_from_slice(b"\x1b[0m");
    }
    if nl {
        out.push(b'\n');
    }
}

fn format_range_unified(start: usize, count: usize) -> String {
    if count == 1 {
        format!("{}", start + 1)
    } else if count == 0 {
        format!("{start},0")
    } else {
        format!("{},{count}", start + 1)
    }
}

fn format_range_normal(start: usize, count: usize) -> String {
    if count <= 1 {
        format!("{}", start + 1)
    } else {
        format!("{},{}", start + 1, start + count)
    }
}

fn collect_hunks(
    old: &[DiffLine],
    new: &[DiffLine],
    changes: &[Change],
    context: usize,
    ignore_blank_lines: bool,
) -> Vec<(usize, usize)> {
    // Group non-equal changes into hunks separated by more than 2 * context equal lines,
    // suppressing a hunk under `-B` only when every change in that hunk is blank-only.
    let mut hunks: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < changes.len() {
        if changes[i].tag == Tag::Equal {
            i += 1;
            continue;
        }
        let start = i;
        let mut end = i;
        i += 1;
        while i < changes.len() {
            if changes[i].tag == Tag::Equal {
                if changes[i].old.len() > context.saturating_mul(2) {
                    break;
                }
            } else {
                end = i;
            }
            i += 1;
        }
        let suppress = ignore_blank_lines
            && changes[start..=end]
                .iter()
                .filter(|c| c.tag != Tag::Equal)
                .all(|c| change_is_blank_only(c, old, new));
        if !suppress {
            hunks.push((start, end));
        }
    }
    hunks
}

fn hunk_context_bounds(
    changes: &[Change],
    h_start: usize,
    h_end: usize,
    context: usize,
) -> (usize, usize) {
    let prev_eq = if h_start > 0 && changes[h_start - 1].tag == Tag::Equal {
        changes[h_start - 1].old.len()
    } else {
        0
    };
    let next_eq = if h_end + 1 < changes.len() && changes[h_end + 1].tag == Tag::Equal {
        changes[h_end + 1].old.len()
    } else {
        0
    };
    (prev_eq.min(context), next_eq.min(context))
}

fn render_unified(
    old: &[DiffLine],
    new: &[DiffLine],
    changes: &[Change],
    label1: &str,
    label2: &str,
    context: usize,
    opts: DiffOpts,
) -> Vec<u8> {
    let color = opts.color;
    let hunks = collect_hunks(old, new, changes, context, opts.ignore_blank_lines);
    if hunks.is_empty() {
        return Vec::new();
    }

    let mut out = Vec::new();
    emit_colored(&mut out, color, "\x1b[1m", b"--- ", label1.as_bytes(), true);
    emit_colored(&mut out, color, "\x1b[1m", b"+++ ", label2.as_bytes(), true);

    for (h_start, h_end) in hunks {
        let mut ops: Vec<(u8, &DiffLine)> = Vec::new();
        let lead_old = changes[h_start].old.start;
        let lead_new = changes[h_start].new.start;
        let (lead_ctx, tail_ctx) = hunk_context_bounds(changes, h_start, h_end, context);
        let old_start = lead_old - lead_ctx;
        let new_start = lead_new - lead_ctx;
        for line in &old[old_start..lead_old] {
            ops.push((b' ', line));
        }
        for c in &changes[h_start..=h_end] {
            match c.tag {
                Tag::Equal => {
                    for idx in c.old.clone() {
                        ops.push((b' ', &old[idx]));
                    }
                }
                Tag::Delete => {
                    for idx in c.old.clone() {
                        ops.push((b'-', &old[idx]));
                    }
                }
                Tag::Insert => {
                    for idx in c.new.clone() {
                        ops.push((b'+', &new[idx]));
                    }
                }
            }
        }
        let tail_old = changes[h_end].old.end;
        let tail_new = changes[h_end].new.end;
        for line in &old[tail_old..tail_old + tail_ctx] {
            ops.push((b' ', line));
        }

        let old_count = (tail_old + tail_ctx) - old_start;
        let new_count = (tail_new + tail_ctx) - new_start;
        let hdr = format!(
            "@@ -{} +{} @@",
            format_range_unified(old_start, old_count),
            format_range_unified(new_start, new_count)
        );
        emit_colored(&mut out, color, "\x1b[36m", b"", hdr.as_bytes(), true);

        for (sigil, line) in ops {
            let code = match sigil {
                b'-' => "\x1b[31m",
                b'+' => "\x1b[32m",
                _ => "",
            };
            emit_colored(
                &mut out,
                color && !code.is_empty(),
                code,
                &[sigil],
                &line.raw,
                true,
            );
            if !line.has_nl {
                out.extend_from_slice(b"\\ No newline at end of file\n");
            }
        }
    }
    out
}

fn emit_context_line(out: &mut Vec<u8>, prefix: &[u8], line: &DiffLine) {
    out.extend_from_slice(prefix);
    out.extend_from_slice(&line.raw);
    out.push(b'\n');
    if !line.has_nl {
        out.extend_from_slice(b"\\ No newline at end of file\n");
    }
}

fn render_context(
    old: &[DiffLine],
    new: &[DiffLine],
    changes: &[Change],
    label1: &str,
    label2: &str,
    context: usize,
    ignore_blank_lines: bool,
) -> Vec<u8> {
    let hunks = collect_hunks(old, new, changes, context, ignore_blank_lines);
    if hunks.is_empty() {
        return Vec::new();
    }

    let mut out = Vec::new();
    out.extend_from_slice(format!("*** {label1}\n--- {label2}\n").as_bytes());
    for (h_start, h_end) in hunks {
        out.extend_from_slice(b"***************\n");
        let lead_old = changes[h_start].old.start;
        let lead_new = changes[h_start].new.start;
        let (lead_ctx, tail_ctx) = hunk_context_bounds(changes, h_start, h_end, context);
        let old_start = lead_old - lead_ctx;
        let new_start = lead_new - lead_ctx;
        let tail_old = changes[h_end].old.end;
        let tail_new = changes[h_end].new.end;
        let old_end = tail_old + tail_ctx;
        let new_end = tail_new + tail_ctx;

        let old_hdr = if old_end > old_start {
            format!("*** {},{} ****\n", old_start + 1, old_end)
        } else {
            format!("*** {} ****\n", old_start)
        };
        out.extend_from_slice(old_hdr.as_bytes());
        let has_del = changes[h_start..=h_end]
            .iter()
            .any(|c| c.tag == Tag::Delete);
        if has_del {
            for line in &old[old_start..lead_old] {
                emit_context_line(&mut out, b"  ", line);
            }
            let mut j = h_start;
            while j <= h_end {
                match changes[j].tag {
                    Tag::Equal => {
                        for idx in changes[j].old.clone() {
                            emit_context_line(&mut out, b"  ", &old[idx]);
                        }
                    }
                    Tag::Delete => {
                        let is_change = j < h_end && changes[j + 1].tag == Tag::Insert;
                        let prefix = if is_change { b"! " } else { b"- " };
                        for idx in changes[j].old.clone() {
                            emit_context_line(&mut out, prefix, &old[idx]);
                        }
                    }
                    Tag::Insert => {}
                }
                j += 1;
            }
            for line in &old[tail_old..old_end] {
                emit_context_line(&mut out, b"  ", line);
            }
        }

        let new_hdr = if new_end > new_start {
            format!("--- {},{} ----\n", new_start + 1, new_end)
        } else {
            format!("--- {} ----\n", new_start)
        };
        out.extend_from_slice(new_hdr.as_bytes());
        let has_ins = changes[h_start..=h_end]
            .iter()
            .any(|c| c.tag == Tag::Insert);
        if has_ins {
            for line in &new[new_start..lead_new] {
                emit_context_line(&mut out, b"  ", line);
            }
            let mut j = h_start;
            while j <= h_end {
                match changes[j].tag {
                    Tag::Equal => {
                        for idx in changes[j].new.clone() {
                            emit_context_line(&mut out, b"  ", &new[idx]);
                        }
                    }
                    Tag::Insert => {
                        let is_change = j > h_start && changes[j - 1].tag == Tag::Delete;
                        let prefix = if is_change { b"! " } else { b"+ " };
                        for idx in changes[j].new.clone() {
                            emit_context_line(&mut out, prefix, &new[idx]);
                        }
                    }
                    Tag::Delete => {}
                }
                j += 1;
            }
            for line in &new[tail_new..new_end] {
                emit_context_line(&mut out, b"  ", line);
            }
        }
    }
    out
}

fn render_normal(
    old: &[DiffLine],
    new: &[DiffLine],
    changes: &[Change],
    color: bool,
    ignore_blank_lines: bool,
) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < changes.len() {
        match changes[i].tag {
            Tag::Equal => {
                i += 1;
            }
            Tag::Delete => {
                let del = &changes[i];
                if i + 1 < changes.len() && changes[i + 1].tag == Tag::Insert {
                    let ins = &changes[i + 1];
                    if ignore_blank_lines
                        && change_is_blank_only(del, old, new)
                        && change_is_blank_only(ins, old, new)
                    {
                        i += 2;
                        continue;
                    }
                    let hdr = format!(
                        "{}c{}\n",
                        format_range_normal(del.old.start, del.old.len()),
                        format_range_normal(ins.new.start, ins.new.len())
                    );
                    out.extend_from_slice(hdr.as_bytes());
                    for idx in del.old.clone() {
                        emit_colored(&mut out, color, "\x1b[31m", b"< ", &old[idx].raw, true);
                        if !old[idx].has_nl {
                            out.extend_from_slice(b"\\ No newline at end of file\n");
                        }
                    }
                    out.extend_from_slice(b"---\n");
                    for idx in ins.new.clone() {
                        emit_colored(&mut out, color, "\x1b[32m", b"> ", &new[idx].raw, true);
                        if !new[idx].has_nl {
                            out.extend_from_slice(b"\\ No newline at end of file\n");
                        }
                    }
                    i += 2;
                } else {
                    if ignore_blank_lines && change_is_blank_only(del, old, new) {
                        i += 1;
                        continue;
                    }
                    let hdr = format!(
                        "{}d{}\n",
                        format_range_normal(del.old.start, del.old.len()),
                        del.new.start
                    );
                    out.extend_from_slice(hdr.as_bytes());
                    for idx in del.old.clone() {
                        emit_colored(&mut out, color, "\x1b[31m", b"< ", &old[idx].raw, true);
                        if !old[idx].has_nl {
                            out.extend_from_slice(b"\\ No newline at end of file\n");
                        }
                    }
                    i += 1;
                }
            }
            Tag::Insert => {
                let ins = &changes[i];
                if ignore_blank_lines && change_is_blank_only(ins, old, new) {
                    i += 1;
                    continue;
                }
                let hdr = format!(
                    "{}a{}\n",
                    ins.old.start,
                    format_range_normal(ins.new.start, ins.new.len())
                );
                out.extend_from_slice(hdr.as_bytes());
                for idx in ins.new.clone() {
                    emit_colored(&mut out, color, "\x1b[32m", b"> ", &new[idx].raw, true);
                    if !new[idx].has_nl {
                        out.extend_from_slice(b"\\ No newline at end of file\n");
                    }
                }
                i += 1;
            }
        }
    }
    out
}

fn diff_bytes(
    data1: &[u8],
    data2: &[u8],
    label1: &str,
    label2: &str,
    opts: DiffOpts,
) -> (bool, Vec<u8>) {
    if data1 == data2 {
        return (false, Vec::new());
    }
    let is_binary = !opts.text && (data1.contains(&0) || data2.contains(&0));
    if is_binary {
        let msg = format!("Binary files {label1} and {label2} differ\n");
        return (true, msg.into_bytes());
    }

    let old = split_diff_lines(data1, opts);
    let new = split_diff_lines(data2, opts);
    let old_keys: Vec<&[u8]> = old.iter().map(|l| l.key.as_slice()).collect();
    let new_keys: Vec<&[u8]> = new.iter().map(|l| l.key.as_slice()).collect();
    let mut changes = myers_diff(&old_keys, &new_keys);

    // Whenever the final chunk is Equal and the last lines differ in trailing newline,
    // split the final line out into Delete + Insert so the mismatch is reported.
    if changes
        .last()
        .is_some_and(|c| c.tag == Tag::Equal && !c.old.is_empty())
        && old
            .last()
            .zip(new.last())
            .is_some_and(|(o, n)| o.has_nl != n.has_nl)
        && let Some(last_eq) = changes.pop()
    {
        let o_start = last_eq.old.start;
        let o_end = last_eq.old.end;
        let n_start = last_eq.new.start;
        let n_end = last_eq.new.end;
        if o_end - o_start > 1 {
            changes.push(Change {
                tag: Tag::Equal,
                old: o_start..(o_end - 1),
                new: n_start..(n_end - 1),
            });
        }
        changes.push(Change {
            tag: Tag::Delete,
            old: (o_end - 1)..o_end,
            new: (n_end - 1)..(n_end - 1),
        });
        changes.push(Change {
            tag: Tag::Insert,
            old: o_end..o_end,
            new: (n_end - 1)..n_end,
        });
    }

    let has_diff = changes.iter().any(|c| {
        c.tag != Tag::Equal && !(opts.ignore_blank_lines && change_is_blank_only(c, &old, &new))
    });
    if !has_diff {
        return (false, Vec::new());
    }
    if opts.brief {
        let msg = format!("Files {label1} and {label2} differ\n");
        return (true, msg.into_bytes());
    }
    let out = match opts.format {
        DiffFormat::Unified(ctx) => render_unified(&old, &new, &changes, label1, label2, ctx, opts),
        DiffFormat::Context(ctx) => render_context(
            &old,
            &new,
            &changes,
            label1,
            label2,
            ctx,
            opts.ignore_blank_lines,
        ),
        DiffFormat::Normal => {
            render_normal(&old, &new, &changes, opts.color, opts.ignore_blank_lines)
        }
    };
    (true, out)
}

fn diff_files_pair(path1: &str, path2: &str, label1: &str, label2: &str, opts: DiffOpts) -> i32 {
    if path1 == "-" && path2 == "-" {
        if opts.report_identical {
            let msg = format!("Files {label1} and {label2} are identical\n");
            put(msg.as_bytes());
        }
        return 0;
    }
    let data1 = match read_all(path1) {
        Ok(d) => d,
        Err(e) => {
            warn!("diff", "{}: {e}", display_name(path1));
            return 2;
        }
    };
    let data2 = match read_all(path2) {
        Ok(d) => d,
        Err(e) => {
            warn!("diff", "{}: {e}", display_name(path2));
            return 2;
        }
    };
    let (differ, out) = diff_bytes(&data1, &data2, label1, label2, opts);
    if differ {
        put(&out);
        1
    } else {
        if opts.report_identical {
            let msg = format!("Files {label1} and {label2} are identical\n");
            put(msg.as_bytes());
        }
        0
    }
}

fn dir_id(path: &str) -> Option<(u32, u64)> {
    fs::metadata(path).ok().map(|m| (m.dev(), m.ino()))
}

fn diff_one_sided_dir(
    present_dir: &str,
    absent_dir: &str,
    present_is_left: bool,
    opts: DiffOpts,
    ancestors: &mut BTreeSet<(u32, u64)>,
) -> i32 {
    let id = dir_id(present_dir);
    if let Some(key) = id {
        if ancestors.contains(&key) {
            warn!("diff", "{present_dir}: recursive directory loop");
            return 2;
        }
        ancestors.insert(key);
    }

    let mut failed = false;
    let list = match list_dir("diff", present_dir, &mut failed) {
        Ok(l) => l,
        Err(e) => {
            if let Some(key) = id {
                ancestors.remove(&key);
            }
            warn!("diff", "{present_dir}: {e}");
            return 2;
        }
    };
    let sorted: BTreeSet<String> = list.into_iter().collect();
    let mut status = i32::from(failed) * 2;
    for name in sorted {
        let p_present = join(present_dir, &name);
        let p_absent = join(absent_dir, &name);
        match fs::metadata(&p_present) {
            Ok(meta) if meta.is_dir() => {
                let rc =
                    diff_one_sided_dir(&p_present, &p_absent, present_is_left, opts, ancestors);
                status = status.max(rc);
            }
            Ok(meta) if meta.is_file() => match read_all(&p_present) {
                Ok(data) => {
                    let (differ, out) = if present_is_left {
                        diff_bytes(&data, b"", &p_present, &p_absent, opts)
                    } else {
                        diff_bytes(b"", &data, &p_absent, &p_present, opts)
                    };
                    if differ {
                        put(&out);
                        status = status.max(1);
                    }
                }
                Err(e) => {
                    warn!("diff", "{p_present}: {e}");
                    status = 2;
                }
            },
            Ok(_) => {}
            Err(e) => {
                warn!("diff", "{p_present}: {e}");
                status = 2;
            }
        }
    }

    if let Some(key) = id {
        ancestors.remove(&key);
    }
    status
}

fn diff_dirs(
    dir1: &str,
    dir2: &str,
    opts: DiffOpts,
    ancestors1: &mut BTreeSet<(u32, u64)>,
    ancestors2: &mut BTreeSet<(u32, u64)>,
) -> i32 {
    let id1 = dir_id(dir1);
    let id2 = dir_id(dir2);
    if let Some(k1) = id1
        && ancestors1.contains(&k1)
    {
        warn!("diff", "{dir1}: recursive directory loop");
        return 2;
    }
    if let Some(k2) = id2
        && ancestors2.contains(&k2)
    {
        warn!("diff", "{dir2}: recursive directory loop");
        return 2;
    }
    if let Some(k1) = id1 {
        ancestors1.insert(k1);
    }
    if let Some(k2) = id2 {
        ancestors2.insert(k2);
    }

    let mut failed = false;
    let list1 = match list_dir("diff", dir1, &mut failed) {
        Ok(l) => l,
        Err(e) => {
            if let Some(k1) = id1 {
                ancestors1.remove(&k1);
            }
            if let Some(k2) = id2 {
                ancestors2.remove(&k2);
            }
            warn!("diff", "{dir1}: {e}");
            return 2;
        }
    };
    let list2 = match list_dir("diff", dir2, &mut failed) {
        Ok(l) => l,
        Err(e) => {
            if let Some(k1) = id1 {
                ancestors1.remove(&k1);
            }
            if let Some(k2) = id2 {
                ancestors2.remove(&k2);
            }
            warn!("diff", "{dir2}: {e}");
            return 2;
        }
    };
    let set1: BTreeSet<String> = list1.into_iter().collect();
    let set2: BTreeSet<String> = list2.into_iter().collect();
    let all: BTreeSet<&String> = set1.iter().chain(set2.iter()).collect();

    let mut status = i32::from(failed) * 2;
    for name in all {
        let p1 = join(dir1, name);
        let p2 = join(dir2, name);
        match (set1.contains(name), set2.contains(name)) {
            (true, false) => {
                if opts.new_file
                    && let Ok(m1) = fs::metadata(&p1)
                {
                    if m1.is_file() {
                        match read_all(&p1) {
                            Ok(d1) => {
                                let (differ, out) = diff_bytes(&d1, b"", &p1, &p2, opts);
                                if differ {
                                    put(&out);
                                    status = status.max(1);
                                }
                            }
                            Err(e) => {
                                warn!("diff", "{p1}: {e}");
                                status = 2;
                            }
                        }
                        continue;
                    }
                    if opts.recursive && m1.is_dir() {
                        let rc = diff_one_sided_dir(&p1, &p2, true, opts, ancestors1);
                        status = status.max(rc);
                        continue;
                    }
                }
                let msg = format!("Only in {dir1}: {name}\n");
                put(msg.as_bytes());
                status = status.max(1);
            }
            (false, true) => {
                if opts.new_file
                    && let Ok(m2) = fs::metadata(&p2)
                {
                    if m2.is_file() {
                        match read_all(&p2) {
                            Ok(d2) => {
                                let (differ, out) = diff_bytes(b"", &d2, &p1, &p2, opts);
                                if differ {
                                    put(&out);
                                    status = status.max(1);
                                }
                            }
                            Err(e) => {
                                warn!("diff", "{p2}: {e}");
                                status = 2;
                            }
                        }
                        continue;
                    }
                    if opts.recursive && m2.is_dir() {
                        let rc = diff_one_sided_dir(&p2, &p1, false, opts, ancestors2);
                        status = status.max(rc);
                        continue;
                    }
                }
                let msg = format!("Only in {dir2}: {name}\n");
                put(msg.as_bytes());
                status = status.max(1);
            }
            (true, true) => {
                let m1 = fs::metadata(&p1);
                let m2 = fs::metadata(&p2);
                match (m1, m2) {
                    (Ok(a), Ok(b)) if a.is_dir() && b.is_dir() => {
                        if opts.recursive {
                            let rc = diff_dirs(&p1, &p2, opts, ancestors1, ancestors2);
                            status = status.max(rc);
                        } else {
                            let msg = format!("Common subdirectories: {p1} and {p2}\n");
                            put(msg.as_bytes());
                        }
                    }
                    (Ok(a), Ok(b)) if a.is_dir() != b.is_dir() => {
                        let k1 = if a.is_dir() {
                            "directory"
                        } else {
                            "regular file"
                        };
                        let k2 = if b.is_dir() {
                            "directory"
                        } else {
                            "regular file"
                        };
                        let msg = format!("File {p1} is a {k1} while file {p2} is a {k2}\n");
                        put(msg.as_bytes());
                        status = status.max(1);
                    }
                    (Ok(_), Ok(_)) => {
                        let rc = diff_files_pair(&p1, &p2, &p1, &p2, opts);
                        status = status.max(rc);
                    }
                    (Err(e), _) => {
                        warn!("diff", "{p1}: {e}");
                        status = 2;
                    }
                    (_, Err(e)) => {
                        warn!("diff", "{p2}: {e}");
                        status = 2;
                    }
                }
            }
            (false, false) => {}
        }
    }
    if let Some(k1) = id1 {
        ancestors1.remove(&k1);
    }
    if let Some(k2) = id2 {
        ancestors2.remove(&k2);
    }
    status
}

/// The `diff` command: compare files line by line.
pub fn diff(args: &[String]) -> i32 {
    let cmd = Command::new("diff")
        .about("Compare files line by line")
        .flag('a', "text", "Treat all files as text")
        .flag(
            'b',
            "ignore-space-change",
            "Ignore changes in the amount of white space",
        )
        .flag(
            'B',
            "ignore-blank-lines",
            "Ignore changes where lines are all blank",
        )
        .flag('c', "", "Output 3 lines of copied context")
        .option('C', "context", "NUM", "Output NUM lines of copied context")
        .flag(
            'i',
            "ignore-case",
            "Ignore case differences in file contents",
        )
        .option(None, "label", "LABEL", "Use LABEL instead of file name")
        .flag('N', "new-file", "Treat absent files as empty")
        .flag('q', "brief", "Report only when files differ")
        .flag(
            'r',
            "recursive",
            "Recursively compare any subdirectories found",
        )
        .flag(
            's',
            "report-identical-files",
            "Report when two files are the same",
        )
        .flag('u', "", "Output 3 lines of unified context")
        .option('U', "unified", "NUM", "Output NUM lines of unified context")
        .flag('w', "ignore-all-space", "Ignore all white space")
        .optional_value(
            None,
            "color",
            "WHEN",
            "Colorize the output (never, always, auto)",
        )
        .positional("FILE", "Two files or directories to compare", 2, 2);
    let m = match options(&cmd, args) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let format = match m.last_of(&["u", "unified", "c", "context"]) {
        Some("u") => DiffFormat::Unified(3),
        Some("unified") => match m.value("unified").unwrap_or("3").parse() {
            Ok(n) => DiffFormat::Unified(n),
            Err(_) => {
                return usage(
                    "diff",
                    format!(
                        "invalid context length {}",
                        quote(m.value("unified").unwrap_or(""))
                    ),
                );
            }
        },
        Some("c") => DiffFormat::Context(3),
        Some("context") => match m.value("context").unwrap_or("3").parse() {
            Ok(n) => DiffFormat::Context(n),
            Err(_) => {
                return usage(
                    "diff",
                    format!(
                        "invalid context length {}",
                        quote(m.value("context").unwrap_or(""))
                    ),
                );
            }
        },
        _ => DiffFormat::Normal,
    };

    let color = if m.flag("color") {
        match m.value("color") {
            None | Some("") | Some("always") => true,
            Some("never") => false,
            Some("auto") => stdout().is_terminal(),
            Some(other) => {
                return usage(
                    "diff",
                    format!("invalid argument {} for --color", quote(other)),
                );
            }
        }
    } else {
        false
    };

    let opts = DiffOpts {
        format,
        brief: m.flag("brief"),
        report_identical: m.flag("report-identical-files"),
        ignore_case: m.flag("ignore-case"),
        ignore_space_change: m.flag("ignore-space-change"),
        ignore_all_space: m.flag("ignore-all-space"),
        ignore_blank_lines: m.flag("ignore-blank-lines"),
        text: m.flag("text"),
        recursive: m.flag("recursive"),
        new_file: m.flag("new-file"),
        color,
    };

    let pos = m.positionals();
    let p1 = pos[0].as_str();
    let p2 = pos[1].as_str();
    let labels = m.values("label");
    let label1 = labels.first().map_or(p1, String::as_str);
    let label2 = labels.get(1).map_or(p2, String::as_str);

    if p1 != "-" && p2 != "-" {
        let is_dir1 = fs::metadata(p1).is_ok_and(|meta| meta.is_dir());
        let is_dir2 = fs::metadata(p2).is_ok_and(|meta| meta.is_dir());
        if is_dir1 && is_dir2 {
            let mut ancestors1 = BTreeSet::new();
            let mut ancestors2 = BTreeSet::new();
            return diff_dirs(p1, p2, opts, &mut ancestors1, &mut ancestors2);
        }
        if is_dir1 {
            let base = crate::util::base_name(p2).unwrap_or(p2);
            let target = join(p1, base);
            return diff_files_pair(&target, p2, &target, label2, opts);
        }
        if is_dir2 {
            let base = crate::util::base_name(p1).unwrap_or(p1);
            let target = join(p2, base);
            return diff_files_pair(p1, &target, label1, &target, opts);
        }
    }

    diff_files_pair(p1, p2, label1, label2, opts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unified_and_normal_diff_outputs() {
        let opts_u = DiffOpts {
            format: DiffFormat::Unified(1),
            brief: false,
            report_identical: false,
            ignore_case: false,
            ignore_space_change: false,
            ignore_all_space: false,
            ignore_blank_lines: false,
            text: false,
            recursive: false,
            new_file: false,
            color: false,
        };
        let (differ, out) = diff_bytes(b"a\nb\nc\n", b"a\nB\nc\n", "old", "new", opts_u);
        assert!(differ);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "--- old\n+++ new\n@@ -1,3 +1,3 @@\n a\n-b\n+B\n c\n"
        );

        let opts_n = DiffOpts {
            format: DiffFormat::Normal,
            ..opts_u
        };
        let (differ_n, out_n) = diff_bytes(b"a\nb\nc\n", b"a\nB\nc\n", "old", "new", opts_n);
        assert!(differ_n);
        assert_eq!(String::from_utf8(out_n).unwrap(), "2c2\n< b\n---\n> B\n");
    }

    #[test]
    fn diff_handles_binary_and_case_ignore() {
        let opts = DiffOpts {
            format: DiffFormat::Unified(3),
            brief: false,
            report_identical: false,
            ignore_case: true,
            ignore_space_change: false,
            ignore_all_space: false,
            ignore_blank_lines: false,
            text: false,
            recursive: false,
            new_file: false,
            color: false,
        };
        let (differ, _) = diff_bytes(b"Hello\n", b"hello\n", "a", "b", opts);
        assert!(!differ);

        let (bin_diff, bin_out) = diff_bytes(b"\0abc", b"\0abd", "a", "b", opts);
        assert!(bin_diff);
        assert_eq!(
            String::from_utf8(bin_out).unwrap(),
            "Binary files a and b differ\n"
        );
    }

    #[test]
    fn cmp_skip_and_visible_byte() {
        assert_eq!(parse_cmp_skips("10:20"), Some((10, 20)));
        assert_eq!(parse_cmp_skips("1K"), Some((1024, 1024)));
        assert_eq!(format_visible_byte(0x01), "^A");
        assert_eq!(format_visible_byte(b'x'), "x");
    }
}
