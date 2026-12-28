//! `cmp` and `diff`.

use alloc::collections::BTreeSet;
use alloc::vec;
use core::fmt::Write as _;

use fe_ulib::fs;
use fe_ulib::io::{SeekFrom, stdout};
use fe_ulib::prelude::*;
use fe_util::args::Command;
use fe_util::text::diff::{Change, Tag, diff as seq_diff, lines};

use crate::util::input::{BLOCK, Input, display_name, open, read_all};
use crate::util::{
    base_name, join, list_dir, local, options, put, quote, size_arg, time_zone, usage, warn,
};

fn parse_skip_pair(spec: &str) -> Option<(u64, u64)> {
    match spec.split_once(':') {
        Some((a, b)) => Some((size_arg(a)?, size_arg(b)?)),
        None => {
            let n = size_arg(spec)?;
            Some((n, n))
        }
    }
}

fn skip_bytes(input: &mut Input, count: u64) -> Result<(), fe_ulib::Errno> {
    if count == 0 {
        return Ok(());
    }
    if let Input::File(f) = input
        && f.seek(SeekFrom::Start(count)).is_ok()
    {
        return Ok(());
    }
    let mut rem = count;
    let mut buf = vec![0u8; BLOCK];
    while rem > 0 {
        let want = usize::try_from(rem.min(buf.len() as u64)).unwrap_or(BLOCK);
        let n = input.read(&mut buf[..want])?;
        if n == 0 {
            break;
        }
        rem -= n as u64;
    }
    Ok(())
}

fn format_byte(b: u8) -> String {
    match b {
        0..=0x1f => format!("^{}", (b + 0x40) as char),
        0x20..=0x7e => format!("{}", b as char),
        0x7f => String::from("^?"),
        0x80..=0x9f => format!("M-^{}", (b - 0x80 + 0x40) as char),
        0xa0..=0xfe => format!("M-{}", (b - 0x80) as char),
        0xff => String::from("M-^?"),
    }
}

