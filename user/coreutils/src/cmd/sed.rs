//! `sed`: stream editor for filtering and transforming text.

use alloc::collections::BTreeMap;

use fe_ulib::fs::{self, File, OpenOptions};
use fe_ulib::io::BufWriter;
use fe_ulib::prelude::*;
use fe_ulib::process::id as pid;
use fe_ulib::{Errno, rand};
use fe_util::args::Command;
use fe_util::regex::Regex;

use crate::util::input::{BLOCK, display_name, next_line, open_buffered, or_stdin};
use crate::util::pattern::{Hay, Syntax, compile, expand};
use crate::util::{dir_name, join, options, quote, usage, warn};

const MAX_BRANCH_STEPS: usize = 1_000_000;

#[derive(Clone)]
enum Address {
    Line(u64),
    Last,
    Step { first: u64, step: u64 },
    Regex { pattern: Option<Rc<Regex>> },
}

#[derive(Clone)]
enum AddrEnd {
    Addr(Address),
    Relative(u64),
    Multiple(u64),
}

#[derive(Clone)]
enum AddrRange {
    None,
    One(Address),
    Two(Address, AddrEnd),
}

#[derive(Clone)]
struct SubstCmd {
    regex: Option<Rc<Regex>>,
    replacement: String,
    global: bool,
    nth: usize,
    print: bool,
    write_file: Option<String>,
}

#[derive(Clone)]
enum Action {
    Subst(SubstCmd),
    Delete,
    DeleteFirstLine,
    Print,
    PrintFirstLine,
    Append(Vec<u8>),
    Insert(Vec<u8>),
    Change(Vec<u8>),
    Transliterate {
        src: Vec<char>,
        dst: Vec<char>,
    },
    Quit(i32),
    QuitSilent(i32),
    LineNumber,
    Next,
    NextAppend,
    HoldCopy,
    HoldAppend,
    GetCopy,
    GetAppend,
    Exchange,
    Label(String),
    Branch(Option<String>),
    TestBranch(Option<String>),
    TestNotBranch(Option<String>),
    ReadFile(String),
    WriteFile(String),
    List,
    Zap,
    /// Jumps past the end of a `{ ... }` block when its address does not match.
    SkipBlock(usize),
}

#[derive(Clone)]
struct Cmd {
    range: AddrRange,
    negated: bool,
    action: Action,
    range_id: usize,
}

struct Parser<'a> {
    chars: Vec<char>,
    pos: usize,
    syntax: Syntax,
    next_range_id: usize,
    write_files: Vec<String>,
    _marker: core::marker::PhantomData<&'a ()>,
}

impl<'a> Parser<'a> {
    fn new(script: &'a str, syntax: Syntax) -> Self {
        Self {
            chars: script.chars().collect(),
            pos: 0,
            syntax,
            next_range_id: 0,
            write_files: Vec::new(),
            _marker: core::marker::PhantomData,
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += 1;
        Some(c)
    }

    fn skip_hws(&mut self) {
        while matches!(self.peek(), Some(' ' | '\t')) {
            self.pos += 1;
        }
    }

    fn skip_ws_and_seps(&mut self) {
        loop {
            match self.peek() {
                Some(' ' | '\t' | '\r' | '\n' | ';') => {
                    self.pos += 1;
                }
                Some('#') => {
                    while let Some(c) = self.bump() {
                        if c == '\n' {
                            break;
                        }
                    }
                }
                _ => break,
            }
        }
    }

    fn parse_number(&mut self) -> Option<u64> {
        let start = self.pos;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.pos += 1;
        }
        if self.pos == start {
            return None;
        }
        let s: String = self.chars[start..self.pos].iter().collect();
        s.parse::<u64>().ok()
    }

    fn parse_delimited_pattern(&mut self, delim: char) -> Result<String, String> {
        let mut pat = String::new();
        let mut in_bracket = false;
        let mut bracket_first = false;
        while let Some(c) = self.bump() {
            if c == delim && !in_bracket {
                return Ok(pat);
            }
            if c == '[' && !in_bracket {
                in_bracket = true;
                bracket_first = true;
                pat.push(c);
                continue;
            }
            if in_bracket {
                if c == ']' && !bracket_first {
                    in_bracket = false;
                } else if c == '^' && bracket_first {
                    pat.push(c);
                    continue;
                } else if c == '[' && matches!(self.peek(), Some(':' | '=' | '.')) {
                    let kind = self.bump().unwrap_or(':');
                    pat.push('[');
                    pat.push(kind);
                    while let Some(bc) = self.bump() {
                        pat.push(bc);
                        if bc == kind && self.peek() == Some(']') {
                            pat.push(']');
                            self.pos += 1;
                            break;
                        }
                    }
                    bracket_first = false;
                    continue;
                }
                bracket_first = false;
                pat.push(c);
                continue;
            }
            if c == '\\' {
                let Some(next) = self.bump() else {
                    return Err(String::from("unterminated regex"));
                };
                if next == delim {
                    // Escape becomes literal delimiter unless regex special in active syntax.
                    let is_special = match self.syntax {
                        Syntax::Basic => {
                            matches!(delim, '.' | '*' | '[' | ']' | '^' | '$' | '\\')
                        }
                        Syntax::Extended => matches!(
                            delim,
                            '.' | '*'
                                | '['
                                | ']'
                                | '^'
                                | '$'
                                | '\\'
                                | '('
                                | ')'
                                | '{'
                                | '}'
                                | '|'
                                | '+'
                                | '?'
                        ),
                        Syntax::Fixed => false,
                    };
                    if is_special {
                        pat.push('\\');
                    }
                    pat.push(delim);
                } else {
                    pat.push('\\');
                    pat.push(next);
                }
                continue;
            }
            if c == '\n' {
                return Err(String::from("unterminated regex"));
            }
            pat.push(c);
        }
        Err(String::from("unterminated regex"))
    }

