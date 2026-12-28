//! Looking at the line that is being typed: what the last character is and how
//! many columns its echo takes.

use fe_util::text::width::char_width;

/// Length of the UTF-8 sequence that a byte starts, 1 for anything else.
pub(crate) fn sequence_len(byte: u8) -> usize {
    match byte {
        0xC2..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF4 => 4,
        _ => 1,
    }
}

pub(crate) fn is_continuation(byte: u8) -> bool {
    byte & 0xC0 == 0x80
}

/// Control characters that are echoed as `^X` when `ECHOCTL` is set.
pub(crate) fn is_caret(byte: u8) -> bool {
    (byte < 0x20 && byte != b'\t') || byte == 0x7F
}

/// Where the last character of a line starts, and the character. A sequence
/// that is incomplete or broken counts as U+FFFD, which is what a screen shows.
/// `None` for an empty line.
fn last_char(line: &[u8]) -> Option<(usize, char)> {
    let end = line.len();
    let last = end.checked_sub(1)?;
    let mut start = last;
    while start > 0 && end - start < 4 && is_continuation(line[start]) {
        start -= 1;
    }
    if sequence_len(line[start]) < end - start {
        // More continuation bytes than the first byte announced.
        start = last;
    }
    let c = core::str::from_utf8(&line[start..])
        .ok()
        .and_then(|s| s.chars().next())
        .unwrap_or(char::REPLACEMENT_CHARACTER);
    Some((start, c))
}

/// Marks that are drawn on top of the character before them.
fn is_combining(c: char) -> bool {
    !c.is_control() && char_width(c) == 0
}

/// The last character as a person sees it: a character together with the marks
/// on it. Returns where it starts and the base character.
pub(crate) fn last_cluster(line: &[u8]) -> Option<(usize, char)> {
    let (mut start, mut base) = last_char(line)?;
    while is_combining(base) {
        match last_char(&line[..start]) {
            Some((s, c)) => (start, base) = (s, c),
            None => break,
        }
    }
    Some((start, base))
}

/// Columns that the echo of a character took. Tabs depend on their position and
/// are not handled here.
pub(crate) fn echo_width(c: char, echoctl: bool) -> usize {
    match u8::try_from(c) {
        Ok(b) if is_caret(b) => {
            if echoctl {
                2
            } else {
                0
            }
        }
        _ => char_width(c),
    }
}

/// Columns that the tab after `before` took, when the line started in column
/// `start`. Only the text back to the tab before it matters.
pub(crate) fn tab_width(before: &[u8], start: usize, echoctl: bool) -> usize {
    let from = before.iter().rposition(|&b| b == b'\t');
    let text = &before[from.map_or(0, |i| i + 1)..];
    let mut column = if from.is_some() { 0 } else { start % 8 };
    let mut rest = text;
    while let Some((at, c)) = last_char(rest) {
        column += echo_width(c, echoctl);
        rest = &rest[..at];
    }
    8 - column % 8
}

/// Whether word erase treats a character as part of a word.
pub(crate) fn is_word(c: char) -> bool {
    c == '_' || c.is_alphanumeric()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_character_of_good_and_bad_text() {
        assert_eq!(last_char(b""), None);
        assert_eq!(last_char(b"ab"), Some((1, 'b')));
        assert_eq!(last_char("aé".as_bytes()), Some((1, 'é')));
        assert_eq!(last_char("a😀".as_bytes()), Some((1, '😀')));
        let bad = char::REPLACEMENT_CHARACTER;
        // Incomplete at the end: one unit.
        assert_eq!(last_char(b"a\xe6\xbc"), Some((1, bad)));
        // A stray continuation byte: only that byte.
        assert_eq!(last_char(b"a\x80"), Some((1, bad)));
        assert_eq!(last_char(b"\xc3\xa9\xa9"), Some((2, bad)));
        assert_eq!(last_char(b"\x80\x80\x80\x80\x80"), Some((4, bad)));
        assert_eq!(last_char(b"\xff"), Some((0, bad)));
    }

    #[test]
    fn marks_belong_to_the_character_below_them() {
        assert_eq!(last_cluster("xe\u{301}\u{302}".as_bytes()), Some((1, 'e')));
        assert_eq!(last_cluster("\u{301}".as_bytes()), Some((0, '\u{301}')));
        assert_eq!(last_cluster("a\t\u{301}".as_bytes()), Some((1, '\t')));
    }

    #[test]
    fn tab_widths() {
        assert_eq!(tab_width(b"", 0, true), 8);
        assert_eq!(tab_width(b"a", 0, true), 7);
        assert_eq!(tab_width(b"a", 2, true), 5);
        assert_eq!(tab_width(b"abc\tde", 5, true), 6);
        assert_eq!(tab_width(b"\x01", 0, true), 6);
        assert_eq!(tab_width(b"\x01", 0, false), 8);
        assert_eq!(tab_width("漢字".as_bytes(), 0, true), 4);
        assert_eq!(tab_width(b"12345678", 0, true), 8);
    }
}
