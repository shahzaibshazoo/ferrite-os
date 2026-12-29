//! Operations on the screen: printing, moving, scrolling, erasing, switching
//! screens and reset.

use crate::cell::{Attrs, Cell, Row};
use crate::terminal::{Charset, Charsets, Cursor, Modes, SavedCursor, Terminal, default_tabs};
use crate::width::char_width;

/// What the line drawing set shows for the bytes 0x5F to 0x7E.
const GRAPHICS: [char; 32] = [
    ' ', '◆', '▒', '␉', '␌', '␍', '␊', '°', '±', '␤', '␋', '┘', '┐', '┌', '└', '┼', '⎺', '⎻', '─',
    '⎼', '⎽', '├', '┤', '┴', '┬', '│', '≤', '≥', 'π', '≠', '£', '·',
];

impl Terminal {
    /// The blank cell that erasing and scrolling leave: the current background.
    pub(crate) fn blank(&self) -> Cell {
        Cell::blank(self.pen.bg)
    }

    fn translate(&mut self, c: char) -> char {
        let set = self.charsets.single.take().unwrap_or(self.charsets.active);
        match (self.charsets.sets[set], c) {
            (Charset::Graphics, '\x5f'..='\x7e') => GRAPHICS[c as usize - 0x5f],
            (Charset::British, '#') => '£',
            _ => c,
        }
    }

    /// Print one character at the cursor.
    pub(crate) fn print_char(&mut self, c: char) {
        let mut c = self.translate(c);
        let mut width = char_width(c);
        if width == 0 {
            self.combine(c);
            return;
        }
        if width > self.cols {
            (c, width) = (char::REPLACEMENT_CHARACTER, 1);
        }
        self.last_char = Some(c);
        if self.cursor.pending_wrap && self.modes.autowrap {
            self.wrap();
        }
        if self.cursor.col + width > self.cols {
            if self.modes.autowrap {
                self.leave_last_column();
                self.wrap();
            } else {
                self.cursor.col = self.cols - width;
            }
        }
        let (r, col, cols) = (self.cursor.row, self.cursor.col, self.cols);
        let fill = self.blank();
        let insert = self.modes.insert;
        let mut style = self.pen;
        let row = &mut self.grid[r];
        if insert {
            row.insert_cells(col, width, cols, fill);
        }
        row.split(col);
        row.split(col + width);
        row.remove_marks(col, col + width);
        if width == 2 {
            style.attrs.insert(Attrs::WIDE);
            row.cells[col] = Cell { ch: c, style };
            style.attrs.remove(Attrs::WIDE);
            style.attrs.insert(Attrs::SPACER);
            row.cells[col + 1] = Cell { ch: ' ', style };
        } else {
            row.cells[col] = Cell { ch: c, style };
        }
        row.touch(col + width);
        self.damage.mark(r);
        self.advance(col + width);
    }

    /// A wide character does not fit into the last column. Text that is there
    /// stays, a blank is marked so that it does not count as a space.
    fn leave_last_column(&mut self) {
        let row = &mut self.grid[self.cursor.row];
        let col = self.cols - 1;
        if row.cells[col].ch == ' ' && !row.cells[col].is_spacer() && row.marks(col).count() == 0 {
            row.cells[col].style.attrs.insert(Attrs::LEADING_SPACER);
            row.touch(col + 1);
            self.damage.mark(self.cursor.row);
        }
    }

    /// Set the cursor after text that ends just before column `end`.
    fn advance(&mut self, end: usize) {
        if end >= self.cols {
            // Text in the last column ends the line until a wrap says otherwise.
            self.grid[self.cursor.row].wrapped = false;
            self.cursor.col = self.cols - 1;
            self.cursor.pending_wrap = true;
        } else {
            self.cursor.col = end;
            self.cursor.pending_wrap = false;
        }
    }

    /// Print a run of printable ASCII bytes, the common case.
    pub(crate) fn print_run(&mut self, mut run: &[u8]) {
        if !self.charsets.is_plain() || self.modes.insert {
            for &b in run {
                self.print_char(char::from(b));
            }
            return;
        }
        if let Some(&last) = run.last() {
            self.last_char = Some(char::from(last));
        }
        while !run.is_empty() {
            if self.cursor.pending_wrap {
                if self.modes.autowrap {
                    self.wrap();
                } else {
                    // Everything left lands on the last column.
                    run = &run[run.len() - 1..];
                }
            }
            let (r, col) = (self.cursor.row, self.cursor.col);
            let n = run.len().min(self.cols - col);
            let style = self.pen;
            let row = &mut self.grid[r];
            row.split(col);
            row.split(col + n);
            row.remove_marks(col, col + n);
            for (cell, &b) in row.cells[col..col + n].iter_mut().zip(run) {
                *cell = Cell {
                    ch: char::from(b),
                    style,
                };
            }
            row.touch(col + n);
            self.damage.mark(r);
            run = &run[n..];
            self.advance(col + n);
        }
    }

