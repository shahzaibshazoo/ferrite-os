//! Configuration persistence for `help` (`~/.config/help.conf`).

use alloc::format;
use alloc::string::String;

use fe_ulib::{env, fs, path};
use fe_util::config::Config;

pub const DEFAULT_WINDOW_W: u32 = 1120;
pub const DEFAULT_WINDOW_H: u32 = 720;
pub const MIN_WINDOW_W: u32 = 760;
pub const MIN_WINDOW_H: u32 = 560;

/// Active view mode inside the Help application.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HelpMode {
    Tour,
    Browser,
}

/// Persistent preferences stored in `~/.config/help.conf`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HelpConfig {
    pub window_width: u32,
    pub window_height: u32,
    pub tour_completed: bool,
    pub last_page: String,
    pub sidebar_visible: bool,
}

impl Default for HelpConfig {
    fn default() -> HelpConfig {
        HelpConfig {
            window_width: DEFAULT_WINDOW_W,
            window_height: DEFAULT_WINDOW_H,
            tour_completed: false,
            last_page: String::from("getting-started"),
            sidebar_visible: true,
        }
    }
}

impl HelpConfig {
    pub fn clamp_in_place(&mut self) {
        self.window_width = self.window_width.clamp(MIN_WINDOW_W, 3840);
        self.window_height = self.window_height.clamp(MIN_WINDOW_H, 2160);
        if self.last_page.trim().is_empty() {
            self.last_page = String::from("getting-started");
        }
    }

    pub fn parse(text: &str) -> HelpConfig {
        let mut cfg = HelpConfig::default();
        let doc = Config::parse(text);
        if let Some(w) = doc.get_int("window_width")
            && w > 0
        {
            cfg.window_width = w as u32;
        }
        if let Some(h) = doc.get_int("window_height")
            && h > 0
        {
            cfg.window_height = h as u32;
        }
        if let Some(done) = doc.get_bool("tour_completed") {
            cfg.tour_completed = done;
        }
        if let Some(page) = doc.get("last_page") {
            let trimmed = page.trim();
            if !trimmed.is_empty() && trimmed.len() <= 80 {
                cfg.last_page = String::from(trimmed);
            }
        }
        if let Some(sb) = doc.get_bool("sidebar_visible") {
            cfg.sidebar_visible = sb;
        }
        cfg.clamp_in_place();
        cfg
    }

    pub fn to_conf_string(&self) -> String {
        let mut c = self.clone();
        c.clamp_in_place();
        format!(
            "# Ferrite OS Help & Welcome Tour configuration\n\
             window_width = {}\n\
             window_height = {}\n\
             tour_completed = {}\n\
             last_page = {}\n\
             sidebar_visible = {}\n",
            c.window_width, c.window_height, c.tour_completed, c.last_page, c.sidebar_visible
        )
    }

    pub fn config_path() -> Option<String> {
        let home = env::var("HOME").ok()?;
        if home.is_empty() {
            return None;
        }
        Some(path::join(&path::join(&home, ".config"), "help.conf"))
    }

    pub fn load_default() -> HelpConfig {
        let Some(p) = Self::config_path() else {
            return HelpConfig::default();
        };
        match fs::read_to_string(&p) {
            Ok(txt) => Self::parse(&txt),
            Err(_) => HelpConfig::default(),
        }
    }

    pub fn save_default(&self) {
        let Some(p) = Self::config_path() else {
            return;
        };
        if let Some(parent) = path::parent(&p) {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(&p, self.to_conf_string().as_bytes());
    }
}