/// The `cmp` command.
pub fn cmp(args: &[String]) -> i32 {
    let command = Command::new("cmp")
        .about("Compare two files byte by byte.")
        .flag('b', "print-bytes", "Print differing bytes")
        .option(
            'i',
            "ignore-initial",
            "SKIP",
            "Skip first SKIP (or SKIP1:SKIP2) bytes of input",
        )
        .flag(
            'l',
            "verbose",
            "Output byte numbers and differing byte values",
        )
        .option('n', "bytes", "LIMIT", "Compare at most LIMIT bytes")
        .flag('s', "quiet", "Suppress all normal output")
        .flag(None, "silent", "Suppress all normal output")
        .positional("FILE1", "First file", 1, 1)
        .positional("FILE2", "Second file (default -)", 0, 1)
        .positional("SKIP1", "Optional skip for FILE1", 0, 1)
        .positional("SKIP2", "Optional skip for FILE2", 0, 1);

    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let print_bytes = matches.flag("print-bytes");
    let verbose = matches.flag("verbose");
    let silent = matches.flag("quiet") || matches.flag("silent");

    if verbose && silent {
        return usage("cmp", "options -l and -s are incompatible");
    }

    let (mut skip1, mut skip2) = match matches.value("ignore-initial") {
        Some(spec) => match parse_skip_pair(spec) {
            Some(pair) => pair,
            None => {
                return usage(
                    "cmp",
                    format_args!("invalid --ignore-initial value {}", quote(spec)),
                );
            }
        },
        None => (0, 0),
    };

    let limit = match matches.value("bytes") {
        Some(spec) => match size_arg(spec) {
            Some(n) => Some(n),
            None => return usage("cmp", format_args!("invalid --bytes value {}", quote(spec))),
        },
        None => None,
    };

    let pos = matches.positionals();
    let file1 = pos[0].as_str();
    let file2 = pos.get(1).map_or("-", String::as_str);
    if let Some(s1) = pos.get(2) {
        match size_arg(s1) {
            Some(v) => skip1 = v,
            None => return usage("cmp", format_args!("invalid skip value {}", quote(s1))),
        }
    }
    if let Some(s2) = pos.get(3) {
        match size_arg(s2) {
            Some(v) => skip2 = v,
            None => return usage("cmp", format_args!("invalid skip value {}", quote(s2))),
        }
    }

    // Comparing a file to itself with identical skip offsets is always equal.
    if file1 == "-" && file2 == "-" && skip1 == skip2 {
        return 0;
    }

    let mut in1 = match open(file1) {
        Ok(f) => f,
        Err(e) => {
            if !silent {
                warn!("cmp", "{}: {e}", display_name(file1));
            }
            return 2;
        }
    };
    let mut in2 = match open(file2) {
        Ok(f) => f,
        Err(e) => {
            if !silent {
                warn!("cmp", "{}: {e}", display_name(file2));
            }
            return 2;
        }
    };

    if let Err(e) = skip_bytes(&mut in1, skip1) {
        if !silent {
            warn!("cmp", "{}: {e}", display_name(file1));
        }
        return 2;
    }
    if let Err(e) = skip_bytes(&mut in2, skip2) {
        if !silent {
            warn!("cmp", "{}: {e}", display_name(file2));
        }
        return 2;
    }

    let mut buf1 = vec![0u8; BLOCK];
    let mut buf2 = vec![0u8; BLOCK];
    let mut off1 = 0usize;
    let mut len1 = 0usize;
    let mut off2 = 0usize;
    let mut len2 = 0usize;
    let mut eof1 = false;
    let mut eof2 = false;

    let mut byte_pos: u64 = 0;
    let mut line_num: u64 = 1;
    let mut differed = false;

    loop {
        if let Some(max_bytes) = limit
            && byte_pos >= max_bytes
        {
            break;
        }
        if off1 == len1 && !eof1 {
            off1 = 0;
            match in1.read(&mut buf1) {
                Ok(0) => {
                    len1 = 0;
                    eof1 = true;
                }
                Ok(n) => len1 = n,
                Err(e) => {
                    if !silent {
                        warn!("cmp", "{}: {e}", display_name(file1));
                    }
                    return 2;
                }
            }
        }
        if off2 == len2 && !eof2 {
            off2 = 0;
            match in2.read(&mut buf2) {
                Ok(0) => {
                    len2 = 0;
                    eof2 = true;
                }
                Ok(n) => len2 = n,
                Err(e) => {
                    if !silent {
                        warn!("cmp", "{}: {e}", display_name(file2));
                    }
                    return 2;
                }
            }
        }

        let avail1 = len1 - off1;
        let avail2 = len2 - off2;
        if avail1 == 0 && avail2 == 0 {
            break;
        }
        if avail1 == 0 || avail2 == 0 {
            differed = true;
            if !silent {
                let ended = if avail1 == 0 { file1 } else { file2 };
                if byte_pos == 0 {
                    warn!("cmp", "EOF on {} which is empty", display_name(ended));
                } else {
                    warn!(
                        "cmp",
                        "EOF on {} after byte {byte_pos}, in line {line_num}",
                        display_name(ended)
                    );
                }
            }
            break;
        }

        let mut step = avail1.min(avail2);
        if let Some(max_bytes) = limit {
            let rem = max_bytes - byte_pos;
            step = step.min(usize::try_from(rem).unwrap_or(step));
        }

        let s1 = &buf1[off1..off1 + step];
        let s2 = &buf2[off2..off2 + step];

        if s1 == s2 {
            for &b in s1 {
                if b == b'\n' {
                    line_num += 1;
                }
            }
            byte_pos += step as u64;
            off1 += step;
            off2 += step;
            continue;
        }

        for i in 0..step {
            let b1 = s1[i];
            let b2 = s2[i];
            byte_pos += 1;
            if b1 != b2 {
                differed = true;
                if silent {
                    return 1;
                }
                if verbose {
                    if print_bytes {
                        let line = format!(
                            "{byte_pos} {:3o} {:<4} {:3o} {}\n",
                            b1,
                            format_byte(b1),
                            b2,
                            format_byte(b2)
                        );
                        put(line.as_bytes());
                    } else {
                        let line = format!("{byte_pos} {:3o} {:3o}\n", b1, b2);
                        put(line.as_bytes());
                    }
                } else {
                    if print_bytes {
                        let line = format!(
                            "{} {} differ: byte {byte_pos}, line {line_num} is {:3o} {} {:3o} {}\n",
                            file1,
                            file2,
                            b1,
                            format_byte(b1),
                            b2,
                            format_byte(b2)
                        );
                        put(line.as_bytes());
                    } else {
                        let line =
                            format!("{file1} {file2} differ: byte {byte_pos}, line {line_num}\n");
                        put(line.as_bytes());
                    }
                    return 1;
                }
            }
            if b1 == b'\n' {
                line_num += 1;
            }
        }
        off1 += step;
        off2 += step;
    }

    i32::from(differed)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DiffFormat {
    Normal,
    Unified(usize),
    Context(usize),
}

struct DiffOpts {
    format: DiffFormat,
    brief: bool,
    report_identical: bool,
    recursive: bool,
    new_file: bool,
    ignore_case: bool,
    ignore_space_change: bool,
    ignore_all_space: bool,
    ignore_blank_lines: bool,
    text: bool,
    color: bool,
    labels: Vec<String>,
}

fn is_binary(data: &[u8]) -> bool {
    let sample = &data[..data.len().min(8192)];
    sample.contains(&0)
}

fn normalize_line(line: &str, opts: &DiffOpts) -> String {
    let body = line.strip_suffix('\n').unwrap_or(line);
    let mut out = String::with_capacity(body.len());
    if opts.ignore_all_space {
        for c in body.chars() {
            if !c.is_whitespace() {
                if opts.ignore_case {
                    for lc in c.to_lowercase() {
                        out.push(lc);
                    }
                } else {
                    out.push(c);
                }
            }
        }
    } else if opts.ignore_space_change {
        let mut in_ws = false;
        let trimmed = body.trim_end_matches([' ', '\t', '\r']);
        for c in trimmed.chars() {
            if c == ' ' || c == '\t' || c == '\r' {
                if !in_ws {
                    out.push(' ');
                    in_ws = true;
                }
            } else {
                in_ws = false;
                if opts.ignore_case {
                    for lc in c.to_lowercase() {
                        out.push(lc);
                    }
                } else {
                    out.push(c);
                }
            }
        }
    } else if opts.ignore_case {
        for c in body.chars() {
            for lc in c.to_lowercase() {
                out.push(lc);
            }
        }
    } else {
        out.push_str(body);
    }
    if line.ends_with('\n') {
        out.push('\n');
    }
    out
}

fn is_blank_line(line: &str) -> bool {
    line.trim_end_matches(['\r', '\n']).is_empty()
}

fn change_is_blank_only(change: &Change, old: &[&str], new: &[&str]) -> bool {
    match change.tag {
        Tag::Equal => true,
        Tag::Delete => old[change.old.clone()].iter().all(|l| is_blank_line(l)),
        Tag::Insert => new[change.new.clone()].iter().all(|l| is_blank_line(l)),
    }
}

fn write_normal_range(out: &mut String, start: usize, end: usize) {
    let len = end - start;
    if len == 0 {
        let _ = write!(out, "{start}");
    } else if len == 1 {
        let _ = write!(out, "{}", start + 1);
    } else {
        let _ = write!(out, "{},{end}", start + 1);
    }
}

fn push_diff_line(out: &mut String, prefix: &str, line: &str, color_code: Option<&str>) {
    if let Some(code) = color_code {
        out.push_str(code);
    }
    out.push_str(prefix);
    out.push_str(line);
    if !line.ends_with('\n') {
        if color_code.is_some() {
            out.push_str("\x1b[0m");
        }
        out.push_str("\n\\ No newline at end of file\n");
        return;
    }
    if color_code.is_some() {
        out.pop();
        out.push_str("\x1b[0m\n");
    }
}

fn format_normal(old: &[&str], new: &[&str], changes: &[Change], color: bool) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < changes.len() {
        if changes[i].tag == Tag::Equal {
            i += 1;
            continue;
        }
        let old_start = changes[i].old.start;
        let new_start = changes[i].new.start;
        let mut old_end = changes[i].old.end;
        let mut new_end = changes[i].new.end;
        let mut j = i + 1;
        while j < changes.len() && changes[j].tag != Tag::Equal {
            old_end = changes[j].old.end;
            new_end = changes[j].new.end;
            j += 1;
        }
        let op = match (old_end > old_start, new_end > new_start) {
            (true, true) => 'c',
            (true, false) => 'd',
            (false, true) => 'a',
            (false, false) => {
                i = j;
                continue;
            }
        };
        if color {
            out.push_str("\x1b[36m");
        }
        write_normal_range(&mut out, old_start, old_end);
        out.push(op);
        write_normal_range(&mut out, new_start, new_end);
        if color {
            out.push_str("\x1b[0m");
        }
        out.push('\n');
        for line in &old[old_start..old_end] {
            push_diff_line(&mut out, "< ", line, color.then_some("\x1b[31m"));
        }
        if op == 'c' {
            out.push_str("---\n");
        }
        for line in &new[new_start..new_end] {
            push_diff_line(&mut out, "> ", line, color.then_some("\x1b[32m"));
        }
        i = j;
    }
    out
}

