//! Efficient UTF-8 text buffer with grouped undo and redo.
//!
//! Uses a chunked B-tree rope so edits, line lookups and byte offset queries
//! run in O(log N) time even on 100 MB files.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

/// Maximum file size accepted when loading from disk or standard input (100 MiB).
pub const MAX_FILE_BYTES: usize = 100 * 1024 * 1024;

/// Target leaf chunk size in bytes.
const LEAF_TARGET: usize = 2048;
/// Maximum leaf chunk size before splitting.
const LEAF_MAX: usize = 4096;
/// Minimum leaf chunk size before merging with a neighbour.
const LEAF_MIN: usize = 1024;
/// Maximum children per internal B-tree node.
const NODE_MAX: usize = 16;
/// Minimum children per non-root internal node.
const NODE_MIN: usize = 6;

/// Maximum undo groups retained in history.
const MAX_UNDO_GROUPS: usize = 4096;
/// Maximum total bytes stored across undo and redo payloads.
const MAX_UNDO_BYTES: usize = 32 * 1024 * 1024;
/// Milliseconds within which adjacent character edits coalesce into one group.
const UNDO_GROUP_WINDOW_MS: u64 = 800;

/// Line ending style recorded when opening a file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LineEnding {
    /// Unix line feed (`\n`).
    #[default]
    Lf,
    /// Windows carriage return and line feed (`\r\n`).
    Crlf,
}

impl LineEnding {
    /// Short label for the status bar.
    pub const fn label(self) -> &'static str {
        match self {
            LineEnding::Lf => "LF",
            LineEnding::Crlf => "CRLF",
        }
    }
}

/// Inspect a byte slice and decide whether it looks like a binary file.
///
/// Checks up to the first 8192 bytes for NUL bytes, invalid UTF-8 sequences
/// (allowing an incomplete sequence at the 8192-byte cut) and an excessive
/// proportion of non-text control characters.
pub fn is_binary_bytes(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return false;
    }
    let sample_len = bytes.len().min(8192);
    let sample = &bytes[..sample_len];
    if sample.contains(&0) {
        return true;
    }
    match core::str::from_utf8(sample) {
        Ok(_) => {}
        Err(err) => {
            // An incomplete UTF-8 sequence right at the sample cut is fine.
            let at_cut = sample_len < bytes.len()
                && err.error_len().is_none()
                && sample_len.saturating_sub(err.valid_up_to()) < 4;
            if !at_cut {
                return true;
            }
        }
    }
    let mut ctrl = 0usize;
    for &b in sample {
        if (b < 0x09) || (0x0E..=0x1F).contains(&b) && b != 0x1B {
            ctrl += 1;
        }
    }
    ctrl * 10 > sample_len
}

/// Detect line ending style and normalize `\r\n` to `\n` while keeping any
/// missing final newline intact.
pub fn normalize_newlines(text: &str) -> (String, LineEnding) {
    let bytes = text.as_bytes();
    let mut crlf = 0usize;
    let mut bare_lf = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            if i > 0 && bytes[i - 1] == b'\r' {
                crlf += 1;
            } else {
                bare_lf += 1;
            }
        }
        i += 1;
    }
    if crlf == 0 {
        return (String::from(text), LineEnding::Lf);
    }
    let style = if crlf >= bare_lf {
        LineEnding::Crlf
    } else {
        LineEnding::Lf
    };
    let mut out = String::with_capacity(text.len().saturating_sub(crlf));
    let mut pos = 0;
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'\r' && bytes.get(idx + 1) == Some(&b'\n') {
            out.push_str(&text[pos..idx]);
            pos = idx + 1;
        }
    }
    out.push_str(&text[pos..]);
    (out, style)
}

/// Count `\n` bytes in a slice.
#[inline]
fn count_newlines(s: &str) -> usize {
    s.as_bytes().iter().filter(|&&b| b == b'\n').count()
}

/// Find a valid UTF-8 split point near `target` inside `s`.
fn split_point(s: &str, target: usize) -> usize {
    let mut idx = target.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    if idx == 0 && !s.is_empty() {
        idx = s.chars().next().map_or(0, char::len_utf8);
    }
    idx
}

#[derive(Clone, Debug)]
enum Node {
    Leaf {
        text: String,
        newlines: usize,
    },
    Internal {
        children: Vec<Node>,
        child_bytes: Vec<usize>,
        child_lines: Vec<usize>,
        total_bytes: usize,
        total_lines: usize,
    },
}

impl Node {
    fn leaf(text: String) -> Node {
        let newlines = count_newlines(&text);
        Node::Leaf { text, newlines }
    }

    fn internal(children: Vec<Node>) -> Node {
        let mut child_bytes = Vec::with_capacity(children.len());
        let mut child_lines = Vec::with_capacity(children.len());
        let mut total_bytes = 0;
        let mut total_lines = 0;
        for c in &children {
            let b = c.byte_len();
            let l = c.newline_count();
            child_bytes.push(b);
            child_lines.push(l);
            total_bytes += b;
            total_lines += l;
        }
        Node::Internal {
            children,
            child_bytes,
            child_lines,
            total_bytes,
            total_lines,
        }
    }

