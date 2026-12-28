//! Reusable UTF-8 text editing buffer with cursor, selection, and undo history.
//!
//! Applications such as the text editor and input widgets share [`EditBuffer`].
//! Track 18 may replace the internal backing store with a gap buffer or rope
//! while preserving this public interface.

use alloc::string::String;
use alloc::vec::Vec;
use core::ops::Range;

/// Byte-offset selection inside an [`EditBuffer`].
///
/// Both `anchor` and `cursor` are guaranteed to lie on valid UTF-8 character
/// boundaries within the buffer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    /// Fixed end where the selection began.
    pub anchor: usize,
    /// Active caret position.
    pub cursor: usize,
}

impl Selection {
    /// A collapsed caret with no selected text.
    pub const fn collapsed(pos: usize) -> Selection {
        Selection {
            anchor: pos,
            cursor: pos,
        }
    }

    /// True when no characters are selected.
    pub const fn is_empty(self) -> bool {
        self.anchor == self.cursor
    }

    /// Start byte offset of the selection.
    pub fn start(self) -> usize {
        self.anchor.min(self.cursor)
    }

    /// End byte offset of the selection.
    pub fn end(self) -> usize {
        self.anchor.max(self.cursor)
    }

    /// Ordered byte range covering the selected text.
    pub fn range(self) -> Range<usize> {
        self.start()..self.end()
    }
}

/// Zero-based line and character column of a caret position.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CursorPos {
    /// Zero-based line index.
    pub line: usize,
    /// Zero-based character offset from the start of the line.
    pub column: usize,
}

#[derive(Clone, Debug)]
struct EditRecord {
    range: Range<usize>,
    removed: String,
    inserted_len: usize,
    before: Selection,
    after: Selection,
}

/// Editable UTF-8 text buffer with caret navigation, selection, and undo/redo.
#[derive(Clone, Debug, Default)]
pub struct EditBuffer {
    text: String,
    selection: Selection,
    undo_stack: Vec<EditRecord>,
    redo_stack: Vec<EditRecord>,
    max_undo: usize,
}

const DEFAULT_MAX_UNDO: usize = 256;

impl EditBuffer {
    /// Creates an empty edit buffer.
    pub fn new() -> EditBuffer {
        EditBuffer {
            text: String::new(),
            selection: Selection::collapsed(0),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            max_undo: DEFAULT_MAX_UNDO,
        }
    }

    /// Creates a buffer initialized with `initial`, with the caret at the end.
    pub fn from_text(initial: &str) -> EditBuffer {
        let len = initial.len();
        EditBuffer {
            text: String::from(initial),
            selection: Selection::collapsed(len),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            max_undo: DEFAULT_MAX_UNDO,
        }
    }

    /// Returns the full buffer contents as a string slice.
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Returns the length in UTF-8 bytes.
    pub fn len_bytes(&self) -> usize {
        self.text.len()
    }

    /// Returns true when the buffer contains no text.
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Returns the number of lines (at least 1 even when empty).
    pub fn line_count(&self) -> usize {
        self.text.as_bytes().iter().filter(|&&b| b == b'\n').count() + 1
    }

    /// Returns the slice for a zero-based line without its trailing newline.
    pub fn line(&self, index: usize) -> Option<&str> {
        self.text.split('\n').nth(index)
    }

    /// Returns the current selection and caret byte offsets.
    pub fn selection(&self) -> Selection {
        self.selection
    }

    /// Returns the active caret byte offset.
    pub fn cursor(&self) -> usize {
        self.selection.cursor
    }

    /// Computes the zero-based line and column of the caret.
    pub fn cursor_pos(&self) -> CursorPos {
        let prefix = &self.text[..self.selection.cursor];
        let line = prefix.as_bytes().iter().filter(|&&b| b == b'\n').count();
        let line_start = prefix.rfind('\n').map_or(0, |i| i + 1);
        let column = prefix[line_start..].chars().count();
        CursorPos { line, column }
    }

    /// Returns the currently selected slice, or an empty slice if collapsed.
    pub fn selected_text(&self) -> &str {
        &self.text[self.selection.range()]
    }

