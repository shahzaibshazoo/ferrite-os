//! Breaking, padding and cutting text by display width.

use alloc::string::String;
use alloc::vec::Vec;

use super::width::{char_width, str_width};

/// Breaks text into lines of at most `width` columns.
///
/// Line breaks in the text are kept, as is the indentation of each of its
/// lines. Lines break at spaces and between wide characters, and a word that
/// does not fit on a line of its own is cut. There is always at least one line.
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        wrap_line(paragraph.trim_end(), width, &mut lines);
    }
    lines
}

fn wrap_line(paragraph: &str, width: usize, lines: &mut Vec<String>) {
    let mut line = String::new();
    let mut used = 0;
    let mut rest = paragraph;
    let mut first = true;
    loop {
        let trimmed = rest.trim_start_matches([' ', '\t', '\r']);
        let spaces = rest.len() - trimmed.len();
        if trimmed.is_empty() {
            break;
        }
        // One word: up to a space, or a single wide character.
        let mut end = 0;
        for (i, c) in trimmed.char_indices() {
            if matches!(c, ' ' | '\t' | '\r') {
                break;
            }
            let w = char_width(c);
            if w == 2 && end > 0 {
                break;
            }
            end = i + c.len_utf8();
            if w == 2 {
                // Keep marks that belong to the character.
                end += trimmed[end..]
                    .chars()
                    .take_while(|&n| char_width(n) == 0 && !n.is_control())
                    .map(char::len_utf8)
                    .sum::<usize>();
                break;
            }
        }
        let word = &trimmed[..end];
        rest = &trimmed[end..];
        let word_width = str_width(word);

        // Indentation is kept when the word still fits behind it, spaces at a
        // break are dropped.
        let gap = if used > 0 {
            if used + spaces + word_width > width {
                lines.push(core::mem::take(&mut line));
                used = 0;
                0
            } else {
                spaces
            }
        } else if first && spaces + word_width <= width {
            spaces
        } else {
            0
        };
        first = false;
        for _ in 0..gap {
            line.push(' ');
        }
        used += gap;
        if used + word_width <= width {
            line.push_str(word);
            used += word_width;
            continue;
        }
        for c in word.chars() {
            let w = char_width(c);
            if used > 0 && used + w > width {
                lines.push(core::mem::take(&mut line));
                used = 0;
            }
            line.push(c);
            used += w;
        }
    }
    lines.push(line);
}

/// Adds spaces on the right up to `width` columns.
pub fn pad_end(text: &str, width: usize) -> String {
    let mut out = String::from(text);
    out.extend(core::iter::repeat_n(
        ' ',
        width.saturating_sub(str_width(text)),
    ));
    out
}

/// Adds spaces on the left up to `width` columns.
pub fn pad_start(text: &str, width: usize) -> String {
    let mut out: String =
        core::iter::repeat_n(' ', width.saturating_sub(str_width(text))).collect();
    out.push_str(text);
    out
}

/// Adds spaces on both sides up to `width` columns.
pub fn center(text: &str, width: usize) -> String {
    let spare = width.saturating_sub(str_width(text));
    let mut out: String = core::iter::repeat_n(' ', spare / 2).collect();
    out.push_str(text);
    out.extend(core::iter::repeat_n(' ', spare - spare / 2));
    out
}

/// The longest start of the text that fits in `width` columns.
pub fn clip(text: &str, width: usize) -> &str {
    let mut used = 0;
    for (i, c) in text.char_indices() {
        used += char_width(c);
        if used > width {
            return &text[..i];
        }
    }
    text
}

/// Cuts text to `width` columns, ending in `…` when something is missing.
pub fn truncate(text: &str, width: usize) -> String {
    if str_width(text) <= width {
        return String::from(text);
    }
    if width == 0 {
        return String::new();
    }
    let mut out = String::from(clip(text, width - 1));
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn breaks_at_spaces() {
        assert_eq!(
            wrap("the quick brown fox jumps", 10),
            ["the quick", "brown fox", "jumps"]
        );
        assert_eq!(wrap("a  b", 10), ["a  b"]);
        assert_eq!(wrap("aaaa    bbbb", 5), ["aaaa", "bbbb"]);
        assert_eq!(wrap("", 10), [""]);
        assert_eq!(wrap("   ", 10), [""]);
        assert_eq!(wrap("one\n\ntwo\n", 10), ["one", "", "two", ""]);
        assert_eq!(
            wrap("  indented text here", 12),
            ["  indented", "text here"]
        );
    }

    #[test]
    fn cuts_long_words() {
        assert_eq!(wrap("abcdefghij", 4), ["abcd", "efgh", "ij"]);
        assert_eq!(wrap("ab cdefghij k", 4), ["ab", "cdef", "ghij", "k"]);
        assert_eq!(wrap("   abcdef", 4), ["abcd", "ef"]);
        assert_eq!(wrap("xy", 0), ["x", "y"]);
    }

    #[test]
    fn wide_text() {
        assert_eq!(wrap("漢字漢字漢", 4), ["漢字", "漢字", "漢"]);
        assert_eq!(wrap("ab漢字", 5), ["ab漢", "字"]);
        assert_eq!(wrap("漢", 1), ["漢"]);
    }

    #[test]
    fn no_line_is_too_wide() {
        let text = "  Some words, a-very-long-unbroken-token and 漢字 mixed in.\n\tTabbed line";
        for width in 2..40 {
            for line in wrap(text, width) {
                assert!(str_width(&line) <= width, "{width}: {line:?}");
            }
        }
    }

    #[test]
    fn padding_and_cutting() {
        assert_eq!(pad_end("漢", 4), "漢  ");
        assert_eq!(pad_start("ab", 4), "  ab");
        assert_eq!(pad_end("abcdef", 4), "abcdef");
        assert_eq!(center("ab", 5), " ab  ");
        assert_eq!(clip("漢字", 3), "漢");
        assert_eq!(clip("e\u{301}x", 1), "e\u{301}");
        assert_eq!(truncate("hello", 5), "hello");
        assert_eq!(truncate("hello", 4), "hel…");
        assert_eq!(truncate("漢字漢字", 4), "漢…");
        assert_eq!(truncate("hello", 0), "");
    }
}
