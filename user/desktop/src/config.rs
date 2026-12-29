//! Appearance configuration, system settings and file watcher.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use fe_display::{Appearance, ScreenEdge};
use fe_theme::{Accent, DEFAULT_FONT_SIZE, Theme, ThemeId, Wallpaper};
use fe_ui::ThemeContext;
use fe_ulib::io::Read;
use fe_ulib::{Errno, fs, path};
use fe_util::config::Config;

/// Maximum configuration file size read from disk (256 KiB).
const MAX_CONFIG_BYTES: usize = 256 * 1024;

/// Default pinned application ids shown in the panel.
pub const DEFAULT_PINNED: &[&str] = &["terminal", "files", "textedit", "settings"];

/// Edge of the screen where the desktop panel sits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BarEdge {
    /// Lower edge of the screen, matching the default Ferrite layout.
    #[default]
    Bottom,
    /// Upper edge of the screen.
    Top,
}

impl BarEdge {
    /// Converts to the `fe-display` screen edge for reserved space requests.
    pub const fn screen_edge(self) -> ScreenEdge {
        match self {
            BarEdge::Bottom => ScreenEdge::Bottom,
            BarEdge::Top => ScreenEdge::Top,
        }
    }

    /// Parses a bar edge name (`top` or `bottom`), case-insensitive.
    pub fn from_name(name: &str) -> Option<BarEdge> {
        let trimmed = name.trim();
        if trimmed.eq_ignore_ascii_case("top") {
            Some(BarEdge::Top)
        } else if trimmed.eq_ignore_ascii_case("bottom") {
            Some(BarEdge::Bottom)
        } else {
            None
        }
    }

    /// Canonical identifier written to configuration files.
    pub const fn as_str(self) -> &'static str {
        match self {
            BarEdge::Bottom => "bottom",
            BarEdge::Top => "top",
        }
    }
}

/// User appearance preferences stored in `~/.config/appearance.conf`.
#[derive(Clone, Debug, PartialEq)]
pub struct AppearanceConfig {
    /// Theme identifier (`core-light`, `core-dark`, `basalt`, `paper`, `moss`, `high-contrast`).
    pub theme: ThemeId,
    /// Accent color (`enamel`, `copper`, `cobalt`, `plum`, `amber`, `steel`).
    pub accent: Accent,
    /// Wallpaper identifier (`core-plane`, `field-lines`, `domains`, `strata`),
    /// `solid:#RRGGBB`, `gradient:#RRGGBB,#RRGGBB`, or a path to an image file.
    pub wallpaper: String,
    /// Display scale factor clamped to `1.0..=2.0`.
    pub scale: f32,
    /// Disables UI transitions when true.
    pub reduce_motion: bool,
    /// Logical body text size in pixels (`10..=28`, default 13).
    pub font_size: u32,
    /// Formats times in 24-hour style when true.
    pub clock_24h: bool,
    /// Suppresses non-critical notification pop-ups when true.
    pub do_not_disturb: bool,
    /// Applies a subtle warm tint when true.
    pub night_light: bool,
    /// Which screen edge holds the panel (`bottom` by default).
    pub bar_edge: BarEdge,
    /// Ordered list of pinned application ids on the panel.
    pub pinned_apps: Vec<String>,
}

impl Default for AppearanceConfig {
    fn default() -> AppearanceConfig {
        AppearanceConfig {
            theme: ThemeId::CoreLight,
            accent: Accent::Enamel,
            wallpaper: String::from(Wallpaper::CorePlane.id()),
            scale: 1.0,
            reduce_motion: false,
            font_size: DEFAULT_FONT_SIZE,
            clock_24h: true,
            do_not_disturb: false,
            night_light: false,
            bar_edge: BarEdge::Bottom,
            pinned_apps: DEFAULT_PINNED.iter().map(|s| (*s).to_string()).collect(),
        }
    }
}