fn unified_span(out: &mut String, start: usize, end: usize) {
    let len = end - start;
    let first = start + usize::from(len > 0);
    if len == 1 {
        let _ = write!(out, "{first}");
    } else {
        let _ = write!(out, "{first},{len}");
    }
}

fn format_unified(
    old: &[&str],
    new: &[&str],
    changes: &[Change],
    old_label: &str,
    new_label: &str,
    context: usize,
    color: bool,
) -> String {
    let edits: Vec<usize> = (0..changes.len())
        .filter(|&i| changes[i].tag != Tag::Equal)
        .collect();
    if edits.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    if color {
        let _ = write!(
            out,
            "\x1b[1m--- {old_label}\x1b[0m\n\x1b[1m+++ {new_label}\x1b[0m\n"
        );
    } else {
        let _ = write!(out, "--- {old_label}\n+++ {new_label}\n");
    }
    let mut next = 0;
    while next < edits.len() {
        let first = edits[next];
        let mut last = first;
        next += 1;
        while next < edits.len() {
            let between: usize = changes[last + 1..edits[next]]
                .iter()
                .map(|c| c.old.len())
                .sum();
            if between > context.saturating_mul(2) {
                break;
            }
            last = edits[next];
            next += 1;
        }
        let start = &changes[first];
        let end = &changes[last];
        let before = first
            .checked_sub(1)
            .map_or(0, |k| changes[k].old.len().min(context));
        let after = changes
            .get(last + 1)
            .map_or(0, |c| c.old.len().min(context));
        let old_start = start.old.start - before;
        let old_end = end.old.end + after;
        let new_start = start.new.start - before;
        let new_end = end.new.end + after;

        if color {
            out.push_str("\x1b[36m");
        }
        out.push_str("@@ -");
        unified_span(&mut out, old_start, old_end);
        out.push_str(" +");
        unified_span(&mut out, new_start, new_end);
        out.push_str(" @@");
        if color {
            out.push_str("\x1b[0m");
        }
        out.push('\n');

        for line in &old[old_start..start.old.start] {
            push_diff_line(&mut out, " ", line, None);
        }
        for ch in &changes[first..=last] {
            match ch.tag {
                Tag::Equal => {
                    for line in &old[ch.old.clone()] {
                        push_diff_line(&mut out, " ", line, None);
                    }
                }
                Tag::Delete => {
                    for line in &old[ch.old.clone()] {
                        push_diff_line(&mut out, "-", line, color.then_some("\x1b[31m"));
                    }
                }
                Tag::Insert => {
                    for line in &new[ch.new.clone()] {
                        push_diff_line(&mut out, "+", line, color.then_some("\x1b[32m"));
                    }
                }
            }
        }
        for line in &old[end.old.end..old_end] {
            push_diff_line(&mut out, " ", line, None);
        }
    }
    out
}

