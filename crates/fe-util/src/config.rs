//! `key = value` configuration files.
//!
//! ```text
//! # A comment.
//! theme = core-dark       # A comment after a value needs a space after the sign.
//! accent = #0B7358
//! greeting = "  quoted, with its spaces  "
//!
//! [network]
//! dhcp = yes
//! ```
//!
//! Comments, blank lines, order, spacing and the line endings survive when a
//! value is changed and the file is written back. Keys before the first
//! `[section]` belong to the top level. When a key appears twice the last one
//! counts. Keys below a section line that is broken belong to no section, so
//! that a typing mistake cannot change the settings of the section above.
//!
//! Reading never fails: a line that cannot be understood is kept as it is and
//! listed by [`Config::errors`].

use alloc::collections::BTreeSet;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt;
use core::str::FromStr;

/// A line that was not understood, or a name that cannot be written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigError {
    /// Line number counted from 1, 0 when the error is not about a line.
    pub line: usize,
    /// What is wrong.
    pub message: &'static str,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.line == 0 {
            f.write_str(self.message)
        } else {
            write!(f, "line {}: {}", self.line, self.message)
        }
    }
}

impl core::error::Error for ConfigError {}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Kind {
    /// Blank or comment.
    Trivia,
    Section(String),
    /// A section line that cannot be read. It ends the section before it.
    BadSection(&'static str),
    Entry {
        key: String,
        value: String,
        /// Where the written value sits in the line.
        start: usize,
        end: usize,
    },
    Invalid(&'static str),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Line {
    /// Without the line ending.
    raw: String,
    kind: Kind,
    /// The line ends in a carriage return, as in files written on Windows.
    cr: bool,
}

/// A configuration file held in memory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    lines: Vec<Line>,
    final_newline: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config::new()
    }
}

/// Where a comment starts: a `#` after a space that is followed by a space or
/// the end. This leaves colours such as `#0B7358` alone.
fn comment_start(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    (0..bytes.len()).find(|&i| {
        bytes[i] == b'#'
            && (i == 0 || bytes[i - 1].is_ascii_whitespace())
            && bytes.get(i + 1).is_none_or(u8::is_ascii_whitespace)
    })
}

/// Reads a quoted value. Returns it with the number of bytes it used.
fn read_quoted(s: &str) -> Option<(String, usize)> {
    let mut chars = s.char_indices();
    if chars.next()?.1 != '"' {
        return None;
    }
    let mut out = String::new();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return Some((out, i + 1)),
            '\\' => match chars.next()?.1 {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                e @ ('"' | '\\') => out.push(e),
                other => {
                    out.push('\\');
                    out.push(other);
                }
            },
            _ => out.push(c),
        }
    }
    None
}

fn encode_value(value: &str) -> String {
    let needs_quotes = value.trim() != value
        || value.starts_with('"')
        || value.chars().any(|c| c.is_control() && c != '\t')
        || comment_start(value).is_some();
    if !needs_quotes {
        return value.to_string();
    }
    quote_value(value)
}

fn quote_value(value: &str) -> String {
    let mut out = String::from("\"");
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

fn parse_line(raw: &str, first: bool) -> Kind {
    let mut skip = 0;
    if first && raw.starts_with('\u{feff}') {
        skip = '\u{feff}'.len_utf8();
    }
    let text = &raw[skip..];
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return Kind::Trivia;
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        let Some((name, tail)) = rest.split_once(']') else {
            return Kind::BadSection("section without a closing bracket");
        };
        let tail = tail.trim_start();
        if !tail.is_empty() && !tail.starts_with('#') {
            return Kind::BadSection("text after a section name");
        }
        if name.trim().is_empty() {
            return Kind::BadSection("section without a name");
        }
        return Kind::Section(name.trim().to_string());
    }
    let Some(equals) = raw.find('=') else {
        return Kind::Invalid("line without an equals sign");
    };
    let key = raw[skip..equals].trim();
    if key.is_empty() {
        return Kind::Invalid("value without a key");
    }
    let after = &raw[equals + 1..];
    let start = equals + 1 + (after.len() - after.trim_start().len());
    let rest = &raw[start..];
    if let Some((value, used)) = read_quoted(rest) {
        let tail = rest[used..].trim_start();
        if tail.is_empty() || tail.starts_with('#') {
            return Kind::Entry {
                key: key.to_string(),
                value,
                start,
                end: start + used,
            };
        }
    }
    let body = match comment_start(rest) {
        Some(i) => &rest[..i],
        None => rest,
    };
    let value = body.trim_end();
    Kind::Entry {
        key: key.to_string(),
        value: value.to_string(),
        start,
        end: start + value.len(),
    }
}

