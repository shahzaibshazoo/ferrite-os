//! `xargs`: build and execute command lines from standard input.

use fe_ulib::io::{BufReader, stdin};
use fe_ulib::prelude::*;
use fe_ulib::process::{self, Command as ProcCommand};
use fe_ulib::{Errno, thread};
use fe_util::args::Command;

use crate::util::input::{self, BLOCK};
use crate::util::{options, quote, usage, warn};

/// Default command-line byte budget for batching arguments.
const DEFAULT_MAX_CHARS: usize = 128 * 1024;

#[derive(Clone, Copy)]
enum DelimMode {
    Whitespace,
    Byte(u8),
    LineReplace,
}

fn parse_delimiter(s: &str) -> Option<u8> {
    if let Some(rest) = s.strip_prefix('\\') {
        return match rest {
            "n" => Some(b'\n'),
            "t" => Some(b'\t'),
            "r" => Some(b'\r'),
            "0" => Some(0),
            "\\" => Some(b'\\'),
            "a" => Some(7),
            "b" => Some(8),
            "f" => Some(12),
            "v" => Some(11),
            _ => {
                if let Some(hex) = rest.strip_prefix('x') {
                    u8::from_str_radix(hex, 16).ok()
                } else if !rest.is_empty() && rest.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
                    u8::from_str_radix(rest, 8).ok()
                } else {
                    None
                }
            }
        };
    }
    let bytes = s.as_bytes();
    (bytes.len() == 1).then_some(bytes[0])
}

enum TokenError {
    Io(Errno),
    Syntax(String),
}

struct WhitespaceStream<R: Read> {
    reader: R,
    buf: Vec<u8>,
    pos: usize,
    len: usize,
    line_no: usize,
    eof: bool,
}

impl<R: Read> WhitespaceStream<R> {
    fn new(reader: R) -> Self {
        Self {
            reader,
            buf: vec![0u8; BLOCK],
            pos: 0,
            len: 0,
            line_no: 0,
            eof: false,
        }
    }

    fn next_byte(&mut self) -> Result<Option<u8>, Errno> {
        if self.pos >= self.len {
            if self.eof {
                return Ok(None);
            }
            loop {
                match self.reader.read(&mut self.buf) {
                    Ok(0) => {
                        self.eof = true;
                        return Ok(None);
                    }
                    Ok(n) => {
                        self.pos = 0;
                        self.len = n;
                        break;
                    }
                    Err(Errno::EINTR) => continue,
                    Err(e) => return Err(e),
                }
            }
        }
        let b = self.buf[self.pos];
        self.pos += 1;
        Ok(Some(b))
    }

    /// Stream the next whitespace-delimited token with POSIX/GNU xargs quoting rules.
    fn next_token(&mut self, eof_str: Option<&str>) -> Result<Option<(String, usize)>, TokenError> {
        // Skip leading whitespace.
        let mut first = loop {
            match self.next_byte().map_err(TokenError::Io)? {
                None => return Ok(None),
                Some(b) if matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c) => {
                    if b == b'\n' {
                        self.line_no += 1;
                    }
                }
                Some(b) => break b,
            }
        };

        let item_line = self.line_no;
        let mut item = Vec::new();
        loop {
            match first {
                b'\'' => loop {
                    match self.next_byte().map_err(TokenError::Io)? {
                        Some(b'\'') => break,
                        Some(b'\n') | None => {
                            return Err(TokenError::Syntax(String::from("unmatched single quote")));
                        }
                        Some(c) => item.push(c),
                    }
                },
                b'"' => loop {
                    match self.next_byte().map_err(TokenError::Io)? {
                        Some(b'"') => break,
                        Some(b'\n') | None => {
                            return Err(TokenError::Syntax(String::from("unmatched double quote")));
                        }
                        Some(c) => item.push(c),
                    }
                },
                b'\\' => {
                    if let Some(c) = self.next_byte().map_err(TokenError::Io)? {
                        if c == b'\n' {
                            self.line_no += 1;
                        }
                        item.push(c);
                    }
                }
                other => item.push(other),
            }

            match self.next_byte().map_err(TokenError::Io)? {
                None => break,
                Some(b) if matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c) => {
                    if b == b'\n' {
                        self.line_no += 1;
                    }
                    break;
                }
                Some(b) => first = b,
            }
        }

        let text = String::from_utf8_lossy(&item).into_owned();
        if eof_str == Some(text.as_str()) {
            self.eof = true;
            return Ok(None);
        }
        Ok(Some((text, item_line)))
    }
}

