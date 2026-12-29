//! Integration tests for EditBuffer, including UTF-8, navigation, undo/redo, and 20 MB files.

use fe_ui::{CursorPos, EditBuffer, Selection};
use std::time::Instant;

#[test]
fn utf8_multibyte_editing_and_boundary_clamping() {
    let mut buf = EditBuffer::from_text(
        "caf\u{00e9} \u{043f}\u{0440}\u{0438}\u{0432}\u{0435}\u{0442} \u{4e16}\u{754c}",
    );
    assert!(!buf.is_empty());
    // Clamping mid-codepoint snaps downward safely.
    let mid = buf.clamp_boundary(4); // inside '\u{00e9}' (bytes 3..5)
    assert_eq!(mid, 3);
    buf.set_cursor(mid, false);
    assert!(buf.delete_forward());
    assert!(buf.as_str().starts_with("caf "));
    assert!(buf.undo());
    assert!(buf.as_str().starts_with("caf\u{00e9} "));

    // Move left across multi-byte CJK chars.
    buf.set_cursor(buf.len_bytes(), false);
    buf.move_left(true);
    assert_eq!(buf.selected_text(), "\u{754c}");
    buf.move_left(true);
    assert_eq!(buf.selected_text(), "\u{4e16}\u{754c}");
    assert_eq!(buf.cut_selected(), "\u{4e16}\u{754c}");
    assert!(!buf.as_str().contains('\u{4e16}'));
    assert!(buf.undo());
    assert!(buf.as_str().ends_with("\u{4e16}\u{754c}"));
}

#[test]
fn line_navigation_sticky_column_and_double_triple_click_selection() {
    let mut buf = EditBuffer::from_text("first long line\nhi\nthird longer line");
    assert_eq!(buf.line_count(), 3);
    assert_eq!(buf.line(0), Some("first long line"));
    assert_eq!(buf.line(1), Some("hi"));
    assert_eq!(buf.line(2), Some("third longer line"));
    assert_eq!(buf.line(3), None);

    // Sticky column across short middle line.
    let col10 = buf.line_to_byte(0, 10);
    buf.set_cursor(col10, false);
    assert_eq!(
        buf.cursor_pos(),
        CursorPos {
            line: 0,
            column: 10
        }
    );
    buf.move_down(false);
    assert_eq!(buf.cursor_pos(), CursorPos { line: 1, column: 2 });
    buf.move_down(false);
    assert_eq!(
        buf.cursor_pos(),
        CursorPos {
            line: 2,
            column: 10
        }
    );
    buf.move_up(false);
    assert_eq!(buf.cursor_pos(), CursorPos { line: 1, column: 2 });
    buf.move_up(false);
    assert_eq!(
        buf.cursor_pos(),
        CursorPos {
            line: 0,
            column: 10
        }
    );

    // Double-click word selection.
    buf.select_word_at(7); // inside "long"
    assert_eq!(buf.selected_text(), "long");
    assert_eq!(
        buf.selection(),
        Selection {
            anchor: 6,
            cursor: 10
        }
    );

    // Triple-click line selection.
    buf.select_line_at(22); // inside line 2
    assert_eq!(buf.selected_text(), "third longer line");

    // Word delete forward and backward with undo/redo.
    buf.set_cursor(6, false);
    assert!(buf.delete_word_forward());
    assert_eq!(buf.line(0), Some("first  line"));
    assert!(buf.undo());
    assert_eq!(buf.line(0), Some("first long line"));
    buf.set_cursor(10, false);
    assert!(buf.delete_word_backward());
    assert_eq!(buf.line(0), Some("first  line"));
    assert!(buf.undo());
    assert_eq!(buf.line(0), Some("first long line"));
    assert!(buf.redo());
    assert_eq!(buf.line(0), Some("first  line"));
}

#[test]
fn large_20_mb_document_edits_navigation_and_undo_are_fast() {
    // Build a 20 MiB multi-line document (~320,000 lines of 64 bytes each).
    let line_template = "0123456789abcdef ferrite-os text buffer line payload 0123456789\n";
    assert_eq!(line_template.len(), 64);
    let target_lines = (20 * 1024 * 1024) / line_template.len();
    let mut big = String::with_capacity(target_lines * line_template.len());
    for _ in 0..target_lines {
        big.push_str(line_template);
    }
    assert_eq!(big.len(), 20 * 1024 * 1024);

    let mut buf = EditBuffer::from_text(&big);
    assert_eq!(buf.len_bytes(), 20 * 1024 * 1024);
    assert_eq!(buf.line_count(), target_lines + 1);
    assert!(buf.chunk_count() > 1000);

    // Measure 200 random edits near start, middle, and end of the 20 MB file.
    let mid = 10 * 1024 * 1024;
    let t0 = Instant::now();
    for i in 0..100 {
        buf.set_cursor(mid + i, false);
        assert!(buf.insert("X"));
    }
    buf.set_cursor(0, false);
    assert!(buf.insert("HEADER\n"));
    buf.set_cursor(buf.len_bytes(), false);
    assert!(buf.insert("FOOTER"));

    // Verify line lookups without flattening the 20 MB buffer.
    assert_eq!(buf.line(0), Some("HEADER"));
    assert_eq!(buf.line(target_lines + 1), Some("FOOTER"));
    assert_eq!(buf.line_count(), target_lines + 2);

    // Undo tail and header edits and verify line counts and bounds.
    assert!(buf.undo());
    assert!(buf.undo());
    assert_eq!(buf.line_count(), target_lines + 1);
    assert_eq!(buf.len_bytes(), 20 * 1024 * 1024 + 100);

    // Multi-chunk delete spanning ~16 KiB across chunk boundaries.
    let start_del = mid - 4096;
    let end_del = mid + 12288;
    assert!(buf.replace_range(start_del..end_del, "REPLACED"));
    assert_eq!(buf.slice_to_string(start_del..start_del + 8), "REPLACED");
    assert!(buf.undo());
    assert_eq!(buf.len_bytes(), 20 * 1024 * 1024 + 100);

    let elapsed = t0.elapsed();
    // 100+ edits + line lookups + multi-chunk replace + undo on a 20 MB buffer should stay well under 1 s.
    assert!(
        elapsed.as_millis() < 1000,
        "20 MB edit workload took too long: {elapsed:?}"
    );
}
