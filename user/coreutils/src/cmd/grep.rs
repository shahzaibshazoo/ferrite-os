//! `grep`: print lines matching patterns.

use alloc::collections::{BTreeSet, VecDeque};

use fe_ulib::Errno;
use fe_ulib::fs;
use fe_ulib::io::{BufReader, stdout};
use fe_ulib::prelude::*;
use fe_util::args::Command;
use fe_util::regex::{Flags, Regex};

use crate::util::fnmatch::Pattern as GlobPattern;
use crate::util::input::{BLOCK, Input, display_name, next_line, open, open_buffered};
use crate::util::pattern::{Hay, Matcher, Syntax, translate};
use crate::util::{join, list_dir, options, put, quote, usage, warn};

const COLOR_MATCH: &[u8] = b"\x1b[01;31m";
const COLOR_FILE: &[u8] = b"\x1b[35m";
const COLOR_NUM: &[u8] = b"\x1b[32m";
const COLOR_SEP: &[u8] = b"\x1b[36m";
const COLOR_RESET: &[u8] = b"\x1b[m";

#[derive(Clone, Copy, PartialEq, Eq)]
enum BinaryMode {
    Binary,
    Text,
    WithoutMatch,
}

struct GrepOpts {
    invert: bool,
    word_regexp: bool,
    line_regexp: bool,
    line_number: bool,
    byte_offset: bool,
    count_only: bool,
    files_with_matches: bool,
    files_without_match: bool,
    only_matching: bool,
    quiet: bool,
    no_messages: bool,
    with_filename: bool,
    null_after_file: bool,
    max_count: Option<u64>,
    before: usize,
    after: usize,
    color: bool,
    binary: BinaryMode,
    recursive: bool,
    deref_recursive: bool,
    includes: Vec<GlobPattern>,
    excludes: Vec<GlobPattern>,
    exclude_dirs: Vec<GlobPattern>,
}