    fn parse_address(&mut self) -> Result<Option<Address>, String> {
        self.skip_hws();
        match self.peek() {
            Some('$') => {
                self.pos += 1;
                Ok(Some(Address::Last))
            }
            Some(c) if c.is_ascii_digit() => {
                let first = self
                    .parse_number()
                    .ok_or_else(|| String::from("invalid line address"))?;
                if self.peek() == Some('~') {
                    self.pos += 1;
                    let step = self
                        .parse_number()
                        .ok_or_else(|| String::from("invalid step address"))?;
                    Ok(Some(Address::Step { first, step }))
                } else {
                    Ok(Some(Address::Line(first)))
                }
            }
            Some('/') => {
                self.pos += 1;
                let pat = self.parse_delimited_pattern('/')?;
                let ignore_case = if matches!(self.peek(), Some('I' | 'i')) {
                    self.pos += 1;
                    true
                } else {
                    false
                };
                let compiled = if pat.is_empty() {
                    None
                } else {
                    Some(Rc::new(compile(&pat, self.syntax, ignore_case, true)?))
                };
                Ok(Some(Address::Regex { pattern: compiled }))
            }
            Some('\\') => {
                self.pos += 1;
                let Some(delim) = self.bump() else {
                    return Err(String::from("unterminated address"));
                };
                let pat = self.parse_delimited_pattern(delim)?;
                let ignore_case = if matches!(self.peek(), Some('I' | 'i')) {
                    self.pos += 1;
                    true
                } else {
                    false
                };
                let compiled = if pat.is_empty() {
                    None
                } else {
                    Some(Rc::new(compile(&pat, self.syntax, ignore_case, true)?))
                };
                Ok(Some(Address::Regex { pattern: compiled }))
            }
            _ => Ok(None),
        }
    }