fn check_key(key: &str) -> Result<(), ConfigError> {
    let bad = key.is_empty()
        || key.trim() != key
        // A byte order mark at the start of a file is not part of the key.
        || key.starts_with(['#', '[', '\u{feff}'])
        || key.contains('=')
        || key.chars().any(char::is_control);
    if bad {
        return Err(ConfigError {
            line: 0,
            message: "invalid key",
        });
    }
    Ok(())
}

fn check_section(name: &str) -> Result<(), ConfigError> {
    let bad = name.trim() != name || name.contains(']') || name.chars().any(char::is_control);
    if bad {
        return Err(ConfigError {
            line: 0,
            message: "invalid section name",
        });
    }
    Ok(())
}

fn parse_bool(s: &str) -> Option<bool> {
    let is = |names: &[&str]| names.iter().any(|n| s.eq_ignore_ascii_case(n));
    if is(&["true", "yes", "on", "1"]) {
        Some(true)
    } else if is(&["false", "no", "off", "0"]) {
        Some(false)
    } else {
        None
    }
}

fn parse_int(s: &str) -> Option<i64> {
    let (negative, digits) = match s.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    if digits.starts_with(['+', '-']) {
        return None;
    }
    let magnitude = match digits
        .strip_prefix("0x")
        .or_else(|| digits.strip_prefix("0X"))
    {
        Some(hex) if !hex.starts_with(['+', '-']) => i128::from_str_radix(hex, 16).ok()?,
        Some(_) => return None,
        None => digits.parse::<i128>().ok()?,
    };
    i64::try_from(if negative { -magnitude } else { magnitude }).ok()
}

/// The keys of one section, or of the top level.
#[derive(Clone, Copy, Debug)]
pub struct Section<'a> {
    config: &'a Config,
    name: &'a str,
}

impl<'a> Section<'a> {
    /// Keys and values in the order of the file, repeats included.
    pub fn entries(&self) -> impl Iterator<Item = (&'a str, &'a str)> {
        let name = self.name;
        let mut current = Some("");
        self.config
            .lines
            .iter()
            .filter_map(move |line| match &line.kind {
                Kind::Section(s) => {
                    current = Some(s);
                    None
                }
                Kind::BadSection(_) => {
                    current = None;
                    None
                }
                Kind::Entry { key, value, .. } if current == Some(name) => {
                    Some((key.as_str(), value.as_str()))
                }
                _ => None,
            })
    }

