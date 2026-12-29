//! Persistent user settings and command-line argument parsing for `paint`.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
use fe_ulib::fs;
use fe_ulib::io::Write;

static TMP_NONCE: AtomicU64 = AtomicU64::new(1);
use fe_util::config::Config;

/// Default canvas width for a new document.
pub const DEFAULT_CANVAS_W: u32 = 800;
/// Default canvas height for a new document.
pub const DEFAULT_CANVAS_H: u32 = 520;

/// Persistent application settings stored in `~/.config/paint/config.conf`.
#[derive(Clone, Debug, PartialEq)]
pub struct PaintConfig {
    /// Saved logical window width.
    pub window_width: f32,
    /// Saved logical window height.
    pub window_height: f32,
    /// Default new-canvas width in pixels.
    pub default_width: u32,
    /// Default new-canvas height in pixels.
    pub default_height: u32,
    /// Whether new documents start with a transparent background.
    pub transparent_bg: bool,
    /// Active stroke size in pixels (`1..=64`).
    pub brush_size: u32,
    /// Brush and eraser edge softness (`0.0..=1.0`).
    pub brush_softness: f32,
    /// Bucket fill channel tolerance (`0..=128`).
    pub fill_tolerance: u8,
    /// Rounded-rectangle corner radius in pixels (`2..=64`).
    pub corner_radius: u32,
    /// Text tool font size in pixels (`10..=96`).
    pub text_size: u32,
    /// Show pixel grid when zoomed to 400% or higher.
    pub show_grid: bool,
    /// Primary foreground color as straight `0xAARRGGBB`.
    pub primary_color: u32,
    /// Secondary background color as straight `0xAARRGGBB`.
    pub secondary_color: u32,
    /// JPEG export quality (`40..=100`).
    pub jpeg_quality: u8,
    /// Recently picked custom colors (straight `0xAARRGGBB`, up to 8).
    pub recent_colors: Vec<u32>,
}

impl Default for PaintConfig {
    fn default() -> Self {
        Self {
            window_width: 1120.0,
            window_height: 700.0,
            default_width: DEFAULT_CANVAS_W,
            default_height: DEFAULT_CANVAS_H,
            transparent_bg: true,
            brush_size: 4,
            brush_softness: 0.45,
            fill_tolerance: 18,
            corner_radius: 16,
            text_size: 24,
            show_grid: true,
            primary_color: 0xFF0B_7358,
            secondary_color: 0xFFFF_FFFF,
            jpeg_quality: 90,
            recent_colors: Vec::new(),
        }
    }
}

