//! Reading shell source text into a syntax tree.
//!
//! The parser works directly on characters, because what a character means
//! depends on where it stands. Command substitutions are parsed by the parser
//! itself, so a `)` inside quotes or `case` never ends them early.

use alloc::collections::BTreeMap;
use core::cell::OnceCell;
use fe_ulib::prelude::*;

use crate::ast::*;

/// Deepest nesting of commands and expansions that is accepted.
const MAX_DEPTH: u32 = 160;
/// Most alias substitutions in one command.
const MAX_ALIAS_USES: u32 = 256;
/// Largest source after alias substitution.
const MAX_SOURCE: usize = 16 << 20;

/// Words with a meaning of their own in command position.
pub const KEYWORDS: &[&str] = &[
    "!", "[[", "case", "do", "done", "elif", "else", "esac", "fi", "for", "function", "if", "in",
    "then", "time", "until", "while", "{", "}",
];

/// Why source text could not be parsed.
#[derive(Debug, Clone, PartialEq)]
pub struct ParseError {
    /// The line the problem was noticed on.
    pub line: u32,
    /// What is wrong.
    pub message: String,
    /// More input could complete the command.
    pub incomplete: bool,
}

type Result<T> = core::result::Result<T, ParseError>;

struct HereDoc {
    delimiter: String,
    quoted: bool,
    strip_tabs: bool,
    body: Rc<OnceCell<Word>>,
}

/// A parser over one piece of source text.
pub struct Parser {
    src: Vec<char>,
    pos: usize,
    line: u32,
    depth: u32,
    heredocs: Vec<HereDoc>,
    aliases: BTreeMap<String, String>,
    /// Aliases whose text is being read, with the position where it ends.
    active: Vec<(String, usize)>,
    /// Ends of alias texts that finish with a blank: the word after them is
    /// looked up too.
    blank_ends: Vec<usize>,
    alias_uses: u32,
    /// No more input will follow, so a here document may end at the end.
    complete: bool,
}

/// True for the first character of a variable name.
pub fn is_name_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

/// True for the other characters of a variable name.
pub fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// True if `s` can name a variable.
pub fn is_name(s: &str) -> bool {
    s.starts_with(is_name_start) && s.chars().all(is_name_char)
}

fn is_meta(c: char) -> bool {
    matches!(
        c,
        ' ' | '\t' | '\n' | ';' | '&' | '|' | '(' | ')' | '<' | '>'
    )
}

fn push_lit(parts: &mut Vec<Part>, c: char) {
    match parts.last_mut() {
        Some(Part::Lit(t)) => t.push(c),
        _ => parts.push(Part::Lit(c.into())),
    }
}

fn push_quoted(parts: &mut Vec<Part>, c: char) {
    match parts.last_mut() {
        Some(Part::Quoted(t)) => t.push(c),
        _ => parts.push(Part::Quoted(c.into())),
    }
}

/// How the word after an operator inside `${...}` is read.
#[derive(Clone, Copy, PartialEq)]
enum Quoting {
    /// Quotes work as usual.
    Normal,
    /// The expansion stands inside double quotes or a here document.
    Double,
}

impl Parser {
    /// A parser for `source`. `complete` says that no more lines can follow.
    pub fn new(source: &str, complete: bool) -> Parser {
        Parser {
            src: source.chars().collect(),
            pos: 0,
            line: 1,
            depth: 0,
            heredocs: Vec::new(),
            aliases: BTreeMap::new(),
            active: Vec::new(),
            blank_ends: Vec::new(),
            alias_uses: 0,
            complete,
        }
    }

    /// Count lines from `line` instead of 1.
    pub fn set_line(&mut self, line: u32) {
        self.line = line;
    }

    /// The current line.
    pub fn line(&self) -> u32 {
        self.line
    }

    /// The next complete command: everything up to the end of a line. `None`
    /// at the end of the input.
    pub fn next_command(&mut self, aliases: &BTreeMap<String, String>) -> Result<Option<Program>> {
        if self.aliases != *aliases {
            self.aliases = aliases.clone();
        }
        self.alias_uses = 0;
        self.active.clear();
        self.blank_ends.clear();
        loop {
            self.skip_blank();
            match self.peek() {
                None => {
                    self.finish_heredocs()?;
                    return Ok(None);
                }
                Some('\n') => self.newline()?,
                _ => break,
            }
        }
        let mut program = Program::default();
        loop {
            let mut item = Item {
                list: self.and_or()?,
                background: false,
            };
            self.skip_blank();
            let mut separated = false;
            if self.peek_op() == Some(";") {
                self.pos += 1;
                separated = true;
            } else if self.peek_op() == Some("&") {
                self.pos += 1;
                item.background = true;
                separated = true;
            }
            program.items.push(item);
            self.skip_blank();
            match self.peek() {
                None => {
                    self.finish_heredocs()?;
                    break;
                }
                Some('\n') => {
                    self.newline()?;
                    break;
                }
                _ if separated => {}
                _ => return Err(self.unexpected()),
            }
        }
        Ok(Some(program))
    }

    /// Everything that is left, as one program.
    pub fn parse_all(&mut self, aliases: &BTreeMap<String, String>) -> Result<Program> {
        let mut all = Program::default();
        while let Some(p) = self.next_command(aliases)? {
            all.items.extend(p.items);
        }
        Ok(all)
    }

    // Characters

    fn peek(&mut self) -> Option<char> {
        // A backslash at the end of a line joins it with the next one.
        while self.src.get(self.pos) == Some(&'\\') && self.src.get(self.pos + 1) == Some(&'\n') {
            self.pos += 2;
            self.line += 1;
        }
        self.src.get(self.pos).copied()
    }

    fn peek_at(&self, offset: usize) -> Option<char> {
        self.src.get(self.pos + offset).copied()
    }

    /// Take the next character, without joining lines.
    fn take(&mut self) -> Option<char> {
        let c = self.src.get(self.pos).copied()?;
        self.pos += 1;
        if c == '\n' {
            self.line += 1;
        }
        Some(c)
    }

    fn skip_blank(&mut self) {
        loop {
            match self.peek() {
                Some(' ' | '\t' | '\r') => self.pos += 1,
                Some('#') => {
                    while !matches!(self.src.get(self.pos), None | Some('\n')) {
                        self.pos += 1;
                    }
                }
                _ => return,
            }
        }
    }

    fn error(&self, message: &str) -> ParseError {
        ParseError {
            line: self.line,
            message: message.into(),
            incomplete: false,
        }
    }

    fn eof(&self, what: &str) -> ParseError {
        ParseError {
            line: self.line,
            message: format!("syntax error: unexpected end of file, expected {what}"),
            incomplete: true,
        }
    }

