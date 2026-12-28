//! Expansion of words, in the order POSIX gives: braces, tilde, parameters,
//! command substitution and arithmetic, then splitting, wildcards and quote
//! removal.
//!
//! Text is carried in chunks that remember whether they were quoted and
//! whether they came from an expansion, because that decides what splitting
//! and wildcard matching may do with them.

use alloc::collections::BTreeMap;
use fe_ulib::fs;
use fe_ulib::prelude::*;
use fe_util::regex;
use fe_util::text::shell::quote;

use crate::arith;
use crate::ast::*;
use crate::parse::is_name;
use crate::pattern::Pattern;
use crate::shell::{Exec, Flow, Opt, Shell};
use crate::vars::MAX_INDEX;

/// Most words one brace expression may produce.
const MAX_BRACE_WORDS: usize = 65536;
/// Most bytes brace expansion may produce.
const MAX_BRACE_BYTES: usize = 4 << 20;
/// Deepest expansion of a `${...}` word inside another.
const MAX_NESTING: u32 = 200;

/// A piece of expanded text.
#[derive(Debug, Clone)]
struct Chunk {
    text: String,
    /// Protected from splitting and wildcards.
    quoted: bool,
    /// Came from an unquoted expansion, so IFS applies.
    split: bool,
}

#[derive(Debug, Clone)]
enum Piece {
    Text(Chunk),
    /// The border between two parameters of `$@` or `$*`, with the text that
    /// joins them where no splitting happens.
    Break(Option<char>),
}

/// Text after splitting, before wildcards.
type Field = Vec<Chunk>;

/// The value of a parameter.
enum Value {
    Unset,
    Scalar(String),
    /// `$@`, `$*`, `${a[@]}` and `${a[*]}`
    List(Vec<String>, bool),
}

fn chunk(text: String, quoted: bool) -> Piece {
    Piece::Text(Chunk {
        text,
        quoted,
        split: !quoted,
    })
}

/// Characters of a field, marked as quoted or not.
fn marked(field: &[Chunk]) -> Vec<(char, bool)> {
    field
        .iter()
        .flat_map(|c| c.text.chars().map(|ch| (ch, c.quoted)))
        .collect()
}

fn joined(field: &[Chunk]) -> String {
    field.iter().map(|c| c.text.as_str()).collect()
}

fn flatten(pieces: &[Piece]) -> Vec<Chunk> {
    pieces
        .iter()
        .map(|p| match p {
            Piece::Text(c) => c.clone(),
            Piece::Break(sep) => Chunk {
                text: sep.map(String::from).unwrap_or_default(),
                quoted: true,
                split: false,
            },
        })
        .collect()
}

/// Split expanded pieces into fields at the characters of `ifs`.
fn split_fields(pieces: &[Piece], ifs: &str) -> Vec<Field> {
    let mut fields = Vec::new();
    let mut current = Field::new();
    let mut present = false;
    // Blank delimiters have just ended a field, so a following `:` or the
    // like belongs to the same delimiter.
    let mut after_blank = false;
    for piece in pieces {
        match piece {
            Piece::Break(_) => {
                if present {
                    fields.push(core::mem::take(&mut current));
                }
                current.clear();
                present = false;
                after_blank = false;
            }
            Piece::Text(c) if !c.split => {
                if c.quoted || !c.text.is_empty() {
                    present = true;
                    after_blank = false;
                }
                current.push(c.clone());
            }
            Piece::Text(c) => {
                let mut text = String::new();
                for ch in c.text.chars() {
                    if !ifs.contains(ch) {
                        text.push(ch);
                        present = true;
                        after_blank = false;
                        continue;
                    }
                    if !text.is_empty() {
                        current.push(Chunk {
                            text: core::mem::take(&mut text),
                            quoted: false,
                            split: true,
                        });
                    }
                    if matches!(ch, ' ' | '\t' | '\n') {
                        if present {
                            fields.push(core::mem::take(&mut current));
                            present = false;
                            after_blank = true;
                        }
                    } else if present {
                        fields.push(core::mem::take(&mut current));
                        present = false;
                        after_blank = false;
                    } else if after_blank {
                        after_blank = false;
                    } else {
                        fields.push(Field::new());
                    }
                }
                if !text.is_empty() {
                    current.push(Chunk {
                        text,
                        quoted: false,
                        split: true,
                    });
                }
            }
        }
    }
    if present {
        fields.push(current);
    }
    fields
}

// Braces

#[derive(Clone)]
enum Atom {
    Char(char),
    Part(Part),
}