    fn parse_text_arg(&mut self) -> Vec<u8> {
        // Supports both POSIX `a\<newline>text` and GNU `a text`.
        if self.peek() == Some('\\') {
            self.pos += 1;
            if self.peek() == Some('\r') {
                self.pos += 1;
            }
            if self.peek() == Some('\n') {
                self.pos += 1;
            }
        } else {
            self.skip_hws();
        }
        let mut out = Vec::new();
        let mut buf = [0u8; 4];
        while let Some(c) = self.bump() {
            if c == '\n' {
                break;
            }
            if c == '\\' {
                match self.peek() {
                    Some('\n') => {
                        self.pos += 1;
                        out.push(b'\n');
                    }
                    Some('n') => {
                        self.pos += 1;
                        out.push(b'\n');
                    }
                    Some('t') => {
                        self.pos += 1;
                        out.push(b'\t');
                    }
                    Some('r') => {
                        self.pos += 1;
                        out.push(b'\r');
                    }
                    Some(other) => {
                        self.pos += 1;
                        out.extend_from_slice(other.encode_utf8(&mut buf).as_bytes());
                    }
                    None => out.push(b'\\'),
                }
            } else {
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
        }
        out
    }

    fn parse_rest_of_line_trim(&mut self) -> String {
        self.skip_hws();
        let start = self.pos;
        while let Some(c) = self.peek() {
            if matches!(c, '\n' | ';' | '}') {
                break;
            }
            self.pos += 1;
        }
        let raw: String = self.chars[start..self.pos].iter().collect();
        String::from(raw.trim_end_matches([' ', '\t', '\r']))
    }

    fn parse_filename_arg(&mut self) -> Result<String, String> {
        self.skip_hws();
        let start = self.pos;
        while let Some(c) = self.peek() {
            if c == '\n' {
                break;
            }
            self.pos += 1;
        }
        let name: String = self.chars[start..self.pos].iter().collect();
        let trimmed = name.trim_end_matches('\r');
        if trimmed.is_empty() {
            return Err(String::from("missing file name"));
        }
        Ok(String::from(trimmed))
    }

    fn parse_subst(&mut self) -> Result<SubstCmd, String> {
        let Some(delim) = self.bump() else {
            return Err(String::from("unterminated s command"));
        };
        if delim == '\n' || delim == '\\' {
            return Err(String::from("invalid delimiter for s command"));
        }
        let pat = self.parse_delimited_pattern(delim)?;

        // Parse replacement string up to closing `delim`.
        let mut repl = String::new();
        let mut closed = false;
        while let Some(c) = self.bump() {
            if c == delim {
                closed = true;
                break;
            }
            if c == '\\' {
                let Some(next) = self.bump() else {
                    return Err(String::from("unterminated s command"));
                };
                if next == '\n' {
                    repl.push('\n');
                } else if next == delim
                    && !matches!(
                        delim,
                        '&' | '\\' | 'n' | 't' | 'r' | 'U' | 'L' | 'u' | 'l' | 'E' | '0'..='9'
                    )
                {
                    repl.push(delim);
                } else {
                    repl.push('\\');
                    repl.push(next);
                }
                continue;
            }
            if c == '\n' {
                return Err(String::from("unterminated s command"));
            }
            repl.push(c);
        }
        if !closed {
            return Err(String::from("unterminated s command"));
        }

        // Parse flags: g, p, i/I, digits, w FILE.
        let mut global = false;
        let mut print = false;
        let mut ignore_case = false;
        let mut nth: usize = 0;
        let mut write_file: Option<String> = None;

        while let Some(c) = self.peek() {
            match c {
                'g' => {
                    global = true;
                    self.pos += 1;
                }
                'p' => {
                    print = true;
                    self.pos += 1;
                }
                'i' | 'I' => {
                    ignore_case = true;
                    self.pos += 1;
                }
                '0'..='9' => {
                    let n = self
                        .parse_number()
                        .ok_or_else(|| String::from("invalid count in s command"))?;
                    if n == 0 {
                        return Err(String::from("number option to s command may not be zero"));
                    }
                    nth = usize::try_from(n).unwrap_or(usize::MAX);
                }
                'w' => {
                    self.pos += 1;
                    let fname = self.parse_filename_arg()?;
                    self.write_files.push(fname.clone());
                    write_file = Some(fname);
                    break;
                }
                ' ' | '\t' | '\r' | '\n' | ';' | '}' | '#' => break,
                other => {
                    return Err(format!("unknown option to s: '{other}'"));
                }
            }
        }

        let regex = if pat.is_empty() {
            None
        } else {
            Some(Rc::new(compile(&pat, self.syntax, ignore_case, true)?))
        };

        Ok(SubstCmd {
            regex,
            replacement: repl,
            global,
            nth,
            print,
            write_file,
        })
    }

    fn parse_transliterate_side(&mut self, delim: char) -> Result<Vec<char>, String> {
        let mut out = Vec::new();
        while let Some(c) = self.bump() {
            if c == delim {
                return Ok(out);
            }
            if c == '\\' {
                let Some(next) = self.bump() else {
                    return Err(String::from("unterminated y command"));
                };
                match next {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'r' => out.push('\r'),
                    other => out.push(other),
                }
                continue;
            }
            if c == '\n' {
                return Err(String::from("unterminated y command"));
            }
            out.push(c);
        }
        Err(String::from("unterminated y command"))
    }

    fn parse_list(&mut self, inside_block: bool) -> Result<Vec<Cmd>, String> {
        let mut cmds = Vec::new();
        self.parse_into(&mut cmds, inside_block)?;
        Ok(cmds)
    }

    fn parse_into(&mut self, cmds: &mut Vec<Cmd>, inside_block: bool) -> Result<(), String> {
        loop {
            self.skip_ws_and_seps();
            match self.peek() {
                None => {
                    if inside_block {
                        return Err(String::from("unmatched {"));
                    }
                    return Ok(());
                }
                Some('}') => {
                    if inside_block {
                        self.pos += 1;
                        return Ok(());
                    }
                    return Err(String::from("unexpected }"));
                }
                _ => {}
            }

            let addr1 = self.parse_address()?;
            let range = if let Some(a1) = addr1 {
                self.skip_hws();
                if self.peek() == Some(',') {
                    self.pos += 1;
                    self.skip_hws();
                    let end = if self.peek() == Some('+') {
                        self.pos += 1;
                        let n = self
                            .parse_number()
                            .ok_or_else(|| String::from("invalid relative address"))?;
                        AddrEnd::Relative(n)
                    } else if self.peek() == Some('~') {
                        self.pos += 1;
                        let n = self
                            .parse_number()
                            .ok_or_else(|| String::from("invalid multiple address"))?;
                        AddrEnd::Multiple(n)
                    } else {
                        let a2 = self
                            .parse_address()?
                            .ok_or_else(|| String::from("expected address after ,"))?;
                        AddrEnd::Addr(a2)
                    };
                    AddrRange::Two(a1, end)
                } else {
                    AddrRange::One(a1)
                }
            } else {
                AddrRange::None
            };

            self.skip_hws();
            let mut negated = false;
            while self.peek() == Some('!') {
                negated = !negated;
                self.pos += 1;
                self.skip_hws();
            }

            let Some(ch) = self.bump() else {
                return Err(String::from("missing command"));
            };

            if ch == '{' {
                let range_id = self.next_range_id;
                self.next_range_id += 1;
                let block_idx = cmds.len();
                cmds.push(Cmd {
                    range,
                    negated,
                    action: Action::SkipBlock(0),
                    range_id,
                });
                self.parse_into(cmds, true)?;
                let end_idx = cmds.len();
                cmds[block_idx].action = Action::SkipBlock(end_idx);
                continue;
            }

            let action = match ch {
                's' => Action::Subst(self.parse_subst()?),
                'd' => Action::Delete,
                'D' => Action::DeleteFirstLine,
                'p' => Action::Print,
                'P' => Action::PrintFirstLine,
                'a' => Action::Append(self.parse_text_arg()),
                'i' => Action::Insert(self.parse_text_arg()),
                'c' => Action::Change(self.parse_text_arg()),
                'y' => {
                    let Some(delim) = self.bump() else {
                        return Err(String::from("unterminated y command"));
                    };
                    if delim == '\n' || delim == '\\' {
                        return Err(String::from("invalid delimiter for y command"));
                    }
                    let src = self.parse_transliterate_side(delim)?;
                    let dst = self.parse_transliterate_side(delim)?;
                    if src.len() != dst.len() {
                        return Err(String::from("strings for y command are different lengths"));
                    }
                    Action::Transliterate { src, dst }
                }
                'q' | 'Q' => {
                    self.skip_hws();
                    let code = if self.peek().is_some_and(|c| c.is_ascii_digit()) {
                        let n = self.parse_number().unwrap_or(0);
                        i32::try_from(n).unwrap_or(0)
                    } else {
                        0
                    };
                    if ch == 'q' {
                        Action::Quit(code)
                    } else {
                        Action::QuitSilent(code)
                    }
                }
                '=' => Action::LineNumber,
                'n' => Action::Next,
                'N' => Action::NextAppend,
                'h' => Action::HoldCopy,
                'H' => Action::HoldAppend,
                'g' => Action::GetCopy,
                'G' => Action::GetAppend,
                'x' => Action::Exchange,
                ':' => {
                    let label = self.parse_rest_of_line_trim();
                    if label.is_empty() {
                        return Err(String::from("missing label name"));
                    }
                    Action::Label(label)
                }
                'b' => {
                    let label = self.parse_rest_of_line_trim();
                    Action::Branch((!label.is_empty()).then_some(label))
                }
                't' => {
                    let label = self.parse_rest_of_line_trim();
                    Action::TestBranch((!label.is_empty()).then_some(label))
                }
                'T' => {
                    let label = self.parse_rest_of_line_trim();
                    Action::TestNotBranch((!label.is_empty()).then_some(label))
                }
                'r' => Action::ReadFile(self.parse_filename_arg()?),
                'w' => {
                    let fname = self.parse_filename_arg()?;
                    self.write_files.push(fname.clone());
                    Action::WriteFile(fname)
                }
                'l' => Action::List,
                'z' => Action::Zap,
                other => return Err(format!("unknown command: '{other}'")),
            };

            let range_id = self.next_range_id;
            self.next_range_id += 1;
            cmds.push(Cmd {
                range,
                negated,
                action,
                range_id,
            });
        }
    }
}

#[derive(Clone, Copy)]
struct RangeState {
    active: bool,
    entered: bool,
    end_line: Option<u64>,
}

enum Flow {
    Continue,
    EndCycle,
    NextCycle,
    RestartWithPattern,
    Quit(i32),
    Jump(String),
}

struct LineStream {
    files: Vec<String>,
    file_idx: usize,
    reader: Option<fe_ulib::io::BufReader<crate::util::input::Input>>,
    delim: u8,
    peeked: Option<(Vec<u8>, bool)>,
    had_error: bool,
}

impl LineStream {
    fn new(files: Vec<String>, delim: u8) -> Self {
        let mut s = Self {
            files,
            file_idx: 0,
            reader: None,
            delim,
            peeked: None,
            had_error: false,
        };
        s.fill_peek();
        s
    }

