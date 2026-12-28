//! Words as a shell reads them, and backslash escapes.

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

/// A line that ends in the middle of something.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellError {
    /// A `'` or `"` without its partner.
    UnclosedQuote,
    /// A backslash at the very end.
    TrailingBackslash,
}

impl fmt::Display for ShellError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ShellError::UnclosedQuote => "unclosed quote",
            ShellError::TrailingBackslash => "backslash at the end of the line",
        })
    }
}

impl core::error::Error for ShellError {}

/// Splits a line into words: quotes and backslashes work as in `sh`, and a `#`
/// at the start of a word begins a comment. Nothing is expanded, and operators
/// such as `|` are ordinary characters.
pub fn split(line: &str) -> Result<Vec<String>, ShellError> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' | '\n' | '\r' => words.extend(word.take()),
            '#' if word.is_none() => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        break;
                    }
                }
            }
            '\'' => {
                let word = word.get_or_insert_default();
                loop {
                    match chars.next().ok_or(ShellError::UnclosedQuote)? {
                        '\'' => break,
                        c => word.push(c),
                    }
                }
            }
            '"' => {
                let word = word.get_or_insert_default();
                loop {
                    match chars.next().ok_or(ShellError::UnclosedQuote)? {
                        '"' => break,
                        '\\' => match chars.next().ok_or(ShellError::UnclosedQuote)? {
                            '\n' => {}
                            e @ ('"' | '\\' | '$' | '`') => word.push(e),
                            e => {
                                word.push('\\');
                                word.push(e);
                            }
                        },
                        c => word.push(c),
                    }
                }
            }
            '\\' => match chars.next().ok_or(ShellError::TrailingBackslash)? {
                // A backslash at the end of a line joins it with the next.
                '\n' => {}
                e => word.get_or_insert_default().push(e),
            },
            c => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    Ok(words)
}

/// Writes a word so that a shell reads it back unchanged.
pub fn quote(word: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_-./,:@%+=".contains(c);
    // A word with `=` could be read as an assignment.
    if !word.is_empty() && word.chars().all(plain) && !word.contains('=') {
        return String::from(word);
    }
    let mut out = String::from("'");
    for c in word.chars() {
        if c == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

/// Quotes each word and joins them with spaces.
pub fn join<S: AsRef<str>>(words: &[S]) -> String {
    let mut out = String::new();
    for (i, word) in words.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        out.push_str(&quote(word.as_ref()));
    }
    out
}

/// Result of [`unescape`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unescaped {
    /// The bytes, which need not be UTF-8 because of `\x` and octal escapes.
    pub bytes: Vec<u8>,
    /// A `\c` was met: print nothing more, not even a newline.
    pub stop: bool,
}

/// Takes up to `max` digits of a base from the front, `None` without any.
fn number(text: &mut &str, base: u32, max: usize) -> Option<u32> {
    let mut value = None;
    for _ in 0..max {
        let Some(d) = text.chars().next().and_then(|c| c.to_digit(base)) else {
            break;
        };
        value = Some(value.unwrap_or(0u32).wrapping_mul(base).wrapping_add(d));
        *text = &text[1..];
    }
    value
}

/// Replaces the backslash escapes of `echo -e` and `printf`: `\\ \a \b \c \e
/// \f \n \r \t \v \0NNN \NNN \xHH \uHHHH \UHHHHHHHH`. Anything else stays as
/// written.
pub fn unescape(text: &str) -> Unescaped {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('\\') {
        bytes.extend_from_slice(&rest.as_bytes()[..at]);
        rest = &rest[at + 1..];
        let Some(c) = rest.chars().next() else {
            bytes.push(b'\\');
            break;
        };
        rest = &rest[c.len_utf8()..];
        let simple = match c {
            '\\' => Some(b'\\'),
            'a' => Some(7),
            'b' => Some(8),
            'e' => Some(27),
            'f' => Some(12),
            'n' => Some(b'\n'),
            'r' => Some(b'\r'),
            't' => Some(b'\t'),
            'v' => Some(11),
            'c' => return Unescaped { bytes, stop: true },
            // Octal, with or without the leading zero.
            '0' => Some(number(&mut rest, 8, 3).unwrap_or(0) as u8),
            '1'..='7' => {
                let mut tail = rest;
                let mut value = c.to_digit(8).unwrap_or(0);
                for _ in 0..2 {
                    let Some(d) = number(&mut tail, 8, 1) else {
                        break;
                    };
                    value = value * 8 + d;
                }
                rest = tail;
                Some(value as u8)
            }
            'x' => number(&mut rest, 16, 2).map(|v| v as u8),
            'u' | 'U' => {
                let mut tail = rest;
                let digits = if c == 'u' { 4 } else { 8 };
                if let Some(ch) = number(&mut tail, 16, digits).and_then(char::from_u32) {
                    bytes.extend_from_slice(ch.encode_utf8(&mut [0; 4]).as_bytes());
                    rest = tail;
                    continue;
                }
                None
            }
            _ => None,
        };
        match simple {
            Some(b) => bytes.push(b),
            None => {
                bytes.push(b'\\');
                bytes.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
            }
        }
    }
    bytes.extend_from_slice(rest.as_bytes());
    Unescaped { bytes, stop: false }
}

