//! `cat`, `head`, `nl`, `rev` and `tac`: stream and line transformations.

use alloc::collections::VecDeque;

use fe_ulib::fs::File;
use fe_ulib::io::{BufReader, SeekFrom};
use fe_ulib::prelude::*;
use fe_util::args::Command;
use fe_util::regex::Regex;

use crate::util::input::{
    BLOCK, Input, blocks, display_name, next_line, open, open_buffered, or_stdin,
};
use crate::util::pattern::{Hay, Syntax, compile};
use crate::util::{options, put, quote, size_arg, usage, warn};

/// Formatting options for `cat`.
#[derive(Clone, Copy, Default)]
struct CatOpts {
    number_all: bool,
    number_nonblank: bool,
    squeeze_blank: bool,
    show_ends: bool,
    show_tabs: bool,
    show_nonprinting: bool,
}

impl CatOpts {
    fn is_plain(self) -> bool {
        !self.number_all
            && !self.number_nonblank
            && !self.squeeze_blank
            && !self.show_ends
            && !self.show_tabs
            && !self.show_nonprinting
    }
}

/// Persistent state across input files for formatted `cat`.
struct CatState {
    line_no: u64,
    at_start: bool,
    prev_blank: bool,
}

impl Default for CatState {
    fn default() -> Self {
        Self {
            line_no: 1,
            at_start: true,
            prev_blank: false,
        }
    }
}

fn push_line_number(out: &mut Vec<u8>, line_no: u64) {
    let s = format!("{line_no:>6}\t");
    out.extend_from_slice(s.as_bytes());
}

fn push_visible(out: &mut Vec<u8>, b: u8, opts: CatOpts) {
    if b == b'\t' {
        if opts.show_tabs {
            out.extend_from_slice(b"^I");
        } else {
            out.push(b'\t');
        }
        return;
    }
    if !opts.show_nonprinting {
        out.push(b);
        return;
    }
    match b {
        0..=31 => {
            out.push(b'^');
            out.push(b + 64);
        }
        32..=126 => out.push(b),
        127 => out.extend_from_slice(b"^?"),
        128..=159 => {
            out.extend_from_slice(b"M-^");
            out.push(b - 128 + 64);
        }
        160..=254 => {
            out.extend_from_slice(b"M-");
            out.push(b - 128);
        }
        255 => out.extend_from_slice(b"M-^?"),
    }
}

fn format_cat_chunk(chunk: &[u8], opts: CatOpts, state: &mut CatState, out: &mut Vec<u8>) {
    out.clear();
    for &b in chunk {
        if b == b'\n' {
            if state.at_start {
                if opts.squeeze_blank && state.prev_blank {
                    continue;
                }
                state.prev_blank = true;
                if opts.number_all && !opts.number_nonblank {
                    push_line_number(out, state.line_no);
                    state.line_no = state.line_no.saturating_add(1);
                }
            } else {
                state.prev_blank = false;
            }
            if opts.show_ends {
                out.push(b'$');
            }
            out.push(b'\n');
            state.at_start = true;
        } else {
            if state.at_start {
                state.prev_blank = false;
                if opts.number_all || opts.number_nonblank {
                    push_line_number(out, state.line_no);
                    state.line_no = state.line_no.saturating_add(1);
                }
                state.at_start = false;
            }
            push_visible(out, b, opts);
        }
    }
}

