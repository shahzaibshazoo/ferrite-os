//! Regular expressions that run in linear time.
//!
//! The syntax is that of Perl, Python and `grep -E`:
//!
//! * `.` `[a-z]` `[^x]` `[[:alpha:]]` `\d \w \s` and `\D \W \S`
//! * `* + ? {m} {m,} {,n} {m,n}`, lazy with a following `?`
//! * `|`, `(group)`, `(?:not captured)`, `(?<name>...)`, `(?P<name>...)`
//! * `^ $` for the text, or for lines with the `m` flag, `\A \z`
//! * `\b \B` for word boundaries, `\< \>` for the start and end of a word
//! * flags `i`, `m` and `s` as `(?i)` or `(?i:...)`, or through [`Flags`]
//!
//! There are no back references and no look around, which is what allows the
//! time limit: it grows with the length of the pattern times the length of the
//! text and never faster. Patterns are limited in length, size and nesting.
//!
//! Match positions are those of Perl and Python. One difference: when a
//! repeated group can match nothing, as in `(a*)*`, the group may report its
//! last round that consumed something where Python reports an empty one.
//!
//! `$` means the very end, also when the text ends in a newline. Positions are
//! byte offsets. `\d` is the ten ASCII digits, `\w` and `\s` follow Unicode.
//!
//! ```
//! use fe_util::regex::Regex;
//!
//! let date = Regex::new(r"(\d{4})-(\d\d)-(\d\d)").unwrap();
//! let found = date.captures("due 2026-12-28.").unwrap();
//! assert_eq!(found.text(2), "12");
//! assert_eq!(date.replace_all("2026-12-28", "$3.$2.$1"), "28.12.2026");
//! ```

mod compile;
mod parse;
mod vm;

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt;
use core::ops::Range;

use compile::Program;
use vm::{Mode, UNSET};

/// Longest pattern accepted, in bytes.
pub const MAX_PATTERN: usize = 4096;
/// Deepest nesting of groups.
pub const MAX_DEPTH: usize = 100;
/// Most capturing groups.
pub const MAX_GROUPS: usize = 64;
/// Largest count in `{m,n}`.
pub const MAX_REPEAT: u32 = 1000;
/// Most instructions of a compiled pattern. Counted repetitions of groups are
/// what usually reaches this.
pub const MAX_PROGRAM: usize = 8000;
/// Most instructions times groups, which bounds the work to find the groups.
const MAX_GROUP_WORK: usize = 100_000;

/// A pattern that was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegexError {
    /// What is wrong.
    pub message: &'static str,
    /// Byte offset in the pattern, 0 when it concerns the whole pattern.
    pub position: usize,
}

impl fmt::Display for RegexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.position == 0 {
            f.write_str(self.message)
        } else {
            write!(f, "{} at position {}", self.message, self.position)
        }
    }
}

impl core::error::Error for RegexError {}

/// Settings that hold for the whole pattern.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Flags {
    /// Upper and lower case are the same.
    pub case_insensitive: bool,
    /// `^` and `$` also match at the start and end of each line.
    pub multiline: bool,
    /// `.` also matches a newline.
    pub dot_all: bool,
}

/// A stretch of the text that matched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Match<'t> {
    text: &'t str,
    start: usize,
    end: usize,
}

impl<'t> Match<'t> {
    /// Byte offset of the first matched byte.
    pub fn start(&self) -> usize {
        self.start
    }
    /// Byte offset behind the match.
    pub fn end(&self) -> usize {
        self.end
    }
    /// Both offsets.
    pub fn range(&self) -> Range<usize> {
        self.start..self.end
    }
    /// The matched text.
    pub fn as_str(&self) -> &'t str {
        &self.text[self.start..self.end]
    }
    /// Whether nothing was consumed.
    pub fn is_empty(&self) -> bool {
        self.start == self.end
    }
    /// Length in bytes.
    pub fn len(&self) -> usize {
        self.end - self.start
    }
}

/// A match with its groups.
#[derive(Clone, Debug)]
pub struct Captures<'r, 't> {
    regex: &'r Regex,
    text: &'t str,
    slots: Vec<usize>,
}

