//! Expression parser and evaluator for Standard, Scientific, and Programmer
//! calculator modes.
//!
//! Ordinary arithmetic (`+`, `-`, `*`, `/`, `%`, integer powers, `abs`,
//! `floor`, `ceil`, `round`, small factorials) runs on exact base-10
//! [`Decimal`] values so `0.1 + 0.2 == 0.3`. Transcendental functions and
//! fractional powers use pure `no_std` IEEE-754 double-precision routines from
//! [`crate::math`] and convert cleanly back to [`Decimal`].

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt;

use crate::decimal::{Decimal, DecimalError};
use crate::math;

/// Maximum parser recursion depth to guard against stack overflow.
const MAX_PARSE_DEPTH: usize = 64;

/// Maximum token count accepted in one expression.
const MAX_TOKENS: usize = 2048;

/// Trigonometric angle unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AngleUnit {
    Deg,
    Rad,
    Grad,
}

impl AngleUnit {
    pub const fn as_str(self) -> &'static str {
        match self {
            AngleUnit::Deg => "deg",
            AngleUnit::Rad => "rad",
            AngleUnit::Grad => "grad",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            AngleUnit::Deg => "DEG",
            AngleUnit::Rad => "RAD",
            AngleUnit::Grad => "GRAD",
        }
    }

    pub fn from_str_opt(s: &str) -> Option<AngleUnit> {
        match s.trim().to_ascii_lowercase().as_str() {
            "deg" => Some(AngleUnit::Deg),
            "rad" => Some(AngleUnit::Rad),
            "grad" => Some(AngleUnit::Grad),
            _ => None,
        }
    }

    pub const fn next(self) -> AngleUnit {
        match self {
            AngleUnit::Deg => AngleUnit::Rad,
            AngleUnit::Rad => AngleUnit::Grad,
            AngleUnit::Grad => AngleUnit::Deg,
        }
    }

    fn to_radians(self, x: f64) -> f64 {
        match self {
            AngleUnit::Deg => x * (math::PI / 180.0),
            AngleUnit::Rad => x,
            AngleUnit::Grad => x * (math::PI / 200.0),
        }
    }

    fn convert_from_radians(self, r: f64) -> f64 {
        match self {
            AngleUnit::Deg => r * (180.0 / math::PI),
            AngleUnit::Rad => r,
            AngleUnit::Grad => r * (200.0 / math::PI),
        }
    }
}

/// Active numeric radix in Programmer mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NumBase {
    Hex,
    Dec,
    Oct,
    Bin,
}

impl NumBase {
    pub const fn radix(self) -> u32 {
        match self {
            NumBase::Hex => 16,
            NumBase::Dec => 10,
            NumBase::Oct => 8,
            NumBase::Bin => 2,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            NumBase::Hex => "hex",
            NumBase::Dec => "dec",
            NumBase::Oct => "oct",
            NumBase::Bin => "bin",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            NumBase::Hex => "HEX",
            NumBase::Dec => "DEC",
            NumBase::Oct => "OCT",
            NumBase::Bin => "BIN",
        }
    }

    pub fn from_str_opt(s: &str) -> Option<NumBase> {
        match s.trim().to_ascii_lowercase().as_str() {
            "hex" | "16" => Some(NumBase::Hex),
            "dec" | "10" => Some(NumBase::Dec),
            "oct" | "8" => Some(NumBase::Oct),
            "bin" | "2" => Some(NumBase::Bin),
            _ => None,
        }
    }

    pub const fn allows_digit(self, ch: char) -> bool {
        match self {
            NumBase::Bin => matches!(ch, '0' | '1'),
            NumBase::Oct => matches!(ch, '0'..='7'),
            NumBase::Dec => ch.is_ascii_digit(),
            NumBase::Hex => ch.is_ascii_hexdigit(),
        }
    }
}

/// Programmer integer word width.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WordSize {
    Bits8,
    Bits16,
    Bits32,
    Bits64,
}

impl WordSize {
    pub const fn bits(self) -> u32 {
        match self {
            WordSize::Bits8 => 8,
            WordSize::Bits16 => 16,
            WordSize::Bits32 => 32,
            WordSize::Bits64 => 64,
        }
    }

    pub const fn mask(self) -> u64 {
        match self {
            WordSize::Bits8 => 0xFF,
            WordSize::Bits16 => 0xFFFF,
            WordSize::Bits32 => 0xFFFF_FFFF,
            WordSize::Bits64 => u64::MAX,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            WordSize::Bits8 => "8-bit",
            WordSize::Bits16 => "16-bit",
            WordSize::Bits32 => "32-bit",
            WordSize::Bits64 => "64-bit",
        }
    }

    pub fn from_bits(bits: u32) -> Option<WordSize> {
        match bits {
            8 => Some(WordSize::Bits8),
            16 => Some(WordSize::Bits16),
            32 => Some(WordSize::Bits32),
            64 => Some(WordSize::Bits64),
            _ => None,
        }
    }

    /// Mask an unsigned value to this word width.
    pub const fn truncate(self, value: u64) -> u64 {
        value & self.mask()
    }

    /// Interpret the low `bits()` of `value` as two's-complement signed `i64`.
    pub const fn sign_extend(self, value: u64) -> i64 {
        let masked = self.truncate(value);
        match self {
            WordSize::Bits8 => (masked as u8) as i8 as i64,
            WordSize::Bits16 => (masked as u16) as i16 as i64,
            WordSize::Bits32 => (masked as u32) as i32 as i64,
            WordSize::Bits64 => masked as i64,
        }
    }

    /// Rotate left within the active word width.
    pub const fn rotate_left(self, value: u64, shift: u32) -> u64 {
        let w = self.bits();
        let s = shift % w;
        let v = self.truncate(value);
        if s == 0 {
            v
        } else {
            self.truncate((v << s) | (v >> (w - s)))
        }
    }

