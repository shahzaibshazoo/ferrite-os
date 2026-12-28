//! `tr`: translate, squeeze or delete bytes from standard input.

use fe_ulib::io::stdin;
use fe_ulib::prelude::*;
use fe_util::args::Command;

use crate::util::input::BLOCK;
use crate::util::{options, put, quote, usage, warn};

#[derive(Clone, PartialEq, Eq, Debug)]
enum Token {
    Byte(u8),
    Repeat(u8, Option<usize>),
    Class(&'static str),
}

fn expand_class(name: &str, out: &mut Vec<u8>) -> bool {
    match name {
        "alnum" => {
            for b in b'0'..=b'9' {
                out.push(b);
            }
            for b in b'A'..=b'Z' {
                out.push(b);
            }
            for b in b'a'..=b'z' {
                out.push(b);
            }
        }
        "alpha" => {
            for b in b'A'..=b'Z' {
                out.push(b);
            }
            for b in b'a'..=b'z' {
                out.push(b);
            }
        }
        "blank" => {
            out.push(b'\t');
            out.push(b' ');
        }
        "cntrl" => {
            for b in 0u8..=31 {
                out.push(b);
            }
            out.push(127);
        }
        "digit" => {
            for b in b'0'..=b'9' {
                out.push(b);
            }
        }
        "graph" => {
            for b in 33u8..=126 {
                out.push(b);
            }
        }
        "lower" => {
            for b in b'a'..=b'z' {
                out.push(b);
            }
        }
        "print" => {
            for b in 32u8..=126 {
                out.push(b);
            }
        }
        "punct" => {
            for b in 33u8..=126 {
                if !b.is_ascii_alphanumeric() {
                    out.push(b);
                }
            }
        }
        "space" => {
            out.extend_from_slice(&[b'\t', b'\n', 0x0b, 0x0c, b'\r', b' ']);
        }
        "upper" => {
            for b in b'A'..=b'Z' {
                out.push(b);
            }
        }
        "xdigit" => {
            for b in b'0'..=b'9' {
                out.push(b);
            }
            for b in b'A'..=b'F' {
                out.push(b);
            }
            for b in b'a'..=b'f' {
                out.push(b);
            }
        }
        _ => return false,
    }
    true
}

fn class_name_static(name: &str) -> Option<&'static str> {
    match name {
        "alnum" => Some("alnum"),
        "alpha" => Some("alpha"),
        "blank" => Some("blank"),
        "cntrl" => Some("cntrl"),
        "digit" => Some("digit"),
        "graph" => Some("graph"),
        "lower" => Some("lower"),
        "print" => Some("print"),
        "punct" => Some("punct"),
        "space" => Some("space"),
        "upper" => Some("upper"),
        "xdigit" => Some("xdigit"),
        _ => None,
    }
}

/// Parse one escaped or literal byte starting at `bytes[*i]`.
fn parse_one_byte(bytes: &[u8], i: &mut usize) -> u8 {
    let b = bytes[*i];
    *i += 1;
    if b != b'\\' || *i >= bytes.len() {
        return b;
    }
    let next = bytes[*i];
    if (b'0'..=b'7').contains(&next) {
        let mut val: u16 = 0;
        let mut count = 0;
        while *i < bytes.len() && count < 3 && (b'0'..=b'7').contains(&bytes[*i]) {
            let candidate = val * 8 + u16::from(bytes[*i] - b'0');
            if candidate > 255 {
                break;
            }
            val = candidate;
            *i += 1;
            count += 1;
        }
        return val as u8;
    }
    *i += 1;
    match next {
        b'\\' => b'\\',
        b'a' => 0x07,
        b'b' => 0x08,
        b'f' => 0x0c,
        b'n' => b'\n',
        b'r' => b'\r',
        b't' => b'\t',
        b'v' => 0x0b,
        other => other,
    }
}

fn parse_repeat_count(s: &str) -> Option<usize> {
    if s.is_empty() {
        return Some(0);
    }
    if s.starts_with('0') && s.len() > 1 {
        usize::from_str_radix(s, 8).ok()
    } else {
        s.parse::<usize>().ok()
    }
}

