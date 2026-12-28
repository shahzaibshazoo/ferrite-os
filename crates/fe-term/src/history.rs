//! The scrollback.
//!
//! A line that leaves the screen is packed into one small byte string: runs of
//! equal style, each with the style written once and the text as UTF-8. Trailing
//! blanks are not stored. A plain text line costs its length plus three bytes.

use crate::cell::{Attrs, Cell, Color, Row, Style};
use crate::width::char_width;
use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::vec::Vec;

const HAS_FG: u8 = 1;
const HAS_BG: u8 = 2;
const HAS_UNDERLINE_COLOR: u8 = 4;
const HAS_ATTRS: u8 = 8;
const HAS_LINK: u8 = 16;

/// One packed line.
#[derive(Clone, Debug, Default)]
pub(crate) struct HistLine {
    data: Box<[u8]>,
    /// Columns taken by the stored text.
    pub width: u16,
    pub wrapped: bool,
    /// The last column was left blank for a wide character on the next line.
    pub leading_spacer: bool,
}

/// Packs lines. It keeps its buffer to avoid an allocation per line.
#[derive(Default)]
pub(crate) struct Packer {
    buf: Vec<u8>,
}

impl Packer {
    pub fn pack_row(&mut self, row: &Row) -> HistLine {
        let cells = &row.cells[..];
        debug_assert!(
            cells[row.extent..].iter().all(|c| *c == Cell::default()),
            "a row was written beyond the recorded extent"
        );
        let leading_spacer = cells.last().is_some_and(Cell::is_leading_spacer);
        let mut end = cells.len();
        if leading_spacer {
            end -= 1;
        } else if !row.wrapped {
            // A wrapped line keeps its blanks, they are part of the text.
            let blank = Cell::default();
            end = row.extent;
            while end > 0
                && cells[end - 1] == blank
                && (row.marks.is_empty() || row.marks(end - 1).count() == 0)
            {
                end -= 1;
            }
        }
        let mut line = if row.marks.is_empty() {
            self.pack(&cells[..end], |_| core::iter::empty())
        } else {
            self.pack(&cells[..end], |col| row.marks(col))
        };
        line.wrapped = row.wrapped;
        line.leading_spacer = leading_spacer;
        line
    }

    /// Pack cells. `marks` gives the combining marks of a column.
    pub fn pack<I: Iterator<Item = char>>(
        &mut self,
        cells: &[Cell],
        marks: impl Fn(usize) -> I,
    ) -> HistLine {
        self.buf.clear();
        let mut col = 0;
        while col < cells.len() {
            let style = cells[col].style.visual();
            self.header(style);
            let len_at = self.buf.len();
            self.buf.extend_from_slice(&[0, 0]);
            while col < cells.len() {
                let cell = &cells[col];
                if cell.style.visual() != style || self.buf.len() - len_at > 60_000 {
                    break;
                }
                if !cell.is_spacer() {
                    self.push_char(cell.ch);
                    for m in marks(col) {
                        self.push_char(m);
                    }
                }
                col += 1;
            }
            let len = (self.buf.len() - len_at - 2) as u16;
            self.buf[len_at..len_at + 2].copy_from_slice(&len.to_le_bytes());
        }
        HistLine {
            data: self.buf.as_slice().into(),
            width: cells.len() as u16,
            wrapped: false,
            leading_spacer: false,
        }
    }

    fn push_char(&mut self, c: char) {
        if c.is_ascii() {
            self.buf.push(c as u8);
        } else {
            let mut utf = [0; 4];
            self.buf
                .extend_from_slice(c.encode_utf8(&mut utf).as_bytes());
        }
    }

    fn header(&mut self, s: Style) {
        let mask_at = self.buf.len();
        self.buf.push(0);
        let mut mask = 0;
        for (color, bit) in [
            (s.fg, HAS_FG),
            (s.bg, HAS_BG),
            (s.underline_color, HAS_UNDERLINE_COLOR),
        ] {
            match color {
                Color::Default => continue,
                Color::Indexed(i) => self.buf.extend_from_slice(&[0, i]),
                Color::Rgb(r, g, b) => self.buf.extend_from_slice(&[1, r, g, b]),
            }
            mask |= bit;
        }
        if s.attrs != Attrs::default() {
            mask |= HAS_ATTRS;
            self.buf.extend_from_slice(&s.attrs.bits().to_le_bytes());
        }
        if s.link != 0 {
            mask |= HAS_LINK;
            self.buf.extend_from_slice(&s.link.to_le_bytes());
        }
        self.buf[mask_at] = mask;
    }
}

