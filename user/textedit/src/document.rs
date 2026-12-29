//! Per-tab document state wrapping [`fe_ui::EditBuffer`].

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

static SESSION_NONCE: AtomicU64 = AtomicU64::new(0);

fn session_nonce() -> u64 {
    let cur = SESSION_NONCE.load(Ordering::Relaxed);
    if cur != 0 {
        return cur;
    }
    let pid = u64::from(fe_ulib::process::id());
    let ts = fe_ulib::time::SystemTime::now()
        .duration_since(fe_ulib::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let nonce = (pid.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ ts ^ 1).max(1);
    let _ = SESSION_NONCE.compare_exchange(0, nonce, Ordering::Relaxed, Ordering::Relaxed);
    SESSION_NONCE.load(Ordering::Relaxed)
}
use fe_ui::EditBuffer;

use crate::storage::{DiskStamp, Encoding, LineEnding, LoadedFile, stat_disk};
use crate::syntax::{Language, SyntaxCache};

/// Maximum scan window (in bytes) around the caret when searching for a matching bracket.
const BRACKET_SCAN_LIMIT: usize = 32 * 1024;

/// Maximum buffer size for synchronous instant word counting (larger files estimate/defer).
pub const SYNC_WORD_COUNT_LIMIT: usize = 512 * 1024;

/// Matching bracket pair byte offsets inside a document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BracketPair {
    /// Byte offset of the bracket adjacent to the caret.
    pub open_or_near: usize,
    /// Byte offset of its matching counterpart.
    pub matched: usize,
}

/// One open editor tab backed by [`fe_ui::EditBuffer`].
pub struct Document {
    /// Unique monotonically increasing tab identifier.
    pub id: u64,
    /// Backing chunked UTF-8 edit buffer from `fe-ui`.
    pub buffer: EditBuffer,
    /// Associated file path on disk, if any.
    pub path: Option<String>,
    /// Short display title for the tab strip (filename or `Untitled N`).
    pub title: String,
    /// File character encoding.
    pub encoding: Encoding,
    /// File line-ending convention.
    pub line_ending: LineEnding,
    /// Active syntax highlighting language.
    pub language: Language,
    /// Incremental checkpointed syntax line-state cache.
    pub syntax_cache: SyntaxCache,
    /// True when the user cannot modify this document.
    pub read_only: bool,
    /// Monotonic counter incremented on every edit or undo/redo.
    pub edit_revision: u64,
    /// Revision at the last clean load or save.
    pub saved_revision: u64,
    /// True when the document has unsaved edits relative to disk.
    pub dirty: bool,
    /// Cached word count (updated incrementally or asynchronously on huge files).
    pub word_count: usize,
    /// True while a background word count or file load is running.
    pub word_count_stale: bool,
    /// Revision whose word count is currently cached.
    pub word_count_rev: u64,
    /// Last known on-disk size and mtime for external-change detection.
    pub disk_stamp: Option<DiskStamp>,
    /// True when the file on disk changed outside this editor.
    pub external_change: bool,
    /// Path to this tab's active crash-recovery snapshot, if written.
    pub recovery_path: Option<String>,
    /// Revision at the last crash-recovery snapshot.
    pub recovery_revision: u64,
    /// Vertical scroll offset in logical pixels.
    pub scroll_y: f32,
    /// Horizontal scroll offset in logical pixels.
    pub scroll_x: f32,
    /// True while a background file load is in flight for this tab.
    pub loading: bool,
    /// True while a background save is in flight for this tab.
    pub saving: bool,
    /// Deferred initial `--line` jump applied once background load completes.
    pub pending_goto_line: Option<usize>,
    /// Timestamp of last edit for debounced background word counting.
    pub word_count_dirty_at: Option<core::time::Duration>,
}

