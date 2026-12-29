//! Settings pages, CLI argument parsing, and `~/.config` persistence.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use fe_display::Appearance;
use fe_theme::{
    Accent, DEFAULT_FONT_SIZE, MAX_FONT_SIZE, MIN_FONT_SIZE, Theme, ThemeId, Wallpaper,
};
use fe_ulib::{fs, path};
use fe_util::config::Config;

/// Default window logical width.
pub const DEFAULT_WINDOW_W: f32 = 1040.0;
/// Default window logical height.
pub const DEFAULT_WINDOW_H: f32 = 680.0;
/// Minimum window logical width.
pub const MIN_WINDOW_W: f32 = 680.0;
/// Minimum window logical height.
pub const MIN_WINDOW_H: f32 = 440.0;
/// Minimum pointer speed multiplier shared between UI and config.
pub const MIN_POINTER_SPEED: f32 = 0.25;
/// Maximum pointer speed multiplier shared between UI and config.
pub const MAX_POINTER_SPEED: f32 = 2.5;

/// Overwrites a byte slice with zeros while preventing dead-store elimination.
pub fn zero_bytes(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        *b = 0;
    }
    core::hint::black_box(buf);
}

/// Overwrites a byte buffer across its full allocated capacity before clearing it.
pub fn zero_vec(v: &mut Vec<u8>) {
    let cap = v.capacity();
    v.clear();
    v.resize(cap, 0);
    zero_bytes(v.as_mut_slice());
    v.clear();
}

/// Overwrites a secret `String` across its full allocated capacity before clearing it.
pub fn zero_string(s: &mut String) {
    let cap = s.capacity();
    s.clear();
    for _ in 0..cap {
        s.push('\0');
    }
    core::hint::black_box(s.as_bytes());
    s.clear();
}

/// Returns true if a secret byte slice is free of CR, LF, and NUL control bytes.
pub fn valid_secret_bytes(bytes: &[u8]) -> bool {
    !bytes.iter().any(|&b| matches!(b, b'\r' | b'\n' | 0))
}

/// Returns true if a config value contains no line breaks or NUL bytes.
pub fn is_safe_config_value(val: &str) -> bool {
    !val.bytes().any(|b| matches!(b, b'\r' | b'\n' | 0))
}

/// Validates a custom or built-in wallpaper value for `~/.config/appearance.conf`.
pub fn is_valid_wallpaper_value(val: &str) -> bool {
    let trimmed = val.trim();
    !trimmed.is_empty() && trimmed.len() <= fe_display::MAX_PATH && is_safe_config_value(trimmed)
}

/// All nine top-level pages of the Ferrite OS control centre.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SettingsPage {
    #[default]
    Appearance,
    Network,
    RemoteAccess,
    Users,
    DateTime,
    KeyboardMouse,
    Storage,
    Services,
    About,
}

impl SettingsPage {
    /// Ordered sidebar list of pages.
    pub const ALL: [SettingsPage; 9] = [
        SettingsPage::Appearance,
        SettingsPage::Network,
        SettingsPage::RemoteAccess,
        SettingsPage::Users,
        SettingsPage::DateTime,
        SettingsPage::KeyboardMouse,
        SettingsPage::Storage,
        SettingsPage::Services,
        SettingsPage::About,
    ];

