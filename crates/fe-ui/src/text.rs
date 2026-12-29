//! Reusable UTF-8 text editing buffer with cursor, selection, and undo history.
//!
//! Applications such as the text editor and input widgets share [`EditBuffer`].
//! Internally it stores text in UTF-8 chunks split near newline boundaries so
//! edits, line lookups, and navigation stay fast on documents up to 20 MB while
//! keeping single-chunk fields zero-overhead.

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;
use core::ops::Range;

use fe_ulib::sync::OnceLock;

/// Target chunk size in bytes when splitting large buffers.
const CHUNK_TARGET: usize = 4096;
/// Maximum chunk size before splitting after an edit.
const CHUNK_MAX: usize = 8192;
/// Minimum chunk size below which neighboring chunks may merge.
const CHUNK_MIN: usize = 1024;
/// Default maximum undo history depth.
const DEFAULT_MAX_UNDO: usize = 256;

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
struct Chunk {
    text: String,
    newlines: usize,
}

impl Chunk {
    fn new(text: String) -> Chunk {
        let newlines = count_newlines(&text);
        Chunk { text, newlines }
    }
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
///
/// Backed by a chunked UTF-8 rope so local edits, line indexing, and cursor
/// motion remain responsive on large documents up to 20 MB.
pub struct EditBuffer {
    chunks: Vec<Chunk>,
    total_bytes: usize,
    total_newlines: usize,
    selection: Selection,
    preferred_column: Option<usize>,
    undo_stack: Vec<EditRecord>,
    redo_stack: Vec<EditRecord>,
    max_undo: usize,
    flat_cache: OnceLock<String>,
}

impl Default for EditBuffer {
    fn default() -> EditBuffer {
        EditBuffer::new()
    }
}

impl Clone for EditBuffer {
    fn clone(&self) -> EditBuffer {
        EditBuffer {
            chunks: self.chunks.clone(),
            total_bytes: self.total_bytes,
            total_newlines: self.total_newlines,
            selection: self.selection,
            preferred_column: self.preferred_column,
            undo_stack: self.undo_stack.clone(),
            redo_stack: self.redo_stack.clone(),
            max_undo: self.max_undo,
            flat_cache: OnceLock::new(),
        }
    }
}

impl fmt::Debug for EditBuffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EditBuffer")
            .field("len_bytes", &self.total_bytes)
            .field("line_count", &(self.total_newlines + 1))
            .field("chunks", &self.chunks.len())
            .field("selection", &self.selection)
            .field("undo_depth", &self.undo_stack.len())
            .field("redo_depth", &self.redo_stack.len())
            .finish()
    }
}

impl EditBuffer {
    /// Creates an empty edit buffer.
    pub fn new() -> EditBuffer {
        EditBuffer {
            chunks: Vec::new(),
            total_bytes: 0,
            total_newlines: 0,
            selection: Selection::collapsed(0),
            preferred_column: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            max_undo: DEFAULT_MAX_UNDO,
            flat_cache: OnceLock::new(),
        }
    }

    /// Creates a buffer initialized with `initial`, with the caret at the end.
    pub fn from_text(initial: &str) -> EditBuffer {
        let mut buf = EditBuffer::new();
        buf.set_text(initial);
        buf
    }

    /// Sets the maximum number of undo steps retained by this buffer.
    pub fn set_max_undo(&mut self, max_undo: usize) {
        self.max_undo = max_undo.max(1);
        if self.undo_stack.len() > self.max_undo {
            let excess = self.undo_stack.len() - self.max_undo;
            self.undo_stack.drain(..excess);
        }
    }

    /// Returns the number of internal text chunks currently stored.
    pub fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    /// Returns the full buffer contents as a contiguous string slice.
    ///
    /// Single-chunk buffers return directly without allocating. Multi-chunk
    /// documents materialize a cached contiguous copy on demand. Large-file
    /// editors should prefer [`EditBuffer::line`], [`EditBuffer::line_to_string`],
    /// or [`EditBuffer::for_each_chunk_in_range`].
    pub fn as_str(&self) -> &str {
        match self.chunks.as_slice() {
            [] => "",
            [only] => only.text.as_str(),
            _ => self
                .flat_cache
                .get_or_init(|| self.collect_full_string())
                .as_str(),
        }
    }

