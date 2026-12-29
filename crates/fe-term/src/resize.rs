//! Changing the size of the screen.
//!
//! The main screen and the scrollback are one long text. A new width wraps its
//! lines again, a new height moves the border between scrollback and screen.
//! The cursor, the saved cursor, the selection and a scrolled back view stay on
//! their text. The alternate screen is only cut or padded, its program redraws.

use crate::cell::{Attrs, Cell, Row};
use crate::history::{HistLine, Packer};
use crate::select::Point;
use crate::terminal::{Cursor, MAX_COLS, MAX_ROWS, Terminal, default_tabs};
use alloc::collections::VecDeque;
use alloc::vec::Vec;

/// A position to carry through the change: line index counted from the oldest
/// scrollback line, and column.
#[derive(Clone, Copy)]
struct Mark {
    line: usize,
    col: usize,
    /// The position is just after the column, as with a pending wrap.
    after: bool,
}

const CURSOR: usize = 0;
const SAVED: usize = 1;
const ANCHOR: usize = 2;
const HEAD: usize = 3;
const VIEW: usize = 4;
type Marks = [Option<Mark>; 5];

impl Terminal {
    /// Change the size. It is limited to the range 1 to [`MAX_ROWS`] by 1 to
    /// [`MAX_COLS`].
    pub fn resize(&mut self, rows: usize, cols: usize) {
        let rows = rows.clamp(1, MAX_ROWS);
        let cols = cols.clamp(1, MAX_COLS);
        if (rows, cols) == (self.rows, self.cols) {
            return;
        }
        if self.on_alt {
            self.resize_alternate(rows, cols);
            self.resize_main(rows, cols);
        } else {
            // The other screen is the alternate one here.
            for row in &mut self.other {
                row.resize(cols);
            }
            self.other
                .resize_with(rows, || Row::new(cols, Cell::default()));
            self.resize_main(rows, cols);
        }

        let mut tabs = core::mem::take(&mut self.tabs);
        tabs.truncate(cols);
        let from = tabs.len();
        tabs.extend(default_tabs(from, cols));
        self.tabs = tabs;

        (self.rows, self.cols) = (rows, cols);
        (self.top, self.bottom) = (0, rows - 1);
        for cursor in core::iter::once(&mut self.cursor)
            .chain(self.saved.iter_mut().flatten().map(|s| &mut s.cursor))
        {
            cursor.row = cursor.row.min(rows - 1);
            cursor.col = cursor.col.min(cols - 1);
            cursor.pending_wrap &= cursor.col == cols - 1;
        }
        self.modes.synchronized = false;
        self.last_motion = None;
        self.damage.resize(rows);
    }

    /// Cut or pad the alternate screen while it is shown.
    fn resize_alternate(&mut self, rows: usize, cols: usize) {
        // Lose lines at the top if the cursor would otherwise go off screen.
        let excess = (self.cursor.row + 1).saturating_sub(rows);
        self.grid.drain(..excess);
        self.cursor.row -= excess;
        for row in &mut self.grid {
            row.resize(cols);
        }
        self.grid
            .resize_with(rows, || Row::new(cols, Cell::default()));
        if cols != self.cols {
            self.cursor.pending_wrap = false;
        }
        self.selection = None;
    }

