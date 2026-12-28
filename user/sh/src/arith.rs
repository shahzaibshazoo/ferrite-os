//! Arithmetic of `$((...))`, `((...))` and `let`: 64 bit integers with the
//! operators of C, plus `**`.

use fe_ulib::prelude::*;

/// Most tokens in one expression. It bounds how deep the tree can get.
const MAX_TOKENS: usize = 4000;
/// Most parentheses and unary operators inside each other.
const MAX_NESTING: u32 = 80;
/// How often a variable may refer to another expression.
const MAX_INDIRECTION: u32 = 16;

/// Where variables of an expression live.
pub trait Variables {
    /// The value, empty if unset. An error stops the evaluation.
    fn read(&mut self, name: &str, index: Option<i64>) -> Result<String, String>;
    /// Store a value.
    fn write(&mut self, name: &str, index: Option<i64>, value: i64) -> Result<(), String>;
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Number(i64),
    Name(String),
    Op(&'static str),
}

const OPERATORS: &[&str] = &[
    "<<=", ">>=", "**=", "&&=", "||=", "++", "--", "**", "<<", ">>", "<=", ">=", "==", "!=", "&&",
    "||", "+=", "-=", "*=", "/=", "%=", "&=", "^=", "|=", "+", "-", "*", "/", "%", "<", ">", "=",
    "!", "~", "&", "^", "|", "?", ":", ",", "(", ")", "[", "]",
];

fn digit_value(c: char, base: u32) -> Option<u32> {
    let value = match c {
        '0'..='9' => c as u32 - '0' as u32,
        'a'..='z' => c as u32 - 'a' as u32 + 10,
        'A'..='Z' if base <= 36 => c as u32 - 'A' as u32 + 10,
        'A'..='Z' => c as u32 - 'A' as u32 + 36,
        '@' => 62,
        '_' => 63,
        _ => return None,
    };
    (value < base).then_some(value)
}

/// A constant such as `10`, `0x1f`, `017` or `2#101`.
pub fn parse_number(text: &str) -> Option<i64> {
    let (base, digits) = if let Some((base, digits)) = text.split_once('#') {
        (
            base.parse::<u32>().ok().filter(|b| (2..=64).contains(b))?,
            digits,
        )
    } else if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        (16, hex)
    } else if text.len() > 1 && text.starts_with('0') {
        (8, &text[1..])
    } else {
        (10, text)
    };
    if digits.is_empty() {
        return None;
    }
    digits.chars().try_fold(0i64, |value, c| {
        Some(
            value
                .wrapping_mul(i64::from(base))
                .wrapping_add(i64::from(digit_value(c, base)?)),
        )
    })
}

fn tokenize(text: &str) -> Result<Vec<Token>, String> {
    let mut tokens = Vec::new();
    let mut rest = text;
    loop {
        rest = rest.trim_start();
        let Some(c) = rest.chars().next() else {
            return Ok(tokens);
        };
        if tokens.len() >= MAX_TOKENS {
            return Err("expression is too long".into());
        }
        if c.is_ascii_digit() {
            let end = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '#' || c == '_' || c == '@'))
                .unwrap_or(rest.len());
            let number = parse_number(&rest[..end])
                .ok_or_else(|| format!("{}: not a valid number", &rest[..end]))?;
            tokens.push(Token::Number(number));
            rest = &rest[end..];
        } else if crate::parse::is_name_start(c) {
            let end = rest
                .find(|c| !crate::parse::is_name_char(c))
                .unwrap_or(rest.len());
            tokens.push(Token::Name(rest[..end].into()));
            rest = &rest[end..];
        } else if let Some(op) = OPERATORS.iter().find(|op| rest.starts_with(**op)) {
            tokens.push(Token::Op(op));
            rest = &rest[op.len()..];
        } else {
            return Err(format!("syntax error near `{c}'"));
        }
    }
}

