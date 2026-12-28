//! A small JSON reader and writer (RFC 8259).
//!
//! Reading is strict and bounded: nesting, size of the input and therefore
//! memory use have limits. Objects keep the order of their members. Whole
//! numbers that fit an `i64` stay exact, other numbers become `f64`.
//!
//! ```
//! use fe_util::json::{self, Value};
//!
//! let value = json::parse(r#"{"name": "ferrite", "cores": 4}"#).unwrap();
//! assert_eq!(value.get("name").and_then(Value::as_str), Some("ferrite"));
//! assert_eq!(value.to_string(), r#"{"name":"ferrite","cores":4}"#);
//! ```

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt::{self, Write};

/// Nesting accepted by [`parse`].
pub const DEFAULT_DEPTH: usize = 128;
/// Largest input accepted by [`parse`], in bytes.
pub const MAX_INPUT: usize = 16 * 1024 * 1024;
/// No limit given to [`parse_with_depth`] goes beyond this, so that the stack
/// is safe.
const HARD_DEPTH: usize = 512;

/// A JSON value.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Value {
    /// `null`.
    #[default]
    Null,
    /// `true` or `false`.
    Bool(bool),
    /// A whole number.
    Int(i64),
    /// Any other number.
    Float(f64),
    /// Text.
    String(String),
    /// A list.
    Array(Vec<Value>),
    /// Members in order. A name may appear twice, the last one counts.
    Object(Vec<(String, Value)>),
}

/// Text that is not acceptable JSON.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JsonError {
    /// What is wrong.
    pub message: &'static str,
    /// Line counted from 1.
    pub line: usize,
    /// Column counted from 1, in characters.
    pub column: usize,
}

impl fmt::Display for JsonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} at line {} column {}",
            self.message, self.line, self.column
        )
    }
}

impl core::error::Error for JsonError {}

impl Value {
    /// An empty object, to be filled with [`Value::set`].
    pub fn object() -> Value {
        Value::Object(Vec::new())
    }

    /// The member of an object.
    pub fn get(&self, name: &str) -> Option<&Value> {
        match self {
            Value::Object(members) => members
                .iter()
                .rev()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v),
            _ => None,
        }
    }

    /// The item of an array.
    pub fn at(&self, index: usize) -> Option<&Value> {
        match self {
            Value::Array(items) => items.get(index),
            _ => None,
        }
    }

    /// Changes or adds a member. Does nothing when `self` is not an object.
    pub fn set(&mut self, name: &str, value: impl Into<Value>) {
        if let Value::Object(members) = self {
            match members.iter_mut().rev().find(|(k, _)| k == name) {
                Some(member) => member.1 = value.into(),
                None => members.push((name.to_string(), value.into())),
            }
        }
    }

    /// Whether this is `null`.
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    /// The truth value.
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }

    /// The number, when it is a whole one.
    pub fn as_i64(&self) -> Option<i64> {
        match *self {
            Value::Int(i) => Some(i),
            // The range of an i64, and the round trip rules out fractions.
            Value::Float(f)
                if (-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(&f)
                    && f == (f as i64) as f64 =>
            {
                Some(f as i64)
            }
            _ => None,
        }
    }

    /// The number, when it is whole and not negative.
    pub fn as_u64(&self) -> Option<u64> {
        self.as_i64().and_then(|i| u64::try_from(i).ok())
    }

    /// The number.
    pub fn as_f64(&self) -> Option<f64> {
        match *self {
            Value::Int(i) => Some(i as f64),
            Value::Float(f) => Some(f),
            _ => None,
        }
    }

    /// The text.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(s) => Some(s),
            _ => None,
        }
    }

    /// The items.
    pub fn as_array(&self) -> Option<&[Value]> {
        match self {
            Value::Array(items) => Some(items),
            _ => None,
        }
    }

    /// The members.
    pub fn as_object(&self) -> Option<&[(String, Value)]> {
        match self {
            Value::Object(members) => Some(members),
            _ => None,
        }
    }

    /// Writes the value with line breaks and two spaces of indentation.
    pub fn to_pretty(&self) -> String {
        let mut out = String::new();
        // Writing into a String cannot fail.
        let _ = write_value(&mut out, self, Some(0));
        out
    }
}

