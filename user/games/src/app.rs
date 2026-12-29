//! Unified Ferrite UI for Mines, Snake, and Blocks.
//! Flat, theme-aware, steady timing, focus-loss pause, and per-cell dirty redraw caching.

use alloc::format;
use alloc::string::String;
use core::time::Duration;
use fe_abi::input::{
    KEY_A, KEY_C, KEY_D, KEY_DOWN, KEY_ENTER, KEY_ESC, KEY_F, KEY_KPENTER, KEY_LEFT, KEY_P, KEY_R,
    KEY_RIGHT, KEY_S, KEY_SPACE, KEY_UP, KEY_W, KEY_X, KEY_Z,
};
use fe_font::Weight;
use fe_gfx::{Color, Point, RectF};
use fe_ui::{Align, App, PointerButton, StackLayout, TextStyle, Ui, UiEvent};

use crate::blocks::{BOARD_W, BlocksGame, BlocksStatus, HIDDEN_ROWS, PieceKind, VISIBLE_H};
use crate::cache::{CellPaintCache, hash_layout_sig};
use crate::config::{GameKind, GamesConfig, MinesPreset, format_time_ms, format_time_secs};
use crate::mines::{CellCover, MinesGame, MinesStatus};
use crate::snake::{LEVEL_NAMES, SnakeDir, SnakeGame, SnakeStatus};

fn floor_f32(v: f32) -> f32 {
    let i = v as i32;
    if v < i as f32 {
        (i - 1) as f32
    } else {
        i as f32
    }
}

fn round_u32(v: f32) -> u32 {
    if v <= 0.0 { 0 } else { (v + 0.5) as u32 }
}

fn inset_xy(r: RectF, dx: f32, dy: f32) -> RectF {
    RectF::new(
        r.x + dx,
        r.y + dy,
        (r.w - dx * 2.0).max(0.0),
        (r.h - dy * 2.0).max(0.0),
    )
}