    /// Copies the byte range `range` into a newly allocated [`String`].
    pub fn slice_to_string(&self, range: Range<usize>) -> String {
        let start = self.clamp_boundary(range.start);
        let end = self.clamp_boundary(range.end);
        if start >= end {
            return String::new();
        }
        let mut out = String::with_capacity(end - start);
        self.for_each_chunk_in_range(start..end, |part| out.push_str(part));
        out
    }

    /// Visits every UTF-8 slice covering `range` in document order without flattening the buffer.
    pub fn for_each_chunk_in_range(&self, range: Range<usize>, mut f: impl FnMut(&str)) {
        let start = self.clamp_boundary(range.start);
        let end = self.clamp_boundary(range.end);
        if start >= end || self.chunks.is_empty() {
            return;
        }
        let mut offset = 0usize;
        for chunk in &self.chunks {
            let len = chunk.text.len();
            let chunk_end = offset + len;
            if chunk_end <= start {
                offset = chunk_end;
                continue;
            }
            if offset >= end {
                break;
            }
            let local_start = start.saturating_sub(offset);
            let local_end = (end - offset).min(len);
            if local_start < local_end {
                f(&chunk.text[local_start..local_end]);
            }
            offset = chunk_end;
        }
    }

    /// Returns the length in UTF-8 bytes.
    pub fn len_bytes(&self) -> usize {
        self.total_bytes
    }

    /// Returns true when the buffer contains no text.
    pub fn is_empty(&self) -> bool {
        self.total_bytes == 0
    }

    /// Returns the number of lines (at least 1 even when empty).
    pub fn line_count(&self) -> usize {
        self.total_newlines + 1
    }

    /// Returns the byte range for a zero-based line without its trailing newline.
    pub fn line_range(&self, index: usize) -> Option<Range<usize>> {
        if index > self.total_newlines {
            return None;
        }
        let start = self.line_start_byte(index)?;
        let end = self.find_line_end_from(start);
        Some(start..end)
    }

    /// Returns the slice for a zero-based line without its trailing newline.
    ///
    /// Lines contained inside a single chunk borrow directly without allocating.
    pub fn line(&self, index: usize) -> Option<&str> {
        let range = self.line_range(index)?;
        if range.is_empty() {
            return Some("");
        }
        if let Some(borrowed) = self.single_chunk_slice(range.clone()) {
            return Some(borrowed);
        }
        Some(&self.as_str()[range])
    }

    /// Returns a newly allocated copy of line `index` without its trailing newline.
    pub fn line_to_string(&self, index: usize) -> Option<String> {
        let range = self.line_range(index)?;
        Some(self.slice_to_string(range))
    }

    /// Resolves a zero-based `(line, column)` pair to a valid UTF-8 byte offset.
    pub fn line_to_byte(&self, line: usize, column: usize) -> usize {
        let clamped_line = line.min(self.total_newlines);
        let Some(range) = self.line_range(clamped_line) else {
            return self.total_bytes;
        };
        let mut remaining_chars = column;
        let mut byte_pos = range.start;
        self.for_each_chunk_in_range(range.clone(), |part| {
            if remaining_chars == 0 {
                return;
            }
            for ch in part.chars() {
                if remaining_chars == 0 {
                    break;
                }
                byte_pos += ch.len_utf8();
                remaining_chars -= 1;
            }
        });
        byte_pos.min(range.end)
    }

    /// Returns the current selection and caret byte offsets.
    pub fn selection(&self) -> Selection {
        self.selection
    }

    /// Returns the active caret byte offset.
    pub fn cursor(&self) -> usize {
        self.selection.cursor
    }

