//! Persistent settings and high scores in ~/.config/games.conf.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use fe_ulib::fs;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GameKind {
    Mines,
    Snake,
    Blocks,
}

impl GameKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mines => "mines",
            Self::Snake => "snake",
            Self::Blocks => "blocks",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "mines" | "--mines" | "minesweeper" => Some(Self::Mines),
            "snake" | "--snake" => Some(Self::Snake),
            "blocks" | "--blocks" | "tetris" => Some(Self::Blocks),
            _ => None,
        }
    }

    pub fn index(self) -> usize {
        match self {
            Self::Mines => 0,
            Self::Snake => 1,
            Self::Blocks => 2,
        }
    }

    pub fn from_index(i: usize) -> Self {
        match i {
            1 => Self::Snake,
            2 => Self::Blocks,
            _ => Self::Mines,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Mines => "Mines",
            Self::Snake => "Snake",
            Self::Blocks => "Blocks",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MinesPreset {
    Beginner,
    Intermediate,
    Expert,
    Custom,
}

impl MinesPreset {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Beginner => "beginner",
            Self::Intermediate => "intermediate",
            Self::Expert => "expert",
            Self::Custom => "custom",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "intermediate" => Self::Intermediate,
            "expert" => Self::Expert,
            "custom" => Self::Custom,
            _ => Self::Beginner,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Beginner => "9x9 (10)",
            Self::Intermediate => "16x16 (40)",
            Self::Expert => "30x16 (99)",
            Self::Custom => "Custom",
        }
    }

    pub fn dimensions(
        self,
        custom_w: usize,
        custom_h: usize,
        custom_m: usize,
    ) -> (usize, usize, usize) {
        match self {
            Self::Beginner => (9, 9, 10),
            Self::Intermediate => (16, 16, 40),
            Self::Expert => (30, 16, 99),
            Self::Custom => {
                let w = custom_w.clamp(5, 30);
                let h = custom_h.clamp(5, 24);
                let max_m = (w * h).saturating_sub(9).max(1);
                let m = custom_m.clamp(1, max_m);
                (w, h, m)
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GamesConfig {
    pub window_width: u32,
    pub window_height: u32,
    pub last_game: GameKind,
    pub mines_preset: MinesPreset,
    pub mines_custom_w: usize,
    pub mines_custom_h: usize,
    pub mines_custom_count: usize,
    pub mines_no_guess: bool,
    pub mines_best_beginner_ms: Option<u64>,
    pub mines_best_intermediate_ms: Option<u64>,
    pub mines_best_expert_ms: Option<u64>,
    pub snake_wrap: bool,
    pub snake_level: usize,
    pub snake_best_walls: u32,
    pub snake_best_wrap: u32,
    pub snake_best_walls_by_level: [u32; 5],
    pub snake_best_wrap_by_level: [u32; 5],
    pub blocks_ghost: bool,
    pub blocks_best_score: u64,
    pub blocks_best_lines: u32,
}

impl Default for GamesConfig {
    fn default() -> Self {
        Self {
            window_width: 1120,
            window_height: 700,
            last_game: GameKind::Mines,
            mines_preset: MinesPreset::Beginner,
            mines_custom_w: 12,
            mines_custom_h: 12,
            mines_custom_count: 22,
            mines_no_guess: true,
            mines_best_beginner_ms: None,
            mines_best_intermediate_ms: None,
            mines_best_expert_ms: None,
            snake_wrap: false,
            snake_level: 0,
            snake_best_walls: 0,
            snake_best_wrap: 0,
            snake_best_walls_by_level: [0; 5],
            snake_best_wrap_by_level: [0; 5],
            blocks_ghost: true,
            blocks_best_score: 0,
            blocks_best_lines: 0,
        }
    }
}

impl GamesConfig {
    pub fn config_path() -> Option<String> {
        let home = fe_ulib::env::var("HOME").ok()?;
        if home.is_empty() {
            return None;
        }
        Some(format!("{}/.config/games.conf", home.trim_end_matches('/')))
    }

    pub fn load() -> Self {
        let Some(path) = Self::config_path() else {
            return Self::default();
        };
        match fs::read_to_string(&path) {
            Ok(text) => Self::parse(&text),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self) -> Result<(), String> {
        let Some(path) = Self::config_path() else {
            return Ok(());
        };
        if let Some(pos) = path.rfind('/') {
            let dir = &path[..pos];
            let _ = fs::create_dir_all(dir);
        }
        let content = self.serialize();
        let tmp = format!("{path}.tmp");
        fs::write(&tmp, content.as_bytes())
            .map_err(|e| format!("Could not save games settings: {e:?}"))?;
        if fs::rename(&tmp, &path).is_err() {
            fs::write(&path, content.as_bytes())
                .map_err(|e| format!("Could not write games settings: {e:?}"))?;
            let _ = fs::remove_file(&tmp);
        }
        Ok(())
    }

    pub fn serialize(&self) -> String {
        let mut lines: Vec<String> = Vec::new();
        lines.push(format!(
            "window_width={}",
            self.window_width.clamp(640, 3840)
        ));
        lines.push(format!(
            "window_height={}",
            self.window_height.clamp(480, 2160)
        ));
        lines.push(format!("last_game={}", self.last_game.as_str()));
        lines.push(format!("mines_preset={}", self.mines_preset.as_str()));
        lines.push(format!(
            "mines_custom_w={}",
            self.mines_custom_w.clamp(5, 30)
        ));
        lines.push(format!(
            "mines_custom_h={}",
            self.mines_custom_h.clamp(5, 24)
        ));
        lines.push(format!("mines_custom_count={}", self.mines_custom_count));
        lines.push(format!("mines_no_guess={}", self.mines_no_guess));
        if let Some(v) = self.mines_best_beginner_ms {
            lines.push(format!("mines_best_beginner_ms={v}"));
        }
        if let Some(v) = self.mines_best_intermediate_ms {
            lines.push(format!("mines_best_intermediate_ms={v}"));
        }
        if let Some(v) = self.mines_best_expert_ms {
            lines.push(format!("mines_best_expert_ms={v}"));
        }
        lines.push(format!("snake_wrap={}", self.snake_wrap));
        lines.push(format!("snake_level={}", self.snake_level.min(4)));
        lines.push(format!("snake_best_walls={}", self.snake_best_walls));
        lines.push(format!("snake_best_wrap={}", self.snake_best_wrap));
        for i in 0..5 {
            if self.snake_best_walls_by_level[i] > 0 {
                lines.push(format!(
                    "snake_best_walls_l{i}={}",
                    self.snake_best_walls_by_level[i]
                ));
            }
            if self.snake_best_wrap_by_level[i] > 0 {
                lines.push(format!(
                    "snake_best_wrap_l{i}={}",
                    self.snake_best_wrap_by_level[i]
                ));
            }
        }
        lines.push(format!("blocks_ghost={}", self.blocks_ghost));
        lines.push(format!("blocks_best_score={}", self.blocks_best_score));
        lines.push(format!("blocks_best_lines={}", self.blocks_best_lines));
        let mut out = lines.join("\n");
        out.push('\n');
        out
    }

    pub fn parse(text: &str) -> Self {
        let mut cfg = Self::default();
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let k = k.trim();
            let v = v.trim();
            match k {
                "window_width" => {
                    if let Ok(n) = v.parse::<u32>() {
                        cfg.window_width = n.clamp(640, 3840);
                    }
                }
                "window_height" => {
                    if let Ok(n) = v.parse::<u32>() {
                        cfg.window_height = n.clamp(480, 2160);
                    }
                }
                "last_game" => {
                    if let Some(g) = GameKind::parse(v) {
                        cfg.last_game = g;
                    }
                }
                "mines_preset" => cfg.mines_preset = MinesPreset::parse(v),
                "mines_custom_w" => {
                    if let Ok(n) = v.parse::<usize>() {
                        cfg.mines_custom_w = n.clamp(5, 30);
                    }
                }
                "mines_custom_h" => {
                    if let Ok(n) = v.parse::<usize>() {
                        cfg.mines_custom_h = n.clamp(5, 24);
                    }
                }
                "mines_custom_count" => {
                    if let Ok(n) = v.parse::<usize>() {
                        cfg.mines_custom_count = n.clamp(1, 700);
                    }
                }
                "mines_no_guess" => cfg.mines_no_guess = parse_bool(v, cfg.mines_no_guess),
                "mines_best_beginner_ms" => cfg.mines_best_beginner_ms = v.parse::<u64>().ok(),
                "mines_best_intermediate_ms" => {
                    cfg.mines_best_intermediate_ms = v.parse::<u64>().ok();
                }
                "mines_best_expert_ms" => cfg.mines_best_expert_ms = v.parse::<u64>().ok(),
                "snake_wrap" => cfg.snake_wrap = parse_bool(v, cfg.snake_wrap),
                "snake_level" => {
                    if let Ok(n) = v.parse::<usize>() {
                        cfg.snake_level = n.min(4);
                    }
                }
                "snake_best_walls" => {
                    if let Ok(n) = v.parse::<u32>() {
                        cfg.snake_best_walls = n;
                    }
                }
                "snake_best_wrap" => {
                    if let Ok(n) = v.parse::<u32>() {
                        cfg.snake_best_wrap = n;
                    }
                }
                key if key.starts_with("snake_best_walls_l") => {
                    if let Ok(idx) = key["snake_best_walls_l".len()..].parse::<usize>()
                        && idx < 5
                        && let Ok(n) = v.parse::<u32>()
                    {
                        cfg.snake_best_walls_by_level[idx] = n;
                    }
                }
                key if key.starts_with("snake_best_wrap_l") => {
                    if let Ok(idx) = key["snake_best_wrap_l".len()..].parse::<usize>()
                        && idx < 5
                        && let Ok(n) = v.parse::<u32>()
                    {
                        cfg.snake_best_wrap_by_level[idx] = n;
                    }
                }
                "blocks_ghost" => cfg.blocks_ghost = parse_bool(v, cfg.blocks_ghost),
                "blocks_best_score" => {
                    if let Ok(n) = v.parse::<u64>() {
                        cfg.blocks_best_score = n;
                    }
                }
                "blocks_best_lines" => {
                    if let Ok(n) = v.parse::<u32>() {
                        cfg.blocks_best_lines = n;
                    }
                }
                _ => {}
            }
        }
        let max_m = (cfg.mines_custom_w * cfg.mines_custom_h)
            .saturating_sub(9)
            .max(1);
        cfg.mines_custom_count = cfg.mines_custom_count.clamp(1, max_m);
        cfg
    }

    pub fn mines_best_ms(&self, preset: MinesPreset) -> Option<u64> {
        match preset {
            MinesPreset::Beginner => self.mines_best_beginner_ms,
            MinesPreset::Intermediate => self.mines_best_intermediate_ms,
            MinesPreset::Expert => self.mines_best_expert_ms,
            MinesPreset::Custom => None,
        }
    }

    pub fn record_mines_time(&mut self, preset: MinesPreset, elapsed_ms: u64) -> bool {
        let slot = match preset {
            MinesPreset::Beginner => &mut self.mines_best_beginner_ms,
            MinesPreset::Intermediate => &mut self.mines_best_intermediate_ms,
            MinesPreset::Expert => &mut self.mines_best_expert_ms,
            MinesPreset::Custom => return false,
        };
        if slot.is_none_or(|best| elapsed_ms < best) {
            *slot = Some(elapsed_ms);
            true
        } else {
            false
        }
    }

    pub fn snake_best(&self) -> u32 {
        let lvl = self.snake_level.min(4);
        if self.snake_wrap {
            self.snake_best_wrap_by_level[lvl].max(self.snake_best_wrap)
        } else {
            self.snake_best_walls_by_level[lvl].max(self.snake_best_walls)
        }
    }

    pub fn snake_level_best(&self, level: usize, wrap: bool) -> u32 {
        let lvl = level.min(4);
        if wrap {
            self.snake_best_wrap_by_level[lvl]
        } else {
            self.snake_best_walls_by_level[lvl]
        }
    }

    pub fn record_snake_score(&mut self, score: u32) -> bool {
        let lvl = self.snake_level.min(4);
        let mut improved = false;
        if self.snake_wrap {
            if score > self.snake_best_wrap_by_level[lvl] {
                self.snake_best_wrap_by_level[lvl] = score;
                improved = true;
            }
            if score > self.snake_best_wrap {
                self.snake_best_wrap = score;
                improved = true;
            }
        } else {
            if score > self.snake_best_walls_by_level[lvl] {
                self.snake_best_walls_by_level[lvl] = score;
                improved = true;
            }
            if score > self.snake_best_walls {
                self.snake_best_walls = score;
                improved = true;
            }
        }
        improved
    }

    pub fn record_blocks_score(&mut self, score: u64, lines: u32) -> bool {
        let mut improved = false;
        if score > self.blocks_best_score {
            self.blocks_best_score = score;
            improved = true;
        }
        if lines > self.blocks_best_lines {
            self.blocks_best_lines = lines;
            improved = true;
        }
        improved
    }
}

fn parse_bool(v: &str, default: bool) -> bool {
    match v.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => true,
        "0" | "false" | "no" | "off" => false,
        _ => default,
    }
}

pub fn format_time_ms(ms: u64) -> String {
    let total_sec = ms / 1000;
    let mins = total_sec / 60;
    let secs = total_sec % 60;
    let tenths = (ms % 1000) / 100;
    if mins > 0 {
        format!("{mins:02}:{secs:02}.{tenths}")
    } else {
        format!("{secs:02}.{tenths}s")
    }
}

pub fn format_time_secs(ms: u64) -> String {
    let total_sec = ms / 1000;
    let mins = total_sec / 60;
    let secs = total_sec % 60;
    format!("{mins:02}:{secs:02}")
}
