//! Persistent settings (`~/.config/files.conf`) and CLI launch arguments for `files`.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use fe_ulib::io::Read;
use fe_ulib::{env, fs, path};

/// Maximum config file size read from disk (64 KiB).
pub const MAX_CONFIG_BYTES: usize = 64 * 1024;
/// Minimum logical window width.
pub const MIN_WINDOW_WIDTH: f32 = 520.0;
/// Minimum logical window height.
pub const MIN_WINDOW_HEIGHT: f32 = 340.0;
/// Default logical window width.
pub const DEFAULT_WINDOW_WIDTH: f32 = 1040.0;
/// Default logical window height.
pub const DEFAULT_WINDOW_HEIGHT: f32 = 660.0;
/// Default sidebar width in logical pixels.
pub const DEFAULT_SIDEBAR_WIDTH: f32 = 204.0;

/// Directory listing view mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ViewMode {
    /// Tabular list view with sortable columns.
    #[default]
    List,
    /// Multi-column icon grid with background image thumbnails.
    Icons,
}

impl ViewMode {
    /// Stable config identifier.
    pub const fn id(self) -> &'static str {
        match self {
            ViewMode::List => "list",
            ViewMode::Icons => "icons",
        }
    }

    /// Parses a config identifier.
    pub fn parse(s: &str) -> Option<ViewMode> {
        match s.trim() {
            "list" | "List" => Some(ViewMode::List),
            "icons" | "Icons" | "grid" => Some(ViewMode::Icons),
            _ => None,
        }
    }
}

/// Active sort column for folder entries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SortColumn {
    /// Alphabetical (case-insensitive) by name.
    #[default]
    Name,
    /// Byte length (directories sorted by name within folders-first group).
    Size,
    /// File type / extension label.
    Type,
    /// Last modification timestamp.
    Modified,
}

impl SortColumn {
    /// Column index matching the list-view table header.
    pub const fn index(self) -> usize {
        match self {
            SortColumn::Name => 0,
            SortColumn::Size => 1,
            SortColumn::Type => 2,
            SortColumn::Modified => 3,
        }
    }

    /// Resolves a list-view header column index back to a [`SortColumn`].
    pub const fn from_index(idx: usize) -> Option<SortColumn> {
        match idx {
            0 => Some(SortColumn::Name),
            1 => Some(SortColumn::Size),
            2 => Some(SortColumn::Type),
            3 => Some(SortColumn::Modified),
            _ => None,
        }
    }

    /// Stable config identifier.
    pub const fn id(self) -> &'static str {
        match self {
            SortColumn::Name => "name",
            SortColumn::Size => "size",
            SortColumn::Type => "type",
            SortColumn::Modified => "modified",
        }
    }

    /// Parses a config identifier.
    pub fn parse(s: &str) -> Option<SortColumn> {
        match s.trim() {
            "name" | "Name" => Some(SortColumn::Name),
            "size" | "Size" => Some(SortColumn::Size),
            "type" | "Type" => Some(SortColumn::Type),
            "modified" | "Modified" => Some(SortColumn::Modified),
            _ => None,
        }
    }
}

/// Persisted file-manager settings stored in `~/.config/files.conf`.
#[derive(Clone, Debug, PartialEq)]
pub struct FilesConfig {
    /// Remembered logical window width.
    pub window_width: f32,
    /// Remembered logical window height.
    pub window_height: f32,
    /// Sidebar width in logical pixels.
    pub sidebar_width: f32,
    /// Active view mode (list or icons).
    pub view_mode: ViewMode,
    /// Active sort column.
    pub sort_column: SortColumn,
    /// True for ascending sort order.
    pub sort_ascending: bool,
    /// True to show dot-prefixed hidden entries.
    pub show_hidden: bool,
    /// True to keep folders grouped ahead of files.
    pub folders_first: bool,
    /// Icon tile size in icon view (64..=128 logical px).
    pub icon_size: f32,
}

impl Default for FilesConfig {
    fn default() -> FilesConfig {
        FilesConfig {
            window_width: DEFAULT_WINDOW_WIDTH,
            window_height: DEFAULT_WINDOW_HEIGHT,
            sidebar_width: DEFAULT_SIDEBAR_WIDTH,
            view_mode: ViewMode::List,
            sort_column: SortColumn::Name,
            sort_ascending: true,
            show_hidden: false,
            folders_first: true,
            icon_size: 88.0,
        }
    }
}

impl FilesConfig {
    /// Clamps numeric fields to safe finite bounds.
    pub fn sanitize(&mut self) {
        if !self.window_width.is_finite() {
            self.window_width = DEFAULT_WINDOW_WIDTH;
        }
        if !self.window_height.is_finite() {
            self.window_height = DEFAULT_WINDOW_HEIGHT;
        }
        if !self.sidebar_width.is_finite() {
            self.sidebar_width = DEFAULT_SIDEBAR_WIDTH;
        }
        if !self.icon_size.is_finite() {
            self.icon_size = 88.0;
        }
        self.window_width = self.window_width.clamp(MIN_WINDOW_WIDTH, 3840.0);
        self.window_height = self.window_height.clamp(MIN_WINDOW_HEIGHT, 2160.0);
        self.sidebar_width = self.sidebar_width.clamp(150.0, 360.0);
        self.icon_size = self.icon_size.clamp(64.0, 128.0);
    }

