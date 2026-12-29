//! Differential terminal renderer with synchronized output.
//!
//! Draws only changed cells wrapped in `\x1b[?2026h` .. `\x1b[?2026l`, supports
//! wide Unicode characters and adapts cleanly from 20x6 up to very large screens.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt::Write as _;
use fe_util::text::encode::base64_encode;
use fe_util::text::width::char_width;

use crate::syntax::TokenKind;

/// ANSI sequence to enter the editor's alternate screen and enable input modes.
pub const ENTER_SCREEN: &[u8] =
    b"\x1b[?1049h\x1b[?2004h\x1b[?1000h\x1b[?1002h\x1b[?1006h\x1b[2J\x1b[H";

/// ANSI sequence to restore the terminal cleanly on exit, signal or panic.
pub const LEAVE_SCREEN: &[u8] =
    b"\x1b[0m\x1b[?2026l\x1b[?25h\x1b[?1006l\x1b[?1002l\x1b[?1000l\x1b[?2004l\x1b[?1049l";

/// Synchronized output begin marker (mode 2026).
pub const SYNC_START: &str = "\x1b[?2026h";
/// Synchronized output end marker (mode 2026).
pub const SYNC_END: &str = "\x1b[?2026l";

/// Terminal cell color.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Color {
    /// Terminal default foreground or background.
    #[default]
    Default,
    /// 256-color palette index.
    Indexed(u8),
    /// 24-bit RGB color (Ferrite Core Dark palette).
    Rgb(u8, u8, u8),
}

/// Visual style of one terminal cell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CellStyle {
    /// Foreground color.
    pub fg: Color,
    /// Background color.
    pub bg: Color,
    /// Bold weight.
    pub bold: bool,
    /// Dim/faint weight.
    pub dim: bool,
    /// Underline attribute.
    pub underline: bool,
    /// Reverse video attribute.
    pub reverse: bool,
}

impl CellStyle {
    /// Default unstyled cell.
    pub const fn normal() -> Self {
        Self {
            fg: Color::Default,
            bg: Color::Default,
            bold: false,
            dim: false,
            underline: false,
            reverse: false,
        }
    }

    /// Style for a syntax [`TokenKind`] using Ferrite's Core Dark palette.
    pub const fn for_token(kind: TokenKind) -> Self {
        let mut s = Self::normal();
        match kind {
            TokenKind::Normal => s.fg = Color::Rgb(0xEE, 0xF2, 0xF6),
            TokenKind::Keyword => {
                s.fg = Color::Rgb(0x3C, 0xC7, 0x9A);
                s.bold = true;
            }
            TokenKind::Type => s.fg = Color::Rgb(0x6F, 0xA8, 0xF0),
            TokenKind::String => s.fg = Color::Rgb(0xE0, 0x8A, 0x5E),
            TokenKind::Number => s.fg = Color::Rgb(0xE3, 0xB3, 0x41),
            TokenKind::Comment => {
                s.fg = Color::Rgb(0x6F, 0x7C, 0x8A);
                s.dim = true;
            }
            TokenKind::Function => s.fg = Color::Rgb(0x5C, 0xC9, 0x7E),
            TokenKind::Operator => s.fg = Color::Rgb(0xA9, 0xB5, 0xC2),
            TokenKind::Punctuation => s.fg = Color::Rgb(0xA9, 0xB5, 0xC2),
            TokenKind::Macro => s.fg = Color::Rgb(0xF0, 0x71, 0x6B),
            TokenKind::Constant => s.fg = Color::Rgb(0xE3, 0xB3, 0x41),
            TokenKind::Variable => s.fg = Color::Rgb(0x9C, 0xD1, 0xFF),
            TokenKind::Tag => {
                s.fg = Color::Rgb(0x3C, 0xC7, 0x9A);
                s.bold = true;
            }
            TokenKind::Attribute => s.fg = Color::Rgb(0xE0, 0x8A, 0x5E),
            TokenKind::Escape => {
                s.fg = Color::Rgb(0xF0, 0x71, 0x6B);
                s.bold = true;
            }
        }
        s
    }

    /// Style for the line number gutter.
    pub const fn gutter() -> Self {
        Self {
            fg: Color::Rgb(0x6F, 0x7C, 0x8A),
            bg: Color::Rgb(0x17, 0x1B, 0x21),
            bold: false,
            dim: false,
            underline: false,
            reverse: false,
        }
    }

    /// Style for the active line's gutter number.
    pub const fn gutter_active() -> Self {
        Self {
            fg: Color::Rgb(0xEE, 0xF2, 0xF6),
            bg: Color::Rgb(0x1E, 0x23, 0x2B),
            bold: true,
            dim: false,
            underline: false,
            reverse: false,
        }
    }

