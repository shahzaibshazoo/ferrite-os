//! The bytes on their way from the terminal to the screen, and the column the
//! cursor is in after them. The column is needed to erase a tab.

use crate::{ECHO_RESERVE, OUTPUT_MAX};
use alloc::collections::{TryReserveError, VecDeque};
use fe_util::text::width::char_width;

/// Where the column tracker is inside an escape sequence. Sequences such as
/// colours take no room on the screen and must not be counted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Escape {
    #[default]
    None,
    /// After ESC and any intermediate bytes.
    Start,
    /// Inside `ESC [`.
    Control,
    /// Inside a string such as a window title.
    Text,
    /// ESC inside a string, which may end it.
    TextEnd,
}

#[derive(Debug, Default)]
struct Column {
    value: usize,
    /// UTF-8 sequence collected so far.
    bytes: [u8; 4],
    have: usize,
    need: usize,
    escape: Escape,
}

impl Column {
    fn see(&mut self, byte: u8) {
        if self.need > 0 {
            if byte & 0xC0 == 0x80 {
                self.bytes[self.have] = byte;
                self.have += 1;
                if self.have == self.need {
                    let width = core::str::from_utf8(&self.bytes[..self.need])
                        .ok()
                        .and_then(|s| s.chars().next())
                        .map_or(1, char_width);
                    self.need = 0;
                    self.printable(width);
                }
                return;
            }
            // A broken sequence shows as one replacement character.
            self.need = 0;
            self.printable(1);
        }
        match self.escape {
            Escape::Text => {
                match byte {
                    0x07 | 0x18 | 0x1A => self.escape = Escape::None,
                    0x1B => self.escape = Escape::TextEnd,
                    _ => {}
                }
                return;
            }
            Escape::TextEnd => {
                self.escape = match byte {
                    b'\\' | 0x18 | 0x1A => Escape::None,
                    0x1B => Escape::TextEnd,
                    b'[' => Escape::Control,
                    _ => Escape::Text,
                };
                return;
            }
            _ => {}
        }
        match byte {
            b'\r' => self.value = 0,
            b'\t' => self.value = (self.value / 8).saturating_add(1).saturating_mul(8),
            0x08 => self.value = self.value.saturating_sub(1),
            0x1B => self.escape = Escape::Start,
            0x18 | 0x1A => self.escape = Escape::None,
            0x00..=0x1F | 0x7F => {}
            0x20..=0x7E => self.printable(1),
            _ => {
                let need = match byte {
                    0xC2..=0xDF => 2,
                    0xE0..=0xEF => 3,
                    0xF0..=0xF4 => 4,
                    _ => 0,
                };
                if need == 0 {
                    self.printable(1);
                } else {
                    self.bytes[0] = byte;
                    self.have = 1;
                    self.need = need;
                }
            }
        }
    }

    /// A character that would be shown, unless it belongs to an escape sequence.
    fn printable(&mut self, width: usize) {
        match self.escape {
            Escape::None => self.value = self.value.saturating_add(width),
            // Only ASCII continues an escape sequence, so this one is broken off.
            Escape::Start | Escape::Control => self.escape = Escape::None,
            _ => {}
        }
    }

    /// An ASCII byte while an escape sequence is open. True if it was part of it.
    fn in_escape(&mut self, byte: u8) -> bool {
        match (self.escape, byte) {
            (Escape::Start, b'[') => self.escape = Escape::Control,
            (Escape::Start, b']' | b'P' | b'X' | b'^' | b'_') => self.escape = Escape::Text,
            (Escape::Start, 0x20..=0x2F) => {}
            (Escape::Start, 0x30..=0x7E) => self.escape = Escape::None,
            (Escape::Control, 0x20..=0x3F) => {}
            (Escape::Control, 0x40..=0x7E) => self.escape = Escape::None,
            _ => return false,
        }
        true
    }
}

/// Queue of processed output, bounded by [`OUTPUT_MAX`] plus [`ECHO_RESERVE`].
#[derive(Debug)]
pub(crate) struct Output {
    queue: VecDeque<u8>,
    column: Column,
}

impl Output {
    pub(crate) fn new() -> Result<Output, TryReserveError> {
        let mut queue = VecDeque::new();
        queue.try_reserve_exact(OUTPUT_MAX + ECHO_RESERVE)?;
        Ok(Output {
            queue,
            column: Column::default(),
        })
    }