    /// Canonical CLI and config slug.
    pub const fn id(self) -> &'static str {
        match self {
            SettingsPage::Appearance => "appearance",
            SettingsPage::Network => "network",
            SettingsPage::RemoteAccess => "remote",
            SettingsPage::Users => "users",
            SettingsPage::DateTime => "time",
            SettingsPage::KeyboardMouse => "input",
            SettingsPage::Storage => "storage",
            SettingsPage::Services => "services",
            SettingsPage::About => "about",
        }
    }

    /// Human-readable page title.
    pub const fn title(self) -> &'static str {
        match self {
            SettingsPage::Appearance => "Appearance",
            SettingsPage::Network => "Network",
            SettingsPage::RemoteAccess => "Remote access",
            SettingsPage::Users => "Users",
            SettingsPage::DateTime => "Date and time",
            SettingsPage::KeyboardMouse => "Keyboard and mouse",
            SettingsPage::Storage => "Storage",
            SettingsPage::Services => "Services",
            SettingsPage::About => "About",
        }
    }

    /// Short description shown below page title.
    pub const fn subtitle(self) -> &'static str {
        match self {
            SettingsPage::Appearance => {
                "Theme, accent colour, wallpaper, display scale and text size"
            }
            SettingsPage::Network => {
                "Interfaces, IP addressing, DNS, computer name and SSH address"
            }
            SettingsPage::RemoteAccess => "SSH server, authorised keys and remote desktop access",
            SettingsPage::Users => "Accounts, passwords and administrator rights",
            SettingsPage::DateTime => "Time zone, network time sync, clock format and manual time",
            SettingsPage::KeyboardMouse => "Keyboard layout, repeat rate and pointer speed",
            SettingsPage::Storage => "Mounted disks, free space and largest directories",
            SettingsPage::Services => "System services supervised by init and recent logs",
            SettingsPage::About => "System version, hardware details and software licences",
        }
    }

    /// Sidebar glyph hint drawn with theme icons or crisp vector primitives.
    pub const fn icon_name(self) -> &'static str {
        match self {
            SettingsPage::Appearance => "palette",
            SettingsPage::Network => "ethernet",
            SettingsPage::RemoteAccess => "terminal",
            SettingsPage::Users => "users",
            SettingsPage::DateTime => "clock",
            SettingsPage::KeyboardMouse => "sliders",
            SettingsPage::Storage => "disk",
            SettingsPage::Services => "server",
            SettingsPage::About => "info",
        }
    }

    /// Searchable keywords for sidebar filtering.
    pub const fn keywords(self) -> &'static [&'static str] {
        match self {
            SettingsPage::Appearance => &[
                "appearance",
                "theme",
                "dark",
                "light",
                "accent",
                "colour",
                "color",
                "wallpaper",
                "background",
                "scale",
                "dpi",
                "font",
                "motion",
            ],
            SettingsPage::Network => &[
                "network", "ip", "dhcp", "static", "fixed", "dns", "gateway", "hostname",
                "computer", "ethernet", "ssh",
            ],
            SettingsPage::RemoteAccess => &[
                "remote",
                "ssh",
                "sshd",
                "authorized_keys",
                "keys",
                "fingerprint",
                "password",
                "vnc",
                "rfb",
                "remoted",
                "desktop",
            ],
            SettingsPage::Users => &[
                "users", "accounts", "password", "admin", "sudo", "add", "remove", "profile",
            ],
            SettingsPage::DateTime => &[
                "date", "time", "timezone", "zone", "ntp", "clock", "24", "12", "hour",
            ],
            SettingsPage::KeyboardMouse => &[
                "keyboard", "mouse", "input", "layout", "keymap", "repeat", "pointer", "speed",
                "scroll",
            ],
            SettingsPage::Storage => &[
                "storage",
                "disk",
                "space",
                "partition",
                "mount",
                "usage",
                "df",
            ],
            SettingsPage::Services => &[
                "services", "daemon", "init", "start", "stop", "restart", "log",
            ],
            SettingsPage::About => &[
                "about",
                "version",
                "hardware",
                "model",
                "cpu",
                "processor",
                "memory",
                "ram",
                "temperature",
                "uptime",
                "licence",
                "license",
            ],
        }
    }

    /// Matches a page name or common alias from `settings PAGE`.
    pub fn from_arg(arg: &str) -> Option<SettingsPage> {
        let lower = arg.trim().to_ascii_lowercase();
        match lower.as_str() {
            "appearance" | "theme" | "wallpaper" | "display" => Some(SettingsPage::Appearance),
            "network" | "net" | "wifi" | "ethernet" => Some(SettingsPage::Network),
            "remote" | "remote-access" | "remote_access" | "ssh" | "vnc" | "remoted" => {
                Some(SettingsPage::RemoteAccess)
            }
            "users" | "user" | "accounts" | "account" => Some(SettingsPage::Users),
            "time" | "date" | "datetime" | "date-time" | "date_time" | "clock" | "timezone" => {
                Some(SettingsPage::DateTime)
            }
            "input" | "keyboard" | "mouse" | "keyboard-mouse" | "keyboard_mouse" => {
                Some(SettingsPage::KeyboardMouse)
            }
            "storage" | "disk" | "disks" => Some(SettingsPage::Storage),
            "services" | "service" | "daemons" => Some(SettingsPage::Services),
            "about" | "system" | "info" | "licences" | "licenses" => Some(SettingsPage::About),
            _ => None,
        }
    }

    /// Returns true if the sidebar search query matches this page.
    pub fn matches_query(self, query: &str) -> bool {
        let q = query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return true;
        }
        if self.title().to_ascii_lowercase().contains(&q)
            || self.subtitle().to_ascii_lowercase().contains(&q)
        {
            return true;
        }
        self.keywords().iter().any(|kw| kw.contains(&q))
    }
}

