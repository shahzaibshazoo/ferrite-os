//! Splits a byte stream into characters, control characters and escape
//! sequences, following the DEC state diagram (Paul Williams' description of
//! the VT500 parser), with UTF-8 input.
//!
//! Bytes are first decoded to characters, so C1 controls arrive as the
//! characters U+0080 to U+009F, as in xterm in UTF-8 mode. All state is kept
//! between calls, the input may be split at any byte.

use alloc::string::String;

/// Most parameters of one control sequence. Further ones are ignored.
const MAX_PARAMS: usize = 32;
/// Most intermediate bytes. A sequence with more is ignored.
const MAX_INTERMEDIATES: usize = 2;

/// Numeric parameters of a control sequence.
#[derive(Clone, Copy, Default)]
pub(crate) struct Params {
    values: [u16; MAX_PARAMS],
    /// Bit `i` is set if value `i` followed a colon and so is a part of the one before.
    subs: u32,
    len: usize,
}

impl Params {
    pub fn len(&self) -> usize {
        self.len
    }

    /// The value at `i`, or 0 if it is missing.
    pub fn get(&self, i: usize) -> u16 {
        if i < self.len { self.values[i] } else { 0 }
    }

    /// The value at `i`, with `default` for a missing or zero parameter.
    pub fn or(&self, i: usize, default: u16) -> usize {
        usize::from(match self.get(i) {
            0 => default,
            v => v,
        })
    }

    pub fn is_sub(&self, i: usize) -> bool {
        i < self.len && self.subs & (1 << i) != 0
    }

    pub fn has_subs(&self) -> bool {
        self.subs != 0
    }
}

/// Receives what the parser finds.
pub(crate) trait Perform {
    /// A printable character outside the fast path.
    fn print(&mut self, c: char);
    /// A run of printable ASCII bytes, 0x20 to 0x7E.
    fn print_ascii(&mut self, run: &[u8]);
    /// A C0 or C1 control character.
    fn execute(&mut self, c: char);
    fn esc_dispatch(&mut self, intermediates: &[u8], byte: u8);
    /// `private` is one of `<=>?` or 0.
    fn csi_dispatch(&mut self, private: u8, params: &Params, intermediates: &[u8], byte: u8);
    fn osc_dispatch(&mut self, data: &str, bell: bool);
    /// Longest operating system command that is kept.
    fn osc_limit(&self) -> usize;
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
enum State {
    #[default]
    Ground,
    Escape,
    EscapeIntermediate,
    CsiEntry,
    CsiParam,
    CsiIntermediate,
    CsiIgnore,
    OscString,
    /// An escape inside an operating system command, probably the terminator.
    OscEscape,
    /// DCS, SOS, PM and APC strings. Their content is not used.
    IgnoreString,
}

/// Incremental UTF-8 decoder that rejects overlong forms and surrogates.
#[derive(Clone, Copy, Default)]
struct Utf8 {
    code: u32,
    need: u8,
    low: u8,
    high: u8,
}

enum Decoded {
    More,
    Char(char),
    /// The byte does not fit the sequence: emit a replacement and feed it again.
    Retry,
}

impl Utf8 {
    fn push(&mut self, b: u8) -> Decoded {
        if self.need == 0 {
            let (need, code, low, high) = match b {
                0x00..=0x7F => return Decoded::Char(char::from(b)),
                0xC2..=0xDF => (1, b & 0x1F, 0x80, 0xBF),
                0xE0 => (2, b & 0x0F, 0xA0, 0xBF),
                0xE1..=0xEC | 0xEE..=0xEF => (2, b & 0x0F, 0x80, 0xBF),
                0xED => (2, b & 0x0F, 0x80, 0x9F),
                0xF0 => (3, b & 0x07, 0x90, 0xBF),
                0xF1..=0xF3 => (3, b & 0x07, 0x80, 0xBF),
                0xF4 => (3, b & 0x07, 0x80, 0x8F),
                _ => return Decoded::Char(char::REPLACEMENT_CHARACTER),
            };
            *self = Utf8 {
                code: u32::from(code),
                need,
                low,
                high,
            };
            return Decoded::More;
        }
        if b < self.low || b > self.high {
            self.need = 0;
            return Decoded::Retry;
        }
        self.code = (self.code << 6) | u32::from(b & 0x3F);
        (self.low, self.high) = (0x80, 0xBF);
        self.need -= 1;
        if self.need > 0 {
            return Decoded::More;
        }
        Decoded::Char(char::from_u32(self.code).unwrap_or(char::REPLACEMENT_CHARACTER))
    }
}

#[derive(Default)]
pub(crate) struct Parser {
    state: State,
    utf8: Utf8,
    params: Params,
    current: u16,
    /// A parameter has been started, so the sequence has at least one.
    has_param: bool,
    current_is_sub: bool,
    private: u8,
    intermediates: [u8; MAX_INTERMEDIATES],
    n_intermediates: usize,
    overflow: bool,
    osc: String,
}

impl Parser {
    pub fn advance(&mut self, p: &mut impl Perform, bytes: &[u8]) {
        let mut i = 0;
        while i < bytes.len() {
            if self.state == State::Ground && self.utf8.need == 0 {
                let run = bytes[i..]
                    .iter()
                    .position(|b| !(0x20..0x7F).contains(b))
                    .unwrap_or(bytes.len() - i);
                if run > 0 {
                    p.print_ascii(&bytes[i..i + run]);
                    i += run;
                    continue;
                }
            }
            match self.utf8.push(bytes[i]) {
                Decoded::More => i += 1,
                Decoded::Char(c) => {
                    i += 1;
                    self.step(p, c);
                }
                Decoded::Retry => self.step(p, char::REPLACEMENT_CHARACTER),
            }
        }
    }

