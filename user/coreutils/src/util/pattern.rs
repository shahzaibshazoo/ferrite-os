//! Regular expressions the way `grep`, `sed` and `expr` write them, on bytes
//! that need not be text.
//!
//! The engine of `fe-util` reads the extended syntax only, so the basic syntax
//! is translated first. It also works on `&str`, so lines that are not UTF-8
//! are wrapped in [`Hay`], which keeps track of where each byte went.

use alloc::borrow::Cow;

use fe_ulib::prelude::*;
use fe_util::regex::{Captures, Flags, Regex};

/// How a pattern is written.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Syntax {
    /// `grep` and `sed` without `-E`.
    Basic,
    /// `grep -E` and `sed -E`.
    Extended,
    /// `grep -F`: every character stands for itself.
    Fixed,
}

/// Copy a bracket expression. `chars[*i]` is the `[`. In the POSIX syntax a
/// backslash inside brackets is an ordinary character, except that `sed`
/// reads `\n` and `\t` there.
fn bracket(chars: &[char], i: &mut usize, sed: bool, out: &mut String) -> Result<(), String> {
    let open = String::from("unmatched [ in pattern");
    out.push('[');
    *i += 1;
    if chars.get(*i) == Some(&'^') {
        out.push('^');
        *i += 1;
    }
    let mut first = true;
    loop {
        let &c = chars.get(*i).ok_or_else(|| open.clone())?;
        if c == ']' && !first {
            out.push(']');
            *i += 1;
            return Ok(());
        }
        first = false;
        if c == '['
            && let Some(&kind @ (':' | '=' | '.')) = chars.get(*i + 1)
        {
            let start = *i + 2;
            let end = chars[start.min(chars.len())..]
                .windows(2)
                .position(|w| w == [kind, ']'])
                .ok_or_else(|| open.clone())?;
            let name: String = chars[start..start + end].iter().collect();
            if kind == ':' {
                out.push_str("[:");
                out.push_str(&name);
                out.push_str(":]");
            } else {
                // `[=a=]` and `[.a.]` stand for the character itself here.
                for c in name.chars() {
                    if matches!(c, '\\' | ']' | '[' | '-' | '^') {
                        out.push('\\');
                    }
                    out.push(c);
                }
            }
            *i = start + end + 2;
            continue;
        }
        if c == '\\' {
            match chars.get(*i + 1) {
                Some(&e @ ('n' | 't' | 'r' | 'f' | 'v')) if sed => {
                    out.push('\\');
                    out.push(e);
                    *i += 2;
                }
                Some(&e @ ('\\' | ']')) if sed => {
                    out.push('\\');
                    out.push(e);
                    *i += 2;
                }
                _ => {
                    out.push_str("\\\\");
                    *i += 1;
                }
            }
            continue;
        }
        out.push(c);
        *i += 1;
    }
}