impl Document {
    /// Creates an empty untitled document tab.
    pub fn new_untitled(id: u64, number: usize, read_only: bool) -> Self {
        let mut buffer = EditBuffer::new();
        buffer.set_max_undo(256);
        Self {
            id,
            buffer,
            path: None,
            title: format!("Untitled {number}"),
            encoding: Encoding::Utf8,
            line_ending: LineEnding::Lf,
            language: Language::Plain,
            syntax_cache: SyntaxCache::new(Language::Plain),
            read_only,
            edit_revision: 0,
            saved_revision: 0,
            dirty: false,
            word_count: 0,
            word_count_stale: false,
            word_count_rev: 0,
            disk_stamp: None,
            external_change: false,
            recovery_path: None,
            recovery_revision: 0,
            scroll_y: 0.0,
            scroll_x: 0.0,
            loading: false,
            saving: false,
            pending_goto_line: None,
            word_count_dirty_at: None,
        }
    }

    /// Creates a document populated from a [`LoadedFile`].
    pub fn from_loaded(id: u64, loaded: LoadedFile, force_read_only: bool) -> Self {
        let mut buffer = EditBuffer::from_text(&loaded.text);
        buffer.set_max_undo(256);
        buffer.set_cursor(0, false);
        let first_line = buffer.line_to_string(0);
        let language = Language::detect(Some(&loaded.path), first_line.as_deref());
        let title = basename(&loaded.path);
        let sync_words = buffer.len_bytes() <= SYNC_WORD_COUNT_LIMIT;
        let word_count = if sync_words {
            count_words_buffer(&buffer)
        } else {
            0
        };
        Self {
            id,
            buffer,
            path: Some(loaded.path),
            title,
            encoding: loaded.encoding,
            line_ending: loaded.line_ending,
            language,
            syntax_cache: SyntaxCache::new(language),
            read_only: force_read_only || loaded.read_only_hint,
            edit_revision: 0,
            saved_revision: 0,
            dirty: false,
            word_count,
            word_count_stale: !sync_words,
            word_count_rev: 0,
            disk_stamp: Some(loaded.stamp),
            external_change: false,
            recovery_path: None,
            recovery_revision: 0,
            scroll_y: 0.0,
            scroll_x: 0.0,
            loading: false,
            saving: false,
            pending_goto_line: None,
            word_count_dirty_at: None,
        }
    }

    /// Replaces the document contents with a freshly loaded file (for reload or async load).
    pub fn apply_loaded(&mut self, loaded: LoadedFile, force_read_only: bool) {
        self.buffer = EditBuffer::from_text(&loaded.text);
        self.buffer.set_max_undo(256);
        self.buffer.set_cursor(0, false);
        let first_line = self.buffer.line_to_string(0);
        self.language = Language::detect(Some(&loaded.path), first_line.as_deref());
        self.syntax_cache.set_language(self.language);
        self.syntax_cache.invalidate_from(0);
        self.title = basename(&loaded.path);
        self.path = Some(loaded.path);
        self.encoding = loaded.encoding;
        self.line_ending = loaded.line_ending;
        self.read_only = force_read_only || loaded.read_only_hint;
        self.edit_revision = self.edit_revision.wrapping_add(1);
        self.saved_revision = self.edit_revision;
        self.dirty = false;
        self.disk_stamp = Some(loaded.stamp);
        self.external_change = false;
        self.loading = false;
        self.refresh_word_count_if_small();
    }

    /// Updates syntax language explicitly and invalidates syntax cache.
    pub fn set_language(&mut self, lang: Language) {
        self.language = lang;
        self.syntax_cache.set_language(lang);
    }

    /// Marks the document as modified at `from_line` and updates dirty/word-count state.
    pub fn mark_edited(&mut self, from_line: usize) {
        self.edit_revision = self.edit_revision.wrapping_add(1);
        self.dirty = true;
        self.syntax_cache.invalidate_from(from_line);
        self.refresh_word_count_if_small();
    }

