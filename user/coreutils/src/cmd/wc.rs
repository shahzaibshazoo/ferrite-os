//! `wc`: print newline, word, character, byte and line-length counts.

use fe_ulib::prelude::*;
use fe_util::args::Command;
use fe_util::text::width::char_width;

use crate::util::input::{Input, blocks, display_name, open};
use crate::util::{options, put, warn};

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
struct Counts {
    lines: u64,
    words: u64,
    chars: u64,
    bytes: u64,
    max_line: u64,
}

#[derive(Clone, Copy)]
struct WcFlags {
    lines: bool,
    words: bool,
    chars: bool,
    bytes: bool,
    max_line: bool,
}

impl WcFlags {
    fn count(self) -> usize {
        usize::from(self.lines)
            + usize::from(self.words)
            + usize::from(self.chars)
            + usize::from(self.bytes)
            + usize::from(self.max_line)
    }
}

/// Incremental UTF-8 streaming counter that works across chunk boundaries.
struct Counter {
    counts: Counts,
    in_word: bool,
    line_width: u64,
    carry: [u8; 4],
    carry_len: usize,
}

impl Default for Counter {
    fn default() -> Self {
        Self {
            counts: Counts::default(),
            in_word: false,
            line_width: 0,
            carry: [0; 4],
            carry_len: 0,
        }
    }
}

impl Counter {
    fn feed_char(&mut self, c: char) {
        self.counts.chars += 1;
        match c {
            '\n' => {
                self.counts.lines += 1;
                if self.line_width > self.counts.max_line {
                    self.counts.max_line = self.line_width;
                }
                self.line_width = 0;
                self.in_word = false;
            }
            '\r' => {
                if self.line_width > self.counts.max_line {
                    self.counts.max_line = self.line_width;
                }
                self.line_width = 0;
                self.in_word = false;
            }
            '\t' => {
                self.line_width += 8 - (self.line_width % 8);
                self.in_word = false;
            }
            '\x0c' | '\x0b' => {
                self.in_word = false;
            }
            c if c.is_whitespace() => {
                self.line_width += char_width(c) as u64;
                self.in_word = false;
            }
            c => {
                self.line_width += char_width(c) as u64;
                if !self.in_word {
                    self.counts.words += 1;
                    self.in_word = true;
                }
            }
        }
    }

    fn feed_invalid(&mut self) {
        // Invalid bytes are non-whitespace non-printable bytes that break nothing
        // except they are not counted as valid UTF-8 characters.
    }

    fn feed(&mut self, mut chunk: &[u8]) {
        self.counts.bytes += chunk.len() as u64;
        if self.carry_len > 0 {
            let need = (4 - self.carry_len).min(chunk.len());
            self.carry[self.carry_len..self.carry_len + need].copy_from_slice(&chunk[..need]);
            let buf = self.carry;
            let total = self.carry_len + need;
            let mut consumed = 0;
            while consumed < total {
                match core::str::from_utf8(&buf[consumed..total]) {
                    Ok(s) => {
                        for c in s.chars() {
                            self.feed_char(c);
                        }
                        consumed = total;
                    }
                    Err(e) => {
                        let valid_len = e.valid_up_to();
                        if valid_len > 0 {
                            if let Ok(s) =
                                core::str::from_utf8(&buf[consumed..consumed + valid_len])
                            {
                                for c in s.chars() {
                                    self.feed_char(c);
                                }
                            }
                            consumed += valid_len;
                        }
                        match e.error_len() {
                            Some(bad_len) => {
                                for _ in 0..bad_len {
                                    self.feed_invalid();
                                }
                                consumed += bad_len;
                            }
                            None => {
                                // Still incomplete at end of `self.carry`.
                                break;
                            }
                        }
                    }
                }
            }
            let remaining_in_carry = total - consumed;
            if consumed >= self.carry_len {
                // We finished all previously carried bytes plus `consumed - carry_len` from chunk.
                chunk = &chunk[consumed - self.carry_len..];
                self.carry_len = 0;
            } else {
                // All of `chunk` was only `need` bytes and still incomplete.
                self.carry.copy_within(consumed..total, 0);
                self.carry_len = remaining_in_carry;
                return;
            }
        }

        let mut at = 0;
        while at < chunk.len() {
            match core::str::from_utf8(&chunk[at..]) {
                Ok(s) => {
                    for c in s.chars() {
                        self.feed_char(c);
                    }
                    at = chunk.len();
                }
                Err(e) => {
                    let valid_len = e.valid_up_to();
                    if valid_len > 0 {
                        if let Ok(s) = core::str::from_utf8(&chunk[at..at + valid_len]) {
                            for c in s.chars() {
                                self.feed_char(c);
                            }
                        }
                        at += valid_len;
                    }
                    match e.error_len() {
                        Some(bad_len) => {
                            for _ in 0..bad_len {
                                self.feed_invalid();
                            }
                            at += bad_len;
                        }
                        None => {
                            let rem = chunk.len() - at;
                            self.carry[..rem].copy_from_slice(&chunk[at..]);
                            self.carry_len = rem;
                            break;
                        }
                    }
                }
            }
        }
    }

