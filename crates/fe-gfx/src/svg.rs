//! The path data syntax of SVG, used for icons.

use crate::geom::Point;
use crate::path::Path;
use core::fmt;

/// Why path data could not be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathErrorKind {
    /// A command letter was expected.
    Command,
    /// A number was expected.
    Number,
    /// The large arc or sweep flag of an arc must be 0 or 1.
    Flag,
    /// Path data must begin with a move command.
    NoMove,
}

/// A syntax error in path data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PathError {
    /// Byte position in the text.
    pub offset: usize,
    /// What was wrong there.
    pub kind: PathErrorKind,
}

impl fmt::Display for PathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let what = match self.kind {
            PathErrorKind::Command => "expected a path command",
            PathErrorKind::Number => "expected a number",
            PathErrorKind::Flag => "expected 0 or 1",
            PathErrorKind::NoMove => "path must start with a move",
        };
        write!(f, "{what} at byte {}", self.offset)
    }
}

impl core::error::Error for PathError {}

struct Reader<'a> {
    text: &'a str,
    at: usize,
}

impl Reader<'_> {
    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }

    fn skip_space(&mut self) {
        while self.peek().is_some_and(|c| c.is_ascii_whitespace()) {
            self.at += 1;
        }
    }

    /// Skips the space and single comma allowed between values.
    fn skip_separator(&mut self) {
        self.skip_space();
        if self.peek() == Some(b',') {
            self.at += 1;
            self.skip_space();
        }
    }

    fn error(&self, kind: PathErrorKind) -> PathError {
        PathError {
            offset: self.at,
            kind,
        }
    }

    fn digits(&mut self) -> usize {
        let start = self.at;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.at += 1;
        }
        self.at - start
    }

    fn sign(&mut self) {
        if matches!(self.peek(), Some(b'+' | b'-')) {
            self.at += 1;
        }
    }

    /// True when the next token starts a number.
    fn has_number(&self) -> bool {
        self.peek()
            .is_some_and(|c| c.is_ascii_digit() || matches!(c, b'+' | b'-' | b'.'))
    }

    /// Reads a number. Numbers may follow each other without a separator, as in
    /// `1.5.5` or `1-2`.
    fn number(&mut self) -> Result<f32, PathError> {
        self.skip_separator();
        let start = self.at;
        self.sign();
        let mut count = self.digits();
        if self.peek() == Some(b'.') {
            self.at += 1;
            count += self.digits();
        }
        if count == 0 {
            self.at = start;
            return Err(self.error(PathErrorKind::Number));
        }
        let mantissa_end = self.at;
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.at += 1;
            self.sign();
            if self.digits() == 0 {
                self.at = mantissa_end;
            }
        }
        self.text[start..self.at]
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite())
            .ok_or(PathError {
                offset: start,
                kind: PathErrorKind::Number,
            })
    }

    fn flag(&mut self) -> Result<bool, PathError> {
        self.skip_separator();
        let value = match self.peek() {
            Some(b'0') => false,
            Some(b'1') => true,
            _ => return Err(self.error(PathErrorKind::Flag)),
        };
        self.at += 1;
        Ok(value)
    }
}

impl Path {
    /// Reads SVG path data, the content of a `d` attribute. All commands are
    /// understood, absolute and relative.
    pub fn from_svg(data: &str) -> Result<Path, PathError> {
        let mut r = Reader { text: data, at: 0 };
        let mut path = Path::new();
        // The second control point of the last cubic and the control point of
        // the last quadratic, for the smooth commands.
        let mut last_cubic: Option<Point> = None;
        let mut last_quad: Option<Point> = None;
        let mut command = 0u8;
        loop {
            r.skip_space();
            let Some(c) = r.peek() else {
                return Ok(path);
            };
            if c.is_ascii_alphabetic() {
                if !b"MmLlHhVvCcSsQqTtAaZz".contains(&c) {
                    return Err(r.error(PathErrorKind::Command));
                }
                if path.is_empty() && !matches!(c, b'M' | b'm') {
                    return Err(r.error(PathErrorKind::NoMove));
                }
                command = c;
                r.at += 1;
            } else {
                // More values repeat the command. Nothing repeats a close, and
                // values after a move draw lines.
                r.skip_separator();
                command = match command {
                    0 => return Err(r.error(PathErrorKind::NoMove)),
                    b'Z' | b'z' => return Err(r.error(PathErrorKind::Command)),
                    _ if !r.has_number() => return Err(r.error(PathErrorKind::Command)),
                    b'M' => b'L',
                    b'm' => b'l',
                    other => other,
                };
            }
            let now = path.current_point().unwrap_or_default();
            // Relative values are offsets from the current point.
            let base = if command.is_ascii_lowercase() {
                now
            } else {
                Point::default()
            };
            let pair = |r: &mut Reader<'_>| -> Result<Point, PathError> {
                let x = r.number()?;
                let y = r.number()?;
                Ok(Point::new(x + base.x, y + base.y))
            };
            let mirror = |p: Option<Point>| {
                p.map_or(now, |p| Point::new(2.0 * now.x - p.x, 2.0 * now.y - p.y))
            };
            let mut cubic = None;
            let mut quad = None;
            match command.to_ascii_uppercase() {
                b'M' => {
                    let p = pair(&mut r)?;
                    path.move_to(p.x, p.y);
                }
                b'L' => {
                    let p = pair(&mut r)?;
                    path.line_to(p.x, p.y);
                }
                b'H' => {
                    let x = r.number()? + base.x;
                    path.line_to(x, now.y);
                }
                b'V' => {
                    let y = r.number()? + base.y;
                    path.line_to(now.x, y);
                }
                b'C' => {
                    let a = pair(&mut r)?;
                    let b = pair(&mut r)?;
                    let p = pair(&mut r)?;
                    path.cubic_to(a.x, a.y, b.x, b.y, p.x, p.y);
                    cubic = Some(b);
                }
                b'S' => {
                    let a = mirror(last_cubic);
                    let b = pair(&mut r)?;
                    let p = pair(&mut r)?;
                    path.cubic_to(a.x, a.y, b.x, b.y, p.x, p.y);
                    cubic = Some(b);
                }
                b'Q' => {
                    let a = pair(&mut r)?;
                    let p = pair(&mut r)?;
                    path.quad_to(a.x, a.y, p.x, p.y);
                    quad = Some(a);
                }
                b'T' => {
                    let a = mirror(last_quad);
                    let p = pair(&mut r)?;
                    path.quad_to(a.x, a.y, p.x, p.y);
                    quad = Some(a);
                }
                b'A' => {
                    let rx = r.number()?;
                    let ry = r.number()?;
                    let rotation = r.number()?;
                    let large = r.flag()?;
                    let sweep = r.flag()?;
                    let p = pair(&mut r)?;
                    path.arc_to(rx, ry, rotation, large, sweep, p.x, p.y);
                }
                _ => path.close(),
            }
            last_cubic = cubic;
            last_quad = quad;
        }
    }
}