    /// Computes the zero-based line and column of an arbitrary byte offset.
    pub fn byte_to_cursor_pos(&self, byte_offset: usize) -> CursorPos {
        let pos = self.clamp_boundary(byte_offset);
        if pos == 0 || self.chunks.is_empty() {
            return CursorPos { line: 0, column: 0 };
        }
        let mut line = 0usize;
        let mut offset = 0usize;
        for chunk in &self.chunks {
            let len = chunk.text.len();
            if offset + len < pos {
                line += chunk.newlines;
                offset += len;
            } else {
                let local = pos - offset;
                line += count_newlines(&chunk.text[..local]);
                break;
            }
        }
        let line_start = self.find_line_start_before(pos);
        let mut column = 0usize;
        self.for_each_chunk_in_range(line_start..pos, |part| {
            column += part.chars().count();
        });
        CursorPos { line, column }
    }

    /// Computes the zero-based line and column of the caret.
    pub fn cursor_pos(&self) -> CursorPos {
        self.byte_to_cursor_pos(self.selection.cursor)
    }

    /// Returns the currently selected slice, or an empty slice if collapsed.
    pub fn selected_text(&self) -> &str {
        let range = self.selection.range();
        if range.is_empty() {
            return "";
        }
        if let Some(borrowed) = self.single_chunk_slice(range.clone()) {
            return borrowed;
        }
        &self.as_str()[range]
    }

    /// Copies the currently selected text into an owned [`String`].
    pub fn copy_selected(&self) -> String {
        self.slice_to_string(self.selection.range())
    }

    /// Removes and returns the currently selected text, recording an undo step if non-empty.
    pub fn cut_selected(&mut self) -> String {
        let selected = self.copy_selected();
        if !selected.is_empty() {
            self.insert("");
        }
        selected
    }

    /// Replaces the entire buffer contents and resets the undo history.
    pub fn set_text(&mut self, value: &str) {
        self.chunks.clear();
        self.flat_cache.take();
        self.total_bytes = value.len();
        self.total_newlines = count_newlines(value);
        if !value.is_empty() {
            split_into_chunks(value, &mut self.chunks);
        }
        self.selection = Selection::collapsed(self.total_bytes);
        self.preferred_column = None;
        self.undo_stack.clear();
        self.redo_stack.clear();
    }

    /// Clears the buffer contents and resets the selection and undo history.
    pub fn clear(&mut self) {
        self.set_text("");
    }

    /// Snaps an arbitrary byte index downward to a valid UTF-8 boundary within bounds.
    pub fn clamp_boundary(&self, byte_offset: usize) -> usize {
        if byte_offset >= self.total_bytes {
            return self.total_bytes;
        }
        let (ci, mut local) = self.locate_byte(byte_offset);
        let chunk_start = byte_offset - local;
        let text = &self.chunks[ci].text;
        while local > 0 && !text.is_char_boundary(local) {
            local -= 1;
        }
        chunk_start + local
    }

    /// Moves the caret to `byte_offset`, optionally extending the selection.
    pub fn set_cursor(&mut self, byte_offset: usize, extend_selection: bool) {
        let pos = self.clamp_boundary(byte_offset);
        if extend_selection {
            self.selection.cursor = pos;
        } else {
            self.selection = Selection::collapsed(pos);
        }
        self.preferred_column = None;
    }

    /// Selects the entire buffer.
    pub fn select_all(&mut self) {
        self.selection = Selection {
            anchor: 0,
            cursor: self.total_bytes,
        };
        self.preferred_column = None;
    }

