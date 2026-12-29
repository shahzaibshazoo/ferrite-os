//! Minesweeper engine: presets + custom, safe first click, chording,
//! flags & question marks, timer, and optional no-guess constraint-solver generator.

use alloc::vec;
use alloc::vec::Vec;

use crate::config::MinesPreset;
use crate::rng::Rng;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CellCover {
    Hidden,
    Flagged,
    Question,
    Revealed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MinesStatus {
    Ready,
    Playing,
    Won,
    Lost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MinesCell {
    pub mine: bool,
    pub adjacent: u8,
    pub cover: CellCover,
    pub exploded: bool,
}

impl Default for MinesCell {
    fn default() -> Self {
        Self {
            mine: false,
            adjacent: 0,
            cover: CellCover::Hidden,
            exploded: false,
        }
    }
}

pub struct MinesGame {
    pub preset: MinesPreset,
    pub width: usize,
    pub height: usize,
    pub mine_count: usize,
    pub no_guess: bool,
    pub no_guess_verified: bool,
    pub cells: Vec<MinesCell>,
    pub status: MinesStatus,
    pub elapsed_ms: u64,
    pub flags_placed: usize,
    pub revealed_safe: usize,
    pub cursor: (usize, usize),
    pub new_best: bool,
    rng: Rng,
}

impl MinesGame {
    pub fn new(
        preset: MinesPreset,
        custom_w: usize,
        custom_h: usize,
        custom_m: usize,
        no_guess: bool,
        seed: u64,
    ) -> Self {
        let (width, height, mine_count) = preset.dimensions(custom_w, custom_h, custom_m);
        Self {
            preset,
            width,
            height,
            mine_count,
            no_guess,
            no_guess_verified: false,
            cells: vec![MinesCell::default(); width * height],
            status: MinesStatus::Ready,
            elapsed_ms: 0,
            flags_placed: 0,
            revealed_safe: 0,
            cursor: (width / 2, height / 2),
            new_best: false,
            rng: Rng::from_seed(seed),
        }
    }

    pub fn idx(&self, x: usize, y: usize) -> usize {
        y * self.width + x
    }

    pub fn cell(&self, x: usize, y: usize) -> MinesCell {
        self.cells[self.idx(x, y)]
    }

    pub fn mines_remaining(&self) -> i32 {
        self.mine_count as i32 - self.flags_placed as i32
    }

    pub fn total_safe(&self) -> usize {
        self.width * self.height - self.mine_count
    }

    pub fn is_active(&self) -> bool {
        self.status == MinesStatus::Playing
    }

    pub fn is_finished(&self) -> bool {
        matches!(self.status, MinesStatus::Won | MinesStatus::Lost)
    }

    pub fn tick(&mut self, dt_ms: u64) {
        if self.status == MinesStatus::Playing {
            self.elapsed_ms = self.elapsed_ms.saturating_add(dt_ms);
        }
    }

    pub fn move_cursor(&mut self, dx: i32, dy: i32) {
        let nx = (self.cursor.0 as i32 + dx).clamp(0, self.width as i32 - 1) as usize;
        let ny = (self.cursor.1 as i32 + dy).clamp(0, self.height as i32 - 1) as usize;
        self.cursor = (nx, ny);
    }

    pub fn toggle_mark(&mut self, x: usize, y: usize) {
        if x >= self.width || y >= self.height || self.is_finished() {
            return;
        }
        self.cursor = (x, y);
        let idx = self.idx(x, y);
        match self.cells[idx].cover {
            CellCover::Hidden => {
                self.cells[idx].cover = CellCover::Flagged;
                self.flags_placed += 1;
            }
            CellCover::Flagged => {
                self.cells[idx].cover = CellCover::Question;
                self.flags_placed = self.flags_placed.saturating_sub(1);
            }
            CellCover::Question => {
                self.cells[idx].cover = CellCover::Hidden;
            }
            CellCover::Revealed => {}
        }
    }

    /// Left-click action: reveals a hidden/question cell, or chords a revealed number.
    pub fn reveal_or_chord(&mut self, x: usize, y: usize) -> bool {
        if x >= self.width || y >= self.height || self.is_finished() {
            return false;
        }
        self.cursor = (x, y);
        let idx = self.idx(x, y);
        match self.cells[idx].cover {
            CellCover::Flagged => false,
            CellCover::Revealed => self.chord(x, y),
            CellCover::Hidden | CellCover::Question => {
                if self.status == MinesStatus::Ready {
                    self.generate_board(x, y);
                    self.status = MinesStatus::Playing;
                }
                self.reveal_internal(x, y)
            }
        }
    }

    /// Chords a revealed numbered cell when adjacent flags equal its number.
    pub fn chord(&mut self, x: usize, y: usize) -> bool {
        if x >= self.width || y >= self.height || self.status != MinesStatus::Playing {
            return false;
        }
        let idx = self.idx(x, y);
        let cell = self.cells[idx];
        if cell.cover != CellCover::Revealed || cell.adjacent == 0 {
            return false;
        }
        let mut adj_flags = 0u8;
        let mut targets = Vec::new();
        for (nx, ny) in neighbors(self.width, self.height, x, y) {
            let nc = self.cells[self.idx(nx, ny)];
            match nc.cover {
                CellCover::Flagged => adj_flags += 1,
                CellCover::Hidden | CellCover::Question => targets.push((nx, ny)),
                CellCover::Revealed => {}
            }
        }
        if adj_flags != cell.adjacent || targets.is_empty() {
            return false;
        }
        let mut changed = false;
        for (nx, ny) in targets {
            if self.reveal_internal(nx, ny) {
                changed = true;
            }
            if self.status == MinesStatus::Lost {
                break;
            }
        }
        changed
    }

    fn reveal_internal(&mut self, start_x: usize, start_y: usize) -> bool {
        let start_idx = self.idx(start_x, start_y);
        if matches!(
            self.cells[start_idx].cover,
            CellCover::Revealed | CellCover::Flagged
        ) {
            return false;
        }
        if self.cells[start_idx].mine {
            self.cells[start_idx].cover = CellCover::Revealed;
            self.cells[start_idx].exploded = true;
            self.status = MinesStatus::Lost;
            // Reveal all unflagged mines
            for c in &mut self.cells {
                if c.mine && c.cover != CellCover::Flagged {
                    c.cover = CellCover::Revealed;
                }
            }
            return true;
        }

        let mut queue = Vec::new();
        queue.push((start_x, start_y));
        while let Some((cx, cy)) = queue.pop() {
            let idx = self.idx(cx, cy);
            if matches!(
                self.cells[idx].cover,
                CellCover::Revealed | CellCover::Flagged
            ) {
                continue;
            }
            if self.cells[idx].mine {
                continue;
            }
            self.cells[idx].cover = CellCover::Revealed;
            self.revealed_safe += 1;
            if self.cells[idx].adjacent == 0 {
                for (nx, ny) in neighbors(self.width, self.height, cx, cy) {
                    let nidx = self.idx(nx, ny);
                    if matches!(
                        self.cells[nidx].cover,
                        CellCover::Hidden | CellCover::Question
                    ) {
                        queue.push((nx, ny));
                    }
                }
            }
        }

        if self.revealed_safe >= self.total_safe() {
            self.status = MinesStatus::Won;
            // Auto-flag all remaining mines
            self.flags_placed = 0;
            for c in &mut self.cells {
                if c.mine {
                    c.cover = CellCover::Flagged;
                    self.flags_placed += 1;
                }
            }
        }
        true
    }

    fn generate_board(&mut self, safe_x: usize, safe_y: usize) {
        let total = self.width * self.height;
        let prefer_halo = self.mine_count + 9 <= total;

        let mut candidates: Vec<usize> = Vec::with_capacity(total);
        for y in 0..self.height {
            for x in 0..self.width {
                let dx = x.abs_diff(safe_x);
                let dy = y.abs_diff(safe_y);
                let excluded = if prefer_halo {
                    dx <= 1 && dy <= 1
                } else {
                    dx == 0 && dy == 0
                };
                if !excluded {
                    candidates.push(y * self.width + x);
                }
            }
        }

        let max_attempts = if self.no_guess {
            if total <= 100 {
                160
            } else if total <= 300 {
                110
            } else {
                60
            }
        } else {
            1
        };

        let mut best_mines = vec![false; total];
        let mut best_solved = 0usize;
        let mut solved_cleanly = false;

        for _ in 0..max_attempts {
            self.rng.shuffle(&mut candidates);
            let mut mines = vec![false; total];
            for &idx in candidates.iter().take(self.mine_count) {
                mines[idx] = true;
            }
            if !self.no_guess {
                best_mines = mines;
                break;
            }
            let (ok, progress) = solve_without_guessing(
                self.width,
                self.height,
                &mines,
                self.mine_count,
                safe_x,
                safe_y,
            );
            if ok {
                best_mines = mines;
                solved_cleanly = true;
                break;
            }
            if progress > best_solved {
                best_solved = progress;
                best_mines = mines;
            }
        }

        self.no_guess_verified = self.no_guess && solved_cleanly;
        self.apply_mine_layout(&best_mines);
    }

    pub fn load_mine_layout_for_test(&mut self, mines: &[bool]) {
        assert_eq!(mines.len(), self.width * self.height);
        self.cells = vec![MinesCell::default(); self.width * self.height];
        self.mine_count = mines.iter().filter(|&&m| m).count();
        self.flags_placed = 0;
        self.revealed_safe = 0;
        self.elapsed_ms = 0;
        self.status = MinesStatus::Playing;
        self.apply_mine_layout(mines);
    }

    fn apply_mine_layout(&mut self, mines: &[bool]) {
        for (i, c) in self.cells.iter_mut().enumerate() {
            c.mine = mines[i];
            c.adjacent = 0;
            c.exploded = false;
        }
        for y in 0..self.height {
            for x in 0..self.width {
                let idx = y * self.width + x;
                if mines[idx] {
                    continue;
                }
                let mut count = 0u8;
                for (nx, ny) in neighbors(self.width, self.height, x, y) {
                    if mines[ny * self.width + nx] {
                        count += 1;
                    }
                }
                self.cells[idx].adjacent = count;
            }
        }
    }
}

pub fn neighbors(w: usize, h: usize, x: usize, y: usize) -> Vec<(usize, usize)> {
    if w == 0 || h == 0 || x >= w || y >= h {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(8);
    let x0 = x.saturating_sub(1);
    let y0 = y.saturating_sub(1);
    let x1 = (x + 1).min(w - 1);
    let y1 = (y + 1).min(h - 1);
    for ny in y0..=y1 {
        for nx in x0..=x1 {
            if nx != x || ny != y {
                out.push((nx, ny));
            }
        }
    }
    out
}

/// Deterministic logic solver (single-cell + pairwise subset difference + global mine count).
/// Returns `(fully_solvable, revealed_safe_count)`.
pub fn solve_without_guessing(
    w: usize,
    h: usize,
    mines: &[bool],
    mine_count: usize,
    start_x: usize,
    start_y: usize,
) -> (bool, usize) {
    let Some(total) = w.checked_mul(h) else {
        return (false, 0);
    };
    if total == 0 || mines.len() != total || mine_count > total || start_x >= w || start_y >= h {
        return (false, 0);
    }
    let total_safe = total - mine_count;
    let start_idx = start_y * w + start_x;
    if mines[start_idx] {
        return (false, 0);
    }

    // Precompute adjacency counts
    let mut adj = vec![0u8; total];
    for y in 0..h {
        for x in 0..w {
            let idx = y * w + x;
            if mines[idx] {
                continue;
            }
            let mut cnt = 0u8;
            for (nx, ny) in neighbors(w, h, x, y) {
                if mines[ny * w + nx] {
                    cnt += 1;
                }
            }
            adj[idx] = cnt;
        }
    }

    // 0 = unknown, 1 = revealed safe, 2 = deduced mine
    let mut state = vec![0u8; total];
    let mut revealed = 0usize;
    let mut flagged = 0usize;

    let reveal_flood = |sx: usize, sy: usize, state: &mut [u8], revealed: &mut usize| {
        let mut stack = vec![(sx, sy)];
        while let Some((cx, cy)) = stack.pop() {
            let idx = cy * w + cx;
            if state[idx] != 0 || mines[idx] {
                continue;
            }
            state[idx] = 1;
            *revealed += 1;
            if adj[idx] == 0 {
                for (nx, ny) in neighbors(w, h, cx, cy) {
                    if state[ny * w + nx] == 0 {
                        stack.push((nx, ny));
                    }
                }
            }
        }
    };

    reveal_flood(start_x, start_y, &mut state, &mut revealed);

    loop {
        if revealed >= total_safe {
            return (true, revealed);
        }
        let mut progressed = false;

        // Rule 1: single-cell deduction
        let mut frontier: Vec<(Vec<usize>, usize)> = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let idx = y * w + x;
                if state[idx] != 1 || adj[idx] == 0 {
                    continue;
                }
                let mut unknown = Vec::new();
                let mut known_mines = 0usize;
                for (nx, ny) in neighbors(w, h, x, y) {
                    let nidx = ny * w + nx;
                    match state[nidx] {
                        0 => unknown.push(nidx),
                        2 => known_mines += 1,
                        _ => {}
                    }
                }
                if unknown.is_empty() {
                    continue;
                }
                let rem = (adj[idx] as usize).saturating_sub(known_mines);
                if rem == 0 {
                    for u in unknown {
                        reveal_flood(u % w, u / w, &mut state, &mut revealed);
                    }
                    progressed = true;
                } else if rem == unknown.len() {
                    for u in unknown {
                        if state[u] == 0 {
                            state[u] = 2;
                            flagged += 1;
                            progressed = true;
                        }
                    }
                } else {
                    unknown.sort_unstable();
                    frontier.push((unknown, rem));
                }
            }
        }

        if progressed {
            continue;
        }

        // Rule 2: pairwise subset difference on frontier constraints
        for i in 0..frontier.len() {
            for j in 0..frontier.len() {
                if i == j {
                    continue;
                }
                let (ref ua, ma) = frontier[i];
                let (ref ub, mb) = frontier[j];
                if ua.len() >= ub.len() {
                    continue;
                }
                if is_sorted_subset(ua, ub) {
                    let diff_m = mb.saturating_sub(ma);
                    let diff_len = ub.len() - ua.len();
                    if diff_m == 0 {
                        for &u in ub {
                            if ua.binary_search(&u).is_err() && state[u] == 0 {
                                reveal_flood(u % w, u / w, &mut state, &mut revealed);
                                progressed = true;
                            }
                        }
                    } else if diff_m == diff_len {
                        for &u in ub {
                            if ua.binary_search(&u).is_err() && state[u] == 0 {
                                state[u] = 2;
                                flagged += 1;
                                progressed = true;
                            }
                        }
                    }
                }
            }
        }

        if progressed {
            continue;
        }

        // Rule 3: global remaining mine count
        let rem_mines = mine_count.saturating_sub(flagged);
        let unknown_count = total.saturating_sub(revealed + flagged);
        if unknown_count > 0 && rem_mines == 0 {
            for idx in 0..total {
                if state[idx] == 0 {
                    reveal_flood(idx % w, idx / w, &mut state, &mut revealed);
                }
            }
            progressed = true;
        } else if unknown_count > 0 && rem_mines == unknown_count {
            for slot in &mut state {
                if *slot == 0 {
                    *slot = 2;
                    flagged += 1;
                }
            }
            progressed = true;
        }

        if !progressed {
            return (revealed >= total_safe, revealed);
        }
    }
}

fn is_sorted_subset(small: &[usize], large: &[usize]) -> bool {
    let mut j = 0usize;
    for &x in small {
        while j < large.len() && large[j] < x {
            j += 1;
        }
        if j >= large.len() || large[j] != x {
            return false;
        }
        j += 1;
    }
    true
}