fn format_context(
    old: &[&str],
    new: &[&str],
    changes: &[Change],
    old_label: &str,
    new_label: &str,
    context: usize,
    color: bool,
) -> String {
    let edits: Vec<usize> = (0..changes.len())
        .filter(|&i| changes[i].tag != Tag::Equal)
        .collect();
    if edits.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    let _ = write!(out, "*** {old_label}\n--- {new_label}\n");
    let mut next = 0;
    while next < edits.len() {
        let first = edits[next];
        let mut last = first;
        next += 1;
        while next < edits.len() {
            let between: usize = changes[last + 1..edits[next]]
                .iter()
                .map(|c| c.old.len())
                .sum();
            if between > context.saturating_mul(2) {
                break;
            }
            last = edits[next];
            next += 1;
        }
        let start = &changes[first];
        let end = &changes[last];
        let before = first
            .checked_sub(1)
            .map_or(0, |k| changes[k].old.len().min(context));
        let after = changes
            .get(last + 1)
            .map_or(0, |c| c.old.len().min(context));
        let old_start = start.old.start - before;
        let old_end = end.old.end + after;
        let new_start = start.new.start - before;
        let new_end = end.new.end + after;

        out.push_str("***************\n*** ");
        write_normal_range(&mut out, old_start, old_end);
        out.push_str(" ****\n");
        let has_del = changes[first..=last].iter().any(|c| c.tag == Tag::Delete);
        if has_del {
            for line in &old[old_start..start.old.start] {
                push_diff_line(&mut out, "  ", line, None);
            }
            let mut idx = first;
            while idx <= last {
                match changes[idx].tag {
                    Tag::Equal => {
                        for line in &old[changes[idx].old.clone()] {
                            push_diff_line(&mut out, "  ", line, None);
                        }
                    }
                    Tag::Delete => {
                        let replaced = idx < last && changes[idx + 1].tag == Tag::Insert;
                        let mark = if replaced { "! " } else { "- " };
                        for line in &old[changes[idx].old.clone()] {
                            push_diff_line(&mut out, mark, line, color.then_some("\x1b[31m"));
                        }
                    }
                    Tag::Insert => {}
                }
                idx += 1;
            }
            for line in &old[end.old.end..old_end] {
                push_diff_line(&mut out, "  ", line, None);
            }
        }

        out.push_str("--- ");
        write_normal_range(&mut out, new_start, new_end);
        out.push_str(" ----\n");
        let has_ins = changes[first..=last].iter().any(|c| c.tag == Tag::Insert);
        if has_ins {
            for line in &new[new_start..start.new.start] {
                push_diff_line(&mut out, "  ", line, None);
            }
            let mut idx = first;
            while idx <= last {
                match changes[idx].tag {
                    Tag::Equal => {
                        for line in &new[changes[idx].new.clone()] {
                            push_diff_line(&mut out, "  ", line, None);
                        }
                    }
                    Tag::Insert => {
                        let replaced = idx > first && changes[idx - 1].tag == Tag::Delete;
                        let mark = if replaced { "! " } else { "+ " };
                        for line in &new[changes[idx].new.clone()] {
                            push_diff_line(&mut out, mark, line, color.then_some("\x1b[32m"));
                        }
                    }
                    Tag::Delete => {}
                }
                idx += 1;
            }
            for line in &new[end.new.end..new_end] {
                push_diff_line(&mut out, "  ", line, None);
            }
        }
    }
    out
}

