//! Modern falling-blocks puzzle engine:
//! 7-piece bag, SRS rotation with full wall kicks, ghost piece, hold,
//! next 3 queue, soft/hard drop, lock delay with move-reset cap,
//! levels, T-spin / back-to-back / combo scoring.

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::rng::Rng;

pub const BOARD_W: usize = 10;
pub const VISIBLE_H: usize = 20;
pub const HIDDEN_ROWS: usize = 4;
pub const TOTAL_H: usize = VISIBLE_H + HIDDEN_ROWS;

pub const LOCK_DELAY_MS: u64 = 500;
pub const MAX_LOCK_RESETS: u8 = 15;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum PieceKind {
    I = 1,
    O = 2,
    T = 3,
    S = 4,
    Z = 5,
    J = 6,
    L = 7,
}

impl PieceKind {
    pub const ALL: [PieceKind; 7] = [
        PieceKind::I,
        PieceKind::O,
        PieceKind::T,
        PieceKind::S,
        PieceKind::Z,
        PieceKind::J,
        PieceKind::L,
    ];

    pub fn id(self) -> u8 {
        self as u8
    }

    pub fn from_id(id: u8) -> Option<Self> {
        match id {
            1 => Some(Self::I),
            2 => Some(Self::O),
            3 => Some(Self::T),
            4 => Some(Self::S),
            5 => Some(Self::Z),
            6 => Some(Self::J),
            7 => Some(Self::L),
            _ => None,
        }
    }

    /// Returns the 4 local `(x, y)` offsets inside the piece's SRS bounding box (y grows downward).
    pub fn cells(self, rot: u8) -> [(i32, i32); 4] {
        let r = rot % 4;
        match self {
            PieceKind::I => match r {
                0 => [(0, 1), (1, 1), (2, 1), (3, 1)],
                1 => [(2, 0), (2, 1), (2, 2), (2, 3)],
                2 => [(0, 2), (1, 2), (2, 2), (3, 2)],
                _ => [(1, 0), (1, 1), (1, 2), (1, 3)],
            },
            PieceKind::O => [(1, 0), (2, 0), (1, 1), (2, 1)],
            PieceKind::T => match r {
                0 => [(1, 0), (0, 1), (1, 1), (2, 1)],
                1 => [(1, 0), (1, 1), (2, 1), (1, 2)],
                2 => [(0, 1), (1, 1), (2, 1), (1, 2)],
                _ => [(1, 0), (0, 1), (1, 1), (1, 2)],
            },
            PieceKind::S => match r {
                0 => [(1, 0), (2, 0), (0, 1), (1, 1)],
                1 => [(1, 0), (1, 1), (2, 1), (2, 2)],
                2 => [(1, 1), (2, 1), (0, 2), (1, 2)],
                _ => [(0, 0), (0, 1), (1, 1), (1, 2)],
            },
            PieceKind::Z => match r {
                0 => [(0, 0), (1, 0), (1, 1), (2, 1)],
                1 => [(2, 0), (1, 1), (2, 1), (1, 2)],
                2 => [(0, 1), (1, 1), (1, 2), (2, 2)],
                _ => [(1, 0), (0, 1), (1, 1), (0, 2)],
            },
            PieceKind::J => match r {
                0 => [(0, 0), (0, 1), (1, 1), (2, 1)],
                1 => [(1, 0), (2, 0), (1, 1), (1, 2)],
                2 => [(0, 1), (1, 1), (2, 1), (2, 2)],
                _ => [(1, 0), (1, 1), (0, 2), (1, 2)],
            },
            PieceKind::L => match r {
                0 => [(2, 0), (0, 1), (1, 1), (2, 1)],
                1 => [(1, 0), (1, 1), (1, 2), (2, 2)],
                2 => [(0, 1), (1, 1), (2, 1), (0, 2)],
                _ => [(0, 0), (1, 0), (1, 1), (1, 2)],
            },
        }
    }
}