const BINARY_PROBE_BYTES: usize = 32 * 1024;

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Shift numeric backreferences `\1`..`\8` by +1 outside bracket expressions when
/// wrapping a translated pattern in an outer capturing group.
fn shift_backrefs(translated: &str) -> String {
    let chars: Vec<char> = translated.chars().collect();
    let mut out = String::with_capacity(translated.len());
    let mut i = 0;
    let mut in_bracket = false;
    while i < chars.len() {
        let c = chars[i];
        if in_bracket {
            out.push(c);
            if c == '\\' && i + 1 < chars.len() {
                i += 1;
                out.push(chars[i]);
            } else if c == ']' {
                in_bracket = false;
            }
            i += 1;
            continue;
        }
        if c == '[' {
            in_bracket = true;
            out.push(c);
            i += 1;
            if i < chars.len() && chars[i] == '^' {
                out.push('^');
                i += 1;
            }
            if i < chars.len() && chars[i] == ']' {
                out.push(']');
                i += 1;
            }
            continue;
        }
        if c == '\\' && i + 1 < chars.len() {
            let next = chars[i + 1];
            out.push('\\');
            if ('1'..='8').contains(&next) {
                out.push(char::from(next as u8 + 1));
            } else {
                out.push(next);
            }
            i += 2;
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

/// Pattern matcher supporting `-w` word-boundary alternations (e.g. `-Ew 'a|ab'` on `ab`).
struct GrepMatcher {
    raw: Matcher,
    word_regexes: Option<Vec<Regex>>,
}

impl GrepMatcher {
    fn new(
        patterns: &[String],
        syntax: Syntax,
        ignore_case: bool,
        word_regexp: bool,
    ) -> Result<Self, String> {
        let raw = Matcher::new(patterns, syntax, ignore_case)?;
        let word_regexes = if word_regexp {
            let mut compiled = Vec::with_capacity(patterns.len());
            let flags = Flags {
                case_insensitive: ignore_case,
                ..Flags::default()
            };
            for p in patterns {
                let translated = translate(p, syntax, false)?;
                let shifted = shift_backrefs(&translated);
                let wrapped = format!("(?:^|[^[:alnum:]_])({shifted})(?:$|[^[:alnum:]_])");
                let re = Regex::with_flags(&wrapped, flags).map_err(|e| e.to_string())?;
                compiled.push(re);
            }
            Some(compiled)
        } else {
            None
        };
        Ok(Self { raw, word_regexes })
    }

    fn find_word_at(&self, text: &str, min_start: usize) -> Option<(usize, usize)> {
        let regexes = self.word_regexes.as_ref()?;
        if min_start > text.len() {
            return None;
        }
        // Back up by one non-word character if present so a match starting right at
        // `min_start` can satisfy the leading `(?:^|[^[:alnum:]_])` context.
        let search_start = if min_start > 0
            && let Some(prev) = text[..min_start].chars().next_back()
            && !is_word_char(prev)
        {
            min_start - prev.len_utf8()
        } else {
            min_start
        };

        let mut best: Option<(usize, usize)> = None;
        for re in regexes {
            let mut at = search_start;
            while at <= text.len() {
                let Some(caps) = re.captures_at(text, at) else {
                    break;
                };
                let whole = caps.get(0)?;
                let inner = caps.get(1)?;
                let (s, e) = (inner.start(), inner.end());
                if s >= min_start {
                    if best.is_none_or(|(bs, be)| s < bs || (s == bs && e > be)) {
                        best = Some((s, e));
                    }
                    break;
                }
                if let Some(ch) = text[whole.start()..].chars().next() {
                    at = whole.start() + ch.len_utf8();
                } else {
                    break;
                }
            }
        }
        best
    }
}

/// Find the next match `(start, end)` in `text` at or after `from`, honoring `-w` and `-x`.
fn find_next_match(
    matcher: &GrepMatcher,
    text: &str,
    from: usize,
    word: bool,
    whole_line: bool,
) -> Option<(usize, usize)> {
    if whole_line {
        if from == 0 && matcher.raw.is_full_match(text) {
            return Some((0, text.len()));
        }
        return None;
    }
    if word {
        return matcher.find_word_at(text, from);
    }
    matcher.raw.find_at(text, from)
}

fn line_matches(matcher: &GrepMatcher, text: &str, word: bool, whole_line: bool) -> bool {
    if whole_line {
        matcher.raw.is_full_match(text)
    } else if !word {
        matcher.raw.is_match(text)
    } else {
        matcher.find_word_at(text, 0).is_some()
    }
}

/// Collect all non-overlapping match byte spans in `line` for highlighting or `-o`.
fn collect_match_spans(
    matcher: &GrepMatcher,
    line: &[u8],
    hay: &Hay<'_>,
    word: bool,
    whole_line: bool,
) -> Vec<(usize, usize)> {
    let text = hay.text();
    let mut spans = Vec::new();
    let mut pos = 0usize;
    while pos <= text.len() {
        let Some((s, e)) = find_next_match(matcher, text, pos, word, whole_line) else {
            break;
        };
        let bs = hay.to_bytes(s).min(line.len());
        let be = hay.to_bytes(e).min(line.len());
        spans.push((bs, be));
        if whole_line {
            break;
        }
        if e > s {
            pos = e;
        } else if let Some(ch) = text[e..].chars().next() {
            pos = e + ch.len_utf8();
        } else {
            break;
        }
    }
    spans
}

struct PrefixedReader {
    prefix: Vec<u8>,
    pos: usize,
    inner: Input,
}

impl Read for PrefixedReader {
    fn read(&mut self, buf: &mut [u8]) -> fe_ulib::Result<usize> {
        if self.pos < self.prefix.len() {
            let n = (self.prefix.len() - self.pos).min(buf.len());
            buf[..n].copy_from_slice(&self.prefix[self.pos..self.pos + n]);
            self.pos += n;
            return Ok(n);
        }
        self.inner.read(buf)
    }
}

fn emit_prefix(
    out: &mut Vec<u8>,
    opts: &GrepOpts,
    label: &str,
    line_no: u64,
    byte_off: u64,
    sep: u8,
) {
    let push_sep = |out: &mut Vec<u8>, s: u8| {
        if opts.color {
            out.extend_from_slice(COLOR_SEP);
            out.push(s);
            out.extend_from_slice(COLOR_RESET);
        } else {
            out.push(s);
        }
    };
    if opts.with_filename {
        if opts.color {
            out.extend_from_slice(COLOR_FILE);
            out.extend_from_slice(label.as_bytes());
            out.extend_from_slice(COLOR_RESET);
        } else {
            out.extend_from_slice(label.as_bytes());
        }
        if opts.null_after_file {
            out.push(0);
        } else {
            push_sep(out, sep);
        }
    }
    if opts.line_number {
        let s = format!("{line_no}");
        if opts.color {
            out.extend_from_slice(COLOR_NUM);
            out.extend_from_slice(s.as_bytes());
            out.extend_from_slice(COLOR_RESET);
        } else {
            out.extend_from_slice(s.as_bytes());
        }
        push_sep(out, sep);
    }
    if opts.byte_offset {
        let s = format!("{byte_off}");
        if opts.color {
            out.extend_from_slice(COLOR_NUM);
            out.extend_from_slice(s.as_bytes());
            out.extend_from_slice(COLOR_RESET);
        } else {
            out.extend_from_slice(s.as_bytes());
        }
        push_sep(out, sep);
    }
}

fn emit_highlighted_line(out: &mut Vec<u8>, line: &[u8], spans: &[(usize, usize)], color: bool) {
    if !color || spans.is_empty() {
        out.extend_from_slice(line);
        return;
    }
    let mut cursor = 0usize;
    for &(s, e) in spans {
        if s > cursor {
            out.extend_from_slice(&line[cursor..s]);
        }
        if e > s {
            out.extend_from_slice(COLOR_MATCH);
            out.extend_from_slice(&line[s..e]);
            out.extend_from_slice(COLOR_RESET);
        }
        cursor = e.max(cursor);
    }
    if cursor < line.len() {
        out.extend_from_slice(&line[cursor..]);
    }
}

struct FileResult {
    matched: bool,
    error: bool,
}

fn grep_file(
    path: &str,
    matcher: &GrepMatcher,
    opts: &GrepOpts,
    printed_any_global: &mut bool,
) -> FileResult {
    let label = if path == "-" {
        "(standard input)"
    } else {
        path
    };
    let mut input = match open(path) {
        Ok(i) => i,
        Err(e) => {
            if !opts.no_messages {
                warn!("grep", "{}: {e}", display_name(path));
            }
            return FileResult {
                matched: false,
                error: true,
            };
        }
    };

    // Probe an initial block before printing any line so `-I` never prints
    // lines from a binary file containing a mid-file NUL before exiting 1.
    let mut probe = Vec::new();
    let mut is_binary_file = false;
    if opts.binary != BinaryMode::Text {
        let mut buf = vec![0u8; BINARY_PROBE_BYTES];
        let is_regular =
            matches!(input, Input::File(ref f) if f.metadata().is_ok_and(|m| m.is_file()));
        if is_regular {
            let mut got = 0;
            while got < buf.len() {
                match input.read(&mut buf[got..]) {
                    Ok(0) => break,
                    Ok(n) => got += n,
                    Err(Errno::EINTR) => {}
                    Err(e) => {
                        if !opts.no_messages {
                            warn!("grep", "{}: {e}", display_name(path));
                        }
                        return FileResult {
                            matched: false,
                            error: true,
                        };
                    }
                }
            }
            probe.extend_from_slice(&buf[..got]);
        } else {
            loop {
                match input.read(&mut buf) {
                    Ok(n) => {
                        probe.extend_from_slice(&buf[..n]);
                        break;
                    }
                    Err(Errno::EINTR) => {}
                    Err(e) => {
                        if !opts.no_messages {
                            warn!("grep", "{}: {e}", display_name(path));
                        }
                        return FileResult {
                            matched: false,
                            error: true,
                        };
                    }
                }
            }
        }
        if probe.contains(&0) {
            is_binary_file = true;
            if opts.binary == BinaryMode::WithoutMatch {
                return FileResult {
                    matched: false,
                    error: false,
                };
            }
        }
    }

    let mut reader = BufReader::with_capacity(
        BLOCK,
        PrefixedReader {
            prefix: probe,
            pos: 0,
            inner: input,
        },
    );

    let has_context = opts.before > 0 || opts.after > 0;
    let mut before_buf: VecDeque<(u64, u64, Vec<u8>)> = VecDeque::new();
    let mut after_remaining: usize = 0;
    let mut last_printed_line: Option<u64> = None;

    let mut line = Vec::new();
    let mut out = Vec::new();
    let mut line_no: u64 = 0;
    let mut byte_off: u64 = 0;
    let mut match_count: u64 = 0;
    let mut had_error = false;

    loop {
        if let Some(max) = opts.max_count
            && match_count >= max
            && after_remaining == 0
        {
            break;
        }
        match next_line(&mut reader, b'\n', &mut line) {
            Ok(Some(ended)) => {
                line_no += 1;
                let this_off = byte_off;
                byte_off += line.len() as u64 + u64::from(ended);

                if !is_binary_file && opts.binary != BinaryMode::Text && line.contains(&0) {
                    is_binary_file = true;
                    if opts.binary == BinaryMode::WithoutMatch {
                        return FileResult {
                            matched: false,
                            error: false,
                        };
                    }
                }

                let hay = Hay::new(&line);
                let raw_match =
                    line_matches(matcher, hay.text(), opts.word_regexp, opts.line_regexp);
                let selected = if opts.invert { !raw_match } else { raw_match };

                let at_limit = opts.max_count.is_some_and(|max| match_count >= max);
                if selected && !at_limit {
                    match_count += 1;
                    if opts.quiet {
                        return FileResult {
                            matched: true,
                            error: false,
                        };
                    }
                    if opts.files_with_matches {
                        out.clear();
                        if opts.color {
                            out.extend_from_slice(COLOR_FILE);
                            out.extend_from_slice(label.as_bytes());
                            out.extend_from_slice(COLOR_RESET);
                        } else {
                            out.extend_from_slice(label.as_bytes());
                        }
                        out.push(if opts.null_after_file { 0 } else { b'\n' });
                        put(&out);
                        return FileResult {
                            matched: true,
                            error: false,
                        };
                    }
                    if opts.files_without_match {
                        return FileResult {
                            matched: true,
                            error: false,
                        };
                    }
                    if opts.count_only {
                        continue;
                    }
                    if is_binary_file {
                        warn!("grep", "{label}: binary file matches");
                        return FileResult {
                            matched: true,
                            error: false,
                        };
                    }

                    if opts.only_matching {
                        if opts.invert {
                            continue;
                        }
                        let spans = collect_match_spans(
                            matcher,
                            &line,
                            &hay,
                            opts.word_regexp,
                            opts.line_regexp,
                        );
                        for (s, e) in spans {
                            if e == s {
                                continue;
                            }
                            out.clear();
                            emit_prefix(&mut out, opts, label, line_no, this_off + s as u64, b':');
                            if opts.color {
                                out.extend_from_slice(COLOR_MATCH);
                                out.extend_from_slice(&line[s..e]);
                                out.extend_from_slice(COLOR_RESET);
                            } else {
                                out.extend_from_slice(&line[s..e]);
                            }
                            out.push(b'\n');
                            put(&out);
                            *printed_any_global = true;
                        }
                        continue;
                    }

                    // Emit group separator if non-adjacent to last printed line.
                    let first_to_print = before_buf.front().map_or(line_no, |x| x.0);
                    if has_context && *printed_any_global {
                        let gap = match last_printed_line {
                            Some(prev) => first_to_print > prev + 1,
                            None => true,
                        };
                        if gap {
                            out.clear();
                            if opts.color {
                                out.extend_from_slice(COLOR_SEP);
                                out.extend_from_slice(b"--");
                                out.extend_from_slice(COLOR_RESET);
                                out.push(b'\n');
                            } else {
                                out.extend_from_slice(b"--\n");
                            }
                            put(&out);
                        }
                    }

                    // Emit buffered before-context lines.
                    while let Some((bno, boff, bline)) = before_buf.pop_front() {
                        out.clear();
                        emit_prefix(&mut out, opts, label, bno, boff, b'-');
                        out.extend_from_slice(&bline);
                        out.push(b'\n');
                        put(&out);
                        *printed_any_global = true;
                    }

                    // Emit matching line.
                    out.clear();
                    emit_prefix(&mut out, opts, label, line_no, this_off, b':');
                    if opts.color && !opts.invert {
                        let spans = collect_match_spans(
                            matcher,
                            &line,
                            &hay,
                            opts.word_regexp,
                            opts.line_regexp,
                        );
                        emit_highlighted_line(&mut out, &line, &spans, true);
                    } else {
                        out.extend_from_slice(&line);
                    }
                    out.push(b'\n');
                    put(&out);
                    last_printed_line = Some(line_no);
                    *printed_any_global = true;
                    after_remaining = opts.after;
                } else if after_remaining > 0
                    && !opts.count_only
                    && !opts.files_with_matches
                    && !opts.files_without_match
                    && !opts.only_matching
                    && !opts.quiet
                    && !is_binary_file
                {
                    out.clear();
                    emit_prefix(&mut out, opts, label, line_no, this_off, b'-');
                    out.extend_from_slice(&line);
                    out.push(b'\n');
                    put(&out);
                    last_printed_line = Some(line_no);
                    *printed_any_global = true;
                    after_remaining -= 1;
                } else if opts.before > 0
                    && !opts.count_only
                    && !opts.files_with_matches
                    && !opts.files_without_match
                    && !opts.only_matching
                    && !opts.quiet
                {
                    if before_buf.len() == opts.before {
                        before_buf.pop_front();
                    }
                    before_buf.push_back((line_no, this_off, line.clone()));
                }
            }
            Ok(None) => break,
            Err(e) => {
                if !opts.no_messages {
                    warn!("grep", "{}: {e}", display_name(path));
                }
                had_error = true;
                break;
            }
        }
    }

    if opts.count_only && !opts.quiet {
        out.clear();
        if opts.with_filename {
            if opts.color {
                out.extend_from_slice(COLOR_FILE);
                out.extend_from_slice(label.as_bytes());
                out.extend_from_slice(COLOR_RESET);
            } else {
                out.extend_from_slice(label.as_bytes());
            }
            if opts.null_after_file {
                out.push(0);
            } else if opts.color {
                out.extend_from_slice(COLOR_SEP);
                out.push(b':');
                out.extend_from_slice(COLOR_RESET);
            } else {
                out.push(b':');
            }
        }
        out.extend_from_slice(format!("{match_count}\n").as_bytes());
        put(&out);
    } else if opts.files_without_match && match_count == 0 && !had_error && !opts.quiet {
        out.clear();
        if opts.color {
            out.extend_from_slice(COLOR_FILE);
            out.extend_from_slice(label.as_bytes());
            out.extend_from_slice(COLOR_RESET);
        } else {
            out.extend_from_slice(label.as_bytes());
        }
        out.push(if opts.null_after_file { 0 } else { b'\n' });
        put(&out);
    }

    FileResult {
        matched: match_count > 0,
        error: had_error,
    }
}

fn should_search_file(name: &str, opts: &GrepOpts) -> bool {
    if !opts.includes.is_empty() && !opts.includes.iter().any(|p| p.matches(name)) {
        return false;
    }
    if opts.excludes.iter().any(|p| p.matches(name)) {
        return false;
    }
    true
}

enum WalkItem {
    Visit { path: String, is_cli_arg: bool },
    LeaveDir((u32, u64)),
}

/// Stream recursive directory traversal iteratively with a work stack so `-q` and
/// broken pipes stop immediately, tracking only active ancestor `(dev, ino)` pairs
/// so non-cyclic DAG symlinks are all visited under `-R`.
fn grep_recursive_stream(
    roots: &[String],
    matcher: &GrepMatcher,
    opts: &GrepOpts,
    any_match: &mut bool,
    had_error: &mut bool,
    printed_any_global: &mut bool,
) -> bool {
    let mut stack: Vec<WalkItem> = Vec::with_capacity(roots.len());
    for root in roots.iter().rev() {
        stack.push(WalkItem::Visit {
            path: root.clone(),
            is_cli_arg: true,
        });
    }
    let mut ancestors: BTreeSet<(u32, u64)> = BTreeSet::new();

    while let Some(item) = stack.pop() {
        let (path, is_cli_arg) = match item {
            WalkItem::LeaveDir(key) => {
                ancestors.remove(&key);
                continue;
            }
            WalkItem::Visit { path, is_cli_arg } => (path, is_cli_arg),
        };
        if path == "-" {
            let res = grep_file(&path, matcher, opts, printed_any_global);
            if res.matched {
                *any_match = true;
                if opts.quiet {
                    return true;
                }
            }
            if res.error {
                *had_error = true;
            }
            continue;
        }
        let meta = if opts.deref_recursive || is_cli_arg {
            fs::metadata(&path)
        } else {
            fs::symlink_metadata(&path)
        };
        let meta = match meta {
            Ok(m) => m,
            Err(e) => {
                if !opts.no_messages {
                    warn!("grep", "{path}: {e}");
                }
                *had_error = true;
                continue;
            }
        };
        if meta.is_symlink() && !opts.deref_recursive && !is_cli_arg {
            continue;
        }
        if !meta.is_dir() {
            let base = crate::util::base_name(&path).unwrap_or(&path);
            if is_cli_arg || should_search_file(base, opts) {
                let res = grep_file(&path, matcher, opts, printed_any_global);
                if res.matched {
                    *any_match = true;
                    if opts.quiet {
                        return true;
                    }
                }
                if res.error {
                    *had_error = true;
                }
            }
            continue;
        }
        if !is_cli_arg {
            let base = crate::util::base_name(&path).unwrap_or(&path);
            if opts.exclude_dirs.iter().any(|p| p.matches(base)) {
                continue;
            }
        }
        let key = (meta.dev(), meta.ino());
        if !ancestors.insert(key) {
            continue;
        }
        let mut entries = match list_dir("grep", &path, had_error) {
            Ok(e) => e,
            Err(e) => {
                ancestors.remove(&key);
                if !opts.no_messages {
                    warn!("grep", "{path}: {e}");
                }
                *had_error = true;
                continue;
            }
        };
        entries.sort();
        stack.push(WalkItem::LeaveDir(key));
        for entry in entries.into_iter().rev() {
            stack.push(WalkItem::Visit {
                path: join(&path, &entry),
                is_cli_arg: false,
            });
        }
    }
    false
}

/// The `grep` command: print lines matching patterns.
pub fn grep(args: &[String]) -> i32 {
    let cmd = Command::new("grep")
        .about("Print lines that match patterns")
        .flag(
            'E',
            "extended-regexp",
            "Interpret patterns as extended regular expressions",
        )
        .flag('F', "fixed-strings", "Interpret patterns as fixed strings")
        .flag(
            'G',
            "basic-regexp",
            "Interpret patterns as basic regular expressions",
        )
        .option('e', "regexp", "PATTERN", "Use PATTERN for matching")
        .option('f', "file", "FILE", "Take patterns from FILE, one per line")
        .flag(
            'i',
            "ignore-case",
            "Ignore case distinctions in patterns and data",
        )
        .flag('w', "word-regexp", "Match only whole words")
        .flag('x', "line-regexp", "Match only whole lines")
        .flag('v', "invert-match", "Select non-matching lines")
        .flag(
            'c',
            "count",
            "Print only a count of selected lines per file",
        )
        .flag(
            'l',
            "files-with-matches",
            "Print only names of files with selected lines",
        )
        .flag(
            'L',
            "files-without-match",
            "Print only names of files with no selected lines",
        )
        .flag(
            'o',
            "only-matching",
            "Show only nonempty parts of lines that match",
        )
        .flag('q', "quiet", "Suppress all normal output")
        .flag(None, "silent", "Same as --quiet")
        .flag(
            's',
            "no-messages",
            "Suppress error messages about nonexistent or unreadable files",
        )
        .flag('n', "line-number", "Print line number with output lines")
        .flag(
            'b',
            "byte-offset",
            "Print the byte offset with output lines",
        )
        .flag('H', "with-filename", "Print file name with output lines")
        .flag(
            'h',
            "no-filename",
            "Suppress the file name prefix on output",
        )
        .flag('Z', "null", "Print a NUL byte after the file name")
        .option('m', "max-count", "NUM", "Stop after NUM selected lines")
        .option(
            'A',
            "after-context",
            "NUM",
            "Print NUM lines of trailing context",
        )
        .option(
            'B',
            "before-context",
            "NUM",
            "Print NUM lines of leading context",
        )
        .option('C', "context", "NUM", "Print NUM lines of output context")
        .flag(
            'r',
            "recursive",
            "Read all files under each directory recursively",
        )
        .flag(
            'R',
            "dereference-recursive",
            "Likewise, but follow all symbolic links",
        )
        .flag('a', "text", "Process a binary file as if it were text")
        .flag(
            'I',
            "",
            "Process a binary file as if it did not contain matching data",
        )
        .option(
            None,
            "include",
            "GLOB",
            "Search only files whose base name matches GLOB",
        )
        .option(
            None,
            "exclude",
            "GLOB",
            "Skip files whose base name matches GLOB",
        )
        .option(
            None,
            "exclude-dir",
            "GLOB",
            "Skip directories whose base name matches GLOB",
        )
        .optional_value(
            None,
            "color",
            "WHEN",
            "Use markers to highlight matching strings (never, always, auto)",
        )
        .positional("ARG", "Pattern (unless -e or -f) and files", 0, usize::MAX);
    let m = match options(&cmd, args) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let syntax = match m.last_of(&["basic-regexp", "extended-regexp", "fixed-strings"]) {
        Some("extended-regexp") => Syntax::Extended,
        Some("fixed-strings") => Syntax::Fixed,
        _ => Syntax::Basic,
    };

    let mut patterns: Vec<String> = Vec::new();
    let has_explicit_pat = !m.values("regexp").is_empty() || !m.values("file").is_empty();
    for pat in m.values("regexp") {
        if pat.is_empty() {
            patterns.push(String::new());
        } else {
            for part in pat.split('\n') {
                patterns.push(String::from(part));
            }
        }
    }
    for pfile in m.values("file") {
        let mut reader = match open_buffered(pfile) {
            Ok(r) => r,
            Err(e) => {
                warn!("grep", "{}: {e}", display_name(pfile));
                return 2;
            }
        };
        let mut line = Vec::new();
        loop {
            match next_line(&mut reader, b'\n', &mut line) {
                Ok(Some(_)) => {
                    if line.last() == Some(&b'\r') {
                        // Keep exact bytes unless plain text.
                    }
                    patterns.push(String::from_utf8_lossy(&line).into_owned());
                }
                Ok(None) => break,
                Err(e) => {
                    warn!("grep", "{}: {e}", display_name(pfile));
                    return 2;
                }
            }
        }
    }

    let pos = m.positionals();
    let file_args: &[String] = if has_explicit_pat {
        pos
    } else if let Some((first, rest)) = pos.split_first() {
        if first.is_empty() {
            patterns.push(String::new());
        } else {
            for part in first.split('\n') {
                patterns.push(String::from(part));
            }
        }
        rest
    } else {
        return usage("grep", "missing pattern");
    };

    let matcher = match GrepMatcher::new(
        &patterns,
        syntax,
        m.flag("ignore-case"),
        m.flag("word-regexp"),
    ) {
        Ok(mat) => mat,
        Err(msg) => {
            warn!("grep", "{msg}");
            return 2;
        }
    };

    let parse_ctx = |key: &str| -> Result<Option<usize>, i32> {
        match m.value(key) {
            None => Ok(None),
            Some(s) => s
                .parse::<usize>()
                .map(Some)
                .map_err(|_| usage("grep", format!("invalid context length {}", quote(s)))),
        }
    };
    let c_val = match parse_ctx("context") {
        Ok(v) => v,
        Err(code) => return code,
    };
    let before = match parse_ctx("before-context") {
        Ok(v) => v.or(c_val).unwrap_or(0),
        Err(code) => return code,
    };
    let after = match parse_ctx("after-context") {
        Ok(v) => v.or(c_val).unwrap_or(0),
        Err(code) => return code,
    };
    let max_count = match m.value("max-count") {
        None => None,
        Some(s) => match s.parse::<u64>() {
            Ok(v) => Some(v),
            Err(_) => return usage("grep", format!("invalid max count {}", quote(s))),
        },
    };

    let color = if m.flag("color") {
        match m.value("color") {
            None | Some("") | Some("always") => true,
            Some("never") => false,
            Some("auto") => stdout().is_terminal(),
            Some(other) => {
                return usage(
                    "grep",
                    format!("invalid argument {} for --color", quote(other)),
                );
            }
        }
    } else {
        false
    };

    let binary = if m.flag("text") {
        BinaryMode::Text
    } else if m.flag("I") {
        BinaryMode::WithoutMatch
    } else {
        BinaryMode::Binary
    };

    let recursive = m.flag("recursive") || m.flag("dereference-recursive");
    let deref_recursive = m.flag("dereference-recursive");
    let includes = m
        .values("include")
        .iter()
        .map(|g| GlobPattern::new(g, false))
        .collect();
    let excludes = m
        .values("exclude")
        .iter()
        .map(|g| GlobPattern::new(g, false))
        .collect();
    let exclude_dirs = m
        .values("exclude-dir")
        .iter()
        .map(|g| GlobPattern::new(g, false))
        .collect();

    let raw_targets: Vec<String> = if file_args.is_empty() {
        if recursive {
            vec![String::from(".")]
        } else {
            vec![String::from("-")]
        }
    } else {
        file_args.to_vec()
    };

    let with_filename = match m.last_of(&["with-filename", "no-filename"]) {
        Some("with-filename") => true,
        Some("no-filename") => false,
        _ => raw_targets.len() > 1 || recursive,
    };

    let opts = GrepOpts {
        invert: m.flag("invert-match"),
        word_regexp: m.flag("word-regexp"),
        line_regexp: m.flag("line-regexp"),
        line_number: m.flag("line-number"),
        byte_offset: m.flag("byte-offset"),
        count_only: m.flag("count"),
        files_with_matches: m.flag("files-with-matches"),
        files_without_match: m.flag("files-without-match"),
        only_matching: m.flag("only-matching"),
        quiet: m.flag("quiet") || m.flag("silent"),
        no_messages: m.flag("no-messages"),
        with_filename,
        null_after_file: m.flag("null"),
        max_count,
        before,
        after,
        color,
        binary,
        recursive,
        deref_recursive,
        includes,
        excludes,
        exclude_dirs,
    };

    let mut had_error = false;
    let mut any_match = false;
    let mut printed_any_global = false;
    if opts.recursive {
        if grep_recursive_stream(
            &raw_targets,
            &matcher,
            &opts,
            &mut any_match,
            &mut had_error,
            &mut printed_any_global,
        ) {
            return 0;
        }
    } else {
        for target in &raw_targets {
            if target != "-" && fs::metadata(target).is_ok_and(|meta| meta.is_dir()) {
                if !opts.no_messages {
                    warn!("grep", "{target}: Is a directory");
                }
                had_error = true;
                continue;
            }
            let res = grep_file(target, &matcher, &opts, &mut printed_any_global);
            if res.matched {
                any_match = true;
                if opts.quiet {
                    return 0;
                }
            }
            if res.error {
                had_error = true;
            }
        }
    }

    if had_error {
        2
    } else if any_match {
        0
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_boundary_and_multiple_spans() {
        let m = GrepMatcher::new(&[String::from("cat")], Syntax::Fixed, false, true).unwrap();
        assert!(!line_matches(&m, "concatenate", true, false));
        assert!(line_matches(&m, "the cat sat", true, false));
        assert!(line_matches(&m, "scatter cat!", true, false));

        let line = b"scatter cat and cat.";
        let hay = Hay::new(line);
        let spans = collect_match_spans(&m, line, &hay, true, false);
        assert_eq!(spans, vec![(8, 11), (16, 19)]);
    }

    #[test]
    fn extended_regex_and_highlight() {
        let m =
            GrepMatcher::new(&[String::from("foo|bar")], Syntax::Extended, true, false).unwrap();
        let line = b"xxFOOyyBarzz";
        let hay = Hay::new(line);
        let spans = collect_match_spans(&m, line, &hay, false, false);
        assert_eq!(spans, vec![(2, 5), (7, 10)]);

        let mut out = Vec::new();
        emit_highlighted_line(&mut out, line, &spans, true);
        assert_eq!(out, b"xx\x1b[01;31mFOO\x1b[myy\x1b[01;31mBar\x1b[mzz");
    }
}