    /// The text of a key.
    pub fn get(&self, key: &str) -> Option<&'a str> {
        self.entries()
            .filter(|(k, _)| *k == key)
            .last()
            .map(|(_, v)| v)
    }

    /// The text of a key, or `default` when it is missing.
    pub fn str_or(&self, key: &str, default: &'a str) -> &'a str {
        self.get(key).unwrap_or(default)
    }

    /// `true`, `yes`, `on` and `1`, or `false`, `no`, `off` and `0`. `None`
    /// when the key is missing or holds something else.
    pub fn get_bool(&self, key: &str) -> Option<bool> {
        parse_bool(self.get(key)?)
    }

    /// [`Section::get_bool`] with a default.
    pub fn bool_or(&self, key: &str, default: bool) -> bool {
        self.get_bool(key).unwrap_or(default)
    }

    /// A whole number, decimal or with `0x`.
    pub fn get_int(&self, key: &str) -> Option<i64> {
        parse_int(self.get(key)?)
    }

    /// [`Section::get_int`] with a default.
    pub fn int_or(&self, key: &str, default: i64) -> i64 {
        self.get_int(key).unwrap_or(default)
    }

    /// A finite decimal number.
    pub fn get_float(&self, key: &str) -> Option<f64> {
        self.get(key)?.parse::<f64>().ok().filter(|f| f.is_finite())
    }

    /// [`Section::get_float`] with a default.
    pub fn float_or(&self, key: &str, default: f64) -> f64 {
        self.get_float(key).unwrap_or(default)
    }

    /// Any type that can be read from text, for example `u16`.
    pub fn get_as<T: FromStr>(&self, key: &str) -> Option<T> {
        self.get(key)?.parse().ok()
    }

    /// The parts of a comma separated value, trimmed, without empty ones.
    pub fn list(&self, key: &str) -> Vec<&'a str> {
        self.get(key)
            .unwrap_or("")
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect()
    }
}