/// Official SRS wall-kick offsets `(dx, dy)` in screen coordinates (y grows downward).
pub fn srs_kicks(kind: PieceKind, from: u8, to: u8) -> [(i32, i32); 5] {
    if kind == PieceKind::O {
        return [(0, 0); 5];
    }
    if kind == PieceKind::I {
        match (from % 4, to % 4) {
            (0, 1) => [(0, 0), (-2, 0), (1, 0), (-2, 1), (1, -2)],
            (1, 0) => [(0, 0), (2, 0), (-1, 0), (2, -1), (-1, 2)],
            (1, 2) => [(0, 0), (-1, 0), (2, 0), (-1, -2), (2, 1)],
            (2, 1) => [(0, 0), (1, 0), (-2, 0), (1, 2), (-2, -1)],
            (2, 3) => [(0, 0), (2, 0), (-1, 0), (2, -1), (-1, 2)],
            (3, 2) => [(0, 0), (-2, 0), (1, 0), (-2, 1), (1, -2)],
            (3, 0) => [(0, 0), (1, 0), (-2, 0), (1, 2), (-2, -1)],
            (0, 3) => [(0, 0), (-1, 0), (2, 0), (-1, -2), (2, 1)],
            _ => [(0, 0); 5],
        }
    } else {
        match (from % 4, to % 4) {
            (0, 1) => [(0, 0), (-1, 0), (-1, -1), (0, 2), (-1, 2)],
            (1, 0) => [(0, 0), (1, 0), (1, 1), (0, -2), (1, -2)],
            (1, 2) => [(0, 0), (1, 0), (1, 1), (0, -2), (1, -2)],
            (2, 1) => [(0, 0), (-1, 0), (-1, -1), (0, 2), (-1, 2)],
            (2, 3) => [(0, 0), (1, 0), (1, -1), (0, 2), (1, 2)],
            (3, 2) => [(0, 0), (-1, 0), (-1, 1), (0, -2), (-1, -2)],
            (3, 0) => [(0, 0), (-1, 0), (-1, 1), (0, -2), (-1, -2)],
            (0, 3) => [(0, 0), (1, 0), (1, -1), (0, 2), (1, 2)],
            _ => [(0, 0); 5],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActivePiece {
    pub kind: PieceKind,
    pub rot: u8,
    pub x: i32,
    pub y: i32,
}

impl ActivePiece {
    pub fn spawn(kind: PieceKind) -> Self {
        Self {
            kind,
            rot: 0,
            x: 3,
            y: (HIDDEN_ROWS as i32) - 2,
        }
    }

    pub fn board_cells(self) -> [(i32, i32); 4] {
        let local = self.kind.cells(self.rot);
        [
            (self.x + local[0].0, self.y + local[0].1),
            (self.x + local[1].0, self.y + local[1].1),
            (self.x + local[2].0, self.y + local[2].1),
            (self.x + local[3].0, self.y + local[3].1),
        ]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlocksStatus {
    Playing,
    GameOver,
}

pub struct BlocksGame {
    pub board: Vec<u8>,
    pub active: ActivePiece,
    pub hold: Option<PieceKind>,
    pub hold_used: bool,
    pub queue: VecDeque<PieceKind>,
    pub score: u64,
    pub lines: u32,
    pub level: u32,
    pub combo: i32,
    pub back_to_back: bool,
    pub last_event: String,
    pub status: BlocksStatus,
    pub gravity_accum_ms: u64,
    pub lock_timer_ms: u64,
    pub lock_resets: u8,
    pub last_move_was_rotate: bool,
    pub new_best: bool,
    rng: Rng,
}

impl BlocksGame {
    pub fn new(seed: u64) -> Self {
        let mut game = Self {
            board: vec![0u8; BOARD_W * TOTAL_H],
            active: ActivePiece::spawn(PieceKind::T),
            hold: None,
            hold_used: false,
            queue: VecDeque::new(),
            score: 0,
            lines: 0,
            level: 1,
            combo: -1,
            back_to_back: false,
            last_event: String::new(),
            status: BlocksStatus::Playing,
            gravity_accum_ms: 0,
            lock_timer_ms: 0,
            lock_resets: 0,
            last_move_was_rotate: false,
            new_best: false,
            rng: Rng::from_seed(seed),
        };
        game.refill_bag();
        game.refill_bag();
        game.spawn_next();
        game
    }

    pub fn next_three(&self) -> [PieceKind; 3] {
        [
            self.queue.front().copied().unwrap_or(PieceKind::I),
            self.queue.get(1).copied().unwrap_or(PieceKind::O),
            self.queue.get(2).copied().unwrap_or(PieceKind::T),
        ]
    }

    pub fn gravity_interval_ms(&self) -> u64 {
        const TABLE: [u64; 15] = [
            800, 710, 620, 530, 440, 360, 290, 230, 180, 140, 110, 90, 75, 62, 50,
        ];
        let idx = (self.level.saturating_sub(1) as usize).min(TABLE.len() - 1);
        TABLE[idx]
    }

    pub fn cell(&self, x: usize, y: usize) -> u8 {
        self.board[y * BOARD_W + x]
    }

    pub fn visible_cell(&self, x: usize, vis_y: usize) -> u8 {
        self.cell(x, vis_y + HIDDEN_ROWS)
    }

    pub fn fits(&self, piece: ActivePiece) -> bool {
        for (cx, cy) in piece.board_cells() {
            if cx < 0 || cx >= BOARD_W as i32 || cy < 0 || cy >= TOTAL_H as i32 {
                return false;
            }
            if self.board[cy as usize * BOARD_W + cx as usize] != 0 {
                return false;
            }
        }
        true
    }

    pub fn is_grounded(&self) -> bool {
        let mut down = self.active;
        down.y += 1;
        !self.fits(down)
    }

    pub fn ghost_piece(&self) -> ActivePiece {
        let mut g = self.active;
        loop {
            let mut next = g;
            next.y += 1;
            if self.fits(next) {
                g = next;
            } else {
                return g;
            }
        }
    }

    pub fn move_x(&mut self, dx: i32) -> bool {
        if self.status != BlocksStatus::Playing {
            return false;
        }
        let mut cand = self.active;
        cand.x += dx;
        if self.fits(cand) {
            self.active = cand;
            self.last_move_was_rotate = false;
            self.reset_lock_if_grounded();
            true
        } else {
            false
        }
    }

    pub fn rotate(&mut self, cw: bool) -> bool {
        if self.status != BlocksStatus::Playing {
            return false;
        }
        let from = self.active.rot;
        let to = if cw { (from + 1) % 4 } else { (from + 3) % 4 };
        for (kx, ky) in srs_kicks(self.active.kind, from, to) {
            let cand = ActivePiece {
                kind: self.active.kind,
                rot: to,
                x: self.active.x + kx,
                y: self.active.y + ky,
            };
            if self.fits(cand) {
                self.active = cand;
                self.last_move_was_rotate = true;
                self.reset_lock_if_grounded();
                return true;
            }
        }
        false
    }

    pub fn soft_drop(&mut self) -> bool {
        if self.status != BlocksStatus::Playing {
            return false;
        }
        let mut cand = self.active;
        cand.y += 1;
        if self.fits(cand) {
            self.active = cand;
            self.score += 1;
            self.gravity_accum_ms = 0;
            self.lock_timer_ms = 0;
            self.last_move_was_rotate = false;
            true
        } else {
            false
        }
    }

    pub fn hard_drop(&mut self) -> u32 {
        if self.status != BlocksStatus::Playing {
            return 0;
        }
        let mut dropped = 0u32;
        loop {
            let mut cand = self.active;
            cand.y += 1;
            if self.fits(cand) {
                self.active = cand;
                dropped += 1;
            } else {
                break;
            }
        }
        if dropped > 0 {
            self.last_move_was_rotate = false;
        }
        self.score += (dropped as u64) * 2;
        self.lock_piece();
        dropped
    }

    pub fn hold_piece(&mut self) -> bool {
        if self.status != BlocksStatus::Playing || self.hold_used {
            return false;
        }
        let current = self.active.kind;
        if let Some(prev_hold) = self.hold.replace(current) {
            self.active = ActivePiece::spawn(prev_hold);
            if !self.fits(self.active) {
                self.status = BlocksStatus::GameOver;
            }
        } else {
            self.spawn_next();
        }
        self.hold_used = true;
        self.gravity_accum_ms = 0;
        self.lock_timer_ms = 0;
        self.lock_resets = 0;
        self.last_move_was_rotate = false;
        true
    }

    pub fn tick(&mut self, dt_ms: u64) {
        if self.status != BlocksStatus::Playing {
            return;
        }
        let dt = dt_ms.min(100);
        if self.is_grounded() {
            self.lock_timer_ms = self.lock_timer_ms.saturating_add(dt);
            if self.lock_timer_ms >= LOCK_DELAY_MS {
                self.lock_piece();
            }
        } else {
            self.lock_timer_ms = 0;
            self.gravity_accum_ms = self.gravity_accum_ms.saturating_add(dt);
            let step = self.gravity_interval_ms();
            while self.gravity_accum_ms >= step && self.status == BlocksStatus::Playing {
                self.gravity_accum_ms -= step;
                let mut cand = self.active;
                cand.y += 1;
                if self.fits(cand) {
                    self.active = cand;
                    self.last_move_was_rotate = false;
                } else {
                    break;
                }
            }
        }
    }

    fn reset_lock_if_grounded(&mut self) {
        if self.is_grounded() && self.lock_resets < MAX_LOCK_RESETS {
            self.lock_timer_ms = 0;
            self.lock_resets += 1;
        }
    }

    fn is_t_spin(&self) -> bool {
        if self.active.kind != PieceKind::T || !self.last_move_was_rotate {
            return false;
        }
        let cx = self.active.x + 1;
        let cy = self.active.y + 1;
        let corners = [
            (cx - 1, cy - 1),
            (cx + 1, cy - 1),
            (cx - 1, cy + 1),
            (cx + 1, cy + 1),
        ];
        let mut occupied = 0u8;
        for (x, y) in corners {
            if x < 0
                || x >= BOARD_W as i32
                || y < 0
                || y >= TOTAL_H as i32
                || self.board[y as usize * BOARD_W + x as usize] != 0
            {
                occupied += 1;
            }
        }
        occupied >= 3
    }

    fn lock_piece(&mut self) {
        let t_spin = self.is_t_spin();
        let id = self.active.kind.id();
        let mut all_above_visible = true;
        for (cx, cy) in self.active.board_cells() {
            if cy >= HIDDEN_ROWS as i32 {
                all_above_visible = false;
            }
            if cx >= 0 && cx < BOARD_W as i32 && cy >= 0 && cy < TOTAL_H as i32 {
                self.board[cy as usize * BOARD_W + cx as usize] = id;
            }
        }
        if all_above_visible {
            self.status = BlocksStatus::GameOver;
            return;
        }

        // Clear full rows
        let mut cleared = 0u32;
        let mut y = TOTAL_H;
        while y > 0 {
            y -= 1;
            let row_start = y * BOARD_W;
            let full = self.board[row_start..row_start + BOARD_W]
                .iter()
                .all(|&c| c != 0);
            if full {
                cleared += 1;
                // Shift rows above down by 1
                for move_y in (1..=y).rev() {
                    let dst = move_y * BOARD_W;
                    let src = (move_y - 1) * BOARD_W;
                    for col in 0..BOARD_W {
                        self.board[dst + col] = self.board[src + col];
                    }
                }
                self.board[..BOARD_W].fill(0);
                y += 1; // re-check this row index
            }
        }

        if cleared > 0 {
            self.combo += 1;
            let difficult = cleared == 4 || t_spin;
            let base: u64 = if t_spin {
                match cleared {
                    1 => 800,
                    2 => 1200,
                    _ => 1600,
                }
            } else {
                match cleared {
                    1 => 100,
                    2 => 300,
                    3 => 500,
                    _ => 800,
                }
            };
            let b2b_bonus = difficult && self.back_to_back;
            let mut pts = base * (self.level as u64);
            if b2b_bonus {
                pts = pts * 3 / 2;
            }
            let combo_pts = if self.combo > 0 {
                50 * (self.combo as u64) * (self.level as u64)
            } else {
                0
            };
            self.score += pts + combo_pts;
            self.lines += cleared;
            self.level = 1 + self.lines / 10;
            self.back_to_back = difficult;

            let name = if t_spin {
                match cleared {
                    1 => "T-Spin Single",
                    2 => "T-Spin Double",
                    _ => "T-Spin Triple",
                }
            } else {
                match cleared {
                    1 => "Single",
                    2 => "Double",
                    3 => "Triple",
                    _ => "Quad",
                }
            };
            if self.combo > 0 && b2b_bonus {
                self.last_event = format!("{name} B2B x{} (+{})", self.combo + 1, pts + combo_pts);
            } else if self.combo > 0 {
                self.last_event =
                    format!("{name} Combo x{} (+{})", self.combo + 1, pts + combo_pts);
            } else if b2b_bonus {
                self.last_event = format!("{name} B2B (+{pts})");
            } else {
                self.last_event = format!("{name} (+{pts})");
            }
        } else {
            self.combo = -1;
            if t_spin {
                let pts = 400 * (self.level as u64);
                self.score += pts;
                self.last_event = format!("T-Spin (+{pts})");
            }
        }

        self.hold_used = false;
        self.gravity_accum_ms = 0;
        self.lock_timer_ms = 0;
        self.lock_resets = 0;
        self.last_move_was_rotate = false;
        self.spawn_next();
    }

    fn refill_bag(&mut self) {
        let mut bag = PieceKind::ALL;
        self.rng.shuffle(&mut bag);
        for p in bag {
            self.queue.push_back(p);
        }
    }

    fn spawn_next(&mut self) {
        if self.queue.len() < 7 {
            self.refill_bag();
        }
        let kind = self.queue.pop_front().unwrap_or(PieceKind::T);
        let piece = ActivePiece::spawn(kind);
        self.active = piece;
        if !self.fits(piece) {
            self.status = BlocksStatus::GameOver;
        }
    }
}