/// Parsed command-line options for `settings`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LaunchArgs {
    /// Initial page opened directly via `settings PAGE`.
    pub page: Option<SettingsPage>,
    /// Privileged helper invocation: `settings --apply KEY VALUE`.
    pub apply: Option<(String, String)>,
    /// Unknown page name supplied on CLI (reported clearly instead of silently ignored).
    pub unknown_page: Option<String>,
    /// CLI syntax error (unknown option or incomplete `--apply`).
    pub cli_error: Option<String>,
    /// Show CLI usage and exit.
    pub show_help: bool,
    /// Show version and exit.
    pub show_version: bool,
}

impl LaunchArgs {
    /// Parses CLI arguments (excluding `argv[0]`).
    pub fn parse<S: AsRef<str>, I: IntoIterator<Item = S>>(iter: I) -> LaunchArgs {
        let args: Vec<String> = iter.into_iter().map(|s| s.as_ref().to_string()).collect();
        let mut out = LaunchArgs::default();
        let mut i = 0;
        while i < args.len() {
            match args[i].as_str() {
                "-h" | "--help" => {
                    out.show_help = true;
                    i += 1;
                }
                "-V" | "--version" => {
                    out.show_version = true;
                    i += 1;
                }
                "--apply" => {
                    if i + 2 < args.len() {
                        out.apply = Some((args[i + 1].clone(), args[i + 2].clone()));
                        i += 3;
                    } else {
                        out.cli_error = Some(String::from(
                            "--apply requires both KEY and VALUE arguments.",
                        ));
                        break;
                    }
                }
                other if other.starts_with('-') => {
                    out.cli_error = Some(format!("unknown option '{other}'."));
                    break;
                }
                other => {
                    if let Some(p) = SettingsPage::from_arg(other) {
                        out.page = Some(p);
                    } else if out.unknown_page.is_none() {
                        out.unknown_page = Some(other.to_string());
                    }
                    i += 1;
                }
            }
        }
        if out.cli_error.is_none()
            && out.apply.is_some()
            && (out.page.is_some() || out.unknown_page.is_some())
        {
            out.cli_error = Some(String::from(
                "--apply accepts exactly KEY and VALUE with no extra arguments.",
            ));
        }
        out
    }
}

/// Persistent window preferences for `settings` (`~/.config/settings.conf`).
#[derive(Clone, Debug, PartialEq)]
pub struct SettingsConfig {
    /// Saved logical window width.
    pub window_width: f32,
    /// Saved logical window height.
    pub window_height: f32,
    /// Last opened page.
    pub last_page: SettingsPage,
}

impl Default for SettingsConfig {
    fn default() -> SettingsConfig {
        SettingsConfig {
            window_width: DEFAULT_WINDOW_W,
            window_height: DEFAULT_WINDOW_H,
            last_page: SettingsPage::Appearance,
        }
    }
}