impl<'t> Captures<'_, 't> {
    /// Group `i`, where 0 is the whole match. `None` when the group took no
    /// part or does not exist.
    pub fn get(&self, i: usize) -> Option<Match<'t>> {
        let pair = self.slots.get(i.checked_mul(2)?..)?.get(..2)?;
        let (start, end) = (pair[0], pair[1]);
        (start != UNSET && end != UNSET && start <= end).then_some(Match {
            text: self.text,
            start,
            end,
        })
    }

    /// The text of group `i`, empty when there is none.
    pub fn text(&self, i: usize) -> &'t str {
        self.get(i).map_or("", |m| m.as_str())
    }

    /// A group by its name.
    pub fn name(&self, name: &str) -> Option<Match<'t>> {
        self.get(self.regex.group_index(name)?)
    }

    /// Appends `template` with `$1`, `${1}`, `$name`, `${name}`, `$0` or `$&`
    /// replaced by the groups. `$$` is a dollar sign. A group that does not
    /// exist is empty.
    pub fn expand(&self, template: &str, out: &mut String) {
        let mut rest = template;
        while let Some(at) = rest.find('$') {
            out.push_str(&rest[..at]);
            rest = &rest[at + 1..];
            if let Some(after) = rest.strip_prefix('$') {
                out.push('$');
                rest = after;
            } else if let Some(after) = rest.strip_prefix('&') {
                out.push_str(self.text(0));
                rest = after;
            } else if let Some((name, after)) =
                rest.strip_prefix('{').and_then(|r| r.split_once('}'))
            {
                self.push_group(name, out);
                rest = after;
            } else {
                let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
                let length = if digits > 0 {
                    digits
                } else {
                    rest.find(|c: char| !parse::is_word(c))
                        .unwrap_or(rest.len())
                };
                if length == 0 {
                    out.push('$');
                } else {
                    self.push_group(&rest[..length], out);
                    rest = &rest[length..];
                }
            }
        }
        out.push_str(rest);
    }

    fn push_group(&self, name: &str, out: &mut String) {
        let found = if !name.is_empty() && name.bytes().all(|b| b.is_ascii_digit()) {
            name.parse().ok().and_then(|i| self.get(i))
        } else {
            self.name(name)
        };
        if let Some(m) = found {
            out.push_str(m.as_str());
        }
    }
}

/// A compiled pattern.
#[derive(Debug)]
pub struct Regex {
    program: Program,
    names: Vec<Option<String>>,
}

/// Puts a backslash before everything that has a meaning in a pattern.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if "\\.+*?()|[]{}^$".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

impl Regex {
    /// Compiles a pattern.
    pub fn new(pattern: &str) -> Result<Regex, RegexError> {
        Regex::with_flags(pattern, Flags::default())
    }

    /// Compiles a pattern with settings.
    pub fn with_flags(pattern: &str, flags: Flags) -> Result<Regex, RegexError> {
        if pattern.len() > MAX_PATTERN {
            return Err(RegexError {
                message: "pattern is too long",
                position: 0,
            });
        }
        let parsed = parse::parse(pattern, flags)?;
        let program = compile::compile(&parsed.node)?;
        if program.insts.len().saturating_mul(parsed.names.len()) > MAX_GROUP_WORK {
            return Err(RegexError {
                message: "pattern is too large",
                position: 0,
            });
        }
        Ok(Regex {
            program,
            names: parsed.names,
        })
    }

    /// Number of capturing groups, not counting the whole match.
    pub fn group_count(&self) -> usize {
        self.names.len() - 1
    }

    /// The number of a named group.
    pub fn group_index(&self, name: &str) -> Option<usize> {
        self.names.iter().position(|n| n.as_deref() == Some(name))
    }

    fn span(&self, text: &str, start: usize, mode: Mode) -> Option<(usize, usize)> {
        if !text.is_char_boundary(start) {
            return None;
        }
        let mut slots = [UNSET; 2];
        vm::run(&self.program, text, start, mode, &mut slots).then_some((slots[0], slots[1]))
    }

    /// Whether the pattern occurs anywhere in the text.
    pub fn is_match(&self, text: &str) -> bool {
        // Without positions to report, the search stops at the first sign.
        vm::run(&self.program, text, 0, Mode::Search, &mut [])
    }

    /// Whether the pattern matches the text from start to end.
    pub fn is_full_match(&self, text: &str) -> bool {
        self.span(text, 0, Mode::Whole).is_some()
    }

