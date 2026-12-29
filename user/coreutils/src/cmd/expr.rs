//! `expr`: evaluate expressions.

use fe_ulib::prelude::*;
use fe_util::regex::{Flags, Regex};

use crate::util::pattern::{Syntax, translate};
use crate::util::{help_only, put, quote, warn};

const EXPR_HELP: &str = "\
Usage: expr EXPRESSION
Print the value of EXPRESSION to standard output.

Operators in order of increasing precedence:
  ARG1 | ARG2           ARG1 if it is neither null nor 0, otherwise ARG2
  ARG1 & ARG2           ARG1 if neither argument is null or 0, otherwise 0
  ARG1 < <= = == != >= > ARG2   integer comparison if both are integers, else lexical
  ARG1 + - ARG2         integer sum or difference
  ARG1 * / % ARG2       integer product, quotient, or remainder
  STRING : REGEXP       anchored pattern match of REGEXP in STRING
  match STRING REGEXP   same as STRING : REGEXP
  substr STRING POS LEN substring of STRING, POS counted from 1
  index STRING CHARS    index in STRING where any CHARS is found, or 0
  length STRING         length of STRING
  + TOKEN               interpret TOKEN as a string, even if it is a keyword
  ( EXPRESSION )        value of EXPRESSION

Exit status is 0 if EXPRESSION is neither null nor 0, 1 if it is null or 0,
2 if EXPRESSION is syntactically invalid, and 3 if an error occurred.

Options:
      --help            Show this help and exit
";

/// Evaluation failure with exit status (2 for syntax/math domain, 3 for runtime).
struct ExprError {
    code: i32,
    message: String,
}

impl ExprError {
    fn syntax(msg: impl Into<String>) -> ExprError {
        ExprError {
            code: 2,
            message: msg.into(),
        }
    }

    fn runtime(msg: impl Into<String>) -> ExprError {
        ExprError {
            code: 3,
            message: msg.into(),
        }
    }
}

/// The `expr` command.
pub fn expr(args: &[String]) -> i32 {
    if help_only(args, EXPR_HELP) {
        return 0;
    }
    let args = if args.first().map(String::as_str) == Some("--") {
        &args[1..]
    } else {
        args
    };
    if args.is_empty() {
        warn!(
            "expr",
            "missing operand\nTry 'expr --help' for more information."
        );
        return 2;
    }

    let mut parser = Parser { args, pos: 0 };
    let val = match parser.parse_or(true) {
        Ok(v) => v,
        Err(e) => {
            warn!("expr", "{}", e.message);
            return e.code;
        }
    };
    if let Some(extra) = parser.peek() {
        warn!("expr", "syntax error: unexpected argument {}", quote(extra));
        return 2;
    }

    put(format!("{val}\n").as_bytes());
    i32::from(is_null_or_zero(&val))
}

fn parse_int(s: &str) -> Option<i128> {
    if s.is_empty() {
        return None;
    }
    let body = s.strip_prefix('-').unwrap_or(s);
    if body.is_empty() || !body.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<i128>().ok()
}

fn is_null_or_zero(s: &str) -> bool {
    s.is_empty() || parse_int(s) == Some(0)
}

/// Count capturing groups in a translated ERE pattern.
fn has_capture_group(ere: &str) -> bool {
    let bytes = ere.as_bytes();
    let mut i = 0;
    let mut in_bracket = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' {
            i += 2;
            continue;
        }
        if in_bracket {
            if b == b'['
                && let Some(&kind @ (b':' | b'.' | b'=')) = bytes.get(i + 1)
            {
                i += 2;
                while i + 1 < bytes.len() {
                    if bytes[i] == kind && bytes[i + 1] == b']' {
                        i += 2;
                        break;
                    }
                    i += 1;
                }
                continue;
            }
            if b == b']' {
                in_bracket = false;
            }
            i += 1;
            continue;
        }
        if b == b'[' {
            in_bracket = true;
            i += 1;
            if bytes.get(i) == Some(&b'^') {
                i += 1;
            }
            if bytes.get(i) == Some(&b']') {
                i += 1;
            }
            continue;
        }
        if b == b'(' {
            if bytes.get(i + 1) == Some(&b'?') && bytes.get(i + 2) == Some(&b':') {
                i += 3;
                continue;
            }
            return true;
        }
        i += 1;
    }
    false
}

fn regex_match(text: &str, pattern: &str) -> Result<String, ExprError> {
    let translated = translate(pattern, Syntax::Basic, false)
        .map_err(|e| ExprError::syntax(format!("invalid regular expression: {e}")))?;
    let has_group = has_capture_group(&translated);
    // Anchor at the start of the string using a non-capturing group so `\|` stays anchored.
    let anchored = format!("\\A(?:{translated})");
    let flags = Flags {
        dot_all: true,
        ..Flags::default()
    };
    let re = Regex::with_flags(&anchored, flags)
        .map_err(|e| ExprError::syntax(format!("invalid regular expression: {e}")))?;
    match re.captures(text) {
        Some(caps) => {
            if has_group {
                Ok(caps
                    .get(1)
                    .map_or_else(String::new, |m| String::from(m.as_str())))
            } else {
                let len = caps.get(0).map_or(0, |m| m.as_str().chars().count());
                Ok(len.to_string())
            }
        }
        None => {
            if has_group {
                Ok(String::new())
            } else {
                Ok(String::from("0"))
            }
        }
    }
}