impl SettingsConfig {
    /// Parses settings text in `key = value` format.
    pub fn parse_str(text: &str) -> SettingsConfig {
        let cfg = Config::parse(text);
        let mut out = SettingsConfig::default();
        if let Some(w) = cfg
            .get("window_width")
            .and_then(|v| v.trim().parse::<f32>().ok())
            && w.is_finite()
        {
            out.window_width = w.clamp(MIN_WINDOW_W, 3840.0);
        }
        if let Some(h) = cfg
            .get("window_height")
            .and_then(|v| v.trim().parse::<f32>().ok())
            && h.is_finite()
        {
            out.window_height = h.clamp(MIN_WINDOW_H, 2160.0);
        }
        if let Some(page) = cfg.get("last_page").and_then(SettingsPage::from_arg) {
            out.last_page = page;
        }
        out
    }

    /// Serializes to canonical `key = value` text.
    pub fn to_config_string(&self) -> String {
        format!(
            "# Ferrite settings window state
window_width = {}
window_height = {}
last_page = {}
",
            round_u32(self.window_width),
            round_u32(self.window_height),
            self.last_page.id(),
        )
    }

    /// Loads from `path`, returning defaults when absent or unreadable.
    pub fn load_from(path_str: &str) -> SettingsConfig {
        match fs::read_to_string(path_str) {
            Ok(text) => Self::parse_str(&text),
            Err(_) => Self::default(),
        }
    }

    /// Atomically writes settings to `path_str`.
    pub fn save_to(&self, path_str: &str) -> Result<(), String> {
        write_atomic_text(path_str, &self.to_config_string())
    }
}

/// Appearance state synchronized with `~/.config/appearance.conf` and `Request::SetAppearance`.
#[derive(Clone, Debug, PartialEq)]
pub struct AppearanceState {
    pub theme: ThemeId,
    pub accent: Accent,
    pub wallpaper: String,
    pub scale: f32,
    pub font_size: u32,
    pub reduce_motion: bool,
    pub clock_24h: bool,
    /// Preserved non-appearance keys owned by desktop shell.
    pub do_not_disturb: bool,
    pub night_light: bool,
    pub bar_edge: String,
    pub pinned: Option<String>,
}

impl Default for AppearanceState {
    fn default() -> AppearanceState {
        AppearanceState {
            theme: ThemeId::CoreLight,
            accent: Accent::Enamel,
            wallpaper: String::from(Wallpaper::CorePlane.id()),
            scale: 1.0,
            font_size: DEFAULT_FONT_SIZE,
            reduce_motion: false,
            clock_24h: true,
            do_not_disturb: false,
            night_light: false,
            bar_edge: String::from("bottom"),
            pinned: None,
        }
    }
}

impl AppearanceState {
    /// Parses `~/.config/appearance.conf` while preserving shell-owned fields.
    pub fn parse_str(text: &str) -> AppearanceState {
        let cfg = Config::parse(text);
        let mut out = AppearanceState::default();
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
        if let Some(wp) = cfg.get("wallpaper")
            && is_valid_wallpaper_value(wp)
        {
            out.wallpaper = wp.trim().to_string();
        }
        if let Some(scale) = cfg.get("scale").and_then(|v| v.trim().parse::<f32>().ok())
            && scale.is_finite()
        {
            out.scale = scale.clamp(1.0, 2.0);
        }
        if let Some(fs) = cfg
            .get("font_size")
            .and_then(|v| v.trim().parse::<u32>().ok())
        {
            out.font_size = fs.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
        }
        out.reduce_motion = cfg.bool_or("reduce_motion", out.reduce_motion);
        out.clock_24h = cfg.bool_or("clock_24h", out.clock_24h);
        out.do_not_disturb = cfg.bool_or("do_not_disturb", out.do_not_disturb);
        out.night_light = cfg.bool_or("night_light", out.night_light);
        if let Some(edge) = cfg.get("bar_edge").map(str::trim)
            && (edge.eq_ignore_ascii_case("top") || edge.eq_ignore_ascii_case("bottom"))
        {
            out.bar_edge = edge.to_ascii_lowercase();
        }
        if let Some(pinned) = cfg.get("pinned") {
            out.pinned = Some(pinned.trim().to_string());
        }
        out
    }

    /// Loads from `path_str`, falling back to defaults.
    pub fn load_from(path_str: &str) -> AppearanceState {
        match fs::read_to_string(path_str) {
            Ok(text) => Self::parse_str(&text),
            Err(_) => Self::default(),
        }
    }