#[cfg(test)]
struct SliceReader<'a>(&'a [u8]);

#[cfg(test)]
impl Read for SliceReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> fe_ulib::io::Result<usize> {
        let n = self.0.len().min(buf.len());
        buf[..n].copy_from_slice(&self.0[..n]);
        self.0 = &self.0[n..];
        Ok(n)
    }
}

/// Tokenize whitespace-delimited items with POSIX/GNU xargs quoting rules.
#[cfg(test)]
fn parse_whitespace_items(
    data: &[u8],
    eof_str: Option<&str>,
) -> Result<Vec<(String, usize)>, String> {
    let mut stream = WhitespaceStream::new(SliceReader(data));
    let mut items = Vec::new();
    while let Some(tok) = stream.next_token(eof_str).map_err(|e| match e {
        TokenError::Syntax(m) => m,
        TokenError::Io(err) => format!("{err}"),
    })? {
        items.push(tok);
    }
    Ok(items)
}

/// Tokenize one line in `-I` mode (skipping leading blanks, handling quotes/escapes).
fn parse_replace_line(raw: &[u8]) -> Result<Option<String>, String> {
    let mut i = 0;
    while i < raw.len() && matches!(raw[i], b' ' | b'\t') {
        i += 1;
    }
    if i >= raw.len() {
        return Ok(None);
    }
    let mut out = Vec::with_capacity(raw.len() - i);
    while i < raw.len() {
        match raw[i] {
            b'\'' => {
                i += 1;
                let mut closed = false;
                while i < raw.len() {
                    if raw[i] == b'\'' {
                        i += 1;
                        closed = true;
                        break;
                    }
                    out.push(raw[i]);
                    i += 1;
                }
                if !closed {
                    return Err(String::from("unmatched single quote"));
                }
            }
            b'"' => {
                i += 1;
                let mut closed = false;
                while i < raw.len() {
                    if raw[i] == b'"' {
                        i += 1;
                        closed = true;
                        break;
                    }
                    out.push(raw[i]);
                    i += 1;
                }
                if !closed {
                    return Err(String::from("unmatched double quote"));
                }
            }
            b'\\' => {
                i += 1;
                if i < raw.len() {
                    out.push(raw[i]);
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    Ok(Some(String::from_utf8_lossy(&out).into_owned()))
}

struct Runner {
    max_procs: usize,
    verbose: bool,
    active: Vec<u32>,
    exit_code: i32,
    stop: bool,
}

impl Runner {
    fn new(max_procs: usize, verbose: bool) -> Runner {
        Runner {
            max_procs: max_procs.max(1),
            verbose,
            active: Vec::new(),
            exit_code: 0,
            stop: false,
        }
    }

    fn record_status(&mut self, status: process::ExitStatus) {
        if let Some(sig) = status.signal() {
            warn!("xargs", "command terminated by signal {sig}");
            self.exit_code = 125;
            self.stop = true;
        } else if let Some(code) = status.code() {
            if code == 255 {
                warn!("xargs", "command exited with status 255; aborting");
                self.exit_code = 124;
                self.stop = true;
            } else if code != 0 && self.exit_code == 0 {
                self.exit_code = 123;
            }
        }
    }

    fn reap_one(&mut self) {
        while !self.active.is_empty() {
            match process::wait_any(0) {
                Ok(Some((pid, status))) => {
                    if let Some(pos) = self.active.iter().position(|&p| p == pid) {
                        self.active.swap_remove(pos);
                        self.record_status(status);
                        return;
                    }
                }
                Ok(None) | Err(Errno::EINTR) => {}
                Err(_) => {
                    self.active.clear();
                    return;
                }
            }
        }
    }

    fn wait_all(&mut self) {
        while !self.active.is_empty() {
            self.reap_one();
        }
    }

    fn run_batch(&mut self, program: &str, args: &[String]) {
        if self.stop {
            return;
        }
        while self.active.len() >= self.max_procs {
            self.reap_one();
            if self.stop {
                return;
            }
        }
        if self.verbose {
            eprint!("{program}");
            for a in args {
                eprint!(" {a}");
            }
            eprintln!();
        }
        let mut cmd = ProcCommand::new(program);
        cmd.args(args);
        // Children should not steal remaining xargs input from stdin.
        cmd.stdin(process::Stdio::Null);
        match cmd.spawn() {
            Ok(mut child) => {
                if self.max_procs == 1 {
                    if let Ok(status) = child.wait() {
                        self.record_status(status);
                    }
                } else {
                    self.active.push(child.id());
                }
            }
            Err(e) => {
                warn!("xargs", "{program}: {e}");
                self.exit_code = if e == Errno::ENOENT { 127 } else { 126 };
                self.stop = true;
            }
        }
    }
}

/// The `xargs` command.
pub fn xargs(args: &[String]) -> i32 {
    let command = Command::new("xargs")
        .about("Build and execute command lines from standard input.")
        .trailing()
        .flag(
            '0',
            "null",
            "Items are separated by a NUL byte, not whitespace",
        )
        .option(
            'd',
            "delimiter",
            "DELIM",
            "Input items are separated by DELIM",
        )
        .option(
            'n',
            "max-args",
            "MAX-ARGS",
            "Use at most MAX-ARGS arguments per command line",
        )
        .option(
            'L',
            "max-lines",
            "MAX-LINES",
            "Use at most MAX-LINES nonblank input lines per command line",
        )
        .option(
            'I',
            "replace",
            "REPLACE-STR",
            "Replace occurrences of REPLACE-STR in initial arguments with input items",
        )
        .option(
            'P',
            "max-procs",
            "MAX-PROCS",
            "Run at most MAX-PROCS processes at a time (0 for parallel)",
        )
        .option(
            's',
            "max-chars",
            "MAX-CHARS",
            "Limit length of command line to MAX-CHARS",
        )
        .option('E', "eof", "EOF-STR", "Set logical end-of-file string")
        .flag(
            'r',
            "no-run-if-empty",
            "Do not run command if input is empty",
        )
        .flag('t', "verbose", "Print commands before executing them")
        .positional("COMMAND", "[COMMAND [INITIAL-ARGS]...]", 0, usize::MAX);
    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let null_delim = matches.flag("null");
    let custom_delim = match matches.value("delimiter") {
        Some(d) => match parse_delimiter(d) {
            Some(b) => Some(b),
            None => return usage("xargs", format_args!("invalid delimiter {}", quote(d))),
        },
        None => None,
    };
    let replace_str = matches.value("replace");
    let max_args: Option<usize> = match matches.value("max-args") {
        Some(v) => match v.parse::<usize>() {
            Ok(n) if n >= 1 => Some(n),
            _ => return usage("xargs", format_args!("invalid max-args {}", quote(v))),
        },
        None => None,
    };
    let max_lines: Option<usize> = match matches.value("max-lines") {
        Some(v) => match v.parse::<usize>() {
            Ok(n) if n >= 1 => Some(n),
            _ => return usage("xargs", format_args!("invalid max-lines {}", quote(v))),
        },
        None => None,
    };
    let max_procs: usize = match matches.value("max-procs") {
        Some(v) => match v.parse::<usize>() {
            Ok(0) => thread::available_parallelism().max(4),
            Ok(n) => n,
            Err(_) => return usage("xargs", format_args!("invalid max-procs {}", quote(v))),
        },
        None => 1,
    };
    let max_chars: usize = match matches.value("max-chars") {
        Some(v) => match v.parse::<usize>() {
            Ok(n) if n >= 1 => n,
            _ => return usage("xargs", format_args!("invalid max-chars {}", quote(v))),
        },
        None => DEFAULT_MAX_CHARS,
    };
    let eof_str = matches.value("eof");
    let no_run_if_empty = matches.flag("no-run-if-empty");
    let verbose = matches.flag("verbose");

    let pos = matches.positionals();
    let (program, initial_args): (&str, &[String]) = if pos.is_empty() {
        ("echo", &[])
    } else {
        (pos[0].as_str(), &pos[1..])
    };

    let mode = if null_delim {
        DelimMode::Byte(0)
    } else if let Some(b) = custom_delim {
        DelimMode::Byte(b)
    } else if replace_str.is_some() {
        DelimMode::LineReplace
    } else {
        DelimMode::Whitespace
    };

    let mut runner = Runner::new(max_procs, verbose);
    let base_len: usize =
        program.len() + 1 + initial_args.iter().map(|a| a.len() + 1).sum::<usize>();
    let mut ran_any = false;

    let cmd_cost = |args_slice: &[String]| -> usize {
        program
            .len()
            .saturating_add(1)
            .saturating_add(args_slice.iter().map(|a| a.len().saturating_add(1)).sum())
    };

    match mode {
        DelimMode::Byte(delim) => {
            let mut reader = BufReader::with_capacity(BLOCK, stdin());
            let mut rec = Vec::new();
            let mut batch: Vec<String> = Vec::new();
            let mut batch_chars = base_len;
            // In byte-delimited (-0/-d) mode, each record is one logical line,
            // and -E/--eof is disabled per GNU/POSIX xargs semantics.
            let record_limit = match (max_args, max_lines) {
                (Some(a), Some(l)) => Some(a.min(l)),
                (a, l) => a.or(l),
            };

            loop {
                match input::next_line(&mut reader, delim, &mut rec) {
                    Ok(None) => break,
                    Ok(Some(_)) => {}
                    Err(e) => {
                        warn!("xargs", "standard input: {e}");
                        runner.wait_all();
                        return 1;
                    }
                }
                let item = String::from_utf8_lossy(&rec).into_owned();
                if let Some(rep) = replace_str {
                    let built = apply_replace(initial_args, rep, &item);
                    if cmd_cost(&built) > max_chars {
                        warn!("xargs", "argument line too long");
                        runner.wait_all();
                        return 1;
                    }
                    ran_any = true;
                    runner.run_batch(program, &built);
                    if runner.stop {
                        break;
                    }
                    continue;
                }
                let item_cost = item.len().saturating_add(1);
                let flush_before = !batch.is_empty()
                    && (record_limit.is_some_and(|m| batch.len() >= m)
                        || batch_chars.saturating_add(item_cost) > max_chars);
                if flush_before {
                    let mut argv = initial_args.to_vec();
                    argv.append(&mut batch);
                    batch_chars = base_len;
                    ran_any = true;
                    runner.run_batch(program, &argv);
                    if runner.stop {
                        break;
                    }
                }
                if base_len.saturating_add(item_cost) > max_chars {
                    warn!("xargs", "argument line too long");
                    runner.wait_all();
                    return 1;
                }
                batch_chars = batch_chars.saturating_add(item_cost);
                batch.push(item);
                if record_limit.is_some_and(|m| batch.len() >= m) {
                    let mut argv = initial_args.to_vec();
                    argv.append(&mut batch);
                    batch_chars = base_len;
                    ran_any = true;
                    runner.run_batch(program, &argv);
                    if runner.stop {
                        break;
                    }
                }
            }
            if !batch.is_empty() && !runner.stop {
                let mut argv = initial_args.to_vec();
                argv.extend(batch);
                ran_any = true;
                runner.run_batch(program, &argv);
            }
        }
        DelimMode::LineReplace => {
            let rep = replace_str.unwrap_or("{}");
            let mut reader = BufReader::with_capacity(BLOCK, stdin());
            let mut line = Vec::new();
            loop {
                match input::next_line(&mut reader, b'\n', &mut line) {
                    Ok(None) => break,
                    Ok(Some(_)) => {}
                    Err(e) => {
                        warn!("xargs", "standard input: {e}");
                        runner.wait_all();
                        return 1;
                    }
                }
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                let item = match parse_replace_line(&line) {
                    Ok(Some(s)) => s,
                    Ok(None) => continue,
                    Err(e) => {
                        warn!("xargs", "{e}");
                        runner.wait_all();
                        return 1;
                    }
                };
                if eof_str == Some(item.as_str()) {
                    break;
                }
                let built = apply_replace(initial_args, rep, &item);
                if cmd_cost(&built) > max_chars {
                    warn!("xargs", "argument line too long");
                    runner.wait_all();
                    return 1;
                }
                ran_any = true;
                runner.run_batch(program, &built);
                if runner.stop {
                    break;
                }
            }
        }
        DelimMode::Whitespace => {
            let mut stream = WhitespaceStream::new(stdin());
            let mut batch: Vec<String> = Vec::new();
            let mut batch_chars = base_len;
            let mut batch_lines = 0usize;
            let mut last_line: Option<usize> = None;

            loop {
                let (item, line_no) = match stream.next_token(eof_str) {
                    Ok(Some(tok)) => tok,
                    Ok(None) => break,
                    Err(TokenError::Io(e)) => {
                        warn!("xargs", "standard input: {e}");
                        runner.wait_all();
                        return 1;
                    }
                    Err(TokenError::Syntax(e)) => {
                        warn!("xargs", "{e}");
                        runner.wait_all();
                        return 1;
                    }
                };
                let new_line = last_line != Some(line_no);
                let item_cost = item.len().saturating_add(1);
                let flush_before = !batch.is_empty()
                    && (max_args.is_some_and(|m| batch.len() >= m)
                        || (new_line && max_lines.is_some_and(|m| batch_lines >= m))
                        || batch_chars.saturating_add(item_cost) > max_chars);
                if flush_before {
                    let mut argv = initial_args.to_vec();
                    argv.append(&mut batch);
                    batch_chars = base_len;
                    batch_lines = 0;
                    last_line = None;
                    ran_any = true;
                    runner.run_batch(program, &argv);
                    if runner.stop {
                        break;
                    }
                }
                if base_len.saturating_add(item_cost) > max_chars {
                    warn!("xargs", "argument line too long");
                    runner.wait_all();
                    return 1;
                }
                if last_line != Some(line_no) {
                    batch_lines += 1;
                    last_line = Some(line_no);
                }
                batch_chars = batch_chars.saturating_add(item_cost);
                batch.push(item);
                if max_args.is_some_and(|m| batch.len() >= m) {
                    let mut argv = initial_args.to_vec();
                    argv.append(&mut batch);
                    batch_chars = base_len;
                    batch_lines = 0;
                    last_line = None;
                    ran_any = true;
                    runner.run_batch(program, &argv);
                    if runner.stop {
                        break;
                    }
                }
            }
            if !batch.is_empty() && !runner.stop {
                let mut argv = initial_args.to_vec();
                argv.extend(batch);
                ran_any = true;
                runner.run_batch(program, &argv);
            }
        }
    }

    if !ran_any && !no_run_if_empty && replace_str.is_none() && !runner.stop {
        if base_len > max_chars {
            warn!("xargs", "argument line too long");
            runner.wait_all();
            return 1;
        }
        runner.run_batch(program, initial_args);
    }

    runner.wait_all();
    runner.exit_code
}

fn apply_replace(initial_args: &[String], needle: &str, replacement: &str) -> Vec<String> {
    if needle.is_empty() {
        return initial_args.to_vec();
    }
    initial_args
        .iter()
        .map(|arg| arg.replace(needle, replacement))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whitespace_tokenizer_handles_quotes_and_escapes() {
        let items = parse_whitespace_items(b"a 'b c' \"d e\" f\\ g\nnext", None).unwrap();
        let vals: Vec<&str> = items.iter().map(|(s, _)| s.as_str()).collect();
        assert_eq!(vals, ["a", "b c", "d e", "f g", "next"]);
        assert_eq!(items[0].1, 0);
        assert_eq!(items[4].1, 1);
    }

    #[test]
    fn eof_and_unmatched_quote_handling() {
        let items = parse_whitespace_items(b"one two STOP three", Some("STOP")).unwrap();
        let vals: Vec<&str> = items.iter().map(|(s, _)| s.as_str()).collect();
        assert_eq!(vals, ["one", "two"]);
        assert!(parse_whitespace_items(b"'unclosed", None).is_err());
    }

    #[test]
    fn delimiter_and_replace_helpers() {
        assert_eq!(parse_delimiter("\\n"), Some(b'\n'));
        assert_eq!(parse_delimiter("\\0"), Some(0));
        assert_eq!(parse_delimiter(","), Some(b','));
        let initial = vec![
            String::from("cp"),
            String::from("{}"),
            String::from("{}.bak"),
        ];
        assert_eq!(
            apply_replace(&initial, "{}", "file 1"),
            vec!["cp", "file 1", "file 1.bak"]
        );
    }

    #[test]
    fn help_flag_returns_zero() {
        assert_eq!(xargs(&[String::from("--help")]), 0);
    }
}