/// Parse a `tr` set specification into tokens.
fn parse_set(spec: &str, allow_indefinite: bool) -> Result<Vec<Token>, String> {
    let bytes = spec.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    let mut has_indefinite = false;

    while i < bytes.len() {
        if bytes[i] == b'[' && i + 2 < bytes.len() {
            // Character class `[:name:]`
            if bytes[i + 1] == b':'
                && let Some(end_rel) = bytes[i + 2..].windows(2).position(|w| w == b":]")
            {
                let name_bytes = &bytes[i + 2..i + 2 + end_rel];
                let name = core::str::from_utf8(name_bytes).unwrap_or("");
                let Some(static_name) = class_name_static(name) else {
                    return Err(format!("invalid character class {}", quote(name)));
                };
                tokens.push(Token::Class(static_name));
                i = i + 2 + end_rel + 2;
                continue;
            }
            // Equivalence class `[=c=]`
            if bytes[i + 1] == b'=' {
                let mut j = i + 2;
                if j < bytes.len() {
                    let ch = parse_one_byte(bytes, &mut j);
                    if j + 1 < bytes.len() && bytes[j] == b'=' && bytes[j + 1] == b']' {
                        tokens.push(Token::Byte(ch));
                        i = j + 2;
                        continue;
                    }
                }
            }
            // Repeat `[c*n]` or `[c*]`
            let mut j = i + 1;
            let ch = parse_one_byte(bytes, &mut j);
            if j < bytes.len() && bytes[j] == b'*' {
                j += 1;
                if let Some(close_rel) = bytes[j..].iter().position(|&b| b == b']') {
                    let count_str = core::str::from_utf8(&bytes[j..j + close_rel]).unwrap_or("");
                    if count_str.is_empty() || count_str == "0" {
                        if !allow_indefinite {
                            return Err(String::from(
                                "the [c*] repeat construct may not appear in string1",
                            ));
                        }
                        if has_indefinite {
                            return Err(String::from(
                                "only one [c*] repeat construct may appear in string2",
                            ));
                        }
                        has_indefinite = true;
                        tokens.push(Token::Repeat(ch, None));
                    } else {
                        let Some(n) = parse_repeat_count(count_str) else {
                            return Err(format!("invalid repeat count {}", quote(count_str)));
                        };
                        tokens.push(Token::Repeat(ch, Some(n)));
                    }
                    i = j + close_rel + 1;
                    continue;
                }
            }
        }

        let start = parse_one_byte(bytes, &mut i);
        if i + 1 < bytes.len() && bytes[i] == b'-' {
            i += 1;
            let end = parse_one_byte(bytes, &mut i);
            if end < start {
                return Err(format!(
                    "range-endpoints of '{}-{}' are in reverse collating sequence order",
                    start as char, end as char
                ));
            }
            for b in start..=end {
                tokens.push(Token::Byte(b));
            }
        } else {
            tokens.push(Token::Byte(start));
        }
    }

    Ok(tokens)
}

fn expand_tokens(tokens: &[Token], target_len: Option<usize>) -> Vec<u8> {
    let fixed_len: usize = tokens
        .iter()
        .map(|t| match t {
            Token::Byte(_) => 1,
            Token::Repeat(_, Some(n)) => *n,
            Token::Repeat(_, None) => 0,
            Token::Class(name) => {
                let mut tmp = Vec::new();
                expand_class(name, &mut tmp);
                tmp.len()
            }
        })
        .sum();
    let fill_len = target_len.unwrap_or(0).saturating_sub(fixed_len);

    let mut out = Vec::with_capacity(fixed_len + fill_len);
    for t in tokens {
        match t {
            Token::Byte(b) => out.push(*b),
            Token::Repeat(b, Some(n)) => {
                for _ in 0..*n {
                    out.push(*b);
                }
            }
            Token::Repeat(b, None) => {
                for _ in 0..fill_len {
                    out.push(*b);
                }
            }
            Token::Class(name) => {
                expand_class(name, &mut out);
            }
        }
    }
    out
}

fn complement_set(set: &[u8]) -> Vec<u8> {
    let mut present = [false; 256];
    for &b in set {
        present[b as usize] = true;
    }
    let mut out = Vec::with_capacity(256);
    for (b, &is_in) in present.iter().enumerate() {
        if !is_in {
            out.push(b as u8);
        }
    }
    out
}

struct TrTables {
    delete: Option<[bool; 256]>,
    translate: Option<[u8; 256]>,
    squeeze: Option<[bool; 256]>,
}

impl TrTables {
    fn build(
        complement: bool,
        delete: bool,
        squeeze: bool,
        truncate: bool,
        set1_spec: &str,
        set2_spec: Option<&str>,
    ) -> Result<Self, String> {
        let t1 = parse_set(set1_spec, false)?;
        let mut s1 = expand_tokens(&t1, None);
        if complement {
            s1 = complement_set(&s1);
        }

        if delete && !squeeze {
            let mut del = [false; 256];
            for b in s1 {
                del[b as usize] = true;
            }
            return Ok(Self {
                delete: Some(del),
                translate: None,
                squeeze: None,
            });
        }

        if delete && squeeze {
            let spec2 = set2_spec.ok_or_else(|| String::from("missing operand after string1"))?;
            let t2 = parse_set(spec2, false)?;
            let s2 = expand_tokens(&t2, None);
            let mut del = [false; 256];
            for b in s1 {
                del[b as usize] = true;
            }
            let mut sq = [false; 256];
            for b in s2 {
                sq[b as usize] = true;
            }
            return Ok(Self {
                delete: Some(del),
                translate: None,
                squeeze: Some(sq),
            });
        }

        if squeeze && set2_spec.is_none() {
            let mut sq = [false; 256];
            for b in s1 {
                sq[b as usize] = true;
            }
            return Ok(Self {
                delete: None,
                translate: None,
                squeeze: Some(sq),
            });
        }

        // Translation mode (with optional squeeze on set2).
        let spec2 = set2_spec.ok_or_else(|| String::from("missing operand after string1"))?;
        let t2 = parse_set(spec2, true)?;
        let s2 = expand_tokens(&t2, Some(s1.len()));

        if !s1.is_empty() && s2.is_empty() {
            return Err(String::from(
                "when not truncating set1, string2 must be non-empty",
            ));
        }

        let mut map = [0u8; 256];
        for (i, slot) in map.iter_mut().enumerate() {
            *slot = i as u8;
        }
        let limit = if truncate {
            s1.len().min(s2.len())
        } else {
            s1.len()
        };
        for i in 0..limit {
            let src = s1[i];
            let dst = if i < s2.len() {
                s2[i]
            } else {
                *s2.last().unwrap_or(&src)
            };
            map[src as usize] = dst;
        }

        let sq = if squeeze {
            let mut flags = [false; 256];
            for b in s2 {
                flags[b as usize] = true;
            }
            Some(flags)
        } else {
            None
        };

        Ok(Self {
            delete: None,
            translate: Some(map),
            squeeze: sq,
        })
    }