    /// Put a zero width character on the one before the cursor.
    fn combine(&mut self, c: char) {
        // Format characters that only steer layout are not worth keeping,
        // apart from the joiners and selectors that change emoji.
        if matches!(c, '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{feff}') {
            return;
        }
        let Cursor {
            row: r,
            col,
            pending_wrap,
        } = self.cursor;
        let mut col = if pending_wrap {
            col
        } else if col > 0 {
            col - 1
        } else {
            return;
        };
        let row = &mut self.grid[r];
        if row.cells[col].is_spacer() && col > 0 {
            col -= 1;
        }
        row.add_mark(col, c);
        self.damage.mark(r);
    }

    /// Repeat the last printed character.
    pub(crate) fn repeat(&mut self, n: usize) {
        if let Some(c) = self.last_char {
            // Bounded so that a few bytes cannot keep the terminal busy.
            let n = n.min(self.cols * self.rows.min(4));
            // The character has been through the character set already.
            let charsets = core::mem::take(&mut self.charsets);
            for _ in 0..n {
                self.print_char(c);
            }
            self.charsets = charsets;
        }
    }

    /// Go to the next line because the text reached the right edge.
    fn wrap(&mut self) {
        let before = self.cursor.row;
        let scrolled = self.index();
        if self.cursor.row == before + 1 {
            self.grid[before].wrapped = true;
        } else if scrolled {
            // The line moved up by one, or out of the screen.
            if before > self.top {
                self.grid[before - 1].wrapped = true;
            } else if self.top == 0 && !self.on_alt {
                self.history.set_last_wrapped(true);
            }
        }
        self.cursor.col = 0;
        self.cursor.pending_wrap = false;
    }

    /// Line feed without carriage return. True if the region scrolled.
    pub(crate) fn index(&mut self) -> bool {
        self.cursor.pending_wrap = false;
        if self.cursor.row == self.bottom {
            self.scroll_up(self.top, self.bottom, 1, true);
            true
        } else {
            if self.cursor.row + 1 < self.rows {
                self.cursor.row += 1;
            }
            false
        }
    }

    pub(crate) fn reverse_index(&mut self) {
        self.cursor.pending_wrap = false;
        if self.cursor.row == self.top {
            self.scroll_down(self.top, self.bottom, 1);
        } else {
            self.cursor.row = self.cursor.row.saturating_sub(1);
        }
    }

    /// The line `r` no longer follows the one before it.
    fn unwrap_before(&mut self, r: usize) {
        if r > 0 {
            self.grid[r - 1].wrapped = false;
        } else if !self.on_alt {
            self.history.set_last_wrapped(false);
        }
    }

    /// Move the lines `top..=bottom` up by `n`, blank lines come in at the
    /// bottom. With `keep`, lines that leave the top of the screen go to the
    /// scrollback.
    pub(crate) fn scroll_up(&mut self, top: usize, bottom: usize, n: usize, keep: bool) {
        let n = n.min(bottom + 1 - top);
        if n == 0 {
            return;
        }
        let keep = keep && top == 0 && !self.on_alt;
        if !keep {
            self.unwrap_before(top);
        } else if bottom + 1 < self.rows {
            // The lines below the region get new numbers, so a selection on
            // them would no longer point at its text.
            self.clear_selection();
        }
        let (fill, cols) = (self.blank(), self.cols);
        for _ in 0..n {
            if keep {
                let line = self.packer.pack_row(&self.grid[top]);
                self.keep_line(line);
            }
            let full = top == 0 && bottom + 1 == self.rows;
            let row = if full {
                self.grid.pop_front()
            } else {
                self.grid.remove(top)
            };
            let mut row = row.unwrap_or_default();
            row.reset(cols, fill);
            if full {
                self.grid.push_back(row);
            } else {
                self.grid.insert(bottom, row);
            }
        }
        // Lines below the region did not move, so nothing continues into them.
        if bottom + 1 < self.rows && bottom >= top + n {
            self.grid[bottom - n].wrapped = false;
        }
        self.damage.mark_range(top, bottom + 1);
    }

