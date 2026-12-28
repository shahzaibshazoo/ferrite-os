//! Shell patterns: `*`, `?`, `[a-z]`, `[!x]`, `[[:digit:]]`, `**` and
//! `{a,b}` or `{1..9}`.
//!
//! By default a pattern is matched against a path: `*`, `?` and classes stop at
//! `/`, `**` as a whole component crosses directories, and a leading dot of a
//! name has to be written in the pattern. [`GlobOptions`] changes this.
//!
//! The time to match grows with the length of the pattern times the length of
//! the text, whatever the pattern looks like.

use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::fmt;

/// Longest pattern accepted, in bytes.
pub const MAX_PATTERN: usize = 4096;
/// Most patterns a brace expression may stand for.
pub const MAX_EXPANSIONS: usize = 1024;
/// Most bytes all those patterns may take together.
pub const MAX_EXPANDED: usize = 128 * 1024;

/// A pattern that was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GlobError {
    /// Longer than [`MAX_PATTERN`].
    PatternTooLong,
    /// Braces stand for more than [`MAX_EXPANSIONS`] patterns, or for more
    /// than [`MAX_EXPANDED`] bytes of them.
    TooManyExpansions,
}

impl fmt::Display for GlobError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            GlobError::PatternTooLong => "pattern is too long",
            GlobError::TooManyExpansions => "braces stand for too many names",
        })
    }
}

impl core::error::Error for GlobError {}

/// How a pattern is matched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GlobOptions {
    /// The text is a path, so `/` is only matched by `/` and `**`.
    pub path: bool,
    /// Upper and lower case are the same.
    pub case_insensitive: bool,
    /// Wildcards also match a dot at the start of a name. Only paths have
    /// hidden names, so this has no effect without `path`.
    pub match_hidden: bool,
}

