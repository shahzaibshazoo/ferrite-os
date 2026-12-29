//! Persistent user preferences for `calculator` stored in
//! `~/.config/calculator.conf`.

use alloc::format;
use alloc::string::{String, ToString};
use fe_ulib::{env, fs};
use fe_util::config::Config;

use crate::app::CalcMode;
use crate::engine::{AngleUnit, NumBase, WordSize};
use crate::units::UnitCategory;

/// Persisted calculator settings and window geometry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CalcConfig {
    pub window_width: u32,
    pub window_height: u32,
    pub mode: CalcMode,
    pub angle_unit: AngleUnit,
    pub prog_base: NumBase,
    pub prog_word_size: WordSize,
    pub prog_signed: bool,
    pub unit_category: UnitCategory,
    pub unit_from: usize,
    pub unit_to: usize,
    pub history_open: bool,
}

impl Default for CalcConfig {
    fn default() -> Self {
        Self {
            window_width: 900,
            window_height: 620,
            mode: CalcMode::Standard,
            angle_unit: AngleUnit::Deg,
            prog_base: NumBase::Hex,
            prog_word_size: WordSize::Bits32,
            prog_signed: true,
            unit_category: UnitCategory::Length,
            unit_from: 0,
            unit_to: 1,
            history_open: true,
        }
    }
}

impl CalcConfig {
    /// Resolve `~/.config/calculator.conf` when `HOME` is set.
    pub fn default_path() -> Option<String> {
        let home = env::var("HOME").ok()?;
        if home.is_empty() {
            return None;
        }
        let trimmed = home.trim_end_matches('/');
        Some(format!("{trimmed}/.config/calculator.conf"))
    }

    /// Load configuration from `~/.config/calculator.conf`, falling back to defaults.
    pub fn load_default() -> CalcConfig {
        let Some(path) = Self::default_path() else {
            return CalcConfig::default();
        };
        Self::load_from(&path)
    }

    /// Load configuration from an explicit path.
    pub fn load_from(path: &str) -> CalcConfig {
        match fs::read_to_string(path) {
            Ok(text) => Self::parse(&text),
            Err(_) => CalcConfig::default(),
        }
    }

    /// Parse key-value configuration text.
    pub fn parse(text: &str) -> CalcConfig {
        let mut cfg = CalcConfig::default();
        let conf = Config::parse(text);
        if let Some(w) = conf.get_int("window_width") {
            cfg.window_width = (w as u32).clamp(480, 3840);
        }
        if let Some(h) = conf.get_int("window_height") {
            cfg.window_height = (h as u32).clamp(420, 2160);
        }
        if let Some(m) = conf.get("mode").and_then(CalcMode::from_str_opt) {
            cfg.mode = m;
        }
        if let Some(a) = conf.get("angle_unit").and_then(AngleUnit::from_str_opt) {
            cfg.angle_unit = a;
        }
        if let Some(b) = conf.get("prog_base").and_then(NumBase::from_str_opt) {
            cfg.prog_base = b;
        }
        if let Some(ws) = conf
            .get_int("prog_word_size")
            .and_then(|v| WordSize::from_bits(v as u32))
        {
            cfg.prog_word_size = ws;
        }
        if let Some(s) = conf.get_bool("prog_signed") {
            cfg.prog_signed = s;
        }
        if let Some(cat) = conf.get("unit_category").and_then(UnitCategory::from_id) {
            cfg.unit_category = cat;
        }
        let unit_count = cfg.unit_category.units().len();
        if let Some(u) = conf.get_int("unit_from") {
            cfg.unit_from = (u as usize).min(unit_count.saturating_sub(1));
        }
        if let Some(u) = conf.get_int("unit_to") {
            cfg.unit_to = (u as usize).min(unit_count.saturating_sub(1));
        }
        if let Some(ho) = conf.get_bool("history_open") {
            cfg.history_open = ho;
        }
        cfg
    }

    /// Render configuration as plain `key = value` lines.
    pub fn render(&self) -> String {
        let mut out = String::new();
        out.push_str("# Ferrite OS calculator settings\n");
        out.push_str(&format!("window_width = {}\n", self.window_width));
        out.push_str(&format!("window_height = {}\n", self.window_height));
        out.push_str(&format!("mode = {}\n", self.mode.as_str()));
        out.push_str(&format!("angle_unit = {}\n", self.angle_unit.as_str()));
        out.push_str(&format!("prog_base = {}\n", self.prog_base.as_str()));
        out.push_str(&format!(
            "prog_word_size = {}\n",
            self.prog_word_size.bits()
        ));
        out.push_str(&format!(
            "prog_signed = {}\n",
            if self.prog_signed { "true" } else { "false" }
        ));
        out.push_str(&format!("unit_category = {}\n", self.unit_category.id()));
        out.push_str(&format!("unit_from = {}\n", self.unit_from));
        out.push_str(&format!("unit_to = {}\n", self.unit_to));
        out.push_str(&format!(
            "history_open = {}\n",
            if self.history_open { "true" } else { "false" }
        ));
        out
    }

    /// Save atomically to `path`.
    pub fn save_to(&self, path: &str) -> Result<(), String> {
        if let Some(slash) = path.rfind('/') {
            let parent = &path[..slash];
            if !parent.is_empty() {
                let _ = fs::create_dir_all(parent);
            }
        }
        let tmp = format!("{path}.tmp");
        let content = self.render();
        fs::write(&tmp, content.as_bytes()).map_err(|e| e.to_string())?;
        fs::rename(&tmp, path).map_err(|e| e.to_string())
    }

    /// Save atomically to `~/.config/calculator.conf` if `HOME` is set.
    pub fn save_default(&self) {
        if let Some(path) = Self::default_path() {
            let _ = self.save_to(&path);
        }
    }
}