    /// Replaces the entire buffer contents and resets the undo history.
    pub fn set_text(&mut self, value: &str) {
        self.text.clear();
        self.text.push_str(value);
        self.selection = Selection::collapsed(self.text.len());
        self.undo_stack.clear();
        self.redo_stack.clear();
    }

    /// Clears the buffer contents and resets the selection and undo history.
    pub fn clear(&mut self) {
        self.set_text("");
    }

    /// Snaps an arbitrary byte index downward to a valid UTF-8 boundary within bounds.
    pub fn clamp_boundary(&self, byte_offset: usize) -> usize {
        let mut idx = byte_offset.min(self.text.len());
        while idx > 0 && !self.text.is_char_boundary(idx) {
            idx -= 1;
        }
        idx
    }

    /// Moves the caret to `byte_offset`, optionally extending the selection.
    pub fn set_cursor(&mut self, byte_offset: usize, extend_selection: bool) {
        let pos = self.clamp_boundary(byte_offset);
        if extend_selection {
            self.selection.cursor = pos;
        } else {
            self.selection = Selection::collapsed(pos);
        }
    }

    /// Selects the entire buffer.
    pub fn select_all(&mut self) {
        self.selection = Selection {
            anchor: 0,
            cursor: self.text.len(),
        };
    }

    /// Inserts `insert_text` at the caret, replacing any active selection.
    pub fn insert(&mut self, insert_text: &str) -> bool {
        if insert_text.is_empty() && self.selection.is_empty() {
            return false;
        }
        let range = self.selection.range();
        let before = self.selection;
        let removed = String::from(&self.text[range.clone()]);
        self.text.replace_range(range.clone(), insert_text);
        let new_cursor = range.start + insert_text.len();
        let after = Selection::collapsed(new_cursor);
        self.selection = after;
        self.push_undo(EditRecord {
            range: range.start..range.start + removed.len(),
            removed,
            inserted_len: insert_text.len(),
            before,
            after,
        });
        true
    }

    /// Deletes the active selection or the character immediately before the caret.
    pub fn delete_backward(&mut self) -> bool {
        if !self.selection.is_empty() {
            return self.insert("");
        }
        let prev = self.prev_char_boundary(self.selection.cursor);
        if prev == self.selection.cursor {
            return false;
        }
        let before = self.selection;
        let range = prev..self.selection.cursor;
        let removed = String::from(&self.text[range.clone()]);
        self.text.replace_range(range.clone(), "");
        let after = Selection::collapsed(prev);
        self.selection = after;
        self.push_undo(EditRecord {
            range,
            removed,
            inserted_len: 0,
            before,
            after,
        });
        true
    }

    /// Deletes the active selection or the character immediately after the caret.
    pub fn delete_forward(&mut self) -> bool {
        if !self.selection.is_empty() {
            return self.insert("");
        }
        let next = self.next_char_boundary(self.selection.cursor);
        if next == self.selection.cursor {
            return false;
        }
        let before = self.selection;
        let range = self.selection.cursor..next;
        let removed = String::from(&self.text[range.clone()]);
        self.text.replace_range(range.clone(), "");
        let after = Selection::collapsed(self.selection.cursor);
        self.selection = after;
        self.push_undo(EditRecord {
            range,
            removed,
            inserted_len: 0,
            before,
            after,
        });
        true
    }

    /// Moves the caret one Unicode scalar value to the left.
    pub fn move_left(&mut self, extend: bool) {
        let target = if !extend && !self.selection.is_empty() {
            self.selection.start()
        } else {
            self.prev_char_boundary(self.selection.cursor)
        };
        self.set_cursor(target, extend);
    }

    /// Moves the caret one Unicode scalar value to the right.
    pub fn move_right(&mut self, extend: bool) {
        let target = if !extend && !self.selection.is_empty() {
            self.selection.end()
        } else {
            self.next_char_boundary(self.selection.cursor)
        };
        self.set_cursor(target, extend);
    }