macro_rules! top_level {
    ($($(#[$doc:meta])* $name:ident($($arg:ident: $ty:ty),*) -> $ret:ty;)*) => {
        $(
            $(#[$doc])*
            pub fn $name<'a>(&'a self, $($arg: $ty),*) -> $ret {
                self.section("").$name($($arg),*)
            }
        )*
    };
}

impl Config {
    /// An empty file.
    pub fn new() -> Config {
        Config {
            lines: Vec::new(),
            final_newline: true,
        }
    }

    /// Reads the text of a file.
    pub fn parse(text: &str) -> Config {
        let final_newline = text.is_empty() || text.ends_with('\n');
        let body = text.strip_suffix('\n').unwrap_or(text);
        let lines = if text.is_empty() {
            Vec::new()
        } else {
            body.split('\n')
                .enumerate()
                .map(|(i, raw)| {
                    let (raw, cr) = raw
                        .strip_suffix('\r')
                        .map_or((raw, false), |raw| (raw, true));
                    Line {
                        kind: parse_line(raw, i == 0),
                        raw: raw.to_string(),
                        cr,
                    }
                })
                .collect()
        };
        Config {
            lines,
            final_newline,
        }
    }

    /// Lines that were not understood.
    pub fn errors(&self) -> Vec<ConfigError> {
        self.lines
            .iter()
            .enumerate()
            .filter_map(|(i, line)| match line.kind {
                Kind::Invalid(message) | Kind::BadSection(message) => Some(ConfigError {
                    line: i + 1,
                    message,
                }),
                _ => None,
            })
            .collect()
    }

    /// The names of the sections in order, each once.
    pub fn sections(&self) -> Vec<&str> {
        let mut seen = BTreeSet::new();
        self.lines
            .iter()
            .filter_map(|line| match &line.kind {
                Kind::Section(name) => Some(name.as_str()),
                _ => None,
            })
            .filter(|&name| seen.insert(name))
            .collect()
    }

    /// The keys below `[name]`. The empty name is the top level.
    pub fn section<'a>(&'a self, name: &'a str) -> Section<'a> {
        Section { config: self, name }
    }

    top_level! {
        /// The text of a top level key.
        get(key: &str) -> Option<&'a str>;
        /// The text of a top level key, or `default`.
        str_or(key: &str, default: &'a str) -> &'a str;
        /// See [`Section::get_bool`].
        get_bool(key: &str) -> Option<bool>;
        /// See [`Section::bool_or`].
        bool_or(key: &str, default: bool) -> bool;
        /// See [`Section::get_int`].
        get_int(key: &str) -> Option<i64>;
        /// See [`Section::int_or`].
        int_or(key: &str, default: i64) -> i64;
        /// See [`Section::get_float`].
        get_float(key: &str) -> Option<f64>;
        /// See [`Section::float_or`].
        float_or(key: &str, default: f64) -> f64;
        /// See [`Section::list`].
        list(key: &str) -> Vec<&'a str>;
    }

    /// See [`Section::get_as`].
    pub fn get_as<T: FromStr>(&self, key: &str) -> Option<T> {
        self.section("").get_as(key)
    }

    /// Changes or adds a top level key.
    pub fn set(&mut self, key: &str, value: &str) -> Result<(), ConfigError> {
        self.set_in("", key, value)
    }

    /// Changes or adds a key below `[section]`, creating the section when
    /// needed.
    pub fn set_in(&mut self, section: &str, key: &str, value: &str) -> Result<(), ConfigError> {
        check_section(section)?;
        check_key(key)?;
        if let Some(i) = self.matching(section, key).last() {
            self.rewrite(*i, value);
            return Ok(());
        }
        // New lines end like the first one does.
        let cr = self.lines.first().is_some_and(|l| l.cr);
        let entry = entry_line(key, value, cr);
        match self.insertion_point(section) {
            Some(at) => {
                // The line before may have been the last one, without an end.
                if let Some(before) = at.checked_sub(1) {
                    self.lines[before].cr |= cr;
                }
                self.lines.insert(at, entry);
            }
            None => {
                if let Some(last) = self.lines.last_mut() {
                    last.cr |= cr;
                }
                if self.lines.last().is_some_and(|l| !l.raw.trim().is_empty()) {
                    self.lines.push(Line {
                        raw: String::new(),
                        kind: Kind::Trivia,
                        cr,
                    });
                }
                let mut raw = String::from("[");
                raw.push_str(section);
                raw.push(']');
                self.lines.push(Line {
                    raw,
                    kind: Kind::Section(section.to_string()),
                    cr,
                });
                self.lines.push(entry);
                self.final_newline = true;
            }
        }
        Ok(())
    }

    /// Removes a top level key. Returns whether it was there.
    pub fn remove(&mut self, key: &str) -> bool {
        self.remove_in("", key)
    }

    /// Removes every line that sets a key in a section.
    pub fn remove_in(&mut self, section: &str, key: &str) -> bool {
        let found = self.matching(section, key);
        for &i in found.iter().rev() {
            self.lines.remove(i);
        }
        !found.is_empty()
    }

    fn matching(&self, section: &str, key: &str) -> Vec<usize> {
        let mut current = Some("");
        let mut out = Vec::new();
        for (i, line) in self.lines.iter().enumerate() {
            match &line.kind {
                Kind::Section(s) => current = Some(s.as_str()),
                Kind::BadSection(_) => current = None,
                Kind::Entry { key: k, .. } if current == Some(section) && k == key => out.push(i),
                _ => {}
            }
        }
        out
    }

    fn rewrite(&mut self, index: usize, new: &str) {
        let line = &mut self.lines[index];
        let Kind::Entry {
            value, start, end, ..
        } = &mut line.kind
        else {
            return;
        };
        if value == new {
            return;
        }
        let mut head = line.raw[..*start].to_string();
        let tail = line.raw[*end..].to_string();
        let tail_trimmed = tail.trim_start();
        let tight_comment = tail_trimmed.starts_with('#')
            && tail_trimmed
                .as_bytes()
                .get(1)
                .is_some_and(|b| !b.is_ascii_whitespace());
        let encoded = if tight_comment {
            quote_value(new)
        } else {
            encode_value(new)
        };
        // `key =` with nothing after it gets the same spacing on both sides.
        if head.ends_with(" =") && !encoded.is_empty() {
            head.push(' ');
        }
        *start = head.len();
        *end = head.len() + encoded.len();
        head.push_str(&encoded);
        if tail.starts_with('#') {
            head.push(' ');
        }
        head.push_str(&tail);
        line.raw = head;
        *value = new.to_string();
    }

    /// The line number at which a new key of a section belongs, `None` when
    /// the section does not exist.
    fn insertion_point(&self, section: &str) -> Option<usize> {
        let is_header = |l: &Line| matches!(l.kind, Kind::Section(_) | Kind::BadSection(_));
        let start = if section.is_empty() {
            0
        } else {
            1 + self
                .lines
                .iter()
                .rposition(|l| matches!(&l.kind, Kind::Section(s) if s == section))?
        };
        let end = self.lines[start..]
            .iter()
            .position(is_header)
            .map_or(self.lines.len(), |i| start + i);
        if let Some(i) = self.lines[start..end]
            .iter()
            .rposition(|l| matches!(l.kind, Kind::Entry { .. }))
        {
            return Some(start + i + 1);
        }
        let mut at = end;
        // Comments directly above the next header describe that section.
        if end < self.lines.len() {
            while at > start && self.lines[at - 1].raw.trim_start().starts_with('#') {
                at -= 1;
            }
        }
        while at > start && self.lines[at - 1].raw.trim().is_empty() {
            at -= 1;
        }
        Some(at)
    }
}

fn entry_line(key: &str, value: &str, cr: bool) -> Line {
    let mut raw = String::from(key);
    raw.push_str(" = ");
    let start = raw.len();
    let encoded = encode_value(value);
    raw.push_str(&encoded);
    let end = raw.len();
    if encoded.is_empty() {
        raw.truncate(start - 1);
    }
    let (start, end) = (start.min(raw.len()), end.min(raw.len()));
    Line {
        kind: Kind::Entry {
            key: key.to_string(),
            value: value.to_string(),
            start,
            end,
        },
        raw,
        cr,
    }
}

/// Writes the file back.
impl fmt::Display for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, line) in self.lines.iter().enumerate() {
            f.write_str(&line.raw)?;
            if line.cr {
                f.write_str("\r")?;
            }
            if i + 1 < self.lines.len() || self.final_newline {
                f.write_str("\n")?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::format;

    const SAMPLE: &str = "\
# Ferrite settings
theme = core-dark   # the look
accent = #0B7358
  scale=1.5
empty =
name = \"  two  spaces  \" # quoted

[network]
# wired only
dhcp = yes
mtu = 0x5DC

[services]
enabled = sshd, netd ,, remoted
";

    #[test]
    fn reads_values() {
        let c = Config::parse(SAMPLE);
        assert!(c.errors().is_empty());
        assert_eq!(c.get("theme"), Some("core-dark"));
        assert_eq!(c.get("accent"), Some("#0B7358"));
        assert_eq!(c.float_or("scale", 1.0), 1.5);
        assert_eq!(c.get("empty"), Some(""));
        assert_eq!(c.get("name"), Some("  two  spaces  "));
        assert_eq!(c.get("dhcp"), None);
        assert_eq!(c.section("network").get_bool("dhcp"), Some(true));
        assert_eq!(c.section("network").get_int("mtu"), Some(1500));
        assert_eq!(c.section("network").get_as::<u8>("mtu"), None);
        assert_eq!(
            c.section("services").list("enabled"),
            ["sshd", "netd", "remoted"]
        );
        assert_eq!(c.sections(), ["network", "services"]);
        assert_eq!(c.str_or("missing", "x"), "x");
        assert!(c.bool_or("theme", true));
        assert_eq!(c.int_or("scale", 7), 7);
    }

    #[test]
    fn unchanged_files_are_written_back_byte_for_byte() {
        for text in [
            SAMPLE,
            "",
            "a=1",
            "a = 1\r\n# c\r\n",
            "\u{feff}a = 1\n",
            "\n\n",
            "garbage\n[x\n= 3\n",
        ] {
            assert_eq!(Config::parse(text).to_string(), text, "{text:?}");
        }
        assert_eq!(Config::parse("\u{feff}a = 1\n").get("a"), Some("1"));
        assert_eq!(Config::parse("a = 1\r\n").get("a"), Some("1"));
    }

    #[test]
    fn changing_a_value_keeps_comments_and_layout() {
        let mut c = Config::parse(SAMPLE);
        c.set("theme", "paper").unwrap();
        c.set("scale", "2").unwrap();
        c.set("empty", "now").unwrap();
        c.set_in("network", "dhcp", "no").unwrap();
        let out = c.to_string();
        let expected = SAMPLE
            .replace(
                "theme = core-dark   # the look",
                "theme = paper   # the look",
            )
            .replace("  scale=1.5", "  scale=2")
            .replace("empty =", "empty = now")
            .replace("dhcp = yes", "dhcp = no");
        assert_eq!(out, expected);
        assert_eq!(Config::parse(&out), c);
    }

    #[test]
    fn new_keys_go_where_they_belong() {
        let mut c = Config::parse(SAMPLE);
        c.set("wallpaper", "strata").unwrap();
        c.set_in("network", "dns", "1.1.1.1").unwrap();
        c.set_in("sound", "volume", "3").unwrap();
        let out = c.to_string();
        assert!(
            out.contains("# quoted\nwallpaper = strata\n\n[network]"),
            "{out}"
        );
        assert!(
            out.contains("mtu = 0x5DC\ndns = 1.1.1.1\n\n[services]"),
            "{out}"
        );
        assert!(out.ends_with("remoted\n\n[sound]\nvolume = 3\n"), "{out}");
        assert_eq!(Config::parse(&out), c);

        // A comment that belongs to a section stays with it.
        let mut c = Config::parse("# top\n\n# about net\n[net]\n");
        c.set("a", "1").unwrap();
        assert_eq!(c.to_string(), "# top\na = 1\n\n# about net\n[net]\n");
        c.set_in("net", "b", "2").unwrap();
        assert!(c.to_string().ends_with("[net]\nb = 2\n"));

        let mut c = Config::new();
        c.set("a", "").unwrap();
        assert_eq!(c.to_string(), "a =\n");
        c.set("a", "x").unwrap();
        assert_eq!(c.to_string(), "a = x\n");
        let mut c = Config::parse("a = 1");
        c.set_in("s", "k", "v").unwrap();
        assert_eq!(c.to_string(), "a = 1\n\n[s]\nk = v\n");
    }

    #[test]
    fn any_value_survives_a_round_trip() {
        for value in [
            "",
            " ",
            "plain",
            " lead",
            "trail ",
            "a # b",
            "# start",
            "#",
            "#FF0000",
            "a #b",
            "\"quoted\"",
            "\"open",
            "back\\slash",
            "two\nlines",
            "tab\there",
            "cr\r",
            "ünïcode = [x]",
            "\"a\" # b",
        ] {
            let mut c = Config::parse("k = old # note\n");
            c.set("k", value).unwrap();
            let written = c.to_string();
            let read = Config::parse(&written);
            assert_eq!(read.get("k"), Some(value), "{written:?}");
            assert!(written.contains("# note"), "{written:?}");
            assert_eq!(written.lines().count(), 1, "{written:?}");
            let mut fresh = Config::new();
            fresh.set("k", value).unwrap();
            assert_eq!(Config::parse(&fresh.to_string()).get("k"), Some(value));
        }
        // The space before a comment is kept when the value was empty.
        let mut c = Config::parse("k = # note\n");
        assert_eq!(c.get("k"), Some(""));
        c.set("k", "v").unwrap();
        assert_eq!(c.to_string(), "k = v # note\n");
    }

    #[test]
    fn repeats_and_removal() {
        let mut c = Config::parse("a = 1\nb = 2\na = 3\n[s]\na = 4\n");
        assert_eq!(c.get("a"), Some("3"));
        c.set("a", "5").unwrap();
        assert_eq!(c.to_string(), "a = 1\nb = 2\na = 5\n[s]\na = 4\n");
        assert!(c.remove("a"));
        assert!(!c.remove("a"));
        assert_eq!(c.to_string(), "b = 2\n[s]\na = 4\n");
        assert_eq!(c.section("s").get("a"), Some("4"));
        assert!(c.remove_in("s", "a"));
    }

    #[test]
    fn windows_line_endings_are_kept() {
        let mut c = Config::parse("k =\r\nz = 1\r\n[s]\r\nb = 2");
        c.set("k", "v").unwrap();
        c.set("n", "2").unwrap();
        c.set_in("s", "c", "3").unwrap();
        c.set_in("t", "d", "4").unwrap();
        assert_eq!(
            c.to_string(),
            "k = v\r\nz = 1\r\nn = 2\r\n[s]\r\nb = 2\r\nc = 3\r\n\r\n[t]\r\nd = 4\r\n"
        );
        assert_eq!(Config::parse(&c.to_string()), c);
    }

    #[test]
    fn keys_below_a_broken_section_line_belong_to_no_section() {
        let text = "top = 0\n[a]\nx = 1\n[b\nx = 2\ny = 3\n[c]\nz = 4\n";
        let mut c = Config::parse(text);
        assert_eq!(c.section("a").get("x"), Some("1"));
        assert_eq!(c.section("a").get("y"), None);
        assert_eq!(c.get("x"), None);
        assert_eq!(c.section("c").get("z"), Some("4"));
        c.set_in("a", "y", "5").unwrap();
        assert_eq!(c.to_string(), text.replace("x = 1\n", "x = 1\ny = 5\n"));
        let mut c = Config::parse("[broken\nk = 1\n");
        c.set("k", "2").unwrap();
        assert_eq!(c.to_string(), "k = 2\n[broken\nk = 1\n");
        assert_eq!(c.get("k"), Some("2"));
    }

    #[test]
    fn many_sections_are_listed_quickly() {
        let text: String = (0..50_000).map(|i| format!("[s{i}]\n[s0]\n")).collect();
        assert_eq!(Config::parse(&text).sections().len(), 50_000);
    }

    #[test]
    fn bad_lines_are_reported() {
        let c = Config::parse("ok = 1\njunk\n[open\n[a] b\n= 2\n[]\n");
        let lines: Vec<usize> = c.errors().iter().map(|e| e.line).collect();
        assert_eq!(lines, [2, 3, 4, 5, 6]);
        assert_eq!(c.get("ok"), Some("1"));
        assert_eq!(
            format!("{}", c.errors()[0]),
            "line 2: line without an equals sign"
        );
    }

    #[test]
    fn names_that_would_break_the_file_are_refused() {
        let mut c = Config::new();
        for key in ["", " a", "a=b", "#a", "[a", "a\nb", "\u{feff}a"] {
            assert!(c.set(key, "v").is_err(), "{key:?}");
        }
        for section in ["a]", "a\n", " a"] {
            assert!(c.set_in(section, "k", "v").is_err(), "{section:?}");
        }
        assert_eq!(c.to_string(), "");
    }

    #[test]
    fn numbers() {
        assert_eq!(parse_int("-9223372036854775808"), Some(i64::MIN));
        assert_eq!(parse_int("9223372036854775808"), None);
        assert_eq!(parse_int("-0x10"), Some(-16));
        assert_eq!(parse_int("+5"), Some(5));
        for bad in ["", "-", "0x", "--1", "+-1", "0x-1", "1.5", "1 "] {
            assert_eq!(parse_int(bad), None, "{bad}");
        }
        assert_eq!(Config::parse("a = inf").get_float("a"), None);
    }

    #[test]
    fn set_preserves_tight_hash_comment_roundtrip() {
        let mut cfg = Config::parse("k = \"old\" #note\n");
        assert_eq!(cfg.get("k"), Some("old"));
        cfg.set("k", "new").unwrap();
        let reparsed = Config::parse(&cfg.to_string());
        assert_eq!(reparsed.get("k"), Some("new"));
    }
}