    fn fill_peek(&mut self) {
        if self.peeked.is_some() {
            return;
        }
        let mut buf = Vec::new();
        loop {
            if self.reader.is_none() {
                if self.file_idx >= self.files.len() {
                    return;
                }
                let path = &self.files[self.file_idx];
                self.file_idx += 1;
                match open_buffered(path) {
                    Ok(r) => self.reader = Some(r),
                    Err(e) => {
                        warn!("sed", "can't read {}: {e}", display_name(path));
                        self.had_error = true;
                        continue;
                    }
                }
            }
            if let Some(ref mut r) = self.reader {
                match next_line(r, self.delim, &mut buf) {
                    Ok(Some(ended)) => {
                        self.peeked = Some((buf, ended));
                        return;
                    }
                    Ok(None) => {
                        self.reader = None;
                    }
                    Err(e) => {
                        let prev_name = self
                            .files
                            .get(self.file_idx.saturating_sub(1))
                            .map_or("-", String::as_str);
                        warn!("sed", "{}: {e}", display_name(prev_name));
                        self.had_error = true;
                        self.reader = None;
                    }
                }
            }
        }
    }

    fn next_record(&mut self) -> Option<(Vec<u8>, bool, bool)> {
        let (line, ended) = self.peeked.take()?;
        self.fill_peek();
        let is_last = self.peeked.is_none();
        Some((line, ended, is_last))
    }
}

struct SedVm {
    quiet: bool,
    delim: u8,
    line_no: u64,
    is_last: bool,
    pattern: Vec<u8>,
    pattern_ended: bool,
    hold: Vec<u8>,
    substituted: bool,
    last_regex: Option<Rc<Regex>>,
    ranges: Vec<RangeState>,
    append_queue: Vec<Vec<u8>>,
    write_handles: BTreeMap<String, File>,
}

impl SedVm {
    fn new(
        quiet: bool,
        delim: u8,
        num_ranges: usize,
        write_files: &[String],
    ) -> Result<Self, String> {
        let mut write_handles = BTreeMap::new();
        for fname in write_files {
            if !write_handles.contains_key(fname) {
                let f = File::create(fname).map_err(|e| format!("cannot open {fname}: {e}"))?;
                write_handles.insert(fname.clone(), f);
            }
        }
        Ok(Self {
            quiet,
            delim,
            line_no: 0,
            is_last: false,
            pattern: Vec::new(),
            pattern_ended: true,
            hold: Vec::new(),
            substituted: false,
            last_regex: None,
            ranges: vec![
                RangeState {
                    active: false,
                    entered: false,
                    end_line: None,
                };
                num_ranges
            ],
            append_queue: Vec::new(),
            write_handles,
        })
    }

    fn reset_for_file(&mut self) {
        self.line_no = 0;
        self.is_last = false;
        self.hold.clear();
        self.append_queue.clear();
        for r in &mut self.ranges {
            r.active = false;
            r.entered = false;
            r.end_line = None;
        }
    }

    fn eval_address(&mut self, addr: &Address) -> Result<bool, String> {
        Ok(match addr {
            Address::Line(n) => self.line_no == *n,
            Address::Last => self.is_last,
            Address::Step { first, step } => {
                if *step == 0 {
                    self.line_no == *first
                } else {
                    self.line_no >= *first && (self.line_no - *first).is_multiple_of(*step)
                }
            }
            Address::Regex { pattern } => {
                if let Some(re) = pattern {
                    self.last_regex = Some(Rc::clone(re));
                    let hay = Hay::new(&self.pattern);
                    re.is_match(hay.text())
                } else {
                    let Some(ref re) = self.last_regex else {
                        return Err(String::from("no previous regular expression"));
                    };
                    let hay = Hay::new(&self.pattern);
                    re.is_match(hay.text())
                }
            }
        })
    }

    /// Returns `(matched, ended_range_now)`.
    fn eval_range(&mut self, cmd: &Cmd) -> Result<(bool, bool), String> {
        let (matched, ended_now) = match &cmd.range {
            AddrRange::None => (true, true),
            AddrRange::One(a) => {
                let m = self.eval_address(a)?;
                (m, m)
            }
            AddrRange::Two(a1, end) => {
                let state = self.ranges[cmd.range_id];
                if !state.active {
                    let start_hit = match a1 {
                        Address::Line(0) => !state.entered,
                        _ => self.eval_address(a1)?,
                    };
                    if !start_hit {
                        (false, false)
                    } else {
                        self.ranges[cmd.range_id].entered = true;
                        let immediate_end = match end {
                            AddrEnd::Addr(Address::Line(n)) => self.line_no >= *n,
                            AddrEnd::Relative(0) => true,
                            AddrEnd::Relative(delta) => {
                                self.ranges[cmd.range_id].end_line =
                                    Some(self.line_no.saturating_add(*delta));
                                false
                            }
                            AddrEnd::Multiple(m) => {
                                let target = if *m <= 1 {
                                    self.line_no
                                } else {
                                    let rem = self.line_no % *m;
                                    if rem == 0 {
                                        self.line_no
                                    } else {
                                        self.line_no.saturating_add(*m - rem)
                                    }
                                };
                                self.ranges[cmd.range_id].end_line = Some(target);
                                self.line_no >= target
                            }
                            AddrEnd::Addr(_) => {
                                if matches!(a1, Address::Line(0)) {
                                    if let AddrEnd::Addr(a2) = end {
                                        self.eval_address(a2)?
                                    } else {
                                        false
                                    }
                                } else {
                                    false
                                }
                            }
                        };
                        if !immediate_end {
                            self.ranges[cmd.range_id].active = true;
                        }
                        (true, immediate_end || self.is_last)
                    }
                } else {
                    let done = match end {
                        AddrEnd::Addr(Address::Line(n)) => self.line_no >= *n,
                        AddrEnd::Addr(a2) => self.eval_address(a2)?,
                        AddrEnd::Relative(_) | AddrEnd::Multiple(_) => {
                            state.end_line.is_some_and(|e| self.line_no >= e)
                        }
                    };
                    if done {
                        self.ranges[cmd.range_id].active = false;
                        self.ranges[cmd.range_id].end_line = None;
                    }
                    (true, done || self.is_last)
                }
            }
        };
        let selected = if cmd.negated { !matched } else { matched };
        let end_trigger = if cmd.negated { selected } else { ended_now };
        Ok((selected, end_trigger))
    }