    #[inline]
    fn byte_len(&self) -> usize {
        match self {
            Node::Leaf { text, .. } => text.len(),
            Node::Internal { total_bytes, .. } => *total_bytes,
        }
    }

    #[inline]
    fn newline_count(&self) -> usize {
        match self {
            Node::Leaf { newlines, .. } => *newlines,
            Node::Internal { total_lines, .. } => *total_lines,
        }
    }

    fn refresh(&mut self) {
        if let Node::Internal {
            children,
            child_bytes,
            child_lines,
            total_bytes,
            total_lines,
        } = self
        {
            child_bytes.clear();
            child_lines.clear();
            *total_bytes = 0;
            *total_lines = 0;
            for c in children.iter() {
                let b = c.byte_len();
                let l = c.newline_count();
                child_bytes.push(b);
                child_lines.push(l);
                *total_bytes += b;
                *total_lines += l;
            }
        }
    }

    fn insert(&mut self, offset: usize, s: &str) -> Option<Node> {
        match self {
            Node::Leaf { text, newlines } => {
                let pos = offset.min(text.len());
                text.insert_str(pos, s);
                *newlines += count_newlines(s);
                if text.len() > LEAF_MAX {
                    let mid = split_point(text, text.len() / 2);
                    if mid > 0 && mid < text.len() {
                        let right = text.split_off(mid);
                        let right_nl = count_newlines(&right);
                        *newlines -= right_nl;
                        return Some(Node::Leaf {
                            text: right,
                            newlines: right_nl,
                        });
                    }
                }
                None
            }
            Node::Internal {
                children,
                child_bytes,
                child_lines,
                total_bytes,
                total_lines,
            } => {
                let mut acc = 0usize;
                let mut idx = children.len().saturating_sub(1);
                for (i, &cb) in child_bytes.iter().enumerate() {
                    if offset <= acc + cb || i + 1 == children.len() {
                        idx = i;
                        break;
                    }
                    acc += cb;
                }
                let local = offset.saturating_sub(acc);
                let split = children[idx].insert(local, s);
                if let Some(new_right) = split {
                    children.insert(idx + 1, new_right);
                }
                if children.len() > NODE_MAX {
                    let mid = children.len() / 2;
                    let right_children = children.split_off(mid);
                    // Refresh self counts.
                    child_bytes.clear();
                    child_lines.clear();
                    *total_bytes = 0;
                    *total_lines = 0;
                    for c in children.iter() {
                        let b = c.byte_len();
                        let l = c.newline_count();
                        child_bytes.push(b);
                        child_lines.push(l);
                        *total_bytes += b;
                        *total_lines += l;
                    }
                    return Some(Node::internal(right_children));
                }
                child_bytes.clear();
                child_lines.clear();
                *total_bytes = 0;
                *total_lines = 0;
                for c in children.iter() {
                    let b = c.byte_len();
                    let l = c.newline_count();
                    child_bytes.push(b);
                    child_lines.push(l);
                    *total_bytes += b;
                    *total_lines += l;
                }
                None
            }
        }
    }

    fn delete_range(&mut self, start: usize, end: usize) {
        if start >= end {
            return;
        }
        match self {
            Node::Leaf { text, newlines } => {
                let s = start.min(text.len());
                let e = end.min(text.len());
                if s < e {
                    let removed_nl = count_newlines(&text[s..e]);
                    text.replace_range(s..e, "");
                    *newlines -= removed_nl;
                }
            }
            Node::Internal { children, .. } => {
                let mut pos = 0usize;
                let mut i = 0usize;
                while i < children.len() {
                    let c_len = children[i].byte_len();
                    let c_end = pos + c_len;
                    if end <= pos {
                        break;
                    }
                    if start <= pos && end >= c_end {
                        // Entire child falls inside the deleted range.
                        children.remove(i);
                        pos = c_end;
                        continue;
                    }
                    if start < c_end && end > pos {
                        let local_s = start.saturating_sub(pos);
                        let local_e = end.saturating_sub(pos).min(c_len);
                        children[i].delete_range(local_s, local_e);
                        if children[i].byte_len() == 0 {
                            children.remove(i);
                            pos = c_end;
                            continue;
                        }
                    }
                    pos = c_end;
                    i += 1;
                }
                // Merge tiny adjacent leaves or undersized internal children.
                let mut j = 0;
                while j + 1 < children.len() {
                    let should_merge_leaves = matches!(
                        (&children[j], &children[j + 1]),
                        (Node::Leaf { text: a, .. }, Node::Leaf { text: b, .. })
                        if a.len() < LEAF_MIN && a.len() + b.len() <= LEAF_MAX
                    );
                    if should_merge_leaves {
                        let right = children.remove(j + 1);
                        if let (
                            Node::Leaf {
                                text: a,
                                newlines: an,
                            },
                            Node::Leaf {
                                text: b,
                                newlines: bn,
                            },
                        ) = (&mut children[j], right)
                        {
                            a.push_str(&b);
                            *an += bn;
                        }
                        continue;
                    }
                    let should_merge_internal = matches!(
                        (&children[j], &children[j + 1]),
                        (Node::Internal { children: a, .. }, Node::Internal { children: b, .. })
                        if a.len() < NODE_MIN && a.len() + b.len() <= NODE_MAX
                    );
                    if should_merge_internal {
                        let right = children.remove(j + 1);
                        if let (
                            Node::Internal { children: a, .. },
                            Node::Internal { children: b, .. },
                        ) = (&mut children[j], right)
                        {
                            a.extend(b);
                            children[j].refresh();
                        }
                        continue;
                    }
                    j += 1;
                }
                self.refresh();
            }
        }
    }

