//! Persistent editor settings and CLI argument parsing for `textedit`.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use fe_ulib::env;
use fe_ulib::fs;
use fe_ulib::io::Write;

/// Default window width in logical pixels.
pub const DEFAULT_WINDOW_WIDTH: f32 = 1120.0;
/// Default window height in logical pixels.
pub const DEFAULT_WINDOW_HEIGHT: f32 = 700.0;
/// Minimum window width in logical pixels.
pub const MIN_WINDOW_WIDTH: f32 = 640.0;
/// Minimum window height in logical pixels.
pub const MIN_WINDOW_HEIGHT: f32 = 420.0;
/// Default editor monospace font size in logical pixels.
pub const DEFAULT_FONT_SIZE: u32 = 13;
/// Minimum zoom monospace font size.
pub const MIN_FONT_SIZE: u32 = 9;
/// Maximum zoom monospace font size.
pub const MAX_FONT_SIZE: u32 = 28;
/// Maximum recent file paths stored in configuration.
pub const MAX_RECENT_FILES: usize = 12;

/// Persistent settings stored in `~/.config/textedit/config.conf`.
#[derive(Clone, Debug, PartialEq)]
pub struct EditorConfig {
    /// Saved window width in logical pixels.
    pub window_width: f32,
    /// Saved window height in logical pixels.
    pub window_height: f32,
    /// Editor monospace font size in logical pixels (9..=28).
    pub font_size: u32,
    /// Wrap long lines at the viewport right margin.
    pub soft_wrap: bool,
    /// Render spaces and tabs visibly.
    pub show_whitespace: bool,
    /// Show the line-number gutter.
    pub show_line_numbers: bool,
    /// Automatically indent newly inserted lines.
    pub auto_indent: bool,
    /// Number of columns per tab stop (2..=8).
    pub tab_width: usize,
    /// Insert spaces when pressing Tab.
    pub use_spaces: bool,
    /// Most-recently opened file paths (newest first).
    pub recent_files: Vec<String>,
}

impl Default for EditorConfig {
    fn default() -> Self {
        Self {
            window_width: DEFAULT_WINDOW_WIDTH,
            window_height: DEFAULT_WINDOW_HEIGHT,
            font_size: DEFAULT_FONT_SIZE,
            soft_wrap: false,
            show_whitespace: false,
            show_line_numbers: true,
            auto_indent: true,
            tab_width: 4,
            use_spaces: true,
            recent_files: Vec::new(),
        }
    }
}

impl EditorConfig {
    /// Returns the default configuration path `~/.config/textedit/config.conf`.
    pub fn default_path() -> Option<String> {
        let home = env::var("HOME").ok()?;
        if home.is_empty() {
            return None;
        }
        let trimmed = home.trim_end_matches('/');
        Some(format!("{trimmed}/.config/textedit/config.conf"))
    }

    /// Clamps all numeric settings into safe bounds and deduplicates recent files.
    pub fn sanitize(&mut self) {
        if !self.window_width.is_finite() {
            self.window_width = DEFAULT_WINDOW_WIDTH;
        }
        if !self.window_height.is_finite() {
            self.window_height = DEFAULT_WINDOW_HEIGHT;
        }
        self.window_width = self.window_width.clamp(MIN_WINDOW_WIDTH, 3840.0);
        self.window_height = self.window_height.clamp(MIN_WINDOW_HEIGHT, 2160.0);
        self.font_size = self.font_size.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
        self.tab_width = self.tab_width.clamp(2, 8);

        let mut deduped = Vec::new();
        for p in &self.recent_files {
            if !p.is_empty() && !deduped.iter().any(|x| x == p) {
                deduped.push(p.clone());
                if deduped.len() >= MAX_RECENT_FILES {
                    break;
                }
            }
        }
        self.recent_files = deduped;
    }

    /// Records `path` at the front of the recent-files list.
    pub fn record_recent(&mut self, path: &str) {
        if path.is_empty() {
            return;
        }
        self.recent_files.retain(|p| p != path);
        self.recent_files.insert(0, String::from(path));
        if self.recent_files.len() > MAX_RECENT_FILES {
            self.recent_files.truncate(MAX_RECENT_FILES);
        }
    }