    /// Updates word count immediately for buffers <= [`SYNC_WORD_COUNT_LIMIT`],
    /// otherwise marks it stale so a background count refreshes it.
    pub fn refresh_word_count_if_small(&mut self) {
        if self.buffer.len_bytes() <= SYNC_WORD_COUNT_LIMIT {
            self.word_count = count_words_buffer(&self.buffer);
            self.word_count_stale = false;
            self.word_count_rev = self.edit_revision;
        } else {
            self.word_count_stale = true;
        }
    }

    /// Marks the document saved at `saved_rev` for `path`, preserving `dirty` if newer edits
    /// occurred while an asynchronous save was in flight.
    pub fn mark_saved(&mut self, path: String, stamp: DiskStamp, saved_rev: u64) {
        let first_line = self.buffer.line_to_string(0);
        if self.path.as_deref() != Some(path.as_str()) {
            let detected = Language::detect(Some(&path), first_line.as_deref());
            if self.language == Language::Plain && detected != Language::Plain {
                self.set_language(detected);
            }
        }
        self.title = basename(&path);
        self.path = Some(path);
        self.saved_revision = saved_rev;
        self.dirty = self.edit_revision != saved_rev;
        self.disk_stamp = Some(stamp);
        self.external_change = false;
        self.saving = false;
    }

    /// Checks whether the backing file on disk changed outside this editor.
    pub fn poll_external_change(&mut self) -> bool {
        let (Some(path), Some(saved)) = (self.path.as_deref(), self.disk_stamp) else {
            return false;
        };
        if self.saving || self.loading {
            return false;
        }
        if let Some(now) = stat_disk(path)
            && (now.mtime_sec != saved.mtime_sec
                || now.mtime_nsec != saved.mtime_nsec
                || now.size != saved.size)
        {
            self.external_change = true;
            return true;
        }
        false
    }

    /// Returns a stable key used to name this tab's crash-recovery file.
    pub fn recovery_key(&self) -> String {
        match &self.path {
            Some(p) => format!("path:{p}"),
            None => format!("untitled:{:x}:{}", session_nonce(), self.id),
        }
    }

    /// Inserts a newline with automatic indentation based on the current line.
    pub fn insert_newline_auto_indent(
        &mut self,
        auto_indent: bool,
        tab_width: usize,
        use_spaces: bool,
    ) -> bool {
        if self.read_only {
            return false;
        }
        let sel = self.buffer.selection();
        let line_idx = self.buffer.byte_to_cursor_pos(sel.start()).line;
        if !auto_indent {
            let ok = self.buffer.insert("\n");
            if ok {
                self.mark_edited(line_idx);
            }
            return ok;
        }
        let indent = self.compute_auto_indent(line_idx, sel.start(), tab_width, use_spaces);
        let mut insert_str = String::with_capacity(1 + indent.len());
        insert_str.push('\n');
        insert_str.push_str(&indent);
        let ok = self.buffer.insert(&insert_str);
        if ok {
            self.mark_edited(line_idx);
        }
        ok
    }

    fn compute_auto_indent(
        &self,
        line_idx: usize,
        cursor_byte: usize,
        tab_width: usize,
        use_spaces: bool,
    ) -> String {
        let Some(range) = self.buffer.line_range(line_idx) else {
            return String::new();
        };
        let Some(line) = self.buffer.line_to_string(line_idx) else {
            return String::new();
        };
        let rel = cursor_byte.saturating_sub(range.start).min(line.len());
        let before = &line[..rel];
        let mut ws = String::new();
        for ch in before.chars() {
            if ch == ' ' || ch == '\t' {
                ws.push(ch);
            } else {
                break;
            }
        }
        let trimmed = before.trim_end();
        let opens_block = trimmed.ends_with('{')
            || trimmed.ends_with('[')
            || trimmed.ends_with('(')
            || (self.language == Language::Python && trimmed.ends_with(':'));
        if opens_block {
            if use_spaces {
                for _ in 0..tab_width {
                    ws.push(' ');
                }
            } else {
                ws.push('\t');
            }
        }
        ws
    }