    /// Rotate right within the active word width.
    pub const fn rotate_right(self, value: u64, shift: u32) -> u64 {
        let w = self.bits();
        let s = shift % w;
        let v = self.truncate(value);
        if s == 0 {
            v
        } else {
            self.truncate((v >> s) | (v << (w - s)))
        }
    }
}

/// Evaluation context for Standard and Scientific expressions.
#[derive(Clone, Copy, Debug)]
pub struct EvalContext {
    pub angle_unit: AngleUnit,
    pub last_ans: Option<Decimal>,
    pub memory: Decimal,
}

impl Default for EvalContext {
    fn default() -> Self {
        Self {
            angle_unit: AngleUnit::Deg,
            last_ans: None,
            memory: Decimal::ZERO,
        }
    }
}

/// Result of a Standard or Scientific evaluation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvalResult {
    pub decimal: Decimal,
    pub formatted: String,
    pub exact: bool,
}

/// Result of a Programmer evaluation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProgEvalResult {
    pub raw: u64,
    pub signed_value: i64,
    pub word_size: WordSize,
    pub signed: bool,
    pub hex: String,
    pub dec: String,
    pub oct: String,
    pub bin: String,
}

impl ProgEvalResult {
    pub fn from_raw(raw: u64, word_size: WordSize, signed: bool) -> ProgEvalResult {
        let masked = word_size.truncate(raw);
        let signed_value = word_size.sign_extend(masked);
        ProgEvalResult {
            raw: masked,
            signed_value,
            word_size,
            signed,
            hex: format_prog_grouped(masked, word_size, signed, NumBase::Hex),
            dec: format_prog_grouped(masked, word_size, signed, NumBase::Dec),
            oct: format_prog_grouped(masked, word_size, signed, NumBase::Oct),
            bin: format_prog_grouped(masked, word_size, signed, NumBase::Bin),
        }
    }

    pub fn formatted_for(&self, base: NumBase) -> &str {
        match base {
            NumBase::Hex => &self.hex,
            NumBase::Dec => &self.dec,
            NumBase::Oct => &self.oct,
            NumBase::Bin => &self.bin,
        }
    }

    pub fn raw_literal_for(&self, base: NumBase) -> String {
        format_prog_plain(self.raw, self.word_size, self.signed, base)
    }
}

/// Format an integer value without grouping spaces for insertion into expressions.
pub fn format_prog_plain(raw: u64, word_size: WordSize, signed: bool, base: NumBase) -> String {
    let v = word_size.truncate(raw);
    match base {
        NumBase::Hex => format!("{v:X}"),
        NumBase::Dec => {
            if signed {
                format!("{}", word_size.sign_extend(v))
            } else {
                format!("{v}")
            }
        }
        NumBase::Oct => format!("{v:o}"),
        NumBase::Bin => format!("{v:b}"),
    }
}

/// Format an integer value with clean visual grouping for display readouts.
pub fn format_prog_grouped(raw: u64, word_size: WordSize, signed: bool, base: NumBase) -> String {
    let v = word_size.truncate(raw);
    match base {
        NumBase::Hex => group_from_right(&format!("{v:X}"), 4, ' '),
        NumBase::Dec => {
            if signed {
                let sv = word_size.sign_extend(v);
                if sv < 0 {
                    let abs_u = sv.unsigned_abs();
                    format!("-{}", group_from_right(&format!("{abs_u}"), 3, ','))
                } else {
                    group_from_right(&format!("{sv}"), 3, ',')
                }
            } else {
                group_from_right(&format!("{v}"), 3, ',')
            }
        }
        NumBase::Oct => group_from_right(&format!("{v:o}"), 3, ' '),
        NumBase::Bin => {
            let plain = format!("{v:b}");
            let rem = plain.len() % 4;
            let padded = if rem == 0 {
                plain
            } else {
                let mut s = String::with_capacity(plain.len() + (4 - rem));
                for _ in 0..(4 - rem) {
                    s.push('0');
                }
                s.push_str(&plain);
                s
            };
            group_from_right(&padded, 4, ' ')
        }
    }
}

fn group_from_right(s: &str, group: usize, sep: char) -> String {
    if s.len() <= group {
        return String::from(s);
    }
    let mut out = String::with_capacity(s.len() + s.len() / group);
    let bytes = s.as_bytes();
    let first = bytes.len() % group;
    let mut idx = 0usize;
    if first > 0 {
        out.push_str(&s[..first]);
        idx = first;
    }
    while idx < bytes.len() {
        if !out.is_empty() {
            out.push(sep);
        }
        out.push_str(&s[idx..idx + group]);
        idx += group;
    }
    out
}

/// Errors returned by expression evaluation with plain-language explanations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CalcError {
    EmptyExpression,
    Syntax(String),
    DivisionByZero,
    Domain(String),
    Overflow,
    UnknownIdentifier(String),
    TooDeep,
}

impl fmt::Display for CalcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CalcError::EmptyExpression => f.write_str("Enter an expression to evaluate"),
            CalcError::Syntax(msg) => f.write_str(msg),
            CalcError::DivisionByZero => f.write_str("Cannot divide by zero"),
            CalcError::Domain(msg) => f.write_str(msg),
            CalcError::Overflow => f.write_str("Result is too large to represent"),
            CalcError::UnknownIdentifier(name) => {
                write!(f, "Unknown function or constant '{name}'")
            }
            CalcError::TooDeep => f.write_str("Expression is nested too deeply"),
        }
    }
}

impl From<DecimalError> for CalcError {
    fn from(err: DecimalError) -> Self {
        match err {
            DecimalError::DivisionByZero => CalcError::DivisionByZero,
            DecimalError::Overflow => CalcError::Overflow,
            DecimalError::InvalidNumber => CalcError::Syntax(String::from("Invalid number format")),
        }
    }
}

// ---------------------------------------------------------------------------
// Standard & Scientific Lexer + Recursive Descent Parser
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Number(String),
    Ident(String),
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Power,
    Bang,
    LParen,
    RParen,
    Comma,
}