    /// Parses key=value configuration text.
    pub fn parse(text: &str) -> Self {
        let mut cfg = Self::default();
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, val)) = line.split_once('=') else {
                continue;
            };
            let k = key.trim();
            let v = val.trim();
            match k {
                "window_width" => {
                    if let Ok(n) = v.parse::<u32>() {
                        cfg.window_width = n as f32;
                    }
                }
                "window_height" => {
                    if let Ok(n) = v.parse::<u32>() {
                        cfg.window_height = n as f32;
                    }
                }
                "font_size" => {
                    if let Ok(n) = v.parse::<u32>() {
                        cfg.font_size = n;
                    }
                }
                "soft_wrap" => cfg.soft_wrap = parse_bool(v, cfg.soft_wrap),
                "show_whitespace" => cfg.show_whitespace = parse_bool(v, cfg.show_whitespace),
                "show_line_numbers" => {
                    cfg.show_line_numbers = parse_bool(v, cfg.show_line_numbers);
                }
                "auto_indent" => cfg.auto_indent = parse_bool(v, cfg.auto_indent),
                "tab_width" => {
                    if let Ok(n) = v.parse::<usize>() {
                        cfg.tab_width = n;
                    }
                }
                "use_spaces" => cfg.use_spaces = parse_bool(v, cfg.use_spaces),
                "recent" if !v.is_empty() && !v.contains('\n') && !v.contains('\r') => {
                    cfg.recent_files.push(String::from(v));
                }
                _ => {}
            }
        }
        cfg.sanitize();
        cfg
    }

    /// Formats configuration as plain key=value text.
    pub fn format(&self) -> String {
        let mut out = String::new();
        out.push_str("# Ferrite textedit configuration\n");
        let w = (self.window_width + 0.5) as u32;
        let h = (self.window_height + 0.5) as u32;
        out.push_str(&format!("window_width = {w}\n"));
        out.push_str(&format!("window_height = {h}\n"));
        out.push_str(&format!("font_size = {}\n", self.font_size));
        out.push_str(&format!("soft_wrap = {}\n", self.soft_wrap));
        out.push_str(&format!("show_whitespace = {}\n", self.show_whitespace));
        out.push_str(&format!("show_line_numbers = {}\n", self.show_line_numbers));
        out.push_str(&format!("auto_indent = {}\n", self.auto_indent));
        out.push_str(&format!("tab_width = {}\n", self.tab_width));
        out.push_str(&format!("use_spaces = {}\n", self.use_spaces));
        for p in self.recent_files.iter().take(MAX_RECENT_FILES) {
            if !p.contains('\n') && !p.contains('\r') {
                out.push_str(&format!("recent = {p}\n"));
            }
        }
        out
    }

    /// Loads configuration from `path`, returning defaults if unreadable.
    pub fn load_file(path: &str) -> Self {
        match fs::read_to_string(path) {
            Ok(text) => Self::parse(&text),
            Err(_) => Self::default(),
        }
    }

    /// Atomically saves configuration to `path` via a sibling temporary file and rename.
    pub fn save_file(&self, path: &str) -> Result<(), String> {
        let mut clean = self.clone();
        clean.sanitize();
        if let Some((parent, _)) = path.rsplit_once('/')
            && !parent.is_empty()
        {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Could not create config directory '{parent}': {e}"))?;
        }
        let pid = fe_ulib::process::id();
        let body = clean.format();
        let mut created = None;
        for seq in 0u32..32 {
            let candidate = format!("{path}.tmp.{pid}.{seq}");
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o644)
                .open(&candidate)
            {
                Ok(f) => {
                    created = Some((candidate, f));
                    break;
                }
                Err(fe_ulib::Errno::EEXIST) => continue,
                Err(e) => return Err(format!("Could not create temp config '{candidate}': {e}")),
            }
        }
        let Some((tmp, mut f)) = created else {
            return Err(format!("Could not allocate temp config for '{path}'"));
        };
        let write_res = f
            .write_all(body.as_bytes())
            .map_err(|e| format!("Could not write temp config '{tmp}': {e}"));
        if write_res.is_ok() {
            let _ = f.sync_all();
        }
        drop(f);
        if let Err(err) = write_res {
            let _ = fs::remove_file(&tmp);
            return Err(err);
        }
        fs::rename(&tmp, path).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            format!("Could not replace config '{path}': {e}")
        })?;
        Ok(())
    }
}

fn parse_bool(s: &str, default: bool) -> bool {
    match s {
        "true" | "1" | "yes" | "on" => true,
        "false" | "0" | "no" | "off" => false,
        _ => default,
    }
}

/// Parsed command-line arguments for `textedit`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LaunchArgs {
    /// Files to open on startup.
    pub files: Vec<String>,
    /// Open initial files in read-only mode.
    pub read_only: bool,
    /// Optional 1-based line number to jump to on the first opened file.
    pub initial_line: Option<usize>,
    /// Print usage text and exit cleanly.
    pub show_help: bool,
}

impl LaunchArgs {
    /// Parses CLI arguments (excluding `argv[0]`).
    pub fn parse<S: AsRef<str>>(args: &[S]) -> Result<Self, String> {
        let mut out = Self::default();
        let mut i = 0usize;
        let mut after_dash = false;
        while i < args.len() {
            let arg = args[i].as_ref();
            if !after_dash {
                match arg {
                    "--" => {
                        after_dash = true;
                        i += 1;
                        continue;
                    }
                    "-h" | "--help" => {
                        out.show_help = true;
                        return Ok(out);
                    }
                    "-R" | "--read-only" => {
                        out.read_only = true;
                        i += 1;
                        continue;
                    }
                    "--line" => {
                        i += 1;
                        let Some(val) = args.get(i) else {
                            return Err(String::from("--line requires a line number"));
                        };
                        let n = val
                            .as_ref()
                            .parse::<usize>()
                            .map_err(|_| format!("invalid line number '{}'", val.as_ref()))?;
                        out.initial_line = Some(n.max(1));
                        i += 1;
                        continue;
                    }
                    _ if arg.starts_with('+') && arg.len() > 1 => {
                        let n = arg[1..]
                            .parse::<usize>()
                            .map_err(|_| format!("invalid line offset '{arg}'"))?;
                        out.initial_line = Some(n.max(1));
                        i += 1;
                        continue;
                    }
                    _ if arg.starts_with("--line=") => {
                        let val = &arg[7..];
                        let n = val
                            .parse::<usize>()
                            .map_err(|_| format!("invalid line number '{val}'"))?;
                        out.initial_line = Some(n.max(1));
                        i += 1;
                        continue;
                    }
                    _ if arg.starts_with('-') && arg.len() > 1 => {
                        return Err(format!("unknown option '{arg}'"));
                    }
                    _ => {}
                }
            }
            out.files.push(String::from(arg));
            i += 1;
        }
        Ok(out)
    }

    /// Short CLI usage help text.
    pub const fn usage() -> &'static str {
        "Usage: textedit [OPTIONS] [FILE...]\n\nOptions:\n  -R, --read-only   Open files in read-only mode\n  --line N, +N      Jump to line N in the first file\n  -h, --help        Show this help message"
    }
}