    fn collect_slice(&self, start: usize, end: usize, out: &mut String) {
        if start >= end {
            return;
        }
        match self {
            Node::Leaf { text, .. } => {
                let s = start.min(text.len());
                let e = end.min(text.len());
                if s < e {
                    out.push_str(&text[s..e]);
                }
            }
            Node::Internal {
                children,
                child_bytes,
                ..
            } => {
                let mut pos = 0usize;
                for (child, &cb) in children.iter().zip(child_bytes.iter()) {
                    let c_end = pos + cb;
                    if end <= pos {
                        break;
                    }
                    if start < c_end && end > pos {
                        let ls = start.saturating_sub(pos);
                        let le = end.saturating_sub(pos).min(cb);
                        child.collect_slice(ls, le, out);
                    }
                    pos = c_end;
                }
            }
        }
    }

    fn for_each_chunk(&self, f: &mut dyn FnMut(&str) -> bool) -> bool {
        match self {
            Node::Leaf { text, .. } => f(text),
            Node::Internal { children, .. } => {
                for c in children {
                    if !c.for_each_chunk(f) {
                        return false;
                    }
                }
                true
            }
        }
    }

    fn line_to_byte(&self, target_line: usize) -> usize {
        if target_line == 0 {
            return 0;
        }
        match self {
            Node::Leaf { text, .. } => {
                let mut seen = 0usize;
                for (i, &b) in text.as_bytes().iter().enumerate() {
                    if b == b'\n' {
                        seen += 1;
                        if seen == target_line {
                            return i + 1;
                        }
                    }
                }
                text.len()
            }
            Node::Internal {
                children,
                child_bytes,
                child_lines,
                ..
            } => {
                let mut lines_left = target_line;
                let mut byte_acc = 0usize;
                for ((child, &cb), &cl) in children
                    .iter()
                    .zip(child_bytes.iter())
                    .zip(child_lines.iter())
                {
                    if lines_left <= cl {
                        return byte_acc + child.line_to_byte(lines_left);
                    }
                    lines_left -= cl;
                    byte_acc += cb;
                }
                byte_acc
            }
        }
    }

    fn byte_to_line(&self, target_byte: usize) -> usize {
        match self {
            Node::Leaf { text, .. } => {
                let end = target_byte.min(text.len());
                text.as_bytes()[..end]
                    .iter()
                    .filter(|&&b| b == b'\n')
                    .count()
            }
            Node::Internal {
                children,
                child_bytes,
                child_lines,
                ..
            } => {
                let mut rem = target_byte;
                let mut line_acc = 0usize;
                for ((child, &cb), &cl) in children
                    .iter()
                    .zip(child_bytes.iter())
                    .zip(child_lines.iter())
                {
                    if rem <= cb {
                        return line_acc + child.byte_to_line(rem);
                    }
                    rem -= cb;
                    line_acc += cl;
                }
                line_acc
            }
        }
    }

    fn byte_at(&self, offset: usize) -> Option<u8> {
        match self {
            Node::Leaf { text, .. } => text.as_bytes().get(offset).copied(),
            Node::Internal {
                children,
                child_bytes,
                ..
            } => {
                let mut rem = offset;
                for (child, &cb) in children.iter().zip(child_bytes.iter()) {
                    if rem < cb {
                        return child.byte_at(rem);
                    }
                    rem -= cb;
                }
                None
            }
        }
    }

    fn is_char_boundary(&self, offset: usize) -> bool {
        if offset == 0 || offset == self.byte_len() {
            return true;
        }
        match self.byte_at(offset) {
            Some(b) => (b as i8) >= -0x40,
            None => false,
        }
    }
}

/// Chunked UTF-8 rope supporting fast random edits and line indexing.
#[derive(Clone, Debug)]
pub struct Rope {
    root: Node,
}

impl Default for Rope {
    fn default() -> Self {
        Self::new()
    }
}

impl Rope {
    /// Create an empty rope.
    pub fn new() -> Self {
        Self {
            root: Node::leaf(String::new()),
        }
    }

