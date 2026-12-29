//! Cells, styles and rows of the screen.

use alloc::string::String;
use alloc::vec::Vec;

/// Most combining marks kept on one cell. More are dropped, so that a hostile
/// stream of marks cannot use unbounded memory.
pub(crate) const MAX_MARKS: usize = 8;

/// A colour as a program asked for it. [`crate::Palette`] turns it into RGB.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Color {
    /// The default foreground or background of the theme.
    #[default]
    Default,
    /// One of the 256 palette entries.
    Indexed(u8),
    /// A true colour given as red, green and blue.
    Rgb(u8, u8, u8),
}

/// Kind of underline.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Underline {
    /// No underline.
    #[default]
    None,
    /// One straight line.
    Single,
    /// Two straight lines.
    Double,
    /// A wavy line, used for spelling and compiler errors.
    Curly,
    /// A dotted line.
    Dotted,
    /// A dashed line.
    Dashed,
}

/// Set of text attributes and cell flags.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Attrs(u16);

impl Attrs {
    /// Bold or increased intensity.
    pub const BOLD: Attrs = Attrs(1);
    /// Faint.
    pub const DIM: Attrs = Attrs(1 << 1);
    /// Italic.
    pub const ITALIC: Attrs = Attrs(1 << 2);
    /// Blinking text.
    pub const BLINK: Attrs = Attrs(1 << 3);
    /// Foreground and background swapped.
    pub const INVERSE: Attrs = Attrs(1 << 4);
    /// Invisible text.
    pub const HIDDEN: Attrs = Attrs(1 << 5);
    /// Struck through.
    pub const STRIKE: Attrs = Attrs(1 << 6);
    /// Not erased by the selective erase functions.
    pub const PROTECTED: Attrs = Attrs(1 << 7);
    /// First column of a character that takes two columns.
    pub const WIDE: Attrs = Attrs(1 << 8);
    /// Second column of a wide character. It has no content of its own.
    pub const SPACER: Attrs = Attrs(1 << 9);
    /// Blank last column left over because a wide character moved to the next line.
    pub const LEADING_SPACER: Attrs = Attrs(1 << 10);

    const UNDERLINE_SHIFT: u16 = 11;
    const UNDERLINE_MASK: u16 = 7 << Self::UNDERLINE_SHIFT;
    /// Flags that describe the cell layout and not the look of the text.
    const LAYOUT: u16 = Self::WIDE.0 | Self::SPACER.0 | Self::LEADING_SPACER.0;

    /// True if every flag of `other` is set.
    pub fn contains(self, other: Attrs) -> bool {
        self.0 & other.0 == other.0
    }

    /// Set the flags of `other`.
    pub fn insert(&mut self, other: Attrs) {
        self.0 |= other.0;
    }

    /// Clear the flags of `other`.
    pub fn remove(&mut self, other: Attrs) {
        self.0 &= !other.0;
    }

    /// The kind of underline.
    pub fn underline(self) -> Underline {
        match (self.0 & Self::UNDERLINE_MASK) >> Self::UNDERLINE_SHIFT {
            1 => Underline::Single,
            2 => Underline::Double,
            3 => Underline::Curly,
            4 => Underline::Dotted,
            5 => Underline::Dashed,
            _ => Underline::None,
        }
    }

    /// Choose the kind of underline.
    pub fn set_underline(&mut self, u: Underline) {
        self.0 = (self.0 & !Self::UNDERLINE_MASK) | ((u as u16) << Self::UNDERLINE_SHIFT);
    }

    pub(crate) fn bits(self) -> u16 {
        self.0
    }

    pub(crate) fn from_bits(bits: u16) -> Attrs {
        Attrs(bits)
    }

    /// The same flags without the layout flags.
    pub(crate) fn visual(self) -> Attrs {
        Attrs(self.0 & !Self::LAYOUT)
    }
}

impl core::ops::BitOr for Attrs {
    type Output = Attrs;
    fn bitor(self, rhs: Attrs) -> Attrs {
        Attrs(self.0 | rhs.0)
    }
}