/// Writes the value on one line without spaces. Numbers that JSON cannot say,
/// infinity and not-a-number, become `null`.
impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_value(f, self, None)
    }
}

impl From<bool> for Value {
    fn from(v: bool) -> Value {
        Value::Bool(v)
    }
}
impl From<i64> for Value {
    fn from(v: i64) -> Value {
        Value::Int(v)
    }
}
impl From<i32> for Value {
    fn from(v: i32) -> Value {
        Value::Int(v.into())
    }
}
impl From<u32> for Value {
    fn from(v: u32) -> Value {
        Value::Int(v.into())
    }
}
/// A number beyond `i64` becomes a floating point number.
impl From<u64> for Value {
    fn from(v: u64) -> Value {
        i64::try_from(v).map_or(Value::Float(v as f64), Value::Int)
    }
}
impl From<f64> for Value {
    fn from(v: f64) -> Value {
        Value::Float(v)
    }
}
impl From<&str> for Value {
    fn from(v: &str) -> Value {
        Value::String(v.to_string())
    }
}
impl From<String> for Value {
    fn from(v: String) -> Value {
        Value::String(v)
    }
}
impl<T: Into<Value>> From<Vec<T>> for Value {
    fn from(v: Vec<T>) -> Value {
        Value::Array(v.into_iter().map(Into::into).collect())
    }
}

fn write_string(out: &mut dyn Write, s: &str) -> fmt::Result {
    out.write_char('"')?;
    for c in s.chars() {
        match c {
            '"' => out.write_str("\\\"")?,
            '\\' => out.write_str("\\\\")?,
            '\n' => out.write_str("\\n")?,
            '\r' => out.write_str("\\r")?,
            '\t' => out.write_str("\\t")?,
            '\x08' => out.write_str("\\b")?,
            '\x0c' => out.write_str("\\f")?,
            c if c < ' ' => write!(out, "\\u{:04x}", u32::from(c))?,
            c => out.write_char(c)?,
        }
    }
    out.write_char('"')
}

/// `indent` is `None` for the compact form.
fn write_value(out: &mut dyn Write, value: &Value, indent: Option<usize>) -> fmt::Result {
    let newline = |out: &mut dyn Write, level: usize| -> fmt::Result {
        out.write_char('\n')?;
        for _ in 0..level {
            out.write_str("  ")?;
        }
        Ok(())
    };
    match value {
        Value::Null => out.write_str("null"),
        Value::Bool(b) => write!(out, "{b}"),
        Value::Int(i) => write!(out, "{i}"),
        // Debug keeps a ".0" or an exponent, so the number reads back as a float.
        Value::Float(f) if f.is_finite() => write!(out, "{f:?}"),
        Value::Float(_) => out.write_str("null"),
        Value::String(s) => write_string(out, s),
        Value::Array(items) => {
            out.write_char('[')?;
            let inner = indent.map(|i| i + 1);
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.write_char(',')?;
                }
                if let Some(level) = inner {
                    newline(out, level)?;
                }
                write_value(out, item, inner)?;
            }
            if let Some(level) = indent
                && !items.is_empty()
            {
                newline(out, level)?;
            }
            out.write_char(']')
        }
        Value::Object(members) => {
            out.write_char('{')?;
            let inner = indent.map(|i| i + 1);
            for (i, (name, item)) in members.iter().enumerate() {
                if i > 0 {
                    out.write_char(',')?;
                }
                if let Some(level) = inner {
                    newline(out, level)?;
                }
                write_string(out, name)?;
                out.write_str(if indent.is_some() { ": " } else { ":" })?;
                write_value(out, item, inner)?;
            }
            if let Some(level) = indent
                && !members.is_empty()
            {
                newline(out, level)?;
            }
            out.write_char('}')
        }
    }
}

struct Parser<'a> {
    text: &'a str,
    at: usize,
    depth: usize,
    max_depth: usize,
}