fn tokenize_decimal(input: &str) -> Result<Vec<Tok>, CalcError> {
    let mut tokens = Vec::new();
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0usize;

    while i < chars.len() {
        if tokens.len() >= MAX_TOKENS {
            return Err(CalcError::Syntax(String::from("Expression is too long")));
        }
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c.is_ascii_digit() || (c == '.' && i + 1 < chars.len() && chars[i + 1].is_ascii_digit())
        {
            let start = i;
            let mut seen_dot = false;
            while i < chars.len() {
                let ch = chars[i];
                if ch.is_ascii_digit() || ch == '_' {
                    i += 1;
                } else if ch == '.' && !seen_dot {
                    seen_dot = true;
                    i += 1;
                } else {
                    break;
                }
            }
            // Optional scientific exponent: e.g. 1.5e-3 or 2E+6
            if i < chars.len() && (chars[i] == 'e' || chars[i] == 'E') {
                let mut j = i + 1;
                if j < chars.len() && (chars[j] == '+' || chars[j] == '-') {
                    j += 1;
                }
                if j < chars.len() && chars[j].is_ascii_digit() {
                    i = j;
                    while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '_') {
                        i += 1;
                    }
                }
            }
            let num: String = chars[start..i].iter().filter(|&&ch| ch != '_').collect();
            tokens.push(Tok::Number(num));
            continue;
        }

        if c.is_ascii_alphabetic() || c == 'π' || c == 'τ' || c == 'φ' {
            let start = i;
            i += 1;
            if c.is_ascii_alphabetic() {
                while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
            }
            let ident: String = chars[start..i].iter().collect();
            tokens.push(Tok::Ident(ident));
            continue;
        }

        match c {
            '+' => {
                tokens.push(Tok::Plus);
                i += 1;
            }
            '-' | '\u{2212}' => {
                tokens.push(Tok::Minus);
                i += 1;
            }
            '*' => {
                if i + 1 < chars.len() && chars[i + 1] == '*' {
                    tokens.push(Tok::Power);
                    i += 2;
                } else {
                    tokens.push(Tok::Star);
                    i += 1;
                }
            }
            '\u{00D7}' | '\u{22C5}' => {
                tokens.push(Tok::Star);
                i += 1;
            }
            '/' | '\u{00F7}' => {
                tokens.push(Tok::Slash);
                i += 1;
            }
            '%' => {
                tokens.push(Tok::Percent);
                i += 1;
            }
            '^' => {
                tokens.push(Tok::Power);
                i += 1;
            }
            '!' => {
                tokens.push(Tok::Bang);
                i += 1;
            }
            '(' | '[' => {
                tokens.push(Tok::LParen);
                i += 1;
            }
            ')' | ']' => {
                tokens.push(Tok::RParen);
                i += 1;
            }
            ',' => {
                tokens.push(Tok::Comma);
                i += 1;
            }
            '\u{221A}' => {
                // Unicode square root symbol √
                tokens.push(Tok::Ident(String::from("sqrt")));
                i += 1;
            }
            _ => {
                return Err(CalcError::Syntax(format!("Unexpected character '{c}'")));
            }
        }
    }

    Ok(tokens)
}

#[derive(Clone, Copy, Debug)]
struct Value {
    dec: Decimal,
    exact: bool,
}

impl Value {
    fn exact(dec: Decimal) -> Self {
        Self { dec, exact: true }
    }

    fn approx(v: f64) -> Result<Self, CalcError> {
        if v.is_nan() {
            return Err(CalcError::Domain(String::from(
                "Result is undefined for this input",
            )));
        }
        if !v.is_finite() {
            return Err(CalcError::Overflow);
        }
        let dec = Decimal::from_f64_clean(v)?;
        Ok(Self { dec, exact: false })
    }
}

struct DecimalParser<'a> {
    tokens: &'a [Tok],
    pos: usize,
    ctx: EvalContext,
    depth: usize,
}

impl<'a> DecimalParser<'a> {
    fn peek(&self) -> Option<&Tok> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<&Tok> {
        let tok = self.tokens.get(self.pos);
        if tok.is_some() {
            self.pos += 1;
        }
        tok
    }

    fn enter(&mut self) -> Result<(), CalcError> {
        self.depth += 1;
        if self.depth > MAX_PARSE_DEPTH {
            Err(CalcError::TooDeep)
        } else {
            Ok(())
        }
    }

