//! Reading a pattern into a tree.

use alloc::boxed::Box;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;

use super::{Flags, MAX_DEPTH, MAX_GROUPS, MAX_REPEAT, RegexError};

/// A set of characters written in brackets or as `\d`, `\w`, `\s`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Perl {
    Digit,
    Word,
    Space,
}

pub(super) fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Posix {
    Alnum,
    Alpha,
    Blank,
    Cntrl,
    Digit,
    Graph,
    Lower,
    Print,
    Punct,
    Space,
    Upper,
    Xdigit,
}

impl Posix {
    fn from_name(name: &str) -> Option<Posix> {
        Some(match name {
            "alnum" => Posix::Alnum,
            "alpha" => Posix::Alpha,
            "blank" => Posix::Blank,
            "cntrl" => Posix::Cntrl,
            "digit" => Posix::Digit,
            "graph" => Posix::Graph,
            "lower" => Posix::Lower,
            "print" => Posix::Print,
            "punct" => Posix::Punct,
            "space" => Posix::Space,
            "upper" => Posix::Upper,
            "xdigit" => Posix::Xdigit,
            _ => return None,
        })
    }

    fn matches(self, c: char) -> bool {
        match self {
            Posix::Alnum => c.is_alphanumeric(),
            Posix::Alpha => c.is_alphabetic(),
            Posix::Blank => c == ' ' || c == '\t',
            Posix::Cntrl => c.is_control(),
            Posix::Digit => c.is_ascii_digit(),
            Posix::Graph => !c.is_whitespace() && !c.is_control(),
            Posix::Lower => c.is_lowercase(),
            Posix::Print => !c.is_control(),
            Posix::Punct => c.is_ascii_punctuation(),
            Posix::Space => c.is_whitespace(),
            Posix::Upper => c.is_uppercase(),
            Posix::Xdigit => c.is_ascii_hexdigit(),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Item {
    Range(char, char),
    Perl(Perl, bool),
    Posix(Posix, bool),
}

impl Item {
    fn matches(self, c: char) -> bool {
        match self {
            Item::Range(a, b) => a <= c && c <= b,
            Item::Perl(kind, negated) => {
                let is = match kind {
                    Perl::Digit => c.is_ascii_digit(),
                    Perl::Word => is_word(c),
                    Perl::Space => c.is_whitespace(),
                };
                is != negated
            }
            Item::Posix(kind, negated) => kind.matches(c) != negated,
        }
    }
}

/// A set of characters. The ranges are sorted and apart, so that a long class
/// costs little more than a short one.
#[derive(Debug)]
pub(super) struct Class {
    negated: bool,
    fold: bool,
    ranges: Vec<(char, char)>,
    sets: Vec<Item>,
}

pub(super) fn lower(c: char) -> char {
    // Only the capital I with a dot becomes two characters, and the first one
    // is its partner.
    c.to_lowercase().next().unwrap_or(c)
}

fn upper(c: char) -> char {
    // A character such as the German sharp s becomes "SS". Taking the first
    // one would make it equal to a plain s.
    if c == 'ß' {
        return 'ẞ';
    }
    let mut mapped = c.to_uppercase();
    match (mapped.next(), mapped.next()) {
        (Some(one), None) => one,
        _ => c,
    }
}

/// The form in which two characters are equal without regard to case.
pub(super) fn fold(c: char) -> char {
    lower(upper(c))
}

impl Class {
    fn new(negated: bool, fold: bool, items: Vec<Item>) -> Class {
        let mut ranges = Vec::new();
        let mut sets: Vec<Item> = Vec::new();
        for item in items {
            match item {
                Item::Range(a, b) => ranges.push((a, b)),
                // There are only a few different sets, so keep each once.
                set => {
                    if !sets.iter().any(|s| same_set(*s, set)) {
                        sets.push(set);
                    }
                }
            }
        }
        ranges.sort_unstable();
        let mut merged: Vec<(char, char)> = Vec::with_capacity(ranges.len());
        for (a, b) in ranges {
            match merged.last_mut() {
                Some(last) if a <= last.1 => last.1 = last.1.max(b),
                _ => merged.push((a, b)),
            }
        }
        Class {
            negated,
            fold,
            ranges: merged,
            sets,
        }
    }

    fn has(&self, c: char) -> bool {
        let after = self.ranges.partition_point(|&(a, _)| a <= c);
        after > 0 && c <= self.ranges[after - 1].1 || self.sets.iter().any(|s| s.matches(c))
    }

    pub(super) fn matches(&self, c: char) -> bool {
        let inside = self.has(c)
            || (self.fold && (self.has(lower(c)) || self.has(upper(c)) || self.has(fold(c))));
        inside != self.negated
    }
}

fn same_set(a: Item, b: Item) -> bool {
    match (a, b) {
        (Item::Perl(a, x), Item::Perl(b, y)) => a == b && x == y,
        (Item::Posix(a, x), Item::Posix(b, y)) => a == b && x == y,
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Assertion {
    TextStart,
    TextEnd,
    LineStart,
    LineEnd,
    WordBoundary,
    NotWordBoundary,
    WordStart,
    WordEnd,
}

#[derive(Debug)]
pub(super) enum Node {
    Empty,
    Literal(char, bool),
    Any {
        newline: bool,
    },
    /// Shared, because repetition copies the node many times.
    Class(Arc<Class>),
    Assert(Assertion),
    Concat(Vec<Node>),
    Alternate(Vec<Node>),
    Group(Option<usize>, Box<Node>),
    Repeat {
        node: Box<Node>,
        min: u32,
        max: Option<u32>,
        greedy: bool,
    },
}

impl Node {
    /// Whether the node can match without consuming anything.
    pub(super) fn can_be_empty(&self) -> bool {
        match self {
            Node::Empty | Node::Assert(_) => true,
            Node::Literal(..) | Node::Any { .. } | Node::Class(_) => false,
            Node::Concat(nodes) => nodes.iter().all(Node::can_be_empty),
            Node::Alternate(nodes) => nodes.iter().any(Node::can_be_empty),
            Node::Group(_, node) => node.can_be_empty(),
            Node::Repeat { node, min, .. } => *min == 0 || node.can_be_empty(),
        }
    }
}

pub(super) struct Parsed {
    pub(super) node: Node,
    /// Names of the groups, the whole match included.
    pub(super) names: Vec<Option<String>>,
}

struct Parser<'a> {
    pattern: &'a str,
    at: usize,
    flags: Flags,
    names: Vec<Option<String>>,
    depth: usize,
}

impl<'a> Parser<'a> {
    fn error<T>(&self, message: &'static str) -> Result<T, RegexError> {
        Err(RegexError {
            message,
            position: self.at,
        })
    }

    fn rest(&self) -> &'a str {
        &self.pattern[self.at..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn next(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.at += c.len_utf8();
        Some(c)
    }

    fn eat(&mut self, prefix: &str) -> bool {
        let found = self.rest().starts_with(prefix);
        if found {
            self.at += prefix.len();
        }
        found
    }

    fn alternate(&mut self) -> Result<Node, RegexError> {
        let mut branches = alloc::vec![self.concat()?];
        while self.eat("|") {
            branches.push(self.concat()?);
        }
        Ok(match branches.len() {
            1 => branches.pop().unwrap_or(Node::Empty),
            _ => Node::Alternate(branches),
        })
    }

    fn concat(&mut self) -> Result<Node, RegexError> {
        let mut nodes = Vec::new();
        // Whether the last node may take a quantifier.
        let mut repeatable = false;
        while let Some(c) = self.peek() {
            if c == '|' || c == ')' {
                break;
            }
            let at = self.at;
            if let Some((min, max)) = self.quantifier()? {
                let last = if repeatable { nodes.pop() } else { None };
                let Some(node) = last else {
                    self.at = at;
                    return self.error("nothing to repeat");
                };
                let greedy = !self.eat("?");
                if self.peek() == Some('+') {
                    return self.error("possessive repetition is not supported");
                }
                nodes.push(Node::Repeat {
                    node: Box::new(node),
                    min,
                    max,
                    greedy,
                });
                repeatable = false;
                continue;
            }
            match self.atom()? {
                Some(node) => {
                    repeatable = !matches!(node, Node::Assert(_));
                    nodes.push(node);
                }
                // A flag group is not something to repeat.
                None => repeatable = false,
            }
        }
        Ok(match nodes.len() {
            0 => Node::Empty,
            1 => nodes.pop().unwrap_or(Node::Empty),
            _ => Node::Concat(nodes),
        })
    }

    fn integer(&mut self) -> Result<Option<u32>, RegexError> {
        let digits = self.rest().bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return Ok(None);
        }
        let value = self.rest()[..digits].parse::<u32>().ok();
        match value {
            Some(v) if v <= MAX_REPEAT => {
                self.at += digits;
                Ok(Some(v))
            }
            _ => self.error("repetition count is too large"),
        }
    }

    /// `*`, `+`, `?` or `{m,n}`. A brace that does not have this form is an
    /// ordinary character.
    fn quantifier(&mut self) -> Result<Option<(u32, Option<u32>)>, RegexError> {
        Ok(match self.peek() {
            Some('*') => {
                self.at += 1;
                Some((0, None))
            }
            Some('+') => {
                self.at += 1;
                Some((1, None))
            }
            Some('?') => {
                self.at += 1;
                Some((0, Some(1)))
            }
            Some('{') => {
                // Look at the shape first, so that `{x` stays literal.
                let body = &self.rest()[1..];
                let shape = body
                    .bytes()
                    .take_while(|b| b.is_ascii_digit() || *b == b',')
                    .count();
                let text = &body[..shape];
                if body.as_bytes().get(shape) != Some(&b'}')
                    || text.matches(',').count() > 1
                    || !text.bytes().any(|b| b.is_ascii_digit())
                {
                    return Ok(None);
                }
                self.at += 1;
                let min = self.integer()?.unwrap_or(0);
                let max = if self.eat(",") {
                    self.integer()?
                } else {
                    Some(min)
                };
                self.at += 1;
                if max.is_some_and(|max| max < min) {
                    return self.error("repetition bounds are the wrong way round");
                }
                Some((min, max))
            }
            _ => None,
        })
    }

    fn literal(&self, c: char) -> Node {
        Node::Literal(c, self.flags.case_insensitive)
    }

    fn class_of(&self, item: Item) -> Node {
        Node::Class(Arc::new(Class::new(false, false, alloc::vec![item])))
    }

    /// `None` for something that only changes the flags.
    fn atom(&mut self) -> Result<Option<Node>, RegexError> {
        let Some(c) = self.next() else {
            return Ok(None);
        };
        Ok(Some(match c {
            '.' => Node::Any {
                newline: self.flags.dot_all,
            },
            '^' => Node::Assert(if self.flags.multiline {
                Assertion::LineStart
            } else {
                Assertion::TextStart
            }),
            '$' => Node::Assert(if self.flags.multiline {
                Assertion::LineEnd
            } else {
                Assertion::TextEnd
            }),
            '[' => Node::Class(Arc::new(self.class()?)),
            '(' => return self.group(),
            '\\' => self.escape()?,
            c => self.literal(c),
        }))
    }

    fn flag_letters(&mut self) -> Result<Flags, RegexError> {
        let mut flags = self.flags;
        let mut on = true;
        loop {
            match self.peek() {
                Some('i') => flags.case_insensitive = on,
                Some('m') => flags.multiline = on,
                Some('s') => flags.dot_all = on,
                Some('-') if on => on = false,
                Some(':' | ')') => return Ok(flags),
                _ => return self.error("unknown group type"),
            }
            self.at += 1;
        }
    }

    fn group(&mut self) -> Result<Option<Node>, RegexError> {
        let mut index = None;
        let mut flags = self.flags;
        let mut name = None;
        if self.eat("?") {
            if self.eat("P<") || self.eat("<") {
                let end = self.rest().find('>').unwrap_or(0);
                let text = &self.rest()[..end];
                let valid = text.starts_with(|c: char| c.is_alphabetic() || c == '_')
                    && text.chars().all(is_word);
                if !valid {
                    return self.error("invalid group name");
                }
                if self.names.iter().any(|n| n.as_deref() == Some(text)) {
                    return self.error("group name used twice");
                }
                name = Some(text.to_string());
                self.at += end + 1;
            } else if !self.eat(":") {
                flags = self.flag_letters()?;
                if self.eat(")") {
                    // `(?i)` holds for the rest of the enclosing group.
                    self.flags = flags;
                    return Ok(None);
                }
                self.at += 1;
            } else {
                // A plain `(?:`.
            }
        } else {
            name = Some(String::new());
        }
        if let Some(name) = name {
            if self.names.len() > MAX_GROUPS {
                return self.error("too many groups");
            }
            index = Some(self.names.len());
            self.names.push((!name.is_empty()).then_some(name));
        }
        if self.depth == MAX_DEPTH {
            return self.error("groups are nested too deeply");
        }
        self.depth += 1;
        let outer = self.flags;
        self.flags = flags;
        let node = self.alternate()?;
        self.flags = outer;
        self.depth -= 1;
        if !self.eat(")") {
            return self.error("group without a closing parenthesis");
        }
        Ok(Some(Node::Group(index, Box::new(node))))
    }

    fn hex(&mut self, digits: usize) -> Result<char, RegexError> {
        let text = if self.eat("{") {
            let Some(end) = self.rest().find('}') else {
                return self.error("escape without a closing brace");
            };
            let text = &self.rest()[..end];
            self.at += end + 1;
            text
        } else {
            let Some(text) = self.rest().get(..digits) else {
                return self.error("escape is too short");
            };
            self.at += digits;
            text
        };
        let value = if !text.is_empty() && text.bytes().all(|b| b.is_ascii_hexdigit()) {
            u32::from_str_radix(text, 16).ok().and_then(char::from_u32)
        } else {
            None
        };
        match value {
            Some(c) => Ok(c),
            None => self.error("invalid character code"),
        }
    }

    /// Escapes that stand for one character, inside and outside classes.
    fn escaped_char(&mut self, c: char) -> Result<char, RegexError> {
        Ok(match c {
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            'f' => '\x0c',
            'v' => '\x0b',
            'a' => '\x07',
            'e' => '\x1b',
            '0' => '\0',
            'x' => self.hex(2)?,
            'u' => self.hex(4)?,
            'U' => self.hex(8)?,
            '1'..='9' => return self.error("back references are not supported"),
            c if c.is_ascii_alphanumeric() => return self.error("unknown escape"),
            c => c,
        })
    }

    fn perl(c: char) -> Option<Item> {
        let kind = match c.to_ascii_lowercase() {
            'd' => Perl::Digit,
            'w' => Perl::Word,
            's' => Perl::Space,
            _ => return None,
        };
        Some(Item::Perl(kind, c.is_ascii_uppercase()))
    }

    fn escape(&mut self) -> Result<Node, RegexError> {
        let Some(c) = self.next() else {
            return self.error("pattern ends in a backslash");
        };
        if let Some(item) = Self::perl(c) {
            return Ok(self.class_of(item));
        }
        Ok(match c {
            'b' => Node::Assert(Assertion::WordBoundary),
            'B' => Node::Assert(Assertion::NotWordBoundary),
            '<' => Node::Assert(Assertion::WordStart),
            '>' => Node::Assert(Assertion::WordEnd),
            'A' => Node::Assert(Assertion::TextStart),
            'z' | 'Z' => Node::Assert(Assertion::TextEnd),
            c => {
                let c = self.escaped_char(c)?;
                self.literal(c)
            }
        })
    }

    /// One member of a class: a character or a predefined set.
    fn class_item(&mut self) -> Result<Item, RegexError> {
        if self.rest().starts_with("[:")
            && let Some(end) = self.rest()[2..].find(":]")
        {
            let name = &self.rest()[2..2 + end];
            let (negated, bare) = match name.strip_prefix('^') {
                Some(bare) => (true, bare),
                None => (false, name),
            };
            if let Some(kind) = Posix::from_name(bare) {
                self.at += end + 4;
                return Ok(Item::Posix(kind, negated));
            }
        }
        let Some(c) = self.next() else {
            return self.error("class without a closing bracket");
        };
        if c != '\\' {
            return Ok(Item::Range(c, c));
        }
        let Some(c) = self.next() else {
            return self.error("pattern ends in a backslash");
        };
        if let Some(item) = Self::perl(c) {
            return Ok(item);
        }
        let c = match c {
            'b' => '\x08',
            c => self.escaped_char(c)?,
        };
        Ok(Item::Range(c, c))
    }

    fn class(&mut self) -> Result<Class, RegexError> {
        let negated = self.eat("^");
        let mut items = Vec::new();
        loop {
            // A `]` that comes first is a member of the class.
            if !items.is_empty() && self.eat("]") {
                return Ok(Class::new(negated, self.flags.case_insensitive, items));
            }
            let item = self.class_item()?;
            let dash = self.rest().starts_with('-') && !self.rest().starts_with("-]");
            if !dash || self.rest().len() == 1 {
                items.push(item);
                continue;
            }
            self.at += 1;
            let end = self.class_item()?;
            match (item, end) {
                (Item::Range(a, b), Item::Range(c, d)) if a == b && c == d => {
                    if a > c {
                        return self.error("range is the wrong way round");
                    }
                    items.push(Item::Range(a, c));
                }
                _ => return self.error("invalid range in a class"),
            }
        }
    }
}

pub(super) fn parse(pattern: &str, flags: Flags) -> Result<Parsed, RegexError> {
    let mut parser = Parser {
        pattern,
        at: 0,
        flags,
        names: alloc::vec![None],
        depth: 0,
    };
    let node = parser.alternate()?;
    if parser.at < pattern.len() {
        return parser.error("closing parenthesis without an opening one");
    }
    Ok(Parsed {
        node,
        names: parser.names,
    })
}