/// Shows any text on one line with backslash escapes for control characters.
/// [`unescape`] gives the original back.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let code = u32::from(c);
                if code < 128 {
                    out.push_str(&alloc::format!("\\x{code:02x}"));
                } else {
                    out.push_str(&alloc::format!("\\u{code:04x}"));
                }
            }
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splitting() {
        let s = |line| split(line).unwrap();
        assert_eq!(s("a  b\tc\n"), ["a", "b", "c"]);
        assert_eq!(s("'a b' \"c d\" e\\ f"), ["a b", "c d", "e f"]);
        assert_eq!(s("a'b'\"c\"d"), ["abcd"]);
        assert_eq!(s("'' \"\""), ["", ""]);
        assert_eq!(s("\"a\\\"b\\n\\$\" 'a\\n'"), ["a\"b\\n$", "a\\n"]);
        assert_eq!(s("a # b c"), ["a"]);
        assert_eq!(s("a#b '#c' # d\ne"), ["a#b", "#c", "e"]);
        assert_eq!(s("a\\\nb \\\n c"), ["ab", "c"]);
        assert!(s("").is_empty());
        for open in ["'a", "\"a", "\"a\\", "a '"] {
            assert_eq!(split(open), Err(ShellError::UnclosedQuote), "{open}");
        }
        assert_eq!(split("a\\"), Err(ShellError::TrailingBackslash));
    }

    #[test]
    fn quoting_round_trips() {
        for word in [
            "",
            "plain",
            "a b",
            "it's",
            "'",
            "\"$HOME\"",
            "a\nb",
            "#x",
            "~",
            "a=b",
            "*?[",
            "ü",
            "\\",
            "-n",
        ] {
            assert_eq!(split(&quote(word)).unwrap(), [word], "{word:?}");
        }
        assert_eq!(quote("src/main.rs"), "src/main.rs");
        assert_eq!(join(&["rm", "a b"]), "rm 'a b'");
    }

    #[test]
    fn escapes() {
        let u = |s| unescape(s).bytes;
        assert_eq!(u("a\\tb\\n"), b"a\tb\n");
        assert_eq!(u("\\a\\b\\e\\f\\r\\v\\\\"), [7, 8, 27, 12, 13, 11, 92]);
        assert_eq!(
            u("\\x41\\x4\\101\\0101\\0\\1234"),
            [65, 4, 65, 65, 0, 83, 52]
        );
        assert_eq!(u("\\u00e9\\U0001F600"), "é😀".as_bytes());
        assert_eq!(u("\\q\\é\\x\\xg\\"), "\\q\\é\\x\\xg\\".as_bytes());
        assert_eq!(u("\\\\"), b"\\");
        assert_eq!(u("x\\\\"), b"x\\");
        assert_eq!(u("\\ud800z"), b"\\ud800z");
        assert_eq!(u("\\U00110000"), b"\\U00110000");
        let stop = unescape("ab\\cde");
        assert_eq!((stop.bytes.as_slice(), stop.stop), (&b"ab"[..], true));
        for text in ["a\nb\tc\\d\r", "\0\x1b[1m\u{7f}\u{9b}é", "\\", "x\\n"] {
            let shown = escape(text);
            assert!(!shown.chars().any(char::is_control));
            assert_eq!(unescape(&shown).bytes, text.as_bytes(), "{text:?}");
        }
    }
}
