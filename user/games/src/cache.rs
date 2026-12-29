//! Per-cell dirty-tracking PaintList cache so only changed board cells are redrawn.

use alloc::vec;
use alloc::vec::Vec;
use fe_gfx::RectF;
use fe_ui::{PaintList, Painter};

#[derive(Default)]
pub struct CellPaintCache {
    cols: usize,
    rows: usize,
    layout_sig: u64,
    keys: Vec<u64>,
    lists: Vec<PaintList>,
    last_dirty_cells: usize,
    total_rebuilt_cells: u64,
}

impl CellPaintCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn invalidate(&mut self) {
        self.layout_sig = 0;
        self.keys.fill(u64::MAX);
    }

    pub fn begin_frame(&mut self, cols: usize, rows: usize, layout_sig: u64) {
        let total = cols.saturating_mul(rows);
        if self.cols != cols || self.rows != rows || self.layout_sig != layout_sig {
            self.cols = cols;
            self.rows = rows;
            self.layout_sig = layout_sig;
            self.keys = vec![u64::MAX; total];
            self.lists = (0..total).map(|_| PaintList::new()).collect();
        }
        self.last_dirty_cells = 0;
    }

    /// Rebuilds the cached paint commands for cell `(col, row)` only when `key` changed.
    pub fn update_cell(
        &mut self,
        col: usize,
        row: usize,
        key: u64,
        cell_rect: RectF,
        draw: impl FnOnce(&mut Painter<'_>),
    ) {
        let idx = row * self.cols + col;
        if idx >= self.keys.len() {
            return;
        }
        if self.keys[idx] != key {
            self.keys[idx] = key;
            let list = &mut self.lists[idx];
            list.clear();
            let mut painter = Painter::new(list, cell_rect);
            draw(&mut painter);
            self.last_dirty_cells += 1;
            self.total_rebuilt_cells += 1;
        }
    }

    /// Appends all cached cell paint lists into `painter` in deterministic order so
    /// fe-ui's DamageTracker marks only changed cell bounds as damaged.
    pub fn emit(&self, painter: &mut Painter<'_>) {
        for list in &self.lists {
            for cmd in list.commands() {
                painter.push(cmd.clone());
            }
        }
    }

    pub fn last_dirty_cells(&self) -> usize {
        self.last_dirty_cells
    }

    pub fn total_rebuilt_cells(&self) -> u64 {
        self.total_rebuilt_cells
    }
}

pub fn hash_layout_sig(board: RectF, theme_sig: u64) -> u64 {
    let mut h = theme_sig ^ 0x517C_C1B7_2722_0A95;
    for bits in [
        board.x.to_bits() as u64,
        board.y.to_bits() as u64,
        board.w.to_bits() as u64,
        board.h.to_bits() as u64,
    ] {
        h = h.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(bits);
        h ^= h >> 30;
    }
    if h == 0 { 1 } else { h }
}