    fn finish(mut self) -> Counts {
        for _ in 0..self.carry_len {
            self.feed_invalid();
        }
        if self.line_width > self.counts.max_line {
            self.counts.max_line = self.line_width;
        }
        self.counts
    }
}

fn digits_width(n: u64) -> usize {
    if n == 0 {
        return 1;
    }
    let mut v = n;
    let mut w = 0;
    while v > 0 {
        w += 1;
        v /= 10;
    }
    w
}

fn format_counts(counts: Counts, flags: WcFlags, width: usize, name: Option<&str>) -> String {
    let mut cols: Vec<u64> = Vec::with_capacity(5);
    if flags.lines {
        cols.push(counts.lines);
    }
    if flags.words {
        cols.push(counts.words);
    }
    if flags.chars {
        cols.push(counts.chars);
    }
    if flags.bytes {
        cols.push(counts.bytes);
    }
    if flags.max_line {
        cols.push(counts.max_line);
    }

    let mut line = String::new();
    for (i, val) in cols.iter().enumerate() {
        if i > 0 {
            line.push(' ');
        }
        if width > 0 {
            line.push_str(&format!("{val:>width$}"));
        } else {
            line.push_str(&format!("{val}"));
        }
    }
    if let Some(n) = name {
        line.push(' ');
        line.push_str(n);
    }
    line.push('\n');
    line
}

fn count_input(input: &mut Input, flags: WcFlags) -> fe_ulib::Result<Counts> {
    // Fast path when only byte count is requested on a regular file.
    if flags.bytes
        && !flags.lines
        && !flags.words
        && !flags.chars
        && !flags.max_line
        && let Input::File(f) = input
        && let Ok(meta) = f.metadata()
        && meta.is_file()
    {
        return Ok(Counts {
            bytes: meta.len(),
            ..Counts::default()
        });
    }
    let mut counter = Counter::default();
    blocks(input, |chunk| counter.feed(chunk))?;
    Ok(counter.finish())
}