impl Default for GlobOptions {
    fn default() -> Self {
        GlobOptions {
            path: true,
            case_insensitive: false,
            match_hidden: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Named {
    Alnum,
    Alpha,
    Blank,
    Digit,
    Lower,
    Punct,
    Space,
    Upper,
    Xdigit,
}

impl Named {
    fn from_name(name: &str) -> Option<Named> {
        Some(match name {
            "alnum" => Named::Alnum,
            "alpha" => Named::Alpha,
            "blank" => Named::Blank,
            "digit" => Named::Digit,
            "lower" => Named::Lower,
            "punct" => Named::Punct,
            "space" => Named::Space,
            "upper" => Named::Upper,
            "xdigit" => Named::Xdigit,
            _ => return None,
        })
    }

    fn matches(self, c: char) -> bool {
        match self {
            Named::Alnum => c.is_alphanumeric(),
            Named::Alpha => c.is_alphabetic(),
            Named::Blank => c == ' ' || c == '\t',
            Named::Digit => c.is_ascii_digit(),
            Named::Lower => c.is_lowercase(),
            Named::Punct => c.is_ascii_punctuation(),
            Named::Space => c.is_whitespace(),
            Named::Upper => c.is_uppercase(),
            Named::Xdigit => c.is_ascii_hexdigit(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Class {
    negated: bool,
    ranges: Vec<(char, char)>,
    named: Vec<Named>,
}

impl Class {
    fn matches(&self, c: char, fold: bool) -> bool {
        let has = |c: char| {
            self.ranges.iter().any(|&(a, b)| a <= c && c <= b)
                || self.named.iter().any(|n| n.matches(c))
        };
        let inside = has(c) || (fold && (has(lower(c)) || has(upper(c))));
        inside != self.negated
    }
}

fn lower(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

fn upper(c: char) -> char {
    // The German sharp s becomes "SS", which must not make it equal to an S.
    let mut mapped = c.to_uppercase();
    match (mapped.next(), mapped.next()) {
        (Some(one), None) => one,
        _ => c,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Token {
    Literal(char),
    AnyChar,
    /// `*`, within one name.
    Star,
    /// `**` at the end: anything at all.
    Globstar,
    /// `**/`: any number of directories, also none.
    GlobstarSlash,
    Class(Class),
}

/// Reads a class that starts right after `[`. Returns it with the number of
/// characters used, or `None` when there is no closing bracket.
fn parse_class(chars: &[char]) -> Option<(Class, usize)> {
    let mut class = Class {
        negated: false,
        ranges: Vec::new(),
        named: Vec::new(),
    };
    let mut i = 0;
    if matches!(chars.first(), Some('!' | '^')) {
        class.negated = true;
        i = 1;
    }
    let mut first = true;
    loop {
        let mut c = *chars.get(i)?;
        if c == ']' && !first {
            return Some((class, i + 1));
        }
        first = false;
        if c == '[' && chars.get(i + 1) == Some(&':') {
            // Names are short, so do not look further than the longest one.
            let name: String = chars[i + 2..]
                .iter()
                .take(7)
                .take_while(|c| c.is_ascii_lowercase())
                .collect();
            let end = i + 2 + name.len();
            if chars.get(end) == Some(&':')
                && chars.get(end + 1) == Some(&']')
                && let Some(named) = Named::from_name(&name)
            {
                class.named.push(named);
                i = end + 2;
                continue;
            }
        }
        if c == '\\' {
            i += 1;
            c = *chars.get(i)?;
        }
        i += 1;
        if chars.get(i) == Some(&'-') && chars.get(i + 1).is_some_and(|&d| d != ']') {
            i += 1;
            let mut end = chars[i];
            if end == '\\' {
                i += 1;
                end = *chars.get(i)?;
            }
            i += 1;
            class.ranges.push((c, end));
        } else {
            class.ranges.push((c, c));
        }
    }
}

fn tokenize(pattern: &str, path: bool) -> Vec<Token> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut out: Vec<Token> = Vec::new();
    let mut i = 0;
    // Once a `[` has no end, none of the later ones has either.
    let mut open_classes = true;
    while i < chars.len() {
        let c = chars[i];
        i += 1;
        match c {
            '\\' if i < chars.len() => {
                out.push(Token::Literal(chars[i]));
                i += 1;
            }
            '?' => out.push(Token::AnyChar),
            '*' => {
                let start = i - 1;
                while chars.get(i) == Some(&'*') {
                    i += 1;
                }
                let alone = i - start > 1
                    && path
                    && (start == 0 || chars[start - 1] == '/')
                    && chars.get(i).is_none_or(|&n| n == '/');
                if !alone {
                    out.push(Token::Star);
                } else if i < chars.len() {
                    i += 1;
                    // `**/**/` means the same as `**/`.
                    if out.last() != Some(&Token::GlobstarSlash) {
                        out.push(Token::GlobstarSlash);
                    }
                } else {
                    out.push(Token::Globstar);
                }
            }
            '[' if open_classes => match parse_class(&chars[i..]) {
                Some((class, used)) => {
                    out.push(Token::Class(class));
                    i += used;
                }
                None => {
                    open_classes = false;
                    out.push(Token::Literal('['));
                }
            },
            _ => out.push(Token::Literal(c)),
        }
    }
    out
}

fn run(tokens: &[Token], text: &str, options: GlobOptions) -> bool {
    let n = tokens.len();
    let fold = options.case_insensitive;
    // `at[i]`: about to match token i. `inside[i]`: in the middle of a name
    // that token i, a `**/`, is consuming.
    let mut at = vec![false; n + 1];
    let mut inside = vec![false; n + 1];
    let mut next_at = vec![false; n + 1];
    let mut next_inside = vec![false; n + 1];
    at[0] = true;
    let skip = |at: &mut [bool]| {
        for i in 0..n {
            if at[i]
                && matches!(
                    tokens[i],
                    Token::Star | Token::Globstar | Token::GlobstarSlash
                )
            {
                at[i + 1] = true;
            }
        }
    };
    skip(&mut at);
    let mut previous = None;
    for c in text.chars() {
        let hidden =
            c == '.' && options.path && !options.match_hidden && previous.is_none_or(|p| p == '/');
        let slash = options.path && c == '/';
        next_at.fill(false);
        next_inside.fill(false);
        let mut alive = false;
        for i in 0..n {
            if !at[i] && !inside[i] {
                continue;
            }
            match &tokens[i] {
                Token::Literal(l) => {
                    let same = *l == c || (fold && lower(*l) == lower(c));
                    // A hidden dot must be written where the name begins.
                    let written = !hidden
                        || i == 0
                        || matches!(tokens[i - 1], Token::Literal('/') | Token::GlobstarSlash);
                    if same && written {
                        next_at[i + 1] = true;
                        alive = true;
                    }
                }
                Token::AnyChar => {
                    if !slash && !hidden {
                        next_at[i + 1] = true;
                        alive = true;
                    }
                }
                Token::Class(class) => {
                    if !slash && !hidden && class.matches(c, fold) {
                        next_at[i + 1] = true;
                        alive = true;
                    }
                }
                Token::Star => {
                    if !slash && !hidden {
                        next_at[i] = true;
                        alive = true;
                    }
                }
                Token::Globstar => {
                    if !hidden {
                        next_at[i] = true;
                        alive = true;
                    }
                }
                Token::GlobstarSlash => {
                    if c == '/' {
                        next_at[i] = true;
                        alive = true;
                    } else if !hidden {
                        next_inside[i] = true;
                        alive = true;
                    }
                }
            }
        }
        if !alive {
            return false;
        }
        skip(&mut next_at);
        core::mem::swap(&mut at, &mut next_at);
        core::mem::swap(&mut inside, &mut next_inside);
        previous = Some(c);
    }
    at[n]
}

/// A compiled pattern.
#[derive(Clone, Debug)]
pub struct Glob {
    alternatives: Vec<Vec<Token>>,
    options: GlobOptions,
}

impl Glob {
    /// Compiles a path pattern with the default options.
    pub fn new(pattern: &str) -> Result<Glob, GlobError> {
        Glob::with_options(pattern, GlobOptions::default())
    }

    /// Compiles a pattern.
    pub fn with_options(pattern: &str, options: GlobOptions) -> Result<Glob, GlobError> {
        let alternatives = expand_braces(pattern)?
            .iter()
            .map(|p| tokenize(p, options.path))
            .collect();
        Ok(Glob {
            alternatives,
            options,
        })
    }

    /// Whether the whole text matches.
    pub fn matches(&self, text: &str) -> bool {
        self.alternatives
            .iter()
            .any(|tokens| run(tokens, text, self.options))
    }
}

/// Matches one path pattern once. A refused pattern matches nothing.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    Glob::new(pattern).is_ok_and(|g| g.matches(text))
}

/// Puts a backslash before every character that has a meaning in a pattern.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '*' | '?' | '[' | ']' | '{' | '}' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Removes the backslashes of a pattern that has no wildcards.
pub fn unescape(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len());
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.push(chars.next().unwrap_or('\\')),
            _ => out.push(c),
        }
    }
    out
}

/// Whether the pattern has wildcards, so that a shell has to search for it.
/// Braces do not count, see [`expand_braces`].
pub fn has_wildcards(pattern: &str) -> bool {
    tokenize(pattern, true)
        .iter()
        .any(|t| !matches!(t, Token::Literal(_)))
}

/// The first brace expression: where it opens and closes, and what it stands
/// for.
fn find_braces(pattern: &str) -> Result<Option<(usize, usize, Vec<String>)>, GlobError> {
    let bytes = pattern.as_bytes();
    // Pair up every brace first, so that each expression is looked at once.
    let mut open: Vec<(usize, Vec<usize>)> = Vec::new();
    let mut found: Vec<(usize, usize, Vec<usize>)> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 1,
            b'{' => open.push((i, Vec::new())),
            b',' => {
                if let Some((_, commas)) = open.last_mut() {
                    commas.push(i);
                }
            }
            b'}' => {
                if let Some((start, commas)) = open.pop() {
                    found.push((start, i, commas));
                }
            }
            _ => {}
        }
        i += 1;
    }
    found.sort_unstable_by_key(|f| f.0);
    for (start, end, commas) in found {
        if commas.is_empty() {
            if let Some(items) = expand_range(&pattern[start + 1..end])? {
                return Ok(Some((start, end, items)));
            }
            continue;
        }
        let mut items = Vec::new();
        let mut from = start + 1;
        for to in commas.into_iter().chain([end]) {
            items.push(pattern[from..to].to_string());
            from = to + 1;
        }
        return Ok(Some((start, end, items)));
    }
    Ok(None)
}

/// `1..10`, `01..10`, `10..1..3` or `a..e`.
fn expand_range(body: &str) -> Result<Option<Vec<String>>, GlobError> {
    // Two numbers and a step are short. This also keeps nesting cheap.
    if body.len() > 64 {
        return Ok(None);
    }
    let mut parts = body.split("..");
    let (Some(first), Some(last)) = (parts.next(), parts.next()) else {
        return Ok(None);
    };
    let step = parts.next();
    if parts.next().is_some() {
        return Ok(None);
    }
    let step = match step {
        None => 1,
        Some(s) => match s.parse::<i64>() {
            Ok(n) => n.unsigned_abs().max(1),
            Err(_) => return Ok(None),
        },
    };
    let letter = |s: &str| {
        let mut chars = s.chars();
        match (chars.next(), chars.next()) {
            (Some(c), None) if c.is_ascii_alphabetic() => Some(i64::from(u32::from(c))),
            _ => None,
        }
    };
    let (from, to, width, letters) = match (first.parse::<i64>(), last.parse::<i64>()) {
        (Ok(a), Ok(b)) => {
            let padded = |s: &str| {
                let digits = s.strip_prefix('-').unwrap_or(s);
                digits.len() > 1 && digits.starts_with('0')
            };
            let width = if padded(first) || padded(last) {
                first.len().max(last.len()).min(32)
            } else {
                0
            };
            (a, b, width, false)
        }
        _ => match (letter(first), letter(last)) {
            (Some(a), Some(b)) => (a, b, 0, true),
            _ => return Ok(None),
        },
    };
    let count = (from.abs_diff(to) / step).saturating_add(1);
    if count > MAX_EXPANSIONS as u64 {
        return Err(GlobError::TooManyExpansions);
    }
    let direction: i128 = if from <= to { 1 } else { -1 };
    let items = (0..count)
        .map(|k| {
            // Stays between `from` and `to`, so it fits an i64.
            let v = (i128::from(from) + direction * i128::from(k) * i128::from(step)) as i64;
            if letters {
                let c = char::from(v as u8);
                // Characters between `Z` and `a` must stay plain text.
                if c.is_ascii_alphabetic() {
                    String::from(c)
                } else {
                    alloc::format!("\\{c}")
                }
            } else {
                alloc::format!("{v:0width$}")
            }
        })
        .collect();
    Ok(Some(items))
}

/// Writes out every pattern that the braces stand for, in the order a shell
/// does. A pattern without braces comes back alone. Backslashes are kept.
pub fn expand_braces(pattern: &str) -> Result<Vec<String>, GlobError> {
    if pattern.len() > MAX_PATTERN {
        return Err(GlobError::PatternTooLong);
    }
    let mut out = Vec::new();
    // Depth first with our own stack, so that nesting cannot exhaust the real one.
    let mut work = vec![pattern.to_string()];
    let mut steps = 0;
    let mut bytes = 0;
    while let Some(current) = work.pop() {
        steps += 1;
        if steps > 4 * MAX_EXPANSIONS {
            return Err(GlobError::TooManyExpansions);
        }
        match find_braces(&current)? {
            None => {
                bytes += current.len();
                if bytes > MAX_EXPANDED {
                    return Err(GlobError::TooManyExpansions);
                }
                out.push(current);
            }
            Some((start, end, items)) => {
                for item in items.iter().rev() {
                    let mut next = current[..start].to_string();
                    next.push_str(item);
                    next.push_str(&current[end + 1..]);
                    work.push(next);
                }
            }
        }
        if out.len() + work.len() > MAX_EXPANSIONS {
            return Err(GlobError::TooManyExpansions);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn yes(pattern: &str, texts: &[&str]) {
        for t in texts {
            assert!(glob_match(pattern, t), "{pattern} should match {t}");
        }
    }

    fn no(pattern: &str, texts: &[&str]) {
        for t in texts {
            assert!(!glob_match(pattern, t), "{pattern} should not match {t}");
        }
    }

    #[test]
    fn stars_and_question_marks() {
        yes("*", &["", "abc"]);
        no("*", &["a/b", ".hidden"]);
        yes("*.rs", &["a.rs", "a.b.rs"]);
        no("*.rs", &["a.rsx", "dir/a.rs", ".rs"]);
        yes("a*b*c", &["abc", "aXbYc", "abbbcbc"]);
        no("a*b*c", &["acb", "ab"]);
        yes("?at", &["cat", "éat"]);
        no("?at", &["at", "chat", "/at"]);
        yes("src/*/mod.rs", &["src/a/mod.rs"]);
        no("src/*/mod.rs", &["src/mod.rs", "src/a/b/mod.rs"]);
    }

    #[test]
    fn globstar() {
        yes("**", &["a", "a/b/c", ""]);
        yes("**/*.rs", &["a.rs", "x/a.rs", "x/y/a.rs", "/x/a.rs"]);
        no("**/*.rs", &["a.c", "x.rs/a", ".git/a.rs", "x/.a.rs"]);
        yes("a/**/b", &["a/b", "a/x/b", "a/x/y/z/b"]);
        no("a/**/b", &["ab", "a/xb", "x/a/b", "a/b/c"]);
        yes("a/**", &["a/b", "a/b/c"]);
        no("a/**", &["a", "ab"]);
        yes("**/**/x", &["x", "a/b/x"]);
        yes("**/.git", &[".git", "a/.git", "a/b/.git"]);
        // Two stars inside a name are one star.
        yes("a**b", &["ab", "axxb"]);
        no("a**b", &["a/b"]);
    }

    #[test]
    fn classes() {
        yes("[abc]", &["a", "c"]);
        no("[abc]", &["d", "", "ab"]);
        yes("[a-c0-2]x", &["bx", "1x"]);
        no("[a-c0-2]x", &["dx", "3x"]);
        yes("[!a-z]", &["A", "1"]);
        no("[!a-z]", &["q", "/"]);
        yes("[^a]", &["b"]);
        yes("[]a]", &["]", "a"]);
        yes("[!]]", &["x"]);
        yes("[a-]", &["a", "-"]);
        yes("[[:digit:][:upper:]]", &["5", "Q"]);
        no("[[:digit:][:upper:]]", &["q"]);
        yes("[\\]]", &["]"]);
        // Without an end the bracket is an ordinary character.
        yes("a[b", &["a[b"]);
        no("[a-c]", &["[a-c]"]);
    }

    #[test]
    fn hidden_names() {
        no("*", &[".profile"]);
        no("?profile", &[".profile"]);
        no("[.]profile", &[".profile"]);
        no("*.profile", &[".profile"]);
        yes(".*", &[".profile", "."]);
        yes(".pro*", &[".profile"]);
        yes("a/.*", &["a/.x"]);
        no("a/*", &["a/.x"]);
        yes("a*", &["a.x"]);
        let all = GlobOptions {
            match_hidden: true,
            ..GlobOptions::default()
        };
        assert!(Glob::with_options("*", all).unwrap().matches(".profile"));
        assert!(Glob::with_options("**/x", all).unwrap().matches(".a/x"));
    }

    #[test]
    fn options() {
        let names = GlobOptions {
            path: false,
            case_insensitive: true,
            match_hidden: false,
        };
        let g = Glob::with_options("*.[a-z]PG", names).unwrap();
        assert!(g.matches("dir/.photo.JPG"));
        assert!(g.matches("x.jpg"));
        assert!(!g.matches("x.png"));
        let s = Glob::with_options("[s]", names).unwrap();
        assert!(s.matches("S") && !s.matches("ß") && !s.matches("ẞ"));
    }

    #[test]
    fn escapes() {
        yes("a\\*b", &["a*b"]);
        no("a\\*b", &["aXb"]);
        yes("a\\", &["a\\"]);
        for text in ["a*b?[c]{d,e}\\", "plain", "{1..3}"] {
            assert!(glob_match(&escape(text), text), "{text}");
            assert_eq!(unescape(&escape(text)), text);
            assert!(!has_wildcards(&escape(text)));
        }
        assert!(has_wildcards("a*"));
        assert!(has_wildcards("[ab]"));
        assert!(!has_wildcards("a[b"));
        assert!(!has_wildcards("{a,b}"));
    }

    fn expand(p: &str) -> Vec<String> {
        expand_braces(p).unwrap()
    }

    #[test]
    fn braces() {
        assert_eq!(expand("{a,b}"), ["a", "b"]);
        assert_eq!(expand("x{a,b}{c,d}y"), ["xacy", "xady", "xbcy", "xbdy"]);
        assert_eq!(expand("a{b,c{d,e}f,}"), ["ab", "acdf", "acef", "a"]);
        assert_eq!(expand("{a}"), ["{a}"]);
        assert_eq!(expand("{}"), ["{}"]);
        assert_eq!(expand("{a,b"), ["{a,b"]);
        assert_eq!(expand("a}b{"), ["a}b{"]);
        assert_eq!(expand("{a{b,c}"), ["{ab", "{ac"]);
        assert_eq!(expand("\\{a,b}"), ["\\{a,b}"]);
        assert_eq!(expand("{a\\,b,c}"), ["a\\,b", "c"]);
        assert_eq!(expand("{1..4}"), ["1", "2", "3", "4"]);
        assert_eq!(expand("{3..1}"), ["3", "2", "1"]);
        assert_eq!(expand("{08..10}"), ["08", "09", "10"]);
        assert_eq!(expand("{-1..1}"), ["-1", "0", "1"]);
        assert_eq!(expand("{0..10..5}"), ["0", "5", "10"]);
        assert_eq!(expand("{a..c}"), ["a", "b", "c"]);
        assert_eq!(expand("{a..}"), ["{a..}"]);
        assert_eq!(expand("{a..1}"), ["{a..1}"]);
        yes("*.{rs,toml}", &["a.rs", "b.toml"]);
        no("*.{rs,toml}", &["a.c"]);
        yes("{src,tests}/**/*.rs", &["src/a.rs", "tests/x/y.rs"]);
    }

    #[test]
    fn hostile_patterns_stay_fast() {
        // A backtracking matcher would need for ever for these.
        let pattern = "*a".repeat(200) + "b";
        let text = "a".repeat(5000);
        assert!(!glob_match(&pattern, &text));
        let pattern = "**/".repeat(100) + "x";
        assert!(!glob_match(&pattern, &"a/".repeat(2000)));
        assert_eq!(
            expand_braces(&"{a,b}".repeat(30)),
            Err(GlobError::TooManyExpansions)
        );
        assert_eq!(
            expand_braces("{1..1000000000}"),
            Err(GlobError::TooManyExpansions)
        );
        assert_eq!(
            expand_braces(&"{1..99}".repeat(3)),
            Err(GlobError::TooManyExpansions)
        );
        assert_eq!(
            expand_braces("{-9223372036854775808..9223372036854775807}"),
            Err(GlobError::TooManyExpansions)
        );
        assert_eq!(
            expand_braces(&("{a,b}".repeat(10) + &"x".repeat(1000))),
            Err(GlobError::TooManyExpansions)
        );
        assert_eq!(expand_braces(&"{".repeat(4096)).unwrap().len(), 1);
        assert_eq!(
            expand_braces(&"a".repeat(MAX_PATTERN + 1)),
            Err(GlobError::PatternTooLong)
        );
        assert!(!glob_match(&"[".repeat(4096), "x"));
        let nested = "{".repeat(500) + "a,b" + &"}".repeat(500);
        assert_eq!(expand_braces(&nested).unwrap().len(), 2);
    }
}