/// Rewrite a basic or extended POSIX pattern into the syntax of the engine.
/// `sed` allows a few escapes inside brackets that `grep` does not.
pub fn translate(pattern: &str, syntax: Syntax, sed: bool) -> Result<String, String> {
    if syntax == Syntax::Fixed {
        return Ok(fe_util::regex::escape(pattern));
    }
    let basic = syntax == Syntax::Basic;
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::with_capacity(pattern.len() + 8);
    let mut i = 0;
    // True where nothing stands that could be repeated.
    let mut at_start = true;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '[' => {
                bracket(&chars, &mut i, sed, &mut out)?;
                at_start = false;
                continue;
            }
            '\\' => {
                let Some(&e) = chars.get(i + 1) else {
                    return Err("pattern ends in a backslash".into());
                };
                i += 2;
                match e {
                    '(' | ')' | '{' | '}' | '|' | '+' | '?' if basic => {
                        out.push(e);
                        at_start = matches!(e, '(' | '|');
                        continue;
                    }
                    'w'
                    | 'W'
                    | 's'
                    | 'S'
                    | 'b'
                    | 'B'
                    | '<'
                    | '>'
                    | 'n'
                    | 't'
                    | 'r'
                    | 'f'
                    | 'v'
                    | 'x'
                    | '1'..='9' => {
                        out.push('\\');
                        out.push(e);
                    }
                    '`' => out.push_str("\\A"),
                    '\'' => out.push_str("\\z"),
                    // Any other escaped letter or digit is the character.
                    e if e.is_alphanumeric() => out.push(e),
                    e => {
                        out.push('\\');
                        out.push(e);
                    }
                }
                at_start = false;
                continue;
            }
            '(' | ')' | '{' | '}' | '|' | '+' | '?' if basic => {
                out.push('\\');
                out.push(c);
            }
            '*' if at_start => out.push_str("\\*"),
            '^' if basic && !at_start => out.push_str("\\^"),
            '^' => {
                out.push('^');
                i += 1;
                // A `*` right after the anchor is still an ordinary one.
                at_start = true;
                continue;
            }
            '$' if basic => {
                let rest = &chars[i + 1..];
                if rest.is_empty()
                    || rest.starts_with(&['\\', ')'])
                    || rest.starts_with(&['\\', '|'])
                {
                    out.push('$');
                } else {
                    out.push_str("\\$");
                }
            }
            '(' | '|' => {
                out.push(c);
                i += 1;
                at_start = true;
                continue;
            }
            c => out.push(c),
        }
        at_start = false;
        i += 1;
    }
    Ok(out)
}

/// Compile a pattern. `.` also matches a newline, which only `sed` can meet.
pub fn compile(
    pattern: &str,
    syntax: Syntax,
    ignore_case: bool,
    sed: bool,
) -> Result<Regex, String> {
    let translated = translate(pattern, syntax, sed)?;
    let flags = Flags {
        case_insensitive: ignore_case,
        dot_all: true,
        ..Flags::default()
    };
    Regex::with_flags(&translated, flags).map_err(|e| e.message.into())
}

/// Bytes seen as text. Bytes that are not UTF-8 become one replacement
/// character each, and positions are mapped back to the bytes.
pub struct Hay<'a> {
    text: Cow<'a, str>,
    /// For text that had to be changed: pairs of position in the text and
    /// position in the bytes, one per character and one for the end.
    map: Vec<(usize, usize)>,
}

impl<'a> Hay<'a> {
    /// Wrap a line.
    pub fn new(bytes: &'a [u8]) -> Hay<'a> {
        if let Ok(text) = core::str::from_utf8(bytes) {
            return Hay {
                text: Cow::Borrowed(text),
                map: Vec::new(),
            };
        }
        let mut text = String::new();
        let mut map = Vec::new();
        let mut at = 0;
        for chunk in bytes.utf8_chunks() {
            for c in chunk.valid().chars() {
                map.push((text.len(), at));
                text.push(c);
                at += c.len_utf8();
            }
            for _ in chunk.invalid() {
                map.push((text.len(), at));
                text.push('\u{FFFD}');
                at += 1;
            }
        }
        map.push((text.len(), at));
        Hay {
            text: Cow::Owned(text),
            map,
        }
    }

    /// The text to search.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The byte position that belongs to a position in the text.
    pub fn to_bytes(&self, at: usize) -> usize {
        if self.map.is_empty() {
            return at;
        }
        let i = self.map.partition_point(|&(t, _)| t < at);
        self.map[i.min(self.map.len() - 1)].1
    }

    /// The position in the text of the first character at or after a byte.
    pub fn to_text(&self, byte: usize) -> usize {
        if self.map.is_empty() {
            let mut at = byte.min(self.text.len());
            while !self.text.is_char_boundary(at) {
                at += 1;
            }
            return at;
        }
        let i = self.map.partition_point(|&(_, b)| b < byte);
        self.map[i.min(self.map.len() - 1)].0
    }
}

enum One {
    Regex(Box<Regex>),
    /// Text without any special meaning, which is much faster to find.
    Literal {
        needle: String,
        ignore_case: bool,
    },
}

/// Several patterns of which any may match.
pub struct Matcher {
    patterns: Vec<One>,
}

fn is_plain(pattern: &str) -> bool {
    !pattern.contains([
        '.', '*', '[', ']', '^', '$', '\\', '(', ')', '{', '}', '|', '+', '?',
    ])
}

impl Matcher {
    /// Compile every pattern.
    pub fn new(patterns: &[String], syntax: Syntax, ignore_case: bool) -> Result<Matcher, String> {
        let mut out = Vec::new();
        for p in patterns {
            let plain = syntax == Syntax::Fixed || is_plain(p);
            // Folding outside ASCII is left to the engine.
            if plain && (!ignore_case || p.is_ascii()) {
                out.push(One::Literal {
                    needle: if ignore_case {
                        p.to_ascii_lowercase()
                    } else {
                        p.clone()
                    },
                    ignore_case,
                });
            } else {
                out.push(One::Regex(Box::new(compile(
                    p,
                    syntax,
                    ignore_case,
                    false,
                )?)));
            }
        }
        Ok(Matcher { patterns: out })
    }