/// The `cat` command: concatenate files and print on standard output.
pub fn cat(args: &[String]) -> i32 {
    let cmd = Command::new("cat")
        .about("Concatenate files to standard output")
        .flag('A', "show-all", "Equivalent to -vET")
        .flag(
            'b',
            "number-nonblank",
            "Number nonempty output lines, overrides -n",
        )
        .flag('e', "", "Equivalent to -vE")
        .flag('E', "show-ends", "Display $ at end of each line")
        .flag('n', "number", "Number all output lines")
        .flag('s', "squeeze-blank", "Suppress repeated empty output lines")
        .flag('t', "", "Equivalent to -vT")
        .flag('T', "show-tabs", "Display TAB characters as ^I")
        .flag('u', "", "Ignored for compatibility")
        .flag(
            'v',
            "show-nonprinting",
            "Use ^ and M- notation, except for LFD and TAB",
        )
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

    let number_nonblank = m.flag("number-nonblank");
    let opts = CatOpts {
        number_all: m.flag("number") && !number_nonblank,
        number_nonblank,
        squeeze_blank: m.flag("squeeze-blank"),
        show_ends: m.flag("show-ends") || m.flag("e") || m.flag("show-all"),
        show_tabs: m.flag("show-tabs") || m.flag("t") || m.flag("show-all"),
        show_nonprinting: m.flag("show-nonprinting")
            || m.flag("e")
            || m.flag("t")
            || m.flag("show-all"),
    };

    let files = or_stdin(m.positionals());
    let mut state = CatState::default();
    let mut out = Vec::new();
    let mut failed = false;

    for path in &files {
        let mut input = match open(path) {
            Ok(i) => i,
            Err(e) => {
                warn!("cat", "{}: {e}", display_name(path));
                failed = true;
                continue;
            }
        };
        let res = if opts.is_plain() {
            blocks(&mut input, put)
        } else {
            blocks(&mut input, |chunk| {
                format_cat_chunk(chunk, opts, &mut state, &mut out);
                if !out.is_empty() {
                    put(&out);
                }
            })
        };
        if let Err(e) = res {
            warn!("cat", "{}: {e}", display_name(path));
            failed = true;
        }
    }
    i32::from(failed)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum HeadMode {
    FirstLines(u64),
    AllButLastLines(u64),
    FirstBytes(u64),
    AllButLastBytes(u64),
}

fn parse_head_count(text: &str, bytes: bool) -> Option<HeadMode> {
    if text.is_empty() {
        return None;
    }
    let (neg, rest) = if let Some(r) = text.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = text.strip_prefix('+') {
        (false, r)
    } else {
        (false, text)
    };
    let n = size_arg(rest)?;
    Some(match (bytes, neg) {
        (false, false) => HeadMode::FirstLines(n),
        (false, true) => HeadMode::AllButLastLines(n),
        (true, false) => HeadMode::FirstBytes(n),
        (true, true) => HeadMode::AllButLastBytes(n),
    })
}

/// Rewrite legacy `-NUM` arguments for `head` (such as `head -5`).
fn rewrite_head_legacy(args: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len() + 1);
    let mut after_sep = false;
    let mut skip_next = false;
    for arg in args {
        if skip_next {
            skip_next = false;
            out.push(arg.clone());
            continue;
        }
        if after_sep {
            out.push(arg.clone());
            continue;
        }
        if arg == "--" {
            after_sep = true;
            out.push(arg.clone());
            continue;
        }
        if matches!(arg.as_str(), "-n" | "--lines" | "-c" | "--bytes") {
            skip_next = true;
            out.push(arg.clone());
            continue;
        }
        if let Some(rest) = arg.strip_prefix('-')
            && rest.as_bytes().first().is_some_and(u8::is_ascii_digit)
        {
            if let Some(prefix) = rest.strip_suffix('c')
                && size_arg(prefix).is_some()
            {
                out.push(String::from("-c"));
                out.push(String::from(prefix));
                continue;
            }
            if size_arg(rest).is_some() {
                out.push(String::from("-n"));
                out.push(String::from(rest));
                continue;
            }
        }
        out.push(arg.clone());
    }
    out
}

fn head_first_lines(input: Input, count: u64, delim: u8) -> fe_ulib::Result<()> {
    if count == 0 {
        return Ok(());
    }
    let mut reader = BufReader::with_capacity(BLOCK, input);
    let mut buf = Vec::new();
    for _ in 0..count {
        buf.clear();
        let n = reader.read_until(delim, &mut buf)?;
        if n == 0 {
            break;
        }
        put(&buf);
    }
    Ok(())
}

fn head_all_but_last_lines(input: Input, omit: u64, delim: u8) -> fe_ulib::Result<()> {
    if omit == 0 {
        let mut inp = input;
        return blocks(&mut inp, put);
    }
    let limit = usize::try_from(omit).unwrap_or(usize::MAX);
    let mut reader = BufReader::with_capacity(BLOCK, input);
    let mut queue: VecDeque<Vec<u8>> = VecDeque::new();
    loop {
        let mut buf = Vec::new();
        let n = reader.read_until(delim, &mut buf)?;
        if n == 0 {
            break;
        }
        queue.push_back(buf);
        if queue.len() > limit
            && let Some(front) = queue.pop_front()
        {
            put(&front);
        }
    }
    Ok(())
}