    fn unexpected(&mut self) -> ParseError {
        let token = match self.peek_op() {
            Some(op) => op.to_string(),
            None => match self.peek() {
                None => return self.eof("a command"),
                Some('\n') => "newline".into(),
                Some(_) => {
                    let word = self.plain_word().unwrap_or_default();
                    if word.is_empty() {
                        self.src[self.pos].to_string()
                    } else {
                        word
                    }
                }
            },
        };
        self.error(&format!("syntax error near unexpected token `{token}'"))
    }

    /// The operator at the current position.
    fn peek_op(&mut self) -> Option<&'static str> {
        const OPS: &[&str] = &[
            ";;&", "&>>", "<<<", "<<-", ";;", ";&", "&&", "||", "|&", "&>", "<<", ">>", "<&", ">&",
            "<>", ">|", ";", "&", "|", "(", ")", "<", ">",
        ];
        self.peek()?;
        OPS.iter()
            .find(|op| {
                op.chars()
                    .enumerate()
                    .all(|(i, c)| self.peek_at(i) == Some(c))
            })
            .copied()
    }

    fn eat_op(&mut self, op: &str) -> bool {
        self.skip_blank();
        if self.peek_op() == Some(op) {
            self.pos += op.len();
            true
        } else {
            false
        }
    }

    /// The word at the current position if nothing in it is quoted or expanded.
    fn plain_word(&mut self) -> Option<String> {
        self.peek()?;
        let mut out = String::new();
        let mut at = self.pos;
        while let Some(&c) = self.src.get(at) {
            if c == '\\' && self.src.get(at + 1) == Some(&'\n') {
                at += 2;
                continue;
            }
            if is_meta(c) || c == '\r' {
                break;
            }
            if matches!(c, '\'' | '"' | '\\' | '$' | '`') {
                return None;
            }
            out.push(c);
            at += 1;
        }
        (!out.is_empty()).then_some(out)
    }

    /// Step over `word`, which `plain_word` has just returned.
    fn skip_word(&mut self, word: &str) {
        for _ in word.chars() {
            self.peek();
            self.pos += 1;
        }
    }

    fn eat_keyword(&mut self, keyword: &str) -> bool {
        self.skip_blank();
        if self.plain_word().as_deref() == Some(keyword) {
            self.skip_word(keyword);
            true
        } else {
            false
        }
    }

    fn expect_keyword(&mut self, keyword: &str) -> Result<()> {
        if self.eat_keyword(keyword) {
            Ok(())
        } else if self.peek().is_none() {
            Err(self.eof(&format!("`{keyword}'")))
        } else {
            Err(self.unexpected())
        }
    }

    fn expect_op(&mut self, op: &str) -> Result<()> {
        if self.eat_op(op) {
            Ok(())
        } else if self.peek().is_none() {
            Err(self.eof(&format!("`{op}'")))
        } else {
            Err(self.unexpected())
        }
    }

    /// Consume a newline and the here documents that were waiting for it.
    fn newline(&mut self) -> Result<()> {
        if self.peek() == Some('\n') {
            self.take();
        }
        let waiting = core::mem::take(&mut self.heredocs);
        for doc in waiting {
            self.read_heredoc(doc)?;
        }
        Ok(())
    }

    fn finish_heredocs(&mut self) -> Result<()> {
        if self.heredocs.is_empty() {
            return Ok(());
        }
        if !self.complete {
            return Err(self.eof("a here document"));
        }
        let waiting = core::mem::take(&mut self.heredocs);
        for doc in waiting {
            self.read_heredoc(doc)?;
        }
        Ok(())
    }

    fn read_heredoc(&mut self, doc: HereDoc) -> Result<()> {
        let first_line = self.line;
        let mut body = String::new();
        loop {
            if self.pos >= self.src.len() {
                if !self.complete {
                    return Err(self.eof(&format!("`{}'", doc.delimiter)));
                }
                break;
            }
            let mut line = String::new();
            let mut ended_by_newline = false;
            while let Some(c) = self.take() {
                if c == '\n' {
                    ended_by_newline = true;
                    break;
                }
                line.push(c);
            }
            let line = if doc.strip_tabs {
                line.trim_start_matches('\t')
            } else {
                &line
            };
            if line == doc.delimiter {
                // Without the newline more text might still be added to it.
                if ended_by_newline || self.complete {
                    break;
                }
            }
            body.push_str(line);
            body.push('\n');
        }
        let word = if doc.quoted {
            Word {
                parts: vec![Part::Quoted(body)],
            }
        } else {
            let mut sub = Parser::new(&body, true);
            sub.line = first_line;
            sub.depth = self.depth;
            sub.expanding_text()?
        };
        // Each body is filled exactly once.
        let _ = doc.body.set(word);
        Ok(())
    }

    /// Text in which only `$`, backquotes and backslashes are special, as in a
    /// here document.
    pub fn expanding_text(&mut self) -> Result<Word> {
        let mut parts = Vec::new();
        while let Some(c) = self.src.get(self.pos).copied() {
            match c {
                '\\' => {
                    self.pos += 1;
                    match self.src.get(self.pos).copied() {
                        Some(n @ ('$' | '`' | '\\')) => {
                            self.pos += 1;
                            push_quoted(&mut parts, n);
                        }
                        Some('\n') => {
                            self.take();
                        }
                        _ => push_quoted(&mut parts, '\\'),
                    }
                }
                '$' => self.dollar(&mut parts, Quoting::Double)?,
                '`' => self.backquote(&mut parts, true)?,
                _ => {
                    self.take();
                    push_quoted(&mut parts, c);
                }
            }
        }
        Ok(Word {
            parts: vec![Part::Double(parts)],
        })
    }

    // Commands

    fn enter(&mut self) -> Result<()> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(self.error("syntax error: commands are nested too deeply"));
        }
        Ok(())
    }

    fn linebreak(&mut self) -> Result<()> {
        loop {
            self.skip_blank();
            if self.peek() == Some('\n') {
                self.newline()?;
            } else {
                return Ok(());
            }
        }
    }

    fn at_end_of_list(&mut self, ends: &[&str]) -> bool {
        if let Some(op) = self.peek_op()
            && matches!(op, ")" | ";;" | ";&" | ";;&")
        {
            return true;
        }
        match self.plain_word() {
            Some(w) => ends.contains(&w.as_str()),
            None => false,
        }
    }

    /// The commands inside a compound command, up to one of `ends`.
    fn compound_list(&mut self, ends: &[&str]) -> Result<Program> {
        let mut program = Program::default();
        loop {
            self.linebreak()?;
            if self.peek().is_none() || self.at_end_of_list(ends) {
                break;
            }
            let mut item = Item {
                list: self.and_or()?,
                background: false,
            };
            self.skip_blank();
            let separated = match self.peek_op() {
                Some(";") => {
                    self.pos += 1;
                    true
                }
                Some("&") => {
                    self.pos += 1;
                    item.background = true;
                    true
                }
                _ => self.peek() == Some('\n'),
            };
            program.items.push(item);
            if !separated {
                break;
            }
        }
        Ok(program)
    }

    /// Like [`Self::compound_list`] but at least one command is needed.
    fn required_list(&mut self, ends: &[&str]) -> Result<Program> {
        let program = self.compound_list(ends)?;
        if program.items.is_empty() {
            return Err(self.unexpected());
        }
        Ok(program)
    }

    fn text_from(&self, start: usize) -> String {
        let end = self.pos.min(self.src.len());
        let text: String = self.src[start.min(end)..end].iter().collect();
        text.trim().into()
    }

    fn and_or(&mut self) -> Result<AndOr> {
        self.skip_blank();
        let start = self.pos;
        let first = self.pipeline()?;
        let mut rest = Vec::new();
        loop {
            self.skip_blank();
            let and = match self.peek_op() {
                Some("&&") => true,
                Some("||") => false,
                _ => break,
            };
            self.pos += 2;
            self.linebreak()?;
            rest.push((and, self.pipeline()?));
        }
        let text = self.text_from(start);
        Ok(AndOr { first, rest, text })
    }

    fn pipeline(&mut self) -> Result<Pipeline> {
        self.expand_alias();
        self.skip_blank();
        let start = self.pos;
        let mut pipeline = Pipeline::default();
        loop {
            if self.eat_keyword("time") {
                pipeline.timed = true;
                self.eat_keyword("-p");
            } else if self.eat_keyword("!") {
                pipeline.negate = !pipeline.negate;
            } else {
                break;
            }
            self.expand_alias();
        }
        self.skip_blank();
        if (pipeline.timed || pipeline.negate)
            && (matches!(self.peek(), None | Some('\n')) || matches!(self.peek_op(), Some(";")))
        {
            return Ok(pipeline);
        }
        loop {
            let command = self.command()?;
            pipeline.commands.push(command);
            self.skip_blank();
            match self.peek_op() {
                Some("|") => {
                    self.pos += 1;
                }
                Some("|&") => {
                    self.pos += 2;
                    if let Some(last) = pipeline.commands.last_mut() {
                        add_redirect(last, 2, RedirKind::DupOut, "1");
                    }
                }
                _ => break,
            }
            self.linebreak()?;
        }
        pipeline.text = self.text_from(start);
        Ok(pipeline)
    }

    /// Replace the word at the current position if it is an alias.
    fn expand_alias(&mut self) {
        loop {
            self.skip_blank();
            let Some(word) = self.plain_word() else {
                return;
            };
            if KEYWORDS.contains(&word.as_str()) {
                return;
            }
            let Some(value) = self.aliases.get(&word) else {
                return;
            };
            let here = self.pos;
            if self.active.iter().any(|(n, end)| *n == word && here < *end)
                || self.alias_uses >= MAX_ALIAS_USES
                || self.src.len() + value.len() > MAX_SOURCE
            {
                return;
            }
            self.alias_uses += 1;
            let value: Vec<char> = value.chars().collect();
            // The word may span joined lines, find where it really ends.
            self.skip_word(&word);
            let end = self.pos;
            let new_end = here + value.len();
            let shift = |p: usize| {
                if p >= end { p - end + new_end } else { p }
            };
            for (_, e) in &mut self.active {
                *e = shift(*e);
            }
            for e in &mut self.blank_ends {
                *e = shift(*e);
            }
            if value.last().is_some_and(|&c| c == ' ' || c == '\t') {
                self.blank_ends.push(new_end);
            }
            self.src.splice(here..end, value);
            self.pos = here;
            self.active.push((word, new_end));
        }
    }

    /// True if an alias that ends in a blank stands right before this position.
    fn follows_blank_alias(&mut self) -> bool {
        self.skip_blank();
        let here = self.pos;
        self.blank_ends
            .iter()
            .any(|&end| end <= here && self.src[end..here].iter().all(|&c| c == ' ' || c == '\t'))
    }

    fn command(&mut self) -> Result<Command> {
        self.enter()?;
        let command = self.command_inner();
        self.depth -= 1;
        command
    }

    fn command_inner(&mut self) -> Result<Command> {
        self.expand_alias();
        self.skip_blank();
        let line = self.line;
        let body = if self.peek_op() == Some("(") {
            if self.peek_at(1) == Some('(')
                && let Some(expr) = self.arithmetic_block(2)?
            {
                Compound::Arith(expr)
            } else {
                self.pos += 1;
                let list = self.required_list(&[])?;
                self.expect_op(")")?;
                Compound::Subshell(list)
            }
        } else {
            match self.plain_word().as_deref() {
                Some("{") => {
                    self.skip_word("{");
                    let list = self.required_list(&["}"])?;
                    self.expect_keyword("}")?;
                    Compound::Group(list)
                }
                Some("if") => {
                    self.skip_word("if");
                    self.if_clause()?
                }
                Some(word @ ("while" | "until")) => {
                    let until = word == "until";
                    self.skip_word(word);
                    let condition = self.required_list(&["do"])?;
                    let body = self.do_group()?;
                    Compound::Loop {
                        until,
                        condition,
                        body,
                    }
                }
                Some("for") => {
                    self.skip_word("for");
                    self.for_clause()?
                }
                Some("case") => {
                    self.skip_word("case");
                    self.case_clause()?
                }
                Some("[[") => {
                    self.skip_word("[[");
                    let cond = self.cond_or()?;
                    self.linebreak()?;
                    self.expect_keyword("]]")?;
                    Compound::Cond(cond)
                }
                Some("function") => {
                    let start = self.pos;
                    self.skip_word("function");
                    self.skip_blank();
                    let Some(name) = self.plain_word() else {
                        return Err(self.unexpected());
                    };
                    self.skip_word(&name);
                    if self.eat_op("(") {
                        self.expect_op(")")?;
                    }
                    return self.function_body(name, start);
                }
                Some(
                    word @ ("then" | "else" | "elif" | "fi" | "do" | "done" | "esac" | "}" | "in"),
                ) => {
                    let word = word.to_string();
                    return Err(self.error(&format!("syntax error near unexpected token `{word}'")));
                }
                Some(word @ ("select" | "coproc")) => {
                    let word = word.to_string();
                    return Err(self.error(&format!("syntax error: `{word}' is not supported")));
                }
                _ => return self.simple_command(),
            }
        };
        let mut redirects = Vec::new();
        while let Some(r) = self.redirect()? {
            redirects.push(r);
        }
        Ok(Command::Compound {
            line,
            body: Box::new(body),
            redirects,
        })
    }

    fn function_body(&mut self, name: String, start: usize) -> Result<Command> {
        self.linebreak()?;
        if self.peek().is_none() {
            return Err(self.eof("a function body"));
        }
        let body = self.command()?;
        if !matches!(body, Command::Compound { .. }) {
            return Err(self.error(&format!(
                "syntax error: the body of function {name} is not a compound command"
            )));
        }
        let source = self.text_from(start);
        Ok(Command::Function(Rc::new(Function { name, body, source })))
    }

    fn do_group(&mut self) -> Result<Program> {
        self.linebreak()?;
        self.expect_keyword("do")?;
        let body = self.required_list(&["done"])?;
        self.expect_keyword("done")?;
        Ok(body)
    }

    fn if_clause(&mut self) -> Result<Compound> {
        let mut branches = Vec::new();
        loop {
            let condition = self.required_list(&["then"])?;
            self.expect_keyword("then")?;
            let body = self.required_list(&["elif", "else", "fi"])?;
            branches.push((condition, body));
            if !self.eat_keyword("elif") {
                break;
            }
        }
        let otherwise = if self.eat_keyword("else") {
            Some(self.required_list(&["fi"])?)
        } else {
            None
        };
        self.expect_keyword("fi")?;
        Ok(Compound::If {
            branches,
            otherwise,
        })
    }

    fn for_clause(&mut self) -> Result<Compound> {
        self.skip_blank();
        if self.peek() == Some('(') && self.peek_at(1) == Some('(') {
            self.pos += 2;
            let mut fields = Vec::new();
            let mut current = String::new();
            let mut depth = 0u32;
            loop {
                let Some(c) = self.take() else {
                    return Err(self.eof("`))'"));
                };
                match c {
                    '(' => depth += 1,
                    ')' if depth == 0 => {
                        if self.take() != Some(')') {
                            return Err(self.error("syntax error: expected `))'"));
                        }
                        break;
                    }
                    ')' => depth -= 1,
                    ';' if depth == 0 => {
                        fields.push(core::mem::take(&mut current));
                        continue;
                    }
                    _ => {}
                }
                current.push(c);
            }
            fields.push(current);
            let [init, condition, step] = fields.as_slice() else {
                return Err(self.error("syntax error: `for ((' needs three expressions"));
            };
            let (init, condition, step) = (
                self.text_word(init)?,
                self.text_word(condition)?,
                self.text_word(step)?,
            );
            self.skip_blank();
            if self.peek_op() == Some(";") {
                self.pos += 1;
            }
            let body = self.loop_body()?;
            return Ok(Compound::ForArith {
                init,
                condition,
                step,
                body,
            });
        }
        let Some(name) = self.plain_word() else {
            return Err(self.unexpected());
        };
        if !is_name(&name) {
            return Err(self.error(&format!("`{name}': not a valid identifier")));
        }
        self.skip_word(&name);
        self.linebreak()?;
        let mut words = None;
        if self.eat_keyword("in") {
            let mut list = Vec::new();
            loop {
                self.skip_blank();
                match self.peek() {
                    None | Some('\n' | ';') => break,
                    Some(c) if is_meta(c) => return Err(self.unexpected()),
                    _ => list.push(self.word()?),
                }
            }
            words = Some(list);
        }
        self.skip_blank();
        if self.peek_op() == Some(";") {
            self.pos += 1;
        }
        let body = self.loop_body()?;
        Ok(Compound::For { name, words, body })
    }

    /// `do ... done`, or a brace group as `for` also accepts.
    fn loop_body(&mut self) -> Result<Program> {
        self.linebreak()?;
        if self.eat_keyword("{") {
            let body = self.required_list(&["}"])?;
            self.expect_keyword("}")?;
            Ok(body)
        } else {
            self.do_group()
        }
    }

    fn case_clause(&mut self) -> Result<Compound> {
        self.skip_blank();
        if self.peek().is_none() {
            return Err(self.eof("a word"));
        }
        let word = self.word()?;
        if word.parts.is_empty() {
            return Err(self.unexpected());
        }
        self.linebreak()?;
        self.expect_keyword("in")?;
        let mut arms = Vec::new();
        loop {
            self.linebreak()?;
            if self.eat_keyword("esac") {
                break;
            }
            if self.peek().is_none() {
                return Err(self.eof("`esac'"));
            }
            self.eat_op("(");
            let mut patterns = Vec::new();
            loop {
                self.skip_blank();
                let pattern = self.word()?;
                if pattern.parts.is_empty() {
                    return Err(self.unexpected());
                }
                patterns.push(pattern);
                if !self.eat_op("|") {
                    break;
                }
            }
            self.expect_op(")")?;
            let body = self.compound_list(&["esac"])?;
            self.linebreak()?;
            let end = if self.eat_op(";;&") {
                CaseEnd::Continue
            } else if self.eat_op(";;") {
                CaseEnd::Break
            } else if self.eat_op(";&") {
                CaseEnd::FallThrough
            } else {
                self.expect_keyword("esac")?;
                arms.push(CaseArm {
                    patterns,
                    body,
                    end: CaseEnd::Break,
                });
                break;
            };
            arms.push(CaseArm {
                patterns,
                body,
                end,
            });
        }
        Ok(Compound::Case { word, arms })
    }

    fn cond_or(&mut self) -> Result<Cond> {
        let mut left = self.cond_and()?;
        let mut count = 0;
        loop {
            self.linebreak()?;
            if !self.eat_op("||") {
                return Ok(left);
            }
            // Each operator deepens the tree.
            count += 1;
            if count > MAX_DEPTH {
                return Err(self.error("syntax error: the condition is too long"));
            }
            left = Cond::Or(Box::new(left), Box::new(self.cond_and()?));
        }
    }

    fn cond_and(&mut self) -> Result<Cond> {
        let mut left = self.cond_not()?;
        let mut count = 0;
        loop {
            self.linebreak()?;
            if !self.eat_op("&&") {
                return Ok(left);
            }
            count += 1;
            if count > MAX_DEPTH {
                return Err(self.error("syntax error: the condition is too long"));
            }
            left = Cond::And(Box::new(left), Box::new(self.cond_not()?));
        }
    }

    fn cond_not(&mut self) -> Result<Cond> {
        self.enter()?;
        self.linebreak()?;
        let result = if self.eat_keyword("!") {
            self.cond_not().map(|c| Cond::Not(Box::new(c)))
        } else {
            self.cond_primary()
        };
        self.depth -= 1;
        result
    }

    fn cond_word(&mut self) -> Result<Word> {
        self.skip_blank();
        if self.peek().is_none() {
            return Err(self.eof("`]]'"));
        }
        let word = self.word()?;
        if word.parts.is_empty() {
            return Err(self.unexpected());
        }
        Ok(word)
    }

    fn binary_cond_op(&mut self) -> Option<String> {
        self.skip_blank();
        if let Some(op @ ("<" | ">")) = self.peek_op() {
            return Some(op.into());
        }
        let word = self.plain_word()?;
        const OPS: &[&str] = &[
            "==", "=", "!=", "=~", "-eq", "-ne", "-lt", "-le", "-gt", "-ge", "-nt", "-ot", "-ef",
        ];
        OPS.contains(&word.as_str()).then_some(word)
    }

    fn cond_primary(&mut self) -> Result<Cond> {
        if self.eat_op("(") {
            let inner = self.cond_or()?;
            self.expect_op(")")?;
            return Ok(inner);
        }
        self.skip_blank();
        const UNARY: &str = "abcdefghknoprstuvwxzGLNORS";
        if let Some(word) = self.plain_word()
            && word.len() == 2
            && word.starts_with('-')
            && UNARY.contains(&word[1..])
        {
            let start = (self.pos, self.line);
            self.skip_word(&word);
            self.skip_blank();
            let next = self.plain_word();
            // `[[ -n ]]` and `[[ -f == x ]]` treat the word as text.
            if next.as_deref() != Some("]]") && self.binary_cond_op().is_none() {
                let operand = self.cond_word()?;
                return Ok(Cond::Unary(word, operand));
            }
            (self.pos, self.line) = start;
        }
        let left = self.cond_word()?;
        if left.as_literal() == Some("]]") {
            return Err(self.error("syntax error near unexpected token `]]'"));
        }
        let Some(op) = self.binary_cond_op() else {
            return Ok(Cond::Word(left));
        };
        self.skip_word(&op);
        self.skip_blank();
        let right = if op == "=~" {
            self.regex_word()?
        } else {
            self.cond_word()?
        };
        Ok(Cond::Binary(left, op, right))
    }

    /// The right side of `=~`: parentheses and `|` belong to it.
    fn regex_word(&mut self) -> Result<Word> {
        let mut parts = Vec::new();
        let mut open = 0u32;
        loop {
            match self.peek() {
                None => break,
                Some(' ' | '\t' | '\n') if open == 0 => break,
                Some(c @ ('(' | ')' | '|' | ' ' | '\t' | '<' | '>' | ';' | '&')) => {
                    if c == ')' && open == 0 {
                        break;
                    }
                    if c == '(' {
                        open += 1;
                    } else if c == ')' {
                        open -= 1;
                    } else if open == 0 && c != '|' {
                        break;
                    }
                    self.pos += 1;
                    push_lit(&mut parts, c);
                }
                Some(_) => self.word_piece(&mut parts)?,
            }
        }
        if parts.is_empty() {
            return Err(self.unexpected());
        }
        Ok(Word { parts })
    }

    // Simple commands and redirections

    fn redirect(&mut self) -> Result<Option<Redirect>> {
        self.skip_blank();
        let start = (self.pos, self.line);
        let mut fd = None;
        let mut digits = 0;
        while self.peek_at(digits).is_some_and(|c| c.is_ascii_digit()) {
            digits += 1;
        }
        if digits > 0 && matches!(self.peek_at(digits), Some('<' | '>')) {
            let text: String = self.src[self.pos..self.pos + digits].iter().collect();
            match text.parse::<i32>() {
                Ok(n) if n < 1024 => fd = Some(n),
                _ => return Err(self.error(&format!("{text}: bad file descriptor"))),
            }
            self.pos += digits;
        }
        if matches!(self.peek(), Some('<' | '>')) && self.peek_at(1) == Some('(') {
            return Err(self.error("syntax error: process substitution is not supported"));
        }
        let (kind, strip) = match self.peek_op() {
            Some("<") => (RedirKind::Read, false),
            Some(">") => (RedirKind::Write, false),
            Some(">|") => (RedirKind::Clobber, false),
            Some(">>") => (RedirKind::Append, false),
            Some("<>") => (RedirKind::ReadWrite, false),
            Some("<&") => (RedirKind::DupIn, false),
            Some(">&") => (RedirKind::DupOut, false),
            Some("<<") => (RedirKind::HereDoc, false),
            Some("<<-") => (RedirKind::HereDoc, true),
            Some("<<<") => (RedirKind::HereString, false),
            Some("&>") => (RedirKind::Both, false),
            Some("&>>") => (RedirKind::BothAppend, false),
            _ => {
                (self.pos, self.line) = start;
                return Ok(None);
            }
        };
        if let Some(op) = self.peek_op() {
            self.pos += op.len();
        }
        self.skip_blank();
        if self.peek().is_none() {
            return Err(self.eof("a word"));
        }
        let target = self.word()?;
        if target.parts.is_empty() {
            return Err(self.unexpected());
        }
        let body = Rc::new(OnceCell::new());
        if kind == RedirKind::HereDoc {
            let quoted = target.parts.iter().any(|p| !matches!(p, Part::Lit(_)));
            let Some(delimiter) = delimiter_text(&target) else {
                return Err(self.error("syntax error: bad here document delimiter"));
            };
            self.heredocs.push(HereDoc {
                delimiter,
                quoted,
                strip_tabs: strip,
                body: body.clone(),
            });
        }
        Ok(Some(Redirect {
            fd,
            kind,
            target,
            body,
        }))
    }

    /// The length of `name`, `name[...]` before `=` or `+=`, if the text here
    /// is an assignment.
    fn assignment_ahead(&self) -> Option<(usize, usize)> {
        let mut n = 0;
        if !self.peek_at(0).is_some_and(is_name_start) {
            return None;
        }
        while self.peek_at(n).is_some_and(is_name_char) {
            n += 1;
        }
        let name_len = n;
        if self.peek_at(n) == Some('[') {
            let mut depth = 0u32;
            loop {
                match self.peek_at(n)? {
                    '[' => depth += 1,
                    ']' => {
                        depth -= 1;
                        if depth == 0 {
                            n += 1;
                            break;
                        }
                    }
                    '\n' => return None,
                    _ => {}
                }
                n += 1;
            }
        }
        match (self.peek_at(n), self.peek_at(n + 1)) {
            (Some('='), _) | (Some('+'), Some('=')) => Some((name_len, n)),
            _ => None,
        }
    }

    fn assignment(&mut self) -> Result<Option<Assign>> {
        self.peek();
        let Some((name_len, head_len)) = self.assignment_ahead() else {
            return Ok(None);
        };
        let name: String = self.src[self.pos..self.pos + name_len].iter().collect();
        let index = if head_len > name_len {
            let inner: String = self.src[self.pos + name_len + 1..self.pos + head_len - 1]
                .iter()
                .collect();
            Some(self.text_word(&inner)?)
        } else {
            None
        };
        self.pos += head_len;
        let append = self.peek_at(0) == Some('+');
        self.pos += if append { 2 } else { 1 };
        let value = if self.peek() == Some('(') && index.is_none() {
            self.pos += 1;
            let mut elements = Vec::new();
            loop {
                self.linebreak()?;
                match self.peek() {
                    None => return Err(self.eof("`)'")),
                    Some(')') => {
                        self.pos += 1;
                        break;
                    }
                    Some(c) if is_meta(c) => return Err(self.unexpected()),
                    _ => {}
                }
                let mut key = None;
                if self.peek() == Some('[') {
                    let mut n = 1;
                    while !matches!(self.peek_at(n), None | Some(']' | '\n')) {
                        n += 1;
                    }
                    if self.peek_at(n) == Some(']') && self.peek_at(n + 1) == Some('=') {
                        let inner: String = self.src[self.pos + 1..self.pos + n].iter().collect();
                        key = Some(self.text_word(&inner)?);
                        self.pos += n + 2;
                    }
                }
                elements.push((key, self.word()?));
            }
            AssignValue::Array(elements)
        } else {
            AssignValue::Scalar(self.word()?)
        };
        Ok(Some(Assign {
            name,
            index,
            append,
            value,
        }))
    }

    fn simple_command(&mut self) -> Result<Command> {
        self.skip_blank();
        let start = self.pos;
        let mut command = Simple {
            line: self.line,
            ..Simple::default()
        };
        let mut declaration = false;
        loop {
            if let Some(r) = self.redirect()? {
                command.redirects.push(r);
                continue;
            }
            self.skip_blank();
            match self.peek() {
                None | Some('\n' | ';' | '&' | '|' | ')') => break,
                Some('(') => {
                    // `name()` begins a function definition.
                    if command.args.len() == 1
                        && command.assigns.is_empty()
                        && command.redirects.is_empty()
                        && let Some(Arg::Word(w)) = command.args.first()
                        && let Some(name) = w.as_literal()
                    {
                        let name = name.to_string();
                        self.pos += 1;
                        self.expect_op(")")?;
                        return self.function_body(name, start);
                    }
                    return Err(self.unexpected());
                }
                _ => {}
            }
            if command.args.is_empty() {
                if let Some(a) = self.assignment()? {
                    command.assigns.push(a);
                    continue;
                }
                self.expand_alias();
                if matches!(
                    self.peek(),
                    None | Some('\n' | ';' | '&' | '|' | '(' | ')' | '<' | '>')
                ) {
                    continue;
                }
            } else {
                if declaration && let Some(a) = self.assignment()? {
                    command.args.push(Arg::Assign(a));
                    continue;
                }
                if !self.blank_ends.is_empty() && self.follows_blank_alias() {
                    self.expand_alias();
                }
            }
            let word = self.word()?;
            if word.parts.is_empty() {
                return Err(self.unexpected());
            }
            if command.args.is_empty() {
                declaration = matches!(
                    word.as_literal(),
                    Some("export" | "readonly" | "local" | "declare" | "typeset")
                );
            }
            command.args.push(Arg::Word(word));
        }
        if command.args.is_empty() && command.assigns.is_empty() && command.redirects.is_empty() {
            return Err(self.unexpected());
        }
        Ok(Command::Simple(command))
    }

    // Words

    /// A word up to the next blank or operator. Empty if there is none.
    fn word(&mut self) -> Result<Word> {
        let mut parts = Vec::new();
        while let Some(c) = self.peek() {
            if is_meta(c) || c == '\r' {
                break;
            }
            self.word_piece(&mut parts)?;
        }
        Ok(Word { parts })
    }

    /// One character, quoted string or expansion of an unquoted word.
    fn word_piece(&mut self, parts: &mut Vec<Part>) -> Result<()> {
        match self.peek() {
            Some('\\') => {
                self.pos += 1;
                match self.take() {
                    Some(c) => push_quoted(parts, c),
                    None => {
                        if !self.complete {
                            return Err(self.eof("a character after `\\'"));
                        }
                        push_quoted(parts, '\\');
                    }
                }
            }
            Some('\'') => {
                self.pos += 1;
                let mut text = String::new();
                loop {
                    match self.take() {
                        Some('\'') => break,
                        Some(c) => text.push(c),
                        None => return Err(self.eof("`''")),
                    }
                }
                match parts.last_mut() {
                    Some(Part::Quoted(t)) => t.push_str(&text),
                    _ => parts.push(Part::Quoted(text)),
                }
            }
            Some('"') => {
                self.pos += 1;
                let inner = self.double_quoted()?;
                parts.push(Part::Double(inner));
            }
            Some('$') => self.dollar(parts, Quoting::Normal)?,
            Some('`') => self.backquote(parts, false)?,
            Some(c) => {
                self.take();
                push_lit(parts, c);
            }
            None => {}
        }
        Ok(())
    }

    /// After the opening quote of a double quoted string.
    fn double_quoted(&mut self) -> Result<Vec<Part>> {
        let mut parts = Vec::new();
        loop {
            match self.src.get(self.pos).copied() {
                None => return Err(self.eof("`\"'")),
                Some('"') => {
                    self.pos += 1;
                    return Ok(parts);
                }
                Some('\\') => {
                    self.pos += 1;
                    match self.src.get(self.pos).copied() {
                        Some(n @ ('$' | '`' | '"' | '\\')) => {
                            self.pos += 1;
                            push_quoted(&mut parts, n);
                        }
                        Some('\n') => {
                            self.take();
                        }
                        _ => push_quoted(&mut parts, '\\'),
                    }
                }
                Some('$') => self.dollar(&mut parts, Quoting::Double)?,
                Some('`') => self.backquote(&mut parts, true)?,
                Some(c) => {
                    self.take();
                    push_quoted(&mut parts, c);
                }
            }
        }
    }

    fn backquote(&mut self, parts: &mut Vec<Part>, in_double: bool) -> Result<()> {
        self.pos += 1;
        let line = self.line;
        let mut inner = String::new();
        loop {
            match self.take() {
                None => return Err(self.eof("``'")),
                Some('`') => break,
                Some('\\') => match self.src.get(self.pos).copied() {
                    Some(n @ ('$' | '`' | '\\')) => {
                        self.pos += 1;
                        inner.push(n);
                    }
                    Some('"') if in_double => {
                        self.pos += 1;
                        inner.push('"');
                    }
                    _ => inner.push('\\'),
                },
                Some(c) => inner.push(c),
            }
        }
        self.enter()?;
        let mut sub = Parser::new(&inner, true);
        sub.line = line;
        sub.depth = self.depth;
        let program = sub.parse_all(&self.aliases).map_err(|mut e| {
            e.incomplete = false;
            e
        });
        self.depth -= 1;
        parts.push(Part::Command(Rc::new(program?)));
        Ok(())
    }

    /// Text that is expanded like the inside of double quotes, such as an
    /// arithmetic expression.
    fn text_word(&mut self, text: &str) -> Result<Word> {
        self.enter()?;
        let mut sub = Parser::new(text, true);
        sub.line = self.line;
        sub.depth = self.depth;
        sub.aliases = self.aliases.clone();
        let mut parts = Vec::new();
        let mut result = Ok(());
        while let Some(c) = sub.src.get(sub.pos).copied() {
            result = match c {
                '$' => sub.dollar(&mut parts, Quoting::Double),
                '`' => sub.backquote(&mut parts, true),
                '"' => {
                    sub.pos += 1;
                    sub.double_quoted().map(|p| parts.extend(p))
                }
                '\\' => {
                    sub.pos += 1;
                    if let Some(n) = sub.take() {
                        push_quoted(&mut parts, n);
                    }
                    Ok(())
                }
                _ => {
                    sub.take();
                    push_quoted(&mut parts, c);
                    Ok(())
                }
            };
            if result.is_err() {
                break;
            }
        }
        self.depth -= 1;
        result?;
        Ok(Word {
            parts: vec![Part::Double(parts)],
        })
    }

    /// With the position on `((`: the expression up to the matching `))`, or
    /// `None` if this is not arithmetic.
    fn arithmetic_block(&mut self, skip: usize) -> Result<Option<Word>> {
        let mut at = self.pos + skip;
        let mut depth = 0u32;
        let mut quote = None;
        loop {
            let Some(&c) = self.src.get(at) else {
                if self.complete {
                    return Ok(None);
                }
                return Err(self.eof("`))'"));
            };
            if let Some(q) = quote {
                if c == q {
                    quote = None;
                }
            } else {
                match c {
                    '\'' | '"' => quote = Some(c),
                    '(' => depth += 1,
                    ')' if depth == 0 => {
                        if self.src.get(at + 1) != Some(&')') {
                            return Ok(None);
                        }
                        break;
                    }
                    ')' => depth -= 1,
                    '\\' => at += 1,
                    _ => {}
                }
            }
            at += 1;
        }
        let inner: String = self.src[self.pos + skip..at].iter().collect();
        let word = self.text_word(&inner)?;
        self.line += inner.matches('\n').count() as u32;
        self.pos = at + 2;
        Ok(Some(word))
    }

    /// With the position on `$`.
    fn dollar(&mut self, parts: &mut Vec<Part>, quoting: Quoting) -> Result<()> {
        self.enter()?;
        let result = self.dollar_inner(parts, quoting);
        self.depth -= 1;
        result
    }

    fn dollar_inner(&mut self, parts: &mut Vec<Part>, quoting: Quoting) -> Result<()> {
        self.pos += 1;
        let plain = |name: String| {
            Part::Param(Box::new(Param {
                name,
                index: None,
                length: false,
                indirect: false,
                op: ParamOp::Plain,
            }))
        };
        match self.peek() {
            Some('{') => {
                self.pos += 1;
                let param = self.braced(quoting)?;
                parts.push(Part::Param(Box::new(param)));
            }
            Some('(') => {
                if self.peek_at(1) == Some('(')
                    && let Some(expr) = self.arithmetic_block(2)?
                {
                    parts.push(Part::Arith(Box::new(expr)));
                    return Ok(());
                }
                self.pos += 1;
                let waiting = core::mem::take(&mut self.heredocs);
                let program = self.compound_list(&[]);
                let inner = core::mem::replace(&mut self.heredocs, waiting);
                let program = program?;
                self.expect_op(")")?;
                if !inner.is_empty() {
                    return Err(self.error("syntax error: unterminated here document"));
                }
                parts.push(Part::Command(Rc::new(program)));
            }
            Some('\'') if quoting == Quoting::Normal => {
                self.pos += 1;
                let text = self.ansi_string()?;
                parts.push(Part::Quoted(text));
            }
            // `$"..."` is a translated string in bash. There are no translations.
            Some('"') if quoting == Quoting::Normal => {}
            Some(c) if is_name_start(c) => {
                let mut name = String::new();
                while let Some(c) = self.peek().filter(|&c| is_name_char(c)) {
                    name.push(c);
                    self.pos += 1;
                }
                parts.push(plain(name));
            }
            Some(c @ ('0'..='9' | '@' | '*' | '#' | '?' | '-' | '$' | '!')) => {
                self.pos += 1;
                parts.push(plain(c.into()));
            }
            _ => {
                if quoting == Quoting::Double {
                    push_quoted(parts, '$');
                } else {
                    push_lit(parts, '$');
                }
            }
        }
        Ok(())
    }

    /// The escapes of `$'...'`, after the opening quote.
    fn ansi_string(&mut self) -> Result<String> {
        let mut raw = String::new();
        loop {
            match self.take() {
                None => return Err(self.eof("`''")),
                Some('\'') => break,
                Some('\\') => {
                    raw.push('\\');
                    match self.take() {
                        None => return Err(self.eof("`''")),
                        Some(c) => raw.push(c),
                    }
                }
                Some(c) => raw.push(c),
            }
        }
        Ok(crate::escape::decode(&raw, crate::escape::Style::Ansi).text_lossy())
    }

    fn name_or_special(&mut self) -> String {
        let mut name = String::new();
        match self.peek() {
            Some(c) if is_name_start(c) => {
                while let Some(c) = self.peek().filter(|&c| is_name_char(c)) {
                    name.push(c);
                    self.pos += 1;
                }
            }
            Some(c) if c.is_ascii_digit() => {
                while let Some(c) = self.peek().filter(char::is_ascii_digit) {
                    name.push(c);
                    self.pos += 1;
                }
            }
            Some(c @ ('@' | '*' | '#' | '?' | '-' | '$' | '!')) => {
                name.push(c);
                self.pos += 1;
            }
            _ => {}
        }
        name
    }

    fn bad_substitution(&mut self) -> ParseError {
        if self.peek().is_none() {
            self.eof("`}'")
        } else {
            self.error("bad substitution")
        }
    }

    /// The word after an operator in `${...}`, up to one of `stops`.
    fn brace_word(&mut self, stops: &[char], quoting: Quoting) -> Result<Word> {
        let mut parts = Vec::new();
        let mut questions = 0u32;
        loop {
            let Some(c) = self.peek() else {
                return Err(self.eof("`}'"));
            };
            if stops.contains(&c) {
                // In `${x:a?1:2}` the colon belongs to the conditional.
                if c == ':' && questions > 0 {
                    questions -= 1;
                } else {
                    break;
                }
            }
            if c == '?' && stops.contains(&':') {
                questions += 1;
            }
            if quoting == Quoting::Double {
                match c {
                    '\\' => {
                        self.pos += 1;
                        match self.src.get(self.pos).copied() {
                            Some(n @ ('$' | '`' | '"' | '\\' | '}')) => {
                                self.pos += 1;
                                push_quoted(&mut parts, n);
                            }
                            _ => push_quoted(&mut parts, '\\'),
                        }
                    }
                    '"' => {
                        self.pos += 1;
                        let inner = self.double_quoted()?;
                        parts.extend(inner);
                    }
                    '$' => self.dollar(&mut parts, Quoting::Double)?,
                    '`' => self.backquote(&mut parts, true)?,
                    _ => {
                        self.take();
                        push_quoted(&mut parts, c);
                    }
                }
            } else {
                self.word_piece(&mut parts)?;
            }
        }
        Ok(Word { parts })
    }

    /// After `${`.
    fn braced(&mut self, quoting: Quoting) -> Result<Param> {
        let mut param = Param {
            name: String::new(),
            index: None,
            length: false,
            indirect: false,
            op: ParamOp::Plain,
        };
        match (self.peek(), self.peek_at(1)) {
            (Some('#'), Some(next))
                if is_name_char(next) || matches!(next, '@' | '*' | '?' | '$' | '!') =>
            {
                param.length = true;
                self.pos += 1;
            }
            (Some('#'), Some('#' | '-')) if self.peek_at(2) == Some('}') => {
                param.length = true;
                self.pos += 1;
            }
            (Some('!'), Some(next)) if is_name_char(next) || matches!(next, '#' | '@' | '*') => {
                param.indirect = true;
                self.pos += 1;
            }
            _ => {}
        }
        param.name = self.name_or_special();
        if param.name.is_empty() {
            return Err(self.bad_substitution());
        }
        if self.peek() == Some('[') && is_name(&param.name) {
            self.pos += 1;
            if matches!(self.peek(), Some('@' | '*')) && self.peek_at(1) == Some(']') {
                param.index = Some(if self.peek() == Some('@') {
                    Index::At
                } else {
                    Index::Star
                });
                self.pos += 2;
            } else {
                let mut depth = 0u32;
                let mut inner = String::new();
                loop {
                    match self.take() {
                        None => return Err(self.eof("`]'")),
                        Some(']') if depth == 0 => break,
                        Some(c) => {
                            if c == '[' {
                                depth += 1;
                            } else if c == ']' {
                                depth -= 1;
                            }
                            inner.push(c);
                        }
                    }
                }
                param.index = Some(Index::Expr(self.text_word(&inner)?));
            }
        }
        // `${!a[@]}` lists the keys, `${!prefix*}` the names.
        if param.indirect
            && param.index.is_none()
            && matches!(self.peek(), Some('*' | '@'))
            && self.peek_at(1) == Some('}')
        {
            self.pos += 2;
            param.indirect = false;
            param.op = ParamOp::Names;
            return Ok(param);
        }
        let Some(c) = self.peek() else {
            return Err(self.eof("`}'"));
        };
        if c == '}' {
            self.pos += 1;
            return Ok(param);
        }
        if param.length {
            return Err(self.bad_substitution());
        }
        self.pos += 1;
        let close = ['}'];
        param.op = match c {
            ':' => match self.peek() {
                Some(op @ ('-' | '=' | '?' | '+')) => {
                    self.pos += 1;
                    let word = self.brace_word(&close, quoting)?;
                    value_op(op, true, word)
                }
                _ => {
                    let offset = self.brace_word(&[':', '}'], Quoting::Double)?;
                    let length = if self.peek() == Some(':') {
                        self.pos += 1;
                        Some(self.brace_word(&close, Quoting::Double)?)
                    } else {
                        None
                    };
                    ParamOp::Substring { offset, length }
                }
            },
            '-' | '=' | '?' | '+' => {
                let word = self.brace_word(&close, quoting)?;
                value_op(c, false, word)
            }
            '#' | '%' => {
                let longest = self.peek() == Some(c);
                if longest {
                    self.pos += 1;
                }
                ParamOp::Trim {
                    suffix: c == '%',
                    longest,
                    pattern: self.brace_word(&close, Quoting::Normal)?,
                }
            }
            '/' => {
                let mut all = false;
                let mut anchor = Anchor::None;
                match self.peek() {
                    Some('/') => all = true,
                    Some('#') => anchor = Anchor::Start,
                    Some('%') => anchor = Anchor::End,
                    _ => {}
                }
                if all || anchor != Anchor::None {
                    self.pos += 1;
                }
                let pattern = self.brace_word(&['/', '}'], Quoting::Normal)?;
                let replacement = if self.peek() == Some('/') {
                    self.pos += 1;
                    self.brace_word(&close, Quoting::Normal)?
                } else {
                    Word::default()
                };
                ParamOp::Replace {
                    all,
                    anchor,
                    pattern,
                    replacement,
                }
            }
            '^' | ',' => {
                let all = self.peek() == Some(c);
                if all {
                    self.pos += 1;
                }
                ParamOp::Case {
                    upper: c == '^',
                    all,
                    pattern: self.brace_word(&close, Quoting::Normal)?,
                }
            }
            '@' => match self.peek() {
                Some(t @ ('Q' | 'U' | 'L')) => {
                    self.pos += 1;
                    ParamOp::Transform(t)
                }
                _ => return Err(self.bad_substitution()),
            },
            _ => return Err(self.bad_substitution()),
        };
        if self.peek() != Some('}') {
            return Err(self.bad_substitution());
        }
        self.pos += 1;
        Ok(param)
    }
}