    /// Whether any pattern occurs in the text.
    pub fn is_match(&self, text: &str) -> bool {
        self.patterns.iter().any(|p| match p {
            One::Regex(r) => r.is_match(text),
            One::Literal {
                needle,
                ignore_case: false,
            } => text.contains(needle.as_str()),
            One::Literal { needle, .. } => find_folded(text, needle, 0).is_some(),
        })
    }

    /// Whether any pattern matches the whole text.
    pub fn is_full_match(&self, text: &str) -> bool {
        self.patterns.iter().any(|p| match p {
            One::Regex(r) => r.is_full_match(text),
            One::Literal {
                needle,
                ignore_case: false,
            } => text == needle,
            One::Literal { needle, .. } => text.eq_ignore_ascii_case(needle),
        })
    }

    /// The leftmost match at or after `start`, the longest of those.
    pub fn find_at(&self, text: &str, start: usize) -> Option<(usize, usize)> {
        let mut best: Option<(usize, usize)> = None;
        for p in &self.patterns {
            let found = match p {
                One::Regex(r) => r.find_at(text, start).map(|m| (m.start(), m.end())),
                One::Literal {
                    needle,
                    ignore_case,
                } => if *ignore_case {
                    find_folded(text, needle, start)
                } else {
                    text.get(start..)
                        .and_then(|t| t.find(needle.as_str()))
                        .map(|at| at + start)
                }
                .map(|at| (at, at + needle.len())),
            };
            if let Some((s, e)) = found
                && best.is_none_or(|(bs, be)| s < bs || (s == bs && e > be))
            {
                best = Some((s, e));
            }
        }
        best
    }
}

/// Find an ASCII needle, given in lower case, without regard to case.
fn find_folded(text: &str, needle: &str, start: usize) -> Option<usize> {
    let hay = text.as_bytes();
    let needle = needle.as_bytes();
    let Some(&first) = needle.first() else {
        return (start <= hay.len()).then_some(start);
    };
    let last = hay.len().checked_sub(needle.len())?;
    let upper = first.to_ascii_uppercase();
    (start..=last).find(|&i| {
        (hay[i] == first || hay[i] == upper)
            && hay[i..i + needle.len()].eq_ignore_ascii_case(needle)
    })
}

/// Expand the replacement of `sed s`: `&`, `\1` to `\9`, `\n`, `\t`, `\&` and
/// the case changes `\U \L \u \l \E`.
pub fn expand(
    template: &str,
    caps: &Captures<'_, '_>,
    hay: &Hay<'_>,
    bytes: &[u8],
    out: &mut Vec<u8>,
) {
    #[derive(Clone, Copy)]
    enum Case {
        Upper,
        Lower,
    }
    let mut whole: Option<Case> = None;
    let mut next: Option<Case> = None;
    let mut chars = template.chars();
    let mut buf = [0; 4];
    let mut emit = |piece: &[u8], whole: Option<Case>, next: &mut Option<Case>| {
        if whole.is_none() && next.is_none() {
            out.extend_from_slice(piece);
            return;
        }
        let text = String::from_utf8_lossy(piece);
        for c in text.chars() {
            let change = next.take().or(whole);
            match change {
                Some(Case::Upper) => c.to_uppercase().for_each(|c| {
                    out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
                }),
                Some(Case::Lower) => c.to_lowercase().for_each(|c| {
                    out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
                }),
                None => out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
            }
        }
    };
    let group = |i: usize| -> &[u8] {
        caps.get(i).map_or(&[][..], |m| {
            &bytes[hay.to_bytes(m.start())..hay.to_bytes(m.end())]
        })
    };
    while let Some(c) = chars.next() {
        match c {
            '&' => emit(group(0), whole, &mut next),
            '\\' => match chars.next() {
                Some(d @ '0'..='9') => emit(group(d as usize - '0' as usize), whole, &mut next),
                Some('n') => emit(b"\n", whole, &mut next),
                Some('t') => emit(b"\t", whole, &mut next),
                Some('r') => emit(b"\r", whole, &mut next),
                Some('U') => whole = Some(Case::Upper),
                Some('L') => whole = Some(Case::Lower),
                Some('E') => whole = None,
                Some('u') => next = Some(Case::Upper),
                Some('l') => next = Some(Case::Lower),
                Some(other) => emit(other.encode_utf8(&mut buf).as_bytes(), whole, &mut next),
                None => emit(b"\\", whole, &mut next),
            },
            c => emit(c.encode_utf8(&mut buf).as_bytes(), whole, &mut next),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn basic(p: &str) -> String {
        translate(p, Syntax::Basic, false).unwrap()
    }

    #[test]
    fn basic_syntax_is_translated() {
        assert_eq!(basic(r"a\(b\)c"), "a(b)c");
        assert_eq!(basic("a(b)c"), r"a\(b\)c");
        assert_eq!(basic(r"a\{2,3\}"), "a{2,3}");
        assert_eq!(basic("a+?|{"), r"a\+\?\|\{");
        assert_eq!(basic(r"a\+\?\|b"), "a+?|b");
        assert_eq!(basic("*a"), r"\*a");
        assert_eq!(basic("^*a*"), r"^\*a*");
        assert_eq!(basic("a^b$c"), r"a\^b\$c");
        assert_eq!(basic("^ab$"), "^ab$");
        assert_eq!(basic(r"\(^a$\)"), "(^a$)");
        assert_eq!(basic(r"[\.]"), r"[\\.]");
        assert_eq!(basic("[]a]"), "[]a]");
        assert_eq!(basic("[[:digit:]x]"), "[[:digit:]x]");
        assert!(translate("[abc", Syntax::Basic, false).is_err());
        assert!(translate("a\\", Syntax::Basic, false).is_err());
    }

    #[test]
    fn odd_bytes_keep_their_positions() {
        let line = b"a\xff\xfeneedle\xc3";
        let hay = Hay::new(line);
        let m = Matcher::new(&["needle".into()], Syntax::Basic, false).unwrap();
        let (s, e) = m.find_at(hay.text(), 0).unwrap();
        assert_eq!(&line[hay.to_bytes(s)..hay.to_bytes(e)], b"needle");
        assert_eq!(hay.to_bytes(hay.text().len()), line.len());
        assert_eq!(hay.to_bytes(hay.to_text(3)), 3);
    }

    #[test]
    fn leftmost_and_longest_among_patterns() {
        let m = Matcher::new(
            &["bc".into(), "abcd".into(), "ab".into()],
            Syntax::Fixed,
            false,
        )
        .unwrap();
        assert_eq!(m.find_at("xxabcd", 0), Some((2, 6)));
        assert_eq!(m.find_at("xxabcd", 3), Some((3, 5)));
        let folded = Matcher::new(&["AbC".into()], Syntax::Fixed, true).unwrap();
        assert_eq!(folded.find_at("zzaBc", 0), Some((2, 5)));
        assert!(folded.is_full_match("ABC"));
    }
}
