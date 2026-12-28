//! Column width of characters.

use crate::width_table::{WIDE, ZERO};

/// Number of columns a character takes on the screen: 0, 1 or 2.
///
/// Zero means a combining mark or format character that is drawn on top of the
/// character before it. Control characters are not printable and also give 0.
pub fn char_width(c: char) -> usize {
    let cp = c as u32;
    // Latin text is the common case and needs no search.
    if cp < 0x300 {
        return if cp < 0x20 || (0x7F..0xA0).contains(&cp) {
            0
        } else {
            1
        };
    }
    if contains(ZERO, cp) {
        0
    } else if contains(WIDE, cp) {
        2
    } else {
        1
    }
}

fn contains(table: &[(u32, u32)], cp: u32) -> bool {
    let i = table.partition_point(|&(_, end)| end < cp);
    table.get(i).is_some_and(|&(start, _)| start <= cp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widths() {
        for (c, w) in [
            ('a', 1),
            (' ', 1),
            ('\u{7f}', 0),
            ('\u{ad}', 1),
            ('é', 1),
            ('\u{301}', 0),
            ('\u{200d}', 0),
            ('\u{fe0f}', 0),
            ('\u{1160}', 0),
            ('\u{1100}', 2),
            ('漢', 2),
            ('한', 2),
            ('ア', 2),
            ('\u{ff21}', 2),
            ('\u{3000}', 2),
            ('😀', 2),
            ('\u{20000}', 2),
            ('─', 1),
            ('\u{fffd}', 1),
            ('\u{10ffff}', 1),
        ] {
            assert_eq!(char_width(c), w, "U+{:04X}", c as u32);
        }
    }

    #[test]
    fn tables_are_sorted_and_separate() {
        for table in [ZERO, WIDE] {
            for pair in table.windows(2) {
                assert!(pair[0].1 < pair[1].0);
            }
            assert!(table.iter().all(|&(a, b)| a <= b));
        }
        for &(a, b) in ZERO {
            for cp in a..=b {
                assert!(!contains(WIDE, cp), "U+{cp:04X} is in both tables");
            }
        }
    }
}