    fn apply_subst(&mut self, sub: &SubstCmd) -> Result<bool, String> {
        let re = if let Some(ref r) = sub.regex {
            self.last_regex = Some(Rc::clone(r));
            Rc::clone(r)
        } else {
            self.last_regex
                .clone()
                .ok_or_else(|| String::from("no previous regular expression"))?
        };

        let hay = Hay::new(&self.pattern);
        let text = hay.text();
        let mut out = Vec::with_capacity(self.pattern.len());
        let mut last_byte = 0usize;
        let mut pos = 0usize;
        let mut match_idx = 0usize;
        let mut did_replace = false;
        let target_nth = if sub.nth > 0 { sub.nth } else { 1 };
        let mut prev_empty_end: Option<usize> = None;

        while pos <= text.len() {
            let Some(caps) = re.captures_at(text, pos) else {
                break;
            };
            let Some(m0) = caps.get(0) else {
                break;
            };
            let s = m0.start();
            let e = m0.end();

            // Prevent empty match immediately after a non-empty match ending at the same offset.
            if s == e && prev_empty_end == Some(s) {
                if let Some(ch) = text[s..].chars().next() {
                    pos = s + ch.len_utf8();
                    continue;
                }
                break;
            }

            match_idx += 1;
            let should_replace = if sub.global && sub.nth > 0 {
                match_idx >= sub.nth
            } else if sub.global {
                true
            } else {
                match_idx == target_nth
            };

            let bs = hay.to_bytes(s);
            let be = hay.to_bytes(e);

            if should_replace {
                out.extend_from_slice(&self.pattern[last_byte..bs]);
                expand(&sub.replacement, &caps, &hay, &self.pattern, &mut out);
                last_byte = be;
                did_replace = true;
                if !sub.global {
                    break;
                }
            }

            if e > s {
                pos = e;
                prev_empty_end = Some(e);
            } else {
                prev_empty_end = None;
                if let Some(ch) = text[e..].chars().next() {
                    pos = e + ch.len_utf8();
                } else {
                    break;
                }
            }
        }

        if did_replace {
            out.extend_from_slice(&self.pattern[last_byte..]);
            self.pattern = out;
            self.substituted = true;
        }
        Ok(did_replace)
    }

    fn emit_pattern(&self, out: &mut dyn Write) -> fe_ulib::Result<()> {
        out.write_all(&self.pattern)?;
        if self.pattern_ended {
            out.write_all(&[self.delim])?;
        }
        Ok(())
    }

    fn flush_appends(&mut self, out: &mut dyn Write) -> fe_ulib::Result<()> {
        for item in self.append_queue.drain(..) {
            out.write_all(&item)?;
        }
        Ok(())
    }