/// The numbers or letters of `{a..b}` and `{a..b..step}`.
fn sequence(body: &str) -> Option<Vec<String>> {
    let mut parts = body.split("..");
    let (from, to) = (parts.next()?, parts.next()?);
    let step = match parts.next() {
        Some(s) => s.parse::<i64>().ok()?.unsigned_abs().max(1),
        None => 1,
    };
    if parts.next().is_some() {
        return None;
    }
    let range = |a: i64, b: i64| -> Option<Vec<i64>> {
        let count = a.abs_diff(b) / step + 1;
        if count > MAX_BRACE_WORDS as u64 {
            return None;
        }
        let sign = if b >= a { 1 } else { -1 };
        Some(
            (0..count)
                .map(|i| a.wrapping_add(sign * (i * step) as i64))
                .collect(),
        )
    };
    if let (Ok(a), Ok(b)) = (from.parse::<i64>(), to.parse::<i64>()) {
        let padded = |s: &str| {
            let d = s.trim_start_matches(['-', '+']);
            d.len() > 1 && d.starts_with('0')
        };
        let width = if padded(from) || padded(to) {
            from.len().max(to.len())
        } else {
            0
        };
        return Some(
            range(a, b)?
                .into_iter()
                .map(|n| format!("{n:0width$}"))
                .collect(),
        );
    }
    let letter = |s: &str| {
        let mut chars = s.chars();
        let c = chars.next()?;
        (chars.next().is_none() && c.is_ascii_alphabetic()).then_some(c)
    };
    let (a, b) = (letter(from)?, letter(to)?);
    Some(
        range(a as i64, b as i64)?
            .into_iter()
            .filter_map(|n| Some(char::from_u32(u32::try_from(n).ok()?)?.to_string()))
            .collect(),
    )
}

/// The first brace expression: where it opens and closes, and what it stands
/// for.
fn find_braces(atoms: &[Atom]) -> Option<(usize, usize, Vec<Vec<Atom>>)> {
    let is = |a: &Atom, c: char| matches!(a, Atom::Char(x) if *x == c);
    // For each open brace the positions of its commas.
    let mut open: Vec<(usize, Vec<usize>)> = Vec::new();
    let mut best: Option<(usize, usize, Vec<Vec<Atom>>)> = None;
    for (i, atom) in atoms.iter().enumerate() {
        if is(atom, '{') {
            open.push((i, Vec::new()));
        } else if is(atom, ',') {
            if let Some(top) = open.last_mut() {
                top.1.push(i);
            }
        } else if is(atom, '}') {
            let Some((start, commas)) = open.pop() else {
                continue;
            };
            if best.as_ref().is_some_and(|b| b.0 < start) {
                continue;
            }
            let alternatives = if commas.is_empty() {
                let body: Option<String> = atoms[start + 1..i]
                    .iter()
                    .map(|a| match a {
                        Atom::Char(c) => Some(*c),
                        Atom::Part(_) => None,
                    })
                    .collect();
                body.as_deref().and_then(sequence).map(|words| {
                    words
                        .into_iter()
                        .map(|w| w.chars().map(Atom::Char).collect())
                        .collect::<Vec<Vec<Atom>>>()
                })
            } else {
                let mut from = start + 1;
                let mut list = Vec::new();
                for &comma in commas.iter().chain([&i]) {
                    list.push(atoms[from..comma].to_vec());
                    from = comma + 1;
                }
                Some(list)
            };
            if let Some(alternatives) = alternatives {
                best = Some((start, i, alternatives));
                if open.is_empty() {
                    break;
                }
            }
        }
    }
    best
}

fn expand_atoms(atoms: Vec<Atom>, out: &mut Vec<Vec<Atom>>, bytes: &mut usize, depth: u32) -> bool {
    if depth > 100 {
        return false;
    }
    let Some((start, end, alternatives)) = find_braces(&atoms) else {
        *bytes += atoms.len() + 1;
        if out.len() >= MAX_BRACE_WORDS || *bytes > MAX_BRACE_BYTES {
            return false;
        }
        out.push(atoms);
        return true;
    };
    alternatives.into_iter().all(|alternative| {
        let mut word = atoms[..start].to_vec();
        word.extend(alternative);
        word.extend_from_slice(&atoms[end + 1..]);
        expand_atoms(word, out, bytes, depth + 1)
    })
}

/// `a{b,c}d` gives the words `abd` and `acd`.
fn expand_braces(word: &Word) -> Result<Vec<Word>, String> {
    let has_brace = word
        .parts
        .iter()
        .any(|p| matches!(p, Part::Lit(t) if t.contains('{')));
    if !has_brace {
        return Ok(vec![word.clone()]);
    }
    let mut atoms = Vec::new();
    for part in &word.parts {
        match part {
            Part::Lit(t) => atoms.extend(t.chars().map(Atom::Char)),
            other => atoms.push(Atom::Part(other.clone())),
        }
    }
    let mut lists = Vec::new();
    if !expand_atoms(atoms, &mut lists, &mut 0, 0) {
        return Err("brace expansion is too large".into());
    }
    Ok(lists
        .into_iter()
        .map(|atoms| {
            let mut parts: Vec<Part> = Vec::new();
            for atom in atoms {
                match atom {
                    Atom::Char(c) => match parts.last_mut() {
                        Some(Part::Lit(t)) => t.push(c),
                        _ => parts.push(Part::Lit(c.into())),
                    },
                    Atom::Part(p) => parts.push(p),
                }
            }
            Word { parts }
        })
        .collect())
}