fn file_label(path: &str, mtime: Option<i64>, override_label: Option<&str>) -> String {
    if let Some(lbl) = override_label {
        return lbl.into();
    }
    if let Some(nanos) = mtime {
        let zone = time_zone();
        let ts = local(&zone, nanos).format("%Y-%m-%d %H:%M:%S.%N %z");
        format!("{path}\t{ts}")
    } else {
        path.into()
    }
}

fn diff_bytes(
    name1: &str,
    data1: &[u8],
    mtime1: Option<i64>,
    name2: &str,
    data2: &[u8],
    mtime2: Option<i64>,
    opts: &DiffOpts,
) -> i32 {
    if !opts.text && (is_binary(data1) || is_binary(data2)) {
        if data1 == data2 {
            if opts.report_identical {
                let msg = format!("Files {name1} and {name2} are identical\n");
                put(msg.as_bytes());
            }
            return 0;
        }
        let msg = format!("Binary files {name1} and {name2} differ\n");
        put(msg.as_bytes());
        return 1;
    }

    let text1 = String::from_utf8_lossy(data1);
    let text2 = String::from_utf8_lossy(data2);
    let old_lines = lines(&text1);
    let new_lines = lines(&text2);

    let mut changes = if opts.ignore_case || opts.ignore_space_change || opts.ignore_all_space {
        let norm1: Vec<String> = old_lines.iter().map(|l| normalize_line(l, opts)).collect();
        let norm2: Vec<String> = new_lines.iter().map(|l| normalize_line(l, opts)).collect();
        seq_diff(&norm1, &norm2)
    } else {
        seq_diff(&old_lines, &new_lines)
    };

    if opts.ignore_blank_lines {
        for ch in &mut changes {
            if ch.tag != Tag::Equal && change_is_blank_only(ch, &old_lines, &new_lines) {
                ch.tag = Tag::Equal;
            }
        }
    }

    let has_diff = changes.iter().any(|c| c.tag != Tag::Equal);
    if !has_diff {
        if opts.report_identical {
            let msg = format!("Files {name1} and {name2} are identical\n");
            put(msg.as_bytes());
        }
        return 0;
    }

    if opts.brief {
        let msg = format!("Files {name1} and {name2} differ\n");
        put(msg.as_bytes());
        return 1;
    }

    let lbl1 = file_label(name1, mtime1, opts.labels.first().map(String::as_str));
    let lbl2 = file_label(name2, mtime2, opts.labels.get(1).map(String::as_str));

    let rendered = match opts.format {
        DiffFormat::Normal => format_normal(&old_lines, &new_lines, &changes, opts.color),
        DiffFormat::Unified(ctx) => format_unified(
            &old_lines, &new_lines, &changes, &lbl1, &lbl2, ctx, opts.color,
        ),
        DiffFormat::Context(ctx) => format_context(
            &old_lines, &new_lines, &changes, &lbl1, &lbl2, ctx, opts.color,
        ),
    };
    put(rendered.as_bytes());
    1
}