    /// Moves the caret to the start of the previous word.
    pub fn move_word_left(&mut self, extend: bool) {
        let mut idx = self.selection.cursor;
        while idx > 0 {
            let prev = self.prev_char_boundary(idx);
            let ch = self.text[prev..idx].chars().next().unwrap_or(' ');
            if !is_word_sep(ch) {
                break;
            }
            idx = prev;
        }
        while idx > 0 {
            let prev = self.prev_char_boundary(idx);
            let ch = self.text[prev..idx].chars().next().unwrap_or(' ');
            if is_word_sep(ch) {
                break;
            }
            idx = prev;
        }
        self.set_cursor(idx, extend);
    }

    /// Moves the caret to the end of the next word.
    pub fn move_word_right(&mut self, extend: bool) {
        let mut idx = self.selection.cursor;
        while idx < self.text.len() {
            let next = self.next_char_boundary(idx);
            let ch = self.text[idx..next].chars().next().unwrap_or(' ');
            if !is_word_sep(ch) {
                break;
            }
            idx = next;
        }
        while idx < self.text.len() {
            let next = self.next_char_boundary(idx);
            let ch = self.text[idx..next].chars().next().unwrap_or(' ');
            if is_word_sep(ch) {
                break;
            }
            idx = next;
        }
        self.set_cursor(idx, extend);
    }

    /// Moves the caret to the start of the current line.
    pub fn move_line_start(&mut self, extend: bool) {
        let start = self.text[..self.selection.cursor]
            .rfind('\n')
            .map_or(0, |i| i + 1);
        self.set_cursor(start, extend);
    }

    /// Moves the caret to the end of the current line.
    pub fn move_line_end(&mut self, extend: bool) {
        let end = self.text[self.selection.cursor..]
            .find('\n')
            .map_or(self.text.len(), |i| self.selection.cursor + i);
        self.set_cursor(end, extend);
    }

    /// True when at least one edit can be undone.
    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    /// True when at least one undone edit can be reapplied.
    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    /// Reverts the most recent edit.
    pub fn undo(&mut self) -> bool {
        let Some(rec) = self.undo_stack.pop() else {
            return false;
        };
        let inserted_end = rec.range.start + rec.inserted_len;
        let inserted = String::from(&self.text[rec.range.start..inserted_end]);
        self.text
            .replace_range(rec.range.start..inserted_end, &rec.removed);
        self.selection = rec.before;
        self.redo_stack.push(EditRecord {
            range: rec.range.start..rec.range.start + rec.removed.len(),
            removed: inserted,
            inserted_len: rec.removed.len(),
            before: rec.before,
            after: rec.after,
        });
        true
    }

    /// Reapplies the most recently undone edit.
    pub fn redo(&mut self) -> bool {
        let Some(rec) = self.redo_stack.pop() else {
            return false;
        };
        let current_end = rec.range.start + rec.inserted_len;
        let removed_now = String::from(&self.text[rec.range.start..current_end]);
        self.text
            .replace_range(rec.range.start..current_end, &rec.removed);
        self.selection = rec.after;
        self.undo_stack.push(EditRecord {
            range: rec.range.start..rec.range.start + removed_now.len(),
            removed: removed_now,
            inserted_len: rec.removed.len(),
            before: rec.before,
            after: rec.after,
        });
        true
    }

    fn push_undo(&mut self, record: EditRecord) {
        self.redo_stack.clear();
        if self.undo_stack.len() >= self.max_undo {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push(record);
    }

    fn prev_char_boundary(&self, byte_offset: usize) -> usize {
        if byte_offset == 0 {
            return 0;
        }
        let mut idx = byte_offset.min(self.text.len()) - 1;
        while idx > 0 && !self.text.is_char_boundary(idx) {
            idx -= 1;
        }
        idx
    }

    fn next_char_boundary(&self, byte_offset: usize) -> usize {
        let len = self.text.len();
        if byte_offset >= len {
            return len;
        }
        let mut idx = byte_offset + 1;
        while idx < len && !self.text.is_char_boundary(idx) {
            idx += 1;
        }
        idx
    }
}

fn is_word_sep(ch: char) -> bool {
    ch.is_whitespace()
        || matches!(
            ch,
            '/' | '\\' | '.' | ',' | ':' | ';' | '(' | ')' | '[' | ']' | '{' | '}' | '-' | '_'
        )
}