// Arithmetic on shell variables

struct ShellVariables<'a> {
    shell: &'a mut Shell,
}

impl arith::Variables for ShellVariables<'_> {
    fn read(&mut self, name: &str, index: Option<i64>) -> Result<String, String> {
        let value = match index {
            Some(i) => self.shell.vars.element(name, i).map(String::from),
            None => self.shell.lookup(name),
        };
        match value {
            Some(v) => Ok(v),
            None if self.shell.option(Opt::Nounset) => Err(format!("{name}: unbound variable")),
            None => Ok(String::new()),
        }
    }

    fn write(&mut self, name: &str, index: Option<i64>, value: i64) -> Result<(), String> {
        match index {
            Some(i) => self.shell.vars.set_element(name, i, value.to_string()),
            None => self.shell.vars.set(name, value.to_string()),
        }?;
        if self.shell.option(Opt::Allexport) {
            self.shell.vars.set_exported(name, true);
        }
        Ok(())
    }
}

impl Shell {
    /// Evaluate the text of an arithmetic expression.
    pub fn arithmetic_text(&mut self, text: &str) -> Exec<i64> {
        let mut variables = ShellVariables { shell: self };
        match arith::evaluate(text, &mut variables) {
            Ok(v) => Ok(v),
            Err(message) => {
                let text = text.trim();
                Err(self.fatal(&format!("{text}: {message}"), 1))
            }
        }
    }

    /// Expand a word and evaluate it.
    pub fn arithmetic(&mut self, word: &Word) -> Exec<i64> {
        let text = self.expand_string(word)?;
        self.arithmetic_text(&text)
    }

