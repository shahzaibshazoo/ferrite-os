//! `tr`: translate, squeeze or delete bytes from standard input.

use fe_ulib::io::stdin;
use fe_ulib::prelude::*;
use fe_util::args::Command;

use crate::util::input::BLOCK;
use crate::util::{options, put, quote, usage, warn};

#[derive(Clone, PartialEq, Eq, Debug)]
enum Token {
    Byte(u8),
    Repeat(u8, Option<u64>),
    Class(&'static str),
}

#[derive(Clone, Debug, Default)]
struct RunSet {
    runs: Vec<(u8, u128)>,
    total_len: u128,
}

impl RunSet {
    fn is_empty(&self) -> bool {
        self.total_len == 0
    }

    fn push_run(&mut self, byte: u8, count: u128) {
        if count == 0 {
            return;
        }
        if let Some(last) = self.runs.last_mut()
            && last.0 == byte
        {
            last.1 = last.1.saturating_add(count);
        } else {
            self.runs.push((byte, count));
        }
        self.total_len = self.total_len.saturating_add(count);
    }

    fn last_byte(&self) -> Option<u8> {
        self.runs.last().map(|&(b, _)| b)
    }

    fn to_flags(&self) -> [bool; 256] {
        let mut flags = [false; 256];
        for &(b, count) in &self.runs {
            if count > 0 {
                flags[b as usize] = true;
            }
        }
        flags
    }

    fn complement(&self) -> Self {
        let present = self.to_flags();
        let mut out = Self::default();
        for (b, &is_in) in present.iter().enumerate() {
            if !is_in {
                out.push_run(b as u8, 1);
            }
        }
        out
    }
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

fn parse_repeat_count(s: &str) -> Option<u64> {
    if s.is_empty() {
        return Some(0);
    }
    if s.starts_with('0') && s.len() > 1 {
        u64::from_str_radix(s, 8).ok()
    } else {
        s.parse::<u64>().ok()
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
                    let parsed_count = if count_str.is_empty() {
                        Some(0)
                    } else {
                        parse_repeat_count(count_str)
                    };
                    match parsed_count {
                        Some(0) => {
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
                        }
                        Some(n) => {
                            tokens.push(Token::Repeat(ch, Some(n)));
                        }
                        None => {
                            return Err(format!("invalid repeat count {}", quote(count_str)));
                        }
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

fn expand_tokens(tokens: &[Token], target_len: Option<u128>) -> RunSet {
    let mut fixed_len: u128 = 0;
    for t in tokens {
        let len: u128 = match t {
            Token::Byte(_) => 1,
            Token::Repeat(_, Some(n)) => u128::from(*n),
            Token::Repeat(_, None) => 0,
            Token::Class(name) => {
                let mut tmp = Vec::new();
                expand_class(name, &mut tmp);
                tmp.len() as u128
            }
        };
        fixed_len = fixed_len.saturating_add(len);
    }
    let fill_len = target_len.unwrap_or(0).saturating_sub(fixed_len);

    let mut out = RunSet::default();
    let mut class_buf = Vec::new();
    for t in tokens {
        match t {
            Token::Byte(b) => out.push_run(*b, 1),
            Token::Repeat(b, Some(n)) => out.push_run(*b, u128::from(*n)),
            Token::Repeat(b, None) => out.push_run(*b, fill_len),
            Token::Class(name) => {
                class_buf.clear();
                expand_class(name, &mut class_buf);
                for &b in &class_buf {
                    out.push_run(b, 1);
                }
            }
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
            s1 = s1.complement();
        }

        if delete && !squeeze {
            return Ok(Self {
                delete: Some(s1.to_flags()),
                translate: None,
                squeeze: None,
            });
        }

        if delete && squeeze {
            let spec2 = set2_spec.ok_or_else(|| String::from("missing operand after string1"))?;
            let t2 = parse_set(spec2, false)?;
            let s2 = expand_tokens(&t2, None);
            return Ok(Self {
                delete: Some(s1.to_flags()),
                translate: None,
                squeeze: Some(s2.to_flags()),
            });
        }

        if squeeze && set2_spec.is_none() {
            return Ok(Self {
                delete: None,
                translate: None,
                squeeze: Some(s1.to_flags()),
            });
        }

        // Translation mode (with optional squeeze on set2).
        let spec2 = set2_spec.ok_or_else(|| String::from("missing operand after string1"))?;
        let t2 = parse_set(spec2, true)?;
        let s2 = expand_tokens(&t2, Some(s1.total_len));

        if !truncate && !s1.is_empty() && s2.is_empty() {
            return Err(String::from(
                "when not truncating set1, string2 must be non-empty",
            ));
        }

        let mut map = [0u8; 256];
        for (i, slot) in map.iter_mut().enumerate() {
            *slot = i as u8;
        }
        let limit = if truncate {
            s1.total_len.min(s2.total_len)
        } else {
            s1.total_len
        };
        let s2_last = s2.last_byte();
        let mut i1 = 0usize;
        let mut rem1 = s1.runs.first().map_or(0, |r| r.1);
        let mut i2 = 0usize;
        let mut rem2 = s2.runs.first().map_or(0, |r| r.1);
        let mut done: u128 = 0;

        while done < limit && i1 < s1.runs.len() {
            while i1 < s1.runs.len() && rem1 == 0 {
                i1 += 1;
                rem1 = s1.runs.get(i1).map_or(0, |r| r.1);
            }
            if i1 >= s1.runs.len() {
                break;
            }
            while i2 < s2.runs.len() && rem2 == 0 {
                i2 += 1;
                rem2 = s2.runs.get(i2).map_or(0, |r| r.1);
            }
            let src = s1.runs[i1].0;
            let remaining_total = limit - done;
            let (step, dst) = if i2 < s2.runs.len() {
                let s = rem1.min(rem2).min(remaining_total);
                rem2 -= s;
                (s, s2.runs[i2].0)
            } else {
                let s = rem1.min(remaining_total);
                (s, s2_last.unwrap_or(src))
            };
            rem1 -= step;
            done += step;
            map[src as usize] = dst;
        }

        let sq = if squeeze { Some(s2.to_flags()) } else { None };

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
