//! Shell patterns: `*`, `?` and `[...]`, where quoted characters stand for
//! themselves.
//!
//! Matching follows all positions of the pattern at once, so the time grows
//! with pattern length times text length and never faster.

use fe_ulib::prelude::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NamedClass {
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
    Word,
    Xdigit,
}

impl NamedClass {
    fn matches(self, c: char) -> bool {
        match self {
            NamedClass::Alnum => c.is_alphanumeric(),
            NamedClass::Alpha => c.is_alphabetic(),
            NamedClass::Blank => c == ' ' || c == '\t',
            NamedClass::Cntrl => c.is_control(),
            NamedClass::Digit => c.is_ascii_digit(),
            NamedClass::Graph => !c.is_control() && !c.is_whitespace(),
            NamedClass::Lower => c.is_lowercase(),
            NamedClass::Print => !c.is_control(),
            NamedClass::Punct => c.is_ascii_punctuation(),
            NamedClass::Space => c.is_whitespace(),
            NamedClass::Upper => c.is_uppercase(),
            NamedClass::Word => c.is_alphanumeric() || c == '_',
            NamedClass::Xdigit => c.is_ascii_hexdigit(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Class {
    Range(char, char),
    Named(NamedClass),
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Char(char),
    Any,
    Star,
    Set { negate: bool, classes: Vec<Class> },
}

/// A compiled pattern.
#[derive(Debug, Clone, PartialEq)]
pub struct Pattern {
    tokens: Vec<Token>,
    nocase: bool,
}

fn named_class(name: &str) -> Option<NamedClass> {
    Some(match name {
        "alnum" => NamedClass::Alnum,
        "alpha" => NamedClass::Alpha,
        "blank" => NamedClass::Blank,
        "cntrl" => NamedClass::Cntrl,
        "digit" => NamedClass::Digit,
        "graph" => NamedClass::Graph,
        "lower" => NamedClass::Lower,
        "print" => NamedClass::Print,
        "punct" => NamedClass::Punct,
        "space" => NamedClass::Space,
        "upper" => NamedClass::Upper,
        "word" => NamedClass::Word,
        "xdigit" => NamedClass::Xdigit,
        _ => return None,
    })
}

/// Parse a bracket expression that starts after `[`. Returns the token and
/// the number of characters used, or `None` if there is no closing bracket.
fn bracket(chars: &[(char, bool)]) -> Option<(Token, usize)> {
    let is = |i: usize, c: char| chars.get(i) == Some(&(c, false));
    let mut at = 0;
    let negate = is(at, '!') || is(at, '^');
    if negate {
        at += 1;
    }
    let mut classes = Vec::new();
    let mut first = true;
    loop {
        let &(c, quoted) = chars.get(at)?;
        if c == ']' && !quoted && !first {
            at += 1;
            break;
        }
        first = false;
        if c == '[' && !quoted && is(at + 1, ':') {
            let mut end = at + 2;
            while end < chars.len() && !is(end, ':') {
                end += 1;
            }
            if is(end + 1, ']') {
                let name: String = chars[at + 2..end].iter().map(|p| p.0).collect();
                if let Some(f) = named_class(&name) {
                    classes.push(Class::Named(f));
                    at = end + 2;
                    continue;
                }
            }
        }
        let mut low = c;
        if c == '\\' && !quoted {
            at += 1;
            low = chars.get(at)?.0;
        }
        at += 1;
        if is(at, '-') && !is(at + 1, ']') && chars.get(at + 1).is_some() {
            let mut high = chars[at + 1].0;
            at += 2;
            if high == '\\' && chars.get(at).is_some() {
                high = chars[at].0;
                at += 1;
            }
            classes.push(Class::Range(low, high));
        } else {
            classes.push(Class::Range(low, low));
        }
    }
    Some((Token::Set { negate, classes }, at))
}

fn lower(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

fn upper(c: char) -> char {
    c.to_uppercase().next().unwrap_or(c)
}

impl Pattern {
    /// Compile characters that are each marked as quoted or not.
    pub fn new(chars: &[(char, bool)]) -> Pattern {
        let mut tokens = Vec::with_capacity(chars.len());
        let mut at = 0;
        while at < chars.len() {
            let (c, quoted) = chars[at];
            at += 1;
            if quoted {
                tokens.push(Token::Char(c));
                continue;
            }
            match c {
                '*' => {
                    if tokens.last() != Some(&Token::Star) {
                        tokens.push(Token::Star);
                    }
                }
                '?' => tokens.push(Token::Any),
                '[' => match bracket(&chars[at..]) {
                    Some((token, used)) => {
                        tokens.push(token);
                        at += used;
                    }
                    None => tokens.push(Token::Char('[')),
                },
                '\\' if at < chars.len() => {
                    tokens.push(Token::Char(chars[at].0));
                    at += 1;
                }
                _ => tokens.push(Token::Char(c)),
            }
        }
        Pattern {
            tokens,
            nocase: false,
        }
    }

    /// Compile text in which every character has its pattern meaning.
    pub fn parse(text: &str) -> Pattern {
        let chars: Vec<(char, bool)> = text.chars().map(|c| (c, false)).collect();
        Pattern::new(&chars)
    }

    /// Ignore the difference between upper and lower case.
    pub fn nocase(mut self, yes: bool) -> Pattern {
        self.nocase = yes;
        self
    }

    /// The text the pattern stands for, if it has no wildcard.
    pub fn literal(&self) -> Option<String> {
        self.tokens
            .iter()
            .map(|t| match t {
                Token::Char(c) => Some(*c),
                _ => None,
            })
            .collect()
    }

    /// True if the pattern can only match a name that begins with a dot.
    pub fn starts_with_dot(&self) -> bool {
        self.tokens.first() == Some(&Token::Char('.'))
    }

    fn step(&self, token: &Token, c: char) -> bool {
        match token {
            Token::Char(x) => *x == c || (self.nocase && lower(*x) == lower(c)),
            Token::Any | Token::Star => true,
            Token::Set { negate, classes } => {
                let inside = |c: char| {
                    classes.iter().any(|class| match class {
                        Class::Range(a, b) => (*a..=*b).contains(&c),
                        Class::Named(kind) => kind.matches(c),
                    })
                };
                let found = inside(c) || (self.nocase && (inside(lower(c)) || inside(upper(c))));
                found != *negate
            }
        }
    }

    /// Run over `text`, calling `accept` with every length of a matching
    /// prefix until it returns false. `reverse` runs pattern and text from
    /// their ends.
    fn run(
        &self,
        text: impl Iterator<Item = char>,
        reverse: bool,
        mut accept: impl FnMut(usize) -> bool,
    ) {
        let m = self.tokens.len();
        let token = |i: usize| {
            if reverse {
                &self.tokens[m - 1 - i]
            } else {
                &self.tokens[i]
            }
        };
        let mut now = vec![false; m + 1];
        let mut next = vec![false; m + 1];
        // A state before a star also stands after it.
        let close = |set: &mut [bool]| {
            for i in 0..m {
                if set[i] && *token(i) == Token::Star {
                    set[i + 1] = true;
                }
            }
        };
        now[0] = true;
        close(&mut now);
        if now[m] && !accept(0) {
            return;
        }
        for (n, c) in text.enumerate() {
            next.fill(false);
            let mut alive = false;
            for i in 0..m {
                if !now[i] {
                    continue;
                }
                let t = token(i);
                if *t == Token::Star {
                    next[i] = true;
                    alive = true;
                } else if self.step(t, c) {
                    next[i + 1] = true;
                    alive = true;
                }
            }
            if !alive {
                return;
            }
            close(&mut next);
            core::mem::swap(&mut now, &mut next);
            if now[m] && !accept(n + 1) {
                return;
            }
        }
    }

    /// True if the whole text matches.
    pub fn matches(&self, text: &str) -> bool {
        let total = text.chars().count();
        let mut found = false;
        self.run(text.chars(), false, |n| {
            found |= n == total;
            true
        });
        found
    }

    fn prefix(
        &self,
        chars: impl Iterator<Item = char>,
        reverse: bool,
        longest: bool,
    ) -> Option<usize> {
        let mut found = None;
        self.run(chars, reverse, |n| {
            found = Some(n);
            longest
        });
        found
    }

    /// Characters of the shortest or longest prefix of `text` that matches.
    pub fn match_prefix(&self, text: &[char], longest: bool) -> Option<usize> {
        self.prefix(text.iter().copied(), false, longest)
    }

    /// Characters of the shortest or longest suffix of `text` that matches.
    pub fn match_suffix(&self, text: &[char], longest: bool) -> Option<usize> {
        self.prefix(text.iter().rev().copied(), true, longest)
    }

    /// The character that every match begins with, if there is only one.
    pub fn first_char(&self) -> Option<char> {
        match self.tokens.first() {
            Some(Token::Char(c)) if !self.nocase => Some(*c),
            _ => None,
        }
    }

    /// True if the pattern is empty.
    pub fn is_empty(&self) -> bool {
        self.tokens.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matches(pattern: &str, text: &str) -> bool {
        Pattern::parse(pattern).matches(text)
    }

    #[test]
    fn wildcards_and_sets() {
        assert!(matches("*", ""));
        assert!(matches("a*c", "abbbc"));
        assert!(!matches("a*c", "abbbd"));
        assert!(matches("a?c", "a/c"));
        assert!(matches("[a-c]x", "bx"));
        assert!(!matches("[!a-c]x", "bx"));
        assert!(matches("[^a-c]x", "dx"));
        assert!(matches("[[:digit:][:space:]]", "7"));
        assert!(matches("[]a]", "]"));
        assert!(matches("[", "["));
        assert!(matches("a[", "a["));
        assert!(matches(r"a\*", "a*"));
        assert!(!matches(r"a\*", "ab"));
        assert!(matches("[\\]]", "]"));
    }

    #[test]
    fn quoted_characters_are_literal() {
        let p = Pattern::new(&[('*', true), ('?', false)]);
        assert!(p.matches("*x"));
        assert!(!p.matches("ax"));
    }

    #[test]
    fn prefixes_and_suffixes() {
        let p = Pattern::parse("*/");
        let text: Vec<char> = "a/b/c".chars().collect();
        assert_eq!(p.match_prefix(&text, false), Some(2));
        assert_eq!(p.match_prefix(&text, true), Some(4));
        let p = Pattern::parse("/*");
        assert_eq!(p.match_suffix(&text, false), Some(2));
        assert_eq!(p.match_suffix(&text, true), Some(4));
        assert_eq!(Pattern::parse("z").match_suffix(&text, true), None);
    }

    #[test]
    fn many_stars_stay_fast() {
        let text = "a".repeat(5000);
        assert!(!matches("*a*a*a*a*a*a*a*a*a*a*a*a*b", &text));
    }
}
