//! Columns that text takes on a terminal or in a fixed width font.
//!
//! Each character counts for itself: combining marks take no column, East Asian
//! wide characters and most emoji take two. Emoji joined into one picture are
//! counted as their parts, which is also what most terminals do.

use super::width_table::{WIDE, ZERO};

fn in_table(table: &[(u32, u32)], c: u32) -> bool {
    table
        .binary_search_by(|&(first, last)| {
            if last < c {
                core::cmp::Ordering::Less
            } else if first > c {
                core::cmp::Ordering::Greater
            } else {
                core::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

/// 0, 1 or 2 columns. Control characters take none, so tabs have to be expanded
/// first.
pub fn char_width(c: char) -> usize {
    let code = u32::from(c);
    if c.is_control() {
        0
    } else if code < 0x300 {
        1
    } else if in_table(ZERO, code) {
        0
    } else if in_table(WIDE, code) {
        2
    } else {
        1
    }
}

/// Columns of a whole string.
pub fn str_width(s: &str) -> usize {
    s.chars().map(char_width).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widths() {
        assert_eq!(str_width("hello"), 5);
        assert_eq!(str_width("é"), 1);
        assert_eq!(str_width("e\u{301}"), 1);
        assert_eq!(str_width("漢字"), 4);
        assert_eq!(str_width("한글"), 4);
        assert_eq!(str_width("\u{1100}\u{1161}\u{11A8}"), 2);
        assert_eq!(str_width("ＡＢ"), 4);
        assert_eq!(str_width("😀"), 2);
        assert_eq!(str_width("a\u{200b}b"), 2);
        assert_eq!(str_width("\u{ad}"), 1);
        assert_eq!(str_width("\t\n\u{7f}\u{9b}"), 0);
        assert_eq!(str_width("اُردُو"), 4);
        assert_eq!(char_width('\u{20000}'), 2);
        assert_eq!(char_width('\u{10ffff}'), 1);
    }

    #[test]
    fn tables_are_sorted_and_apart() {
        for table in [ZERO, WIDE] {
            for pair in table.windows(2) {
                assert!(pair[0].1 < pair[1].0);
            }
            assert!(table.iter().all(|&(a, b)| a <= b));
        }
    }
}