    fn keep_line(&mut self, line: crate::history::HistLine) {
        let dropped = self.history.push(line);
        // A view that is scrolled back stays on the same text.
        if self.view_offset > 0 {
            self.view_offset += 1;
        }
        if dropped > 0 && self.view_offset > self.history.len() {
            self.view_offset = self.history.len();
            self.damage.mark_all();
        }
    }

    /// Move the lines `top..=bottom` down by `n`, blank lines come in at the top.
    pub(crate) fn scroll_down(&mut self, top: usize, bottom: usize, n: usize) {
        let n = n.min(bottom + 1 - top);
        if n == 0 {
            return;
        }
        self.unwrap_before(top);
        let (fill, cols) = (self.blank(), self.cols);
        for _ in 0..n {
            let mut row = self.grid.remove(bottom).unwrap_or_default();
            row.reset(cols, fill);
            self.grid.insert(top, row);
        }
        self.grid[bottom].wrapped = false;
        self.damage.mark_range(top, bottom + 1);
    }

    pub(crate) fn carriage_return(&mut self) {
        self.cursor.col = 0;
        self.cursor.pending_wrap = false;
    }

    pub(crate) fn backspace(&mut self) {
        let reverse = self.modes.reverse_wrap && self.modes.autowrap;
        if self.cursor.pending_wrap {
            self.cursor.pending_wrap = false;
            if !reverse {
                self.cursor.col = self.cursor.col.saturating_sub(1);
            }
        } else if self.cursor.col > 0 {
            self.cursor.col -= 1;
        } else if reverse && self.cursor.row > 0 && self.grid[self.cursor.row - 1].wrapped {
            self.cursor.row -= 1;
            self.cursor.col = self.cols - 1;
        }
    }

    /// Move to the `n`th next tab stop, or the last column.
    pub(crate) fn tab(&mut self, n: usize) {
        if self.cursor.pending_wrap {
            return;
        }
        for _ in 0..n.min(self.cols) {
            let next = (self.cursor.col + 1..self.cols).find(|&c| self.tabs[c]);
            self.cursor.col = next.unwrap_or(self.cols - 1);
        }
    }

    pub(crate) fn back_tab(&mut self, n: usize) {
        for _ in 0..n.min(self.cols) {
            let prev = (0..self.cursor.col).rev().find(|&c| self.tabs[c]);
            self.cursor.col = prev.unwrap_or(0);
        }
        self.cursor.pending_wrap = false;
    }

    /// Move up, stopping at the top margin if the cursor is below it.
    pub(crate) fn up(&mut self, n: usize) {
        let limit = if self.cursor.row >= self.top {
            self.top
        } else {
            0
        };
        self.cursor.row = self.cursor.row.saturating_sub(n).max(limit);
        self.cursor.pending_wrap = false;
    }

    /// Move down, stopping at the bottom margin if the cursor is above it.
    pub(crate) fn down(&mut self, n: usize) {
        let limit = if self.cursor.row <= self.bottom {
            self.bottom
        } else {
            self.rows - 1
        };
        self.cursor.row = self.cursor.row.saturating_add(n).min(limit);
        self.cursor.pending_wrap = false;
    }

    pub(crate) fn right(&mut self, n: usize) {
        self.cursor.col = self.cursor.col.saturating_add(n).min(self.cols - 1);
        self.cursor.pending_wrap = false;
    }

    pub(crate) fn left(&mut self, n: usize) {
        if n == 0 {
            return;
        }
        // The first step only leaves the pending wrap state, like backspace.
        self.backspace();
        if self.modes.reverse_wrap && self.modes.autowrap {
            for _ in 1..n.min(self.cols * 2) {
                self.backspace();
            }
        } else {
            self.cursor.col = self.cursor.col.saturating_sub(n - 1);
        }
    }

    pub(crate) fn set_col(&mut self, col: usize) {
        self.cursor.col = col.min(self.cols - 1);
        self.cursor.pending_wrap = false;
    }

    /// Set the row as programs count it: from the top margin in origin mode.
    pub(crate) fn set_row(&mut self, row: usize) {
        self.cursor.row = if self.modes.origin {
            self.top.saturating_add(row).min(self.bottom)
        } else {
            row.min(self.rows - 1)
        };
        self.cursor.pending_wrap = false;
    }