impl Parser<'_> {
    fn error<T>(&self, message: &'static str) -> Result<T, JsonError> {
        let before = &self.text[..self.at];
        let line_start = before.rfind('\n').map_or(0, |i| i + 1);
        Err(JsonError {
            message,
            line: before.matches('\n').count() + 1,
            column: before[line_start..].chars().count() + 1,
        })
    }

    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }

    fn eat(&mut self, b: u8) -> bool {
        let found = self.peek() == Some(b);
        self.at += usize::from(found);
        found
    }

    fn space(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.at += 1;
        }
    }

    fn word(&mut self, word: &str, value: Value) -> Result<Value, JsonError> {
        if !self.text[self.at..].starts_with(word) {
            return self.error("expected a value");
        }
        self.at += word.len();
        Ok(value)
    }

    fn value(&mut self) -> Result<Value, JsonError> {
        self.space();
        match self.peek() {
            Some(b'{') => self.nested(Parser::object),
            Some(b'[') => self.nested(Parser::array),
            Some(b'"') => Ok(Value::String(self.string()?)),
            Some(b't') => self.word("true", Value::Bool(true)),
            Some(b'f') => self.word("false", Value::Bool(false)),
            Some(b'n') => self.word("null", Value::Null),
            Some(b'-' | b'0'..=b'9') => self.number(),
            None => self.error("unexpected end"),
            _ => self.error("expected a value"),
        }
    }

    fn nested(
        &mut self,
        read: fn(&mut Self) -> Result<Value, JsonError>,
    ) -> Result<Value, JsonError> {
        if self.depth >= self.max_depth {
            return self.error("nested too deeply");
        }
        self.depth += 1;
        self.at += 1;
        let value = read(self);
        self.depth -= 1;
        value
    }

    fn array(&mut self) -> Result<Value, JsonError> {
        let mut items = Vec::new();
        self.space();
        if self.eat(b']') {
            return Ok(Value::Array(items));
        }
        loop {
            items.push(self.value()?);
            self.space();
            if self.eat(b']') {
                return Ok(Value::Array(items));
            }
            if !self.eat(b',') {
                return self.error("expected ',' or ']'");
            }
        }
    }

    fn object(&mut self) -> Result<Value, JsonError> {
        let mut members = Vec::new();
        self.space();
        if self.eat(b'}') {
            return Ok(Value::Object(members));
        }
        loop {
            self.space();
            if self.peek() != Some(b'"') {
                return self.error("expected a name in quotes");
            }
            let name = self.string()?;
            self.space();
            if !self.eat(b':') {
                return self.error("expected ':'");
            }
            let value = self.value()?;
            members.push((name, value));
            self.space();
            if self.eat(b'}') {
                return Ok(Value::Object(members));
            }
            if !self.eat(b',') {
                return self.error("expected ',' or '}'");
            }
        }
    }

    fn hex4(&mut self) -> Result<u32, JsonError> {
        let text = self.text.get(self.at..self.at + 4);
        match text.filter(|t| t.bytes().all(|b| b.is_ascii_hexdigit())) {
            Some(t) => {
                self.at += 4;
                Ok(u32::from_str_radix(t, 16).unwrap_or(0))
            }
            None => self.error("invalid \\u escape"),
        }
    }

    fn string(&mut self) -> Result<String, JsonError> {
        self.at += 1;
        let mut out = String::new();
        loop {
            // Copy the plain part in one piece.
            let rest = &self.text[self.at..];
            let plain = rest
                .bytes()
                .position(|b| b == b'"' || b == b'\\' || b < 0x20)
                .unwrap_or(rest.len());
            out.push_str(&rest[..plain]);
            self.at += plain;
            match self.peek() {
                None => return self.error("string without an end"),
                Some(b'"') => {
                    self.at += 1;
                    return Ok(out);
                }
                Some(b'\\') => {
                    self.at += 1;
                    let Some(escape) = self.peek() else {
                        return self.error("string without an end");
                    };
                    self.at += 1;
                    out.push(match escape {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\x08',
                        b'f' => '\x0c',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => self.unicode()?,
                        _ => {
                            self.at -= 1;
                            return self.error("unknown escape");
                        }
                    });
                }
                Some(_) => return self.error("control character in a string"),
            }
        }
    }

    fn unicode(&mut self) -> Result<char, JsonError> {
        let first = self.hex4()?;
        let code = if (0xD800..0xDC00).contains(&first) {
            if !(self.eat(b'\\') && self.eat(b'u')) {
                return self.error("half of a surrogate pair");
            }
            let second = self.hex4()?;
            if !(0xDC00..0xE000).contains(&second) {
                return self.error("half of a surrogate pair");
            }
            0x10000 + ((first - 0xD800) << 10) + (second - 0xDC00)
        } else {
            first
        };
        match char::from_u32(code) {
            Some(c) => Ok(c),
            None => self.error("half of a surrogate pair"),
        }
    }

    fn digits(&mut self) -> usize {
        let start = self.at;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.at += 1;
        }
        self.at - start
    }

    fn number(&mut self) -> Result<Value, JsonError> {
        let start = self.at;
        self.eat(b'-');
        let leading_zero = self.peek() == Some(b'0');
        let count = self.digits();
        if count == 0 || (leading_zero && count > 1) {
            return self.error("invalid number");
        }
        let mut whole = true;
        if self.eat(b'.') {
            whole = false;
            if self.digits() == 0 {
                return self.error("invalid number");
            }
        }
        if self.eat(b'e') || self.eat(b'E') {
            whole = false;
            if !self.eat(b'+') {
                self.eat(b'-');
            }
            if self.digits() == 0 {
                return self.error("invalid number");
            }
        }
        let text = &self.text[start..self.at];
        // "-0" keeps its sign as a float.
        if whole
            && text != "-0"
            && let Ok(i) = text.parse()
        {
            return Ok(Value::Int(i));
        }
        match text.parse::<f64>() {
            Ok(f) if f.is_finite() => Ok(Value::Float(f)),
            _ => self.error("number is too large"),
        }
    }
}