    fn clear(&mut self) {
        self.params = Params::default();
        self.current = 0;
        self.has_param = false;
        self.current_is_sub = false;
        self.private = 0;
        self.n_intermediates = 0;
        self.overflow = false;
    }

    fn collect(&mut self, b: u8) {
        if self.n_intermediates < MAX_INTERMEDIATES {
            self.intermediates[self.n_intermediates] = b;
            self.n_intermediates += 1;
        } else {
            self.overflow = true;
        }
    }

    fn finish_param(&mut self) {
        let n = self.params.len;
        if n < MAX_PARAMS {
            self.params.values[n] = self.current;
            if self.current_is_sub {
                self.params.subs |= 1 << n;
            }
            self.params.len += 1;
        }
        self.current = 0;
    }

    fn param_byte(&mut self, b: u8) {
        self.has_param = true;
        match b {
            b'0'..=b'9' => {
                self.current = self
                    .current
                    .saturating_mul(10)
                    .saturating_add(u16::from(b - b'0'));
            }
            _ => {
                self.finish_param();
                self.current_is_sub = b == b':';
            }
        }
    }

    fn csi(&mut self, p: &mut impl Perform, b: u8) {
        if self.has_param {
            self.finish_param();
        }
        self.state = State::Ground;
        if !self.overflow {
            p.csi_dispatch(
                self.private,
                &self.params,
                &self.intermediates[..self.n_intermediates],
                b,
            );
        }
    }

    fn start_osc(&mut self) {
        self.osc.clear();
        self.overflow = false;
        self.state = State::OscString;
    }

    fn end_osc(&mut self, p: &mut impl Perform, bell: bool) {
        self.state = State::Ground;
        if !self.overflow {
            p.osc_dispatch(&self.osc, bell);
        }
        self.drop_osc();
    }

    fn drop_osc(&mut self) {
        // A large clipboard transfer must not keep its memory.
        if self.osc.capacity() > 4096 {
            self.osc = String::new();
        } else {
            self.osc.clear();
        }
    }