    /// Build a rope from a string slice in O(N) time.
    pub fn from_str_text(text: &str) -> Self {
        if text.len() <= LEAF_MAX {
            return Self {
                root: Node::leaf(String::from(text)),
            };
        }
        let mut level: Vec<Node> = Vec::with_capacity(text.len() / LEAF_TARGET + 1);
        let mut rest = text;
        while !rest.is_empty() {
            let cut = if rest.len() <= LEAF_MAX {
                rest.len()
            } else {
                split_point(rest, LEAF_TARGET)
            };
            level.push(Node::leaf(String::from(&rest[..cut])));
            rest = &rest[cut..];
        }
        while level.len() > 1 {
            let mut next = Vec::with_capacity(level.len().div_ceil(NODE_MAX));
            let mut iter = level.into_iter();
            loop {
                let mut group = Vec::with_capacity(NODE_MAX);
                for _ in 0..NODE_MAX {
                    if let Some(n) = iter.next() {
                        group.push(n);
                    } else {
                        break;
                    }
                }
                if group.is_empty() {
                    break;
                }
                next.push(Node::internal(group));
            }
            level = next;
        }
        Self {
            root: level.pop().unwrap_or_else(|| Node::leaf(String::new())),
        }
    }

    /// Total length in bytes.
    #[inline]
    pub fn len_bytes(&self) -> usize {
        self.root.byte_len()
    }

    /// True if the rope holds no bytes.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len_bytes() == 0
    }

    /// Number of lines (always at least 1).
    #[inline]
    pub fn line_count(&self) -> usize {
        self.root.newline_count() + 1
    }

    /// Byte offset where 0-based `line` starts.
    pub fn line_to_byte(&self, line: usize) -> usize {
        if line >= self.line_count() {
            return self.len_bytes();
        }
        self.root.line_to_byte(line)
    }

    /// 0-based line index containing `byte_offset`.
    pub fn byte_to_line(&self, byte_offset: usize) -> usize {
        self.root.byte_to_line(byte_offset.min(self.len_bytes()))
    }

    /// Byte range `[start, end)` of `line` excluding its trailing `\n`.
    pub fn line_range(&self, line: usize) -> (usize, usize) {
        let total = self.line_count();
        if line >= total {
            let len = self.len_bytes();
            return (len, len);
        }
        let start = self.line_to_byte(line);
        let next_start = if line + 1 < total {
            self.line_to_byte(line + 1)
        } else {
            self.len_bytes()
        };
        let end = if next_start > start && self.root.byte_at(next_start - 1) == Some(b'\n') {
            next_start - 1
        } else {
            next_start
        };
        (start, end)
    }

    /// Copy the text of 0-based `line` without its trailing `\n`.
    pub fn line_text(&self, line: usize) -> String {
        let (start, end) = self.line_range(line);
        self.slice(start, end)
    }

    /// Byte length of 0-based `line` without its trailing `\n`.
    pub fn line_len_bytes(&self, line: usize) -> usize {
        let (start, end) = self.line_range(line);
        end - start
    }

    /// Copy `[start..end)` into a `String`, clamping safely to char boundaries.
    pub fn slice(&self, start: usize, end: usize) -> String {
        let s = self.floor_char_boundary(start);
        let e = self.floor_char_boundary(end.max(s));
        let mut out = String::with_capacity(e - s);
        self.root.collect_slice(s, e, &mut out);
        out
    }

    /// Materialize the full text into a `String`.
    pub fn to_full_string(&self) -> String {
        self.slice(0, self.len_bytes())
    }

    /// Visit each leaf chunk in order until `f` returns `false`.
    pub fn for_each_chunk(&self, mut f: impl FnMut(&str) -> bool) {
        let _ = self.root.for_each_chunk(&mut f);
    }

    /// Byte at `offset`, or `None` if out of bounds.
    pub fn byte_at(&self, offset: usize) -> Option<u8> {
        self.root.byte_at(offset)
    }

    /// True if `offset` lies on a valid UTF-8 character boundary.
    pub fn is_char_boundary(&self, offset: usize) -> bool {
        offset <= self.len_bytes() && self.root.is_char_boundary(offset)
    }

    /// Snap `offset` down to the nearest valid UTF-8 character boundary.
    pub fn floor_char_boundary(&self, offset: usize) -> usize {
        let mut pos = offset.min(self.len_bytes());
        while pos > 0 && !self.root.is_char_boundary(pos) {
            pos -= 1;
        }
        pos
    }

    /// Byte offset of the character immediately before `offset`.
    pub fn prev_char_boundary(&self, offset: usize) -> usize {
        let mut pos = self.floor_char_boundary(offset);
        if pos == 0 {
            return 0;
        }
        pos -= 1;
        while pos > 0 && !self.root.is_char_boundary(pos) {
            pos -= 1;
        }
        pos
    }

    /// Byte offset of the character immediately after `offset`.
    pub fn next_char_boundary(&self, offset: usize) -> usize {
        let len = self.len_bytes();
        let mut pos = self.floor_char_boundary(offset);
        if pos >= len {
            return len;
        }
        pos += 1;
        while pos < len && !self.root.is_char_boundary(pos) {
            pos += 1;
        }
        pos
    }

    /// Character starting at `offset`, if any.
    pub fn char_at(&self, offset: usize) -> Option<char> {
        let pos = self.floor_char_boundary(offset);
        if pos >= self.len_bytes() {
            return None;
        }
        let end = self.next_char_boundary(pos);
        self.slice(pos, end).chars().next()
    }

    /// Insert valid UTF-8 text `s` at `offset` (snapped to a char boundary).
    pub fn insert(&mut self, offset: usize, s: &str) {
        if s.is_empty() {
            return;
        }
        let mut pos = self.floor_char_boundary(offset);
        // Insert large strings in chunks so no single leaf balloons temporarily.
        let mut rest = s;
        while !rest.is_empty() {
            let take = if rest.len() <= LEAF_TARGET {
                rest.len()
            } else {
                split_point(rest, LEAF_TARGET)
            };
            let piece = &rest[..take];
            if let Some(right) = self.root.insert(pos, piece) {
                let left = core::mem::replace(&mut self.root, Node::leaf(String::new()));
                self.root = Node::internal(vec![left, right]);
            }
            pos += piece.len();
            rest = &rest[take..];
        }
    }

    /// Delete `[start..end)` (snapped to char boundaries).
    pub fn delete(&mut self, start: usize, end: usize) {
        let s = self.floor_char_boundary(start);
        let e = self.floor_char_boundary(end);
        if s >= e {
            return;
        }
        self.root.delete_range(s, e);
        // Collapse single-child or empty internal roots.
        loop {
            match &mut self.root {
                Node::Internal { children, .. } if children.is_empty() => {
                    self.root = Node::leaf(String::new());
                    break;
                }
                Node::Internal { children, .. } if children.len() == 1 => {
                    if let Some(only) = children.pop() {
                        self.root = only;
                    }
                }
                _ => break,
            }
        }
    }

    /// True if the rope ends with `\n`.
    pub fn ends_with_newline(&self) -> bool {
        let len = self.len_bytes();
        len > 0 && self.byte_at(len - 1) == Some(b'\n')
    }
}