impl AppearanceConfig {
    /// Parses `~/.config/appearance.conf` content, falling back to safe defaults for missing or invalid fields.
    pub fn parse(text: &str) -> AppearanceConfig {
        let cfg = Config::parse(text);
        let mut out = AppearanceConfig::default();

        if let Some(name) = cfg.get("theme")
            && let Some(id) = ThemeId::from_name(name)
        {
            out.theme = id;
        }
        if let Some(name) = cfg.get("accent")
            && let Some(acc) = Accent::from_name(name)
        {
            out.accent = acc;
        }
        if let Some(wp) = cfg.get("wallpaper") {
            let trimmed = wp.trim();
            if !trimmed.is_empty() && trimmed.len() <= fe_display::MAX_PATH {
                out.wallpaper = trimmed.to_string();
            }
        }
        if let Some(scale) = cfg.get("scale").and_then(|v| v.trim().parse::<f32>().ok())
            && scale.is_finite()
        {
            out.scale = scale.clamp(1.0, 2.0);
        }
        out.reduce_motion = cfg.bool_or("reduce_motion", out.reduce_motion);
        if let Some(fs) = cfg
            .get("font_size")
            .and_then(|v| v.trim().parse::<u32>().ok())
            && (10..=28).contains(&fs)
        {
            out.font_size = fs;
        }
        out.clock_24h = cfg.bool_or("clock_24h", out.clock_24h);
        out.do_not_disturb = cfg.bool_or("do_not_disturb", out.do_not_disturb);
        out.night_light = cfg.bool_or("night_light", out.night_light);
        if let Some(edge) = cfg.get("bar_edge").and_then(BarEdge::from_name) {
            out.bar_edge = edge;
        }
        if cfg.get("pinned").is_some() {
            let parsed: Vec<String> = cfg
                .list("pinned")
                .into_iter()
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty() && s.len() <= 64)
                .take(16)
                .collect();
            out.pinned_apps = parsed;
        }
        out
    }

    /// Serializes this configuration into canonical `key = value` lines.
    pub fn to_config_string(&self) -> String {
        let mut out = String::from("# Ferrite desktop appearance settings\n");
        out.push_str(&format!("theme = {}\n", self.theme.id()));
        out.push_str(&format!("accent = {}\n", self.accent.id()));
        out.push_str(&format!("wallpaper = {}\n", self.wallpaper));
        let scale_pct = self.scale_percent();
        out.push_str(&format!(
            "scale = {}.{:02}\n",
            scale_pct / 100,
            scale_pct % 100
        ));
        out.push_str(&format!("reduce_motion = {}\n", self.reduce_motion));
        out.push_str(&format!("font_size = {}\n", self.font_size));
        out.push_str(&format!("clock_24h = {}\n", self.clock_24h));
        out.push_str(&format!("do_not_disturb = {}\n", self.do_not_disturb));
        out.push_str(&format!("night_light = {}\n", self.night_light));
        out.push_str(&format!("bar_edge = {}\n", self.bar_edge.as_str()));
        out.push_str(&format!("pinned = {}\n", self.pinned_apps.join(", ")));
        out
    }

    /// Scale expressed as integer percentage in `100..=200`.
    pub fn scale_percent(&self) -> u32 {
        let pct = round_f32(self.scale.clamp(1.0, 2.0) * 100.0);
        pct.clamp(100, 200) as u32
    }

    /// Resolves the active `fe-theme` [`Theme`].
    pub fn theme(&self) -> Theme {
        Theme::new(self.theme, self.accent, self.font_size)
    }

    /// Builds a `fe-ui` [`ThemeContext`] from this configuration.
    pub fn to_theme_context(&self) -> ThemeContext {
        ThemeContext {
            theme: self.theme(),
            scale: self.scale.clamp(1.0, 2.0),
            reduce_motion: self.reduce_motion,
            clock_24h: self.clock_24h,
            wallpaper: self.wallpaper.clone(),
        }
    }

    /// Converts to the compositor wire [`Appearance`] struct.
    pub fn to_display_appearance(&self) -> Appearance {
        Appearance {
            theme: self.theme.id().to_string(),
            accent: self.accent.id().to_string(),
            scale_percent: self.scale_percent(),
            reduce_motion: self.reduce_motion,
            wallpaper: self.wallpaper.clone(),
            font_size: self.font_size,
            clock_24h: self.clock_24h,
        }
    }

    /// Applies an incoming compositor [`Appearance`] event onto this configuration.
    /// Returns `true` when any visual setting changed.
    pub fn apply_display_appearance(&mut self, appearance: &Appearance) -> bool {
        let before = self.clone();
        if !appearance.theme.is_empty()
            && let Some(id) = ThemeId::from_name(&appearance.theme)
        {
            self.theme = id;
        }
        if !appearance.accent.is_empty()
            && let Some(acc) = Accent::from_name(&appearance.accent)
        {
            self.accent = acc;
        }
        let s = appearance.scale();
        if s.is_finite() {
            self.scale = s.clamp(1.0, 2.0);
        }
        self.reduce_motion = appearance.reduce_motion;
        if !appearance.wallpaper.is_empty()
            && appearance.wallpaper.len() <= fe_display::MAX_PATH
            && !appearance.wallpaper.bytes().any(|b| b < 0x20 || b == 0x7f)
        {
            self.wallpaper = appearance.wallpaper.clone();
        }
        if appearance.font_size != 0 && (10..=28).contains(&appearance.font_size) {
            self.font_size = appearance.font_size;
        }
        self.clock_24h = appearance.clock_24h;
        *self != before
    }

    /// Reads `~/.config/appearance.conf` from `path`, returning default settings if missing.
    pub fn load_file(file_path: &str) -> AppearanceConfig {
        match read_bounded_text(file_path, MAX_CONFIG_BYTES) {
            Ok(text) => AppearanceConfig::parse(&text),
            Err(_) => AppearanceConfig::default(),
        }
    }

    /// Persists settings atomically to `file_path`, creating parent directories when needed.
    pub fn save_file(&self, file_path: &str) -> fe_ulib::Result<()> {
        if let Some(parent) = path::parent(file_path)
            && !parent.is_empty()
            && parent != "/"
        {
            fs::create_dir_all(parent)?;
        }
        fs::write_atomic(file_path, self.to_config_string().as_bytes())
    }
}