    fn step(&mut self, p: &mut impl Perform, c: char) {
        // These act the same in every state.
        match c {
            '\x18' | '\x1a' => {
                self.drop_osc();
                self.state = State::Ground;
                p.execute(c);
                return;
            }
            '\x1b' => {
                if self.state == State::OscString {
                    self.state = State::OscEscape;
                } else {
                    self.drop_osc();
                    self.clear();
                    self.state = State::Escape;
                }
                return;
            }
            '\u{80}'..='\u{9f}' => {
                self.c1(p, c);
                return;
            }
            _ => {}
        }
        let b = if c.is_ascii() { c as u8 } else { 0xFF };
        match self.state {
            State::Ground => match b {
                0x00..=0x1F => p.execute(c),
                0x7F => {}
                0x20..=0x7E => p.print_ascii(&[b]),
                _ => p.print(c),
            },
            State::OscString => match c {
                '\x07' => self.end_osc(p, true),
                '\0'..='\x1f' => {}
                _ => {
                    if self.osc.len() + c.len_utf8() <= p.osc_limit() {
                        self.osc.push(c);
                    } else {
                        self.overflow = true;
                    }
                }
            },
            State::OscEscape => {
                if c == '\\' {
                    self.end_osc(p, false);
                } else {
                    self.drop_osc();
                    self.clear();
                    self.state = State::Escape;
                    self.step(p, c);
                }
            }
            State::IgnoreString => {}
            _ if b < 0x20 => p.execute(c),
            _ if b == 0x7F => {}
            _ if b == 0xFF => self.state = State::Ground,
            State::Escape => match b {
                0x20..=0x2F => {
                    self.collect(b);
                    self.state = State::EscapeIntermediate;
                }
                b'[' => self.state = State::CsiEntry,
                b']' => self.start_osc(),
                b'P' | b'X' | b'^' | b'_' => self.state = State::IgnoreString,
                _ => {
                    self.state = State::Ground;
                    p.esc_dispatch(&[], b);
                }
            },
            State::EscapeIntermediate => match b {
                0x20..=0x2F => self.collect(b),
                _ => {
                    self.state = State::Ground;
                    if !self.overflow {
                        p.esc_dispatch(&self.intermediates[..self.n_intermediates], b);
                    }
                }
            },
            State::CsiEntry | State::CsiParam => match b {
                b'0'..=b';' => {
                    self.param_byte(b);
                    self.state = State::CsiParam;
                }
                b'<'..=b'?' if self.state == State::CsiEntry => {
                    self.private = b;
                    self.state = State::CsiParam;
                }
                b'<'..=b'?' => self.state = State::CsiIgnore,
                0x20..=0x2F => {
                    self.collect(b);
                    self.state = State::CsiIntermediate;
                }
                _ => self.csi(p, b),
            },
            State::CsiIntermediate => match b {
                0x20..=0x2F => self.collect(b),
                0x30..=0x3F => self.state = State::CsiIgnore,
                _ => self.csi(p, b),
            },
            State::CsiIgnore => {
                if b >= 0x40 {
                    self.state = State::Ground;
                }
            }
        }
    }