fn diff_files(path1: &str, path2: &str, opts: &DiffOpts) -> i32 {
    if path1 == "-" && path2 == "-" {
        if opts.report_identical {
            put(b"Files - and - are identical\n");
        }
        return 0;
    }
    let mtime1 = if path1 == "-" {
        None
    } else {
        fs::metadata(path1).ok().map(|m| m.stat().mtime)
    };
    let mtime2 = if path2 == "-" {
        None
    } else {
        fs::metadata(path2).ok().map(|m| m.stat().mtime)
    };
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
    diff_bytes(path1, &data1, mtime1, path2, &data2, mtime2, opts)
}

fn diff_dirs(dir1: &str, dir2: &str, opts: &DiffOpts) -> i32 {
    let mut failed = false;
    let list1 = match list_dir("diff", dir1, &mut failed) {
        Ok(v) => v,
        Err(e) => {
            warn!("diff", "{dir1}: {e}");
            return 2;
        }
    };
    let list2 = match list_dir("diff", dir2, &mut failed) {
        Ok(v) => v,
        Err(e) => {
            warn!("diff", "{dir2}: {e}");
            return 2;
        }
    };

    let set1: BTreeSet<String> = list1.into_iter().collect();
    let set2: BTreeSet<String> = list2.into_iter().collect();
    let all: BTreeSet<&String> = set1.iter().chain(set2.iter()).collect();
    let mut exit = if failed { 2 } else { 0 };

    for name in all {
        let in1 = set1.contains(name);
        let in2 = set2.contains(name);
        let p1 = join(dir1, name);
        let p2 = join(dir2, name);
        match (in1, in2) {
            (true, false) => {
                if opts.new_file && fs::metadata(&p1).is_ok_and(|m| m.is_file()) {
                    let mtime1 = fs::metadata(&p1).ok().map(|m| m.stat().mtime);
                    match read_all(&p1) {
                        Ok(data1) => {
                            let code = diff_bytes(&p1, &data1, mtime1, &p2, b"", None, opts);
                            exit = exit.max(code);
                        }
                        Err(e) => {
                            warn!("diff", "{p1}: {e}");
                            exit = 2;
                        }
                    }
                } else {
                    let msg = format!("Only in {dir1}: {name}\n");
                    put(msg.as_bytes());
                    exit = exit.max(1);
                }
            }
            (false, true) => {
                if opts.new_file && fs::metadata(&p2).is_ok_and(|m| m.is_file()) {
                    let mtime2 = fs::metadata(&p2).ok().map(|m| m.stat().mtime);
                    match read_all(&p2) {
                        Ok(data2) => {
                            let code = diff_bytes(&p1, b"", None, &p2, &data2, mtime2, opts);
                            exit = exit.max(code);
                        }
                        Err(e) => {
                            warn!("diff", "{p2}: {e}");
                            exit = 2;
                        }
                    }
                } else {
                    let msg = format!("Only in {dir2}: {name}\n");
                    put(msg.as_bytes());
                    exit = exit.max(1);
                }
            }
            (true, true) => {
                let m1 = fs::metadata(&p1);
                let m2 = fs::metadata(&p2);
                match (m1, m2) {
                    (Ok(a), Ok(b)) if a.is_dir() && b.is_dir() => {
                        if opts.recursive {
                            let code = diff_dirs(&p1, &p2, opts);
                            exit = exit.max(code);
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
                        exit = exit.max(1);
                    }
                    (Ok(_), Ok(_)) => {
                        let code = diff_files(&p1, &p2, opts);
                        exit = exit.max(code);
                    }
                    (Err(e), _) => {
                        warn!("diff", "{p1}: {e}");
                        exit = 2;
                    }
                    (_, Err(e)) => {
                        warn!("diff", "{p2}: {e}");
                        exit = 2;
                    }
                }
            }
            (false, false) => {}
        }
    }
    exit
}

/// The `diff` command.
pub fn diff(args: &[String]) -> i32 {
    let command = Command::new("diff")
        .about("Compare files line by line.")
        .flag('u', "", "Output 3 lines of unified context")
        .option('U', "unified", "NUM", "Output NUM lines of unified context")
        .flag('c', "", "Output 3 lines of copied context")
        .option('C', "context", "NUM", "Output NUM lines of copied context")
        .flag('q', "brief", "Report only when files differ")
        .flag(
            's',
            "report-identical-files",
            "Report when two files are the same",
        )
        .flag('r', "recursive", "Recursively compare subdirectories")
        .flag('N', "new-file", "Treat absent files as empty")
        .flag(
            'i',
            "ignore-case",
            "Ignore case differences in file contents",
        )
        .flag(
            'b',
            "ignore-space-change",
            "Ignore changes in the amount of white space",
        )
        .flag('w', "ignore-all-space", "Ignore all white space")
        .flag(
            'B',
            "ignore-blank-lines",
            "Ignore changes where lines are all blank",
        )
        .flag('a', "text", "Treat all files as text")
        .option(
            None,
            "label",
            "LABEL",
            "Use LABEL instead of file name and timestamp",
        )
        .optional_value(
            None,
            "color",
            "WHEN",
            "Colorize the output: never, always, auto",
        )
        .positional("FILE1", "First file or directory", 1, 1)
        .positional("FILE2", "Second file or directory", 1, 1);

    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let format = match matches.last_of(&["u", "U", "c", "C"]) {
        Some("u") => DiffFormat::Unified(3),
        Some("U") => match matches.parsed::<usize>("unified") {
            Ok(Some(n)) => DiffFormat::Unified(n),
            Ok(None) => DiffFormat::Unified(3),
            Err(e) => {
                eprintln!("{e}");
                return e.exit_code();
            }
        },
        Some("c") => DiffFormat::Context(3),
        Some("C") => match matches.parsed::<usize>("context") {
            Ok(Some(n)) => DiffFormat::Context(n),
            Ok(None) => DiffFormat::Context(3),
            Err(e) => {
                eprintln!("{e}");
                return e.exit_code();
            }
        },
        _ => DiffFormat::Normal,
    };

    let color = if matches.flag("color") {
        match matches.value("color").unwrap_or("always") {
            "always" => true,
            "never" => false,
            "auto" => stdout().is_terminal(),
            other => {
                return usage(
                    "diff",
                    format_args!("invalid --color value {}", quote(other)),
                );
            }
        }
    } else {
        false
    };

    let opts = DiffOpts {
        format,
        brief: matches.flag("brief"),
        report_identical: matches.flag("report-identical-files"),
        recursive: matches.flag("recursive"),
        new_file: matches.flag("new-file"),
        ignore_case: matches.flag("ignore-case"),
        ignore_space_change: matches.flag("ignore-space-change"),
        ignore_all_space: matches.flag("ignore-all-space"),
        ignore_blank_lines: matches.flag("ignore-blank-lines"),
        text: matches.flag("text"),
        color,
        labels: matches.values("label").to_vec(),
    };

    let p1 = matches.positional(0).unwrap_or("");
    let p2 = matches.positional(1).unwrap_or("");
    let d1 = p1 != "-" && fs::metadata(p1).is_ok_and(|m| m.is_dir());
    let d2 = p2 != "-" && fs::metadata(p2).is_ok_and(|m| m.is_dir());

    match (d1, d2) {
        (true, true) => diff_dirs(p1, p2, &opts),
        (true, false) => {
            if let Some(name) = base_name(p2) {
                let target = join(p1, name);
                diff_files(&target, p2, &opts)
            } else {
                warn!(
                    "diff",
                    "cannot compare directory {} with {}",
                    quote(p1),
                    quote(p2)
                );
                2
            }
        }
        (false, true) => {
            if let Some(name) = base_name(p1) {
                let target = join(p2, name);
                diff_files(p1, &target, &opts)
            } else {
                warn!(
                    "diff",
                    "cannot compare {} with directory {}",
                    quote(p1),
                    quote(p2)
                );
                2
            }
        }
        (false, false) => diff_files(p1, p2, &opts),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cmp_skip_and_byte_formatting() {
        assert_eq!(parse_skip_pair("16"), Some((16, 16)));
        assert_eq!(parse_skip_pair("1K:2K"), Some((1024, 2048)));
        assert_eq!(parse_skip_pair("bad"), None);
        assert_eq!(format_byte(b'A'), "A");
        assert_eq!(format_byte(0), "^@");
        assert_eq!(format_byte(0x7f), "^?");
    }

    #[test]
    fn normal_and_unified_formatting() {
        let a = lines("one\ntwo\nthree\n");
        let b = lines("one\nTWO\nthree\n");
        let ch = seq_diff(&a, &b);
        let norm = format_normal(&a, &b, &ch, false);
        assert_eq!(norm, "2c2\n< two\n---\n> TWO\n");
        let uni = format_unified(&a, &b, &ch, "a.txt", "b.txt", 3, false);
        assert!(uni.contains("--- a.txt\n+++ b.txt\n"));
        assert!(uni.contains("@@ -1,3 +1,3 @@\n one\n-two\n+TWO\n three\n"));
    }

    #[test]
    fn ignore_whitespace_and_case() {
        let opts = DiffOpts {
            format: DiffFormat::Normal,
            brief: false,
            report_identical: false,
            recursive: false,
            new_file: false,
            ignore_case: true,
            ignore_space_change: true,
            ignore_all_space: false,
            ignore_blank_lines: false,
            text: false,
            color: false,
            labels: Vec::new(),
        };
        assert_eq!(normalize_line("Hello   World  \n", &opts), "hello world\n");
        assert_eq!(normalize_line("hello\tworld\n", &opts), "hello world\n");
    }
}