fn head_first_bytes(mut input: Input, mut remaining: u64) -> fe_ulib::Result<()> {
    if remaining == 0 {
        return Ok(());
    }
    let mut buf = vec![0u8; BLOCK];
    while remaining > 0 {
        let want = usize::try_from(remaining.min(buf.len() as u64)).unwrap_or(buf.len());
        let n = input.read(&mut buf[..want])?;
        if n == 0 {
            break;
        }
        put(&buf[..n]);
        remaining -= n as u64;
    }
    Ok(())
}

fn head_all_but_last_bytes(mut input: Input, omit: u64) -> fe_ulib::Result<()> {
    if omit == 0 {
        return blocks(&mut input, put);
    }
    if let Input::File(ref f) = input
        && let Ok(meta) = f.metadata()
        && meta.is_file()
        && meta.len() > 0
    {
        let keep = meta.len().saturating_sub(omit);
        return head_first_bytes(input, keep);
    }
    let limit = usize::try_from(omit).unwrap_or(usize::MAX);
    let mut queue: VecDeque<u8> = VecDeque::new();
    let mut out = Vec::new();
    blocks(&mut input, |chunk| {
        out.clear();
        for &b in chunk {
            queue.push_back(b);
            if queue.len() > limit
                && let Some(front) = queue.pop_front()
            {
                out.push(front);
            }
        }
        if !out.is_empty() {
            put(&out);
        }
    })
}

/// The `head` command: output the first part of files.
pub fn head(args: &[String]) -> i32 {
    let rewritten = rewrite_head_legacy(args);
    let cmd = Command::new("head")
        .about("Output the first part of files")
        .option(
            'c',
            "bytes",
            "NUM",
            "Print the first NUM bytes of each file",
        )
        .option(
            'n',
            "lines",
            "NUM",
            "Print the first NUM lines instead of the first 10",
        )
        .flag('q', "quiet", "Never print headers giving file names")
        .flag(None, "silent", "Same as --quiet")
        .flag('v', "verbose", "Always print headers giving file names")
        .flag('z', "zero-terminated", "Line delimiter is NUL, not newline")
        .positional(
            "FILE",
            "Input files, or - for standard input",
            0,
            usize::MAX,
        );
    let m = match options(&cmd, &rewritten) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let mode = match m.last_of(&["lines", "bytes"]) {
        Some("bytes") => {
            let raw = m.value("bytes").unwrap_or("");
            match parse_head_count(raw, true) {
                Some(mode) => mode,
                None => return usage("head", format!("invalid number of bytes: {}", quote(raw))),
            }
        }
        Some("lines") => {
            let raw = m.value("lines").unwrap_or("");
            match parse_head_count(raw, false) {
                Some(mode) => mode,
                None => return usage("head", format!("invalid number of lines: {}", quote(raw))),
            }
        }
        _ => HeadMode::FirstLines(10),
    };

    let delim = if m.flag("zero-terminated") {
        b'\0'
    } else {
        b'\n'
    };
    let files = or_stdin(m.positionals());
    let show_headers = match m.last_of(&["quiet", "silent", "verbose"]) {
        Some("verbose") => true,
        Some("quiet" | "silent") => false,
        _ => files.len() > 1,
    };

    let mut failed = false;
    let mut printed_any = false;
    for path in &files {
        let input = match open(path) {
            Ok(i) => i,
            Err(e) => {
                warn!(
                    "head",
                    "cannot open {} for reading: {e}",
                    quote(display_name(path))
                );
                failed = true;
                continue;
            }
        };
        if show_headers {
            if printed_any {
                put(b"\n");
            }
            let header = format!("==> {} <==\n", display_name(path));
            put(header.as_bytes());
        }
        printed_any = true;
        let res = match mode {
            HeadMode::FirstLines(n) => head_first_lines(input, n, delim),
            HeadMode::AllButLastLines(n) => head_all_but_last_lines(input, n, delim),
            HeadMode::FirstBytes(n) => head_first_bytes(input, n),
            HeadMode::AllButLastBytes(n) => head_all_but_last_bytes(input, n),
        };
        if let Err(e) = res {
            warn!("head", "error reading {}: {e}", quote(display_name(path)));
            failed = true;
        }
    }
    i32::from(failed)
}

