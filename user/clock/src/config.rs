//! Persistent settings for the Ferrite OS clock application (`~/.config/clock.conf`).

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use fe_ulib::{env, fs, io::Write};
use fe_util::config::Config;

use crate::model::AlarmItem;

/// Top-level section tabs in the Clock application.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ClockTab {
    #[default]
    Clock,
    Stopwatch,
    Timers,
    Alarms,
    Calendar,
}

impl ClockTab {
    pub fn as_str(self) -> &'static str {
        match self {
            ClockTab::Clock => "clock",
            ClockTab::Stopwatch => "stopwatch",
            ClockTab::Timers => "timers",
            ClockTab::Alarms => "alarms",
            ClockTab::Calendar => "calendar",
        }
    }

    pub fn from_str_opt(s: &str) -> Option<ClockTab> {
        match s.trim().to_ascii_lowercase().as_str() {
            "clock" | "world" => Some(ClockTab::Clock),
            "stopwatch" | "sw" => Some(ClockTab::Stopwatch),
            "timers" | "timer" => Some(ClockTab::Timers),
            "alarms" | "alarm" => Some(ClockTab::Alarms),
            "calendar" | "cal" => Some(ClockTab::Calendar),
            _ => None,
        }
    }

    pub fn index(self) -> usize {
        match self {
            ClockTab::Clock => 0,
            ClockTab::Stopwatch => 1,
            ClockTab::Timers => 2,
            ClockTab::Alarms => 3,
            ClockTab::Calendar => 4,
        }
    }

    pub fn from_index(idx: usize) -> ClockTab {
        match idx {
            1 => ClockTab::Stopwatch,
            2 => ClockTab::Timers,
            3 => ClockTab::Alarms,
            4 => ClockTab::Calendar,
            _ => ClockTab::Clock,
        }
    }
}

/// Persisted user configuration for `clock`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClockConfig {
    pub window_width: u32,
    pub window_height: u32,
    pub tab: ClockTab,
    pub use_24h: bool,
    pub show_seconds: bool,
    pub week_starts_monday: bool,
    pub world_zones: Vec<String>,
    pub alarms: Vec<AlarmItem>,
}

impl Default for ClockConfig {
    fn default() -> ClockConfig {
        ClockConfig {
            window_width: 1080,
            window_height: 680,
            tab: ClockTab::Clock,
            use_24h: true,
            show_seconds: true,
            week_starts_monday: true,
            world_zones: vec![
                String::from("UTC"),
                String::from("America/New_York"),
                String::from("Europe/London"),
                String::from("Asia/Tokyo"),
            ],
            alarms: Vec::new(),
        }
    }
}

impl ClockConfig {
    /// Returns `~/.config/clock.conf` if `HOME` is set.
    pub fn default_path() -> Option<String> {
        let home = env::home_dir()?;
        if home.is_empty() {
            return None;
        }
        let trimmed = home.trim_end_matches('/');
        Some(format!("{trimmed}/.config/clock.conf"))
    }

    /// Loads settings from `~/.config/clock.conf`, falling back to defaults.
    pub fn load_default() -> ClockConfig {
        match Self::default_path() {
            Some(path) => Self::load_from(&path),
            None => ClockConfig::default(),
        }
    }

    /// Loads settings from `path`, ignoring malformed or out-of-range keys.
    pub fn load_from(path: &str) -> ClockConfig {
        let Ok(text) = fs::read_to_string(path) else {
            return ClockConfig::default();
        };
        let parsed = Config::parse(&text);
        let mut cfg = ClockConfig::default();

        if let Some(w) = parsed.get_int("window_width") {
            cfg.window_width = (w.clamp(560, 3840)) as u32;
        }
        if let Some(h) = parsed.get_int("window_height") {
            cfg.window_height = (h.clamp(440, 2160)) as u32;
        }
        if let Some(tab) = parsed.get("tab").and_then(ClockTab::from_str_opt) {
            cfg.tab = tab;
        }
        if let Some(v) = parsed.get_bool("use_24h") {
            cfg.use_24h = v;
        }
        if let Some(v) = parsed.get_bool("show_seconds") {
            cfg.show_seconds = v;
        }
        if let Some(v) = parsed.get_bool("week_starts_monday") {
            cfg.week_starts_monday = v;
        }
        if let Some(zones_str) = parsed.get("world_zones") {
            let mut zones = Vec::new();
            for part in zones_str.split(',') {
                let z = part.trim();
                if !z.is_empty()
                    && fe_util::tz::TimeZone::find(z).is_some()
                    && !zones.iter().any(|existing: &String| existing == z)
                {
                    zones.push(z.to_string());
                }
            }
            cfg.world_zones = zones;
        }
        if let Some(alarms_str) = parsed.get("alarms") {
            let mut alarms = Vec::new();
            let mut next_id = 1u32;
            for entry in alarms_str.split(';') {
                let e = entry.trim();
                if e.is_empty() {
                    continue;
                }
                if let Some(mut item) = AlarmItem::deserialize(e, next_id) {
                    item.id = next_id;
                    next_id = next_id.saturating_add(1);
                    alarms.push(item);
                }
            }
            cfg.alarms = alarms;
        }

        cfg
    }

    /// Saves settings atomically to `~/.config/clock.conf`.
    pub fn save_default(&self) -> fe_ulib::Result<()> {
        let Some(path) = Self::default_path() else {
            return Ok(());
        };
        self.save_to(&path)
    }

    /// Saves settings atomically to `path`.
    pub fn save_to(&self, path: &str) -> fe_ulib::Result<()> {
        if let Some(pos) = path.rfind('/')
            && pos > 0
        {
            let dir = &path[..pos];
            let _ = fs::create_dir_all(dir);
        }
        let zones_joined = self.world_zones.join(",");
        let alarms_joined: Vec<String> = self.alarms.iter().map(AlarmItem::serialize).collect();
        let body = format!(
            "# Ferrite OS Clock configuration\n\
             window_width = {}\n\
             window_height = {}\n\
             tab = {}\n\
             use_24h = {}\n\
             show_seconds = {}\n\
             week_starts_monday = {}\n\
             world_zones = {}\n\
             alarms = {}\n",
            self.window_width.clamp(560, 3840),
            self.window_height.clamp(440, 2160),
            self.tab.as_str(),
            self.use_24h,
            self.show_seconds,
            self.week_starts_monday,
            sanitize_value(&zones_joined),
            sanitize_value(&alarms_joined.join(";")),
        );

        let tmp = format!("{path}.tmp");
        let mut f = fs::File::create(&tmp)?;
        f.write_all(body.as_bytes())?;
        let _ = f.sync_all();
        drop(f);
        fs::rename(&tmp, path)
    }
}

fn sanitize_value(s: &str) -> String {
    s.chars()
        .filter(|&c| c != '\n' && c != '\r' && c != '\0')
        .collect()
}