    fn leave(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn parse_add_sub(&mut self) -> Result<Value, CalcError> {
        self.enter()?;
        let mut left = self.parse_mul_div()?;
        loop {
            match self.peek() {
                Some(Tok::Plus) => {
                    self.next();
                    let right = self.parse_mul_div()?;
                    left = Value {
                        dec: left.dec.checked_add(right.dec)?,
                        exact: left.exact && right.exact,
                    };
                }
                Some(Tok::Minus) => {
                    self.next();
                    let right = self.parse_mul_div()?;
                    left = Value {
                        dec: left.dec.checked_sub(right.dec)?,
                        exact: left.exact && right.exact,
                    };
                }
                _ => break,
            }
        }
        self.leave();
        Ok(left)
    }

    fn starts_implicit_factor(&self) -> bool {
        matches!(self.peek(), Some(Tok::LParen | Tok::Ident(_)))
    }

    fn parse_mul_div(&mut self) -> Result<Value, CalcError> {
        self.enter()?;
        let mut left = self.parse_unary()?;
        loop {
            match self.peek() {
                Some(Tok::Star) => {
                    self.next();
                    let right = self.parse_unary()?;
                    left = Value {
                        dec: left.dec.checked_mul(right.dec)?,
                        exact: left.exact && right.exact,
                    };
                }
                Some(Tok::Slash) => {
                    self.next();
                    let right = self.parse_unary()?;
                    left = Value {
                        dec: left.dec.checked_div(right.dec)?,
                        exact: left.exact && right.exact,
                    };
                }
                Some(Tok::Percent) => {
                    self.next();
                    let right = self.parse_unary()?;
                    left = Value {
                        dec: left.dec.checked_rem(right.dec)?,
                        exact: left.exact && right.exact,
                    };
                }
                _ if self.starts_implicit_factor() => {
                    let right = self.parse_power()?;
                    left = Value {
                        dec: left.dec.checked_mul(right.dec)?,
                        exact: left.exact && right.exact,
                    };
                }
                _ => break,
            }
        }
        self.leave();
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<Value, CalcError> {
        self.enter()?;
        let res = match self.peek() {
            Some(Tok::Plus) => {
                self.next();
                self.parse_unary()
            }
            Some(Tok::Minus) => {
                self.next();
                let v = self.parse_unary()?;
                Ok(Value {
                    dec: v.dec.checked_neg()?,
                    exact: v.exact,
                })
            }
            _ => self.parse_power(),
        };
        self.leave();
        res
    }

    fn parse_power(&mut self) -> Result<Value, CalcError> {
        self.enter()?;
        let base = self.parse_postfix()?;
        let res = if matches!(self.peek(), Some(Tok::Power)) {
            self.next();
            // Right-associative: 2^3^2 == 2^(3^2), 2^-3 == 2^(-3)
            let exp = self.parse_unary()?;
            eval_power(base, exp)
        } else {
            Ok(base)
        };
        self.leave();
        res
    }

    fn parse_postfix(&mut self) -> Result<Value, CalcError> {
        let mut val = self.parse_primary()?;
        while matches!(self.peek(), Some(Tok::Bang)) {
            self.next();
            val = eval_factorial(val)?;
        }
        Ok(val)
    }

    fn parse_primary(&mut self) -> Result<Value, CalcError> {
        match self.next().cloned() {
            Some(Tok::Number(s)) => {
                let dec = Decimal::parse(&s)?;
                Ok(Value::exact(dec))
            }
            Some(Tok::LParen) => {
                let inner = self.parse_add_sub()?;
                match self.next() {
                    Some(Tok::RParen) => Ok(inner),
                    _ => Err(CalcError::Syntax(String::from(
                        "Missing closing parenthesis ')'",
                    ))),
                }
            }
            Some(Tok::Ident(raw)) => {
                let lower = raw.to_ascii_lowercase();
                if matches!(self.peek(), Some(Tok::LParen)) {
                    self.next(); // consume '('
                    let mut args = Vec::new();
                    if !matches!(self.peek(), Some(Tok::RParen)) {
                        loop {
                            args.push(self.parse_add_sub()?);
                            if matches!(self.peek(), Some(Tok::Comma)) {
                                self.next();
                            } else {
                                break;
                            }
                        }
                    }
                    match self.next() {
                        Some(Tok::RParen) => {}
                        _ => {
                            return Err(CalcError::Syntax(format!(
                                "Missing closing parenthesis after '{raw}('"
                            )));
                        }
                    }
                    self.eval_function(&lower, &args)
                } else {
                    self.eval_constant(&raw, &lower)
                }
            }
            Some(Tok::RParen) => Err(CalcError::Syntax(String::from(
                "Unexpected closing parenthesis ')'",
            ))),
            Some(Tok::Comma) => Err(CalcError::Syntax(String::from("Unexpected comma ','"))),
            Some(_) => Err(CalcError::Syntax(String::from(
                "Expected a number, constant, or '('",
            ))),
            None => Err(CalcError::Syntax(String::from(
                "Incomplete expression at end of input",
            ))),
        }
    }

    fn eval_constant(&self, raw: &str, lower: &str) -> Result<Value, CalcError> {
        match lower {
            "pi" | "π" => Value::approx(math::PI),
            "tau" | "τ" => Value::approx(math::TAU),
            "e" => Value::approx(math::E),
            "phi" | "φ" => Value::approx(f64::from_bits(0x3ff9_e377_9b97_f4a8)),
            "ans" => match self.ctx.last_ans {
                Some(d) => Ok(Value::exact(d)),
                None => Ok(Value::exact(Decimal::ZERO)),
            },
            "mem" | "m" => Ok(Value::exact(self.ctx.memory)),
            _ => Err(CalcError::UnknownIdentifier(String::from(raw))),
        }
    }

    fn eval_function(&self, name: &str, args: &[Value]) -> Result<Value, CalcError> {
        let expect_1 = |n: &str| -> Result<Value, CalcError> {
            if args.len() != 1 {
                return Err(CalcError::Syntax(format!(
                    "Function '{n}' expects 1 argument"
                )));
            }
            Ok(args[0])
        };
        let expect_2 = |n: &str| -> Result<(Value, Value), CalcError> {
            if args.len() != 2 {
                return Err(CalcError::Syntax(format!(
                    "Function '{n}' expects 2 arguments"
                )));
            }
            Ok((args[0], args[1]))
        };

        match name {
            "abs" => {
                let a = expect_1("abs")?;
                Ok(Value {
                    dec: a.dec.abs(),
                    exact: a.exact,
                })
            }
            "floor" => {
                let a = expect_1("floor")?;
                Ok(Value {
                    dec: a.dec.floor(),
                    exact: a.exact,
                })
            }
            "ceil" => {
                let a = expect_1("ceil")?;
                Ok(Value {
                    dec: a.dec.ceil(),
                    exact: a.exact,
                })
            }
            "round" => {
                let a = expect_1("round")?;
                Ok(Value {
                    dec: a.dec.round(),
                    exact: a.exact,
                })
            }
            "inv" => {
                let a = expect_1("inv")?;
                Ok(Value {
                    dec: Decimal::ONE.checked_div(a.dec)?,
                    exact: a.exact,
                })
            }
            "fact" | "factorial" => {
                let a = expect_1("fact")?;
                eval_factorial(a)
            }
            "sqrt" => {
                let a = expect_1("sqrt")?;
                let x = a.dec.to_f64();
                if x < 0.0 {
                    return Err(CalcError::Domain(String::from(
                        "Square root of a negative number is undefined",
                    )));
                }
                if a.dec.is_zero() {
                    return Ok(Value::exact(Decimal::ZERO));
                }
                // Check exact integer square root when possible
                if let Some(n) = a.dec.to_i64_exact()
                    && n >= 0
                {
                    let r = math::round(math::sqrt(n as f64)) as i64;
                    if r >= 0 && r.checked_mul(r) == Some(n) {
                        return Ok(Value::exact(Decimal::from_i64(r)));
                    }
                }
                Value::approx(math::sqrt(x))
            }
            "cbrt" => {
                let a = expect_1("cbrt")?;
                Value::approx(math::cbrt(a.dec.to_f64()))
            }
            "exp" => {
                let a = expect_1("exp")?;
                Value::approx(math::exp(a.dec.to_f64()))
            }
            "ln" => {
                let a = expect_1("ln")?;
                let x = a.dec.to_f64();
                if x <= 0.0 {
                    return Err(CalcError::Domain(String::from(
                        "Natural logarithm requires a positive number",
                    )));
                }
                Value::approx(math::ln(x))
            }
            "log" | "log10" => {
                let a = expect_1(name)?;
                let x = a.dec.to_f64();
                if x <= 0.0 {
                    return Err(CalcError::Domain(String::from(
                        "Logarithm requires a positive number",
                    )));
                }
                Value::approx(math::log10(x))
            }
            "log2" => {
                let a = expect_1("log2")?;
                let x = a.dec.to_f64();
                if x <= 0.0 {
                    return Err(CalcError::Domain(String::from(
                        "Base-2 logarithm requires a positive number",
                    )));
                }
                Value::approx(math::log2(x))
            }
            "sin" => {
                let a = expect_1("sin")?;
                let rad = self.ctx.angle_unit.to_radians(a.dec.to_f64());
                let mut v = math::sin(rad);
                if math::fabs(rad) >= 1e-6 && math::fabs(v) < 1e-13 {
                    v = 0.0;
                }
                Value::approx(v)
            }
            "cos" => {
                let a = expect_1("cos")?;
                let rad = self.ctx.angle_unit.to_radians(a.dec.to_f64());
                let mut v = math::cos(rad);
                if math::fabs(v) < 1e-13 {
                    v = 0.0;
                }
                Value::approx(v)
            }
            "tan" => {
                let a = expect_1("tan")?;
                let rad = self.ctx.angle_unit.to_radians(a.dec.to_f64());
                let c = math::cos(rad);
                if math::fabs(c) < 1e-13 {
                    return Err(CalcError::Domain(String::from(
                        "Tangent is undefined at this angle",
                    )));
                }
                let mut v = math::tan(rad);
                if math::fabs(rad) >= 1e-6 && math::fabs(v) < 1e-13 {
                    v = 0.0;
                }
                Value::approx(v)
            }
            "asin" => {
                let a = expect_1("asin")?;
                let x = a.dec.to_f64();
                if !(-1.0..=1.0).contains(&x) {
                    return Err(CalcError::Domain(String::from(
                        "asin input must be between -1 and 1",
                    )));
                }
                Value::approx(self.ctx.angle_unit.convert_from_radians(math::asin(x)))
            }
            "acos" => {
                let a = expect_1("acos")?;
                let x = a.dec.to_f64();
                if !(-1.0..=1.0).contains(&x) {
                    return Err(CalcError::Domain(String::from(
                        "acos input must be between -1 and 1",
                    )));
                }
                Value::approx(self.ctx.angle_unit.convert_from_radians(math::acos(x)))
            }
            "atan" => {
                let a = expect_1("atan")?;
                Value::approx(
                    self.ctx
                        .angle_unit
                        .convert_from_radians(math::atan(a.dec.to_f64())),
                )
            }
            "sinh" => {
                let a = expect_1("sinh")?;
                Value::approx(math::sinh(a.dec.to_f64()))
            }
            "cosh" => {
                let a = expect_1("cosh")?;
                Value::approx(math::cosh(a.dec.to_f64()))
            }
            "tanh" => {
                let a = expect_1("tanh")?;
                Value::approx(math::tanh(a.dec.to_f64()))
            }
            "pow" => {
                let (a, b) = expect_2("pow")?;
                eval_power(a, b)
            }
            "mod" => {
                let (a, b) = expect_2("mod")?;
                Ok(Value {
                    dec: a.dec.checked_rem(b.dec)?,
                    exact: a.exact && b.exact,
                })
            }
            "min" => {
                let (a, b) = expect_2("min")?;
                if a.dec <= b.dec { Ok(a) } else { Ok(b) }
            }
            "max" => {
                let (a, b) = expect_2("max")?;
                if a.dec >= b.dec { Ok(a) } else { Ok(b) }
            }
            _ => Err(CalcError::UnknownIdentifier(String::from(name))),
        }
    }
}

fn eval_power(base: Value, exp: Value) -> Result<Value, CalcError> {
    if let Some(n) = exp.dec.to_i64_exact()
        && (-1000..=1000).contains(&n)
        && let Ok(d) = base.dec.pow_i32(n as i32)
    {
        return Ok(Value {
            dec: d,
            exact: base.exact && exp.exact,
        });
    }
    let b = base.dec.to_f64();
    let e = exp.dec.to_f64();
    if b < 0.0 && e != math::floor(e) {
        return Err(CalcError::Domain(String::from(
            "Negative base cannot be raised to a fractional power",
        )));
    }
    if b == 0.0 && e < 0.0 {
        return Err(CalcError::DivisionByZero);
    }
    Value::approx(math::pow(b, e))
}

fn eval_factorial(val: Value) -> Result<Value, CalcError> {
    let Some(n) = val.dec.to_i64_exact() else {
        return Err(CalcError::Domain(String::from(
            "Factorial requires a non-negative integer",
        )));
    };
    if n < 0 {
        return Err(CalcError::Domain(String::from(
            "Factorial is undefined for negative numbers",
        )));
    }
    if n > 170 {
        return Err(CalcError::Overflow);
    }
    // Exact in i128 Decimal up to 33!
    if n <= 33 {
        let mut acc: i128 = 1;
        for k in 2..=(n as i128) {
            acc = acc.checked_mul(k).ok_or(CalcError::Overflow)?;
        }
        return Ok(Value::exact(Decimal::from_i128(acc)?));
    }
    let mut acc = 1.0_f64;
    for k in 2..=n {
        acc *= k as f64;
    }
    Value::approx(acc)
}

/// Evaluate a Standard or Scientific expression string.
pub fn eval_expr(input: &str, ctx: EvalContext) -> Result<EvalResult, CalcError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(CalcError::EmptyExpression);
    }
    let tokens = tokenize_decimal(trimmed)?;
    if tokens.is_empty() {
        return Err(CalcError::EmptyExpression);
    }
    let mut parser = DecimalParser {
        tokens: &tokens,
        pos: 0,
        ctx,
        depth: 0,
    };
    let val = parser.parse_add_sub()?;
    if parser.pos < parser.tokens.len() {
        return Err(CalcError::Syntax(String::from(
            "Unexpected trailing input after expression",
        )));
    }
    let formatted = val.dec.format_display();
    Ok(EvalResult {
        decimal: val.dec,
        formatted,
        exact: val.exact,
    })
}