enum NlStyle {
    All,
    NonEmpty,
    None,
    Regex(Box<Regex>),
}

impl NlStyle {
    fn parse(spec: &str) -> Result<Self, String> {
        match spec {
            "a" => Ok(Self::All),
            "t" => Ok(Self::NonEmpty),
            "n" => Ok(Self::None),
            _ => {
                if let Some(pat) = spec.strip_prefix('p') {
                    let re = compile(pat, Syntax::Basic, false, false)?;
                    Ok(Self::Regex(Box::new(re)))
                } else {
                    Err(format!("invalid body numbering style: {}", quote(spec)))
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
enum NlFormat {
    Left,
    Right,
    RightZero,
}

impl NlFormat {
    fn parse(spec: &str) -> Option<Self> {
        match spec {
            "ln" => Some(Self::Left),
            "rn" => Some(Self::Right),
            "rz" => Some(Self::RightZero),
            _ => None,
        }
    }

    fn write_with(self, n: i64, width: usize, mut emit: impl FnMut(&[u8])) {
        match self {
            Self::Left => {
                let digits = format!("{n}");
                emit(digits.as_bytes());
                emit_repeat(b' ', width.saturating_sub(digits.len()), emit);
            }
            Self::Right => {
                let digits = format!("{n}");
                emit_repeat(b' ', width.saturating_sub(digits.len()), &mut emit);
                emit(digits.as_bytes());
            }
            Self::RightZero => {
                if n < 0 {
                    let abs = format!("{}", n.unsigned_abs());
                    emit(b"-");
                    emit_repeat(
                        b'0',
                        width.saturating_sub(1).saturating_sub(abs.len()),
                        &mut emit,
                    );
                    emit(abs.as_bytes());
                } else {
                    let digits = format!("{n}");
                    emit_repeat(b'0', width.saturating_sub(digits.len()), &mut emit);
                    emit(digits.as_bytes());
                }
            }
        }
    }

    #[cfg(test)]
    fn format(self, n: i64, width: usize) -> String {
        let mut out = Vec::new();
        self.write_with(n, width, |chunk| out.extend_from_slice(chunk));
        String::from_utf8(out).unwrap()
    }
}

fn emit_repeat(byte: u8, mut count: usize, mut emit: impl FnMut(&[u8])) {
    const CHUNK: usize = 4096;
    if count == 0 {
        return;
    }
    let buf = [byte; CHUNK];
    while count > 0 {
        let step = count.min(CHUNK);
        emit(&buf[..step]);
        count -= step;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NlSection {
    Header,
    Body,
    Footer,
}

/// The `nl` command: number lines of files.
pub fn nl(args: &[String]) -> i32 {
    let cmd = Command::new("nl")
        .about("Write each file to standard output, with line numbers added")
        .option(
            'b',
            "body-numbering",
            "STYLE",
            "Use STYLE for numbering body lines (a, t, n, pBRE)",
        )
        .option(
            'f',
            "footer-numbering",
            "STYLE",
            "Use STYLE for numbering footer lines (a, t, n, pBRE)",
        )
        .option(
            'h',
            "header-numbering",
            "STYLE",
            "Use STYLE for numbering header lines (a, t, n, pBRE)",
        )
        .option(
            'i',
            "line-increment",
            "NUMBER",
            "Line number increment at each line",
        )
        .option(
            'l',
            "join-blank-lines",
            "NUMBER",
            "Group of NUMBER empty lines counted as one",
        )
        .option(
            'n',
            "number-format",
            "FORMAT",
            "Insert line numbers according to FORMAT (ln, rn, rz)",
        )
        .flag(
            'p',
            "no-renumber",
            "Do not reset line numbers for each section",
        )
        .option(
            's',
            "number-separator",
            "STRING",
            "Add STRING after line number",
        )
        .option(
            'v',
            "starting-line-number",
            "NUMBER",
            "First line number for each section",
        )
        .option(
            'w',
            "number-width",
            "NUMBER",
            "Use NUMBER columns for line numbers",
        )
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

    let body_style = match NlStyle::parse(m.value("body-numbering").unwrap_or("t")) {
        Ok(s) => s,
        Err(msg) => return usage("nl", msg),
    };
    let header_style = match NlStyle::parse(m.value("header-numbering").unwrap_or("n")) {
        Ok(s) => s,
        Err(msg) => return usage("nl", msg),
    };
    let footer_style = match NlStyle::parse(m.value("footer-numbering").unwrap_or("n")) {
        Ok(s) => s,
        Err(msg) => return usage("nl", msg),
    };
    let num_fmt = match NlFormat::parse(m.value("number-format").unwrap_or("rn")) {
        Some(f) => f,
        None => {
            return usage(
                "nl",
                format!(
                    "invalid line numbering format: {}",
                    quote(m.value("number-format").unwrap_or(""))
                ),
            );
        }
    };
    let width: usize = match m.value("number-width").unwrap_or("6").parse() {
        Ok(w) if w >= 1 => w,
        _ => {
            return usage(
                "nl",
                format!(
                    "invalid line number field width: {}",
                    quote(m.value("number-width").unwrap_or(""))
                ),
            );
        }
    };
    let start: i64 = match m.value("starting-line-number").unwrap_or("1").parse() {
        Ok(v) => v,
        Err(_) => {
            return usage(
                "nl",
                format!(
                    "invalid starting line number: {}",
                    quote(m.value("starting-line-number").unwrap_or(""))
                ),
            );
        }
    };
    let incr: i64 = match m.value("line-increment").unwrap_or("1").parse() {
        Ok(v) => v,
        Err(_) => {
            return usage(
                "nl",
                format!(
                    "invalid line number increment: {}",
                    quote(m.value("line-increment").unwrap_or(""))
                ),
            );
        }
    };
    let join_blank: u64 = match m.value("join-blank-lines").unwrap_or("1").parse() {
        Ok(v) if v >= 1 => v,
        _ => {
            return usage(
                "nl",
                format!(
                    "invalid line number of blank lines: {}",
                    quote(m.value("join-blank-lines").unwrap_or(""))
                ),
            );
        }
    };
    let sep = m.value("number-separator").unwrap_or("\t");
    let no_renumber = m.flag("no-renumber");
    let blank_pad_len = width.saturating_add(sep.len());

    let files = or_stdin(m.positionals());
    let mut section = NlSection::Body;
    let mut line_no = start;
    let mut blank_run: u64 = 0;
    let mut line = Vec::new();
    let mut failed = false;

    for path in &files {
        let mut reader = match open_buffered(path) {
            Ok(r) => r,
            Err(e) => {
                warn!("nl", "{}: {e}", display_name(path));
                failed = true;
                continue;
            }
        };
        loop {
            match next_line(&mut reader, b'\n', &mut line) {
                Ok(Some(ended)) => {
                    let next_section = if line == b"\\:\\:\\:" {
                        Some(NlSection::Header)
                    } else if line == b"\\:\\:" {
                        Some(NlSection::Body)
                    } else if line == b"\\:" {
                        Some(NlSection::Footer)
                    } else {
                        None
                    };
                    if let Some(sec) = next_section {
                        section = sec;
                        if !no_renumber {
                            line_no = start;
                        }
                        blank_run = 0;
                        put(b"\n");
                        continue;
                    }
                    let style = match section {
                        NlSection::Header => &header_style,
                        NlSection::Body => &body_style,
                        NlSection::Footer => &footer_style,
                    };
                    let should_number = match style {
                        NlStyle::None => false,
                        NlStyle::NonEmpty => !line.is_empty(),
                        NlStyle::All => {
                            if line.is_empty() {
                                blank_run += 1;
                                if blank_run >= join_blank {
                                    blank_run = 0;
                                    true
                                } else {
                                    false
                                }
                            } else {
                                blank_run = 0;
                                true
                            }
                        }
                        NlStyle::Regex(re) => {
                            let hay = Hay::new(&line);
                            re.is_match(hay.text())
                        }
                    };
                    if should_number {
                        num_fmt.write_with(line_no, width, put);
                        put(sep.as_bytes());
                        line_no = line_no.wrapping_add(incr);
                    } else {
                        emit_repeat(b' ', blank_pad_len, put);
                    }
                    let _ = ended;
                    put(&line);
                    put(b"\n");
                }
                Ok(None) => break,
                Err(e) => {
                    warn!("nl", "{}: {e}", display_name(path));
                    failed = true;
                    break;
                }
            }
        }
    }
    i32::from(failed)
}

/// Reverse the characters of a byte slice while preserving invalid UTF-8 bytes.
fn reverse_line_bytes(line: &[u8], out: &mut Vec<u8>) {
    out.clear();
    if let Ok(text) = core::str::from_utf8(line) {
        let mut buf = [0u8; 4];
        for c in text.chars().rev() {
            out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
        }
        return;
    }
    let mut units: Vec<(usize, usize)> = Vec::new();
    let mut offset = 0usize;
    for chunk in line.utf8_chunks() {
        for c in chunk.valid().chars() {
            let len = c.len_utf8();
            units.push((offset, offset + len));
            offset += len;
        }
        for _ in chunk.invalid() {
            units.push((offset, offset + 1));
            offset += 1;
        }
    }
    for (s, e) in units.into_iter().rev() {
        out.extend_from_slice(&line[s..e]);
    }
}

/// The `rev` command: reverse lines characterwise.
pub fn rev(args: &[String]) -> i32 {
    let cmd = Command::new("rev")
        .about("Reverse lines characterwise")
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

    let files = or_stdin(m.positionals());
    let mut line = Vec::new();
    let mut out = Vec::new();
    let mut failed = false;

    for path in &files {
        let mut reader = match open_buffered(path) {
            Ok(r) => r,
            Err(e) => {
                warn!("rev", "{}: {e}", display_name(path));
                failed = true;
                continue;
            }
        };
        loop {
            match next_line(&mut reader, b'\n', &mut line) {
                Ok(Some(ended)) => {
                    reverse_line_bytes(&line, &mut out);
                    if ended {
                        out.push(b'\n');
                    }
                    put(&out);
                }
                Ok(None) => break,
                Err(e) => {
                    warn!("rev", "{}: {e}", display_name(path));
                    failed = true;
                    break;
                }
            }
        }
    }
    i32::from(failed)
}

fn find_last_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    if needle.len() == 1 {
        let target = needle[0];
        return haystack.iter().rposition(|&b| b == target);
    }
    haystack.windows(needle.len()).rposition(|w| w == needle)
}

/// Emit a byte slice in reverse record order for a fixed separator.
fn tac_slice_fixed(data: &[u8], sep: &[u8], before: bool, mut emit: impl FnMut(&[u8])) {
    if data.is_empty() {
        return;
    }
    if before {
        let mut end = data.len();
        while end > 0 {
            match find_last_subslice(&data[..end], sep) {
                Some(pos) => {
                    emit(&data[pos..end]);
                    end = pos;
                }
                None => {
                    emit(&data[..end]);
                    break;
                }
            }
        }
    } else {
        let mut end = data.len();
        while end > 0 {
            let search_end = if end >= sep.len() && &data[end - sep.len()..end] == sep {
                end - sep.len()
            } else {
                end
            };
            match find_last_subslice(&data[..search_end], sep) {
                Some(pos) => {
                    let start = pos + sep.len();
                    emit(&data[start..end]);
                    end = start;
                }
                None => {
                    emit(&data[..end]);
                    break;
                }
            }
        }
    }
}

fn find_first_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    if needle.len() == 1 {
        let target = needle[0];
        return haystack.iter().position(|&b| b == target);
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn emit_reversed(slice: &[u8], scratch: &mut Vec<u8>) {
    for chunk in slice.rchunks(BLOCK) {
        scratch.clear();
        scratch.extend(chunk.iter().rev().copied());
        put(scratch);
    }
}

/// Stream a seekable regular file backwards in blocks for `tac` with a fixed separator.
/// Accumulates unprocessed bytes in reversed order inside one growing buffer so long
/// lines without separators remain O(N) instead of copying `carry` quadratically.
fn tac_file_backwards(
    file: &mut File,
    total: u64,
    sep: &[u8],
    before: bool,
) -> fe_ulib::Result<()> {
    if total == 0 {
        return Ok(());
    }
    let m = sep.len();
    let rev_sep: Vec<u8> = sep.iter().rev().copied().collect();
    let mut pos = total;
    let mut rev_buf: Vec<u8> = Vec::new();
    let mut scanned: usize = 0;
    let mut buf = vec![0u8; BLOCK];
    let mut scratch = Vec::with_capacity(BLOCK);

    while pos > 0 {
        let read_len = usize::try_from(pos.min(BLOCK as u64)).unwrap_or(BLOCK);
        pos -= read_len as u64;
        file.seek(SeekFrom::Start(pos))?;
        let mut got = 0;
        while got < read_len {
            let n = file.read(&mut buf[got..read_len])?;
            if n == 0 {
                break;
            }
            got += n;
        }
        buf[..got].reverse();
        rev_buf.extend_from_slice(&buf[..got]);

        let mut consumed = 0usize;
        if before {
            loop {
                let search_from = consumed.max(scanned);
                if search_from + m > rev_buf.len() {
                    scanned = rev_buf.len().saturating_sub(m - 1).max(consumed);
                    break;
                }
                if let Some(rel) = find_first_subslice(&rev_buf[search_from..], &rev_sep) {
                    let cut = search_from + rel + m;
                    emit_reversed(&rev_buf[consumed..cut], &mut scratch);
                    consumed = cut;
                    scanned = cut;
                } else {
                    scanned = rev_buf.len().saturating_sub(m - 1).max(consumed);
                    break;
                }
            }
        } else {
            loop {
                if rev_buf.len() - consumed < m {
                    break;
                }
                let after_trailing = if &rev_buf[consumed..consumed + m] == rev_sep.as_slice() {
                    consumed + m
                } else {
                    consumed
                };
                let search_from = after_trailing.max(scanned);
                if search_from + m > rev_buf.len() {
                    scanned = rev_buf.len().saturating_sub(m - 1).max(after_trailing);
                    break;
                }
                if let Some(rel) = find_first_subslice(&rev_buf[search_from..], &rev_sep) {
                    let cut = search_from + rel;
                    emit_reversed(&rev_buf[consumed..cut], &mut scratch);
                    consumed = cut;
                    scanned = cut;
                } else {
                    scanned = rev_buf.len().saturating_sub(m - 1).max(after_trailing);
                    break;
                }
            }
        }

        if consumed > 0 {
            rev_buf.drain(..consumed);
            scanned = scanned.saturating_sub(consumed);
        }
    }

    if !rev_buf.is_empty() {
        emit_reversed(&rev_buf, &mut scratch);
    }
    Ok(())
}

fn tac_slice_regex(data: &[u8], re: &Regex, before: bool, mut emit: impl FnMut(&[u8])) {
    if data.is_empty() {
        return;
    }
    let hay = Hay::new(data);
    let text = hay.text();
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut at = 0usize;
    while at <= text.len() {
        let Some(m) = re.find_at(text, at) else {
            break;
        };
        let bs = hay.to_bytes(m.start());
        let be = hay.to_bytes(m.end());
        spans.push((bs, be));
        if m.end() > m.start() {
            at = m.end();
        } else if let Some(ch) = text[m.end()..].chars().next() {
            at = m.end() + ch.len_utf8();
        } else {
            break;
        }
    }
    if spans.is_empty() {
        emit(data);
        return;
    }
    let mut records: Vec<(usize, usize)> = Vec::new();
    if before {
        let mut start = 0usize;
        for &(ms, _) in &spans {
            if ms > start {
                records.push((start, ms));
            }
            start = ms;
        }
        if start < data.len() {
            records.push((start, data.len()));
        }
    } else {
        let mut start = 0usize;
        for &(_, me) in &spans {
            records.push((start, me));
            start = me;
        }
        if start < data.len() {
            records.push((start, data.len()));
        }
    }
    for (s, e) in records.into_iter().rev() {
        emit(&data[s..e]);
    }
}

/// The `tac` command: concatenate and print files in reverse.
pub fn tac(args: &[String]) -> i32 {
    let cmd = Command::new("tac")
        .about("Write each file to standard output, last line first")
        .flag(
            'b',
            "before",
            "Attach the separator before instead of after",
        )
        .flag(
            'r',
            "regex",
            "Interpret the separator as a regular expression",
        )
        .option(
            's',
            "separator",
            "STRING",
            "Use STRING as the separator instead of newline",
        )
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

    let before = m.flag("before");
    let use_regex = m.flag("regex");
    let sep_str = m.value("separator").unwrap_or("\n");
    let sep_bytes: &[u8] = if sep_str.is_empty() {
        b"\0"
    } else {
        sep_str.as_bytes()
    };
    let regex = if use_regex {
        match compile(sep_str, Syntax::Basic, false, false) {
            Ok(re) => Some(re),
            Err(msg) => return usage("tac", format!("invalid regex: {msg}")),
        }
    } else {
        None
    };

    let files = or_stdin(m.positionals());
    let mut failed = false;

    for path in &files {
        let mut input = match open(path) {
            Ok(i) => i,
            Err(e) => {
                warn!(
                    "tac",
                    "failed to open {} for reading: {e}",
                    quote(display_name(path))
                );
                failed = true;
                continue;
            }
        };
        if regex.is_none()
            && let Input::File(ref mut f) = input
            && f.metadata()
                .is_ok_and(|meta| meta.is_file() && meta.len() > 0)
            && let Ok(total) = f.seek(SeekFrom::End(0))
        {
            if let Err(e) = tac_file_backwards(f, total, sep_bytes, before) {
                warn!("tac", "{}: {e}", display_name(path));
                failed = true;
            }
            continue;
        }
        let mut data = Vec::new();
        if let Err(e) = input.read_to_end(&mut data) {
            warn!("tac", "{}: {e}", display_name(path));
            failed = true;
            continue;
        }
        if let Some(ref re) = regex {
            tac_slice_regex(&data, re, before, put);
        } else {
            tac_slice_fixed(&data, sep_bytes, before, put);
        }
    }
    i32::from(failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cat_formats_numbers_squeeze_and_visible() {
        let opts = CatOpts {
            number_all: true,
            squeeze_blank: true,
            show_ends: true,
            show_tabs: true,
            show_nonprinting: true,
            ..CatOpts::default()
        };
        let mut state = CatState::default();
        let mut out = Vec::new();
        format_cat_chunk(b"a\tb\x01\x7f\x80\xff\n\n\nc", opts, &mut state, &mut out);
        assert_eq!(out, b"     1\ta^Ib^A^?M-^@M-^?$\n     2\t$\n     3\tc");
    }

    #[test]
    fn head_count_parsing_handles_sign_and_suffixes() {
        assert_eq!(
            parse_head_count("10", false),
            Some(HeadMode::FirstLines(10))
        );
        assert_eq!(
            parse_head_count("-3", false),
            Some(HeadMode::AllButLastLines(3))
        );
        assert_eq!(parse_head_count("+5", true), Some(HeadMode::FirstBytes(5)));
        assert_eq!(
            parse_head_count("2K", true),
            Some(HeadMode::FirstBytes(2048))
        );
        assert_eq!(
            parse_head_count("-1KB", true),
            Some(HeadMode::AllButLastBytes(1000))
        );
        assert_eq!(parse_head_count("", false), None);
    }

    #[test]
    fn rev_preserves_utf8_and_invalid_bytes() {
        let mut out = Vec::new();
        reverse_line_bytes("héllo 世界".as_bytes(), &mut out);
        assert_eq!(out, "界世 olléh".as_bytes());
        reverse_line_bytes(b"a\xffb\xfe", &mut out);
        assert_eq!(out, b"\xfeb\xffa");
    }

    #[test]
    fn tac_reverses_after_and_before_separators() {
        let mut out = Vec::new();
        tac_slice_fixed(b"a\nb\nc\n", b"\n", false, |s| out.extend_from_slice(s));
        assert_eq!(out, b"c\nb\na\n");

        out.clear();
        tac_slice_fixed(b"a\nb\nc", b"\n", false, |s| out.extend_from_slice(s));
        assert_eq!(out, b"cb\na\n");

        out.clear();
        tac_slice_fixed(b",a,b,c", b",", true, |s| out.extend_from_slice(s));
        assert_eq!(out, b",c,b,a");
    }

    #[test]
    fn nl_format_alignment() {
        assert_eq!(NlFormat::Right.format(42, 6), "    42");
        assert_eq!(NlFormat::Left.format(42, 6), "42    ");
        assert_eq!(NlFormat::RightZero.format(42, 6), "000042");
        assert_eq!(NlFormat::RightZero.format(-7, 4), "-007");
    }
}