    fn run_block(
        &mut self,
        cmds: &[Cmd],
        stream: &mut LineStream,
        out: &mut dyn Write,
        steps: &mut usize,
    ) -> Result<Flow, String> {
        let mut idx = 0usize;
        while idx < cmds.len() {
            *steps += 1;
            if *steps > MAX_BRANCH_STEPS {
                return Err(String::from("branch loop limit exceeded"));
            }
            let cmd = &cmds[idx];
            let (selected, ended_range) = self.eval_range(cmd)?;
            if !selected {
                if let Action::SkipBlock(end_idx) = cmd.action {
                    idx = end_idx;
                } else {
                    idx += 1;
                }
                continue;
            }
            let flow = match &cmd.action {
                Action::Subst(sub) => {
                    if self.apply_subst(sub)? {
                        if sub.print {
                            self.emit_pattern(out).map_err(|e| format!("{e}"))?;
                        }
                        if let Some(ref fname) = sub.write_file
                            && let Some(fh) = self.write_handles.get_mut(fname)
                        {
                            fh.write_all(&self.pattern).map_err(|e| format!("{e}"))?;
                            fh.write_all(&[self.delim]).map_err(|e| format!("{e}"))?;
                        }
                    }
                    Flow::Continue
                }
                Action::Delete => Flow::NextCycle,
                Action::DeleteFirstLine => {
                    if let Some(nl) = self.pattern.iter().position(|&b| b == b'\n') {
                        self.pattern.drain(..=nl);
                        Flow::RestartWithPattern
                    } else {
                        Flow::NextCycle
                    }
                }
                Action::Print => {
                    self.emit_pattern(out).map_err(|e| format!("{e}"))?;
                    Flow::Continue
                }
                Action::PrintFirstLine => {
                    let end = self
                        .pattern
                        .iter()
                        .position(|&b| b == b'\n')
                        .unwrap_or(self.pattern.len());
                    out.write_all(&self.pattern[..end])
                        .map_err(|e| format!("{e}"))?;
                    out.write_all(&[self.delim]).map_err(|e| format!("{e}"))?;
                    Flow::Continue
                }
                Action::Append(text) => {
                    let mut entry = text.clone();
                    entry.push(self.delim);
                    self.append_queue.push(entry);
                    Flow::Continue
                }
                Action::Insert(text) => {
                    out.write_all(text).map_err(|e| format!("{e}"))?;
                    out.write_all(&[self.delim]).map_err(|e| format!("{e}"))?;
                    Flow::Continue
                }
                Action::Change(text) => {
                    if ended_range {
                        out.write_all(text).map_err(|e| format!("{e}"))?;
                        out.write_all(&[self.delim]).map_err(|e| format!("{e}"))?;
                    }
                    Flow::NextCycle
                }
                Action::Transliterate { src, dst } => {
                    let mut mapped = Vec::with_capacity(self.pattern.len());
                    let mut rest = self.pattern.as_slice();
                    let mut utf8_buf = [0u8; 4];
                    while !rest.is_empty() {
                        match core::str::from_utf8(rest) {
                            Ok(valid) => {
                                for c in valid.chars() {
                                    let out_c =
                                        src.iter().position(|&sc| sc == c).map_or(c, |p| dst[p]);
                                    mapped.extend_from_slice(
                                        out_c.encode_utf8(&mut utf8_buf).as_bytes(),
                                    );
                                }
                                break;
                            }
                            Err(err) => {
                                let valid_len = err.valid_up_to();
                                if valid_len > 0 {
                                    let valid =
                                        core::str::from_utf8(&rest[..valid_len]).unwrap_or("");
                                    for c in valid.chars() {
                                        let out_c = src
                                            .iter()
                                            .position(|&sc| sc == c)
                                            .map_or(c, |p| dst[p]);
                                        mapped.extend_from_slice(
                                            out_c.encode_utf8(&mut utf8_buf).as_bytes(),
                                        );
                                    }
                                }
                                let err_len = err.error_len().unwrap_or(rest.len() - valid_len);
                                mapped.extend_from_slice(&rest[valid_len..valid_len + err_len]);
                                rest = &rest[valid_len + err_len..];
                            }
                        }
                    }
                    self.pattern = mapped;
                    Flow::Continue
                }
                Action::Quit(code) => {
                    if !self.quiet {
                        self.emit_pattern(out).map_err(|e| format!("{e}"))?;
                    }
                    self.flush_appends(out).map_err(|e| format!("{e}"))?;
                    Flow::Quit(*code)
                }
                Action::QuitSilent(code) => Flow::Quit(*code),
                Action::LineNumber => {
                    let s = format!("{}{}", self.line_no, self.delim as char);
                    out.write_all(s.as_bytes()).map_err(|e| format!("{e}"))?;
                    Flow::Continue
                }
                Action::Next => {
                    if !self.quiet {
                        self.emit_pattern(out).map_err(|e| format!("{e}"))?;
                    }
                    self.flush_appends(out).map_err(|e| format!("{e}"))?;
                    match stream.next_record() {
                        Some((next, ended, is_last)) => {
                            self.line_no += 1;
                            self.pattern = next;
                            self.pattern_ended = ended;
                            self.is_last = is_last;
                            Flow::Continue
                        }
                        None => Flow::Quit(0),
                    }
                }
                Action::NextAppend => match stream.next_record() {
                    Some((next, ended, is_last)) => {
                        self.line_no += 1;
                        self.pattern.push(self.delim);
                        self.pattern.extend_from_slice(&next);
                        self.pattern_ended = ended;
                        self.is_last = is_last;
                        Flow::Continue
                    }
                    None => {
                        if !self.quiet {
                            self.emit_pattern(out).map_err(|e| format!("{e}"))?;
                        }
                        self.flush_appends(out).map_err(|e| format!("{e}"))?;
                        Flow::Quit(0)
                    }
                },
                Action::HoldCopy => {
                    self.hold = self.pattern.clone();
                    Flow::Continue
                }
                Action::HoldAppend => {
                    self.hold.push(self.delim);
                    self.hold.extend_from_slice(&self.pattern);
                    Flow::Continue
                }
                Action::GetCopy => {
                    self.pattern = self.hold.clone();
                    Flow::Continue
                }
                Action::GetAppend => {
                    self.pattern.push(self.delim);
                    self.pattern.extend_from_slice(&self.hold);
                    Flow::Continue
                }
                Action::Exchange => {
                    core::mem::swap(&mut self.pattern, &mut self.hold);
                    Flow::Continue
                }
                Action::Label(_) => Flow::Continue,
                Action::Branch(None) => Flow::EndCycle,
                Action::Branch(Some(lbl)) => Flow::Jump(lbl.clone()),
                Action::TestBranch(target) => {
                    if self.substituted {
                        self.substituted = false;
                        match target {
                            None => Flow::EndCycle,
                            Some(lbl) => Flow::Jump(lbl.clone()),
                        }
                    } else {
                        Flow::Continue
                    }
                }
                Action::TestNotBranch(target) => {
                    if !self.substituted {
                        match target {
                            None => Flow::EndCycle,
                            Some(lbl) => Flow::Jump(lbl.clone()),
                        }
                    } else {
                        self.substituted = false;
                        Flow::Continue
                    }
                }
                Action::ReadFile(fname) => {
                    if let Ok(data) = fs::read(fname) {
                        self.append_queue.push(data);
                    }
                    Flow::Continue
                }
                Action::WriteFile(fname) => {
                    if let Some(fh) = self.write_handles.get_mut(fname) {
                        fh.write_all(&self.pattern).map_err(|e| format!("{e}"))?;
                        fh.write_all(&[self.delim]).map_err(|e| format!("{e}"))?;
                    }
                    Flow::Continue
                }
                Action::List => {
                    let mut escaped = Vec::new();
                    for &b in &self.pattern {
                        match b {
                            b'\\' => escaped.extend_from_slice(b"\\\\"),
                            0x07 => escaped.extend_from_slice(b"\\a"),
                            0x08 => escaped.extend_from_slice(b"\\b"),
                            0x0c => escaped.extend_from_slice(b"\\f"),
                            b'\r' => escaped.extend_from_slice(b"\\r"),
                            b'\t' => escaped.extend_from_slice(b"\\t"),
                            0x0b => escaped.extend_from_slice(b"\\v"),
                            32..=126 => escaped.push(b),
                            other => {
                                escaped.extend_from_slice(format!("\\{other:03o}").as_bytes());
                            }
                        }
                    }
                    escaped.push(b'$');
                    escaped.push(b'\n');
                    out.write_all(&escaped).map_err(|e| format!("{e}"))?;
                    Flow::Continue
                }
                Action::Zap => {
                    self.pattern.clear();
                    Flow::Continue
                }
                Action::SkipBlock(_) => Flow::Continue,
            };

            match flow {
                Flow::Continue => idx += 1,
                Flow::Jump(ref label) => {
                    if let Some(pos) = find_label_in(cmds, label) {
                        idx = pos + 1;
                    } else {
                        return Ok(Flow::Jump(label.clone()));
                    }
                }
                other => return Ok(other),
            }
        }
        Ok(Flow::Continue)
    }

