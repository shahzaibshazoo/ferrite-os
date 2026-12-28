//! Selecting text and searching it.
//!
//! Positions use line numbers ([`Terminal::line_number`]), so a selection stays
//! on its text while output scrolls it into the scrollback.

use crate::cell::{Cell, Row};
use crate::terminal::Terminal;
use alloc::borrow::Cow;
use alloc::string::String;
use alloc::vec::Vec;
use core::ops::Range;

/// Most lines followed to find the ends of one wrapped line.
const MAX_WRAPPED: u64 = 10_000;

/// A cell on a numbered line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Point {
    /// Line number.
    pub line: u64,
    /// Column.
    pub col: usize,
}

/// How a selection grows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectMode {
    /// From one character to another, following the text.
    Char,
    /// Whole words.
    Word,
    /// Whole lines, including all parts of a wrapped line.
    Line,
    /// A rectangle.
    Block,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Selection {
    pub mode: SelectMode,
    /// Where the selection was started.
    pub anchor: Point,
    /// Where it has been dragged to.
    pub head: Point,
}

/// One search result, both ends included.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Match {
    /// First cell.
    pub start: Point,
    /// Last cell.
    pub end: Point,
}

/// Rows unpacked one at a time while walking over text.
struct Lines<'a> {
    term: &'a Terminal,
    cached: Option<(u64, Cow<'a, Row>)>,
}

impl<'a> Lines<'a> {
    fn new(term: &'a Terminal) -> Self {
        Lines { term, cached: None }
    }

    fn get(&mut self, number: u64) -> Option<&Row> {
        if self.cached.as_ref().is_none_or(|(n, _)| *n != number) {
            self.cached = Some((number, self.term.line(number)?));
        }
        self.cached.as_ref().map(|(_, row)| &**row)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Space,
    Word,
    Separator,
}

impl Terminal {
    /// Start a selection at a cell of the view, replacing any other. In
    /// [`SelectMode::Char`] the cell is selected at once, so a window normally
    /// calls this when the mouse starts to move with the button held.
    pub fn select_start(&mut self, row: usize, col: usize, mode: SelectMode) {
        let point = self.view_point(row, col);
        self.select_points(point, point, mode);
    }

    /// Move the far end of the selection to a cell of the view.
    pub fn select_extend(&mut self, row: usize, col: usize) {
        let head = self.view_point(row, col);
        if let Some(s) = self.selection {
            self.select_points(s.anchor, head, s.mode);
        }
    }

    /// Select between two positions.
    pub fn select_points(&mut self, mut anchor: Point, mut head: Point, mode: SelectMode) {
        anchor.col = anchor.col.min(self.cols - 1);
        head.col = head.col.min(self.cols - 1);
        self.selection = Some(Selection { mode, anchor, head });
        self.damage.mark_all();
    }

    /// Select everything that is kept.
    pub fn select_all(&mut self) {
        let lines = self.line_numbers();
        self.select_points(
            Point {
                line: lines.start,
                col: 0,
            },
            Point {
                line: lines.end - 1,
                col: self.cols - 1,
            },
            SelectMode::Char,
        );
    }

    /// Drop the selection.
    pub fn clear_selection(&mut self) {
        if self.selection.take().is_some() {
            self.damage.mark_all();
        }
    }

    fn view_point(&self, row: usize, col: usize) -> Point {
        Point {
            line: self.line_number(row.min(self.rows - 1)),
            col: col.min(self.cols - 1),
        }
    }