    fn resize_main(&mut self, rows: usize, cols: usize) {
        let (old_rows, old_cols, on_alt) = (self.rows, self.cols, self.on_alt);
        let history_len = self.history.len();
        let grid = if on_alt {
            &mut self.other
        } else {
            &mut self.grid
        };

        let mark = |c: Cursor| Mark {
            line: history_len + c.row,
            col: c.col,
            after: c.pending_wrap,
        };
        let mut marks: Marks = [None; 5];
        // While the alternate screen is shown, the cursor that matters here is
        // the one that leaving it will restore.
        let cursor = if on_alt {
            self.saved[0].map(|s| s.cursor)
        } else {
            Some(self.cursor)
        };
        marks[CURSOR] = cursor.map(mark);
        if !on_alt {
            marks[SAVED] = self.saved[0].map(|s| mark(s.cursor));
            let dropped = self.history.dropped;
            let point = |p: Point| {
                Some(Mark {
                    line: usize::try_from(p.line.checked_sub(dropped)?).ok()?,
                    col: p.col,
                    after: false,
                })
            };
            if let Some(s) = self.selection {
                marks[ANCHOR] = point(s.anchor);
                marks[HEAD] = point(s.head);
            }
            if self.view_offset > 0 {
                marks[VIEW] = Some(Mark {
                    line: history_len - self.view_offset,
                    col: 0,
                    after: false,
                });
            }
        }

        // Blank lines below the text and the cursor are not part of the text.
        let cursor_row = cursor.map_or(0, |c| c.row.min(old_rows - 1));
        let last_used = grid
            .iter()
            .rposition(|r| !r.is_untouched())
            .unwrap_or(0)
            .max(cursor_row);

        let mut lines = self.history.take();
        for row in grid.iter().take(last_used + 1) {
            lines.push_back(self.packer.pack_row(row));
        }
        if cols != old_cols {
            lines = rewrap(&mut self.packer, lines, old_cols, cols, &mut marks);
        }

        // Keep the blank space below the text as far as it still fits.
        let used = last_used + 1;
        let free = (old_rows - used).min(rows - used.min(rows));
        let mut top = (lines.len() + free).saturating_sub(rows);
        if let Some(c) = marks[CURSOR] {
            top = top.min(c.line);
        }
        top = top.min(lines.len());

        let mut screen = lines.split_off(top);
        let cut = screen.len() > rows;
        screen.truncate(rows);
        *grid = screen.iter().map(|l| l.to_row(cols)).collect();
        if cut && let Some(last) = grid.back_mut() {
            last.wrapped = false;
        }
        grid.resize_with(rows, || Row::new(cols, Cell::default()));
        let gone = self.history.replace(lines);
        let history_len = self.history.len();

        let to_cursor = |m: Mark| Cursor {
            row: m.line.saturating_sub(gone + history_len).min(rows - 1),
            col: m.col.min(cols - 1),
            pending_wrap: m.after,
        };
        if on_alt {
            if let (Some(saved), Some(m)) = (&mut self.saved[0], marks[CURSOR]) {
                saved.cursor = to_cursor(m);
            }
            self.view_offset = 0;
            return;
        }
        if let Some(m) = marks[CURSOR] {
            self.cursor = to_cursor(m);
        }
        if let (Some(saved), Some(m)) = (&mut self.saved[0], marks[SAVED]) {
            saved.cursor = to_cursor(m);
        }
        let dropped = self.history.dropped;
        let point = |m: Mark| Point {
            line: dropped + m.line.saturating_sub(gone) as u64,
            col: m.col.min(cols - 1),
        };
        match (&mut self.selection, marks[ANCHOR], marks[HEAD]) {
            (Some(s), Some(a), Some(h)) if a.line >= gone && h.line >= gone => {
                (s.anchor, s.head) = (point(a), point(h));
            }
            _ => self.selection = None,
        }
        self.view_offset = marks[VIEW].map_or(0, |m| {
            history_len.saturating_sub(m.line.saturating_sub(gone))
        });
    }
}