fn color_bits(c: Color) -> u64 {
    ((c.r as u64) << 24) | ((c.g as u64) << 16) | ((c.b as u64) << 8) | (c.a as u64)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PauseReason {
    User,
    FocusLost,
}

pub struct GamesApp {
    config: GamesConfig,
    persist_config: bool,
    config_dirty: bool,
    active_game: GameKind,
    paused: Option<PauseReason>,
    window_focused: bool,
    last_tick: Option<fe_ulib::time::Instant>,
    manual_clock: bool,
    seed_counter: u64,

    pub mines: MinesGame,
    pub snake: SnakeGame,
    pub blocks: BlocksGame,

    mines_cache: CellPaintCache,
    snake_cache: CellPaintCache,
    blocks_cache: CellPaintCache,

    status_notice: Option<String>,
    last_window_size: (u32, u32),
}

impl GamesApp {
    pub fn new(mut config: GamesConfig, initial_game: Option<GameKind>) -> Self {
        let active_game = initial_game.unwrap_or(config.last_game);
        config.last_game = active_game;
        let base_seed = (fe_ulib::time::SystemTime::now()
            .duration_since(fe_ulib::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(1))
            ^ 0xA5A5_5A5A_1234_5678;
        Self::new_internal(config, active_game, true, false, base_seed)
    }

    pub fn new_deterministic(
        mut config: GamesConfig,
        initial_game: GameKind,
        seed: u64,
        persist_config: bool,
    ) -> Self {
        config.last_game = initial_game;
        Self::new_internal(config, initial_game, persist_config, true, seed)
    }

    fn new_internal(
        config: GamesConfig,
        active_game: GameKind,
        persist_config: bool,
        manual_clock: bool,
        seed: u64,
    ) -> Self {
        let mines = MinesGame::new(
            config.mines_preset,
            config.mines_custom_w,
            config.mines_custom_h,
            config.mines_custom_count,
            config.mines_no_guess,
            seed.wrapping_add(1),
        );
        let snake = SnakeGame::new(config.snake_wrap, config.snake_level, seed.wrapping_add(2));
        let blocks = BlocksGame::new(seed.wrapping_add(3));
        let last_window_size = (config.window_width, config.window_height);
        Self {
            config,
            persist_config,
            config_dirty: false,
            active_game,
            paused: None,
            window_focused: true,
            last_tick: if manual_clock {
                None
            } else {
                Some(fe_ulib::time::Instant::now())
            },
            manual_clock,
            seed_counter: seed.wrapping_add(10),
            mines,
            snake,
            blocks,
            mines_cache: CellPaintCache::new(),
            snake_cache: CellPaintCache::new(),
            blocks_cache: CellPaintCache::new(),
            status_notice: None,
            last_window_size,
        }
    }

    fn next_seed(&mut self) -> u64 {
        self.seed_counter = self.seed_counter.wrapping_add(0x9E37_79B9_7F4A_7C15);
        self.seed_counter
    }

    pub fn active_game(&self) -> GameKind {
        self.active_game
    }

    pub fn config(&self) -> &GamesConfig {
        &self.config
    }

    pub fn is_paused(&self) -> bool {
        self.paused.is_some()
    }

    pub fn pause_reason(&self) -> Option<PauseReason> {
        self.paused
    }

    pub fn last_dirty_cells(&self) -> usize {
        match self.active_game {
            GameKind::Mines => self.mines_cache.last_dirty_cells(),
            GameKind::Snake => self.snake_cache.last_dirty_cells(),
            GameKind::Blocks => self.blocks_cache.last_dirty_cells(),
        }
    }

    pub fn set_game(&mut self, kind: GameKind) {
        if self.active_game != kind {
            self.active_game = kind;
            self.config.last_game = kind;
            self.config_dirty = true;
            self.paused = None;
            self.status_notice = None;
            if !self.manual_clock {
                self.last_tick = Some(fe_ulib::time::Instant::now());
            }
        }
    }

    fn is_current_game_finished(&self) -> bool {
        match self.active_game {
            GameKind::Mines => matches!(self.mines.status, MinesStatus::Won | MinesStatus::Lost),
            GameKind::Snake => {
                matches!(
                    self.snake.status,
                    SnakeStatus::GameOver | SnakeStatus::Victory
                )
            }
            GameKind::Blocks => self.blocks.status == BlocksStatus::GameOver,
        }
    }

    pub fn toggle_pause(&mut self) {
        if self.paused.is_some() {
            self.paused = None;
            if !self.manual_clock {
                self.last_tick = Some(fe_ulib::time::Instant::now());
            }
        } else if self.is_current_game_running() {
            self.paused = Some(PauseReason::User);
        }
    }

    pub fn resume(&mut self) {
        self.paused = None;
        if !self.manual_clock {
            self.last_tick = Some(fe_ulib::time::Instant::now());
        }
    }

    pub fn new_current_game(&mut self) {
        self.paused = None;
        self.status_notice = None;
        let seed = self.next_seed();
        match self.active_game {
            GameKind::Mines => {
                self.mines = MinesGame::new(
                    self.config.mines_preset,
                    self.config.mines_custom_w,
                    self.config.mines_custom_h,
                    self.config.mines_custom_count,
                    self.config.mines_no_guess,
                    seed,
                );
                self.mines_cache.invalidate();
            }
            GameKind::Snake => {
                self.snake = SnakeGame::new(self.config.snake_wrap, self.config.snake_level, seed);
                self.snake_cache.invalidate();
            }
            GameKind::Blocks => {
                self.blocks = BlocksGame::new(seed);
                self.blocks_cache.invalidate();
            }
        }
        if !self.manual_clock {
            self.last_tick = Some(fe_ulib::time::Instant::now());
        }
    }

    fn is_current_game_running(&self) -> bool {
        match self.active_game {
            GameKind::Mines => self.mines.status == MinesStatus::Playing,
            GameKind::Snake => self.snake.status == SnakeStatus::Playing,
            GameKind::Blocks => self.blocks.status == BlocksStatus::Playing,
        }
    }

    /// Deterministic clock advancement (also called automatically by real-time update).
    pub fn advance_ms(&mut self, dt_ms: u64) {
        if self.paused.is_some() || dt_ms == 0 {
            return;
        }
        let phys_dt = dt_ms.min(100);
        match self.active_game {
            GameKind::Mines => {
                self.mines.tick(dt_ms.min(5_000));
            }
            GameKind::Snake => {
                let prev = self.snake.status;
                self.snake.tick(phys_dt as f32);
                if prev == SnakeStatus::Playing
                    && matches!(
                        self.snake.status,
                        SnakeStatus::GameOver | SnakeStatus::Victory
                    )
                {
                    self.on_snake_finished();
                } else if self.snake.score > self.config.snake_best() {
                    self.config.record_snake_score(self.snake.score);
                    self.snake.new_best = true;
                    self.config_dirty = true;
                }
            }
            GameKind::Blocks => {
                let prev = self.blocks.status;
                self.blocks.tick(phys_dt);
                self.check_blocks_records(prev);
            }
        }
    }

    fn on_mines_updated(&mut self, prev: MinesStatus) {
        if prev != MinesStatus::Won
            && self.mines.status == MinesStatus::Won
            && self
                .config
                .record_mines_time(self.mines.preset, self.mines.elapsed_ms)
        {
            self.mines.new_best = true;
            self.config_dirty = true;
        }
    }

    fn on_snake_finished(&mut self) {
        if self.config.record_snake_score(self.snake.score) {
            self.snake.new_best = true;
            self.config_dirty = true;
        }
    }

    fn check_blocks_records(&mut self, prev: BlocksStatus) {
        if (self.blocks.score > self.config.blocks_best_score
            || (prev == BlocksStatus::Playing && self.blocks.status == BlocksStatus::GameOver))
            && self
                .config
                .record_blocks_score(self.blocks.score, self.blocks.lines)
        {
            self.blocks.new_best = true;
            self.config_dirty = true;
        }
    }

    fn flush_config(&mut self) {
        if !self.config_dirty {
            return;
        }
        self.config_dirty = false;
        if self.persist_config
            && let Err(err) = self.config.save()
        {
            self.status_notice = Some(err);
        }
    }

    fn draw_aligned_text(
        ui: &mut Ui<'_>,
        rect: RectF,
        text: &str,
        style: TextStyle,
        color: Color,
        align: Align,
    ) {
        let ts = TextStyle {
            color: color.premultiplied(),
            ..style
        };
        let m = ui.measure_text(text, ts);
        let x = match align {
            Align::Left => rect.x,
            Align::Center => rect.x + ((rect.w - m.w) * 0.5).max(0.0),
            Align::Right => rect.x + (rect.w - m.w).max(0.0),
        };
        let y = rect.y + ((rect.h - m.h) * 0.5).max(0.0);
        let mut p = ui.painter();
        p.with_clip(rect, |p| {
            p.text(Point::new(x, y), text, ts);
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_pill_button(
        ui: &mut Ui<'_>,
        id_salt: (&str, u64),
        rect: RectF,
        label: &str,
        active: bool,
        accent: bool,
        disabled: bool,
    ) -> bool {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        let id = ui.make_id(id_salt);
        let resp = ui.interact(id, rect, !disabled);
        ui.record_widget(id, "button", label, rect);

        let (bg, fg, border) = if disabled {
            (colors.surface2, colors.text3, colors.line)
        } else if active || accent {
            (
                if resp.pressed {
                    colors.accent_pressed
                } else if resp.hovered {
                    colors.accent_hover
                } else {
                    colors.accent
                },
                colors.on_accent,
                colors.accent,
            )
        } else {
            (
                if resp.pressed {
                    colors.surface3
                } else if resp.hovered {
                    colors.surface2
                } else {
                    colors.surface
                },
                colors.text,
                if resp.hovered {
                    colors.line_strong
                } else {
                    colors.line
                },
            )
        };

        {
            let mut p = ui.painter();
            p.fill_round_rect(rect, metrics.radius_control, bg);
            p.stroke_round_rect(rect, metrics.radius_control, 1.0, border);
            if resp.focused {
                p.focus_ring(
                    rect,
                    metrics.radius_control,
                    metrics.focus_width,
                    metrics.focus_gap,
                    colors.accent,
                );
            }
        }
        Self::draw_aligned_text(
            ui,
            inset_xy(rect, 6.0, 0.0),
            label,
            TextStyle {
                weight: Weight::MEDIUM,
                ..ui.fonts().body
            },
            fg,
            Align::Center,
        );
        !disabled && resp.clicked
    }

    fn draw_header(&mut self, ui: &mut Ui<'_>, rect: RectF) {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        {
            let mut p = ui.painter();
            p.fill_rect(rect, colors.surface2);
            p.hline(rect.x, rect.bottom() - 1.0, rect.w, colors.line);
        }
        let inner = inset_xy(rect, metrics.space_3, 8.0);
        let seg_w = 248.0_f32.min(inner.w * 0.42);
        let mut idx = self.active_game.index();
        ui.with_rect(
            RectF::new(inner.x, inner.y + 1.0, seg_w, 32.0),
            StackLayout::row(0.0),
            |ui| {
                ui.segmented_control(&["Mines", "Snake", "Blocks"], &mut idx);
            },
        );
        let next_game = GameKind::from_index(idx);
        if next_game != self.active_game {
            self.set_game(next_game);
            ui.request_repaint();
        }

        // Right-aligned New Game + Pause buttons
        let new_w = 96.0_f32;
        let pause_w = 88.0_f32;
        let new_r = RectF::new(inner.right() - new_w, inner.y + 1.0, new_w, 32.0);
        let pause_r = RectF::new(new_r.x - 8.0 - pause_w, inner.y + 1.0, pause_w, 32.0);

        if Self::draw_pill_button(
            ui,
            ("hdr_pause", 0),
            pause_r,
            if self.paused.is_some() {
                "Resume"
            } else {
                "Pause"
            },
            self.paused.is_some(),
            false,
            !self.is_current_game_running() && self.paused.is_none(),
        ) {
            self.toggle_pause();
            ui.request_repaint();
        }
        if Self::draw_pill_button(ui, ("hdr_new", 1), new_r, "New Game", false, true, false) {
            self.new_current_game();
            ui.request_repaint();
        }

        // Center HUD summary
        let hud_x = inner.x + seg_w + 14.0;
        let hud_w = (pause_r.x - hud_x - 12.0).max(0.0);
        if hud_w >= 120.0 {
            let hud_text = match self.active_game {
                GameKind::Mines => format!(
                    "Mines: {}   |   Time: {}",
                    self.mines.mines_remaining(),
                    format_time_secs(self.mines.elapsed_ms)
                ),
                GameKind::Snake => format!(
                    "Score: {}   |   Length: {}   |   Speed: {:.1}x",
                    self.snake.score,
                    self.snake.body.len(),
                    self.snake.speed_label_x()
                ),
                GameKind::Blocks => format!(
                    "Score: {}   |   Level: {}   |   Lines: {}",
                    self.blocks.score, self.blocks.level, self.blocks.lines
                ),
            };
            Self::draw_aligned_text(
                ui,
                RectF::new(hud_x, inner.y, hud_w, inner.h),
                &hud_text,
                ui.fonts().mono,
                colors.text,
                Align::Center,
            );
        }
    }

    fn draw_footer(&self, ui: &mut Ui<'_>, rect: RectF) {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        {
            let mut p = ui.painter();
            p.fill_rect(rect, colors.surface2);
            p.hline(rect.x, rect.y, rect.w, colors.line);
        }
        let inner = inset_xy(rect, metrics.space_3, 0.0);
        let left = match self.active_game {
            GameKind::Mines => format!(
                "Mines {}x{}  |  {}  |  Ctrl+1..3 switch",
                self.mines.width,
                self.mines.height,
                if self.mines.no_guess {
                    "No-Guess on"
                } else {
                    "Classic random"
                }
            ),
            GameKind::Snake => format!(
                "Snake {}  |  {}  |  P pause",
                LEVEL_NAMES[self.snake.level],
                if self.snake.wrap {
                    "Wrap edges"
                } else {
                    "Solid walls"
                }
            ),
            GameKind::Blocks => {
                if self.blocks.last_event.is_empty() {
                    "Blocks SRS  |  7-bag + wall kicks  |  P pause".into()
                } else {
                    format!("Blocks  |  {}", self.blocks.last_event)
                }
            }
        };
        let right = if let Some(ref err) = self.status_notice {
            err.clone()
        } else if self.paused == Some(PauseReason::FocusLost) {
            "Paused automatically while unfocused".into()
        } else if self.paused == Some(PauseReason::User) {
            "Paused (press P or Resume)".into()
        } else {
            format!("Changed cells: {}", self.last_dirty_cells())
        };
        let split = inner.w * 0.56;
        Self::draw_aligned_text(
            ui,
            RectF::new(inner.x, inner.y, split, inner.h),
            &left,
            ui.fonts().caption,
            colors.text3,
            Align::Left,
        );
        Self::draw_aligned_text(
            ui,
            RectF::new(inner.x + split, inner.y, inner.w - split, inner.h),
            &right,
            ui.fonts().caption,
            if self.status_notice.is_some() {
                colors.danger
            } else {
                colors.text3
            },
            Align::Right,
        );
    }

    fn draw_overlay_card(
        &mut self,
        ui: &mut Ui<'_>,
        board_rect: RectF,
        title: &str,
        subtitle: &str,
        button_label: &str,
        is_resume: bool,
    ) {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        {
            let mut p = ui.painter();
            let scrim = if colors.desktop.r < 80 {
                Color::rgba(10, 14, 18, 175)
            } else {
                Color::rgba(240, 244, 248, 185)
            };
            p.fill_round_rect(board_rect, metrics.radius_window, scrim);
        }
        let cw = 290.0_f32.min(board_rect.w - 24.0);
        let ch = 136.0_f32;
        let card = RectF::new(
            board_rect.x + (board_rect.w - cw) * 0.5,
            board_rect.y + (board_rect.h - ch) * 0.5,
            cw,
            ch,
        );
        {
            let mut p = ui.painter();
            p.fill_round_rect(card, metrics.radius_window, colors.surface);
            p.stroke_round_rect(card, metrics.radius_window, 1.0, colors.line_strong);
        }
        Self::draw_aligned_text(
            ui,
            RectF::new(card.x + 12.0, card.y + 14.0, card.w - 24.0, 28.0),
            title,
            ui.fonts().section_title,
            colors.text,
            Align::Center,
        );
        Self::draw_aligned_text(
            ui,
            RectF::new(card.x + 12.0, card.y + 46.0, card.w - 24.0, 22.0),
            subtitle,
            ui.fonts().body,
            colors.text2,
            Align::Center,
        );
        let bw = 132.0_f32;
        let btn_r = RectF::new(card.x + (card.w - bw) * 0.5, card.y + 84.0, bw, 34.0);
        if Self::draw_pill_button(
            ui,
            ("overlay_act", 0),
            btn_r,
            button_label,
            false,
            true,
            false,
        ) {
            if is_resume {
                self.resume();
            } else {
                self.new_current_game();
            }
            ui.request_repaint();
        }
    }

    fn draw_mines(&mut self, ui: &mut Ui<'_>, body: RectF) {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        let pad = metrics.space_3;
        let inner = inset_xy(body, pad, pad);
        let side_w = 276.0_f32.min((inner.w * 0.30).max(228.0));
        let gap = 14.0_f32;
        let play_area = RectF::new(
            inner.x,
            inner.y,
            (inner.w - side_w - gap).max(240.0),
            inner.h,
        );
        let side_rect = RectF::new(inner.right() - side_w, inner.y, side_w, inner.h);

        // Keyboard controls when active and unpaused
        if self.paused.is_none() && !self.mines.is_finished() {
            if ui.key_pressed_or_repeat(KEY_LEFT) || ui.key_pressed_or_repeat(KEY_A) {
                self.mines.move_cursor(-1, 0);
                ui.request_repaint();
            } else if ui.key_pressed_or_repeat(KEY_RIGHT) || ui.key_pressed_or_repeat(KEY_D) {
                self.mines.move_cursor(1, 0);
                ui.request_repaint();
            } else if ui.key_pressed_or_repeat(KEY_UP) || ui.key_pressed_or_repeat(KEY_W) {
                self.mines.move_cursor(0, -1);
                ui.request_repaint();
            } else if ui.key_pressed_or_repeat(KEY_DOWN) || ui.key_pressed_or_repeat(KEY_S) {
                self.mines.move_cursor(0, 1);
                ui.request_repaint();
            } else if ui.key_pressed(KEY_SPACE)
                || ui.key_pressed(KEY_ENTER)
                || ui.key_pressed(KEY_KPENTER)
            {
                let prev = self.mines.status;
                let (cx, cy) = self.mines.cursor;
                if self.mines.reveal_or_chord(cx, cy) {
                    self.on_mines_updated(prev);
                    ui.request_repaint();
                }
            } else if ui.key_pressed(KEY_F) {
                let (cx, cy) = self.mines.cursor;
                self.mines.toggle_mark(cx, cy);
                ui.request_repaint();
            }
        }

        // Compute centered square cell grid inside play_area
        let board_pad = 12.0_f32;
        let avail_w = (play_area.w - board_pad * 2.0).max(60.0);
        let avail_h = (play_area.h - board_pad * 2.0).max(60.0);
        let cols = self.mines.width;
        let rows = self.mines.height;
        let cell_sz = floor_f32(
            (avail_w / cols as f32)
                .min(avail_h / rows as f32)
                .clamp(16.0, 44.0),
        );
        let grid_w = cell_sz * cols as f32;
        let grid_h = cell_sz * rows as f32;
        let gx = floor_f32(play_area.x + (play_area.w - grid_w) * 0.5);
        let gy = floor_f32(play_area.y + (play_area.h - grid_h) * 0.5);
        let board_rect = RectF::new(gx - 8.0, gy - 8.0, grid_w + 16.0, grid_h + 16.0);

        {
            let mut p = ui.painter();
            p.fill_round_rect(board_rect, metrics.radius_window, colors.surface);
            p.stroke_round_rect(board_rect, metrics.radius_window, 1.0, colors.line);
        }

        // Pointer interaction on the grid
        let grid_rect = RectF::new(gx, gy, grid_w, grid_h);
        let grid_id = ui.make_id("mines_grid");
        let grid_resp = ui.interact(grid_id, grid_rect, self.paused.is_none());
        ui.record_widget(grid_id, "board", "Mines Board", grid_rect);

        let mut hovered_cell: Option<(usize, usize)> = None;
        if let Some(pos) = ui.input().pointer.pos
            && grid_rect.contains(pos.x, pos.y)
        {
            let cx = ((pos.x - gx) / cell_sz) as usize;
            let cy = ((pos.y - gy) / cell_sz) as usize;
            if cx < cols && cy < rows {
                hovered_cell = Some((cx, cy));
            }
        }
        let middle_clicked =
            grid_resp.hovered && ui.input().pointer.just_released == Some(PointerButton::Middle);

        if self.paused.is_none()
            && !self.mines.is_finished()
            && let Some((cx, cy)) = hovered_cell
        {
            if grid_resp.clicked {
                let prev = self.mines.status;
                if self.mines.reveal_or_chord(cx, cy) {
                    self.on_mines_updated(prev);
                    ui.request_repaint();
                }
            } else if grid_resp.secondary_clicked {
                self.mines.toggle_mark(cx, cy);
                ui.request_repaint();
            } else if middle_clicked {
                let prev = self.mines.status;
                if self.mines.chord(cx, cy) {
                    self.on_mines_updated(prev);
                    ui.request_repaint();
                }
            }
        }

        // Per-cell dirty cache redraw
        let theme_sig = color_bits(colors.desktop) ^ (color_bits(colors.accent).rotate_left(17));
        let layout_sig = hash_layout_sig(grid_rect, theme_sig);
        self.mines_cache.begin_frame(cols, rows, layout_sig);

        let dark = colors.desktop.r < 80;
        let num_colors = if dark {
            [
                Color::TRANSPARENT,
                Color::rgb(96, 165, 250),  // 1 blue
                Color::rgb(74, 222, 128),  // 2 green
                Color::rgb(248, 113, 113), // 3 red
                Color::rgb(167, 139, 250), // 4 violet
                Color::rgb(251, 146, 60),  // 5 orange
                Color::rgb(45, 212, 191),  // 6 teal
                Color::rgb(226, 232, 240), // 7 light slate
                Color::rgb(148, 163, 184), // 8 muted
            ]
        } else {
            [
                Color::TRANSPARENT,
                Color::rgb(29, 78, 216),   // 1 blue
                Color::rgb(21, 128, 61),   // 2 green
                Color::rgb(185, 28, 28),   // 3 red
                Color::rgb(109, 40, 217),  // 4 violet
                Color::rgb(194, 65, 12),   // 5 orange
                Color::rgb(15, 118, 110),  // 6 teal
                Color::rgb(30, 41, 59),    // 7 slate
                Color::rgb(100, 116, 139), // 8 gray
            ]
        };

        let font_size = (cell_sz * 0.56).clamp(11.0, 22.0);
        let base_mono = TextStyle {
            size: font_size,
            weight: Weight::BOLD,
            ..ui.fonts().mono
        };
        let lost = self.mines.status == MinesStatus::Lost;

        for y in 0..rows {
            for x in 0..cols {
                let c = self.mines.cell(x, y);
                let is_hover = hovered_cell == Some((x, y)) && self.paused.is_none();
                let is_cursor = self.mines.cursor == (x, y) && !self.mines.is_finished();
                let wrong_flag = lost && c.cover == CellCover::Flagged && !c.mine;
                let key: u64 = (c.cover as u64)
                    | ((c.adjacent as u64) << 4)
                    | ((c.mine as u64) << 8)
                    | ((c.exploded as u64) << 9)
                    | ((wrong_flag as u64) << 10)
                    | ((is_hover as u64) << 11)
                    | ((is_cursor as u64) << 12);

                let cr = RectF::new(
                    gx + x as f32 * cell_sz,
                    gy + y as f32 * cell_sz,
                    cell_sz,
                    cell_sz,
                );
                let tile = inset_xy(cr, 1.0, 1.0);
                let text_w_est = font_size * 0.62;
                let text_h_est = font_size * 1.15;

                self.mines_cache.update_cell(x, y, key, cr, |p| {
                    match c.cover {
                        CellCover::Hidden | CellCover::Flagged | CellCover::Question => {
                            let bg = if wrong_flag {
                                colors.danger_soft
                            } else if is_hover {
                                colors.surface2
                            } else {
                                colors.surface3
                            };
                            p.fill_round_rect(tile, 4.0, bg);
                            p.stroke_round_rect(tile, 4.0, 1.0, colors.line_strong);
                            if c.cover == CellCover::Flagged {
                                // Crisp geometric flag
                                let sx = tile.x + tile.w * 0.36;
                                let top = tile.y + tile.h * 0.22;
                                let bot = tile.y + tile.h * 0.78;
                                p.line(Point::new(sx, top), Point::new(sx, bot), 2.0, colors.text);
                                let fw = tile.w * 0.34;
                                let fh = tile.h * 0.26;
                                p.fill_round_rect(RectF::new(sx, top, fw, fh), 2.0, colors.danger);
                                p.hline(tile.x + tile.w * 0.26, bot, tile.w * 0.42, colors.text2);
                                if wrong_flag {
                                    p.line(
                                        Point::new(tile.x + 4.0, tile.y + 4.0),
                                        Point::new(tile.right() - 4.0, tile.bottom() - 4.0),
                                        2.0,
                                        colors.danger,
                                    );
                                }
                            } else if c.cover == CellCover::Question {
                                let ts = TextStyle {
                                    color: colors.warn.premultiplied(),
                                    ..base_mono
                                };
                                p.text(
                                    Point::new(
                                        tile.x + (tile.w - text_w_est) * 0.5,
                                        tile.y + (tile.h - text_h_est) * 0.5,
                                    ),
                                    "?",
                                    ts,
                                );
                            }
                        }
                        CellCover::Revealed => {
                            let bg = if c.exploded {
                                colors.danger
                            } else if c.mine {
                                colors.danger_soft
                            } else {
                                colors.surface
                            };
                            p.fill_round_rect(tile, 3.0, bg);
                            p.stroke_round_rect(tile, 3.0, 0.75, colors.line);
                            if c.mine {
                                let ctr = Point::new(tile.x + tile.w * 0.5, tile.y + tile.h * 0.5);
                                let rad = (tile.w * 0.26).max(3.5);
                                let mc = if c.exploded {
                                    colors.on_accent
                                } else {
                                    colors.text
                                };
                                p.fill_circle(ctr, rad, mc);
                                p.line(
                                    Point::new(ctr.x - rad * 1.35, ctr.y),
                                    Point::new(ctr.x + rad * 1.35, ctr.y),
                                    1.6,
                                    mc,
                                );
                                p.line(
                                    Point::new(ctr.x, ctr.y - rad * 1.35),
                                    Point::new(ctr.x, ctr.y + rad * 1.35),
                                    1.6,
                                    mc,
                                );
                            } else if c.adjacent > 0 {
                                let col = num_colors[(c.adjacent as usize).min(8)];
                                let ts = TextStyle {
                                    color: col.premultiplied(),
                                    ..base_mono
                                };
                                p.text(
                                    Point::new(
                                        tile.x + (tile.w - text_w_est) * 0.5,
                                        tile.y + (tile.h - text_h_est) * 0.5,
                                    ),
                                    format!("{}", c.adjacent),
                                    ts,
                                );
                            }
                        }
                    }
                    if is_cursor {
                        p.stroke_round_rect(tile, 4.0, 2.0, colors.accent);
                    }
                });
            }
        }
        if self.paused.is_some() {
            let mut p = ui.painter();
            p.fill_round_rect(board_rect, metrics.radius_window, colors.surface2);
            p.stroke_round_rect(board_rect, metrics.radius_window, 1.0, colors.line);
        } else {
            let mut p = ui.painter();
            self.mines_cache.emit(&mut p);
        }

        // Overlays for Pause / Victory / Loss
        if let Some(reason) = self.paused {
            let sub = if reason == PauseReason::FocusLost {
                "Window unfocused. Timer stopped."
            } else {
                "Board hidden while paused."
            };
            self.draw_overlay_card(ui, board_rect, "Paused", sub, "Resume", true);
        } else if self.mines.status == MinesStatus::Won {
            let sub = if self.mines.new_best {
                format!("New best time: {}", format_time_ms(self.mines.elapsed_ms))
            } else {
                format!("Cleared in {}", format_time_ms(self.mines.elapsed_ms))
            };
            self.draw_overlay_card(ui, board_rect, "Board Cleared", &sub, "Play Again", false);
        } else if self.mines.status == MinesStatus::Lost {
            self.draw_overlay_card(
                ui,
                board_rect,
                "Mine Triggered",
                "Press New Game or R to try again.",
                "Play Again",
                false,
            );
        }

        // Right sidebar
        self.draw_mines_sidebar(ui, side_rect);
    }

    fn draw_mines_sidebar(&mut self, ui: &mut Ui<'_>, rect: RectF) {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        {
            let mut p = ui.painter();
            p.fill_round_rect(rect, metrics.radius_window, colors.surface);
            p.stroke_round_rect(rect, metrics.radius_window, 1.0, colors.line);
        }
        let inner = inset_xy(rect, 12.0, 12.0);
        let mut y = inner.y;

        Self::draw_aligned_text(
            ui,
            RectF::new(inner.x, y, inner.w, 18.0),
            "BOARD SIZE",
            ui.fonts().caption,
            colors.text3,
            Align::Left,
        );
        y += 22.0;

        let presets = [
            MinesPreset::Beginner,
            MinesPreset::Intermediate,
            MinesPreset::Expert,
            MinesPreset::Custom,
        ];
        let half_w = (inner.w - 6.0) * 0.5;
        for (i, &preset) in presets.iter().enumerate() {
            let col = i % 2;
            let row = i / 2;
            let br = RectF::new(
                inner.x + col as f32 * (half_w + 6.0),
                y + row as f32 * 36.0,
                half_w,
                30.0,
            );
            if Self::draw_pill_button(
                ui,
                ("m_preset", i as u64),
                br,
                preset.label(),
                self.config.mines_preset == preset,
                false,
                false,
            ) {
                self.config.mines_preset = preset;
                self.config_dirty = true;
                self.new_current_game();
                ui.request_repaint();
            }
        }
        y += 76.0;

        if self.config.mines_preset == MinesPreset::Custom {
            let mut changed = false;
            let rows_cfg: [(&str, usize, usize, usize, u64); 3] = [
                ("Width", self.config.mines_custom_w, 5, 30, 0),
                ("Height", self.config.mines_custom_h, 5, 24, 1),
                (
                    "Mines",
                    self.config.mines_custom_count,
                    1,
                    (self.config.mines_custom_w * self.config.mines_custom_h)
                        .saturating_sub(9)
                        .max(1),
                    2,
                ),
            ];
            for (label, val, min_v, max_v, id_idx) in rows_cfg {
                Self::draw_aligned_text(
                    ui,
                    RectF::new(inner.x, y, 76.0, 26.0),
                    label,
                    ui.fonts().body,
                    colors.text2,
                    Align::Left,
                );
                let minus_r = RectF::new(inner.right() - 104.0, y, 28.0, 26.0);
                let val_r = RectF::new(inner.right() - 72.0, y, 40.0, 26.0);
                let plus_r = RectF::new(inner.right() - 28.0, y, 28.0, 26.0);
                if Self::draw_pill_button(
                    ui,
                    ("mc_minus", id_idx),
                    minus_r,
                    "-",
                    false,
                    false,
                    val <= min_v,
                ) {
                    match id_idx {
                        0 => self.config.mines_custom_w = (val - 1).max(min_v),
                        1 => self.config.mines_custom_h = (val - 1).max(min_v),
                        _ => self.config.mines_custom_count = (val - 1).max(min_v),
                    }
                    changed = true;
                }
                Self::draw_aligned_text(
                    ui,
                    val_r,
                    &format!("{val}"),
                    ui.fonts().mono,
                    colors.text,
                    Align::Center,
                );
                if Self::draw_pill_button(
                    ui,
                    ("mc_plus", id_idx),
                    plus_r,
                    "+",
                    false,
                    false,
                    val >= max_v,
                ) {
                    match id_idx {
                        0 => self.config.mines_custom_w = (val + 1).min(max_v),
                        1 => self.config.mines_custom_h = (val + 1).min(max_v),
                        _ => self.config.mines_custom_count = (val + 1).min(max_v),
                    }
                    changed = true;
                }
                y += 30.0;
            }
            if changed {
                let max_m = (self.config.mines_custom_w * self.config.mines_custom_h)
                    .saturating_sub(9)
                    .max(1);
                self.config.mines_custom_count = self.config.mines_custom_count.clamp(1, max_m);
                self.config_dirty = true;
                self.new_current_game();
                ui.request_repaint();
            }
            y += 6.0;
        }

        // No-guess toggle
        let ng_label = if self.config.mines_no_guess {
            "No-Guess Boards: On"
        } else {
            "No-Guess Boards: Off"
        };
        if Self::draw_pill_button(
            ui,
            ("m_noguess", 0),
            RectF::new(inner.x, y, inner.w, 32.0),
            ng_label,
            self.config.mines_no_guess,
            false,
            false,
        ) {
            self.config.mines_no_guess = !self.config.mines_no_guess;
            self.config_dirty = true;
            self.new_current_game();
            ui.request_repaint();
        }
        y += 38.0;

        if self.mines.status != MinesStatus::Ready && self.mines.no_guess {
            let note = if self.mines.no_guess_verified {
                "Verified solvable by logic"
            } else {
                "Best-effort logical board"
            };
            Self::draw_aligned_text(
                ui,
                RectF::new(inner.x, y, inner.w, 16.0),
                note,
                ui.fonts().caption,
                colors.ok,
                Align::Left,
            );
            y += 20.0;
        }

        // Divider + Best times
        {
            ui.painter().hline(inner.x, y + 2.0, inner.w, colors.line);
        }
        y += 12.0;
        Self::draw_aligned_text(
            ui,
            RectF::new(inner.x, y, inner.w, 18.0),
            "BEST TIMES",
            ui.fonts().caption,
            colors.text3,
            Align::Left,
        );
        y += 22.0;

        for (label, best) in [
            ("Beginner 9x9", self.config.mines_best_beginner_ms),
            ("Intermediate 16x16", self.config.mines_best_intermediate_ms),
            ("Expert 30x16", self.config.mines_best_expert_ms),
        ] {
            Self::draw_aligned_text(
                ui,
                RectF::new(inner.x, y, inner.w * 0.62, 20.0),
                label,
                ui.fonts().body,
                colors.text2,
                Align::Left,
            );
            let val = best.map(format_time_ms).unwrap_or_else(|| "--".into());
            Self::draw_aligned_text(
                ui,
                RectF::new(inner.x + inner.w * 0.62, y, inner.w * 0.38, 20.0),
                &val,
                ui.fonts().mono,
                colors.text,
                Align::Right,
            );
            y += 22.0;
        }

        // Controls guide at bottom
        let ctrl_y = (inner.bottom() - 92.0).max(y + 12.0);
        if ctrl_y + 72.0 <= inner.bottom() + 4.0 {
            ui.painter()
                .hline(inner.x, ctrl_y - 6.0, inner.w, colors.line);
            for (i, line) in [
                "Left click / Space: reveal or chord",
                "Right click / F: flag, ?, clear",
                "Middle click: chord revealed number",
                "Arrows / WASD: move   R: new game",
            ]
            .iter()
            .enumerate()
            {
                Self::draw_aligned_text(
                    ui,
                    RectF::new(inner.x, ctrl_y + i as f32 * 18.0, inner.w, 17.0),
                    line,
                    ui.fonts().caption,
                    colors.text3,
                    Align::Left,
                );
            }
        }
    }

    fn draw_snake(&mut self, ui: &mut Ui<'_>, body: RectF) {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        let pad = metrics.space_3;
        let inner = inset_xy(body, pad, pad);
        let side_w = 276.0_f32.min((inner.w * 0.30).max(228.0));
        let gap = 14.0_f32;
        let play_area = RectF::new(
            inner.x,
            inner.y,
            (inner.w - side_w - gap).max(240.0),
            inner.h,
        );
        let side_rect = RectF::new(inner.right() - side_w, inner.y, side_w, inner.h);

        // Keyboard input
        if self.paused.is_none()
            && !matches!(
                self.snake.status,
                SnakeStatus::GameOver | SnakeStatus::Victory
            )
        {
            if ui.key_pressed(KEY_UP) || ui.key_pressed(KEY_W) {
                self.snake.queue_dir(SnakeDir::Up);
                ui.request_repaint();
            } else if ui.key_pressed(KEY_DOWN) || ui.key_pressed(KEY_S) {
                self.snake.queue_dir(SnakeDir::Down);
                ui.request_repaint();
            } else if ui.key_pressed(KEY_LEFT) || ui.key_pressed(KEY_A) {
                self.snake.queue_dir(SnakeDir::Left);
                ui.request_repaint();
            } else if ui.key_pressed(KEY_RIGHT) || ui.key_pressed(KEY_D) {
                self.snake.queue_dir(SnakeDir::Right);
                ui.request_repaint();
            } else if ui.key_pressed(KEY_SPACE) || ui.key_pressed(KEY_ENTER) {
                self.snake.start();
                ui.request_repaint();
            }
        }

        let cols = self.snake.cols;
        let rows = self.snake.rows;
        let avail_w = (play_area.w - 24.0).max(120.0);
        let avail_h = (play_area.h - 24.0).max(120.0);
        let cell_sz = floor_f32(
            (avail_w / cols as f32)
                .min(avail_h / rows as f32)
                .clamp(14.0, 34.0),
        );
        let grid_w = cell_sz * cols as f32;
        let grid_h = cell_sz * rows as f32;
        let gx = floor_f32(play_area.x + (play_area.w - grid_w) * 0.5);
        let gy = floor_f32(play_area.y + (play_area.h - grid_h) * 0.5);
        let board_rect = RectF::new(gx - 8.0, gy - 8.0, grid_w + 16.0, grid_h + 16.0);
        let grid_rect = RectF::new(gx, gy, grid_w, grid_h);

        {
            let mut p = ui.painter();
            p.fill_round_rect(board_rect, metrics.radius_window, colors.surface);
            let border_col = if self.snake.wrap {
                colors.accent
            } else {
                colors.line_strong
            };
            p.stroke_round_rect(
                board_rect,
                metrics.radius_window,
                if self.snake.wrap { 1.5 } else { 2.0 },
                border_col,
            );
        }

        // Mouse click on board can steer relative to snake head
        let board_id = ui.make_id("snake_board");
        let resp = ui.interact(board_id, grid_rect, self.paused.is_none());
        ui.record_widget(board_id, "board", "Snake Board", grid_rect);
        if resp.clicked
            && self.paused.is_none()
            && let Some(pos) = ui.input().pointer.pos
            && let Some(&(hx, hy)) = self.snake.body.front()
        {
            let hcx = gx + (hx as f32 + 0.5) * cell_sz;
            let hcy = gy + (hy as f32 + 0.5) * cell_sz;
            let dx = pos.x - hcx;
            let dy = pos.y - hcy;
            let next = if dx.abs() > dy.abs() {
                if dx >= 0.0 {
                    SnakeDir::Right
                } else {
                    SnakeDir::Left
                }
            } else if dy >= 0.0 {
                SnakeDir::Down
            } else {
                SnakeDir::Up
            };
            self.snake.queue_dir(next);
            ui.request_repaint();
        }

        // Build per-cell occupancy map for dirty-cell cache
        let mut cell_kind = alloc::vec![0u8; cols * rows];
        for (i, &obs) in self.snake.obstacles.iter().enumerate() {
            if obs {
                cell_kind[i] = 1;
            }
        }
        let (fx, fy) = self.snake.food;
        cell_kind[fy * cols + fx] = 2;
        if let Some(((bx, by), _)) = self.snake.bonus_food {
            cell_kind[by * cols + bx] = 3;
        }
        // Mark snake segments (interior static segments use kind 4, head=5, tail=6)
        let body_len = self.snake.body.len();
        let prog_bucket = ((self.snake.progress() * 16.0) as u64).min(16);
        let dir_bits = self.snake.dir as u64;
        for (idx, &(sx, sy)) in self.snake.body.iter().enumerate() {
            let tag = if idx == 0 {
                5
            } else if idx + 1 == body_len {
                6
            } else {
                4
            };
            cell_kind[sy * cols + sx] = tag;
        }
        let prev_tail = self.snake.prev_tail;
        let head = self.snake.body.front().copied().unwrap_or((0, 0));
        let neck = self.snake.body.get(1).copied().unwrap_or(head);
        let tail = self.snake.body.back().copied().unwrap_or(head);

        let theme_sig = color_bits(colors.desktop) ^ color_bits(colors.accent).rotate_left(11);
        let layout_sig = hash_layout_sig(grid_rect, theme_sig);
        self.snake_cache.begin_frame(cols, rows, layout_sig);

        let prog = self.snake.progress();
        let body_color = colors.accent;
        let head_color = colors.accent_hover;

        for y in 0..rows {
            for x in 0..cols {
                let kind = cell_kind[y * cols + x];
                let is_retract_cell = !self.snake.grew_last_step
                    && (x, y) == prev_tail
                    && (x, y) != tail
                    && kind == 0;
                let mut key = (kind as u64) | ((((x + y) & 1) as u64) << 8);
                if kind == 5 {
                    // Head smoothly slides from neck -> head
                    let wrapped = head.0.abs_diff(neck.0) > 1 || head.1.abs_diff(neck.1) > 1;
                    key |= (prog_bucket << 16) | (dir_bits << 24) | ((wrapped as u64) << 28);
                } else if is_retract_cell {
                    let wrapped =
                        prev_tail.0.abs_diff(tail.0) > 1 || prev_tail.1.abs_diff(tail.1) > 1;
                    let dx = (tail.0 as i32 - prev_tail.0 as i32).clamp(-1, 1) + 1;
                    let dy = (tail.1 as i32 - prev_tail.1 as i32).clamp(-1, 1) + 1;
                    key |= (1u64 << 12)
                        | (prog_bucket << 16)
                        | ((dx as u64) << 24)
                        | ((dy as u64) << 26)
                        | ((wrapped as u64) << 28);
                }

                let cr = RectF::new(
                    gx + x as f32 * cell_sz,
                    gy + y as f32 * cell_sz,
                    cell_sz,
                    cell_sz,
                );

                self.snake_cache.update_cell(x, y, key, cr, |p| {
                    let tile_bg = if (x + y) % 2 == 0 {
                        colors.desktop
                    } else {
                        colors.surface2
                    };
                    p.fill_rect(cr, tile_bg);

                    match kind {
                        1 => {
                            let r = inset_xy(cr, 1.5, 1.5);
                            p.fill_round_rect(r, 4.0, colors.surface3);
                            p.stroke_round_rect(r, 4.0, 1.0, colors.line_strong);
                        }
                        2 => {
                            let ctr = Point::new(cr.x + cr.w * 0.5, cr.y + cr.h * 0.53);
                            let rad = (cell_sz * 0.34).max(4.0);
                            p.fill_circle(ctr, rad, colors.danger);
                            p.fill_round_rect(
                                RectF::new(ctr.x - 1.5, ctr.y - rad - 3.0, 4.0, 4.0),
                                1.5,
                                colors.ok,
                            );
                        }
                        3 => {
                            let ctr = Point::new(cr.x + cr.w * 0.5, cr.y + cr.h * 0.5);
                            let rad = (cell_sz * 0.36).max(4.5);
                            p.fill_circle(ctr, rad, colors.warn);
                            p.stroke_circle(ctr, rad + 1.5, 1.2, colors.accent);
                        }
                        4 | 6 => {
                            let r = inset_xy(cr, 2.0, 2.0);
                            p.fill_round_rect(r, 5.0, body_color);
                        }
                        5 => {
                            let wrapped =
                                head.0.abs_diff(neck.0) > 1 || head.1.abs_diff(neck.1) > 1;
                            let mut hr = inset_xy(cr, 1.5, 1.5);
                            if !wrapped {
                                let (dx, dy) =
                                    (head.0 as f32 - neck.0 as f32, head.1 as f32 - neck.1 as f32);
                                let slide = (1.0 - prog) * cell_sz * 0.45;
                                hr.x -= dx * slide;
                                hr.y -= dy * slide;
                            }
                            p.fill_round_rect(hr, 6.0, head_color);
                            // Directional eyes
                            let (e1, e2) = match self.snake.dir {
                                SnakeDir::Right => (
                                    Point::new(hr.right() - hr.w * 0.28, hr.y + hr.h * 0.32),
                                    Point::new(hr.right() - hr.w * 0.28, hr.y + hr.h * 0.68),
                                ),
                                SnakeDir::Left => (
                                    Point::new(hr.x + hr.w * 0.28, hr.y + hr.h * 0.32),
                                    Point::new(hr.x + hr.w * 0.28, hr.y + hr.h * 0.68),
                                ),
                                SnakeDir::Up => (
                                    Point::new(hr.x + hr.w * 0.32, hr.y + hr.h * 0.28),
                                    Point::new(hr.x + hr.w * 0.68, hr.y + hr.h * 0.28),
                                ),
                                SnakeDir::Down => (
                                    Point::new(hr.x + hr.w * 0.32, hr.bottom() - hr.h * 0.28),
                                    Point::new(hr.x + hr.w * 0.68, hr.bottom() - hr.h * 0.28),
                                ),
                            };
                            p.fill_circle(e1, 2.0, colors.on_accent);
                            p.fill_circle(e2, 2.0, colors.on_accent);
                        }
                        _ if is_retract_cell => {
                            let wrapped = prev_tail.0.abs_diff(tail.0) > 1
                                || prev_tail.1.abs_diff(tail.1) > 1;
                            if !wrapped && prog < 0.92 {
                                let shrink = 2.0 + prog * (cell_sz * 0.32);
                                let rr = inset_xy(cr, shrink, shrink);
                                if rr.w > 2.0 && rr.h > 2.0 {
                                    p.fill_round_rect(rr, 4.0, body_color);
                                }
                            }
                        }
                        _ => {}
                    }
                });
            }
        }
        {
            let mut p = ui.painter();
            self.snake_cache.emit(&mut p);
        }

        if let Some(reason) = self.paused {
            let sub = if reason == PauseReason::FocusLost {
                "Window unfocused. Movement paused."
            } else {
                "Press P or Resume to continue."
            };
            self.draw_overlay_card(ui, board_rect, "Paused", sub, "Resume", true);
        } else if self.snake.status == SnakeStatus::GameOver {
            let sub = if self.snake.new_best {
                format!("New high score: {}", self.snake.score)
            } else {
                format!("Final score: {}", self.snake.score)
            };
            self.draw_overlay_card(ui, board_rect, "Game Over", &sub, "Play Again", false);
        } else if self.snake.status == SnakeStatus::Victory {
            self.draw_overlay_card(
                ui,
                board_rect,
                "Arena Cleared",
                &format!("Perfect score: {}", self.snake.score),
                "Play Again",
                false,
            );
        }

        // Right sidebar
        self.draw_snake_sidebar(ui, side_rect);
    }

    fn draw_snake_sidebar(&mut self, ui: &mut Ui<'_>, rect: RectF) {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        {
            let mut p = ui.painter();
            p.fill_round_rect(rect, metrics.radius_window, colors.surface);
            p.stroke_round_rect(rect, metrics.radius_window, 1.0, colors.line);
        }
        let inner = inset_xy(rect, 12.0, 12.0);
        let mut y = inner.y;

        Self::draw_aligned_text(
            ui,
            RectF::new(inner.x, y, inner.w, 18.0),
            "BOUNDARY",
            ui.fonts().caption,
            colors.text3,
            Align::Left,
        );
        y += 22.0;

        let half_w = (inner.w - 6.0) * 0.5;
        if Self::draw_pill_button(
            ui,
            ("s_walls", 0),
            RectF::new(inner.x, y, half_w, 30.0),
            "Solid Walls",
            !self.config.snake_wrap,
            false,
            false,
        ) {
            self.config.snake_wrap = false;
            self.config_dirty = true;
            self.new_current_game();
            ui.request_repaint();
        }
        if Self::draw_pill_button(
            ui,
            ("s_wrap", 1),
            RectF::new(inner.x + half_w + 6.0, y, half_w, 30.0),
            "Wrap Around",
            self.config.snake_wrap,
            false,
            false,
        ) {
            self.config.snake_wrap = true;
            self.config_dirty = true;
            self.new_current_game();
            ui.request_repaint();
        }
        y += 42.0;

        Self::draw_aligned_text(
            ui,
            RectF::new(inner.x, y, inner.w, 18.0),
            "OBSTACLE LEVEL",
            ui.fonts().caption,
            colors.text3,
            Align::Left,
        );
        y += 22.0;

        for (i, &name) in LEVEL_NAMES.iter().enumerate() {
            if Self::draw_pill_button(
                ui,
                ("s_lvl", i as u64),
                RectF::new(inner.x, y, inner.w, 28.0),
                name,
                self.config.snake_level == i,
                false,
                false,
            ) {
                self.config.snake_level = i;
                self.config_dirty = true;
                self.new_current_game();
                ui.request_repaint();
            }
            y += 33.0;
        }

        ui.painter().hline(inner.x, y + 4.0, inner.w, colors.line);
        y += 14.0;
        Self::draw_aligned_text(
            ui,
            RectF::new(inner.x, y, inner.w, 18.0),
            "HIGH SCORES",
            ui.fonts().caption,
            colors.text3,
            Align::Left,
        );
        y += 22.0;

        for (lbl, val) in [
            ("Walls Best", format!("{}", self.config.snake_best_walls)),
            ("Wrap Best", format!("{}", self.config.snake_best_wrap)),
            ("Apples", format!("{}", self.snake.apples_eaten)),
        ] {
            Self::draw_aligned_text(
                ui,
                RectF::new(inner.x, y, inner.w * 0.58, 20.0),
                lbl,
                ui.fonts().body,
                colors.text2,
                Align::Left,
            );
            Self::draw_aligned_text(
                ui,
                RectF::new(inner.x + inner.w * 0.58, y, inner.w * 0.42, 20.0),
                &val,
                ui.fonts().mono,
                colors.text,
                Align::Right,
            );
            y += 22.0;
        }

        let ctrl_y = (inner.bottom() - 74.0).max(y + 10.0);
        if ctrl_y + 54.0 <= inner.bottom() + 4.0 {
            ui.painter()
                .hline(inner.x, ctrl_y - 6.0, inner.w, colors.line);
            for (i, line) in [
                "Arrows / WASD: steer snake",
                "Click board: steer toward pointer",
                "P: pause   R: restart",
            ]
            .iter()
            .enumerate()
            {
                Self::draw_aligned_text(
                    ui,
                    RectF::new(inner.x, ctrl_y + i as f32 * 18.0, inner.w, 17.0),
                    line,
                    ui.fonts().caption,
                    colors.text3,
                    Align::Left,
                );
            }
        }
    }

    fn piece_color(kind: PieceKind, dark: bool) -> Color {
        if dark {
            match kind {
                PieceKind::I => Color::rgb(56, 189, 248),  // cyan
                PieceKind::O => Color::rgb(250, 204, 21),  // yellow
                PieceKind::T => Color::rgb(168, 85, 247),  // violet
                PieceKind::S => Color::rgb(74, 222, 128),  // green
                PieceKind::Z => Color::rgb(248, 113, 113), // red
                PieceKind::J => Color::rgb(96, 165, 250),  // blue
                PieceKind::L => Color::rgb(251, 146, 60),  // orange
            }
        } else {
            match kind {
                PieceKind::I => Color::rgb(8, 145, 178),  // cyan
                PieceKind::O => Color::rgb(202, 138, 4),  // amber/gold
                PieceKind::T => Color::rgb(126, 34, 206), // violet
                PieceKind::S => Color::rgb(22, 163, 74),  // green
                PieceKind::Z => Color::rgb(220, 38, 38),  // red
                PieceKind::J => Color::rgb(37, 99, 235),  // blue
                PieceKind::L => Color::rgb(234, 88, 12),  // orange
            }
        }
    }

    fn draw_mini_piece(ui: &mut Ui<'_>, rect: RectF, kind: Option<PieceKind>, dimmed: bool) {
        let colors = *ui.colors();
        let dark = colors.desktop.r < 80;
        let Some(kind) = kind else {
            Self::draw_aligned_text(
                ui,
                rect,
                "--",
                ui.fonts().caption,
                colors.text3,
                Align::Center,
            );
            return;
        };
        let cells = kind.cells(0);
        let mut min_x = 4i32;
        let mut max_x = 0i32;
        let mut min_y = 4i32;
        let mut max_y = 0i32;
        for (cx, cy) in cells {
            min_x = min_x.min(cx);
            max_x = max_x.max(cx);
            min_y = min_y.min(cy);
            max_y = max_y.max(cy);
        }
        let pw = (max_x - min_x + 1) as f32;
        let ph = (max_y - min_y + 1) as f32;
        let sz = floor_f32(
            ((rect.w - 12.0) / 4.0)
                .min((rect.h - 10.0) / 2.4)
                .clamp(10.0, 20.0),
        );
        let ox = rect.x + (rect.w - pw * sz) * 0.5;
        let oy = rect.y + (rect.h - ph * sz) * 0.5;
        let mut col = Self::piece_color(kind, dark);
        if dimmed {
            col.a = 110;
        }
        let mut p = ui.painter();
        for (cx, cy) in cells {
            let r = RectF::new(
                ox + (cx - min_x) as f32 * sz + 1.0,
                oy + (cy - min_y) as f32 * sz + 1.0,
                sz - 2.0,
                sz - 2.0,
            );
            p.fill_round_rect(r, 3.0, col);
        }
    }

    fn draw_blocks(&mut self, ui: &mut Ui<'_>, body: RectF) {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        let pad = metrics.space_3;
        let inner = inset_xy(body, pad, pad);
        let side_w = 276.0_f32.min((inner.w * 0.32).max(228.0));
        let gap = 14.0_f32;
        let play_area = RectF::new(
            inner.x,
            inner.y,
            (inner.w - side_w - gap).max(220.0),
            inner.h,
        );
        let side_rect = RectF::new(inner.right() - side_w, inner.y, side_w, inner.h);

        // Keyboard controls
        if self.paused.is_none() && self.blocks.status == BlocksStatus::Playing {
            let prev = self.blocks.status;
            let mut acted = false;
            if ui.key_pressed_or_repeat(KEY_LEFT) || ui.key_pressed_or_repeat(KEY_A) {
                acted |= self.blocks.move_x(-1);
            } else if ui.key_pressed_or_repeat(KEY_RIGHT) || ui.key_pressed_or_repeat(KEY_D) {
                acted |= self.blocks.move_x(1);
            } else if ui.key_pressed_or_repeat(KEY_DOWN) || ui.key_pressed_or_repeat(KEY_S) {
                acted |= self.blocks.soft_drop();
            } else if ui.key_pressed(KEY_UP) || ui.key_pressed(KEY_X) || ui.key_pressed(KEY_W) {
                acted |= self.blocks.rotate(true);
            } else if ui.key_pressed(KEY_Z) {
                acted |= self.blocks.rotate(false);
            } else if ui.key_pressed(KEY_SPACE) {
                self.blocks.hard_drop();
                acted = true;
            } else if ui.key_pressed(KEY_C) {
                acted |= self.blocks.hold_piece();
            }
            if acted {
                self.check_blocks_records(prev);
                ui.request_repaint();
            }
        }

        let avail_w = (play_area.w - 24.0).max(120.0);
        let avail_h = (play_area.h - 24.0).max(200.0);
        let cell_sz = floor_f32(
            (avail_w / BOARD_W as f32)
                .min(avail_h / VISIBLE_H as f32)
                .clamp(14.0, 32.0),
        );
        let grid_w = cell_sz * BOARD_W as f32;
        let grid_h = cell_sz * VISIBLE_H as f32;
        let gx = floor_f32(play_area.x + (play_area.w - grid_w) * 0.5);
        let gy = floor_f32(play_area.y + (play_area.h - grid_h) * 0.5);
        let board_rect = RectF::new(gx - 8.0, gy - 8.0, grid_w + 16.0, grid_h + 16.0);
        let grid_rect = RectF::new(gx, gy, grid_w, grid_h);

        {
            let mut p = ui.painter();
            p.fill_round_rect(board_rect, metrics.radius_window, colors.surface);
            p.stroke_round_rect(board_rect, metrics.radius_window, 1.5, colors.line_strong);
        }

        // Compose visual grid (0 = empty, 1..7 = locked/active piece, 11..17 = ghost)
        let mut vis = alloc::vec![0u8; BOARD_W * VISIBLE_H];
        for y in 0..VISIBLE_H {
            for x in 0..BOARD_W {
                vis[y * BOARD_W + x] = self.blocks.visible_cell(x, y);
            }
        }
        if self.blocks.status == BlocksStatus::Playing {
            if self.config.blocks_ghost {
                let ghost = self.blocks.ghost_piece();
                let gid = ghost.kind.id() + 10;
                for (cx, cy) in ghost.board_cells() {
                    if cy >= HIDDEN_ROWS as i32 && cy < (VISIBLE_H + HIDDEN_ROWS) as i32 {
                        let vy = (cy - HIDDEN_ROWS as i32) as usize;
                        let vx = cx as usize;
                        if vis[vy * BOARD_W + vx] == 0 {
                            vis[vy * BOARD_W + vx] = gid;
                        }
                    }
                }
            }
            let aid = self.blocks.active.kind.id() + 20;
            for (cx, cy) in self.blocks.active.board_cells() {
                if cy >= HIDDEN_ROWS as i32 && cy < (VISIBLE_H + HIDDEN_ROWS) as i32 {
                    let vy = (cy - HIDDEN_ROWS as i32) as usize;
                    let vx = cx as usize;
                    vis[vy * BOARD_W + vx] = aid;
                }
            }
        }

        let dark = colors.desktop.r < 80;
        let theme_sig = color_bits(colors.desktop) ^ color_bits(colors.accent).rotate_left(7);
        let layout_sig = hash_layout_sig(grid_rect, theme_sig);
        self.blocks_cache
            .begin_frame(BOARD_W, VISIBLE_H, layout_sig);
        let lock_bucket = if self.blocks.is_grounded() {
            ((self.blocks.lock_timer_ms * 4) / crate::blocks::LOCK_DELAY_MS).min(4)
        } else {
            0
        };

        for y in 0..VISIBLE_H {
            for x in 0..BOARD_W {
                let code = vis[y * BOARD_W + x];
                let key = (code as u64) | if code >= 21 { lock_bucket << 8 } else { 0 };
                let cr = RectF::new(
                    gx + x as f32 * cell_sz,
                    gy + y as f32 * cell_sz,
                    cell_sz,
                    cell_sz,
                );
                self.blocks_cache.update_cell(x, y, key, cr, |p| {
                    p.fill_rect(cr, colors.desktop);
                    p.stroke_rect(cr, 0.5, colors.line);
                    if (1..=7).contains(&code) {
                        if let Some(kind) = PieceKind::from_id(code) {
                            let r = inset_xy(cr, 1.5, 1.5);
                            p.fill_round_rect(r, 3.0, Self::piece_color(kind, dark));
                        }
                    } else if (11..=17).contains(&code) {
                        if let Some(kind) = PieceKind::from_id(code - 10) {
                            let mut c = Self::piece_color(kind, dark);
                            let fill = Color::rgba(c.r, c.g, c.b, if dark { 42 } else { 32 });
                            c.a = 170;
                            let r = inset_xy(cr, 2.0, 2.0);
                            p.fill_round_rect(r, 3.0, fill);
                            p.stroke_round_rect(r, 3.0, 1.5, c);
                        }
                    } else if (21..=27).contains(&code)
                        && let Some(kind) = PieceKind::from_id(code - 20)
                    {
                        let c = Self::piece_color(kind, dark);
                        let r = inset_xy(cr, 1.5, 1.5);
                        p.fill_round_rect(r, 3.0, c);
                        // Subtle top highlight for active falling piece
                        p.hline(
                            r.x + 2.0,
                            r.y + 1.5,
                            (r.w - 4.0).max(0.0),
                            Color::rgba(255, 255, 255, 90),
                        );
                        if lock_bucket > 0 {
                            p.stroke_round_rect(r, 3.0, 1.5, colors.on_accent);
                        }
                    }
                });
            }
        }
        {
            let mut p = ui.painter();
            self.blocks_cache.emit(&mut p);
        }

        if let Some(reason) = self.paused {
            let sub = if reason == PauseReason::FocusLost {
                "Window unfocused. Gravity paused."
            } else {
                "Press P or Resume to continue."
            };
            self.draw_overlay_card(ui, board_rect, "Paused", sub, "Resume", true);
        } else if self.blocks.status == BlocksStatus::GameOver {
            let sub = if self.blocks.new_best {
                format!("New high score: {}", self.blocks.score)
            } else {
                format!(
                    "Score {}  |  {} lines",
                    self.blocks.score, self.blocks.lines
                )
            };
            self.draw_overlay_card(ui, board_rect, "Top Out", &sub, "Play Again", false);
        }

        self.draw_blocks_sidebar(ui, side_rect);
    }

    fn draw_blocks_sidebar(&mut self, ui: &mut Ui<'_>, rect: RectF) {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        {
            let mut p = ui.painter();
            p.fill_round_rect(rect, metrics.radius_window, colors.surface);
            p.stroke_round_rect(rect, metrics.radius_window, 1.0, colors.line);
        }
        let compact = rect.h < 450.0;
        let pad = if compact { 10.0 } else { 12.0 };
        let inner = inset_xy(rect, pad, pad);
        let mut y = inner.y;
        let hdr_step = if compact { 16.0 } else { 20.0 };
        let hold_h = if compact { 42.0 } else { 54.0 };
        let slot_h = if compact { 36.0 } else { 46.0 };
        let metric_step = if compact { 19.0 } else { 22.0 };
        let btn_h = if compact { 26.0 } else { 28.0 };
        let sec_gap = if compact { 6.0 } else { 10.0 };

        // Hold card
        Self::draw_aligned_text(
            ui,
            RectF::new(inner.x, y, inner.w, 15.0),
            "HOLD (C)",
            ui.fonts().caption,
            colors.text3,
            Align::Left,
        );
        y += hdr_step;
        let hold_box = RectF::new(inner.x, y, inner.w, hold_h);
        {
            let mut p = ui.painter();
            p.fill_round_rect(hold_box, metrics.radius_control, colors.surface2);
            p.stroke_round_rect(hold_box, metrics.radius_control, 1.0, colors.line);
        }
        Self::draw_mini_piece(ui, hold_box, self.blocks.hold, self.blocks.hold_used);
        y += hold_h + sec_gap;

        // Next 3 pieces
        Self::draw_aligned_text(
            ui,
            RectF::new(inner.x, y, inner.w, 15.0),
            "NEXT THREE",
            ui.fonts().caption,
            colors.text3,
            Align::Left,
        );
        y += hdr_step;
        let next3 = self.blocks.next_three();
        let next_box = RectF::new(inner.x, y, inner.w, slot_h * 3.0);
        {
            let mut p = ui.painter();
            p.fill_round_rect(next_box, metrics.radius_control, colors.surface2);
            p.stroke_round_rect(next_box, metrics.radius_control, 1.0, colors.line);
        }
        for (i, &kind) in next3.iter().enumerate() {
            let slot = RectF::new(
                next_box.x,
                next_box.y + i as f32 * slot_h,
                next_box.w,
                slot_h,
            );
            Self::draw_mini_piece(ui, slot, Some(kind), false);
            if i < 2 {
                ui.painter().hline(
                    next_box.x + 10.0,
                    slot.bottom(),
                    next_box.w - 20.0,
                    colors.line,
                );
            }
        }
        y += slot_h * 3.0 + sec_gap;

        // Metrics
        for (lbl, val) in [
            ("Score", format!("{}", self.blocks.score)),
            ("Best Score", format!("{}", self.config.blocks_best_score)),
            ("Level", format!("{}", self.blocks.level)),
            ("Lines", format!("{}", self.blocks.lines)),
        ] {
            Self::draw_aligned_text(
                ui,
                RectF::new(inner.x, y, inner.w * 0.52, metric_step),
                lbl,
                ui.fonts().body,
                colors.text2,
                Align::Left,
            );
            Self::draw_aligned_text(
                ui,
                RectF::new(inner.x + inner.w * 0.52, y, inner.w * 0.48, metric_step),
                &val,
                ui.fonts().mono,
                colors.text,
                Align::Right,
            );
            y += metric_step;
        }
        y += 4.0;

        // Ghost piece toggle + mouse action buttons (Rotate / Hold / Drop)
        if Self::draw_pill_button(
            ui,
            ("b_ghost", 0),
            RectF::new(inner.x, y, inner.w, btn_h),
            if self.config.blocks_ghost {
                "Ghost Piece: On"
            } else {
                "Ghost Piece: Off"
            },
            self.config.blocks_ghost,
            false,
            false,
        ) {
            self.config.blocks_ghost = !self.config.blocks_ghost;
            self.config_dirty = true;
            ui.request_repaint();
        }
        y += btn_h + 6.0;

        let third_w = (inner.w - 8.0) / 3.0;
        let disabled = self.paused.is_some() || self.blocks.status != BlocksStatus::Playing;
        if Self::draw_pill_button(
            ui,
            ("b_rot", 1),
            RectF::new(inner.x, y, third_w, btn_h),
            "Rotate",
            false,
            false,
            disabled,
        ) {
            self.blocks.rotate(true);
            ui.request_repaint();
        }
        if Self::draw_pill_button(
            ui,
            ("b_hold", 2),
            RectF::new(inner.x + third_w + 4.0, y, third_w, btn_h),
            "Hold",
            false,
            false,
            disabled || self.blocks.hold_used,
        ) {
            let prev = self.blocks.status;
            self.blocks.hold_piece();
            self.check_blocks_records(prev);
            ui.request_repaint();
        }
        if Self::draw_pill_button(
            ui,
            ("b_drop", 3),
            RectF::new(inner.x + (third_w + 4.0) * 2.0, y, third_w, btn_h),
            "Drop",
            false,
            true,
            disabled,
        ) {
            let prev = self.blocks.status;
            self.blocks.hard_drop();
            self.check_blocks_records(prev);
            ui.request_repaint();
        }
        y += btn_h + 6.0;

        let ctrl_y = (inner.bottom() - 74.0).max(y + 4.0);
        if ctrl_y + 52.0 <= inner.bottom() + 4.0 {
            ui.painter()
                .hline(inner.x, ctrl_y - 4.0, inner.w, colors.line);
            for (i, line) in [
                "Left/Right: move   Down: soft drop",
                "Up / X: rotate CW   Z: rotate CCW",
                "Space: hard drop   C: hold",
            ]
            .iter()
            .enumerate()
            {
                Self::draw_aligned_text(
                    ui,
                    RectF::new(inner.x, ctrl_y + i as f32 * 18.0, inner.w, 17.0),
                    line,
                    ui.fonts().caption,
                    colors.text3,
                    Align::Left,
                );
            }
        }
    }
}