    fn c1(&mut self, p: &mut impl Perform, c: char) {
        let string_end = c == '\u{9c}';
        match self.state {
            State::OscString | State::OscEscape => {
                if string_end {
                    self.end_osc(p, false);
                    return;
                }
                self.drop_osc();
            }
            State::IgnoreString => {
                if string_end {
                    self.state = State::Ground;
                }
                return;
            }
            _ => {}
        }
        self.clear();
        match c {
            '\u{90}' | '\u{98}' | '\u{9e}' | '\u{9f}' => self.state = State::IgnoreString,
            '\u{9b}' => self.state = State::CsiEntry,
            '\u{9d}' => self.start_osc(),
            '\u{9c}' => self.state = State::Ground,
            _ => {
                self.state = State::Ground;
                p.execute(c);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::format;
    use alloc::string::ToString;
    use alloc::vec::Vec;

    #[derive(Default)]
    struct Log(Vec<String>);

    impl Log {
        fn text(&mut self, s: &str) {
            match self.0.last_mut() {
                Some(last) if last.starts_with("text ") => last.push_str(s),
                _ => self.0.push(format!("text {s}")),
            }
        }
    }

    impl Perform for Log {
        fn print(&mut self, c: char) {
            self.text(&c.to_string());
        }
        fn print_ascii(&mut self, run: &[u8]) {
            self.text(core::str::from_utf8(run).unwrap());
        }
        fn execute(&mut self, c: char) {
            self.0.push(format!("exec {:02x}", c as u32));
        }
        fn esc_dispatch(&mut self, i: &[u8], b: u8) {
            self.0.push(format!(
                "esc {}{}",
                core::str::from_utf8(i).unwrap(),
                b as char
            ));
        }
        fn csi_dispatch(&mut self, private: u8, params: &Params, i: &[u8], b: u8) {
            let mut s = String::from("csi ");
            if private != 0 {
                s.push(private as char);
            }
            for n in 0..params.len() {
                if n > 0 {
                    s.push(if params.is_sub(n) { ':' } else { ';' });
                }
                s += &params.get(n).to_string();
            }
            s += core::str::from_utf8(i).unwrap();
            s.push(b as char);
            self.0.push(s);
        }
        fn osc_dispatch(&mut self, data: &str, bell: bool) {
            self.0.push(format!("osc {data} {bell}"));
        }
        fn osc_limit(&self) -> usize {
            16
        }
    }

    fn run(input: &[u8]) -> Vec<String> {
        let mut log = Log::default();
        Parser::default().advance(&mut log, input);
        // Every split into two pieces and into single bytes gives the same.
        for at in 0..=input.len() {
            let mut split = Log::default();
            let mut p = Parser::default();
            p.advance(&mut split, &input[..at]);
            p.advance(&mut split, &input[at..]);
            assert_eq!(split.0, log.0, "split at {at}");
        }
        let mut single = Log::default();
        let mut p = Parser::default();
        for b in input {
            p.advance(&mut single, core::slice::from_ref(b));
        }
        assert_eq!(single.0, log.0);
        log.0
    }

    #[test]
    fn sequences() {
        assert_eq!(run(b"ab\r\n"), ["text ab", "exec 0d", "exec 0a"]);
        assert_eq!(run(b"\x1b[1;31m"), ["csi 1;31m"]);
        assert_eq!(run(b"\x1b[m"), ["csi m"]);
        assert_eq!(run(b"\x1b[;5H"), ["csi 0;5H"]);
        assert_eq!(run(b"\x1b[5;H"), ["csi 5;0H"]);
        assert_eq!(run(b"\x1b[?1049h"), ["csi ?1049h"]);
        assert_eq!(run(b"\x1b[>c"), ["csi >c"]);
        assert_eq!(run(b"\x1b[!p"), ["csi !p"]);
        assert_eq!(run(b"\x1b[?2026$p"), ["csi ?2026$p"]);
        assert_eq!(run(b"\x1b[4:3;38:2::1:2:3m"), ["csi 4:3;38:2:0:1:2:3m"]);
        assert_eq!(run(b"\x1b(0\x1b7\x1b="), ["esc (0", "esc 7", "esc ="]);
        assert_eq!(run(b"\x1b[99999999A"), ["csi 65535A"]);
    }

    #[test]
    fn controls_inside_a_sequence_act_at_once() {
        assert_eq!(run(b"\x1b[2\n;3H"), ["exec 0a", "csi 2;3H"]);
        assert_eq!(run(b"\x1b[2\x18x"), ["exec 18", "text x"]);
        assert_eq!(run(b"\x1b[2\x1b[3A"), ["csi 3A"]);
        assert_eq!(run(b"\x1b[2\x7f3A"), ["csi 23A"]);
    }

    #[test]
    fn broken_sequences_are_ignored() {
        assert_eq!(run(b"\x1b[1?hx"), ["text x"]);
        assert_eq!(run(b"\x1b[ 1qx"), ["text x"]);
        assert_eq!(run(b"\x1b[   qx"), ["text x"]);
    }

    #[test]
    fn strings() {
        assert_eq!(run(b"\x1b]0;hi\x07"), ["osc 0;hi true"]);
        assert_eq!(run(b"\x1b]0;hi\x1b\\z"), ["osc 0;hi false", "text z"]);
        assert_eq!(
            run("\x1b]0;é\u{9c}".as_bytes()),
            ["osc 0;é false".to_string()]
        );
        // An escape that is not a terminator cancels the command.
        assert_eq!(run(b"\x1b]0;hi\x1b[1m"), ["csi 1m"]);
        assert_eq!(run(b"\x1b]0;hi\x18z"), ["exec 18", "text z"]);
        // Too long for the limit of this test.
        assert_eq!(run(b"\x1b]0;0123456789abcdef\x07z"), ["text z"]);
        // DCS, APC, PM and SOS are swallowed, a bell does not end them.
        for start in *b"P_^X" {
            let input = [b"\x1b", &[start][..], b"1$r\x07m\n\x1b\\z"].concat();
            assert_eq!(run(&input), ["esc \\", "text z"]);
        }
    }

    #[test]
    fn utf8_and_c1() {
        assert_eq!(run("héllo 漢😀".as_bytes()), ["text héllo 漢😀"]);
        assert_eq!(run("\u{9b}5A\u{85}".as_bytes()), ["csi 5A", "exec 85"]);
        assert_eq!(
            run("\u{9d}2;t\u{9c}\u{90}q\u{9c}x".as_bytes()),
            ["osc 2;t false", "text x"]
        );
        assert_eq!(run(b"a\x80b"), ["text a\u{fffd}b"]);
        assert_eq!(run(b"a\xc3"), ["text a"]);
        assert_eq!(run(b"\xe2\x82x"), ["text \u{fffd}x"]);
        assert_eq!(run(b"\xc3\x1b[m"), ["text \u{fffd}", "csi m"]);
        // Overlong forms and surrogates are not characters.
        assert_eq!(run(b"\xc0\xaf"), ["text \u{fffd}\u{fffd}"]);
        assert_eq!(run(b"\xed\xa0\x80"), ["text \u{fffd}\u{fffd}\u{fffd}"]);
    }

    #[test]
    fn c1_cancels_osc_and_osc_escape() {
        assert_eq!(run("\x1b]0;hi\u{9b}1m".as_bytes()), ["csi 1m"]);
        assert_eq!(run("\x1b]0;hi\x1b\u{9b}2m".as_bytes()), ["csi 2m"]);
        assert_eq!(run("\x1b]0;hi\u{85}x".as_bytes()), ["exec 85", "text x"]);
    }
}