/// Reads one JSON value that makes up the whole text.
pub fn parse(text: &str) -> Result<Value, JsonError> {
    parse_with_depth(text, DEFAULT_DEPTH)
}

/// Like [`parse`] with another limit on nesting, at most 512.
pub fn parse_with_depth(text: &str, max_depth: usize) -> Result<Value, JsonError> {
    let mut parser = Parser {
        text,
        at: 0,
        depth: 0,
        max_depth: max_depth.min(HARD_DEPTH),
    };
    if text.len() > MAX_INPUT {
        return parser.error("input is too large");
    }
    let value = parser.value()?;
    parser.space();
    if parser.at < text.len() {
        return parser.error("text after the value");
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::format;
    use alloc::vec;

    #[test]
    fn reads_values() {
        let v =
            parse(r#" { "a" : [1, -2, 3.5, 1e3, true, false, null], "b": {"c": "d"}, "a2": [] } "#)
                .unwrap();
        let a = v.get("a").unwrap();
        assert_eq!(a.at(0).unwrap().as_i64(), Some(1));
        assert_eq!(a.at(1).unwrap().as_u64(), None);
        assert_eq!(a.at(2).unwrap().as_f64(), Some(3.5));
        assert_eq!(a.at(2).unwrap().as_i64(), None);
        assert_eq!(a.at(3).unwrap().as_i64(), Some(1000));
        assert_eq!(a.at(4).unwrap().as_bool(), Some(true));
        assert!(a.at(6).unwrap().is_null());
        assert_eq!(a.at(7), None);
        assert_eq!(
            v.get("b").and_then(|b| b.get("c")).and_then(Value::as_str),
            Some("d")
        );
        assert_eq!(v.get("a2").and_then(Value::as_array), Some(&[][..]));
        assert_eq!(v.get("zz"), None);
        assert_eq!(v.as_object().map(<[_]>::len), Some(3));
        assert_eq!(parse("9223372036854775807"), Ok(Value::Int(i64::MAX)));
        assert_eq!(parse("-9223372036854775808"), Ok(Value::Int(i64::MIN)));
        assert_eq!(
            parse("9223372036854775808"),
            Ok(Value::Float(9.223372036854776e18))
        );
        assert_eq!(
            parse(r#"{"a":1,"a":2}"#).unwrap().get("a"),
            Some(&Value::Int(2))
        );
    }

    #[test]
    fn strings() {
        let v = parse(r#""\"\\\/\b\f\n\r\tA\u00e9\ud83d\ude00é😀""#).unwrap();
        assert_eq!(v.as_str(), Some("\"\\/\x08\x0c\n\r\tAé😀é😀"));
        assert_eq!(parse(&v.to_string()), Ok(v));
        let all: String = (0..0x80u8).map(char::from).collect();
        let v = Value::from(all.as_str());
        assert!(!v.to_string().bytes().any(|b| b < 0x20));
        assert_eq!(parse(&v.to_string()), Ok(v));
    }

    #[test]
    fn rejects_what_the_standard_rejects() {
        for bad in [
            "",
            " ",
            "[1,]",
            "{\"a\":1,}",
            "{a:1}",
            "{\"a\" 1}",
            "[1 2]",
            "01",
            "-",
            "+1",
            "1.",
            ".5",
            "1e",
            "1e999",
            "tru",
            "nul",
            "NaN",
            "Infinity",
            "'a'",
            "\"a",
            "\"\\",
            "\"\\x\"",
            "\"\\u12\"",
            "\"\\u+123\"",
            "\"\\ud800\"",
            "\"\\ud800\\u0041\"",
            "\"\\udc00\"",
            "\"a\nb\"",
            "[1] x",
            "[",
            "{",
            "{\"a\":",
            "\u{feff}1",
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
        let e = parse("{\n  \"é\": ,\n}").unwrap_err();
        assert_eq!((e.line, e.column), (2, 8));
        assert_eq!(e.to_string(), "expected a value at line 2 column 8");
    }

    #[test]
    fn depth_is_limited() {
        let deep = |n: usize| "[".repeat(n) + &"]".repeat(n);
        assert!(parse(&deep(DEFAULT_DEPTH)).is_ok());
        assert_eq!(
            parse(&deep(DEFAULT_DEPTH + 1)).unwrap_err().message,
            "nested too deeply"
        );
        assert!(parse(&deep(100_000)).is_err());
        assert!(parse(&"{\"a\":".repeat(100_000)).is_err());
        assert!(parse_with_depth(&deep(1_000_000), usize::MAX).is_err());
        assert!(parse_with_depth("[[1]]", 1).is_err());
        assert!(parse_with_depth("[1]", 1).is_ok());
    }

    #[test]
    fn writing() {
        let mut v = Value::object();
        v.set("name", "x");
        v.set("list", vec![1, 2]);
        v.set("empty", Value::Array(vec![]));
        v.set("none", Value::object());
        v.set("f", 2.0);
        v.set("big", u64::MAX);
        v.set("nan", f64::NAN);
        v.set("name", "y");
        assert_eq!(
            v.to_string(),
            r#"{"name":"y","list":[1,2],"empty":[],"none":{},"f":2.0,"big":1.8446744073709552e19,"nan":null}"#
        );
        assert_eq!(
            Value::from(vec![Value::from(1), Value::from(vec![true])]).to_pretty(),
            "[\n  1,\n  [\n    true\n  ]\n]"
        );
        assert_eq!(format!("{}", Value::Null), "null");
    }

    #[test]
    fn numbers_read_back_exactly() {
        for f in [
            0.1,
            -0.0,
            1.0,
            1e-300,
            1.7976931348623157e308,
            5e-324,
            123456789.12345678,
        ] {
            let written = Value::Float(f).to_string();
            let Ok(Value::Float(read)) = parse(&written) else {
                panic!("{written}");
            };
            assert_eq!(read.to_bits(), f.to_bits(), "{written}");
        }
    }
}
