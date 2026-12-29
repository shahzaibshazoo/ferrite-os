//! Persistent settings for the Ferrite OS System Monitor (`~/.config/monitor.conf`).

use alloc::format;
use alloc::string::String;
use fe_ulib::{env, fs, io::Write};
use fe_util::config::Config;

/// Top-level section tabs in System Monitor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MonitorTab {
    #[default]
    Overview,
    Processes,
    Network,
}

impl MonitorTab {
    pub fn as_str(self) -> &'static str {
        match self {
            MonitorTab::Overview => "overview",
            MonitorTab::Processes => "processes",
            MonitorTab::Network => "network",
        }
    }

    pub fn from_str_opt(s: &str) -> Option<MonitorTab> {
        match s.trim().to_ascii_lowercase().as_str() {
            "overview" | "summary" | "charts" => Some(MonitorTab::Overview),
            "processes" | "proc" | "procs" => Some(MonitorTab::Processes),
            "network" | "net" | "sockets" => Some(MonitorTab::Network),
            _ => None,
        }
    }

    pub fn index(self) -> usize {
        match self {
            MonitorTab::Overview => 0,
            MonitorTab::Processes => 1,
            MonitorTab::Network => 2,
        }
    }

    pub fn from_index(idx: usize) -> MonitorTab {
        match idx {
            1 => MonitorTab::Processes,
            2 => MonitorTab::Network,
            _ => MonitorTab::Overview,
        }
    }
}

/// Process table sort columns.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SortColumn {
    Name,
    User,
    #[default]
    Cpu,
    Memory,
    Threads,
    Time,
}

impl SortColumn {
    pub fn as_str(self) -> &'static str {
        match self {
            SortColumn::Name => "name",
            SortColumn::User => "user",
            SortColumn::Cpu => "cpu",
            SortColumn::Memory => "memory",
            SortColumn::Threads => "threads",
            SortColumn::Time => "time",
        }
    }

    pub fn from_str_opt(s: &str) -> Option<SortColumn> {
        match s.trim().to_ascii_lowercase().as_str() {
            "name" => Some(SortColumn::Name),
            "user" => Some(SortColumn::User),
            "cpu" | "processor" => Some(SortColumn::Cpu),
            "memory" | "mem" => Some(SortColumn::Memory),
            "threads" => Some(SortColumn::Threads),
            "time" => Some(SortColumn::Time),
            _ => None,
        }
    }

    pub fn index(self) -> usize {
        match self {
            SortColumn::Name => 0,
            SortColumn::User => 1,
            SortColumn::Cpu => 2,
            SortColumn::Memory => 3,
            SortColumn::Threads => 4,
            SortColumn::Time => 5,
        }
    }

    pub fn from_index(idx: usize) -> SortColumn {
        match idx {
            0 => SortColumn::Name,
            1 => SortColumn::User,
            2 => SortColumn::Cpu,
            3 => SortColumn::Memory,
            4 => SortColumn::Threads,
            _ => SortColumn::Time,
        }
    }
}

/// Persisted user configuration for `monitor`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MonitorConfig {
    pub window_width: u32,
    pub window_height: u32,
    pub tab: MonitorTab,
    pub sort_column: SortColumn,
    pub sort_desc: bool,
    pub tree_view: bool,
    pub interval_ms: u32,
    pub hidden_interval_ms: u32,
}

impl Default for MonitorConfig {
    fn default() -> MonitorConfig {
        MonitorConfig {
            window_width: 1120,
            window_height: 700,
            tab: MonitorTab::Overview,
            sort_column: SortColumn::Cpu,
            sort_desc: true,
            tree_view: false,
            interval_ms: 1000,
            hidden_interval_ms: 5000,
        }
    }
}

impl MonitorConfig {
    pub fn default_path() -> Option<String> {
        let home = env::home_dir()?;
        if home.is_empty() {
            return None;
        }
        let trimmed = home.trim_end_matches('/');
        Some(format!("{trimmed}/.config/monitor.conf"))
    }

    pub fn load_default() -> MonitorConfig {
        match Self::default_path() {
            Some(p) => Self::load_from(&p),
            None => MonitorConfig::default(),
        }
    }

    pub fn load_from(path: &str) -> MonitorConfig {
        let Ok(text) = fs::read_to_string(path) else {
            return MonitorConfig::default();
        };
        let parsed = Config::parse(&text);
        let mut cfg = MonitorConfig::default();

        if let Some(w) = parsed.get_int("window_width") {
            cfg.window_width = (w.clamp(640, 3840)) as u32;
        }
        if let Some(h) = parsed.get_int("window_height") {
            cfg.window_height = (h.clamp(460, 2160)) as u32;
        }
        if let Some(tab) = parsed.get("tab").and_then(MonitorTab::from_str_opt) {
            cfg.tab = tab;
        }
        if let Some(col) = parsed.get("sort_column").and_then(SortColumn::from_str_opt) {
            cfg.sort_column = col;
        }
        if let Some(v) = parsed.get_bool("sort_desc") {
            cfg.sort_desc = v;
        }
        if let Some(v) = parsed.get_bool("tree_view") {
            cfg.tree_view = v;
        }
        if let Some(ms) = parsed.get_int("interval_ms") {
            cfg.interval_ms = (ms.clamp(500, 10_000)) as u32;
        }
        if let Some(ms) = parsed.get_int("hidden_interval_ms") {
            cfg.hidden_interval_ms = (ms.clamp(2_000, 30_000)) as u32;
        }

        cfg
    }

    pub fn save_default(&self) -> fe_ulib::Result<()> {
        let Some(p) = Self::default_path() else {
            return Ok(());
        };
        self.save_to(&p)
    }

    pub fn save_to(&self, path: &str) -> fe_ulib::Result<()> {
        if let Some(pos) = path.rfind('/')
            && pos > 0
        {
            let _ = fs::create_dir_all(&path[..pos]);
        }
        let body = format!(
            "# Ferrite OS System Monitor configuration\n\
             window_width = {}\n\
             window_height = {}\n\
             tab = {}\n\
             sort_column = {}\n\
             sort_desc = {}\n\
             tree_view = {}\n\
             interval_ms = {}\n\
             hidden_interval_ms = {}\n",
            self.window_width.clamp(640, 3840),
            self.window_height.clamp(460, 2160),
            self.tab.as_str(),
            self.sort_column.as_str(),
            self.sort_desc,
            self.tree_view,
            self.interval_ms.clamp(500, 10_000),
            self.hidden_interval_ms.clamp(2_000, 30_000),
        );
        let tmp = format!("{path}.tmp");
        let mut f = fs::File::create(&tmp)?;
        f.write_all(body.as_bytes())?;
        let _ = f.sync_all();
        drop(f);
        fs::rename(&tmp, path)
    }
}