    /// Base text surface background.
    pub const fn surface() -> Self {
        Self {
            fg: Color::Rgb(0xEE, 0xF2, 0xF6),
            bg: Color::Rgb(0x17, 0x1B, 0x21),
            bold: false,
            dim: false,
            underline: false,
            reverse: false,
        }
    }

    /// Selection highlight.
    pub const fn selection() -> Self {
        Self {
            fg: Color::Rgb(0xEE, 0xF2, 0xF6),
            bg: Color::Rgb(0x1F, 0x5F, 0xA8),
            bold: false,
            dim: false,
            underline: false,
            reverse: false,
        }
    }

    /// Search match highlight.
    pub const fn search_match() -> Self {
        Self {
            fg: Color::Rgb(0x0D, 0x10, 0x14),
            bg: Color::Rgb(0xE3, 0xB3, 0x41),
            bold: false,
            dim: false,
            underline: false,
            reverse: false,
        }
    }

    /// Active/current search match highlight.
    pub const fn search_current() -> Self {
        Self {
            fg: Color::Rgb(0x06, 0x13, 0x0E),
            bg: Color::Rgb(0xE0, 0x8A, 0x5E),
            bold: true,
            dim: false,
            underline: false,
            reverse: false,
        }
    }

    /// Matching bracket highlight.
    pub const fn bracket_match() -> Self {
        Self {
            fg: Color::Rgb(0x06, 0x13, 0x0E),
            bg: Color::Rgb(0x3C, 0xC7, 0x9A),
            bold: true,
            dim: false,
            underline: false,
            reverse: false,
        }
    }

    /// Status bar style.
    pub const fn status_bar() -> Self {
        Self {
            fg: Color::Rgb(0xEE, 0xF2, 0xF6),
            bg: Color::Rgb(0x1E, 0x23, 0x2B),
            bold: false,
            dim: false,
            underline: false,
            reverse: false,
        }
    }

    /// Status bar accent badge.
    pub const fn status_accent() -> Self {
        Self {
            fg: Color::Rgb(0x06, 0x13, 0x0E),
            bg: Color::Rgb(0x3C, 0xC7, 0x9A),
            bold: true,
            dim: false,
            underline: false,
            reverse: false,
        }
    }

    /// Warning or error badge.
    pub const fn status_warn() -> Self {
        Self {
            fg: Color::Rgb(0x0D, 0x10, 0x14),
            bg: Color::Rgb(0xE3, 0xB3, 0x41),
            bold: true,
            dim: false,
            underline: false,
            reverse: false,
        }
    }

    /// Active tab style.
    pub const fn tab_active() -> Self {
        Self {
            fg: Color::Rgb(0x06, 0x13, 0x0E),
            bg: Color::Rgb(0x3C, 0xC7, 0x9A),
            bold: true,
            dim: false,
            underline: false,
            reverse: false,
        }
    }

    /// Inactive tab style.
    pub const fn tab_inactive() -> Self {
        Self {
            fg: Color::Rgb(0xA9, 0xB5, 0xC2),
            bg: Color::Rgb(0x1E, 0x23, 0x2B),
            bold: false,
            dim: false,
            underline: false,
            reverse: false,
        }
    }

    /// Shortcut hint bar / prompt bar style.
    pub const fn prompt_bar() -> Self {
        Self {
            fg: Color::Rgb(0xEE, 0xF2, 0xF6),
            bg: Color::Rgb(0x0D, 0x10, 0x14),
            bold: false,
            dim: false,
            underline: false,
            reverse: false,
        }
    }

    /// Overlay panel style (Help and Command Palette).
    pub const fn overlay() -> Self {
        Self {
            fg: Color::Rgb(0xEE, 0xF2, 0xF6),
            bg: Color::Rgb(0x1E, 0x23, 0x2B),
            bold: false,
            dim: false,
            underline: false,
            reverse: false,
        }
    }

    /// Selected row inside an overlay panel.
    pub const fn overlay_selected() -> Self {
        Self {
            fg: Color::Rgb(0x06, 0x13, 0x0E),
            bg: Color::Rgb(0x3C, 0xC7, 0x9A),
            bold: true,
            dim: false,
            underline: false,
            reverse: false,
        }
    }
}

/// One cell on the terminal grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    /// Character drawn in this cell.
    pub ch: char,
    /// Display width (`0` = trailing continuation of a wide char, `1`, or `2`).
    pub width: u8,
    /// Cell style.
    pub style: CellStyle,
}

impl Default for Cell {
    fn default() -> Self {
        Self {
            ch: ' ',
            width: 1,
            style: CellStyle::surface(),
        }
    }
}

/// 2D cell buffer with drawing helpers clipped safely to screen bounds.
#[derive(Clone, Debug)]
pub struct Grid {
    rows: usize,
    cols: usize,
    cells: Vec<Cell>,
}