    /// The first match.
    pub fn find<'t>(&self, text: &'t str) -> Option<Match<'t>> {
        self.find_at(text, 0)
    }

    /// The first match that begins at or after `start`. What comes before still
    /// counts for `^` and `\b`. `None` when `start` is not inside the text.
    pub fn find_at<'t>(&self, text: &'t str, start: usize) -> Option<Match<'t>> {
        let (start, end) = self.span(text, start, Mode::Search)?;
        Some(Match { text, start, end })
    }

    /// All matches that do not overlap, from left to right.
    pub fn find_iter<'r, 't>(&'r self, text: &'t str) -> FindIter<'r, 't> {
        FindIter {
            regex: self,
            text,
            at: Some(0),
            last_end: None,
        }
    }

    /// The first match with its groups.
    pub fn captures<'r, 't>(&'r self, text: &'t str) -> Option<Captures<'r, 't>> {
        self.captures_at(text, 0)
    }

    /// Like [`Regex::find_at`], with groups.
    pub fn captures_at<'r, 't>(&'r self, text: &'t str, start: usize) -> Option<Captures<'r, 't>> {
        let found = self.find_at(text, start)?;
        Some(self.groups_of(found))
    }

    /// Finds the groups of a match that is already located. Looking for the
    /// place first and for the groups second saves copying while searching.
    fn groups_of<'r, 't>(&'r self, found: Match<'t>) -> Captures<'r, 't> {
        let mut slots = vec![UNSET; 2 * self.names.len()];
        if self.group_count() == 0
            || !vm::run(
                &self.program,
                found.text,
                found.start,
                Mode::Anchored,
                &mut slots,
            )
        {
            slots[0] = found.start;
            slots[1] = found.end;
        }
        Captures {
            regex: self,
            text: found.text,
            slots,
        }
    }

    /// The groups of all matches.
    pub fn captures_iter<'r, 't>(
        &'r self,
        text: &'t str,
    ) -> impl Iterator<Item = Captures<'r, 't>> + use<'r, 't> {
        self.find_iter(text).map(|m| self.groups_of(m))
    }

    fn replace_up_to(&self, text: &str, template: &str, limit: usize) -> String {
        let mut out = String::new();
        let mut copied = 0;
        let literal = !template.contains('$');
        for m in self.find_iter(text).take(limit) {
            out.push_str(&text[copied..m.start]);
            if literal {
                out.push_str(template);
            } else {
                self.groups_of(m).expand(template, &mut out);
            }
            copied = m.end;
        }
        out.push_str(&text[copied..]);
        out
    }

    /// Replaces the first match, see [`Captures::expand`] for the template.
    pub fn replace(&self, text: &str, template: &str) -> String {
        self.replace_up_to(text, template, 1)
    }

    /// Replaces every match.
    pub fn replace_all(&self, text: &str, template: &str) -> String {
        self.replace_up_to(text, template, usize::MAX)
    }

    /// The pieces between the matches. A match at either end gives an empty
    /// piece there.
    pub fn split<'t>(&self, text: &'t str) -> Vec<&'t str> {
        let mut pieces = Vec::new();
        let mut from = 0;
        for m in self.find_iter(text) {
            // An empty match at the very start or end separates nothing.
            if m.is_empty() && (m.start == 0 || m.start == text.len()) {
                continue;
            }
            pieces.push(&text[from..m.start]);
            from = m.end;
        }
        pieces.push(&text[from..]);
        pieces
    }
}

/// Matches from left to right. An empty match right behind another match is
/// left out, as `sed` does it.
#[derive(Clone, Debug)]
pub struct FindIter<'r, 't> {
    regex: &'r Regex,
    text: &'t str,
    /// Where to search next, `None` when done.
    at: Option<usize>,
    last_end: Option<usize>,
}

impl<'t> Iterator for FindIter<'_, 't> {
    type Item = Match<'t>;

    fn next(&mut self) -> Option<Match<'t>> {
        loop {
            let at = self.at?;
            let Some(m) = self.regex.find_at(self.text, at) else {
                self.at = None;
                return None;
            };
            let step = |from: usize| {
                self.text[from..]
                    .chars()
                    .next()
                    .map(|c| from + c.len_utf8())
            };
            if m.is_empty() {
                self.at = step(m.end);
                if self.last_end == Some(m.end) {
                    continue;
                }
            } else {
                self.at = Some(m.end);
            }
            self.last_end = Some(m.end);
            return Some(m);
        }
    }
}

#[cfg(test)]
mod tests;