#[derive(Debug)]
enum Expr {
    Number(i64),
    Variable(String, Option<Box<Expr>>),
    Unary(&'static str, Box<Expr>),
    Binary(&'static str, Box<Expr>, Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    Choose(Box<Expr>, Box<Expr>, Box<Expr>),
    /// The operator of `+=` and friends, or none for `=`.
    Assign(Option<&'static str>, Box<Expr>, Box<Expr>),
    /// `++` or `--`, before or after.
    Step {
        by: i64,
        after: bool,
        target: Box<Expr>,
    },
}

fn precedence(op: &str) -> Option<u8> {
    Some(match op {
        "," => 1,
        "||" => 4,
        "&&" => 5,
        "|" => 6,
        "^" => 7,
        "&" => 8,
        "==" | "!=" => 9,
        "<" | "<=" | ">" | ">=" => 10,
        "<<" | ">>" => 11,
        "+" | "-" => 12,
        "*" | "/" | "%" => 13,
        "**" => 14,
        _ => return None,
    })
}

struct Parser {
    tokens: Vec<Token>,
    at: usize,
    nesting: u32,
}

impl Parser {
    fn peek_op(&self) -> Option<&'static str> {
        match self.tokens.get(self.at) {
            Some(Token::Op(op)) => Some(op),
            _ => None,
        }
    }

    fn eat(&mut self, op: &str) -> bool {
        let found = self.peek_op() == Some(op);
        if found {
            self.at += 1;
        }
        found
    }

    fn expression(&mut self, min: u8) -> Result<Expr, String> {
        self.nesting += 1;
        if self.nesting > MAX_NESTING {
            return Err("expression is nested too deeply".into());
        }
        let result = self.expression_inner(min);
        self.nesting -= 1;
        result
    }

    fn expression_inner(&mut self, min: u8) -> Result<Expr, String> {
        let mut left = self.unary()?;
        while let Some(op) = self.peek_op() {
            // Assignment and `?:` group to the right.
            let assign = match op {
                "=" => Some(None),
                "+=" => Some(Some("+")),
                "-=" => Some(Some("-")),
                "*=" => Some(Some("*")),
                "/=" => Some(Some("/")),
                "%=" => Some(Some("%")),
                "**=" => Some(Some("**")),
                "<<=" => Some(Some("<<")),
                ">>=" => Some(Some(">>")),
                "&=" => Some(Some("&")),
                "^=" => Some(Some("^")),
                "|=" => Some(Some("|")),
                "&&=" => Some(Some("&&")),
                "||=" => Some(Some("||")),
                _ => None,
            };
            if let Some(operator) = assign {
                if min > 2 {
                    break;
                }
                if !matches!(left, Expr::Variable(..)) {
                    return Err("attempted assignment to non-variable".into());
                }
                self.at += 1;
                let value = self.expression(2)?;
                left = Expr::Assign(operator, Box::new(left), Box::new(value));
                continue;
            }
            if op == "?" {
                if min > 3 {
                    break;
                }
                self.at += 1;
                let yes = self.expression(2)?;
                if !self.eat(":") {
                    return Err("`:' expected for conditional expression".into());
                }
                let no = self.expression(3)?;
                left = Expr::Choose(Box::new(left), Box::new(yes), Box::new(no));
                continue;
            }
            let Some(level) = precedence(op) else {
                break;
            };
            if level < min {
                break;
            }
            self.at += 1;
            let next = if op == "**" { level } else { level + 1 };
            let right = self.expression(next)?;
            let (a, b) = (Box::new(left), Box::new(right));
            left = match op {
                "&&" => Expr::And(a, b),
                "||" => Expr::Or(a, b),
                _ => Expr::Binary(op, a, b),
            };
        }
        Ok(left)
    }

    fn unary(&mut self) -> Result<Expr, String> {
        if let Some(op @ ("!" | "~" | "-" | "+")) = self.peek_op() {
            self.at += 1;
            let inner = self.expression(15)?;
            return Ok(Expr::Unary(op, Box::new(inner)));
        }
        if let Some(op @ ("++" | "--")) = self.peek_op() {
            self.at += 1;
            let target = self.expression(15)?;
            // `--5` is twice minus.
            if !matches!(target, Expr::Variable(..)) {
                let one = &op[..1];
                let inner = Expr::Unary(if one == "-" { "-" } else { "+" }, Box::new(target));
                return Ok(Expr::Unary(
                    if one == "-" { "-" } else { "+" },
                    Box::new(inner),
                ));
            }
            return Ok(Expr::Step {
                by: if op == "++" { 1 } else { -1 },
                after: false,
                target: Box::new(target),
            });
        }
        let token = self.tokens.get(self.at).cloned();
        self.at += 1;
        let mut primary = match token {
            Some(Token::Number(n)) => Expr::Number(n),
            Some(Token::Name(name)) => {
                let index = if self.eat("[") {
                    let index = self.expression(1)?;
                    if !self.eat("]") {
                        return Err("`]' expected".into());
                    }
                    Some(Box::new(index))
                } else {
                    None
                };
                Expr::Variable(name, index)
            }
            Some(Token::Op("(")) => {
                let inner = self.expression(1)?;
                if !self.eat(")") {
                    return Err("`)' expected".into());
                }
                return Ok(inner);
            }
            _ => return Err("syntax error: operand expected".into()),
        };
        if matches!(primary, Expr::Variable(..))
            && let Some(op @ ("++" | "--")) = self.peek_op()
        {
            self.at += 1;
            primary = Expr::Step {
                by: if op == "++" { 1 } else { -1 },
                after: true,
                target: Box::new(primary),
            };
        }
        Ok(primary)
    }
}

fn apply(op: &str, a: i64, b: i64) -> Result<i64, String> {
    Ok(match op {
        "+" => a.wrapping_add(b),
        "-" => a.wrapping_sub(b),
        "*" => a.wrapping_mul(b),
        "/" | "%" if b == 0 => return Err("division by 0".into()),
        "/" => a.wrapping_div(b),
        "%" => a.wrapping_rem(b),
        "**" => {
            if b < 0 {
                return Err("exponent less than 0".into());
            }
            let (mut base, mut exp, mut result) = (a, b as u64, 1i64);
            while exp > 0 {
                if exp & 1 == 1 {
                    result = result.wrapping_mul(base);
                }
                base = base.wrapping_mul(base);
                exp >>= 1;
            }
            result
        }
        "<<" => a.wrapping_shl(b as u32),
        ">>" => a.wrapping_shr(b as u32),
        "&" => a & b,
        "^" => a ^ b,
        "|" => a | b,
        "&&" => i64::from(a != 0 && b != 0),
        "||" => i64::from(a != 0 || b != 0),
        "==" => i64::from(a == b),
        "!=" => i64::from(a != b),
        "<" => i64::from(a < b),
        "<=" => i64::from(a <= b),
        ">" => i64::from(a > b),
        ">=" => i64::from(a >= b),
        _ => b,
    })
}

struct Evaluator<'a> {
    variables: &'a mut dyn Variables,
    indirection: u32,
}

impl Evaluator<'_> {
    fn value_of(&mut self, name: &str, index: Option<i64>) -> Result<i64, String> {
        let text = self.variables.read(name, index)?;
        let text = text.trim();
        if text.is_empty() {
            return Ok(0);
        }
        if let Some(n) = parse_number(text) {
            return Ok(n);
        }
        // The value is an expression of its own, as in `a=b+1`.
        self.indirection += 1;
        if self.indirection > MAX_INDIRECTION {
            return Err(format!("{name}: expression recursion level exceeded"));
        }
        let value = self.text(text);
        self.indirection -= 1;
        value
    }