impl Grid {
    /// Allocate a grid of `rows x cols` filled with blank surface cells.
    pub fn new(rows: usize, cols: usize) -> Self {
        let r = rows.max(1);
        let c = cols.max(1);
        Self {
            rows: r,
            cols: c,
            cells: vec![Cell::default(); r * c],
        }
    }

    /// Number of rows.
    pub fn rows(&self) -> usize {
        self.rows
    }

    /// Number of columns.
    pub fn cols(&self) -> usize {
        self.cols
    }

    /// Clear every cell to blank space with `style`.
    pub fn clear(&mut self, style: CellStyle) {
        self.cells.fill(Cell {
            ch: ' ',
            width: 1,
            style,
        });
    }

    /// Fill one row with spaces in `style`.
    pub fn fill_row(&mut self, row: usize, style: CellStyle) {
        if row >= self.rows {
            return;
        }
        let start = row * self.cols;
        for cell in &mut self.cells[start..start + self.cols] {
            *cell = Cell {
                ch: ' ',
                width: 1,
                style,
            };
        }
    }

    /// Put a single character at `(row, col)` and return its display width.
    pub fn put_char(&mut self, row: usize, col: usize, ch: char, style: CellStyle) -> usize {
        if row >= self.rows || col >= self.cols {
            return 0;
        }
        let w = char_width(ch);
        if w == 0 {
            return 0;
        }
        let idx = row * self.cols + col;
        if self.cells[idx].width == 0 && col > 0 {
            let lead_style = self.cells[idx - 1].style;
            self.cells[idx - 1] = Cell {
                ch: ' ',
                width: 1,
                style: lead_style,
            };
        } else if self.cells[idx].width == 2 && col + 1 < self.cols {
            let trail_style = self.cells[idx + 1].style;
            self.cells[idx + 1] = Cell {
                ch: ' ',
                width: 1,
                style: trail_style,
            };
        }
        if w == 2 {
            if col + 1 >= self.cols {
                self.cells[idx] = Cell {
                    ch: ' ',
                    width: 1,
                    style,
                };
                return 1;
            }
            if self.cells[idx + 1].width == 2 && col + 2 < self.cols {
                let trail_style = self.cells[idx + 2].style;
                self.cells[idx + 2] = Cell {
                    ch: ' ',
                    width: 1,
                    style: trail_style,
                };
            }
            self.cells[idx] = Cell {
                ch,
                width: 2,
                style,
            };
            self.cells[idx + 1] = Cell {
                ch: ' ',
                width: 0,
                style,
            };
            2
        } else {
            self.cells[idx] = Cell {
                ch,
                width: 1,
                style,
            };
            1
        }
    }

    /// Draw a string clipped to `[col .. max_col)` on `row`. Returns the final column.
    pub fn put_str(
        &mut self,
        row: usize,
        mut col: usize,
        max_col: usize,
        text: &str,
        style: CellStyle,
    ) -> usize {
        let limit = max_col.min(self.cols);
        if row >= self.rows || col >= limit {
            return col;
        }
        for ch in text.chars() {
            let w = char_width(ch);
            if w == 0 {
                continue;
            }
            if col + w > limit {
                break;
            }
            col += self.put_char(row, col, ch, style);
        }
        col
    }

    /// Read a cell at `(row, col)`.
    pub fn get(&self, row: usize, col: usize) -> Option<Cell> {
        if row < self.rows && col < self.cols {
            Some(self.cells[row * self.cols + col])
        } else {
            None
        }
    }
}

/// Differential screen renderer comparing the previous and next [`Grid`].
#[derive(Debug)]
pub struct ScreenRenderer {
    prev: Option<Grid>,
    /// Next frame buffer written by the editor before calling [`ScreenRenderer::diff`].
    pub next: Grid,
}

impl ScreenRenderer {
    /// Create a renderer for a terminal of `rows x cols`.
    pub fn new(rows: usize, cols: usize) -> Self {
        Self {
            prev: None,
            next: Grid::new(rows, cols),
        }
    }

    /// Resize the renderer and force a full repaint on the next frame.
    pub fn resize(&mut self, rows: usize, cols: usize) {
        self.next = Grid::new(rows, cols);
        self.prev = None;
    }

    /// Force the next diff to emit every cell on screen.
    pub fn invalidate(&mut self) {
        self.prev = None;
    }