/// Classification of an edit for sensible undo grouping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditKind {
    /// Non-whitespace single character insertion.
    InsertWord,
    /// Space or tab insertion.
    InsertSpace,
    /// Single character backward or forward deletion.
    DeleteChar,
    /// Standalone edit that never merges with neighbours.
    Atomic,
}

/// One atomic text replacement inside an undo group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditOp {
    /// Byte offset where the change took place.
    pub offset: usize,
    /// Text removed at `offset`.
    pub deleted: String,
    /// Text inserted at `offset`.
    pub inserted: String,
}

impl EditOp {
    fn payload_bytes(&self) -> usize {
        self.deleted.len() + self.inserted.len()
    }
}

/// A grouped undo/redo entry.
#[derive(Clone, Debug)]
pub struct UndoGroup {
    /// Operations in forward chronological order.
    pub ops: Vec<EditOp>,
    /// Cursor byte offset before this group.
    pub before_cursor: usize,
    /// Selection anchor before this group.
    pub before_anchor: Option<usize>,
    /// Cursor byte offset after this group.
    pub after_cursor: usize,
    /// Selection anchor after this group.
    pub after_anchor: Option<usize>,
    /// Grouping classification.
    pub kind: EditKind,
    /// Timestamp in milliseconds when last updated.
    pub timestamp_ms: u64,
    /// Revision id before this group was applied.
    pub before_rev: u64,
    /// Revision id after this group was applied.
    pub after_rev: u64,
}

impl UndoGroup {
    fn payload_bytes(&self) -> usize {
        self.ops.iter().map(EditOp::payload_bytes).sum()
    }
}

/// Full text buffer combining a [`Rope`], line ending metadata and undo/redo history.
#[derive(Clone, Debug)]
pub struct TextBuffer {
    rope: Rope,
    line_ending: LineEnding,
    saved_line_ending: LineEnding,
    undo: Vec<UndoGroup>,
    redo: Vec<UndoGroup>,
    undo_bytes: usize,
    revision: u64,
    saved_revision: u64,
    next_rev_id: u64,
    /// Active compound transaction being assembled.
    active_tx: Option<UndoGroup>,
}

impl Default for TextBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl TextBuffer {
    /// Create an empty LF buffer.
    pub fn new() -> Self {
        Self {
            rope: Rope::new(),
            line_ending: LineEnding::Lf,
            saved_line_ending: LineEnding::Lf,
            undo: Vec::new(),
            redo: Vec::new(),
            undo_bytes: 0,
            revision: 0,
            saved_revision: 0,
            next_rev_id: 1,
            active_tx: None,
        }
    }

    /// Create a buffer from raw file text, detecting and normalizing CRLF/LF.
    pub fn from_raw_str(raw: &str) -> Self {
        let (normalized, line_ending) = normalize_newlines(raw);
        Self {
            rope: Rope::from_str_text(&normalized),
            line_ending,
            saved_line_ending: line_ending,
            undo: Vec::new(),
            redo: Vec::new(),
            undo_bytes: 0,
            revision: 0,
            saved_revision: 0,
            next_rev_id: 1,
            active_tx: None,
        }
    }

    /// Access the underlying rope.
    pub fn rope(&self) -> &Rope {
        &self.rope
    }

    /// Current line ending style.
    pub fn line_ending(&self) -> LineEnding {
        self.line_ending
    }