    /// Indents the current selection or inserts one tab/spaces unit at the caret.
    pub fn indent_or_insert_tab(&mut self, tab_width: usize, use_spaces: bool) -> bool {
        if self.read_only {
            return false;
        }
        let unit = if use_spaces {
            " ".repeat(tab_width)
        } else {
            String::from("\t")
        };
        let sel = self.buffer.selection();
        let start_pos = self.buffer.byte_to_cursor_pos(sel.start());
        let end_pos = self.buffer.byte_to_cursor_pos(sel.end());
        if sel.is_empty() || start_pos.line == end_pos.line {
            let ok = self.buffer.insert(&unit);
            if ok {
                self.mark_edited(start_pos.line);
            }
            return ok;
        }
        let first_line = start_pos.line;
        let last_line = if end_pos.column == 0 && end_pos.line > first_line {
            end_pos.line - 1
        } else {
            end_pos.line
        };
        let mut changed = false;
        for ln in (first_line..=last_line).rev() {
            if let Some(r) = self.buffer.line_range(ln)
                && self.buffer.replace_range(r.start..r.start, &unit)
            {
                changed = true;
            }
        }
        if changed {
            self.mark_edited(first_line);
        }
        changed
    }

    /// Removes one indentation level from the current line or selected lines (`Shift+Tab`).
    pub fn unindent_selection(&mut self, tab_width: usize) -> bool {
        if self.read_only {
            return false;
        }
        let sel = self.buffer.selection();
        let start_pos = self.buffer.byte_to_cursor_pos(sel.start());
        let end_pos = self.buffer.byte_to_cursor_pos(sel.end());
        let first_line = start_pos.line;
        let last_line = if !sel.is_empty() && end_pos.column == 0 && end_pos.line > first_line {
            end_pos.line - 1
        } else {
            end_pos.line
        };
        let mut changed = false;
        for ln in (first_line..=last_line).rev() {
            let Some(r) = self.buffer.line_range(ln) else {
                continue;
            };
            let Some(line) = self.buffer.line_to_string(ln) else {
                continue;
            };
            let remove_bytes = if line.starts_with('\t') {
                1
            } else {
                line.bytes()
                    .take(tab_width)
                    .take_while(|&b| b == b' ')
                    .count()
            };
            if remove_bytes > 0
                && self
                    .buffer
                    .replace_range(r.start..r.start + remove_bytes, "")
            {
                changed = true;
            }
        }
        if changed {
            self.mark_edited(first_line);
        }
        changed
    }

    /// Jumps cursor to 1-based `line` and optional 1-based `col`.
    pub fn goto_line_col(&mut self, line_1based: usize, col_1based: usize) {
        let line_idx = line_1based
            .saturating_sub(1)
            .min(self.buffer.line_count().saturating_sub(1));
        let col_idx = col_1based.saturating_sub(1);
        let byte = self.buffer.line_to_byte(line_idx, col_idx);
        self.buffer.set_cursor(byte, false);
    }