    /// The first and last selected cell, grown to words or lines. `None` if
    /// nothing is selected or the text is gone.
    pub fn selection_range(&self) -> Option<(Point, Point)> {
        let s = self.selection?;
        let lines = self.line_numbers();
        let (mut start, mut end) = (s.anchor.min(s.head), s.anchor.max(s.head));
        if end.line < lines.start || start.line >= lines.end {
            return None;
        }
        if start.line < lines.start {
            start = Point {
                line: lines.start,
                col: 0,
            };
        }
        if end.line >= lines.end {
            end = Point {
                line: lines.end - 1,
                col: self.cols - 1,
            };
        }
        match s.mode {
            SelectMode::Char => {
                let mut rows = Lines::new(self);
                start = whole_start(&mut rows, start);
                end = whole_end(&mut rows, end);
            }
            SelectMode::Word => {
                let mut rows = Lines::new(self);
                start = whole_start(&mut rows, start);
                start = self.word_start(&mut rows, start);
                end = whole_start(&mut rows, end);
                end = self.word_end(&mut rows, end);
                end = whole_end(&mut rows, end);
            }
            SelectMode::Line => {
                start = Point {
                    line: self.logical_start(start.line),
                    col: 0,
                };
                end = Point {
                    line: self.logical_end(end.line),
                    col: self.cols - 1,
                };
            }
            SelectMode::Block => {
                let cols = (
                    s.anchor.col.min(s.head.col),
                    s.anchor.col.max(s.head.col).min(self.cols - 1),
                );
                (start.col, end.col) = cols;
            }
        }
        Some((start, end))
    }

    /// The selected columns of a view row, for highlighting.
    pub fn selected_columns(&self, row: usize) -> Option<Range<usize>> {
        let (start, end) = self.selection_range()?;
        let line = self.line_number(row);
        if line < start.line || line > end.line {
            return None;
        }
        if self.selection?.mode == SelectMode::Block {
            return Some(start.col..end.col + 1);
        }
        let from = if line == start.line { start.col } else { 0 };
        let to = if line == end.line {
            end.col + 1
        } else {
            self.cols
        };
        Some(from..to)
    }

    /// The selected text. Wrapped lines are joined, other lines end with a line
    /// feed except the last one, and trailing blanks are left out.
    pub fn selection_text(&self) -> Option<String> {
        let (start, end) = self.selection_range()?;
        let block = self.selection?.mode == SelectMode::Block;
        let mut rows = Lines::new(self);
        let mut out = String::new();
        for line in start.line..=end.line {
            let Some(row) = rows.get(line) else { continue };
            let from = if block || line == start.line {
                start.col
            } else {
                0
            };
            let to = if block || line == end.line {
                end.col + 1
            } else {
                self.cols
            };
            let joined = !block && row.wrapped() && line < end.line;
            let before = out.len();
            // A block may cut a wide character in half, take it whole.
            let from = if row.cells().get(from).is_some_and(Cell::is_spacer) {
                from.saturating_sub(1)
            } else {
                from
            };
            row.push_text(from, to, &mut out);
            if !joined && row.blank_from(to) {
                let kept = out[before..].trim_end_matches(' ').len();
                out.truncate(before + kept);
            }
            if !joined && line < end.line {
                out.push('\n');
            }
        }
        Some(out)
    }

    fn logical_start(&self, mut line: u64) -> u64 {
        let first = self.line_numbers().start;
        let mut steps = 0;
        while line > first && steps < MAX_WRAPPED && self.line_wrapped(line - 1) {
            line -= 1;
            steps += 1;
        }
        line
    }

    fn logical_end(&self, mut line: u64) -> u64 {
        let end = self.line_numbers().end;
        let mut steps = 0;
        while line + 1 < end && steps < MAX_WRAPPED && self.line_wrapped(line) {
            line += 1;
            steps += 1;
        }
        line
    }

    fn class(&self, rows: &mut Lines<'_>, p: Point) -> Class {
        let Some(cell) = rows.get(p.line).and_then(|r| r.cells().get(p.col)) else {
            return Class::Space;
        };
        // A wide character that moved on leaves a blank that is not a space.
        if cell.is_leading_spacer() {
            Class::Word
        } else if cell.ch.is_whitespace() {
            Class::Space
        } else if self.config.word_separators.contains(cell.ch) {
            Class::Separator
        } else {
            Class::Word
        }
    }