impl PaintConfig {
    /// Parses settings from Ferrite `key = value` configuration text.
    pub fn parse_str(text: &str) -> Self {
        let mut cfg = Self::default();
        let pairs = Config::parse(text);
        for (k, v) in pairs.section("").entries() {
            match k {
                "window_width" => {
                    if let Ok(n) = v.parse::<f32>()
                        && n.is_finite()
                    {
                        cfg.window_width = n.clamp(640.0, 3840.0);
                    }
                }
                "window_height" => {
                    if let Ok(n) = v.parse::<f32>()
                        && n.is_finite()
                    {
                        cfg.window_height = n.clamp(420.0, 2160.0);
                    }
                }
                "default_width" => {
                    if let Ok(n) = v.parse::<u32>() {
                        cfg.default_width = n.clamp(16, 4096);
                    }
                }
                "default_height" => {
                    if let Ok(n) = v.parse::<u32>() {
                        cfg.default_height = n.clamp(16, 4096);
                    }
                }
                "transparent_bg" => cfg.transparent_bg = parse_bool(v, cfg.transparent_bg),
                "brush_size" => {
                    if let Ok(n) = v.parse::<u32>() {
                        cfg.brush_size = n.clamp(1, 64);
                    }
                }
                "brush_softness" => {
                    if let Ok(n) = v.parse::<u32>() {
                        cfg.brush_softness = (n.min(100) as f32) / 100.0;
                    }
                }
                "fill_tolerance" => {
                    if let Ok(n) = v.parse::<u8>() {
                        cfg.fill_tolerance = n.min(128);
                    }
                }
                "corner_radius" => {
                    if let Ok(n) = v.parse::<u32>() {
                        cfg.corner_radius = n.clamp(2, 64);
                    }
                }
                "text_size" => {
                    if let Ok(n) = v.parse::<u32>() {
                        cfg.text_size = n.clamp(10, 96);
                    }
                }
                "show_grid" => cfg.show_grid = parse_bool(v, cfg.show_grid),
                "primary_color" => {
                    if let Some(c) = parse_hex_argb(v) {
                        cfg.primary_color = c;
                    }
                }
                "secondary_color" => {
                    if let Some(c) = parse_hex_argb(v) {
                        cfg.secondary_color = c;
                    }
                }
                "jpeg_quality" => {
                    if let Ok(n) = v.parse::<u8>() {
                        cfg.jpeg_quality = n.clamp(40, 100);
                    }
                }
                "recent_colors" => {
                    cfg.recent_colors.clear();
                    for part in v.split(',') {
                        if let Some(c) = parse_hex_argb(part.trim())
                            && cfg.recent_colors.len() < 8
                            && !cfg.recent_colors.contains(&c)
                        {
                            cfg.recent_colors.push(c);
                        }
                    }
                }
                _ => {}
            }
        }
        cfg
    }

    /// Serializes settings into Ferrite `key = value` format.
    pub fn to_conf_string(&self) -> String {
        let mut out = String::new();
        out.push_str("# Ferrite paint settings\n");
        out.push_str(&format!("window_width = {}\n", self.window_width as u32));
        out.push_str(&format!("window_height = {}\n", self.window_height as u32));
        out.push_str(&format!("default_width = {}\n", self.default_width));
        out.push_str(&format!("default_height = {}\n", self.default_height));
        out.push_str(&format!("transparent_bg = {}\n", self.transparent_bg));
        out.push_str(&format!("brush_size = {}\n", self.brush_size));
        out.push_str(&format!(
            "brush_softness = {}\n",
            ((self.brush_softness.clamp(0.0, 1.0) * 100.0) + 0.5) as u32
        ));
        out.push_str(&format!("fill_tolerance = {}\n", self.fill_tolerance));
        out.push_str(&format!("corner_radius = {}\n", self.corner_radius));
        out.push_str(&format!("text_size = {}\n", self.text_size));
        out.push_str(&format!("show_grid = {}\n", self.show_grid));
        out.push_str(&format!("primary_color = #{:08X}\n", self.primary_color));
        out.push_str(&format!(
            "secondary_color = #{:08X}\n",
            self.secondary_color
        ));
        out.push_str(&format!("jpeg_quality = {}\n", self.jpeg_quality));
        if !self.recent_colors.is_empty() {
            out.push_str("recent_colors = ");
            for (i, c) in self.recent_colors.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&format!("#{:08X}", c));
            }
            out.push('\n');
        }
        out
    }

    /// Loads configuration from `path`, falling back to defaults if absent or invalid.
    pub fn load_from(path: &str) -> Self {
        match fs::read_to_string(path) {
            Ok(txt) => Self::parse_str(&txt),
            Err(_) => Self::default(),
        }
    }

    /// Atomically saves configuration to `path` via exclusive temp file, sync, rename, and dir sync.
    pub fn save_to(&self, path: &str) -> Result<(), String> {
        let parent_dir = match path.rsplit_once('/') {
            Some((p, _)) if !p.is_empty() => {
                let _ = fs::create_dir_all(p);
                p
            }
            Some(_) => "/",
            None => ".",
        };
        let body = self.to_conf_string();
        let pid = fe_ulib::process::id();
        let mut opened = None;
        for _ in 0..64 {
            let n = TMP_NONCE.fetch_add(1, Ordering::Relaxed);
            let candidate = format!("{path}.tmp.{pid}.{n}");
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&candidate)
            {
                Ok(f) => {
                    opened = Some((candidate, f));
                    break;
                }
                Err(fe_abi::Errno::EEXIST) => continue,
                Err(_) => return Err(String::from("Could not create settings file.")),
            }
        }
        let (tmp, mut f) = opened.ok_or_else(|| String::from("Could not create settings file."))?;
        if f.write_all(body.as_bytes()).is_err() || f.sync_all().is_err() {
            drop(f);
            let _ = fs::remove_file(&tmp);
            return Err(String::from("Could not write settings file."));
        }
        drop(f);
        fs::rename(&tmp, path).map_err(|_| {
            let _ = fs::remove_file(&tmp);
            String::from("Could not replace settings file.")
        })?;
        if let Ok(dir) = fs::File::open(parent_dir) {
            let _ = dir.sync_all();
        }
        Ok(())
    }

    /// Records a custom color at the front of the recent color list.
    pub fn record_recent_color(&mut self, argb: u32) {
        self.recent_colors.retain(|&c| c != argb);
        self.recent_colors.insert(0, argb);
        if self.recent_colors.len() > 8 {
            self.recent_colors.truncate(8);
        }
    }
}