    fn text(&mut self, text: &str) -> Result<i64, String> {
        let tokens = tokenize(text)?;
        if tokens.is_empty() {
            return Ok(0);
        }
        let mut parser = Parser {
            tokens,
            at: 0,
            nesting: 0,
        };
        let expr = parser.expression(1)?;
        if parser.at < parser.tokens.len() {
            return Err("syntax error in expression".into());
        }
        self.eval(&expr)
    }

    fn target(&mut self, expr: &Expr) -> Result<(String, Option<i64>), String> {
        match expr {
            Expr::Variable(name, index) => {
                let index = match index {
                    Some(e) => Some(self.eval(e)?),
                    None => None,
                };
                Ok((name.clone(), index))
            }
            _ => Err("attempted assignment to non-variable".into()),
        }
    }

    fn eval(&mut self, expr: &Expr) -> Result<i64, String> {
        Ok(match expr {
            Expr::Number(n) => *n,
            Expr::Variable(..) => {
                let (name, index) = self.target(expr)?;
                self.value_of(&name, index)?
            }
            Expr::Unary(op, a) => {
                let a = self.eval(a)?;
                match *op {
                    "!" => i64::from(a == 0),
                    "~" => !a,
                    "-" => a.wrapping_neg(),
                    _ => a,
                }
            }
            Expr::Binary(op, a, b) => {
                let a = self.eval(a)?;
                let b = self.eval(b)?;
                apply(op, a, b)?
            }
            Expr::And(a, b) => i64::from(self.eval(a)? != 0 && self.eval(b)? != 0),
            Expr::Or(a, b) => i64::from(self.eval(a)? != 0 || self.eval(b)? != 0),
            Expr::Choose(c, a, b) => {
                if self.eval(c)? != 0 {
                    self.eval(a)?
                } else {
                    self.eval(b)?
                }
            }
            Expr::Assign(op, target, value) => {
                let (name, index) = self.target(target)?;
                let mut value = self.eval(value)?;
                if let Some(op) = op {
                    let old = self.value_of(&name, index)?;
                    value = apply(op, old, value)?;
                }
                self.variables.write(&name, index, value)?;
                value
            }
            Expr::Step { by, after, target } => {
                let (name, index) = self.target(target)?;
                let old = self.value_of(&name, index)?;
                let new = old.wrapping_add(*by);
                self.variables.write(&name, index, new)?;
                if *after { old } else { new }
            }
        })
    }
}

