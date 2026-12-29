//! Snake engine: smooth sub-cell interpolation, growing speed, walls or wrap-around,
//! obstacle levels, bonus food, and high scores.

use alloc::collections::VecDeque;
use alloc::vec;
use alloc::vec::Vec;

use crate::rng::Rng;

pub const SNAKE_COLS: usize = 22;
pub const SNAKE_ROWS: usize = 18;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnakeDir {
    Up,
    Down,
    Left,
    Right,
}

impl SnakeDir {
    pub fn delta(self) -> (i32, i32) {
        match self {
            Self::Up => (0, -1),
            Self::Down => (0, 1),
            Self::Left => (-1, 0),
            Self::Right => (1, 0),
        }
    }

    pub fn is_opposite(self, other: Self) -> bool {
        matches!(
            (self, other),
            (Self::Up, Self::Down)
                | (Self::Down, Self::Up)
                | (Self::Left, Self::Right)
                | (Self::Right, Self::Left)
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnakeStatus {
    Ready,
    Playing,
    GameOver,
    Victory,
}

pub const LEVEL_NAMES: [&str; 5] = [
    "1: Open Field",
    "2: Center Gate",
    "3: Four Pillars",
    "4: Cross Roads",
    "5: Twin Chambers",
];

pub struct SnakeGame {
    pub cols: usize,
    pub rows: usize,
    pub wrap: bool,
    pub level: usize,
    pub obstacles: Vec<bool>,
    pub body: VecDeque<(usize, usize)>,
    pub prev_tail: (usize, usize),
    pub grew_last_step: bool,
    pub dir: SnakeDir,
    pub input_queue: VecDeque<SnakeDir>,
    pub food: (usize, usize),
    pub bonus_food: Option<((usize, usize), u64)>,
    pub apples_eaten: u32,
    pub score: u32,
    pub status: SnakeStatus,
    pub accum_ms: f32,
    pub new_best: bool,
    rng: Rng,
}

impl SnakeGame {
    pub fn new(wrap: bool, level: usize, seed: u64) -> Self {
        let lvl = level.min(LEVEL_NAMES.len() - 1);
        let obstacles = build_level_obstacles(SNAKE_COLS, SNAKE_ROWS, lvl);
        let mut body = VecDeque::new();
        // Safe starting row at y = 2 (clear on all 5 levels)
        let start_y = 2;
        body.push_back((6, start_y));
        body.push_back((5, start_y));
        body.push_back((4, start_y));
        body.push_back((3, start_y));
        let mut game = Self {
            cols: SNAKE_COLS,
            rows: SNAKE_ROWS,
            wrap,
            level: lvl,
            obstacles,
            body,
            prev_tail: (2, start_y),
            grew_last_step: false,
            dir: SnakeDir::Right,
            input_queue: VecDeque::new(),
            food: (14, start_y),
            bonus_food: None,
            apples_eaten: 0,
            score: 0,
            status: SnakeStatus::Ready,
            accum_ms: 0.0,
            new_best: false,
            rng: Rng::from_seed(seed),
        };
        game.spawn_food();
        game
    }

    pub fn step_interval_ms(&self) -> f32 {
        let base = 165.0 - (self.level as f32) * 8.0;
        let faster = (self.apples_eaten as f32) * 3.5;
        (base - faster).clamp(64.0, 165.0)
    }

    pub fn speed_label_x(&self) -> f32 {
        165.0 / self.step_interval_ms()
    }

    pub fn progress(&self) -> f32 {
        if self.status != SnakeStatus::Playing {
            return 1.0;
        }
        (self.accum_ms / self.step_interval_ms()).clamp(0.0, 1.0)
    }

    pub fn is_obstacle(&self, x: usize, y: usize) -> bool {
        self.obstacles[y * self.cols + x]
    }

    pub fn queue_dir(&mut self, next: SnakeDir) {
        if matches!(self.status, SnakeStatus::GameOver | SnakeStatus::Victory) {
            return;
        }
        if self.status == SnakeStatus::Ready {
            self.status = SnakeStatus::Playing;
        }
        let ref_dir = self.input_queue.back().copied().unwrap_or(self.dir);
        if next != ref_dir && !ref_dir.is_opposite(next) && self.input_queue.len() < 2 {
            self.input_queue.push_back(next);
        }
    }

    pub fn start(&mut self) {
        if self.status == SnakeStatus::Ready {
            self.status = SnakeStatus::Playing;
        }
    }

    pub fn tick(&mut self, dt_ms: f32) -> bool {
        if self.status != SnakeStatus::Playing {
            return false;
        }
        if let Some((pos, rem)) = self.bonus_food {
            let next_rem = rem.saturating_sub(dt_ms as u64);
            if next_rem == 0 {
                self.bonus_food = None;
            } else {
                self.bonus_food = Some((pos, next_rem));
            }
        }
        self.accum_ms += dt_ms.min(120.0);
        let mut stepped = false;
        while self.accum_ms >= self.step_interval_ms() && self.status == SnakeStatus::Playing {
            self.accum_ms -= self.step_interval_ms();
            self.step_once();
            stepped = true;
        }
        stepped
    }

    pub fn step_once(&mut self) {
        if self.status == SnakeStatus::Ready {
            self.status = SnakeStatus::Playing;
        }
        if self.status != SnakeStatus::Playing {
            return;
        }
        if let Some(next_dir) = self.input_queue.pop_front()
            && !self.dir.is_opposite(next_dir)
        {
            self.dir = next_dir;
        }
        let (hx, hy) = *self.body.front().expect("snake has head");
        let (dx, dy) = self.dir.delta();
        let nx_i = hx as i32 + dx;
        let ny_i = hy as i32 + dy;

        let (nx, ny) = if self.wrap {
            (
                nx_i.rem_euclid(self.cols as i32) as usize,
                ny_i.rem_euclid(self.rows as i32) as usize,
            )
        } else {
            if nx_i < 0 || ny_i < 0 || nx_i >= self.cols as i32 || ny_i >= self.rows as i32 {
                self.status = SnakeStatus::GameOver;
                return;
            }
            (nx_i as usize, ny_i as usize)
        };

        if self.is_obstacle(nx, ny) {
            self.status = SnakeStatus::GameOver;
            return;
        }

        let ate_food = (nx, ny) == self.food;
        let ate_bonus = self.bonus_food.is_some_and(|(bp, _)| bp == (nx, ny));
        let will_grow = ate_food || ate_bonus;

        // Moving into current tail cell is legal when not growing
        let check_len = if will_grow {
            self.body.len()
        } else {
            self.body.len().saturating_sub(1)
        };
        if self.body.iter().take(check_len).any(|&seg| seg == (nx, ny)) {
            self.status = SnakeStatus::GameOver;
            return;
        }

        self.body.push_front((nx, ny));
        if will_grow {
            self.grew_last_step = true;
            if let Some(&tail) = self.body.back() {
                self.prev_tail = tail;
            }
        } else {
            self.grew_last_step = false;
            if let Some(old_tail) = self.body.pop_back() {
                self.prev_tail = old_tail;
            }
        }

        if ate_food {
            self.apples_eaten += 1;
            self.score += 10 + (self.level as u32) * 2;
            self.spawn_food();
            if self.apples_eaten.is_multiple_of(5) && self.bonus_food.is_none() {
                self.spawn_bonus();
            }
        }
        if ate_bonus {
            self.score += 35 + (self.level as u32) * 5;
            self.bonus_food = None;
        }
    }

    fn free_cells(&self) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        for y in 0..self.rows {
            for x in 0..self.cols {
                if self.is_obstacle(x, y) {
                    continue;
                }
                if self.body.iter().any(|&seg| seg == (x, y)) {
                    continue;
                }
                if self.bonus_food.is_some_and(|(bp, _)| bp == (x, y)) {
                    continue;
                }
                out.push((x, y));
            }
        }
        out
    }

    fn spawn_food(&mut self) {
        let free = self.free_cells();
        if free.is_empty() {
            self.status = SnakeStatus::Victory;
            return;
        }
        let pick = self.rng.gen_range(free.len());
        self.food = free[pick];
    }

    fn spawn_bonus(&mut self) {
        let free: Vec<_> = self
            .free_cells()
            .into_iter()
            .filter(|&p| p != self.food)
            .collect();
        if free.is_empty() {
            return;
        }
        let pick = self.rng.gen_range(free.len());
        self.bonus_food = Some((free[pick], 7000));
    }
}

pub fn build_level_obstacles(cols: usize, rows: usize, level: usize) -> Vec<bool> {
    let mut obs = vec![false; cols * rows];
    let mut set = |x: usize, y: usize| {
        if x < cols && y < rows {
            obs[y * cols + x] = true;
        }
    };
    match level {
        0 => {}
        1 => {
            // Center Gate: two horizontal bars with central pass-through
            for x in 4..9 {
                set(x, rows / 2);
            }
            for x in (cols - 9)..(cols - 4) {
                set(x, rows / 2);
            }
        }
        2 => {
            // Four symmetric L-pillars
            for &(px, py) in &[(4, 5), (cols - 5, 5), (4, rows - 6), (cols - 5, rows - 6)] {
                set(px, py);
                set(if px < cols / 2 { px + 1 } else { px - 1 }, py);
                set(px, if py < rows / 2 { py + 1 } else { py - 1 });
            }
        }
        3 => {
            // Cross Roads with center opening
            let cx = cols / 2;
            let cy = rows / 2;
            for y in 4..(cy - 1) {
                set(cx, y);
            }
            for y in (cy + 2)..(rows - 4) {
                set(cx, y);
            }
            for x in 4..(cx - 2) {
                set(x, cy);
            }
            for x in (cx + 3)..(cols - 4) {
                set(x, cy);
            }
        }
        _ => {
            // Twin Chambers: vertical divider + inner side shelves
            let cx = cols / 2;
            for y in 4..(rows - 4) {
                if y != rows / 2 && y != rows / 2 - 1 {
                    set(cx, y);
                }
            }
            for x in 3..7 {
                set(x, 6);
                set(x, rows - 7);
            }
            for x in (cols - 7)..(cols - 3) {
                set(x, 6);
                set(x, rows - 7);
            }
        }
    }
    obs
}
