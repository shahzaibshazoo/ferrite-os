//! What the window shows: the lines in view, the cursor and what changed.

use crate::cell::Row;
use crate::terminal::{CursorShape, Terminal};
use alloc::borrow::Cow;
use alloc::vec;
use alloc::vec::Vec;
use core::ops::Range;

/// The cursor as it has to be drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CursorView {
    /// Line in the view.
    pub row: usize,
    /// Column.
    pub col: usize,
    /// Shape chosen by the program or the default.
    pub shape: CursorShape,
    /// Whether it should blink.
    pub blinking: bool,
    /// It sits on a two column character and should cover both.
    pub wide: bool,
}

/// Lines of the screen that changed since they were last taken.
pub(crate) struct Damage {
    rows: Vec<bool>,
    all: bool,
    /// The cursor as of the last time damage was taken.
    cursor: Option<CursorView>,
}

impl Damage {
    pub fn new(rows: usize) -> Damage {
        Damage {
            rows: vec![false; rows],
            all: true,
            cursor: None,
        }
    }

    pub fn mark(&mut self, row: usize) {
        if let Some(r) = self.rows.get_mut(row) {
            *r = true;
        }
    }

    pub fn mark_range(&mut self, from: usize, to: usize) {
        let to = to.min(self.rows.len());
        if from < to {
            self.rows[from..to].fill(true);
        }
    }

    pub fn mark_all(&mut self) {
        self.all = true;
    }

    pub fn resize(&mut self, rows: usize) {
        self.rows.clear();
        self.rows.resize(rows, false);
        self.all = true;
        self.cursor = None;
    }
}

impl Terminal {
    /// Number of the line shown at the top of the view. Lines keep their number
    /// while they move up into the scrollback.
    pub(crate) fn view_top(&self) -> u64 {
        self.history.dropped + (self.history.len() - self.view_offset) as u64
    }

    /// The number of the line at view row `row`.
    pub fn line_number(&self, row: usize) -> u64 {
        self.view_top().saturating_add(row as u64)
    }

    /// Number of the oldest line that is still kept and of the newest one.
    pub fn line_numbers(&self) -> Range<u64> {
        let first = if self.on_alt {
            self.history.dropped + self.history.len() as u64
        } else {
            self.history.dropped
        };
        first..self.history.dropped + (self.history.len() + self.rows) as u64
    }

    /// The line with a number, `None` if it is gone or does not exist.
    pub fn line(&self, number: u64) -> Option<Cow<'_, Row>> {
        let i = usize::try_from(number.checked_sub(self.history.dropped)?).ok()?;
        match i.checked_sub(self.history.len()) {
            Some(r) => self.grid.get(r).map(Cow::Borrowed),
            None if self.on_alt => None,
            None => self.history.get(i).map(|l| Cow::Owned(l.to_row(self.cols))),
        }
    }

    /// Whether a line goes on in the next one, without unpacking it.
    pub(crate) fn line_wrapped(&self, number: u64) -> bool {
        let Some(i) = number.checked_sub(self.history.dropped) else {
            return false;
        };
        let i = usize::try_from(i).unwrap_or(usize::MAX);
        match i.checked_sub(self.history.len()) {
            Some(r) => self.grid.get(r).is_some_and(Row::wrapped),
            None => !self.on_alt && self.history.get(i).is_some_and(|l| l.wrapped),
        }
    }

    /// The line at view row `row`, 0 at the top. Panics if `row` is not below
    /// [`Terminal::rows`].
    pub fn view_row(&self, row: usize) -> Cow<'_, Row> {
        assert!(row < self.rows, "view row out of range");
        let i = self.history.len() - self.view_offset + row;
        match i.checked_sub(self.history.len()) {
            Some(r) => Cow::Borrowed(&self.grid[r]),
            None => Cow::Owned(
                self.history
                    .get(i)
                    .map(|l| l.to_row(self.cols))
                    .unwrap_or_default(),
            ),
        }
    }

    /// How many lines the view is scrolled back.
    pub fn view_offset(&self) -> usize {
        self.view_offset
    }

    /// Scroll the view by `lines`, positive towards older text. There is
    /// nothing to scroll on the alternate screen.
    pub fn scroll_view(&mut self, lines: isize) {
        let max = if self.on_alt { 0 } else { self.history.len() };
        let new = self.view_offset.saturating_add_signed(lines).min(max);
        if new != self.view_offset {
            self.view_offset = new;
            self.damage.mark_all();
        }
    }

    /// Show the newest lines again, as after a key press.
    pub fn scroll_to_bottom(&mut self) {
        if self.view_offset != 0 {
            self.view_offset = 0;
            self.damage.mark_all();
        }
    }

    /// Scroll so that the line with this number is in view, in the middle if
    /// the view has to move.
    pub fn scroll_to_line(&mut self, number: u64) {
        let top = self.view_top();
        if number >= top && number < top + self.rows as u64 {
            return;
        }
        let bottom_top = self.history.dropped + self.history.len() as u64;
        let want = number.saturating_sub(self.rows as u64 / 2);
        let offset = bottom_top.saturating_sub(want);
        let max = if self.on_alt { 0 } else { self.history.len() };
        self.view_offset = usize::try_from(offset).unwrap_or(max).min(max);
        self.damage.mark_all();
    }

    /// The cursor to draw, `None` if it is hidden or scrolled out of view.
    pub fn cursor(&self) -> Option<CursorView> {
        let row = self.cursor.row + self.view_offset;
        if !self.modes.cursor_visible || row >= self.rows {
            return None;
        }
        let cells = &self.grid[self.cursor.row].cells;
        let mut col = self.cursor.col;
        if col > 0 && cells[col].is_spacer() {
            col -= 1;
        }
        Some(CursorView {
            row,
            col,
            shape: self.cursor_shape,
            blinking: self.cursor_blink,
            wide: cells[col].is_wide(),
        })
    }

    /// True while the program asks not to draw (mode 2026). The window should
    /// call [`Terminal::end_synchronized_update`] if this lasts longer than
    /// about 150 ms, the terminal has no clock of its own.
    pub fn synchronized(&self) -> bool {
        self.modes.synchronized
    }

    /// Give up waiting for the end of a synchronized update.
    pub fn end_synchronized_update(&mut self) {
        self.modes.synchronized = false;
    }

    /// The view rows to draw again, as ranges in rising order, and forget them.
    /// Empty during a synchronized update.
    pub fn take_damage(&mut self) -> Vec<Range<usize>> {
        if self.modes.synchronized {
            return Vec::new();
        }
        let cursor = self.cursor();
        let old = core::mem::replace(&mut self.damage.cursor, cursor);
        let mut out: Vec<Range<usize>> = Vec::new();
        if self.damage.all {
            out.push(0..self.rows);
        } else {
            let offset = self.view_offset;
            let cursor_rows = if old != cursor {
                [old.map(|c| c.row), cursor.map(|c| c.row)]
            } else {
                [None, None]
            };
            for view in 0..self.rows {
                let changed = view >= offset && self.damage.rows[view - offset];
                if !changed && !cursor_rows.contains(&Some(view)) {
                    continue;
                }
                match out.last_mut() {
                    Some(last) if last.end == view => last.end += 1,
                    _ => out.push(view..view + 1),
                }
            }
        }
        self.damage.all = false;
        self.damage.rows.fill(false);
        out
    }
}