    pub(crate) fn goto(&mut self, row: usize, col: usize) {
        self.set_row(row);
        self.set_col(col);
    }

    pub(crate) fn set_margins(&mut self, top: usize, bottom: usize) {
        let bottom = bottom.min(self.rows - 1);
        if top < bottom {
            (self.top, self.bottom) = (top, bottom);
            self.goto(0, 0);
        }
    }

    /// Erase the columns `from..to` of line `r`. With `selective`, protected
    /// cells stay.
    fn erase_cells(&mut self, r: usize, from: usize, to: usize, selective: bool) {
        let fill = self.blank();
        let cols = self.cols;
        let row = &mut self.grid[r];
        if selective {
            let end = to.min(cols);
            let can_split = |row: &Row, c: usize| {
                c > 0
                    && c < row.cells.len()
                    && row.cells[c].is_spacer()
                    && !row.cells[c].style.attrs.contains(Attrs::PROTECTED)
                    && !row.cells[c - 1].style.attrs.contains(Attrs::PROTECTED)
            };
            if can_split(row, from) {
                row.split(from);
            }
            if can_split(row, end) {
                row.split(end);
            }
            for col in from..end {
                if !row.cells[col].style.attrs.contains(Attrs::PROTECTED) {
                    row.cells[col] = fill;
                    row.remove_marks(col, col + 1);
                    row.touch(col + 1);
                }
            }
        } else {
            row.fill(from, to, fill);
        }
        if to >= cols {
            row.wrapped = false;
        }
        if from == 0 && to >= cols {
            self.unwrap_before(r);
        }
        self.damage.mark(r);
    }

    /// Erase in line: 0 to the end, 1 from the start, 2 all of it.
    pub(crate) fn erase_line(&mut self, mode: u16, selective: bool) {
        let Cursor { row, col, .. } = self.cursor;
        let (from, to) = match mode {
            0 => (col, self.cols),
            1 => (0, col + 1),
            2 => (0, self.cols),
            _ => return,
        };
        self.cursor.pending_wrap = false;
        self.erase_cells(row, from, to, selective);
    }

    /// Erase in display: 0 below, 1 above, 2 all, 3 the scrollback.
    pub(crate) fn erase_display(&mut self, mode: u16, selective: bool) {
        let row = self.cursor.row;
        let rows = match mode {
            0 => {
                self.erase_line(0, selective);
                row + 1..self.rows
            }
            1 => {
                self.erase_line(1, selective);
                0..row
            }
            2 => 0..self.rows,
            3 => {
                self.clear_history();
                return;
            }
            _ => return,
        };
        self.cursor.pending_wrap = false;
        for r in rows {
            self.erase_cells(r, 0, self.cols, selective);
        }
    }

    /// Forget the scrollback.
    pub fn clear_history(&mut self) {
        if self.history.len() == 0 {
            return;
        }
        self.history.clear();
        self.view_offset = 0;
        self.selection = None;
        self.damage.mark_all();
    }

    pub(crate) fn erase_chars(&mut self, n: usize) {
        let Cursor { row, col, .. } = self.cursor;
        self.cursor.pending_wrap = false;
        self.erase_cells(row, col, col.saturating_add(n), false);
    }

    pub(crate) fn insert_chars(&mut self, n: usize) {
        let (fill, cols) = (self.blank(), self.cols);
        let Cursor { row, col, .. } = self.cursor;
        self.cursor.pending_wrap = false;
        self.grid[row].insert_cells(col, n, cols, fill);
        self.grid[row].wrapped = false;
        self.damage.mark(row);
    }

    pub(crate) fn delete_chars(&mut self, n: usize) {
        let (fill, cols) = (self.blank(), self.cols);
        let Cursor { row, col, .. } = self.cursor;
        self.cursor.pending_wrap = false;
        self.grid[row].delete_cells(col, n, cols, fill);
        self.grid[row].wrapped = false;
        self.damage.mark(row);
    }

    pub(crate) fn insert_lines(&mut self, n: usize) {
        if (self.top..=self.bottom).contains(&self.cursor.row) {
            self.scroll_down(self.cursor.row, self.bottom, n);
            self.carriage_return();
        }
    }

    pub(crate) fn delete_lines(&mut self, n: usize) {
        if (self.top..=self.bottom).contains(&self.cursor.row) {
            self.scroll_up(self.cursor.row, self.bottom, n, false);
            self.carriage_return();
        }
    }