impl HistLine {
    /// Memory this line accounts for.
    fn cost(&self) -> usize {
        self.data.len() + size_of::<HistLine>()
    }

    /// Append the cells of this line. Marks are reported with the index in
    /// `cells` of the cell they belong to.
    pub fn unpack(&self, cells: &mut Vec<Cell>, mut mark: impl FnMut(usize, char)) {
        let first = cells.len();
        let mut d = &self.data[..];
        // The data was written by `Packer`, the checks only guard against bugs.
        while let Some((style, text, rest)) = split_run(d) {
            d = rest;
            for c in text.chars() {
                let width = char_width(c);
                if width == 0 {
                    if cells.len() > first {
                        let mut at = cells.len() - 1;
                        if cells[at].is_spacer() && at > first {
                            at -= 1;
                        }
                        mark(at, c);
                    }
                    continue;
                }
                let mut s = style;
                if width == 2 {
                    s.attrs.insert(Attrs::WIDE);
                    cells.push(Cell { ch: c, style: s });
                    s.attrs.remove(Attrs::WIDE);
                    s.attrs.insert(Attrs::SPACER);
                    cells.push(Cell { ch: ' ', style: s });
                } else {
                    cells.push(Cell { ch: c, style: s });
                }
            }
        }
    }

    /// Rebuild a row of `cols` columns.
    pub fn to_row(&self, cols: usize) -> Row {
        let mut row = Row::default();
        row.cells.reserve_exact(cols);
        let marks = &mut row.marks;
        self.unpack(&mut row.cells, |col, ch| {
            marks.push(crate::cell::Mark {
                col: col as u16,
                ch,
            })
        });
        row.extent = row.cells.len();
        row.resize(cols);
        if self.leading_spacer && self.width < cols as u16 {
            row.cells[cols - 1]
                .style
                .attrs
                .insert(Attrs::LEADING_SPACER);
            row.extent = cols;
        }
        row.wrapped = self.wrapped;
        row
    }
}

fn split_run(d: &[u8]) -> Option<(Style, &str, &[u8])> {
    let (&mask, mut d) = d.split_first()?;
    let mut style = Style::default();
    for (bit, slot) in [
        (HAS_FG, &mut style.fg),
        (HAS_BG, &mut style.bg),
        (HAS_UNDERLINE_COLOR, &mut style.underline_color),
    ] {
        if mask & bit == 0 {
            continue;
        }
        match *d {
            [0, i, ref rest @ ..] => {
                *slot = Color::Indexed(i);
                d = rest;
            }
            [1, r, g, b, ref rest @ ..] => {
                *slot = Color::Rgb(r, g, b);
                d = rest;
            }
            _ => return None,
        }
    }
    if mask & HAS_ATTRS != 0 {
        let (v, rest) = d.split_first_chunk::<2>()?;
        style.attrs = Attrs::from_bits(u16::from_le_bytes(*v));
        d = rest;
    }
    if mask & HAS_LINK != 0 {
        let (v, rest) = d.split_first_chunk::<4>()?;
        style.link = u32::from_le_bytes(*v);
        d = rest;
    }
    let (len, d) = d.split_first_chunk::<2>()?;
    let (text, rest) = d.split_at_checked(usize::from(u16::from_le_bytes(*len)))?;
    Some((style, core::str::from_utf8(text).ok()?, rest))
}

/// The lines above the screen, oldest first.
pub(crate) struct History {
    lines: VecDeque<HistLine>,
    bytes: usize,
    max_lines: usize,
    max_bytes: usize,
    /// Lines ever removed from the front. The line at index `i` has the
    /// permanent number `dropped + i`.
    pub dropped: u64,
}