    /// The words of a command: all expansions, several words in, several out.
    pub fn expand_words<'a>(
        &mut self,
        words: impl IntoIterator<Item = &'a Word>,
    ) -> Exec<Vec<String>> {
        let mut out = Vec::new();
        for word in words {
            self.expand_word_into(word, &mut out)?;
        }
        Ok(out)
    }

    /// All expansions of one word, appended to `out`.
    pub fn expand_word_into(&mut self, word: &Word, out: &mut Vec<String>) -> Exec<()> {
        // The common case of a plain word needs no work.
        if let Some(text) = word.as_literal()
            && !text.starts_with('~')
            && !text.contains(['*', '?', '[', '{'])
        {
            out.push(text.into());
            return Ok(());
        }
        let words = match expand_braces(word) {
            Ok(w) => w,
            Err(message) => return Err(self.fatal(&message, 1)),
        };
        for word in &words {
            let mut pieces = Vec::new();
            self.expand_word_pieces(word, false, &mut pieces)?;
            let ifs = self.ifs();
            for field in split_fields(&pieces, &ifs) {
                self.expand_wildcards(&field, out);
            }
        }
        Ok(())
    }

    /// A word without splitting and wildcards, as for the value of an
    /// assignment or the word of `case`.
    pub fn expand_string(&mut self, word: &Word) -> Exec<String> {
        let mut pieces = Vec::new();
        self.expand_word_pieces(word, false, &mut pieces)?;
        Ok(joined(&flatten(&pieces)))
    }

    /// The value of an assignment: a tilde also counts after `:`.
    pub fn expand_assignment(&mut self, word: &Word) -> Exec<String> {
        let mut pieces = Vec::new();
        self.expand_word_pieces(word, true, &mut pieces)?;
        Ok(joined(&flatten(&pieces)))
    }

    /// A word as a pattern: what was quoted matches itself.
    pub fn expand_pattern(&mut self, word: &Word) -> Exec<Pattern> {
        let mut pieces = Vec::new();
        self.expand_word_pieces(word, false, &mut pieces)?;
        Ok(Pattern::new(&marked(&flatten(&pieces))))
    }

    /// The right side of `=~`: what was quoted matches itself.
    pub fn expand_regex(&mut self, word: &Word) -> Exec<String> {
        let mut pieces = Vec::new();
        self.expand_word_pieces(word, false, &mut pieces)?;
        Ok(flatten(&pieces)
            .iter()
            .map(|c| {
                if c.quoted {
                    regex::escape(&c.text)
                } else {
                    c.text.clone()
                }
            })
            .collect())
    }

    fn home_of(&mut self, user: &str) -> Option<String> {
        match user {
            "" => Some(self.lookup("HOME").unwrap_or_default()),
            "+" => Some(self.pwd()),
            "-" => self.lookup("OLDPWD"),
            _ => fs::read_to_string("/etc/passwd").ok().and_then(|text| {
                text.lines().find_map(|line| {
                    let mut f = line.split(':');
                    (f.next() == Some(user)).then(|| f.nth(4).unwrap_or("/").into())
                })
            }),
        }
    }

    /// Add an unquoted literal, replacing tildes where they count.
    fn push_literal(
        &mut self,
        text: &str,
        at_start: bool,
        assignment: bool,
        last: bool,
        out: &mut Vec<Piece>,
    ) {
        let plain = |t: &str, out: &mut Vec<Piece>| {
            out.push(Piece::Text(Chunk {
                text: t.into(),
                quoted: false,
                split: false,
            }))
        };
        let segments: Vec<&str> = if assignment {
            text.split(':').collect()
        } else {
            vec![text]
        };
        let count = segments.len();
        for (i, segment) in segments.into_iter().enumerate() {
            if i > 0 {
                plain(":", out);
            }
            let may = (i > 0 || at_start) && segment.starts_with('~');
            if may {
                let end = segment.find('/').unwrap_or(segment.len());
                // A tilde prefix cannot run into quoted or expanded text.
                let bounded = end < segment.len() || i + 1 < count || last;
                if bounded && let Some(home) = self.home_of(&segment[1..end]) {
                    out.push(Piece::Text(Chunk {
                        text: home,
                        quoted: true,
                        split: false,
                    }));
                    plain(&segment[end..], out);
                    continue;
                }
            }
            plain(segment, out);
        }
    }

    fn expand_word_pieces(
        &mut self,
        word: &Word,
        assignment: bool,
        out: &mut Vec<Piece>,
    ) -> Exec<()> {
        let count = word.parts.len();
        for (i, part) in word.parts.iter().enumerate() {
            match part {
                Part::Lit(t) => self.push_literal(t, i == 0, assignment, i + 1 == count, out),
                other => {
                    self.expand_part(other, false, out, 0)?;
                }
            }
        }
        Ok(())
    }

    /// Expand a part. Returns true if it was an empty `"$@"`.
    fn expand_part(
        &mut self,
        part: &Part,
        quoted: bool,
        out: &mut Vec<Piece>,
        depth: u32,
    ) -> Exec<bool> {
        match part {
            Part::Lit(t) => out.push(Piece::Text(Chunk {
                text: t.clone(),
                quoted,
                split: false,
            })),
            Part::Quoted(t) => out.push(Piece::Text(Chunk {
                text: t.clone(),
                quoted: true,
                split: false,
            })),
            Part::Double(inner) => {
                let before = out.len();
                let mut empty_list = false;
                for p in inner {
                    empty_list |= self.expand_part(p, true, out, depth)?;
                }
                // `""` is an empty word, `"$@"` without parameters is none.
                if out.len() == before && !empty_list {
                    out.push(chunk(String::new(), true));
                }
                return Ok(empty_list);
            }
            Part::Command(program) => {
                let text = self.command_substitution(program)?;
                out.push(chunk(text, quoted));
            }
            Part::Arith(word) => {
                let value = self.arithmetic(word)?;
                out.push(chunk(value.to_string(), quoted));
            }
            Part::Param(param) => return self.expand_param(param, quoted, out, depth),
        }
        Ok(false)
    }

    /// The word after an operator, expanded in the place of the parameter.
    fn expand_operand(
        &mut self,
        word: &Word,
        quoted: bool,
        out: &mut Vec<Piece>,
        depth: u32,
    ) -> Exec<bool> {
        if depth > MAX_NESTING {
            return Err(self.fatal("expansion is nested too deeply", 1));
        }
        let mut empty_list = false;
        let count = word.parts.len();
        for (i, part) in word.parts.iter().enumerate() {
            match part {
                // Unlike a literal of the command line this text is split.
                Part::Lit(t) if !quoted => {
                    if i == 0 && t.starts_with('~') {
                        self.push_literal(t, true, false, count == 1, out);
                    } else {
                        out.push(chunk(t.clone(), false));
                    }
                }
                other => empty_list |= self.expand_part(other, quoted, out, depth + 1)?,
            }
        }
        Ok(empty_list)
    }

    fn array_index(&mut self, name: &str, word: &Word) -> Exec<i64> {
        let index = self.arithmetic(word)?;
        match self.vars.resolve_index(name, index) {
            Ok(i) => Ok(i),
            // Reading before the first element gives nothing.
            Err(_) if index < 0 => Ok(MAX_INDEX),
            Err(message) => Err(self.fatal(&message, 1)),
        }
    }

    fn parameter_value(&mut self, name: &str, index: Option<&Index>) -> Exec<Value> {
        if let Some(index) = index {
            return Ok(match index {
                Index::At | Index::Star => {
                    let list = match name {
                        "PIPESTATUS" => self.pipe_status.iter().map(i32::to_string).collect(),
                        _ => self
                            .vars
                            .get(name)
                            .map(|v| v.elements())
                            .unwrap_or_default(),
                    };
                    Value::List(list, *index == Index::Star)
                }
                Index::Expr(word) => {
                    let value = if name == "PIPESTATUS" {
                        let i = self.arithmetic(word)?;
                        let n = self.pipe_status.len() as i64;
                        let i = if i < 0 { n + i } else { i };
                        usize::try_from(i)
                            .ok()
                            .and_then(|i| self.pipe_status.get(i))
                            .map(i32::to_string)
                    } else {
                        let i = self.array_index(name, word)?;
                        self.vars.element(name, i).map(String::from)
                    };
                    value.map_or(Value::Unset, Value::Scalar)
                }
            });
        }
        Ok(match name {
            "@" => Value::List(self.params.clone(), false),
            "*" => Value::List(self.params.clone(), true),
            "PIPESTATUS" => Value::Scalar(
                self.pipe_status
                    .first()
                    .copied()
                    .unwrap_or_default()
                    .to_string(),
            ),
            _ => self.lookup(name).map_or(Value::Unset, Value::Scalar),
        })
    }

    fn push_value(&mut self, value: Value, quoted: bool, out: &mut Vec<Piece>) -> bool {
        match value {
            Value::Unset => {
                if quoted {
                    out.push(chunk(String::new(), true));
                }
                false
            }
            Value::Scalar(s) => {
                out.push(chunk(s, quoted));
                false
            }
            Value::List(items, star) => {
                let first = self.ifs().chars().next();
                if star && quoted {
                    let sep = first.map(String::from).unwrap_or_default();
                    out.push(chunk(items.join(&sep), true));
                    return false;
                }
                let joint = if star { first } else { Some(' ') };
                let empty = items.is_empty();
                for (i, item) in items.into_iter().enumerate() {
                    if i > 0 {
                        out.push(Piece::Break(joint));
                    }
                    out.push(chunk(item, quoted));
                }
                empty && quoted
            }
        }
    }

    fn expand_param(
        &mut self,
        param: &Param,
        quoted: bool,
        out: &mut Vec<Piece>,
        depth: u32,
    ) -> Exec<bool> {
        let name = &param.name;
        if param.op == ParamOp::Names {
            let names: Vec<String> = self
                .vars
                .names()
                .filter(|n| n.starts_with(name.as_str()))
                .cloned()
                .collect();
            let value = Value::List(names, false);
            return Ok(self.push_value(value, quoted, out));
        }
        let mut name = name.clone();
        let mut index = param.index.clone();
        if param.indirect {
            if matches!(index, Some(Index::At | Index::Star)) {
                // `${!a[@]}` is the list of keys.
                let keys = self.vars.get(&name).map(|v| v.keys()).unwrap_or_default();
                let list = keys.iter().map(i64::to_string).collect();
                let star = index == Some(Index::Star);
                return Ok(self.push_value(Value::List(list, star), quoted, out));
            }
            let target = match self.parameter_value(&name, index.as_ref())? {
                Value::Scalar(s) => s,
                _ => return Err(self.fatal(&format!("{name}: invalid indirect expansion"), 1)),
            };
            index = None;
            name = target;
            if let Some((base, rest)) = name.split_once('[')
                && let Some(inner) = rest.strip_suffix(']')
                && is_name(base)
            {
                index = Some(match inner {
                    "@" => Index::At,
                    "*" => Index::Star,
                    _ => Index::Expr(Word::literal(inner)),
                });
                name = base.into();
            }
            let special = matches!(name.as_str(), "@" | "*" | "#" | "?" | "-" | "$" | "!");
            if !special && !is_name(&name) && !name.chars().all(|c| c.is_ascii_digit()) {
                return Err(self.fatal(&format!("{name}: invalid variable name"), 1));
            }
            if name.is_empty() {
                return Err(self.fatal("invalid indirect expansion", 1));
            }
        }
        let value = self.parameter_value(&name, index.as_ref())?;
        let is_list = matches!(value, Value::List(..));
        // Unset for `-`, empty as well for `:-`.
        let missing = |colon: bool, value: &Value| match value {
            Value::Unset => true,
            Value::Scalar(s) => colon && s.is_empty(),
            Value::List(l, _) => l.is_empty() || (colon && l.len() == 1 && l[0].is_empty()),
        };
        let may_be_unset = matches!(
            param.op,
            ParamOp::Default { .. }
                | ParamOp::Assign { .. }
                | ParamOp::Error { .. }
                | ParamOp::Alternate { .. }
        );
        if self.option(Opt::Nounset) && matches!(value, Value::Unset) && !may_be_unset {
            return Err(self.fatal(&format!("{name}: unbound variable"), 2));
        }
        if param.length {
            let length = match &value {
                Value::Unset => 0,
                Value::Scalar(s) => s.chars().count(),
                Value::List(l, _) => l.len(),
            };
            out.push(chunk(length.to_string(), quoted));
            return Ok(false);
        }
        match &param.op {
            ParamOp::Plain | ParamOp::Names => Ok(self.push_value(value, quoted, out)),
            ParamOp::Default { colon, word } => {
                if missing(*colon, &value) {
                    self.expand_operand(word, quoted, out, depth)
                } else {
                    Ok(self.push_value(value, quoted, out))
                }
            }
            ParamOp::Alternate { colon, word } => {
                if missing(*colon, &value) {
                    if quoted {
                        out.push(chunk(String::new(), true));
                    }
                    Ok(false)
                } else {
                    self.expand_operand(word, quoted, out, depth)
                }
            }
            ParamOp::Assign { colon, word } => {
                if !missing(*colon, &value) {
                    return Ok(self.push_value(value, quoted, out));
                }
                if !is_name(&name) || is_list {
                    return Err(self.fatal(&format!("${name}: cannot assign in this way"), 1));
                }
                let text = self.expand_assignment(word)?;
                match &index {
                    Some(Index::Expr(w)) => {
                        let i = self.arithmetic(w)?;
                        let result = self.vars.set_element(&name, i, text.clone());
                        self.after_set(&name, result)?;
                    }
                    _ => self.set_var(&name, text.clone())?,
                }
                out.push(chunk(text, quoted));
                Ok(false)
            }
            ParamOp::Error { colon, word } => {
                if !missing(*colon, &value) {
                    return Ok(self.push_value(value, quoted, out));
                }
                let mut message = self.expand_string(word)?;
                if word.parts.is_empty() {
                    message = if *colon {
                        "parameter null or not set".into()
                    } else {
                        "parameter not set".into()
                    };
                }
                Err(self.fatal(&format!("{name}: {message}"), 2))
            }
            ParamOp::Substring { offset, length } => {
                let offset = self.arithmetic(offset)?;
                let length = match length {
                    Some(w) => Some(self.arithmetic(w)?),
                    None => None,
                };
                let slice = |total: usize| -> Result<(usize, usize), ()> {
                    let total = total as i64;
                    let from = if offset < 0 {
                        total.saturating_add(offset)
                    } else {
                        offset
                    };
                    if from < 0 || from > total {
                        return Ok((0, 0));
                    }
                    let to = match length {
                        None => total,
                        Some(n) if n < 0 => {
                            let end = total.saturating_add(n);
                            if end < from {
                                return Err(());
                            }
                            end
                        }
                        Some(n) => from.saturating_add(n).min(total),
                    };
                    Ok((from as usize, to as usize))
                };
                let value = match value {
                    Value::Unset => Value::Unset,
                    Value::Scalar(s) => match slice(s.chars().count()) {
                        Ok((from, to)) => {
                            Value::Scalar(s.chars().skip(from).take(to - from).collect())
                        }
                        Err(()) => return Err(self.fatal("substring expression < 0", 1)),
                    },
                    Value::List(mut items, star) => {
                        // Offsets of `$@` count `$0` as element 0.
                        if (name == "@" || name == "*") && index.is_none() {
                            items.insert(0, self.name.clone());
                        }
                        if length.is_some_and(|n| n < 0) {
                            return Err(self.fatal("substring expression < 0", 1));
                        }
                        let (from, to) = slice(items.len()).unwrap_or((0, 0));
                        Value::List(items.drain(from..to).collect(), star)
                    }
                };
                Ok(self.push_value(value, quoted, out))
            }
            ParamOp::Trim {
                suffix,
                longest,
                pattern,
            } => {
                let pattern = self.expand_pattern(pattern)?;
                let value = map_value(value, |s| {
                    let chars: Vec<char> = s.chars().collect();
                    if *suffix {
                        let n = pattern.match_suffix(&chars, *longest).unwrap_or(0);
                        chars[..chars.len() - n].iter().collect()
                    } else {
                        let n = pattern.match_prefix(&chars, *longest).unwrap_or(0);
                        chars[n..].iter().collect()
                    }
                });
                Ok(self.push_value(value, quoted, out))
            }
            ParamOp::Replace {
                all,
                anchor,
                pattern,
                replacement,
            } => {
                let pattern = self.expand_pattern(pattern)?;
                let replacement = self.expand_string(replacement)?;
                let value = map_value(value, |s| replace(s, &pattern, &replacement, *all, *anchor));
                Ok(self.push_value(value, quoted, out))
            }
            ParamOp::Case {
                upper,
                all,
                pattern,
            } => {
                let pattern = if pattern.parts.is_empty() {
                    None
                } else {
                    Some(self.expand_pattern(pattern)?)
                };
                let value = map_value(value, |s| {
                    s.chars()
                        .enumerate()
                        .map(|(i, c)| {
                            let applies = (*all || i == 0)
                                && pattern.as_ref().is_none_or(|p| p.matches(&c.to_string()));
                            match (applies, upper) {
                                (false, _) => c,
                                (true, true) => c.to_uppercase().next().unwrap_or(c),
                                (true, false) => c.to_lowercase().next().unwrap_or(c),
                            }
                        })
                        .collect()
                });
                Ok(self.push_value(value, quoted, out))
            }
            ParamOp::Transform(kind) => {
                let value = map_value(value, |s| match kind {
                    'Q' => quote(s),
                    'U' => s.to_uppercase(),
                    _ => s.to_lowercase(),
                });
                Ok(self.push_value(value, quoted, out))
            }
        }
    }

    // Wildcards

    /// Turn a field into file names if it has wildcards that match, otherwise
    /// into its text.
    fn expand_wildcards(&mut self, field: &[Chunk], out: &mut Vec<String>) {
        let wild = !self.option(Opt::Noglob)
            && field
                .iter()
                .any(|c| !c.quoted && c.text.contains(['*', '?', '[']));
        if !wild {
            out.push(joined(field));
            return;
        }
        let chars = marked(field);
        // `[` alone, as in the command of that name, is not a wildcard.
        if Pattern::new(&chars).literal().is_some() {
            out.push(joined(field));
            return;
        }
        let mut found = self.glob(&chars);
        if !found.is_empty() {
            out.append(&mut found);
        } else if !self.option(Opt::Nullglob) {
            out.push(joined(field));
        }
    }

    /// The names that match the pattern, in order.
    pub fn glob(&self, chars: &[(char, bool)]) -> Vec<String> {
        let dotglob = self.option(Opt::Dotglob);
        let absolute = chars.first().is_some_and(|c| c.0 == '/');
        let mut found: Vec<String> = vec![if absolute { "/".into() } else { String::new() }];
        let components: Vec<&[(char, bool)]> = chars.split(|c| c.0 == '/').collect();
        let count = components.len();
        for (i, component) in components.into_iter().enumerate() {
            let last = i + 1 == count;
            if component.is_empty() {
                // A trailing slash asks for directories only.
                if last && i > 0 {
                    found.retain_mut(|path| {
                        let ok = fs::metadata(path).is_ok_and(|m| m.is_dir());
                        if ok && !path.ends_with('/') {
                            path.push('/');
                        }
                        ok
                    });
                }
                continue;
            }
            let pattern = Pattern::new(component);
            let slash = |base: &str| {
                if base.is_empty() || base.ends_with('/') {
                    base.to_string()
                } else {
                    format!("{base}/")
                }
            };
            let mut next = Vec::new();
            if let Some(name) = pattern.literal() {
                for base in &found {
                    let path = format!("{}{name}", slash(base));
                    if !last || fs::symlink_metadata(&path).is_ok() {
                        next.push(path);
                    }
                }
            } else {
                for base in &found {
                    let dir = if base.is_empty() { "." } else { base };
                    let Ok(entries) = fs::read_dir(dir) else {
                        continue;
                    };
                    let mut names: Vec<String> = entries
                        .filter_map(|e| e.ok())
                        .map(|e| e.file_name())
                        .filter(|n| !n.starts_with('.') || pattern.starts_with_dot() || dotglob)
                        .filter(|n| pattern.matches(n))
                        .collect();
                    names.sort();
                    let prefix = slash(base);
                    next.extend(names.into_iter().map(|n| format!("{prefix}{n}")));
                }
            }
            found = next;
            if found.is_empty() {
                break;
            }
        }
        found.retain(|p| !p.is_empty());
        found
    }

    /// The pairs of `name=(...)`.
    pub fn expand_array(
        &mut self,
        elements: &[(Option<Word>, Word)],
        name: &str,
        append: bool,
    ) -> Exec<BTreeMap<i64, String>> {
        let mut array = BTreeMap::new();
        if append && let Some(var) = self.vars.get(name) {
            array = var.keys().into_iter().zip(var.elements()).collect();
        }
        let mut next = array.keys().next_back().map_or(0, |k| k + 1);
        for (key, word) in elements {
            match key {
                Some(key) => {
                    let mut i = self.arithmetic(key)?;
                    if i < 0 {
                        i += next;
                    }
                    if !(0..=MAX_INDEX).contains(&i) {
                        return Err(self.fatal(&format!("{name}: bad array subscript"), 1));
                    }
                    let value = self.expand_assignment(word)?;
                    array.insert(i, value);
                    next = i + 1;
                }
                None => {
                    let mut values = Vec::new();
                    self.expand_word_into(word, &mut values)?;
                    for value in values {
                        if next > MAX_INDEX {
                            return Err(Flow::Abort(1));
                        }
                        array.insert(next, value);
                        next += 1;
                    }
                }
            }
        }
        Ok(array)
    }
}