    /// Compute the minimal ANSI diff from the previous frame to `self.next`,
    /// wrapped in synchronized output markers, and place the cursor at `cursor`.
    pub fn diff(&mut self, cursor: Option<(usize, usize)>) -> String {
        let rows = self.next.rows;
        let cols = self.next.cols;
        let mut out = String::with_capacity(2048);
        out.push_str(SYNC_START);
        out.push_str("\x1b[?25l");

        let mut active_style: Option<CellStyle> = None;
        let mut cursor_pos: Option<(usize, usize)> = None;

        for r in 0..rows {
            let mut c = 0usize;
            while c < cols {
                let idx = r * cols + c;
                let cell = self.next.cells[idx];
                let unchanged = self
                    .prev
                    .as_ref()
                    .is_some_and(|p| p.rows == rows && p.cols == cols && p.cells[idx] == cell);
                if unchanged {
                    c += 1;
                    continue;
                }
                // Continuation cell whose lead cell was unchanged: redraw the
                // lead cell at `c - 1` so wide characters stay intact.
                if cell.width == 0 {
                    if c > 0 && self.next.cells[idx - 1].width == 2 {
                        let lead = self.next.cells[idx - 1];
                        let lead_col = c - 1;
                        if cursor_pos != Some((r, lead_col)) {
                            let _ = write!(out, "\x1b[{};{}H", r + 1, lead_col + 1);
                        }
                        if active_style != Some(lead.style) {
                            write_sgr(&mut out, lead.style);
                            active_style = Some(lead.style);
                        }
                        out.push(lead.ch);
                        c += 1;
                        cursor_pos = Some((r, c));
                    } else {
                        c += 1;
                    }
                    continue;
                }
                if cursor_pos != Some((r, c)) {
                    let _ = write!(out, "\x1b[{};{}H", r + 1, c + 1);
                }
                if active_style != Some(cell.style) {
                    write_sgr(&mut out, cell.style);
                    active_style = Some(cell.style);
                }
                out.push(cell.ch);
                let advance = usize::from(cell.width.max(1));
                c += advance;
                cursor_pos = Some((r, c));
            }
        }

        if let Some((cr, cc)) = cursor {
            let cr = cr.min(rows.saturating_sub(1));
            let cc = cc.min(cols.saturating_sub(1));
            let _ = write!(out, "\x1b[{};{}H\x1b[?25h", cr + 1, cc + 1);
        }
        out.push_str(SYNC_END);

        self.prev = Some(self.next.clone());
        out
    }
}

/// Maximum raw byte payload sent over OSC 52 (64 KiB).
pub const MAX_OSC52_BYTES: usize = 64 * 1024;

/// Format an OSC 52 sequence to write `text` (capped at [`MAX_OSC52_BYTES`])
/// to the host terminal clipboard.
pub fn osc52_write(text: &str) -> String {
    let mut limit = text.len().min(MAX_OSC52_BYTES);
    while limit > 0 && !text.is_char_boundary(limit) {
        limit -= 1;
    }
    let encoded = base64_encode(&text.as_bytes()[..limit]);
    let mut out = String::with_capacity(encoded.len() + 12);
    out.push_str("\x1b]52;c;");
    out.push_str(&encoded);
    out.push('\x07');
    out
}

fn write_sgr(out: &mut String, style: CellStyle) {
    out.push_str("\x1b[0");
    if style.bold {
        out.push_str(";1");
    }
    if style.dim {
        out.push_str(";2");
    }
    if style.underline {
        out.push_str(";4");
    }
    if style.reverse {
        out.push_str(";7");
    }
    match style.fg {
        Color::Default => {}
        Color::Indexed(n) => {
            let _ = write!(out, ";38;5;{n}");
        }
        Color::Rgb(r, g, b) => {
            let _ = write!(out, ";38;2;{r};{g};{b}");
        }
    }
    match style.bg {
        Color::Default => {}
        Color::Indexed(n) => {
            let _ = write!(out, ";48;5;{n}");
        }
        Color::Rgb(r, g, b) => {
            let _ = write!(out, ";48;2;{r};{g};{b}");
        }
    }
    out.push('m');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_emits_only_changed_cells_with_sync_output() {
        let mut r = ScreenRenderer::new(6, 20);
        r.next.clear(CellStyle::surface());
        r.next.put_str(0, 0, 20, "hello", CellStyle::surface());
        let first = r.diff(Some((0, 5)));
        assert!(first.starts_with(SYNC_START));
        assert!(first.ends_with(SYNC_END));
        assert!(first.contains("hello"));

        // Identical second frame should emit no text cells at all.
        let second = r.diff(Some((0, 5)));
        assert!(second.starts_with(SYNC_START));
        assert!(second.ends_with(SYNC_END));
        assert!(!second.contains("hello"));

        // Changing one character emits only that character.
        r.next.put_char(0, 0, 'H', CellStyle::surface());
        let third = r.diff(Some((0, 1)));
        assert!(third.contains('H'));
        assert!(!third.contains("ello"));
    }

    #[test]
    fn osc52_encodes_clipboard_payload() {
        assert_eq!(osc52_write("abc"), "\x1b]52;c;YWJj\x07");
    }
}