    /// Scale expressed as integer percentage (`100..=200`).
    pub fn scale_percent(&self) -> u32 {
        round_u32(self.scale.clamp(1.0, 2.0) * 100.0).clamp(100, 200)
    }

    /// Builds a `fe-display` [`Appearance`] message for `Request::SetAppearance`.
    pub fn to_display_appearance(&self) -> Appearance {
        Appearance {
            theme: self.theme.id().to_string(),
            accent: self.accent.id().to_string(),
            scale_percent: self.scale_percent(),
            reduce_motion: self.reduce_motion,
            font_size: self.font_size.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE),
            clock_24h: self.clock_24h,
            wallpaper: self.wallpaper.clone(),
        }
    }

    /// Resolves the active `fe-theme` [`Theme`].
    pub fn to_theme(&self) -> Theme {
        Theme::new(
            self.theme,
            self.accent,
            self.font_size.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE),
        )
    }

    /// Serializes back into `~/.config/appearance.conf`.
    pub fn to_config_string(&self) -> String {
        let pct = self.scale_percent();
        let mut out = String::from(
            "# Ferrite desktop appearance settings
",
        );
        out.push_str(&format!(
            "theme = {}
",
            self.theme.id()
        ));
        out.push_str(&format!(
            "accent = {}
",
            self.accent.id()
        ));
        let safe_wp = if is_valid_wallpaper_value(&self.wallpaper) {
            self.wallpaper.trim()
        } else {
            "core-plane"
        };
        out.push_str(&format!(
            "wallpaper = {safe_wp}
"
        ));
        out.push_str(&format!(
            "scale = {}.{:02}
",
            pct / 100,
            pct % 100
        ));
        out.push_str(&format!(
            "reduce_motion = {}
",
            self.reduce_motion
        ));
        out.push_str(&format!(
            "font_size = {}
",
            self.font_size.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE)
        ));
        out.push_str(&format!(
            "clock_24h = {}
",
            self.clock_24h
        ));
        out.push_str(&format!(
            "do_not_disturb = {}
",
            self.do_not_disturb
        ));
        out.push_str(&format!(
            "night_light = {}
",
            self.night_light
        ));
        let safe_bar = if is_safe_config_value(&self.bar_edge) && !self.bar_edge.trim().is_empty() {
            self.bar_edge.trim()
        } else {
            "bottom"
        };
        out.push_str(&format!(
            "bar_edge = {safe_bar}
"
        ));
        if let Some(pinned) = &self.pinned
            && is_safe_config_value(pinned)
        {
            out.push_str(&format!(
                "pinned = {pinned}
"
            ));
        }
        out
    }

    /// Atomically writes `~/.config/appearance.conf`.
    pub fn save_to(&self, path_str: &str) -> Result<(), String> {
        write_atomic_text(path_str, &self.to_config_string())
    }
}

/// User keyboard and mouse preferences (`~/.config/input.conf`).
#[derive(Clone, Debug, PartialEq)]
pub struct InputPrefs {
    /// Keyboard layout short name (`us`, `uk`, `de`, `fr`, ...).
    pub layout: String,
    /// Initial repeat delay in milliseconds (`150..=1000`).
    pub repeat_delay_ms: u32,
    /// Key repeat rate in characters per second (`5..=60`).
    pub repeat_rate_cps: u32,
    /// Pointer speed multiplier (`0.25..=2.5`).
    pub pointer_speed: f32,
    /// Invert wheel scrolling direction when true.
    pub natural_scroll: bool,
}

impl Default for InputPrefs {
    fn default() -> InputPrefs {
        InputPrefs {
            layout: String::from("us"),
            repeat_delay_ms: 400,
            repeat_rate_cps: 25,
            pointer_speed: 1.0,
            natural_scroll: false,
        }
    }
}