/// The `wc` command: print newline, word and byte counts for each file.
pub fn wc(args: &[String]) -> i32 {
    let cmd = Command::new("wc")
        .about("Print newline, word and byte counts for each file")
        .flag('c', "bytes", "Print the byte counts")
        .flag('m', "chars", "Print the character counts")
        .flag('l', "lines", "Print the newline counts")
        .flag('L', "max-line-length", "Print the maximum display width")
        .flag('w', "words", "Print the word counts")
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

    let any = m.flag("bytes")
        || m.flag("chars")
        || m.flag("lines")
        || m.flag("max-line-length")
        || m.flag("words");
    let flags = if any {
        WcFlags {
            lines: m.flag("lines"),
            words: m.flag("words"),
            chars: m.flag("chars"),
            bytes: m.flag("bytes"),
            max_line: m.flag("max-line-length"),
        }
    } else {
        WcFlags {
            lines: true,
            words: true,
            chars: false,
            bytes: true,
            max_line: false,
        }
    };

    let pos = m.positionals();
    if pos.is_empty() {
        let mut input = Input::Stdin;
        match count_input(&mut input, flags) {
            Ok(counts) => {
                let width = if flags.count() == 1 {
                    0
                } else {
                    let max_val = counts
                        .lines
                        .max(counts.words)
                        .max(counts.chars)
                        .max(counts.bytes)
                        .max(counts.max_line);
                    digits_width(max_val).max(7)
                };
                let line = format_counts(counts, flags, width, None);
                put(line.as_bytes());
                return 0;
            }
            Err(e) => {
                warn!("wc", "standard input: {e}");
                return 1;
            }
        }
    }

    let mut failed = false;
    let mut results: Vec<(String, Option<Counts>)> = Vec::with_capacity(pos.len());
    let mut total = Counts::default();
    let mut has_non_regular = false;

    for path in pos {
        let mut input = match open(path) {
            Ok(i) => i,
            Err(e) => {
                warn!("wc", "{}: {e}", display_name(path));
                failed = true;
                results.push((path.clone(), None));
                continue;
            }
        };
        if let Input::File(ref f) = input {
            if let Ok(meta) = f.metadata() {
                if !meta.is_file() {
                    has_non_regular = true;
                }
            } else {
                has_non_regular = true;
            }
        } else {
            has_non_regular = true;
        }
        match count_input(&mut input, flags) {
            Ok(c) => {
                total.lines += c.lines;
                total.words += c.words;
                total.chars += c.chars;
                total.bytes += c.bytes;
                if c.max_line > total.max_line {
                    total.max_line = c.max_line;
                }
                results.push((path.clone(), Some(c)));
            }
            Err(e) => {
                warn!("wc", "{}: {e}", display_name(path));
                failed = true;
                results.push((path.clone(), None));
            }
        }
    }

    let max_val = total
        .lines
        .max(total.words)
        .max(total.chars)
        .max(total.bytes)
        .max(total.max_line);
    let width = if pos.len() == 1 && flags.count() == 1 && !has_non_regular {
        0
    } else if has_non_regular && (flags.count() > 1 || pos.len() > 1) {
        digits_width(max_val).max(7)
    } else {
        digits_width(max_val)
    };

    for (name, maybe) in &results {
        if let Some(c) = maybe {
            let line = format_counts(*c, flags, width, Some(name));
            put(line.as_bytes());
        }
    }
    if pos.len() > 1 {
        let line = format_counts(total, flags, width, Some("total"));
        put(line.as_bytes());
    }
    i32::from(failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counter_handles_split_utf8_and_tabs() {
        let mut c = Counter::default();
        let text = "hello\tworld\néç\n";
        let bytes = text.as_bytes();
        // Feed 1 byte at a time to stress carry across UTF-8 boundaries.
        for b in bytes {
            c.feed(core::slice::from_ref(b));
        }
        let res = c.finish();
        assert_eq!(res.lines, 2);
        assert_eq!(res.words, 3);
        assert_eq!(res.chars, 15);
        assert_eq!(res.bytes, bytes.len() as u64);
        // "hello" (5) + tab to 8 (+3) + "world" (5) = 13.
        assert_eq!(res.max_line, 13);
    }

    #[test]
    fn counter_handles_missing_trailing_newline_and_empty() {
        let mut empty = Counter::default();
        empty.feed(b"");
        assert_eq!(empty.finish(), Counts::default());

        let mut no_nl = Counter::default();
        no_nl.feed(b"one two");
        let res = no_nl.finish();
        assert_eq!(res.lines, 0);
        assert_eq!(res.words, 2);
        assert_eq!(res.bytes, 7);
        assert_eq!(res.max_line, 7);
    }
}