/// Evaluate an expression. An empty one is 0.
pub fn evaluate(text: &str, variables: &mut dyn Variables) -> Result<i64, String> {
    Evaluator {
        variables,
        indirection: 0,
    }
    .text(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::collections::BTreeMap;

    #[derive(Default)]
    struct Map(BTreeMap<String, String>);

    impl Variables for Map {
        fn read(&mut self, name: &str, _: Option<i64>) -> Result<String, String> {
            Ok(self.0.get(name).cloned().unwrap_or_default())
        }
        fn write(&mut self, name: &str, _: Option<i64>, value: i64) -> Result<(), String> {
            self.0.insert(name.into(), value.to_string());
            Ok(())
        }
    }

    fn eval(text: &str) -> Result<i64, String> {
        evaluate(text, &mut Map::default())
    }

    #[test]
    fn precedence_and_grouping() {
        for (text, value) in [
            ("1+2*3", 7),
            ("(1+2)*3", 9),
            ("2**3**2", 512),
            ("-2**2", 4),
            ("10-3-2", 5),
            ("7/-2", -3),
            ("7%-2", 1),
            ("1<<4|1", 17),
            ("5>3&&2==2", 1),
            ("0?1:0?2:3", 3),
            ("1?2:3?4:5", 2),
            ("!5 + ~0", -1),
            ("0x10 + 010 + 2#11 + 36#z", 62),
            ("1,2,3", 3),
            ("--5", 5),
            ("9223372036854775807+1", i64::MIN),
            ("", 0),
        ] {
            assert_eq!(eval(text), Ok(value), "{text}");
        }
    }

    #[test]
    fn variables_assignment_and_short_circuit() {
        let mut vars = Map::default();
        assert_eq!(evaluate("x=5, y=x++ + ++x", &mut vars), Ok(12));
        assert_eq!(vars.0["x"], "7");
        assert_eq!(evaluate("x+=3, x<<=1", &mut vars), Ok(20));
        assert_eq!(evaluate("0 && (x=1), 1 || (x=2), x", &mut vars), Ok(20));
        vars.0.insert("e".into(), "x+1".into());
        assert_eq!(evaluate("e*2", &mut vars), Ok(42));
        vars.0.insert("r".into(), "r".into());
        assert!(evaluate("r", &mut vars).is_err());
    }

    #[test]
    fn errors_are_reported() {
        for text in [
            "1/0", "1%0", "1+", "(1", "1 2", "3=4", "09", "2**-1", "a b", "@",
        ] {
            assert!(eval(text).is_err(), "{text}");
        }
        let deep = "(".repeat(100_000);
        assert!(eval(&deep).is_err());
        let long = "1+".repeat(100_000) + "1";
        assert!(eval(&long).is_err());
    }
}