    /// Walk left to where the word of `p` begins.
    fn word_start(&self, rows: &mut Lines<'_>, mut p: Point) -> Point {
        let class = self.class(rows, p);
        let first = self.line_numbers().start;
        if class == Class::Separator {
            return p;
        }
        for _ in 0..MAX_WRAPPED * 8 {
            let prev = if p.col > 0 {
                Point {
                    line: p.line,
                    col: p.col - 1,
                }
            } else if p.line > first && self.line_wrapped(p.line - 1) {
                Point {
                    line: p.line - 1,
                    col: self.cols - 1,
                }
            } else {
                break;
            };
            let prev_base = whole_start(rows, prev);
            if self.class(rows, prev_base) != class {
                break;
            }
            p = prev_base;
        }
        p
    }

    fn word_end(&self, rows: &mut Lines<'_>, mut p: Point) -> Point {
        let class = self.class(rows, p);
        let end = self.line_numbers().end;
        if class == Class::Separator {
            return p;
        }
        for _ in 0..MAX_WRAPPED * 8 {
            let after = whole_end(rows, p).col + 1;
            let next = if after < self.cols {
                Point {
                    line: p.line,
                    col: after,
                }
            } else if p.line + 1 < end && self.line_wrapped(p.line) {
                Point {
                    line: p.line + 1,
                    col: 0,
                }
            } else {
                break;
            };
            if self.class(rows, next) != class {
                break;
            }
            p = next;
        }
        p
    }

    /// Find `needle` in the scrollback and on the screen, or only on the screen
    /// while the alternate screen is shown. Matches go across wrapped lines,
    /// not across line breaks, and do not overlap. At most `limit` are
    /// returned, the newest ones, in reading order.
    pub fn search(&self, needle: &str, case_sensitive: bool, limit: usize) -> Vec<Match> {
        let fold = |c: char| {
            if case_sensitive {
                c
            } else {
                c.to_lowercase().next().unwrap_or(c)
            }
        };
        let needle: String = needle.chars().map(fold).collect();
        let mut found = Vec::new();
        if needle.is_empty() || limit == 0 {
            return found;
        }
        let mut rows = Lines::new(self);
        let lines = self.line_numbers();
        let mut text = String::new();
        // Where in `text` each character starts and which cell it is from.
        let mut places: Vec<(usize, Point)> = Vec::new();
        let mut line = lines.end;
        // From the newest line back, so that the limit keeps the newest.
        while line > lines.start && found.len() < limit {
            let last = line - 1;
            let mut first = last;
            while first > lines.start && last - first < MAX_WRAPPED && self.line_wrapped(first - 1)
            {
                first -= 1;
            }
            text.clear();
            places.clear();
            for number in first..=last {
                let Some(row) = rows.get(number) else {
                    continue;
                };
                for (col, cell) in row.cells().iter().enumerate() {
                    if cell.is_spacer() || cell.is_leading_spacer() {
                        continue;
                    }
                    let point = Point { line: number, col };
                    places.push((text.len(), point));
                    text.push(fold(cell.ch));
                    text.extend(row.marks(col).map(fold));
                }
            }
            text.truncate(text.trim_end_matches(' ').len());
            let cell_at = |offset: usize| {
                let i = places.partition_point(|&(start, _)| start <= offset);
                places[i.saturating_sub(1)].1
            };
            let here = found.len();
            for (at, m) in text.match_indices(&needle) {
                let start = cell_at(at);
                let end = whole_end(&mut rows, cell_at(at + m.len() - 1));
                found.push(Match { start, end });
            }
            found[here..].reverse();
            found.truncate(limit);
            line = first;
        }
        found.reverse();
        found
    }
}

/// The first cell of the character at `p`.
fn whole_start(rows: &mut Lines<'_>, mut p: Point) -> Point {
    let spacer = rows
        .get(p.line)
        .and_then(|r| r.cells().get(p.col))
        .is_some_and(Cell::is_spacer);
    if spacer {
        p.col = p.col.saturating_sub(1);
    }
    p
}

/// The last cell of the character at `p`.
fn whole_end(rows: &mut Lines<'_>, mut p: Point) -> Point {
    let wide = rows
        .get(p.line)
        .and_then(|r| r.cells().get(p.col))
        .is_some_and(Cell::is_wide);
    if wide {
        p.col += 1;
    }
    p
}