fn map_value(value: Value, f: impl Fn(&str) -> String) -> Value {
    match value {
        Value::Unset => Value::Unset,
        Value::Scalar(s) => Value::Scalar(f(&s)),
        Value::List(l, star) => Value::List(l.iter().map(|s| f(s)).collect(), star),
    }
}

/// `${name/pattern/replacement}`
fn replace(text: &str, pattern: &Pattern, with: &str, all: bool, anchor: Anchor) -> String {
    let chars: Vec<char> = text.chars().collect();
    if pattern.is_empty() {
        return match anchor {
            Anchor::Start => format!("{with}{text}"),
            Anchor::End => format!("{text}{with}"),
            Anchor::None => text.into(),
        };
    }
    match anchor {
        Anchor::Start => match pattern.match_prefix(&chars, true) {
            Some(n) => with.chars().chain(chars[n..].iter().copied()).collect(),
            None => text.into(),
        },
        Anchor::End => match pattern.match_suffix(&chars, true) {
            Some(n) => chars[..chars.len() - n]
                .iter()
                .copied()
                .chain(with.chars())
                .collect(),
            None => text.into(),
        },
        Anchor::None => {
            let first = pattern.first_char();
            let mut out = String::new();
            let mut at = 0;
            let mut done = false;
            while at < chars.len() {
                let possible = !done && first.is_none_or(|f| f == chars[at]);
                let found = if possible {
                    pattern.match_prefix(&chars[at..], true)
                } else {
                    None
                };
                match found {
                    Some(n) if n > 0 => {
                        out.push_str(with);
                        at += n;
                        done = !all;
                    }
                    _ => {
                        out.push(chars[at]);
                        at += 1;
                    }
                }
            }
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(pieces: &[Piece], ifs: &str) -> Vec<String> {
        split_fields(pieces, ifs)
            .iter()
            .map(|f| joined(f))
            .collect()
    }

    #[test]
    fn splitting_follows_posix() {
        let split = |s: &str| chunk(s.into(), false);
        assert_eq!(fields(&[split("  a  b ")], " \t\n"), ["a", "b"]);
        assert_eq!(fields(&[split("a::b:")], ":"), ["a", "", "b"]);
        assert_eq!(fields(&[split(":a")], ":"), ["", "a"]);
        assert_eq!(fields(&[split("a : b")], " :"), ["a", "b"]);
        assert_eq!(fields(&[split("a :: b")], " :"), ["a", "", "b"]);
        assert!(fields(&[split("")], " ").is_empty());
        assert_eq!(fields(&[chunk(String::new(), true)], " "), [""]);
        assert_eq!(
            fields(&[split("a "), chunk("b c".into(), true)], " "),
            ["a", "b c"]
        );
    }

    #[test]
    fn braces() {
        let expand = |s: &str| -> Vec<String> {
            expand_braces(&Word::literal(s))
                .unwrap()
                .iter()
                .map(|w| w.static_text().unwrap_or_default())
                .collect()
        };
        assert_eq!(expand("a{b,c}d"), ["abd", "acd"]);
        assert_eq!(expand("{a,b}{1,2}"), ["a1", "a2", "b1", "b2"]);
        assert_eq!(expand("{a,{b,c}}"), ["a", "b", "c"]);
        assert_eq!(expand("{01..03}"), ["01", "02", "03"]);
        assert_eq!(expand("{5..1..2}"), ["5", "3", "1"]);
        assert_eq!(expand("{a..c}"), ["a", "b", "c"]);
        assert_eq!(expand("{}"), ["{}"]);
        assert_eq!(expand("{a}"), ["{a}"]);
        assert_eq!(expand("a{b"), ["a{b"]);
        assert_eq!(expand("{a}{b,c}"), ["{a}b", "{a}c"]);
        assert_eq!(expand("x{,y}"), ["x", "xy"]);
        assert!(expand_braces(&Word::literal("{1..100000000}")).is_ok());
        assert!(expand_braces(&Word::literal(&"{a,b}".repeat(40))).is_err());
    }
}