/// Watches `~/.config/appearance.conf` for on-disk edits and syncs changes cleanly.
#[derive(Clone, Debug)]
pub struct AppearanceWatcher {
    path: String,
    current: AppearanceConfig,
    last_mtime_ns: Option<i64>,
    last_len: u64,
    last_hash: u64,
}

impl AppearanceWatcher {
    /// Creates a watcher rooted at `home_dir` (`<home>/.config/appearance.conf`).
    pub fn for_home(home_dir: &str) -> AppearanceWatcher {
        let file = path::join(home_dir, ".config/appearance.conf");
        AppearanceWatcher::new(file)
    }

    /// Creates a watcher for a specific configuration file path.
    pub fn new(file_path: impl Into<String>) -> AppearanceWatcher {
        let file_path = file_path.into();
        let mut watcher = AppearanceWatcher {
            path: file_path,
            current: AppearanceConfig::default(),
            last_mtime_ns: None,
            last_len: 0,
            last_hash: 0,
        };
        let _ = watcher.poll();
        watcher
    }

    /// Path being watched.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Active parsed appearance configuration.
    pub fn config(&self) -> &AppearanceConfig {
        &self.current
    }

    /// Active `fe-theme` [`Theme`].
    pub fn theme(&self) -> Theme {
        self.current.theme()
    }

    /// Active `fe-ui` [`ThemeContext`].
    pub fn theme_context(&self) -> ThemeContext {
        self.current.to_theme_context()
    }