impl History {
    pub fn new(max_lines: usize, max_bytes: usize) -> History {
        History {
            lines: VecDeque::new(),
            bytes: 0,
            max_lines,
            max_bytes,
            dropped: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.lines.len()
    }

    pub fn get(&self, i: usize) -> Option<&HistLine> {
        self.lines.get(i)
    }

    /// Bytes used by the stored lines.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Add a line at the bottom. Returns how many old lines had to go.
    pub fn push(&mut self, line: HistLine) -> usize {
        self.bytes += line.cost();
        self.lines.push_back(line);
        self.trim()
    }

    /// Mark the newest line as continuing on the next one, or not.
    pub fn set_last_wrapped(&mut self, wrapped: bool) {
        if let Some(line) = self.lines.back_mut() {
            line.wrapped = wrapped;
        }
    }

    fn trim(&mut self) -> usize {
        let mut n = 0;
        while self.lines.len() > self.max_lines || self.bytes > self.max_bytes {
            let Some(line) = self.lines.pop_front() else {
                break;
            };
            self.bytes -= line.cost();
            n += 1;
        }
        self.dropped += n as u64;
        n
    }

    /// Forget everything.
    pub fn clear(&mut self) {
        self.dropped += self.lines.len() as u64;
        self.lines = VecDeque::new();
        self.bytes = 0;
    }

    pub fn set_limits(&mut self, max_lines: usize, max_bytes: usize) -> usize {
        self.max_lines = max_lines;
        self.max_bytes = max_bytes;
        self.trim()
    }

    /// Take all lines out, for reflow. Give them back with `replace`.
    pub fn take(&mut self) -> VecDeque<HistLine> {
        self.bytes = 0;
        core::mem::take(&mut self.lines)
    }

    /// Put lines back and apply the limits. Returns how many were dropped.
    pub fn replace(&mut self, lines: VecDeque<HistLine>) -> usize {
        self.bytes = lines.iter().map(HistLine::cost).sum();
        self.lines = lines;
        self.trim()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_survives_packing() {
        let mut row = Row::new(10, Cell::default());
        let mut red = Style {
            fg: Color::Rgb(1, 2, 3),
            bg: Color::Indexed(200),
            underline_color: Color::Indexed(4),
            link: 77,
            ..Style::default()
        };
        red.attrs.insert(Attrs::BOLD);
        row.cells[0] = Cell {
            ch: 'a',
            style: red,
        };
        row.add_mark(0, '\u{301}');
        let mut wide = red;
        wide.attrs.insert(Attrs::WIDE);
        row.cells[1] = Cell {
            ch: '漢',
            style: wide,
        };
        let mut spacer = red;
        spacer.attrs.insert(Attrs::SPACER);
        row.cells[2] = Cell {
            ch: ' ',
            style: spacer,
        };
        row.add_mark(1, '\u{302}');
        row.cells[4] = Cell {
            ch: 'é',
            style: Style::default(),
        };
        row.touch(10);
        let line = Packer::default().pack_row(&row);
        assert_eq!(line.width, 5);
        assert_eq!(line.to_row(10), row);
    }

    #[test]
    fn plain_text_is_small() {
        let mut row = Row::new(80, Cell::default());
        for (cell, c) in row.cells.iter_mut().zip("hello".chars()) {
            cell.ch = c;
        }
        row.touch(5);
        let line = Packer::default().pack_row(&row);
        assert_eq!(line.data.len(), 5 + 3);
        let blank = Packer::default().pack_row(&Row::new(80, Cell::default()));
        assert_eq!(blank.data.len(), 0);
    }

    #[test]
    fn both_limits_hold() {
        let mut h = History::new(3, usize::MAX);
        for _ in 0..5 {
            h.push(HistLine::default());
        }
        assert_eq!((h.len(), h.dropped), (3, 2));
        let mut h = History::new(100, 2 * size_of::<HistLine>());
        for _ in 0..5 {
            h.push(HistLine::default());
        }
        assert_eq!((h.len(), h.dropped), (2, 3));
        h.clear();
        assert_eq!((h.len(), h.dropped, h.bytes()), (0, 5, 0));
    }
}