    fn apply_chunk(&self, chunk: &[u8], last_out: &mut Option<u8>, out: &mut Vec<u8>) {
        out.clear();
        for &b in chunk {
            if let Some(del) = &self.delete
                && del[b as usize]
            {
                continue;
            }
            let mapped = if let Some(map) = &self.translate {
                map[b as usize]
            } else {
                b
            };
            if let Some(sq) = &self.squeeze
                && sq[mapped as usize]
                && *last_out == Some(mapped)
            {
                continue;
            }
            out.push(mapped);
            *last_out = Some(mapped);
        }
    }
}

/// The `tr` command: translate or delete characters.
pub fn tr(args: &[String]) -> i32 {
    let cmd = Command::new("tr")
        .about("Translate, squeeze and/or delete characters from standard input")
        .flag('c', "complement", "Use the complement of SET1")
        .flag('C', "", "Same as -c")
        .flag('d', "delete", "Delete characters in SET1, do not translate")
        .flag(
            's',
            "squeeze-repeats",
            "Replace each sequence of a repeated character with one",
        )
        .flag(
            't',
            "truncate-set1",
            "First truncate SET1 to length of SET2",
        )
        .positional("SET", "Character sets", 1, 2);
    let m = match options(&cmd, args) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let complement = m.flag("complement") || m.flag("C");
    let delete = m.flag("delete");
    let squeeze = m.flag("squeeze-repeats");
    let truncate = m.flag("truncate-set1");
    let pos = m.positionals();

    if delete && !squeeze && pos.len() > 1 {
        return usage("tr", format!("extra operand {}", quote(&pos[1])));
    }
    if (!delete && !squeeze || delete && squeeze) && pos.len() < 2 {
        return usage("tr", format!("missing operand after {}", quote(&pos[0])));
    }

    let tables = match TrTables::build(
        complement,
        delete,
        squeeze,
        truncate,
        &pos[0],
        pos.get(1).map(String::as_str),
    ) {
        Ok(t) => t,
        Err(msg) => {
            warn!("tr", "{msg}");
            return 1;
        }
    };

    let mut inp = stdin();
    let mut buf = vec![0u8; BLOCK];
    let mut out = Vec::with_capacity(BLOCK);
    let mut last_out: Option<u8> = None;

    loop {
        match inp.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                tables.apply_chunk(&buf[..n], &mut last_out, &mut out);
                if !out.is_empty() {
                    put(&out);
                }
            }
            Err(fe_ulib::Errno::EINTR) => {}
            Err(e) => {
                warn!("tr", "read error: {e}");
                return 1;
            }
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_tr(
        c: bool,
        d: bool,
        s: bool,
        t: bool,
        s1: &str,
        s2: Option<&str>,
        data: &[u8],
    ) -> Vec<u8> {
        let tables = TrTables::build(c, d, s, t, s1, s2).unwrap();
        let mut out = Vec::new();
        let mut last = None;
        tables.apply_chunk(data, &mut last, &mut out);
        out
    }

    #[test]
    fn tr_classes_ranges_repeats_and_complement() {
        assert_eq!(
            run_tr(
                false,
                false,
                false,
                false,
                "[:lower:]",
                Some("[:upper:]"),
                b"hello 123"
            ),
            b"HELLO 123"
        );
        assert_eq!(
            run_tr(false, true, false, false, "0-9", None, b"a1b2c3"),
            b"abc"
        );
        assert_eq!(
            run_tr(true, true, false, false, "[:digit:]\n", None, b"a1b2\nc3"),
            b"12\n3"
        );
        assert_eq!(
            run_tr(false, false, true, false, " ", None, b"a   b  c"),
            b"a b c"
        );
        assert_eq!(
            run_tr(false, false, false, false, "a-z", Some("[x*]"), b"hello"),
            b"xxxxx"
        );
        assert_eq!(
            run_tr(false, false, false, true, "abcd", Some("12"), b"abcd"),
            b"12cd"
        );
        assert_eq!(
            run_tr(false, false, false, false, "\\000\\n", Some("_ "), b"\0a\n"),
            b"_a "
        );
    }
}