    /// Parses `key = value` settings text, ignoring unknown keys and comments.
    pub fn parse(text: &str) -> FilesConfig {
        let mut cfg = FilesConfig::default();
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let key = k.trim();
            let val = v.trim();
            match key {
                "window_width" => {
                    if let Ok(n) = val.parse::<f32>() {
                        cfg.window_width = n;
                    }
                }
                "window_height" => {
                    if let Ok(n) = val.parse::<f32>() {
                        cfg.window_height = n;
                    }
                }
                "sidebar_width" => {
                    if let Ok(n) = val.parse::<f32>() {
                        cfg.sidebar_width = n;
                    }
                }
                "view_mode" => {
                    if let Some(m) = ViewMode::parse(val) {
                        cfg.view_mode = m;
                    }
                }
                "sort_column" => {
                    if let Some(c) = SortColumn::parse(val) {
                        cfg.sort_column = c;
                    }
                }
                "sort_ascending" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.sort_ascending = b;
                    }
                }
                "show_hidden" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.show_hidden = b;
                    }
                }
                "folders_first" => {
                    if let Some(b) = parse_bool(val) {
                        cfg.folders_first = b;
                    }
                }
                "icon_size" => {
                    if let Ok(n) = val.parse::<f32>() {
                        cfg.icon_size = n;
                    }
                }
                _ => {}
            }
        }
        cfg.sanitize();
        cfg
    }

    /// Serializes settings into deterministic `key = value` lines.
    pub fn to_config_string(&self) -> String {
        let mut c = self.clone();
        c.sanitize();
        format!(
            "# Ferrite Files configuration\n\
             window_width = {}\n\
             window_height = {}\n\
             sidebar_width = {}\n\
             view_mode = {}\n\
             sort_column = {}\n\
             sort_ascending = {}\n\
             show_hidden = {}\n\
             folders_first = {}\n\
             icon_size = {}\n",
            round_i32(c.window_width),
            round_i32(c.window_height),
            round_i32(c.sidebar_width),
            c.view_mode.id(),
            c.sort_column.id(),
            c.sort_ascending,
            c.show_hidden,
            c.folders_first,
            round_i32(c.icon_size),
        )
    }

    /// Default path `~/.config/files.conf` when `HOME` is set.
    pub fn default_path() -> Option<String> {
        let home = env::home_dir()?;
        if home.is_empty() {
            return None;
        }
        Some(path::join(&path::join(&home, ".config"), "files.conf"))
    }

    /// Loads config from disk with bounded reads, falling back to defaults if absent or unreadable.
    pub fn load_file(file_path: &str) -> FilesConfig {
        match read_bounded_text(file_path, MAX_CONFIG_BYTES) {
            Ok(text) => FilesConfig::parse(&text),
            Err(_) => FilesConfig::default(),
        }
    }

    /// Saves config atomically via temp file + sync + rename.
    pub fn save_file(&self, file_path: &str) -> fe_ulib::Result<()> {
        if let Some(parent) = path::parent(file_path)
            && !parent.is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let body = self.to_config_string();
        fs::write_atomic(file_path, body.as_bytes())
    }
}

/// Parsed command-line launch arguments for `files`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LaunchArgs {
    /// Optional starting folder path passed on the command line.
    pub initial_path: Option<String>,
    /// True when `--help` / `-h` was requested.
    pub show_help: bool,
}

impl LaunchArgs {
    /// Parses CLI arguments (excluding argv[0]).
    pub fn parse<S: AsRef<str>>(args: &[S]) -> core::result::Result<LaunchArgs, String> {
        let mut out = LaunchArgs::default();
        let mut i = 0;
        while i < args.len() {
            let arg = args[i].as_ref();
            match arg {
                "-h" | "--help" => {
                    out.show_help = true;
                    return Ok(out);
                }
                "--" => {
                    if let Some(next) = args.get(i + 1) {
                        out.initial_path = Some(next.as_ref().to_string());
                    }
                    break;
                }
                other if other.starts_with('-') => {
                    return Err(format!("Unknown option '{other}'."));
                }
                positional => {
                    if out.initial_path.is_none() {
                        out.initial_path = Some(positional.to_string());
                    } else {
                        return Err(format!("Unexpected extra argument '{positional}'."));
                    }
                }
            }
            i += 1;
        }
        Ok(out)
    }

    /// Short plain-text usage message.
    pub fn usage() -> &'static str {
        "Usage: files [PATH]\n\n\
         Options:\n\
         \x20 -h, --help    Show this help message\n"
    }
}

/// Reads up to `max_bytes` of UTF-8 text from `file_path` without risking unbounded allocation.
pub fn read_bounded_text(file_path: &str, max_bytes: usize) -> fe_ulib::Result<String> {
    let mut file = fs::File::open(file_path)?;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let limit = max_bytes.saturating_add(1);
    while buf.len() < limit {
        let want = chunk.len().min(limit - buf.len());
        let n = file.read(&mut chunk[..want])?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    if buf.len() > max_bytes {
        buf.truncate(max_bytes);
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn parse_bool(s: &str) -> Option<bool> {
    match s.trim() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// Deterministic `no_std` rounding to nearest `i32`.
pub fn round_i32(v: f32) -> i32 {
    if !v.is_finite() {
        return 0;
    }
    if v >= 0.0 {
        (v + 0.5) as i32
    } else {
        (v - 0.5) as i32
    }
}