fn value_op(c: char, colon: bool, word: Word) -> ParamOp {
    match c {
        '-' => ParamOp::Default { colon, word },
        '=' => ParamOp::Assign { colon, word },
        '?' => ParamOp::Error { colon, word },
        _ => ParamOp::Alternate { colon, word },
    }
}

fn delimiter_text(word: &Word) -> Option<String> {
    let mut out = String::new();
    for part in &word.parts {
        match part {
            Part::Lit(t) | Part::Quoted(t) => out.push_str(t),
            Part::Double(inner) => {
                for p in inner {
                    match p {
                        Part::Quoted(t) => out.push_str(t),
                        _ => return None,
                    }
                }
            }
            // `<<$x` ends at a line that reads `$x`.
            Part::Param(p) if p.op == ParamOp::Plain && p.index.is_none() => {
                out.push('$');
                out.push_str(&p.name);
            }
            _ => return None,
        }
    }
    Some(out)
}

fn add_redirect(command: &mut Command, fd: i32, kind: RedirKind, target: &str) {
    let redirect = Redirect {
        fd: Some(fd),
        kind,
        target: Word::literal(target),
        body: Rc::new(OnceCell::new()),
    };
    match command {
        Command::Simple(s) => s.redirects.push(redirect),
        Command::Compound { redirects, .. } => redirects.push(redirect),
        Command::Function(_) => {}
    }
}

/// Parse a whole piece of text.
pub fn parse(source: &str) -> Result<Program> {
    Parser::new(source, true).parse_all(&BTreeMap::new())
}

/// True if more lines are needed to finish the command in `source`.
pub fn is_incomplete(source: &str, aliases: &BTreeMap<String, String>) -> bool {
    let mut parser = Parser::new(source, false);
    loop {
        match parser.next_command(aliases) {
            Ok(Some(_)) => {}
            Ok(None) => return false,
            Err(e) => return e.incomplete,
        }
    }
}

#[cfg(test)]
mod tests;