    /// Checks disk metadata and file contents. Returns `Some(&AppearanceConfig)` when the
    /// effective configuration changed since the last poll or save.
    pub fn poll(&mut self) -> Option<&AppearanceConfig> {
        let meta = fs::metadata(&self.path).ok()?;
        let len = meta.len();
        if len as usize > MAX_CONFIG_BYTES {
            return None;
        }
        let mtime_ns = meta.modified().ok().map(|t| t.unix_nanos());
        if self.last_mtime_ns == mtime_ns && self.last_len == len && self.last_hash != 0 {
            return None;
        }
        let text = read_bounded_text(&self.path, MAX_CONFIG_BYTES).ok()?;
        let hash = fnv1a_64(text.as_bytes());
        self.last_mtime_ns = mtime_ns;
        self.last_len = len;
        if hash == self.last_hash && self.last_hash != 0 {
            return None;
        }
        self.last_hash = hash;
        let parsed = AppearanceConfig::parse(&text);
        if parsed != self.current {
            self.current = parsed;
            Some(&self.current)
        } else {
            None
        }
    }

    /// Updates the in-memory configuration, saves it to disk and updates the watcher fingerprint
    /// so the subsequent poll does not re-trigger redundantly.
    pub fn update_and_save(&mut self, next: AppearanceConfig) -> fe_ulib::Result<bool> {
        let changed = next != self.current;
        self.current = next;
        let serialized = self.current.to_config_string();
        if let Some(parent) = path::parent(&self.path)
            && !parent.is_empty()
            && parent != "/"
        {
            fs::create_dir_all(parent)?;
        }
        fs::write_atomic(&self.path, serialized.as_bytes())?;
        self.last_hash = fnv1a_64(serialized.as_bytes());
        if let Ok(meta) = fs::metadata(&self.path) {
            self.last_len = meta.len();
            self.last_mtime_ns = meta.modified().ok().map(|t| t.unix_nanos());
        }
        Ok(changed)
    }

    /// Applies an external compositor [`Appearance`] event without rewriting the file.
    pub fn apply_external(&mut self, appearance: &Appearance) -> bool {
        self.current.apply_display_appearance(appearance)
    }
}

/// Machine-wide settings stored in `/etc/ferrite.conf`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemConfig {
    /// Hostname of the machine.
    pub hostname: String,
    /// IANA timezone name (such as `UTC` or `Europe/Berlin`).
    pub timezone: String,
    /// Keyboard layout identifier (such as `us`, `uk`, `de`).
    pub keyboard: String,
    /// Default desktop theme id.
    pub theme: String,
}

impl Default for SystemConfig {
    fn default() -> SystemConfig {
        SystemConfig {
            hostname: String::from("ferrite"),
            timezone: String::from("UTC"),
            keyboard: String::from("us"),
            theme: String::from(ThemeId::CoreLight.id()),
        }
    }
}

impl SystemConfig {
    /// Parses `/etc/ferrite.conf` text.
    pub fn parse(text: &str) -> SystemConfig {
        let cfg = Config::parse(text);
        let mut out = SystemConfig::default();
        if let Some(h) = cfg.get("hostname")
            && !h.trim().is_empty()
        {
            out.hostname = h.trim().to_string();
        }
        if let Some(tz) = cfg.get("timezone")
            && !tz.trim().is_empty()
        {
            out.timezone = tz.trim().to_string();
        }
        if let Some(kb) = cfg.get("keyboard")
            && !kb.trim().is_empty()
        {
            out.keyboard = kb.trim().to_string();
        }
        if let Some(th) = cfg.get("theme")
            && !th.trim().is_empty()
        {
            out.theme = th.trim().to_string();
        }
        out
    }

    /// Loads `/etc/ferrite.conf` below `root_dir`, returning defaults if absent.
    pub fn load_from_root(root_dir: &str) -> SystemConfig {
        let file = join_under_root(root_dir, "/etc/ferrite.conf");
        match read_bounded_text(&file, MAX_CONFIG_BYTES) {
            Ok(text) => SystemConfig::parse(&text),
            Err(_) => SystemConfig::default(),
        }
    }