    /// Finds the matching `()`, `[]`, or `{}` bracket adjacent to the current caret.
    ///
    /// Bounded to [`BRACKET_SCAN_LIMIT`] bytes so 20 MB files remain instantaneous.
    pub fn matching_bracket(&self) -> Option<BracketPair> {
        let total = self.buffer.len_bytes();
        if total == 0 {
            return None;
        }
        let cursor = self.buffer.cursor().min(total);
        let win_start = self
            .buffer
            .clamp_boundary(cursor.saturating_sub(BRACKET_SCAN_LIMIT));
        let win_end = self
            .buffer
            .clamp_boundary(cursor.saturating_add(BRACKET_SCAN_LIMIT).min(total));
        let window = self.buffer.slice_to_string(win_start..win_end);
        let bytes = window.as_bytes();
        let rel = cursor.saturating_sub(win_start).min(bytes.len());

        // Prefer bracket immediately before caret, else bracket at caret.
        let probe = if rel > 0 && is_bracket(bytes[rel - 1]) {
            rel - 1
        } else if rel < bytes.len() && is_bracket(bytes[rel]) {
            rel
        } else {
            return None;
        };

        let ch = bytes[probe];
        let (target, forward) = match ch {
            b'(' => (b')', true),
            b'[' => (b']', true),
            b'{' => (b'}', true),
            b')' => (b'(', false),
            b']' => (b'[', false),
            b'}' => (b'{', false),
            _ => return None,
        };

        let mut depth = 0usize;
        if forward {
            for (idx, &b) in bytes.iter().enumerate().skip(probe) {
                if b == ch {
                    depth += 1;
                } else if b == target {
                    depth -= 1;
                    if depth == 0 {
                        return Some(BracketPair {
                            open_or_near: win_start + probe,
                            matched: win_start + idx,
                        });
                    }
                }
            }
        } else {
            let mut idx = probe + 1;
            while idx > 0 {
                idx -= 1;
                let b = bytes[idx];
                if b == ch {
                    depth += 1;
                } else if b == target {
                    depth -= 1;
                    if depth == 0 {
                        return Some(BracketPair {
                            open_or_near: win_start + probe,
                            matched: win_start + idx,
                        });
                    }
                }
            }
        }
        None
    }
}

fn is_bracket(b: u8) -> bool {
    matches!(b, b'(' | b')' | b'[' | b']' | b'{' | b'}')
}

/// Counts whitespace-delimited words across `buffer` without flattening chunks.
pub fn count_words_buffer(buffer: &EditBuffer) -> usize {
    let mut words = 0usize;
    let mut in_word = false;
    buffer.for_each_chunk_in_range(0..buffer.len_bytes(), |chunk| {
        for ch in chunk.chars() {
            if ch.is_whitespace() {
                in_word = false;
            } else if !in_word {
                in_word = true;
                words += 1;
            }
        }
    });
    words
}

/// Returns the filename component of a path.
pub fn basename(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    match trimmed.rsplit_once('/') {
        Some((_, name)) if !name.is_empty() => String::from(name),
        _ => String::from(if trimmed.is_empty() { "/" } else { trimmed }),
    }
}

/// Wraps `line` into visual row byte ranges `[start..end)` of at most `max_cols` columns.
pub fn wrap_line_ranges(line: &str, max_cols: usize, tab_width: usize) -> Vec<(usize, usize)> {
    let cap = max_cols.max(8);
    let tab_w = tab_width.max(1);
    if line.is_empty() {
        return alloc::vec![(0, 0)];
    }
    let mut rows = Vec::new();
    let mut row_start = 0usize;
    let mut col = 0usize;
    let mut last_break: Option<(usize, usize)> = None; // (byte_after_space, col_at_break)
    for (idx, ch) in line.char_indices() {
        let mut w = if ch == '\t' { tab_w - (col % tab_w) } else { 1 };
        if col + w > cap && idx > row_start {
            if let Some((brk, _)) = last_break
                && brk > row_start
            {
                rows.push((row_start, brk));
                row_start = brk;
                // Recompute col from row_start..idx
                col = 0;
                for c2 in line[row_start..idx].chars() {
                    col += if c2 == '\t' { tab_w - (col % tab_w) } else { 1 };
                }
                last_break = None;
            } else {
                rows.push((row_start, idx));
                row_start = idx;
                col = 0;
                last_break = None;
            }
            w = if ch == '\t' { tab_w - (col % tab_w) } else { 1 };
        }
        let next_idx = idx + ch.len_utf8();
        col += w;
        if ch == ' ' || ch == '\t' {
            last_break = Some((next_idx, col));
        }
    }
    rows.push((row_start, line.len()));
    rows
}