impl App for GamesApp {
    fn on_event(&mut self, event: &UiEvent) {
        if let UiEvent::Focus(focused) = *event {
            self.window_focused = focused;
            if !focused {
                if self.paused.is_none() && self.is_current_game_running() {
                    self.paused = Some(PauseReason::FocusLost);
                }
            } else if !self.manual_clock {
                self.last_tick = Some(fe_ulib::time::Instant::now());
            }
        }
    }

    fn on_close_requested(&mut self) -> bool {
        self.config_dirty = true;
        self.flush_config();
        true
    }

    fn update(&mut self, ui: &mut Ui<'_>) {
        // Real-time monotonic tick when not in deterministic manual-clock test mode
        if !self.manual_clock {
            let now = fe_ulib::time::Instant::now();
            if let Some(prev) = self.last_tick {
                let dt = now.saturating_duration_since(prev).as_millis() as u64;
                self.advance_ms(dt);
            }
            self.last_tick = Some(now);
        }

        // Global shortcuts
        if ui.shortcut("Ctrl+1") {
            self.set_game(GameKind::Mines);
            ui.request_repaint();
        } else if ui.shortcut("Ctrl+2") {
            self.set_game(GameKind::Snake);
            ui.request_repaint();
        } else if ui.shortcut("Ctrl+3") {
            self.set_game(GameKind::Blocks);
            ui.request_repaint();
        } else if ui.shortcut("Ctrl+N")
            || (ui.key_pressed(KEY_R) && self.is_current_game_finished())
        {
            self.new_current_game();
            ui.request_repaint();
        } else if ui.key_pressed(KEY_P) || ui.key_pressed(KEY_ESC) {
            self.toggle_pause();
            ui.request_repaint();
        }

        let root = ui.available_rect();
        let w_now = round_u32(root.w).clamp(640, 3840);
        let h_now = round_u32(root.h).clamp(480, 2160);
        if (w_now, h_now) != self.last_window_size && w_now >= 640 && h_now >= 480 {
            self.last_window_size = (w_now, h_now);
            self.config.window_width = w_now;
            self.config.window_height = h_now;
            self.config_dirty = true;
        }

        let colors = *ui.colors();
        ui.painter().fill_rect(root, colors.desktop);

        let hdr_h = 50.0_f32;
        let ftr_h = 26.0_f32;
        let hdr_r = RectF::new(root.x, root.y, root.w, hdr_h);
        let body_r = RectF::new(
            root.x,
            root.y + hdr_h,
            root.w,
            (root.h - hdr_h - ftr_h).max(160.0),
        );
        let ftr_r = RectF::new(root.x, root.bottom() - ftr_h, root.w, ftr_h);

        self.draw_header(ui, hdr_r);
        match self.active_game {
            GameKind::Mines => self.draw_mines(ui, body_r),
            GameKind::Snake => self.draw_snake(ui, body_r),
            GameKind::Blocks => self.draw_blocks(ui, body_r),
        }
        self.draw_footer(ui, ftr_r);

        // Steady timing repaint cadence (never burns CPU while paused or finished)
        if self.paused.is_none() && self.window_focused {
            match self.active_game {
                GameKind::Mines if self.mines.status == MinesStatus::Playing => {
                    ui.request_repaint_after(Duration::from_millis(250));
                }
                GameKind::Snake if self.snake.status == SnakeStatus::Playing => {
                    ui.request_repaint_after(Duration::from_millis(16));
                }
                GameKind::Blocks if self.blocks.status == BlocksStatus::Playing => {
                    ui.request_repaint_after(Duration::from_millis(16));
                }
                _ => {}
            }
        }

        self.flush_config();
    }
}
