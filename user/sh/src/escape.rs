//! Backslash escapes as `echo -e`, `printf` and `$'...'` know them.

use fe_ulib::prelude::*;

/// Which set of escapes is meant.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Style {
    /// `echo -e` and `printf %b`: octal is `\0nnn`, `\c` ends the output.
    Echo,
    /// The format of `printf`: octal is `\nnn`.
    Printf,
    /// `$'...'`: octal is `\nnn`, `\cx` is a control character.
    Ansi,
}

/// The result of decoding.
pub struct Decoded {
    /// The bytes, which need not be UTF-8.
    pub bytes: Vec<u8>,
    /// `\c` was found: nothing more may be printed.
    pub stop: bool,
}

impl Decoded {
    /// The bytes as text, with invalid sequences replaced.
    pub fn text_lossy(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }
}

type Chars<'a> = core::iter::Peekable<core::str::Chars<'a>>;

fn number(chars: &mut Chars<'_>, radix: u32, most: usize) -> Option<u32> {
    let mut value = 0u32;
    let mut digits = 0;
    while digits < most {
        let Some(d) = chars.peek().and_then(|c| c.to_digit(radix)) else {
            break;
        };
        chars.next();
        value = value.wrapping_mul(radix).wrapping_add(d);
        digits += 1;
    }
    (digits > 0).then_some(value)
}

fn push_char(bytes: &mut Vec<u8>, c: char) {
    let mut buf = [0; 4];
    bytes.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
}

/// Replace the escapes in `text`. Unknown ones stay as they are.
pub fn decode(text: &str, style: Style) -> Decoded {
    let mut out = Vec::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            push_char(&mut out, c);
            continue;
        }
        let Some(e) = chars.next() else {
            out.push(b'\\');
            break;
        };
        match e {
            'a' => out.push(7),
            'b' => out.push(8),
            'e' | 'E' => out.push(27),
            'f' => out.push(12),
            'n' => out.push(b'\n'),
            'r' => out.push(b'\r'),
            't' => out.push(b'\t'),
            'v' => out.push(11),
            '\\' => out.push(b'\\'),
            '\'' | '"' | '?' if style != Style::Echo => push_char(&mut out, e),
            'c' if style == Style::Echo => {
                return Decoded {
                    bytes: out,
                    stop: true,
                };
            }
            'c' if style == Style::Ansi => match chars.next() {
                Some(x) if x.is_ascii() => out.push((x.to_ascii_uppercase() as u8) ^ 0x40),
                Some(x) => push_char(&mut out, x),
                None => out.extend_from_slice(b"\\c"),
            },
            'x' => match number(&mut chars, 16, 2) {
                Some(v) => out.push(v as u8),
                None => out.extend_from_slice(b"\\x"),
            },
            'u' | 'U' => {
                let most = if e == 'u' { 4 } else { 8 };
                match number(&mut chars, 16, most) {
                    Some(v) => push_char(&mut out, char::from_u32(v).unwrap_or('\u{fffd}')),
                    None => {
                        out.push(b'\\');
                        push_char(&mut out, e);
                    }
                }
            }
            '0' if style == Style::Echo => {
                let v = number(&mut chars, 8, 3).unwrap_or(0);
                out.push(v as u8);
            }
            '0'..='7' if style != Style::Echo => {
                let mut v = e as u32 - '0' as u32;
                for _ in 0..2 {
                    let Some(d) = chars.peek().and_then(|c| c.to_digit(8)) else {
                        break;
                    };
                    chars.next();
                    v = v * 8 + d;
                }
                out.push(v as u8);
            }
            _ => {
                out.push(b'\\');
                push_char(&mut out, e);
            }
        }
    }
    Decoded {
        bytes: out,
        stop: false,
    }
}