    /// Change the line ending style used when saving.
    pub fn set_line_ending(&mut self, style: LineEnding) {
        self.line_ending = style;
    }

    /// True if the buffer content or line ending differs from the last saved state.
    pub fn is_modified(&self) -> bool {
        self.revision != self.saved_revision || self.line_ending != self.saved_line_ending
    }

    /// Current monotonic revision identifier.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Mark the current revision and line ending style as saved on disk.
    pub fn mark_saved(&mut self) {
        self.saved_revision = self.revision;
        self.saved_line_ending = self.line_ending;
    }

    /// Force the buffer to appear modified (e.g. recovered from swap).
    pub fn mark_dirty(&mut self) {
        self.saved_revision = u64::MAX;
    }

    /// Total bytes in the normalized internal representation.
    pub fn len_bytes(&self) -> usize {
        self.rope.len_bytes()
    }

    /// True when empty.
    pub fn is_empty(&self) -> bool {
        self.rope.is_empty()
    }

    /// Number of lines (at least 1).
    pub fn line_count(&self) -> usize {
        self.rope.line_count()
    }

    /// Byte offset of start of 0-based `line`.
    pub fn line_to_byte(&self, line: usize) -> usize {
        self.rope.line_to_byte(line)
    }

    /// 0-based line containing `offset`.
    pub fn byte_to_line(&self, offset: usize) -> usize {
        self.rope.byte_to_line(offset)
    }

    /// Byte range `[start, end)` of `line` without trailing `\n`.
    pub fn line_range(&self, line: usize) -> (usize, usize) {
        self.rope.line_range(line)
    }

    /// Text of 0-based `line` without trailing `\n`.
    pub fn line_text(&self, line: usize) -> String {
        self.rope.line_text(line)
    }

    /// Copy `[start..end)` from the buffer.
    pub fn slice(&self, start: usize, end: usize) -> String {
        self.rope.slice(start, end)
    }

    /// Full text with `\n` line endings.
    pub fn to_string_lf(&self) -> String {
        self.rope.to_full_string()
    }