/// Returns `~/.config/paint/config.conf` if `HOME` is set.
pub fn default_config_path() -> Option<String> {
    let home = fe_ulib::env::var("HOME").ok()?;
    if home.is_empty() {
        return None;
    }
    Some(format!(
        "{}/.config/paint/config.conf",
        home.trim_end_matches('/')
    ))
}

/// Parsed command-line launch arguments for `paint`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LaunchArgs {
    /// Optional image file to open at startup.
    pub initial_path: Option<String>,
    /// Optional initial canvas width (`--width N`).
    pub width: Option<u32>,
    /// Optional initial canvas height (`--height N`).
    pub height: Option<u32>,
    /// Optional override for transparent background (`--transparent` / `--opaque`).
    pub transparent: Option<bool>,
}

impl LaunchArgs {
    /// Parses CLI arguments (excluding argv[0]).
    pub fn parse<I, S>(iter: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut out = Self::default();
        let mut it = iter.into_iter();
        while let Some(arg) = it.next() {
            let s = arg.as_ref();
            match s {
                "--transparent" => out.transparent = Some(true),
                "--opaque" => out.transparent = Some(false),
                "--width" => {
                    if let Some(v) = it.next()
                        && let Ok(n) = v.as_ref().parse::<u32>()
                    {
                        out.width = Some(n.clamp(16, 4096));
                    }
                }
                "--height" => {
                    if let Some(v) = it.next()
                        && let Ok(n) = v.as_ref().parse::<u32>()
                    {
                        out.height = Some(n.clamp(16, 4096));
                    }
                }
                "--" => {
                    if let Some(p) = it.next()
                        && out.initial_path.is_none()
                    {
                        out.initial_path = Some(String::from(p.as_ref()));
                    }
                }
                other if !other.starts_with('-') && out.initial_path.is_none() => {
                    out.initial_path = Some(String::from(other));
                }
                _ => {}
            }
        }
        out
    }
}

fn parse_bool(s: &str, default: bool) -> bool {
    match s.trim() {
        "true" | "1" | "yes" | "on" => true,
        "false" | "0" | "no" | "off" => false,
        _ => default,
    }
}

/// Parses `#RRGGBB` or `#AARRGGBB` hex string into straight `0xAARRGGBB`.
pub fn parse_hex_argb(s: &str) -> Option<u32> {
    let hex = s.trim().strip_prefix('#').unwrap_or(s.trim());
    match hex.len() {
        6 => u32::from_str_radix(hex, 16)
            .ok()
            .map(|rgb| 0xFF00_0000 | rgb),
        8 => u32::from_str_radix(hex, 16).ok(),
        _ => None,
    }
}