/// How one cell looks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Style {
    /// Text colour.
    pub fg: Color,
    /// Background colour.
    pub bg: Color,
    /// Underline colour. `Default` means the text colour.
    pub underline_color: Color,
    /// Bold, italic, underline and so on.
    pub attrs: Attrs,
    /// Hyperlink number for [`crate::Terminal::hyperlink`], 0 for none.
    pub link: u32,
}

impl Style {
    pub(crate) fn visual(mut self) -> Style {
        self.attrs = self.attrs.visual();
        self
    }
}

/// One column of one line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    /// The character, a space when the cell is blank. Combining marks are kept
    /// by the row, see [`Row::marks`].
    pub ch: char,
    /// Colours and attributes.
    pub style: Style,
}

impl Default for Cell {
    fn default() -> Self {
        Cell {
            ch: ' ',
            style: Style::default(),
        }
    }
}

impl Cell {
    /// First column of a two column character.
    pub fn is_wide(&self) -> bool {
        self.style.attrs.contains(Attrs::WIDE)
    }

    /// Second column of a two column character. Draw nothing here.
    pub fn is_spacer(&self) -> bool {
        self.style.attrs.contains(Attrs::SPACER)
    }

    /// Blank column left at the end of a line because a wide character did not fit.
    pub fn is_leading_spacer(&self) -> bool {
        self.style.attrs.contains(Attrs::LEADING_SPACER)
    }

    /// A blank that erasing with the given background leaves behind.
    pub(crate) fn blank(bg: Color) -> Cell {
        Cell {
            ch: ' ',
            style: Style {
                bg,
                ..Style::default()
            },
        }
    }
}

/// A combining mark and the column it belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Mark {
    pub col: u16,
    pub ch: char,
}

/// One line of the screen or of the scrollback.
#[derive(Clone, Debug, Default)]
pub struct Row {
    pub(crate) cells: Vec<Cell>,
    pub(crate) marks: Vec<Mark>,
    pub(crate) wrapped: bool,
    /// Every cell from here on is an untouched blank. It saves looking at, and
    /// clearing, the empty right part of short lines.
    pub(crate) extent: usize,
}

impl PartialEq for Row {
    fn eq(&self, other: &Row) -> bool {
        self.cells == other.cells && self.marks == other.marks && self.wrapped == other.wrapped
    }
}

impl Eq for Row {}

impl Row {
    pub(crate) fn new(cols: usize, fill: Cell) -> Row {
        Row {
            cells: alloc::vec![fill; cols],
            marks: Vec::new(),
            wrapped: false,
            extent: if fill == Cell::default() { 0 } else { cols },
        }
    }

    /// Note that cells before `end` may have been written.
    pub(crate) fn touch(&mut self, end: usize) {
        self.extent = self.extent.max(end.min(self.cells.len()));
    }

    /// The cells, one per column.
    pub fn cells(&self) -> &[Cell] {
        &self.cells
    }

    /// True if the text goes on in the next line because it was wrapped, not
    /// because of a line break.
    pub fn wrapped(&self) -> bool {
        self.wrapped
    }