struct Parser<'a> {
    args: &'a [String],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&'a str> {
        self.args.get(self.pos).map(String::as_str)
    }

    fn next(&mut self) -> Result<&'a str, ExprError> {
        let Some(tok) = self.peek() else {
            return Err(ExprError::syntax("syntax error: missing argument"));
        };
        self.pos += 1;
        Ok(tok)
    }

    fn parse_or(&mut self, eval: bool) -> Result<String, ExprError> {
        let mut lhs = self.parse_and(eval)?;
        while self.peek() == Some("|") {
            self.pos += 1;
            let eval_rhs = eval && is_null_or_zero(&lhs);
            let rhs = self.parse_and(eval_rhs)?;
            if eval_rhs {
                lhs = if is_null_or_zero(&rhs) {
                    String::from("0")
                } else {
                    rhs
                };
            }
        }
        Ok(lhs)
    }

    fn parse_and(&mut self, eval: bool) -> Result<String, ExprError> {
        let mut lhs = self.parse_cmp(eval)?;
        while self.peek() == Some("&") {
            self.pos += 1;
            let eval_rhs = eval && !is_null_or_zero(&lhs);
            let rhs = self.parse_cmp(eval_rhs)?;
            if eval && (is_null_or_zero(&lhs) || is_null_or_zero(&rhs)) {
                lhs = String::from("0");
            }
        }
        Ok(lhs)
    }

    fn parse_cmp(&mut self, eval: bool) -> Result<String, ExprError> {
        let mut lhs = self.parse_add(eval)?;
        while let Some(op @ ("<" | "<=" | "=" | "==" | "!=" | ">=" | ">")) = self.peek() {
            self.pos += 1;
            let rhs = self.parse_add(eval)?;
            if eval {
                let ord = match (parse_int(&lhs), parse_int(&rhs)) {
                    (Some(a), Some(b)) => a.cmp(&b),
                    _ => lhs.cmp(&rhs),
                };
                let yes = match op {
                    "<" => ord.is_lt(),
                    "<=" => ord.is_le(),
                    "=" | "==" => ord.is_eq(),
                    "!=" => ord.is_ne(),
                    ">=" => ord.is_ge(),
                    ">" => ord.is_gt(),
                    _ => false,
                };
                lhs = String::from(if yes { "1" } else { "0" });
            }
        }
        Ok(lhs)
    }

    fn parse_add(&mut self, eval: bool) -> Result<String, ExprError> {
        let mut lhs = self.parse_mul(eval)?;
        while let Some(op @ ("+" | "-")) = self.peek() {
            self.pos += 1;
            let rhs = self.parse_mul(eval)?;
            if eval {
                let a = parse_int(&lhs).ok_or_else(|| ExprError::syntax("non-integer argument"))?;
                let b = parse_int(&rhs).ok_or_else(|| ExprError::syntax("non-integer argument"))?;
                let res = match op {
                    "+" => a.checked_add(b),
                    "-" => a.checked_sub(b),
                    _ => None,
                }
                .ok_or_else(|| ExprError::runtime("integer overflow"))?;
                lhs = res.to_string();
            }
        }
        Ok(lhs)
    }

    fn parse_mul(&mut self, eval: bool) -> Result<String, ExprError> {
        let mut lhs = self.parse_match(eval)?;
        while let Some(op @ ("*" | "/" | "%")) = self.peek() {
            self.pos += 1;
            let rhs = self.parse_match(eval)?;
            if eval {
                let a = parse_int(&lhs).ok_or_else(|| ExprError::syntax("non-integer argument"))?;
                let b = parse_int(&rhs).ok_or_else(|| ExprError::syntax("non-integer argument"))?;
                if (op == "/" || op == "%") && b == 0 {
                    return Err(ExprError::syntax("division by zero"));
                }
                let res = match op {
                    "*" => a.checked_mul(b),
                    "/" => a.checked_div(b),
                    "%" => a.checked_rem(b),
                    _ => None,
                }
                .ok_or_else(|| ExprError::runtime("integer overflow"))?;
                lhs = res.to_string();
            }
        }
        Ok(lhs)
    }

    fn parse_match(&mut self, eval: bool) -> Result<String, ExprError> {
        let mut lhs = self.parse_primary(eval)?;
        while self.peek() == Some(":") {
            self.pos += 1;
            let rhs = self.parse_primary(eval)?;
            if eval {
                lhs = regex_match(&lhs, &rhs)?;
            }
        }
        Ok(lhs)
    }

    fn parse_primary(&mut self, eval: bool) -> Result<String, ExprError> {
        let tok = self.next()?;
        match tok {
            "(" => {
                let val = self.parse_or(eval)?;
                match self.next() {
                    Ok(")") => Ok(val),
                    Ok(other) => Err(ExprError::syntax(format!(
                        "syntax error: expecting ')' instead of {}",
                        quote(other)
                    ))),
                    Err(_) => Err(ExprError::syntax("syntax error: expecting ')'")),
                }
            }
            ")" => Err(ExprError::syntax("syntax error: unexpected ')'")),
            "+" => Ok(String::from(self.next()?)),
            "match" => {
                let text = self.parse_primary(eval)?;
                let pat = self.parse_primary(eval)?;
                if eval {
                    regex_match(&text, &pat)
                } else {
                    Ok(String::new())
                }
            }
            "substr" => {
                let text = self.parse_primary(eval)?;
                let pos_s = self.parse_primary(eval)?;
                let len_s = self.parse_primary(eval)?;
                if !eval {
                    return Ok(String::new());
                }
                let pos = parse_int(&pos_s).unwrap_or(0);
                let len = parse_int(&len_s).unwrap_or(0);
                if pos <= 0 || len <= 0 {
                    return Ok(String::new());
                }
                let start = usize::try_from(pos - 1).unwrap_or(usize::MAX);
                let count = usize::try_from(len).unwrap_or(usize::MAX);
                Ok(text.chars().skip(start).take(count).collect())
            }
            "index" => {
                let text = self.parse_primary(eval)?;
                let chars = self.parse_primary(eval)?;
                if !eval {
                    return Ok(String::new());
                }
                let found = text
                    .chars()
                    .enumerate()
                    .find(|&(_, c)| chars.contains(c))
                    .map_or(0, |(i, _)| i + 1);
                Ok(found.to_string())
            }
            "length" => {
                let text = self.parse_primary(eval)?;
                if !eval {
                    return Ok(String::new());
                }
                Ok(text.chars().count().to_string())
            }
            other => Ok(String::from(other)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eval(items: &[&str]) -> Result<String, i32> {
        let args: Vec<String> = items.iter().map(|&s| String::from(s)).collect();
        let mut p = Parser {
            args: &args,
            pos: 0,
        };
        let v = p.parse_or(true).map_err(|e| e.code)?;
        if p.peek().is_some() {
            return Err(2);
        }
        Ok(v)
    }

    #[test]
    fn arithmetic_and_precedence() {
        assert_eq!(eval(&["2", "+", "3", "*", "4"]), Ok("14".into()));
        assert_eq!(eval(&["(", "2", "+", "3", ")", "*", "4"]), Ok("20".into()));
        assert_eq!(eval(&["17", "/", "5"]), Ok("3".into()));
        assert_eq!(eval(&["17", "%", "5"]), Ok("2".into()));
        assert_eq!(eval(&["5", "/", "0"]), Err(2));
        assert_eq!(eval(&["10", "<", "2"]), Ok("0".into()));
        assert_eq!(eval(&["abc", "<", "abd"]), Ok("1".into()));
        assert_eq!(eval(&["0", "|", "hello"]), Ok("hello".into()));
        assert_eq!(eval(&["a", "&", "b"]), Ok("a".into()));
        assert_eq!(eval(&["a", "&", "0"]), Ok("0".into()));
    }

    #[test]
    fn string_and_regex_operations() {
        assert_eq!(eval(&["length", "ferrite"]), Ok("7".into()));
        assert_eq!(eval(&["substr", "abcdef", "2", "3"]), Ok("bcd".into()));
        assert_eq!(eval(&["substr", "abcdef", "0", "3"]), Ok("".into()));
        assert_eq!(eval(&["index", "abcdef", "xe"]), Ok("5".into()));
        assert_eq!(eval(&["index", "abcdef", "xyz"]), Ok("0".into()));
        assert_eq!(eval(&["abcdef", ":", "a.."]), Ok("3".into()));
        assert_eq!(eval(&["foo=123", ":", r"foo=\([0-9]*\)"]), Ok("123".into()));
        assert!(!has_capture_group("[[:alpha:](]"));
        assert!(!has_capture_group("[]a(]"));
        assert!(!has_capture_group("[^]a(]"));
        assert!(has_capture_group("[[:alpha:]](a)"));
        assert_eq!(eval(&["abc", ":", r"x\(.*\)"]), Ok("".into()));
        assert_eq!(eval(&["+", "length"]), Ok("length".into()));
    }

    #[test]
    fn exit_codes_and_help() {
        let s = |v: &[&str]| v.iter().map(|&x| String::from(x)).collect::<Vec<_>>();
        assert_eq!(expr(&s(&["--help"])), 0);
        assert_eq!(expr(&s(&["1", "+", "1"])), 0);
        assert_eq!(expr(&s(&["1", "-", "1"])), 1);
        assert_eq!(expr(&s(&[])), 2);
    }
}