impl InputPrefs {
    /// Parses `~/.config/input.conf`.
    pub fn parse_str(text: &str) -> InputPrefs {
        let cfg = Config::parse(text);
        let mut out = InputPrefs::default();
        if let Some(lay) = cfg.get("layout")
            && let Some(valid) = fe_display::keyboard::Layout::from_name(lay.trim())
        {
            out.layout = valid.name().to_string();
        }
        if let Some(d) = cfg
            .get("repeat_delay_ms")
            .and_then(|v| v.trim().parse::<u32>().ok())
        {
            out.repeat_delay_ms = d.clamp(150, 1000);
        }
        if let Some(r) = cfg
            .get("repeat_rate_cps")
            .and_then(|v| v.trim().parse::<u32>().ok())
        {
            out.repeat_rate_cps = r.clamp(5, 60);
        }
        if let Some(s) = cfg
            .get("pointer_speed")
            .and_then(|v| v.trim().parse::<f32>().ok())
            && s.is_finite()
        {
            out.pointer_speed = s.clamp(MIN_POINTER_SPEED, MAX_POINTER_SPEED);
        }
        out.natural_scroll = cfg.bool_or("natural_scroll", out.natural_scroll);
        out
    }

    /// Loads from `path_str`.
    pub fn load_from(path_str: &str) -> InputPrefs {
        match fs::read_to_string(path_str) {
            Ok(text) => Self::parse_str(&text),
            Err(_) => Self::default(),
        }
    }

    /// Serializes to `key = value` format.
    pub fn to_config_string(&self) -> String {
        let speed_pct = round_u32(
            self.pointer_speed
                .clamp(MIN_POINTER_SPEED, MAX_POINTER_SPEED)
                * 100.0,
        );
        format!(
            "# Ferrite keyboard and mouse preferences
layout = {}
repeat_delay_ms = {}
repeat_rate_cps = {}
pointer_speed = {}.{:02}
natural_scroll = {}
",
            self.layout,
            self.repeat_delay_ms.clamp(150, 1000),
            self.repeat_rate_cps.clamp(5, 60),
            speed_pct / 100,
            speed_pct % 100,
            self.natural_scroll,
        )
    }

    /// Atomically writes `~/.config/input.conf`.
    pub fn save_to(&self, path_str: &str) -> Result<(), String> {
        write_atomic_text(path_str, &self.to_config_string())
    }
}

/// Returns `~/.config/settings.conf` for the active `HOME`.
pub fn default_settings_path() -> Option<String> {
    let home = fe_ulib::env::var("HOME").ok()?;
    if home.is_empty() {
        return None;
    }
    Some(path::join(&path::join(&home, ".config"), "settings.conf"))
}

/// Returns `~/.config/appearance.conf` for the active `HOME`.
pub fn default_appearance_path() -> Option<String> {
    let home = fe_ulib::env::var("HOME").ok()?;
    if home.is_empty() {
        return None;
    }
    Some(path::join(&path::join(&home, ".config"), "appearance.conf"))
}

/// Returns `~/.config/input.conf` for the active `HOME`.
pub fn default_input_path() -> Option<String> {
    let home = fe_ulib::env::var("HOME").ok()?;
    if home.is_empty() {
        return None;
    }
    Some(path::join(&path::join(&home, ".config"), "input.conf"))
}

/// Atomically writes UTF-8 text to `target` via an exclusive random-nonce temp file,
/// `sync_all`, rename, and parent-directory sync.
pub fn write_atomic_text(target: &str, content: &str) -> Result<(), String> {
    if let Some(parent) = path::parent(target)
        && !parent.is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create folder '{parent}': {e}"))?;
    }
    fs::write_atomic(target, content.as_bytes())
        .map_err(|e| format!("Could not write '{target}': {e}"))
}

/// Atomically writes UTF-8 text to `target` with an explicit POSIX file mode (for example `0o644`).
pub fn write_atomic_text_mode(target: &str, content: &str, mode: u32) -> Result<(), String> {
    if let Some(parent) = path::parent(target)
        && !parent.is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create folder '{parent}': {e}"))?;
    }
    fs::write_atomic_mode(target, content.as_bytes(), mode)
        .map_err(|e| format!("Could not write '{target}': {e}"))
}

fn round_u32(v: f32) -> u32 {
    if v <= 0.0 { 0 } else { (v + 0.5) as u32 }
}