    /// Combining marks on the cell at `col`, in the order they arrived.
    pub fn marks(&self, col: usize) -> impl Iterator<Item = char> + '_ {
        self.marks
            .iter()
            .filter(move |m| usize::from(m.col) == col)
            .map(|m| m.ch)
    }

    /// The text of the line without trailing blanks.
    pub fn text(&self) -> String {
        let mut s = String::new();
        self.push_text(0, self.cells.len(), &mut s);
        s.truncate(s.trim_end_matches(' ').len());
        s
    }

    /// Append the characters of the columns `from..to` to `out`.
    pub(crate) fn push_text(&self, from: usize, to: usize, out: &mut String) {
        let to = to.min(self.cells.len());
        for col in from..to {
            let cell = &self.cells[col];
            if cell.is_spacer() || cell.is_leading_spacer() {
                continue;
            }
            out.push(cell.ch);
            if !self.marks.is_empty() {
                out.extend(self.marks(col));
            }
        }
    }

    /// True if the columns from `from` on hold nothing but spaces.
    pub(crate) fn blank_from(&self, from: usize) -> bool {
        self.cells.iter().enumerate().skip(from).all(|(col, c)| {
            (c.ch == ' ' || c.is_spacer())
                && (self.marks.is_empty() || self.marks(col).count() == 0)
        })
    }

    /// True if the line shows nothing at all, not even a background colour.
    pub(crate) fn is_untouched(&self) -> bool {
        self.marks.is_empty()
            && !self.wrapped
            && self.cells[..self.extent]
                .iter()
                .all(|c| *c == Cell::default())
    }

    pub(crate) fn reset(&mut self, cols: usize, fill: Cell) {
        if fill == Cell::default() && self.cells.len() == cols {
            self.cells[..self.extent].fill(fill);
            self.extent = 0;
        } else {
            self.cells.clear();
            self.cells.resize(cols, fill);
            self.extent = if fill == Cell::default() { 0 } else { cols };
        }
        self.marks.clear();
        self.wrapped = false;
    }

    pub(crate) fn remove_marks(&mut self, from: usize, to: usize) {
        if !self.marks.is_empty() {
            self.marks
                .retain(|m| !(from..to).contains(&usize::from(m.col)));
        }
    }

    pub(crate) fn add_mark(&mut self, col: usize, ch: char) {
        if col < self.cells.len() && self.marks(col).count() < MAX_MARKS {
            self.marks.push(Mark {
                col: col as u16,
                ch,
            });
            self.touch(col + 1);
        }
    }

    /// Make `col` a clean boundary: if a wide character straddles it, both of
    /// its halves become blanks. Call this before changing a range of cells.
    pub(crate) fn split(&mut self, col: usize) {
        if col == 0 || col >= self.cells.len() || !self.cells[col].is_spacer() {
            return;
        }
        for c in [col - 1, col] {
            let bg = self.cells[c].style.bg;
            self.cells[c] = Cell::blank(bg);
        }
        self.touch(col + 1);
        self.remove_marks(col - 1, col + 1);
    }

    /// Replace the columns `from..to` with `fill`.
    pub(crate) fn fill(&mut self, from: usize, to: usize, fill: Cell) {
        let to = to.min(self.cells.len());
        if from >= to {
            return;
        }
        self.split(from);
        self.split(to);
        self.cells[from..to].fill(fill);
        self.remove_marks(from, to);
        if fill != Cell::default() {
            self.touch(to);
        }
    }

    /// Shift the cells from `col` to `end` right by `n`, dropping what falls off
    /// at `end`, and put `fill` in the gap.
    pub(crate) fn insert_cells(&mut self, col: usize, n: usize, end: usize, fill: Cell) {
        let end = end.min(self.cells.len());
        if col >= end {
            return;
        }
        let n = n.min(end - col);
        self.split(col);
        self.split(end);
        self.split(end - n);
        self.cells[col..end].rotate_right(n);
        self.cells[col..col + n].fill(fill);
        self.shift_marks(col, end, n as isize);
        self.touch(end);
    }

    /// Remove `n` cells at `col`, pulling the cells up to `end` to the left, and
    /// put `fill` in the freed columns before `end`.
    pub(crate) fn delete_cells(&mut self, col: usize, n: usize, end: usize, fill: Cell) {
        let end = end.min(self.cells.len());
        if col >= end {
            return;
        }
        let n = n.min(end - col);
        self.split(col);
        self.split(col + n);
        self.split(end);
        self.cells[col..end].rotate_left(n);
        self.cells[end - n..end].fill(fill);
        self.shift_marks(col, end, -(n as isize));
        self.touch(end);
    }

    fn shift_marks(&mut self, from: usize, to: usize, by: isize) {
        if self.marks.is_empty() {
            return;
        }
        self.marks.retain_mut(|m| {
            let col = usize::from(m.col);
            if !(from..to).contains(&col) {
                return true;
            }
            let moved = col as isize + by;
            m.col = moved.max(0) as u16;
            moved >= from as isize && moved < to as isize
        });
    }

    /// Change the number of columns without moving text to other lines.
    pub(crate) fn resize(&mut self, cols: usize) {
        if cols < self.cells.len() {
            self.split(cols);
            self.cells.truncate(cols);
            self.remove_marks(cols, usize::from(u16::MAX));
            self.extent = self.extent.min(cols);
        } else {
            self.cells.resize(cols, Cell::default());
        }
    }
}