    /// Selects the word or separator run containing `byte_offset` (for double-click).
    pub fn select_word_at(&mut self, byte_offset: usize) {
        if self.is_empty() {
            self.selection = Selection::collapsed(0);
            self.preferred_column = None;
            return;
        }
        let mut pos = self.clamp_boundary(byte_offset);
        if pos == self.total_bytes {
            pos = self.prev_char_boundary(pos);
        }
        let Some(ch) = self.char_at(pos) else {
            return;
        };
        if ch == '\n' {
            self.selection = Selection::collapsed(pos);
            self.preferred_column = None;
            return;
        }
        let target_sep = is_word_sep(ch);
        let mut start = pos;
        while start > 0 {
            let prev = self.prev_char_boundary(start);
            match self.char_at(prev) {
                Some('\n') => break,
                Some(c) if is_word_sep(c) == target_sep => start = prev,
                _ => break,
            }
        }
        let mut end = self.next_char_boundary(pos);
        while end < self.total_bytes {
            match self.char_at(end) {
                Some('\n') => break,
                Some(c) if is_word_sep(c) == target_sep => end = self.next_char_boundary(end),
                _ => break,
            }
        }
        self.selection = Selection {
            anchor: start,
            cursor: end,
        };
        self.preferred_column = None;
    }

    /// Selects the full line containing `byte_offset` without its trailing newline (for triple-click).
    pub fn select_line_at(&mut self, byte_offset: usize) {
        let pos = self.clamp_boundary(byte_offset);
        let start = self.find_line_start_before(pos);
        let end = self.find_line_end_from(pos);
        self.selection = Selection {
            anchor: start,
            cursor: end,
        };
        self.preferred_column = None;
    }

    /// Replaces `range` with `insert_text` and records an undo entry.
    pub fn replace_range(&mut self, range: Range<usize>, insert_text: &str) -> bool {
        let start = self.clamp_boundary(range.start);
        let end = self.clamp_boundary(range.end);
        let ordered = if start <= end { start..end } else { end..start };
        if ordered.is_empty() && insert_text.is_empty() {
            return false;
        }
        let before = self.selection;
        let removed = self.replace_raw(ordered.clone(), insert_text);
        let new_cursor = ordered.start + insert_text.len();
        let after = Selection::collapsed(new_cursor);
        self.selection = after;
        self.preferred_column = None;
        self.push_undo(EditRecord {
            range: ordered.start..ordered.start + removed.len(),
            removed,
            inserted_len: insert_text.len(),
            before,
            after,
        });
        true
    }

    /// Inserts `insert_text` at the caret, replacing any active selection.
    pub fn insert(&mut self, insert_text: &str) -> bool {
        if insert_text.is_empty() && self.selection.is_empty() {
            return false;
        }
        let range = self.selection.range();
        self.replace_range(range, insert_text)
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
        self.replace_range(prev..self.selection.cursor, "")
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
        self.replace_range(self.selection.cursor..next, "")
    }

    /// Deletes the active selection or the word immediately before the caret.
    pub fn delete_word_backward(&mut self) -> bool {
        if !self.selection.is_empty() {
            return self.insert("");
        }
        let end = self.selection.cursor;
        if end == 0 {
            return false;
        }
        self.move_word_left(false);
        let start = self.selection.cursor;
        self.selection = Selection::collapsed(end);
        self.replace_range(start..end, "")
    }