    fn execute_stream(
        &mut self,
        cmds: &[Cmd],
        stream: &mut LineStream,
        out: &mut dyn Write,
    ) -> Result<Option<i32>, String> {
        while let Some((line, ended, is_last)) = stream.next_record() {
            self.line_no += 1;
            self.pattern = line;
            self.pattern_ended = ended;
            self.is_last = is_last;
            self.substituted = false;
            self.append_queue.clear();

            let mut steps = 0usize;
            loop {
                let flow = self.run_block(cmds, stream, out, &mut steps)?;
                match flow {
                    Flow::Continue | Flow::EndCycle => {
                        if !self.quiet {
                            self.emit_pattern(out).map_err(|e| format!("{e}"))?;
                        }
                        self.flush_appends(out).map_err(|e| format!("{e}"))?;
                        break;
                    }
                    Flow::NextCycle => {
                        self.flush_appends(out).map_err(|e| format!("{e}"))?;
                        break;
                    }
                    Flow::RestartWithPattern => {
                        self.substituted = false;
                    }
                    Flow::Quit(code) => return Ok(Some(code)),
                    Flow::Jump(lbl) => {
                        return Err(format!("can't find label for jump to {}", quote(&lbl)));
                    }
                }
            }
        }
        Ok(None)
    }
}

fn find_label_in(cmds: &[Cmd], label: &str) -> Option<usize> {
    cmds.iter()
        .position(|c| matches!(&c.action, Action::Label(l) if l == label))
}

fn create_inplace_temp(dir: &str, my_pid: u32, idx: usize) -> fe_ulib::Result<(String, File)> {
    let mut last_err = None;
    for attempt in 0..64u32 {
        let r = rand::u64();
        let tmp_path = join(dir, &format!(".sed.{my_pid}.{idx}.{r:016x}.{attempt}.tmp"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp_path)
        {
            Ok(f) => return Ok((tmp_path, f)),
            Err(e) => {
                let is_exists = e == Errno::EEXIST;
                last_err = Some(e);
                if !is_exists {
                    break;
                }
            }
        }
    }
    Err(last_err.unwrap_or(Errno::EEXIST))
}

/// The `sed` command: stream editor for filtering and transforming text.
pub fn sed(args: &[String]) -> i32 {
    let cmd = Command::new("sed")
        .about("Stream editor for filtering and transforming text")
        .flag('n', "quiet", "Suppress automatic printing of pattern space")
        .flag(None, "silent", "Same as --quiet")
        .option(
            'e',
            "expression",
            "SCRIPT",
            "Add the script to the commands to be executed",
        )
        .option(
            'f',
            "file",
            "SCRIPT-FILE",
            "Add the contents of script-file to commands",
        )
        .optional_value(
            'i',
            "in-place",
            "SUFFIX",
            "Edit files in place, making backup if SUFFIX supplied",
        )
        .flag(
            'E',
            "regexp-extended",
            "Use extended regular expressions in the script",
        )
        .flag('r', "", "Same as -E")
        .flag(
            's',
            "separate",
            "Consider files as separate rather than a single continuous stream",
        )
        .flag('z', "null-data", "Separate lines by NUL characters")
        .positional(
            "ARG",
            "Script (unless -e or -f) and input files",
            0,
            usize::MAX,
        );
    let m = match options(&cmd, args) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let syntax = if m.flag("regexp-extended") || m.flag("r") {
        Syntax::Extended
    } else {
        Syntax::Basic
    };
    let quiet = m.flag("quiet") || m.flag("silent");
    let delim = if m.flag("null-data") { b'\0' } else { b'\n' };
    let in_place = m.flag("in-place");
    let backup_suffix = m.value("in-place").unwrap_or("");
    let separate = m.flag("separate") || in_place;

    let mut script_parts: Vec<String> = Vec::new();
    for (id, val) in m.in_order() {
        if id == "expression"
            && let Some(v) = val
        {
            script_parts.push(String::from(v));
        } else if id == "file"
            && let Some(path) = val
        {
            match fs::read_to_string(path) {
                Ok(content) => script_parts.push(content),
                Err(e) => {
                    warn!("sed", "couldn't open file {path}: {e}");
                    return 4;
                }
            }
        }
    }

    let pos = m.positionals();
    let file_args: &[String] = if script_parts.is_empty() {
        let Some((first, rest)) = pos.split_first() else {
            return usage("sed", "missing script");
        };
        script_parts.push(first.clone());
        rest
    } else {
        pos
    };

    let full_script = script_parts.join("\n");
    let mut parser = Parser::new(&full_script, syntax);
    let cmds = match parser.parse_list(false) {
        Ok(c) => c,
        Err(msg) => {
            warn!("sed", "{msg}");
            return 1;
        }
    };

    if in_place && file_args.is_empty() {
        return usage("sed", "no input files for -i");
    }

    let mut vm = match SedVm::new(quiet, delim, parser.next_range_id, &parser.write_files) {
        Ok(v) => v,
        Err(msg) => {
            warn!("sed", "{msg}");
            return 4;
        }
    };

    if in_place {
        let mut had_error = false;
        let my_pid = pid();
        for (idx, path) in file_args.iter().enumerate() {
            let meta = match fs::metadata(path) {
                Ok(meta) => meta,
                Err(e) => {
                    warn!("sed", "can't read {path}: {e}");
                    had_error = true;
                    continue;
                }
            };
            let dir = dir_name(path);
            let (tmp_path, tmp_file) = match create_inplace_temp(dir, my_pid, idx) {
                Ok(pair) => pair,
                Err(e) => {
                    warn!("sed", "couldn't open temporary file in {dir}: {e}");
                    had_error = true;
                    continue;
                }
            };
            let mut writer = BufWriter::with_capacity(BLOCK, tmp_file);
            vm.reset_for_file();
            let mut stream = LineStream::new(vec![path.clone()], delim);
            let run_res = vm.execute_stream(&cmds, &mut stream, &mut writer);
            let flush_res = writer.flush();
            drop(writer);

            let quit_code = match run_res {
                Ok(code) => code,
                Err(msg) => {
                    let _ = fs::remove_file(&tmp_path);
                    warn!("sed", "{msg}");
                    return 1;
                }
            };
            if let Err(e) = flush_res {
                let _ = fs::remove_file(&tmp_path);
                warn!("sed", "write error: {e}");
                return 4;
            }
            if stream.had_error {
                let _ = fs::remove_file(&tmp_path);
                had_error = true;
                continue;
            }
            let _ = fs::set_permissions(&tmp_path, meta.permissions());
            let mut backed_up: Option<String> = None;
            if !backup_suffix.is_empty() {
                let bak = format!("{path}{backup_suffix}");
                if let Err(e) = fs::rename(path, &bak) {
                    let _ = fs::remove_file(&tmp_path);
                    warn!("sed", "cannot rename {path} to {bak}: {e}");
                    had_error = true;
                    continue;
                }
                backed_up = Some(bak);
            }
            if let Err(e) = fs::rename(&tmp_path, path) {
                let _ = fs::remove_file(&tmp_path);
                if let Some(bak) = backed_up {
                    let _ = fs::rename(&bak, path);
                }
                warn!("sed", "cannot rename {tmp_path} to {path}: {e}");
                had_error = true;
                continue;
            }
            if let Some(code) = quit_code {
                return code;
            }
        }
        return i32::from(had_error);
    }

    let files = or_stdin(file_args);
    let mut out = BufWriter::with_capacity(BLOCK, fe_ulib::io::stdout());
    if separate {
        let mut had_error = false;
        for path in files {
            vm.reset_for_file();
            let mut stream = LineStream::new(vec![path], delim);
            match vm.execute_stream(&cmds, &mut stream, &mut out) {
                Ok(Some(code)) => {
                    let _ = out.flush();
                    return code;
                }
                Ok(None) => {
                    if stream.had_error {
                        had_error = true;
                    }
                }
                Err(msg) => {
                    let _ = out.flush();
                    warn!("sed", "{msg}");
                    return 1;
                }
            }
        }
        let _ = out.flush();
        return if had_error { 2 } else { 0 };
    }

    let mut stream = LineStream::new(files, delim);
    match vm.execute_stream(&cmds, &mut stream, &mut out) {
        Ok(Some(code)) => {
            let _ = out.flush();
            code
        }
        Ok(None) => {
            let _ = out.flush();
            if stream.had_error { 2 } else { 0 }
        }
        Err(msg) => {
            let _ = out.flush();
            warn!("sed", "{msg}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_sed_mem(script: &str, input: &[u8], quiet: bool, extended: bool) -> Vec<u8> {
        let syntax = if extended {
            Syntax::Extended
        } else {
            Syntax::Basic
        };
        let mut parser = Parser::new(script, syntax);
        let cmds = parser.parse_list(false).unwrap();
        let mut vm = SedVm::new(quiet, b'\n', parser.next_range_id, &parser.write_files).unwrap();
        let mut out = Vec::new();
        let mut records: Vec<(Vec<u8>, bool)> = Vec::new();
        let mut start = 0;
        for (i, &b) in input.iter().enumerate() {
            if b == b'\n' {
                records.push((input[start..i].to_vec(), true));
                start = i + 1;
            }
        }
        if start < input.len() {
            records.push((input[start..].to_vec(), false));
        }
        let total = records.len();
        let mut dummy = LineStream::new(Vec::new(), b'\n');
        for (i, (rec, ended)) in records.into_iter().enumerate() {
            vm.line_no += 1;
            vm.pattern = rec;
            vm.pattern_ended = ended;
            vm.is_last = i + 1 == total;
            vm.substituted = false;
            vm.append_queue.clear();
            let mut steps = 0;
            match vm
                .run_block(&cmds, &mut dummy, &mut out, &mut steps)
                .unwrap()
            {
                Flow::Continue | Flow::EndCycle => {
                    if !vm.quiet {
                        vm.emit_pattern(&mut out).unwrap();
                    }
                    vm.flush_appends(&mut out).unwrap();
                }
                Flow::NextCycle => vm.flush_appends(&mut out).unwrap(),
                Flow::Quit(_) => break,
                Flow::RestartWithPattern | Flow::Jump(_) => {}
            }
        }
        out
    }

    #[test]
    fn sed_substitute_groups_and_flags() {
        assert_eq!(
            run_sed_mem("s/foo/bar/g", b"foo one foo\n", false, false),
            b"bar one bar\n"
        );
        assert_eq!(
            run_sed_mem(
                r"s/\([a-z]\+\)-\([0-9]\+\)/\2:\U\1\E/",
                b"abc-42\n",
                false,
                false
            ),
            b"42:ABC\n"
        );
        assert_eq!(
            run_sed_mem("s/a/X/2", b"banana\n", false, false),
            b"banXna\n"
        );
    }

    #[test]
    fn sed_addresses_ranges_and_commands() {
        assert_eq!(
            run_sed_mem("2,3d", b"1\n2\n3\n4\n", false, false),
            b"1\n4\n"
        );
        assert_eq!(
            run_sed_mem("$s/4/four/", b"1\n2\n3\n4\n", false, false),
            b"1\n2\n3\nfour\n"
        );
        assert_eq!(run_sed_mem("y/abc/XYZ/", b"cab\n", false, false), b"ZXY\n");
        assert_eq!(
            run_sed_mem("2i\\before\n2a\\after", b"1\n2\n3\n", false, false),
            b"1\nbefore\n2\nafter\n3\n"
        );
        assert_eq!(
            run_sed_mem("2,3c\\replaced", b"1\n2\n3\n4\n", false, false),
            b"1\nreplaced\n4\n"
        );
    }
}
