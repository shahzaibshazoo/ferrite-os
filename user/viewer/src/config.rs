//! Persistent viewer settings stored in `~/.config/viewer.conf`.

use alloc::format;
use alloc::string::String;
use fe_ulib::path;

/// Minimum persisted window width in logical pixels.
pub const MIN_WINDOW_WIDTH: u32 = 640;
/// Minimum persisted window height in logical pixels.
pub const MIN_WINDOW_HEIGHT: u32 = 420;
/// Maximum persisted window dimension in logical pixels.
pub const MAX_WINDOW_DIM: u32 = 4096;

/// Persistent preferences for the image viewer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewerConfig {
    /// Saved window logical width.
    pub window_width: u32,
    /// Saved window logical height.
    pub window_height: u32,
    /// Whether the bottom thumbnail strip is visible.
    pub show_thumbnails: bool,
    /// Whether the right information inspector panel is visible.
    pub show_info: bool,
    /// Slideshow delay per image in milliseconds (1000..=30000).
    pub slideshow_ms: u32,
    /// JPEG export quality percentage (40..=100).
    pub jpeg_quality: u8,
}

impl Default for ViewerConfig {
    fn default() -> Self {
        Self {
            window_width: 1120,
            window_height: 700,
            show_thumbnails: true,
            show_info: false,
            slideshow_ms: 4000,
            jpeg_quality: 90,
        }
    }
}

impl ViewerConfig {
    /// Returns the default config path under `home_dir` (`<home>/.config/viewer.conf`).
    pub fn path_for_home(home_dir: &str) -> String {
        path::join(home_dir, ".config/viewer.conf")
    }

    /// Loads config from `$HOME/.config/viewer.conf`, falling back to defaults.
    pub fn load_default() -> Self {
        let home = fe_ulib::env::var("HOME").unwrap_or_else(|_| String::from("/tmp"));
        Self::load_from_path(&Self::path_for_home(&home))
    }

    /// Loads config from an explicit path, falling back to defaults on error.
    pub fn load_from_path(file_path: &str) -> Self {
        match fe_ulib::fs::read_to_string(file_path) {
            Ok(text) => Self::parse(&text),
            Err(_) => Self::default(),
        }
    }

    /// Parses key-value lines into a validated [`ViewerConfig`].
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
                        cfg.window_width = n.clamp(MIN_WINDOW_WIDTH, MAX_WINDOW_DIM);
                    }
                }
                "window_height" => {
                    if let Ok(n) = v.parse::<u32>() {
                        cfg.window_height = n.clamp(MIN_WINDOW_HEIGHT, MAX_WINDOW_DIM);
                    }
                }
                "show_thumbnails" => {
                    if let Some(b) = parse_bool(v) {
                        cfg.show_thumbnails = b;
                    }
                }
                "show_info" => {
                    if let Some(b) = parse_bool(v) {
                        cfg.show_info = b;
                    }
                }
                "slideshow_ms" => {
                    if let Ok(n) = v.parse::<u32>() {
                        cfg.slideshow_ms = n.clamp(1000, 30_000);
                    }
                }
                "jpeg_quality" => {
                    if let Ok(n) = v.parse::<u8>() {
                        cfg.jpeg_quality = n.clamp(40, 100);
                    }
                }
                _ => {}
            }
        }
        cfg
    }

    /// Serializes this configuration to plain text.
    pub fn serialize(&self) -> String {
        format!(
            "# Ferrite Image Viewer settings\n\
             window_width = {}\n\
             window_height = {}\n\
             show_thumbnails = {}\n\
             show_info = {}\n\
             slideshow_ms = {}\n\
             jpeg_quality = {}\n",
            self.window_width.clamp(MIN_WINDOW_WIDTH, MAX_WINDOW_DIM),
            self.window_height.clamp(MIN_WINDOW_HEIGHT, MAX_WINDOW_DIM),
            self.show_thumbnails,
            self.show_info,
            self.slideshow_ms.clamp(1000, 30_000),
            self.jpeg_quality.clamp(40, 100),
        )
    }

    /// Saves this configuration atomically to `file_path`.
    pub fn save_to_path(&self, file_path: &str) -> Result<(), String> {
        crate::ops::atomic_write_bytes(file_path, self.serialize().as_bytes(), 0o644)
    }
}

fn parse_bool(s: &str) -> Option<bool> {
    if s.eq_ignore_ascii_case("true") || s == "1" {
        Some(true)
    } else if s.eq_ignore_ascii_case("false") || s == "0" {
        Some(false)
    } else {
        None
    }
}