    /// Deletes the active selection or the word immediately after the caret.
    pub fn delete_word_forward(&mut self) -> bool {
        if !self.selection.is_empty() {
            return self.insert("");
        }
        let start = self.selection.cursor;
        if start >= self.total_bytes {
            return false;
        }
        self.move_word_right(false);
        let end = self.selection.cursor;
        self.selection = Selection::collapsed(start);
        self.replace_range(start..end, "")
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

    /// Moves the caret up one line while preserving the preferred column across short lines.
    pub fn move_up(&mut self, extend: bool) {
        let cur = self.cursor_pos();
        let target_col = self.preferred_column.unwrap_or(cur.column);
        let next_byte = if cur.line == 0 {
            0
        } else {
            self.line_to_byte(cur.line - 1, target_col)
        };
        self.set_cursor(next_byte, extend);
        self.preferred_column = Some(target_col);
    }

    /// Moves the caret down one line while preserving the preferred column across short lines.
    pub fn move_down(&mut self, extend: bool) {
        let cur = self.cursor_pos();
        let target_col = self.preferred_column.unwrap_or(cur.column);
        let next_byte = if cur.line + 1 >= self.line_count() {
            self.total_bytes
        } else {
            self.line_to_byte(cur.line + 1, target_col)
        };
        self.set_cursor(next_byte, extend);
        self.preferred_column = Some(target_col);
    }

    /// Moves the caret to the start of the previous word.
    pub fn move_word_left(&mut self, extend: bool) {
        let mut idx = self.selection.cursor;
        while idx > 0 {
            let prev = self.prev_char_boundary(idx);
            let ch = self.char_at(prev).unwrap_or(' ');
            if !is_word_sep(ch) {
                break;
            }
            idx = prev;
        }
        while idx > 0 {
            let prev = self.prev_char_boundary(idx);
            let ch = self.char_at(prev).unwrap_or(' ');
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
        while idx < self.total_bytes {
            let next = self.next_char_boundary(idx);
            let ch = self.char_at(idx).unwrap_or(' ');
            if !is_word_sep(ch) {
                break;
            }
            idx = next;
        }
        while idx < self.total_bytes {
            let next = self.next_char_boundary(idx);
            let ch = self.char_at(idx).unwrap_or(' ');
            if is_word_sep(ch) {
                break;
            }
            idx = next;
        }
        self.set_cursor(idx, extend);
    }

    /// Moves the caret to the start of the current line.
    pub fn move_line_start(&mut self, extend: bool) {
        let start = self.find_line_start_before(self.selection.cursor);
        self.set_cursor(start, extend);
    }

    /// Moves the caret to the end of the current line.
    pub fn move_line_end(&mut self, extend: bool) {
        let end = self.find_line_end_from(self.selection.cursor);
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
        let inserted = self.replace_raw(rec.range.start..inserted_end, &rec.removed);
        self.selection = rec.before;
        self.preferred_column = None;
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
        let removed_now = self.replace_raw(rec.range.start..current_end, &rec.removed);
        self.selection = rec.after;
        self.preferred_column = None;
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

    fn collect_full_string(&self) -> String {
        let mut out = String::with_capacity(self.total_bytes);
        for chunk in &self.chunks {
            out.push_str(&chunk.text);
        }
        out
    }

    fn single_chunk_slice(&self, range: Range<usize>) -> Option<&str> {
        if range.start >= range.end || self.chunks.is_empty() {
            return Some("");
        }
        let (ci, local_start) = self.locate_byte(range.start);
        let len = range.end - range.start;
        let chunk = &self.chunks[ci].text;
        if local_start + len <= chunk.len() {
            Some(&chunk[local_start..local_start + len])
        } else {
            None
        }
    }

    fn locate_byte(&self, byte_offset: usize) -> (usize, usize) {
        if self.chunks.is_empty() {
            return (0, 0);
        }
        let mut rem = byte_offset.min(self.total_bytes);
        for (i, chunk) in self.chunks.iter().enumerate() {
            let len = chunk.text.len();
            if rem < len || i + 1 == self.chunks.len() {
                return (i, rem.min(len));
            }
            rem -= len;
        }
        let last = self.chunks.len() - 1;
        (last, self.chunks[last].text.len())
    }

    fn char_at(&self, byte_offset: usize) -> Option<char> {
        if byte_offset >= self.total_bytes {
            return None;
        }
        let (ci, local) = self.locate_byte(byte_offset);
        self.chunks[ci].text[local..].chars().next()
    }

    fn prev_char_boundary(&self, byte_offset: usize) -> usize {
        let pos = byte_offset.min(self.total_bytes);
        if pos == 0 {
            return 0;
        }
        let (ci, mut local) = self.locate_byte(pos - 1);
        let chunk_start = (pos - 1) - local;
        let text = &self.chunks[ci].text;
        while local > 0 && !text.is_char_boundary(local) {
            local -= 1;
        }
        chunk_start + local
    }

    fn next_char_boundary(&self, byte_offset: usize) -> usize {
        let pos = byte_offset.min(self.total_bytes);
        if pos >= self.total_bytes {
            return self.total_bytes;
        }
        let clamped = self.clamp_boundary(pos);
        let (ci, local) = self.locate_byte(clamped);
        let chunk_start = clamped - local;
        let step = self.chunks[ci].text[local..]
            .chars()
            .next()
            .map_or(0, char::len_utf8);
        chunk_start + local + step
    }

    fn line_start_byte(&self, line_index: usize) -> Option<usize> {
        if line_index == 0 {
            return Some(0);
        }
        if line_index > self.total_newlines {
            return None;
        }
        let mut needed = line_index;
        let mut offset = 0usize;
        for chunk in &self.chunks {
            if chunk.newlines < needed {
                needed -= chunk.newlines;
                offset += chunk.text.len();
                continue;
            }
            for (i, &b) in chunk.text.as_bytes().iter().enumerate() {
                if b == b'\n' {
                    needed -= 1;
                    if needed == 0 {
                        return Some(offset + i + 1);
                    }
                }
            }
        }
        None
    }

    fn find_line_start_before(&self, byte_offset: usize) -> usize {
        let pos = self.clamp_boundary(byte_offset);
        if pos == 0 || self.chunks.is_empty() {
            return 0;
        }
        let (mut ci, local) = self.locate_byte(pos - 1);
        let mut chunk_start = (pos - 1) - local;
        // Check from `local` (inclusive) down to 0 in `chunks[ci]`.
        if let Some(rel) = self.chunks[ci].text.as_bytes()[..=local]
            .iter()
            .rposition(|&b| b == b'\n')
        {
            return chunk_start + rel + 1;
        }
        while ci > 0 {
            ci -= 1;
            chunk_start -= self.chunks[ci].text.len();
            if self.chunks[ci].newlines > 0
                && let Some(rel) = self.chunks[ci].text.rfind('\n')
            {
                return chunk_start + rel + 1;
            }
        }
        0
    }

    fn find_line_end_from(&self, byte_offset: usize) -> usize {
        let pos = self.clamp_boundary(byte_offset);
        if pos >= self.total_bytes || self.chunks.is_empty() {
            return self.total_bytes;
        }
        let (mut ci, local) = self.locate_byte(pos);
        let mut chunk_start = pos - local;
        if let Some(rel) = self.chunks[ci].text[local..].find('\n') {
            return chunk_start + local + rel;
        }
        chunk_start += self.chunks[ci].text.len();
        ci += 1;
        while ci < self.chunks.len() {
            if self.chunks[ci].newlines > 0
                && let Some(rel) = self.chunks[ci].text.find('\n')
            {
                return chunk_start + rel;
            }
            chunk_start += self.chunks[ci].text.len();
            ci += 1;
        }
        self.total_bytes
    }

    fn replace_raw(&mut self, range: Range<usize>, insert: &str) -> String {
        self.flat_cache.take();
        let removed = self.slice_to_string(range.clone());
        let removed_bytes = removed.len();
        let removed_nl = count_newlines(&removed);
        let inserted_bytes = insert.len();
        let inserted_nl = count_newlines(insert);

        if self.chunks.is_empty() {
            if !insert.is_empty() {
                split_into_chunks(insert, &mut self.chunks);
            }
            self.total_bytes = inserted_bytes;
            self.total_newlines = inserted_nl;
            return removed;
        }

        let (start_ci, start_local) = self.locate_byte(range.start);
        let start_chunk_base = range.start - start_local;
        let start_chunk_end = start_chunk_base + self.chunks[start_ci].text.len();

        if range.end <= start_chunk_end {
            // Fast path: edit stays completely within one chunk.
            let end_local = range.end - start_chunk_base;
            let chunk = &mut self.chunks[start_ci];
            chunk.text.replace_range(start_local..end_local, insert);
            chunk.newlines = chunk.newlines + inserted_nl - removed_nl;
            self.total_bytes = self.total_bytes + inserted_bytes - removed_bytes;
            self.total_newlines = self.total_newlines + inserted_nl - removed_nl;
            self.rebalance_around(start_ci);
            return removed;
        }

        // General path: edit spans multiple chunks.
        let (end_ci, end_local) = self.locate_byte(range.end);
        let head = &self.chunks[start_ci].text[..start_local];
        let tail = &self.chunks[end_ci].text[end_local..];

        let mut combined = String::with_capacity(head.len() + insert.len() + tail.len());
        combined.push_str(head);
        combined.push_str(insert);
        combined.push_str(tail);

        let mut replacement = Vec::new();
        if !combined.is_empty() {
            split_into_chunks(&combined, &mut replacement);
        }
        let inserted_chunks = replacement.len();
        self.chunks.splice(start_ci..=end_ci, replacement);
        self.total_bytes = self.total_bytes + inserted_bytes - removed_bytes;
        self.total_newlines = self.total_newlines + inserted_nl - removed_nl;

        if inserted_chunks > 0 {
            self.rebalance_around(start_ci + inserted_chunks - 1);
            self.rebalance_around(start_ci);
        } else if start_ci < self.chunks.len() {
            self.rebalance_around(start_ci);
        } else if !self.chunks.is_empty() {
            self.rebalance_around(self.chunks.len() - 1);
        }
        removed
    }

    fn rebalance_around(&mut self, idx: usize) {
        if idx >= self.chunks.len() {
            return;
        }
        if self.chunks[idx].text.is_empty() {
            self.chunks.remove(idx);
            return;
        }
        if self.chunks[idx].text.len() > CHUNK_MAX {
            let oversized = self.chunks.remove(idx);
            let mut split = Vec::new();
            split_into_chunks(&oversized.text, &mut split);
            self.chunks.splice(idx..idx, split);
            return;
        }
        if self.chunks[idx].text.len() < CHUNK_MIN && self.chunks.len() > 1 {
            if idx + 1 < self.chunks.len()
                && self.chunks[idx].text.len() + self.chunks[idx + 1].text.len() <= CHUNK_TARGET
            {
                let next = self.chunks.remove(idx + 1);
                self.chunks[idx].text.push_str(&next.text);
                self.chunks[idx].newlines += next.newlines;
            } else if idx > 0
                && self.chunks[idx - 1].text.len() + self.chunks[idx].text.len() <= CHUNK_TARGET
            {
                let cur = self.chunks.remove(idx);
                self.chunks[idx - 1].text.push_str(&cur.text);
                self.chunks[idx - 1].newlines += cur.newlines;
            }
        }
    }
}

fn count_newlines(s: &str) -> usize {
    s.as_bytes().iter().filter(|&&b| b == b'\n').count()
}

fn split_into_chunks(mut rest: &str, out: &mut Vec<Chunk>) {
    while !rest.is_empty() {
        if rest.len() <= CHUNK_MAX {
            out.push(Chunk::new(String::from(rest)));
            break;
        }
        // Pick a valid UTF-8 split near CHUNK_TARGET, preferring a newline boundary
        // so individual lines rarely span two chunks.
        let mut split_at = CHUNK_TARGET.min(rest.len());
        while split_at > 0 && !rest.is_char_boundary(split_at) {
            split_at -= 1;
        }
        let search_end = (CHUNK_TARGET + CHUNK_MIN).min(rest.len());
        let mut valid_end = search_end;
        while valid_end > split_at && !rest.is_char_boundary(valid_end) {
            valid_end -= 1;
        }
        let chosen = if let Some(rel) = rest[split_at..valid_end].find('\n') {
            split_at + rel + 1
        } else if let Some(rel) = rest[..split_at].rfind('\n') {
            if rel + 1 >= CHUNK_MIN {
                rel + 1
            } else {
                split_at
            }
        } else {
            split_at
        };
        let chosen = chosen.max(rest.chars().next().map_or(rest.len(), char::len_utf8));
        let (head, tail) = rest.split_at(chosen);
        out.push(Chunk::new(String::from(head)));
        rest = tail;
    }
}

fn is_word_sep(ch: char) -> bool {
    ch.is_whitespace()
        || matches!(
            ch,
            '/' | '\\' | '.' | ',' | ':' | ';' | '(' | ')' | '[' | ']' | '{' | '}' | '-' | '_'
        )
}