    /// Full text formatted with the buffer's line ending style for saving.
    pub fn to_bytes_for_save(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.len_bytes());
        self.write_chunks_for_save(|chunk| {
            out.extend_from_slice(chunk);
            true
        });
        out
    }

    /// Stream save bytes chunk-by-chunk, converting `\n` to `\r\n` when needed.
    pub fn write_chunks_for_save(&self, mut sink: impl FnMut(&[u8]) -> bool) -> bool {
        match self.line_ending {
            LineEnding::Lf => {
                let mut ok = true;
                self.rope.for_each_chunk(|chunk| {
                    ok = sink(chunk.as_bytes());
                    ok
                });
                ok
            }
            LineEnding::Crlf => {
                let mut ok = true;
                let mut scratch = Vec::with_capacity(LEAF_MAX + 256);
                self.rope.for_each_chunk(|chunk| {
                    scratch.clear();
                    for &b in chunk.as_bytes() {
                        if b == b'\n' {
                            scratch.push(b'\r');
                        }
                        scratch.push(b);
                    }
                    ok = sink(&scratch);
                    ok
                });
                ok
            }
        }
    }

    fn alloc_rev(&mut self) -> u64 {
        let r = self.next_rev_id;
        self.next_rev_id = self.next_rev_id.saturating_add(1);
        r
    }

    /// Begin a multi-operation compound undo group.
    pub fn begin_group(&mut self, cursor: usize, anchor: Option<usize>, now_ms: u64) {
        if self.active_tx.is_none() {
            self.active_tx = Some(UndoGroup {
                ops: Vec::new(),
                before_cursor: cursor,
                before_anchor: anchor,
                after_cursor: cursor,
                after_anchor: anchor,
                kind: EditKind::Atomic,
                timestamp_ms: now_ms,
                before_rev: self.revision,
                after_rev: self.revision,
            });
        }
    }

    /// Finish an active compound undo group and push it onto the undo stack.
    pub fn end_group(&mut self, cursor: usize, anchor: Option<usize>) {
        if let Some(mut tx) = self.active_tx.take() {
            if tx.ops.is_empty() {
                return;
            }
            tx.after_cursor = cursor;
            tx.after_anchor = anchor;
            tx.after_rev = self.revision;
            self.clear_redo();
            self.undo_bytes += tx.payload_bytes();
            self.undo.push(tx);
            self.trim_history();
        }
    }

    /// Replace `[start..end)` with `replacement` and record undo metadata.
    ///
    /// Returns the byte offset immediately after the inserted text.
    #[allow(clippy::too_many_arguments)]
    pub fn replace_range(
        &mut self,
        start: usize,
        end: usize,
        replacement: &str,
        kind: EditKind,
        before_cursor: usize,
        before_anchor: Option<usize>,
        after_cursor: usize,
        after_anchor: Option<usize>,
        now_ms: u64,
    ) -> usize {
        let s = self.rope.floor_char_boundary(start);
        let e = self.rope.floor_char_boundary(end.max(s));
        let deleted = if s < e {
            self.rope.slice(s, e)
        } else {
            String::new()
        };
        if deleted == replacement {
            return s + replacement.len();
        }
        if s < e {
            self.rope.delete(s, e);
        }
        if !replacement.is_empty() {
            self.rope.insert(s, replacement);
        }
        let prev_rev = self.revision;
        let new_rev = self.alloc_rev();
        self.revision = new_rev;

        let op = EditOp {
            offset: s,
            deleted,
            inserted: String::from(replacement),
        };

        if let Some(tx) = &mut self.active_tx {
            tx.ops.push(op);
            tx.after_cursor = after_cursor;
            tx.after_anchor = after_anchor;
            tx.after_rev = new_rev;
            return s + replacement.len();
        }

        self.clear_redo();

        let can_coalesce = self.undo.last().is_some_and(|last| {
            if last.after_rev == self.saved_revision {
                return false;
            }
            if now_ms.saturating_sub(last.timestamp_ms) > UNDO_GROUP_WINDOW_MS {
                return false;
            }
            match (last.kind, kind) {
                (EditKind::InsertWord, EditKind::InsertWord)
                | (EditKind::InsertSpace, EditKind::InsertSpace) => {
                    last.ops.last().is_some_and(|prev| {
                        prev.deleted.is_empty()
                            && op.deleted.is_empty()
                            && op.offset == prev.offset + prev.inserted.len()
                    })
                }
                (EditKind::DeleteChar, EditKind::DeleteChar) => {
                    last.ops.last().is_some_and(|prev| {
                        prev.inserted.is_empty()
                            && op.inserted.is_empty()
                            && (op.offset + op.deleted.len() == prev.offset
                                || op.offset == prev.offset)
                    })
                }
                _ => false,
            }
        });

        if can_coalesce && let Some(last) = self.undo.last_mut() {
            self.undo_bytes += op.payload_bytes();
            last.ops.push(op);
            last.after_cursor = after_cursor;
            last.after_anchor = after_anchor;
            last.timestamp_ms = now_ms;
            last.after_rev = new_rev;
            self.trim_history();
            return s + replacement.len();
        }

        let group = UndoGroup {
            ops: vec![op],
            before_cursor,
            before_anchor,
            after_cursor,
            after_anchor,
            kind,
            timestamp_ms: now_ms,
            before_rev: prev_rev,
            after_rev: new_rev,
        };
        self.undo_bytes += group.payload_bytes();
        self.undo.push(group);
        self.trim_history();
        s + replacement.len()
    }

    /// Undo the most recent group. Returns `(cursor, anchor)` to restore.
    pub fn undo(&mut self) -> Option<(usize, Option<usize>)> {
        let group = self.undo.pop()?;
        for op in group.ops.iter().rev() {
            if !op.inserted.is_empty() {
                self.rope.delete(op.offset, op.offset + op.inserted.len());
            }
            if !op.deleted.is_empty() {
                self.rope.insert(op.offset, &op.deleted);
            }
        }
        self.revision = group.before_rev;
        let state = (
            group.before_cursor.min(self.len_bytes()),
            group.before_anchor.map(|a| a.min(self.len_bytes())),
        );
        self.redo.push(group);
        Some(state)
    }

    /// Redo the most recently undone group. Returns `(cursor, anchor)` to restore.
    pub fn redo(&mut self) -> Option<(usize, Option<usize>)> {
        let group = self.redo.pop()?;
        for op in &group.ops {
            if !op.deleted.is_empty() {
                self.rope.delete(op.offset, op.offset + op.deleted.len());
            }
            if !op.inserted.is_empty() {
                self.rope.insert(op.offset, &op.inserted);
            }
        }
        self.revision = group.after_rev;
        let state = (
            group.after_cursor.min(self.len_bytes()),
            group.after_anchor.map(|a| a.min(self.len_bytes())),
        );
        self.undo.push(group);
        Some(state)
    }

    /// Number of available undo steps.
    pub fn undo_len(&self) -> usize {
        self.undo.len()
    }

    /// Number of available redo steps.
    pub fn redo_len(&self) -> usize {
        self.redo.len()
    }

    fn clear_redo(&mut self) {
        for g in self.redo.drain(..) {
            self.undo_bytes = self.undo_bytes.saturating_sub(g.payload_bytes());
        }
    }

    fn trim_history(&mut self) {
        while self.undo.len() > MAX_UNDO_GROUPS
            || (self.undo.len() > 1 && self.undo_bytes > MAX_UNDO_BYTES)
        {
            let removed = self.undo.remove(0);
            self.undo_bytes = self.undo_bytes.saturating_sub(removed.payload_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }
        fn range(&mut self, max: usize) -> usize {
            if max == 0 {
                0
            } else {
                (self.next() as usize) % max
            }
        }
    }

    fn char_boundaries(s: &str) -> Vec<usize> {
        let mut out: Vec<usize> = s.char_indices().map(|(i, _)| i).collect();
        out.push(s.len());
        out
    }

    #[test]
    fn fuzz_rope_against_string_model() {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        let alphabet = [
            "a",
            "b",
            " ",
            "\n",
            "xyz\n123",
            "é",
            "漢字",
            "😀",
            "\t",
            "line1\nline2\n",
        ];
        let mut rope = Rope::new();
        let mut model = String::new();

        for step in 0..1500 {
            let op = rng.range(100);
            if op < 55 || model.is_empty() {
                let bounds = char_boundaries(&model);
                let pos = bounds[rng.range(bounds.len())];
                let mut payload = String::new();
                let reps = if step % 97 == 0 {
                    // Stress multi-chunk inserts.
                    400
                } else {
                    1 + rng.range(4)
                };
                for _ in 0..reps {
                    payload.push_str(alphabet[rng.range(alphabet.len())]);
                }
                rope.insert(pos, &payload);
                model.insert_str(pos, &payload);
            } else {
                let bounds = char_boundaries(&model);
                let a = bounds[rng.range(bounds.len())];
                let b = bounds[rng.range(bounds.len())];
                let (s, e) = if a <= b { (a, b) } else { (b, a) };
                rope.delete(s, e);
                model.replace_range(s..e, "");
            }

            assert_eq!(rope.len_bytes(), model.len(), "step {step}");
            let expected_lines: Vec<&str> = model.split('\n').collect();
            assert_eq!(rope.line_count(), expected_lines.len(), "step {step}");

            if step % 15 == 0 {
                assert_eq!(rope.to_full_string(), model, "step {step}");
                let mut expected_byte = 0usize;
                for (li, line) in expected_lines.iter().enumerate() {
                    assert_eq!(
                        rope.line_to_byte(li),
                        expected_byte,
                        "line {li} step {step}"
                    );
                    assert_eq!(rope.line_text(li), *line, "line text {li} step {step}");
                    assert_eq!(rope.byte_to_line(expected_byte), li, "b2l {li} step {step}");
                    expected_byte += line.len() + 1;
                }
            }
        }
        assert_eq!(rope.to_full_string(), model);
    }

    #[test]
    fn line_endings_and_missing_final_newline_preserved() {
        for raw in ["", "hello", "hello\n", "a\r\nb\r\n", "a\r\nb", "\r\n", "\n"] {
            let buf = TextBuffer::from_raw_str(raw);
            assert_eq!(buf.to_bytes_for_save(), raw.as_bytes(), "raw={raw:?}");
        }
    }

    #[test]
    fn binary_detection_works() {
        assert!(!is_binary_bytes(b"hello world\n\t\r\n"));
        assert!(!is_binary_bytes("héllo 漢字\n".as_bytes()));
        assert!(is_binary_bytes(b"abc\x00def"));
        assert!(is_binary_bytes(&[0xFF, 0xFE, 0xFD]));
        assert!(is_binary_bytes(&[0x01; 64]));
    }

    #[test]
    fn undo_redo_grouping_and_clean_revision() {
        let mut buf = TextBuffer::new();
        assert!(!buf.is_modified());
        let mut pos = 0;
        for (i, ch) in "hello".chars().enumerate() {
            let mut s = [0u8; 4];
            let st = ch.encode_utf8(&mut s);
            pos = buf.replace_range(
                pos,
                pos,
                st,
                EditKind::InsertWord,
                pos,
                None,
                pos + st.len(),
                None,
                100 + i as u64 * 50,
            );
        }
        // Space breaks the word group.
        pos = buf.replace_range(
            pos,
            pos,
            " ",
            EditKind::InsertSpace,
            pos,
            None,
            pos + 1,
            None,
            400,
        );
        for (i, ch) in "world".chars().enumerate() {
            let mut s = [0u8; 4];
            let st = ch.encode_utf8(&mut s);
            pos = buf.replace_range(
                pos,
                pos,
                st,
                EditKind::InsertWord,
                pos,
                None,
                pos + st.len(),
                None,
                450 + i as u64 * 50,
            );
        }
        assert_eq!(buf.to_string_lf(), "hello world");
        assert_eq!(buf.undo_len(), 3);
        assert!(buf.is_modified());

        buf.undo();
        assert_eq!(buf.to_string_lf(), "hello ");
        buf.undo();
        assert_eq!(buf.to_string_lf(), "hello");
        buf.undo();
        assert_eq!(buf.to_string_lf(), "");
        assert!(!buf.is_modified());

        buf.redo();
        assert_eq!(buf.to_string_lf(), "hello");
        buf.redo();
        buf.redo();
        assert_eq!(buf.to_string_lf(), "hello world");
        assert!(buf.is_modified());
    }

    #[test]
    fn multibyte_char_boundaries_never_panic() {
        let mut rope = Rope::from_str_text("aé漢字b");
        assert_eq!(rope.floor_char_boundary(2), 1);
        assert_eq!(rope.next_char_boundary(1), 3);
        assert_eq!(rope.prev_char_boundary(3), 1);
        rope.insert(2, "!");
        assert_eq!(rope.to_full_string(), "a!é漢字b");
        rope.delete(2, 5);
        assert_eq!(rope.to_full_string(), "a!漢字b");
    }
}