    /// Writes `/etc/ferrite.conf` below `root_dir`, preserving existing unrelated keys when possible.
    pub fn save_to_root(&self, root_dir: &str) -> fe_ulib::Result<()> {
        let file = join_under_root(root_dir, "/etc/ferrite.conf");
        if let Some(parent) = path::parent(&file)
            && !parent.is_empty()
            && parent != "/"
        {
            fs::create_dir_all(parent)?;
        }
        for val in [&self.hostname, &self.timezone, &self.keyboard, &self.theme] {
            if val.bytes().any(|b| b < 0x20 || b == 0x7f) {
                return Err(Errno::EINVAL);
            }
        }
        let mut cfg = match read_bounded_text(&file, MAX_CONFIG_BYTES) {
            Ok(existing) => Config::parse(&existing),
            Err(Errno::ENOENT) => Config::parse("# Ferrite OS system settings\n"),
            Err(err) => return Err(err),
        };
        cfg.set("hostname", &self.hostname)
            .map_err(|_| Errno::EINVAL)?;
        cfg.set("timezone", &self.timezone)
            .map_err(|_| Errno::EINVAL)?;
        cfg.set("keyboard", &self.keyboard)
            .map_err(|_| Errno::EINVAL)?;
        cfg.set("theme", &self.theme).map_err(|_| Errno::EINVAL)?;
        let mut text = cfg.to_string();
        if !text.ends_with('\n') {
            text.push('\n');
        }
        fs::write_atomic(&file, text.as_bytes())
    }
}

/// Resolves an absolute path inside `root_dir`.
pub fn join_under_root(root_dir: &str, absolute: &str) -> String {
    let trimmed = root_dir.trim_end_matches('/');
    if trimmed.is_empty() {
        absolute.to_string()
    } else {
        path::join(trimmed, absolute.trim_start_matches('/'))
    }
}

/// Reads up to `max_bytes` from `file_path` using streaming reads, failing with `EFBIG` if oversized.
pub fn read_bounded_bytes(file_path: &str, max_bytes: usize) -> fe_ulib::Result<Vec<u8>> {
    let mut file = fs::File::open(file_path)?;
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        if out.len().saturating_add(n) > max_bytes {
            return Err(Errno::EFBIG);
        }
        out.extend_from_slice(&buf[..n]);
    }
    Ok(out)
}

/// Reads a UTF-8 file up to `max_bytes` using streaming reads, failing with `EFBIG` if oversized.
pub fn read_bounded_text(file_path: &str, max_bytes: usize) -> fe_ulib::Result<String> {
    let bytes = read_bounded_bytes(file_path, max_bytes)?;
    String::from_utf8(bytes).map_err(|_| Errno::EINVAL)
}

/// Deterministic 64-bit FNV-1a hash for change detection and cache keys.
pub fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// Rounds a finite `f32` to the nearest `i32` without requiring `std` or `libm`.
pub(crate) fn round_f32(v: f32) -> i32 {
    if v >= 0.0 {
        (v + 0.5) as i32
    } else {
        (v - 0.5) as i32
    }
}

/// Computes the floor of a finite `f32` without requiring `std` or `libm`.
pub(crate) fn floor_f32(v: f32) -> f32 {
    let t = v as i32 as f32;
    if v < t { t - 1.0 } else { t }
}

/// Builds a [`fe_font::LayoutOptions`] for aligned, ellipsized, or wrapped text.
pub(crate) fn layout_opts(
    max_width: Option<f32>,
    ellipsis: fe_font::Ellipsis,
    align: fe_font::Align,
    wrap: fe_font::Wrap,
) -> fe_font::LayoutOptions {
    fe_font::LayoutOptions {
        max_width,
        wrap,
        ellipsis,
        align,
        ..fe_font::LayoutOptions::default()
    }
}