    pub(crate) fn len(&self) -> usize {
        self.queue.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    pub(crate) fn column(&self) -> usize {
        self.column.value
    }

    /// Whether a program can write at least one more byte of any kind.
    pub(crate) fn writable(&self) -> bool {
        self.queue.len() + 2 <= OUTPUT_MAX
    }

    /// Appends one byte of a program. False when there is no room.
    pub(crate) fn write(&mut self, byte: u8, onlcr: bool) -> bool {
        self.push(byte, onlcr, OUTPUT_MAX)
    }

    /// Appends echo, all of it or nothing.
    pub(crate) fn echo(&mut self, bytes: &[u8], onlcr: bool) -> bool {
        let extra = if onlcr {
            bytes.iter().filter(|&&b| b == b'\n').count()
        } else {
            0
        };
        if self.queue.len() + bytes.len() + extra > OUTPUT_MAX + ECHO_RESERVE {
            return false;
        }
        for &b in bytes {
            self.push(b, onlcr, OUTPUT_MAX + ECHO_RESERVE);
        }
        true
    }

    fn push(&mut self, byte: u8, onlcr: bool, limit: usize) -> bool {
        let crlf = onlcr && byte == b'\n';
        if self.queue.len() + 1 + usize::from(crlf) > limit {
            return false;
        }
        if crlf {
            self.queue.push_back(b'\r');
            self.track(b'\r');
        }
        self.queue.push_back(byte);
        self.track(byte);
        true
    }

    fn track(&mut self, byte: u8) {
        if self.column.need == 0 && self.column.in_escape(byte) {
            return;
        }
        self.column.see(byte);
    }

    /// Moves the oldest bytes into `buf` and returns how many.
    pub(crate) fn take(&mut self, buf: &mut [u8]) -> usize {
        let n = buf.len().min(self.queue.len());
        for (to, from) in buf.iter_mut().zip(self.queue.drain(..n)) {
            *to = from;
        }
        n
    }

    pub(crate) fn clear(&mut self) {
        self.queue.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn column(bytes: &[u8]) -> usize {
        let mut out = Output::new().unwrap();
        for &b in bytes {
            assert!(out.write(b, true));
        }
        out.column()
    }

    #[test]
    fn columns() {
        assert_eq!(column(b""), 0);
        assert_eq!(column(b"ab"), 2);
        assert_eq!(column(b"ab\r"), 0);
        assert_eq!(column(b"ab\nc"), 1);
        assert_eq!(column(b"a\t"), 8);
        assert_eq!(column(b"12345678\t"), 16);
        assert_eq!(column(b"ab\x08"), 1);
        assert_eq!(column(b"\x08\x08"), 0);
        assert_eq!(column(b"a\x07\x00b"), 2);
        assert_eq!(column("é漢e\u{301}".as_bytes()), 4);
    }

    #[test]
    fn colours_and_titles_take_no_room() {
        assert_eq!(column(b"\x1b[1;32muser\x1b[0m$ "), 6);
        assert_eq!(column(b"\x1b]0;a title\x07$ "), 2);
        assert_eq!(column(b"\x1b]0;a title\x1b\\$ "), 2);
        assert_eq!(column(b"\x1b(B\x1b7ab"), 2);
        assert_eq!(column("\x1b]0;é漢\x07x".as_bytes()), 1);
    }

    #[test]
    fn broken_text_is_counted_and_never_panics() {
        assert_eq!(column(b"\xff"), 1);
        assert_eq!(column(b"\x80\x80"), 2);
        assert_eq!(column(b"\xc3a"), 2);
        assert_eq!(column(b"\xe6\r"), 0);
        assert_eq!(column(b"\x1b\xc3\xa9a"), 1);
    }

    #[test]
    fn newline_needs_room_for_two_bytes() {
        let mut out = Output::new().unwrap();
        for _ in 0..OUTPUT_MAX - 1 {
            assert!(out.write(b'x', true));
        }
        assert!(!out.writable());
        assert!(!out.write(b'\n', true));
        assert!(out.write(b'y', true));
        assert!(!out.write(b'z', false));
        assert!(out.echo(&[b'e'; ECHO_RESERVE - 1], true));
        assert!(!out.echo(b"\n", true));
        assert!(out.echo(b"\n", false));
        assert_eq!(out.len(), OUTPUT_MAX + ECHO_RESERVE);
    }

    #[test]
    fn escape_edge_cases_do_not_get_stuck() {
        // Double ESC before backslash still terminates an OSC string.
        assert_eq!(column(b"\x1b]0;title\x1b\x1b\\ab"), 2);
        // ESC [ inside an OSC string aborts the string into a CSI sequence.
        assert_eq!(column(b"\x1b]0;title\x1b[1mab"), 2);
        // Non-ASCII inside a CSI sequence aborts it cleanly.
        assert_eq!(column(b"\x1b[1\xc3\xa9ab"), 2);
    }
}