// ---------------------------------------------------------------------------
// Programmer Mode Lexer + Parser (Hex, Dec, Oct, Bin + Bitwise + Shifts)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum ProgTok {
    Num(u64),
    Ident(String),
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Amp,
    Pipe,
    Caret,
    Tilde,
    Shl,
    Shr,
    Rol,
    Ror,
    LParen,
    RParen,
    Comma,
}

fn is_prog_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn parse_prog_number(text: &str, default_base: NumBase) -> Option<u64> {
    let clean: String = text.chars().filter(|&c| c != '_' && c != ',').collect();
    if clean.is_empty() {
        return None;
    }
    if let Some(rest) = clean
        .strip_prefix("0x")
        .or_else(|| clean.strip_prefix("0X"))
    {
        return u64::from_str_radix(rest, 16).ok();
    }
    if let Some(rest) = clean
        .strip_prefix("0o")
        .or_else(|| clean.strip_prefix("0O"))
    {
        return u64::from_str_radix(rest, 8).ok();
    }
    if let Some(rest) = clean
        .strip_prefix("0b")
        .or_else(|| clean.strip_prefix("0B"))
    {
        return u64::from_str_radix(rest, 2).ok();
    }
    u64::from_str_radix(&clean, default_base.radix()).ok()
}

fn is_prog_keyword_or_func(lower: &str) -> bool {
    matches!(
        lower,
        "and"
            | "or"
            | "xor"
            | "nand"
            | "nor"
            | "not"
            | "shl"
            | "shr"
            | "rol"
            | "ror"
            | "popcnt"
            | "clz"
            | "bswap"
    )
}