/// Wrap the lines to a new width and move the marks along.
fn rewrap(
    packer: &mut Packer,
    mut lines: VecDeque<HistLine>,
    old_cols: usize,
    cols: usize,
    marks: &mut Marks,
) -> VecDeque<HistLine> {
    let old_marks = *marks;
    let old_len = lines.len();
    let mut out = VecDeque::with_capacity(old_len);
    let mut cells: Vec<Cell> = Vec::new();
    let mut combining: Vec<(usize, char)> = Vec::new();
    let mut index = 0;
    while let Some(first) = lines.pop_front() {
        let here = |line: usize| old_marks.map(|m| m.filter(|m| m.line == line));

        // Most lines are short and whole: they need no work.
        if !first.wrapped && !first.leading_spacer && usize::from(first.width) <= cols {
            for (new, old) in marks.iter_mut().zip(here(index)) {
                if let Some(m) = old {
                    let at = m.col + usize::from(m.after);
                    *new = Some(Mark {
                        line: out.len(),
                        col: at.min(cols - 1),
                        after: at == cols && usize::from(first.width) == cols,
                    });
                }
            }
            out.push_back(first);
            index += 1;
            continue;
        }

        cells.clear();
        combining.clear();
        // Where each mark on this line is, counted in cells from its start.
        let mut offsets = [None; 5];
        let mut line = first;
        let wrapped = loop {
            let start = cells.len();
            line.unpack(&mut cells, |at, c| combining.push((at, c)));
            for (offset, m) in offsets.iter_mut().zip(here(index)) {
                if let Some(m) = m {
                    *offset = Some(start + m.col + usize::from(m.after));
                }
            }
            index += 1;
            if !line.wrapped {
                break false;
            }
            let Some(next) = lines.pop_front() else {
                break true;
            };
            // All but the last part of a wrapped line are full.
            let full = start + old_cols - usize::from(line.leading_spacer);
            if cells.len() < full {
                cells.resize(full, Cell::default());
            }
            line = next;
        };
        if cols < 2 {
            narrow(&mut cells, &mut combining, &mut offsets);
        }

        let first_out = out.len();
        let mut starts = Vec::new();
        let mut start = 0;
        loop {
            let mut end = start;
            while end < cells.len() {
                let width = if cells[end].is_wide() { 2 } else { 1 };
                if end - start + width > cols {
                    break;
                }
                end += width;
            }
            end = end.min(cells.len());
            starts.push(start);
            let last = end == cells.len();
            let mut packed = packer.pack(&cells[start..end], |col| {
                let at = start + col;
                let i = combining.partition_point(|m| m.0 < at);
                combining[i..]
                    .iter()
                    .take_while(move |m| m.0 == at)
                    .map(|m| m.1)
            });
            packed.wrapped = !last || wrapped;
            packed.leading_spacer = !last && end - start < cols;
            out.push_back(packed);
            if last {
                break;
            }
            start = end;
        }

        for (new, offset) in marks.iter_mut().zip(offsets) {
            if let Some(at) = offset {
                let part = starts.partition_point(|&s| s <= at).saturating_sub(1);
                let col = at - starts[part];
                let end = starts.get(part + 1).copied().unwrap_or(cells.len());
                *new = Some(Mark {
                    line: first_out + part,
                    col: col.min(cols - 1),
                    after: col == cols && end - starts[part] == cols,
                });
            }
        }
    }
    // Positions below the text keep their distance to its end.
    for (new, old) in marks.iter_mut().zip(old_marks) {
        if let Some(m) = old.filter(|m| m.line >= old_len) {
            *new = Some(Mark {
                line: out.len() + (m.line - old_len),
                col: m.col.min(cols - 1),
                after: false,
            });
        }
    }
    out
}

/// A screen of one column cannot show wide characters.
fn narrow(
    cells: &mut Vec<Cell>,
    combining: &mut Vec<(usize, char)>,
    offsets: &mut [Option<usize>; 5],
) {
    let old_len = cells.len();
    let mut map = Vec::with_capacity(old_len + 1);
    let mut kept = 0usize;
    for cell in cells.iter() {
        map.push(kept);
        if !cell.is_spacer() {
            kept += 1;
        }
    }
    map.push(kept);

    combining.retain_mut(|(at, _)| {
        if *at < old_len && !cells[*at].is_spacer() {
            *at = map[*at];
            true
        } else {
            false
        }
    });
    for offset in offsets.iter_mut().flatten() {
        let old = (*offset).min(old_len);
        *offset = if old < old_len && cells[old].is_spacer() {
            map[old].saturating_sub(1)
        } else {
            map[old]
        };
    }

    cells.retain(|c| !c.is_spacer());
    for cell in cells {
        if cell.is_wide() {
            cell.ch = char::REPLACEMENT_CHARACTER;
            cell.style.attrs.remove(Attrs::WIDE);
        }
    }
}