    /// Shift every line of the scroll region sideways, from column `col` on.
    pub(crate) fn shift_region(&mut self, col: usize, n: usize, insert: bool) {
        let (fill, cols) = (self.blank(), self.cols);
        for r in self.top..=self.bottom {
            let row = &mut self.grid[r];
            if insert {
                row.insert_cells(col, n, cols, fill);
            } else {
                row.delete_cells(col, n, cols, fill);
            }
            row.wrapped = false;
        }
        self.damage.mark_range(self.top, self.bottom + 1);
    }

    /// DECALN: fill the screen with E to check the alignment.
    pub(crate) fn alignment_test(&mut self) {
        (self.top, self.bottom) = (0, self.rows - 1);
        self.cursor = Cursor::default();
        let cols = self.cols;
        for row in &mut self.grid {
            row.reset(
                cols,
                Cell {
                    ch: 'E',
                    ..Cell::default()
                },
            );
        }
        self.damage.mark_all();
    }

    pub(crate) fn save_cursor(&mut self) {
        self.saved[usize::from(self.on_alt)] = Some(SavedCursor {
            cursor: self.cursor,
            pen: self.pen,
            charsets: self.charsets,
            origin: self.modes.origin,
        });
    }

    pub(crate) fn restore_cursor(&mut self) {
        let s = self.saved[usize::from(self.on_alt)].unwrap_or_default();
        // The hyperlink is not part of the saved attributes.
        let link = self.pen.link;
        self.pen = s.pen;
        self.pen.link = link;
        self.charsets = s.charsets;
        self.modes.origin = s.origin;
        self.cursor = s.cursor;
        self.cursor.row = self.cursor.row.min(self.rows - 1);
        self.cursor.col = self.cursor.col.min(self.cols - 1);
        self.cursor.pending_wrap &= self.cursor.col == self.cols - 1;
    }

    /// Show the alternate screen or go back to the main one.
    pub(crate) fn switch_screen(&mut self, alt: bool) {
        if alt == self.on_alt {
            return;
        }
        core::mem::swap(&mut self.grid, &mut self.other);
        self.on_alt = alt;
        self.view_offset = 0;
        self.selection = None;
        self.damage.mark_all();
    }

    /// Blank the whole screen being shown.
    pub(crate) fn clear_screen(&mut self) {
        let (fill, cols) = (self.blank(), self.cols);
        for row in &mut self.grid {
            row.reset(cols, fill);
        }
        self.damage.mark_all();
    }

    /// DECSTR: modes and attributes back to the start, the screen stays.
    pub(crate) fn soft_reset(&mut self) {
        let keep = self.modes;
        self.modes = Modes {
            // Not part of a soft reset.
            bracketed_paste: keep.bracketed_paste,
            focus_events: keep.focus_events,
            mouse: keep.mouse,
            sgr_mouse: keep.sgr_mouse,
            alternate_scroll: keep.alternate_scroll,
            reverse_screen: keep.reverse_screen,
            newline: keep.newline,
            synchronized: keep.synchronized,
            ..Modes::new(&self.config)
        };
        (self.top, self.bottom) = (0, self.rows - 1);
        self.pen = Default::default();
        self.charsets = Charsets::default();
        self.saved[usize::from(self.on_alt)] = None;
        self.cursor.pending_wrap = false;
        self.damage.mark(self.cursor.row);
    }

    /// RIS: everything back to the start, also a sequence that has only partly
    /// arrived. The scrollback stays.
    pub fn reset(&mut self) {
        self.parser = Default::default();
        self.switch_screen(false);
        self.pen = Default::default();
        self.modes = Modes::new(&self.config);
        self.cursor = Cursor::default();
        self.charsets = Charsets::default();
        self.saved = [None; 2];
        (self.top, self.bottom) = (0, self.rows - 1);
        self.tabs = default_tabs(0, self.cols);
        self.cursor_shape = self.config.cursor_shape;
        self.cursor_blink = self.config.cursor_blink;
        self.palette = self.base_palette.clone();
        self.title.clear();
        self.title_stack.clear();
        self.cwd = None;
        self.last_char = None;
        self.last_motion = None;
        self.selection = None;
        self.view_offset = 0;
        self.clear_screen();
        let cols = self.cols;
        self.other = (0..self.rows)
            .map(|_| Row::new(cols, Cell::default()))
            .collect();
        self.history.set_last_wrapped(false);
        self.event(crate::Event::Title(Default::default()));
        self.event(crate::Event::ColorsChanged);
    }
}