fn tokenize_prog(input: &str, default_base: NumBase) -> Result<Vec<ProgTok>, CalcError> {
    let mut tokens = Vec::new();
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0usize;

    while i < chars.len() {
        if tokens.len() >= MAX_TOKENS {
            return Err(CalcError::Syntax(String::from("Expression is too long")));
        }
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if is_prog_word_char(c) {
            let start = i;
            while i < chars.len() && is_prog_word_char(chars[i]) {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            let lower = word.to_ascii_lowercase();
            // Lookahead '(' indicates function call rather than hex literal.
            let mut look = i;
            while look < chars.len() && chars[look].is_whitespace() {
                look += 1;
            }
            let followed_by_paren = look < chars.len() && chars[look] == '(';

            if followed_by_paren || is_prog_keyword_or_func(&lower) {
                match lower.as_str() {
                    "and" if !followed_by_paren => tokens.push(ProgTok::Amp),
                    "or" if !followed_by_paren => tokens.push(ProgTok::Pipe),
                    "xor" if !followed_by_paren => tokens.push(ProgTok::Caret),
                    "not" if !followed_by_paren => tokens.push(ProgTok::Tilde),
                    "shl" if !followed_by_paren => tokens.push(ProgTok::Shl),
                    "shr" if !followed_by_paren => tokens.push(ProgTok::Shr),
                    "rol" if !followed_by_paren => tokens.push(ProgTok::Rol),
                    "ror" if !followed_by_paren => tokens.push(ProgTok::Ror),
                    _ => tokens.push(ProgTok::Ident(lower)),
                }
            } else if let Some(val) = parse_prog_number(&word, default_base) {
                tokens.push(ProgTok::Num(val));
            } else {
                return Err(CalcError::Syntax(format!(
                    "Invalid {} literal '{word}'",
                    default_base.label()
                )));
            }
            continue;
        }

        match c {
            '+' => {
                tokens.push(ProgTok::Plus);
                i += 1;
            }
            '-' | '\u{2212}' => {
                tokens.push(ProgTok::Minus);
                i += 1;
            }
            '*' | '\u{00D7}' => {
                tokens.push(ProgTok::Star);
                i += 1;
            }
            '/' | '\u{00F7}' => {
                tokens.push(ProgTok::Slash);
                i += 1;
            }
            '%' => {
                tokens.push(ProgTok::Percent);
                i += 1;
            }
            '&' => {
                tokens.push(ProgTok::Amp);
                i += 1;
            }
            '|' => {
                tokens.push(ProgTok::Pipe);
                i += 1;
            }
            '^' => {
                tokens.push(ProgTok::Caret);
                i += 1;
            }
            '~' => {
                tokens.push(ProgTok::Tilde);
                i += 1;
            }
            '<' => {
                if i + 2 < chars.len() && chars[i + 1] == '<' && chars[i + 2] == '<' {
                    tokens.push(ProgTok::Rol);
                    i += 3;
                } else if i + 1 < chars.len() && chars[i + 1] == '<' {
                    tokens.push(ProgTok::Shl);
                    i += 2;
                } else {
                    return Err(CalcError::Syntax(String::from(
                        "Use '<<' for left shift or '<<<' for rotate left",
                    )));
                }
            }
            '>' => {
                if i + 2 < chars.len() && chars[i + 1] == '>' && chars[i + 2] == '>' {
                    tokens.push(ProgTok::Ror);
                    i += 3;
                } else if i + 1 < chars.len() && chars[i + 1] == '>' {
                    tokens.push(ProgTok::Shr);
                    i += 2;
                } else {
                    return Err(CalcError::Syntax(String::from(
                        "Use '>>' for right shift or '>>>' for rotate right",
                    )));
                }
            }
            '(' => {
                tokens.push(ProgTok::LParen);
                i += 1;
            }
            ')' => {
                tokens.push(ProgTok::RParen);
                i += 1;
            }
            ',' => {
                tokens.push(ProgTok::Comma);
                i += 1;
            }
            _ => {
                return Err(CalcError::Syntax(format!(
                    "Unexpected character '{c}' in programmer expression"
                )));
            }
        }
    }

    Ok(tokens)
}

struct ProgParser<'a> {
    tokens: &'a [ProgTok],
    pos: usize,
    word_size: WordSize,
    signed: bool,
    depth: usize,
}

impl<'a> ProgParser<'a> {
    fn peek(&self) -> Option<&ProgTok> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<&ProgTok> {
        let tok = self.tokens.get(self.pos);
        if tok.is_some() {
            self.pos += 1;
        }
        tok
    }

    fn mask(&self, v: u64) -> u64 {
        self.word_size.truncate(v)
    }

    fn enter(&mut self) -> Result<(), CalcError> {
        self.depth += 1;
        if self.depth > MAX_PARSE_DEPTH {
            Err(CalcError::TooDeep)
        } else {
            Ok(())
        }
    }

    fn leave(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn parse_or(&mut self) -> Result<u64, CalcError> {
        self.enter()?;
        let mut left = self.parse_xor()?;
        while matches!(self.peek(), Some(ProgTok::Pipe)) {
            self.next();
            let right = self.parse_xor()?;
            left = self.mask(left | right);
        }
        self.leave();
        Ok(left)
    }

    fn parse_xor(&mut self) -> Result<u64, CalcError> {
        self.enter()?;
        let mut left = self.parse_and()?;
        while matches!(self.peek(), Some(ProgTok::Caret)) {
            self.next();
            let right = self.parse_and()?;
            left = self.mask(left ^ right);
        }
        self.leave();
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<u64, CalcError> {
        self.enter()?;
        let mut left = self.parse_shift()?;
        while matches!(self.peek(), Some(ProgTok::Amp)) {
            self.next();
            let right = self.parse_shift()?;
            left = self.mask(left & right);
        }
        self.leave();
        Ok(left)
    }

    fn parse_shift(&mut self) -> Result<u64, CalcError> {
        self.enter()?;
        let mut left = self.parse_add_sub()?;
        loop {
            match self.peek() {
                Some(ProgTok::Shl) => {
                    self.next();
                    let right = self.parse_add_sub()?;
                    let w = self.word_size.bits() as u64;
                    left = if right >= w {
                        0
                    } else {
                        self.mask(left << (right as u32))
                    };
                }
                Some(ProgTok::Shr) => {
                    self.next();
                    let right = self.parse_add_sub()?;
                    let w = self.word_size.bits() as u64;
                    left = if self.signed {
                        let s = self.word_size.sign_extend(left);
                        if right >= w {
                            if s < 0 { self.word_size.mask() } else { 0 }
                        } else {
                            self.mask((s >> (right as u32)) as u64)
                        }
                    } else if right >= w {
                        0
                    } else {
                        self.mask(left >> (right as u32))
                    };
                }
                Some(ProgTok::Rol) => {
                    self.next();
                    let right = self.parse_add_sub()?;
                    let s = (right % (self.word_size.bits() as u64)) as u32;
                    left = self.word_size.rotate_left(left, s);
                }
                Some(ProgTok::Ror) => {
                    self.next();
                    let right = self.parse_add_sub()?;
                    let s = (right % (self.word_size.bits() as u64)) as u32;
                    left = self.word_size.rotate_right(left, s);
                }
                _ => break,
            }
        }
        self.leave();
        Ok(left)
    }

    fn parse_add_sub(&mut self) -> Result<u64, CalcError> {
        self.enter()?;
        let mut left = self.parse_mul_div()?;
        loop {
            match self.peek() {
                Some(ProgTok::Plus) => {
                    self.next();
                    let right = self.parse_mul_div()?;
                    left = self.mask(left.wrapping_add(right));
                }
                Some(ProgTok::Minus) => {
                    self.next();
                    let right = self.parse_mul_div()?;
                    left = self.mask(left.wrapping_sub(right));
                }
                _ => break,
            }
        }
        self.leave();
        Ok(left)
    }

    fn parse_mul_div(&mut self) -> Result<u64, CalcError> {
        self.enter()?;
        let mut left = self.parse_unary()?;
        loop {
            match self.peek() {
                Some(ProgTok::Star) => {
                    self.next();
                    let right = self.parse_unary()?;
                    left = self.mask(left.wrapping_mul(right));
                }
                Some(ProgTok::Slash) => {
                    self.next();
                    let right = self.parse_unary()?;
                    if right == 0 {
                        return Err(CalcError::DivisionByZero);
                    }
                    left = if self.signed {
                        let a = self.word_size.sign_extend(left);
                        let b = self.word_size.sign_extend(right);
                        if b == 0 {
                            return Err(CalcError::DivisionByZero);
                        }
                        self.mask(a.wrapping_div(b) as u64)
                    } else {
                        self.mask(left / right)
                    };
                }
                Some(ProgTok::Percent) => {
                    self.next();
                    let right = self.parse_unary()?;
                    if right == 0 {
                        return Err(CalcError::DivisionByZero);
                    }
                    left = if self.signed {
                        let a = self.word_size.sign_extend(left);
                        let b = self.word_size.sign_extend(right);
                        if b == 0 {
                            return Err(CalcError::DivisionByZero);
                        }
                        self.mask(a.wrapping_rem(b) as u64)
                    } else {
                        self.mask(left % right)
                    };
                }
                _ => break,
            }
        }
        self.leave();
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<u64, CalcError> {
        self.enter()?;
        let res = match self.peek() {
            Some(ProgTok::Plus) => {
                self.next();
                self.parse_unary()
            }
            Some(ProgTok::Minus) => {
                self.next();
                let v = self.parse_unary()?;
                Ok(self.mask(0u64.wrapping_sub(v)))
            }
            Some(ProgTok::Tilde) => {
                self.next();
                let v = self.parse_unary()?;
                Ok(self.mask(!v))
            }
            _ => self.parse_primary(),
        };
        self.leave();
        res
    }

    fn parse_primary(&mut self) -> Result<u64, CalcError> {
        match self.next().cloned() {
            Some(ProgTok::Num(v)) => Ok(self.mask(v)),
            Some(ProgTok::LParen) => {
                let inner = self.parse_or()?;
                match self.next() {
                    Some(ProgTok::RParen) => Ok(inner),
                    _ => Err(CalcError::Syntax(String::from(
                        "Missing closing parenthesis ')'",
                    ))),
                }
            }
            Some(ProgTok::Ident(name)) => {
                if !matches!(self.peek(), Some(ProgTok::LParen)) {
                    return Err(CalcError::UnknownIdentifier(name));
                }
                self.next();
                let mut args = Vec::new();
                if !matches!(self.peek(), Some(ProgTok::RParen)) {
                    loop {
                        args.push(self.parse_or()?);
                        if matches!(self.peek(), Some(ProgTok::Comma)) {
                            self.next();
                        } else {
                            break;
                        }
                    }
                }
                match self.next() {
                    Some(ProgTok::RParen) => {}
                    _ => {
                        return Err(CalcError::Syntax(format!(
                            "Missing closing parenthesis after '{name}('"
                        )));
                    }
                }
                self.eval_func(&name, &args)
            }
            _ => Err(CalcError::Syntax(String::from(
                "Expected an integer literal or '('",
            ))),
        }
    }

    fn eval_func(&self, name: &str, args: &[u64]) -> Result<u64, CalcError> {
        match name {
            "not" => {
                if args.len() != 1 {
                    return Err(CalcError::Syntax(String::from("not() expects 1 argument")));
                }
                Ok(self.mask(!args[0]))
            }
            "nand" => {
                if args.len() != 2 {
                    return Err(CalcError::Syntax(String::from(
                        "nand() expects 2 arguments",
                    )));
                }
                Ok(self.mask(!(args[0] & args[1])))
            }
            "nor" => {
                if args.len() != 2 {
                    return Err(CalcError::Syntax(String::from("nor() expects 2 arguments")));
                }
                Ok(self.mask(!(args[0] | args[1])))
            }
            "rol" => {
                if args.len() != 2 {
                    return Err(CalcError::Syntax(String::from("rol() expects 2 arguments")));
                }
                let s = (args[1] % (self.word_size.bits() as u64)) as u32;
                Ok(self.word_size.rotate_left(args[0], s))
            }
            "ror" => {
                if args.len() != 2 {
                    return Err(CalcError::Syntax(String::from("ror() expects 2 arguments")));
                }
                let s = (args[1] % (self.word_size.bits() as u64)) as u32;
                Ok(self.word_size.rotate_right(args[0], s))
            }
            "shl" => {
                if args.len() != 2 {
                    return Err(CalcError::Syntax(String::from("shl() expects 2 arguments")));
                }
                let w = self.word_size.bits() as u64;
                Ok(if args[1] >= w {
                    0
                } else {
                    self.mask(args[0] << (args[1] as u32))
                })
            }
            "shr" => {
                if args.len() != 2 {
                    return Err(CalcError::Syntax(String::from("shr() expects 2 arguments")));
                }
                let w = self.word_size.bits() as u64;
                Ok(if args[1] >= w {
                    0
                } else {
                    self.mask(args[0] >> (args[1] as u32))
                })
            }
            "popcnt" => {
                if args.len() != 1 {
                    return Err(CalcError::Syntax(String::from(
                        "popcnt() expects 1 argument",
                    )));
                }
                Ok(self.mask(args[0]).count_ones() as u64)
            }
            "clz" => {
                if args.len() != 1 {
                    return Err(CalcError::Syntax(String::from("clz() expects 1 argument")));
                }
                let v = self.mask(args[0]);
                let leading = v.leading_zeros().saturating_sub(64 - self.word_size.bits());
                Ok(leading as u64)
            }
            "bswap" => {
                if args.len() != 1 {
                    return Err(CalcError::Syntax(String::from(
                        "bswap() expects 1 argument",
                    )));
                }
                let v = self.mask(args[0]);
                let swapped = match self.word_size {
                    WordSize::Bits8 => v,
                    WordSize::Bits16 => (v as u16).swap_bytes() as u64,
                    WordSize::Bits32 => (v as u32).swap_bytes() as u64,
                    WordSize::Bits64 => v.swap_bytes(),
                };
                Ok(self.mask(swapped))
            }
            _ => Err(CalcError::UnknownIdentifier(name.to_string())),
        }
    }
}

/// Evaluate a Programmer mode integer/bitwise expression.
pub fn eval_programmer(
    input: &str,
    default_base: NumBase,
    word_size: WordSize,
    signed: bool,
) -> Result<ProgEvalResult, CalcError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(CalcError::EmptyExpression);
    }
    let tokens = tokenize_prog(trimmed, default_base)?;
    if tokens.is_empty() {
        return Err(CalcError::EmptyExpression);
    }
    let mut parser = ProgParser {
        tokens: &tokens,
        pos: 0,
        word_size,
        signed,
        depth: 0,
    };
    let raw = parser.parse_or()?;
    if parser.pos < parser.tokens.len() {
        return Err(CalcError::Syntax(String::from(
            "Unexpected trailing input after expression",
        )));
    }
    Ok(ProgEvalResult::from_raw(raw, word_size, signed))
}
