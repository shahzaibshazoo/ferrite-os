//! Persisted terminal settings (`~/.config/terminal.conf`) and CLI argument parsing.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use fe_term::CursorShape;
use fe_ulib::io::Read;
use fe_ulib::{Errno, fs, path};
use fe_util::config::Config;

use crate::palette::ColorScheme;

/// Maximum configuration file size read from disk (64 KiB).
pub const MAX_CONFIG_BYTES: usize = 64 * 1024;
/// Minimum allowed logical font size in points.
pub const MIN_FONT_SIZE: f32 = 8.0;
/// Maximum allowed logical font size in points.
pub const MAX_FONT_SIZE: f32 = 32.0;
/// Default logical font size in points.
pub const DEFAULT_FONT_SIZE: f32 = 13.0;
/// Minimum persisted window width in logical pixels.
pub const MIN_WINDOW_WIDTH: f32 = 420.0;
/// Minimum persisted window height in logical pixels.
pub const MIN_WINDOW_HEIGHT: f32 = 260.0;
/// Default window width in logical pixels.
pub const DEFAULT_WINDOW_WIDTH: f32 = 880.0;
/// Default window height in logical pixels.
pub const DEFAULT_WINDOW_HEIGHT: f32 = 560.0;
/// Maximum scrollback lines accepted from config.
pub const MAX_SCROLLBACK_LINES: usize = 100_000;
/// Default scrollback lines.
pub const DEFAULT_SCROLLBACK_LINES: usize = 10_000;

/// User-configurable terminal preferences persisted in `~/.config/terminal.conf`.
#[derive(Clone, Debug, PartialEq)]
pub struct TerminalConfig {
    /// Logical window width remembered across runs.
    pub window_width: f32,
    /// Logical window height remembered across runs.
    pub window_height: f32,
    /// Logical monospace font size in points.
    pub font_size: f32,
    /// Active terminal color scheme.
    pub scheme: ColorScheme,
    /// Default cursor shape until overridden by DECSCUSR.
    pub cursor_shape: CursorShape,
    /// Whether the cursor blinks when focused.
    pub cursor_blink: bool,
    /// Maximum lines retained in scrollback history.
    pub scrollback_lines: usize,
    /// Map bold ANSI colors 0..7 to bright colors 8..15.
    pub bold_is_bright: bool,
    /// Jump to bottom when typing while scrolled back.
    pub scroll_on_key: bool,
    /// Ask for confirmation before closing a tab or window with a running program.
    pub confirm_close: bool,
    /// Allow programs to write to the clipboard via OSC 52.
    pub allow_clipboard_write: bool,
}

impl Default for TerminalConfig {
    fn default() -> TerminalConfig {
        TerminalConfig {
            window_width: DEFAULT_WINDOW_WIDTH,
            window_height: DEFAULT_WINDOW_HEIGHT,
            font_size: DEFAULT_FONT_SIZE,
            scheme: ColorScheme::Theme,
            cursor_shape: CursorShape::Block,
            cursor_blink: true,
            scrollback_lines: DEFAULT_SCROLLBACK_LINES,
            bold_is_bright: true,
            scroll_on_key: true,
            confirm_close: true,
            allow_clipboard_write: false,
        }
    }
}

impl TerminalConfig {
    /// Clamps numeric fields to safe bounds.
    pub fn sanitize(&mut self) {
        if !self.window_width.is_finite() {
            self.window_width = DEFAULT_WINDOW_WIDTH;
        }
        if !self.window_height.is_finite() {
            self.window_height = DEFAULT_WINDOW_HEIGHT;
        }
        self.window_width = self.window_width.clamp(MIN_WINDOW_WIDTH, 3840.0);
        self.window_height = self.window_height.clamp(MIN_WINDOW_HEIGHT, 2160.0);
        if !self.font_size.is_finite() {
            self.font_size = DEFAULT_FONT_SIZE;
        }
        self.font_size = self.font_size.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
        self.scrollback_lines = self.scrollback_lines.clamp(100, MAX_SCROLLBACK_LINES);
    }

    /// Parses settings from a `terminal.conf` string, falling back to defaults for unknown/invalid keys.
    pub fn parse(text: &str) -> TerminalConfig {
        let cfg = Config::parse(text);
        let mut out = TerminalConfig::default();

        if let Some(v) = cfg.get("window_width").and_then(parse_f32_clean) {
            out.window_width = v;
        }
        if let Some(v) = cfg.get("window_height").and_then(parse_f32_clean) {
            out.window_height = v;
        }
        if let Some(v) = cfg.get("font_size").and_then(parse_f32_clean) {
            out.font_size = v;
        }
        if let Some(s) = cfg.get("color_scheme").and_then(ColorScheme::from_id) {
            out.scheme = s;
        }
        if let Some(s) = cfg.get("cursor_shape") {
            out.cursor_shape = match s.trim() {
                "underline" | "Underline" => CursorShape::Underline,
                "bar" | "Bar" | "beam" => CursorShape::Bar,
                _ => CursorShape::Block,
            };
        }
        if let Some(b) = cfg.get("cursor_blink").and_then(parse_bool) {
            out.cursor_blink = b;
        }
        if let Some(n) = cfg
            .get("scrollback_lines")
            .and_then(|v| v.trim().parse::<usize>().ok())
        {
            out.scrollback_lines = n;
        }
        if let Some(b) = cfg.get("bold_is_bright").and_then(parse_bool) {
            out.bold_is_bright = b;
        }
        if let Some(b) = cfg.get("scroll_on_key").and_then(parse_bool) {
            out.scroll_on_key = b;
        }
        if let Some(b) = cfg.get("confirm_close").and_then(parse_bool) {
            out.confirm_close = b;
        }
        if let Some(b) = cfg.get("allow_clipboard_write").and_then(parse_bool) {
            out.allow_clipboard_write = b;
        }
        out.sanitize();
        out
    }

    /// Serializes settings into deterministic `key = value` lines.
    pub fn to_config_string(&self) -> String {
        let mut copy = self.clone();
        copy.sanitize();
        let shape = match copy.cursor_shape {
            CursorShape::Block => "block",
            CursorShape::Underline => "underline",
            CursorShape::Bar => "bar",
        };
        format!(
            "# Ferrite terminal settings\n\
             window_width = {}\n\
             window_height = {}\n\
             font_size = {}\n\
             color_scheme = {}\n\
             cursor_shape = {}\n\
             cursor_blink = {}\n\
             scrollback_lines = {}\n\
             bold_is_bright = {}\n\
             scroll_on_key = {}\n\
             confirm_close = {}\n\
             allow_clipboard_write = {}\n",
            round_i32(copy.window_width),
            round_i32(copy.window_height),
            format_font_pt(copy.font_size),
            copy.scheme.id(),
            shape,
            copy.cursor_blink,
            copy.scrollback_lines,
            copy.bold_is_bright,
            copy.scroll_on_key,
            copy.confirm_close,
            copy.allow_clipboard_write,
        )
    }

    /// Default path under the user's home directory (`~/.config/terminal.conf`).
    pub fn default_path() -> Option<String> {
        let home = fe_ulib::env::home_dir()?;
        if home.ends_with('/') {
            Some(format!("{home}.config/terminal.conf"))
        } else {
            Some(format!("{home}/.config/terminal.conf"))
        }
    }

    /// Reads settings from `file_path`, returning defaults when the file is absent or unreadable.
    pub fn load_file(file_path: &str) -> TerminalConfig {
        match read_bounded_text(file_path, MAX_CONFIG_BYTES) {
            Ok(text) => TerminalConfig::parse(&text),
            Err(_) => TerminalConfig::default(),
        }
    }

    /// Atomically saves settings to `file_path`, preserving unrelated keys if present.
    pub fn save_file(&self, file_path: &str) -> fe_ulib::Result<()> {
        if let Some(parent) = path::parent(file_path)
            && !parent.is_empty()
            && parent != "/"
        {
            fs::create_dir_all(parent)?;
        }
        let mut copy = self.clone();
        copy.sanitize();
        let mut cfg = match read_bounded_text(file_path, MAX_CONFIG_BYTES) {
            Ok(existing) => Config::parse(&existing),
            Err(Errno::ENOENT) => Config::parse("# Ferrite terminal settings\n"),
            Err(err) => return Err(err),
        };
        let shape = match copy.cursor_shape {
            CursorShape::Block => "block",
            CursorShape::Underline => "underline",
            CursorShape::Bar => "bar",
        };
        let pairs: [(&str, String); 11] = [
            ("window_width", format!("{}", round_i32(copy.window_width))),
            (
                "window_height",
                format!("{}", round_i32(copy.window_height)),
            ),
            ("font_size", format_font_pt(copy.font_size)),
            ("color_scheme", copy.scheme.id().to_string()),
            ("cursor_shape", shape.to_string()),
            ("cursor_blink", format!("{}", copy.cursor_blink)),
            ("scrollback_lines", format!("{}", copy.scrollback_lines)),
            ("bold_is_bright", format!("{}", copy.bold_is_bright)),
            ("scroll_on_key", format!("{}", copy.scroll_on_key)),
            ("confirm_close", format!("{}", copy.confirm_close)),
            (
                "allow_clipboard_write",
                format!("{}", copy.allow_clipboard_write),
            ),
        ];
        for (k, v) in pairs {
            cfg.set(k, &v).map_err(|_| Errno::EINVAL)?;
        }
        let mut out = cfg.to_string();
        if !out.ends_with('\n') {
            out.push('\n');
        }
        fs::write_atomic(file_path, out.as_bytes())
    }
}

/// Parsed command-line launch arguments for `terminal`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LaunchArgs {
    /// Command and arguments specified via `-e COMMAND [ARGS...]` or `--`.
    pub command: Option<Vec<String>>,
    /// Optional starting working directory (`--working-directory` / `-d`).
    pub working_directory: Option<String>,
    /// Optional initial window/tab title (`--title` / `-t`).
    pub title: Option<String>,
    /// Optional override for color scheme (`--scheme`).
    pub scheme: Option<ColorScheme>,
    /// Optional override for logical font size (`--font-size`).
    pub font_size: Option<f32>,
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
                "-e" | "-x" | "--command" => {
                    let rest: Vec<String> = args[i + 1..]
                        .iter()
                        .map(|s| s.as_ref().to_string())
                        .collect();
                    if rest.is_empty() {
                        return Err(format!("Missing command after {arg}."));
                    }
                    out.command = Some(rest);
                    break;
                }
                "--" => {
                    let rest: Vec<String> = args[i + 1..]
                        .iter()
                        .map(|s| s.as_ref().to_string())
                        .collect();
                    if !rest.is_empty() {
                        out.command = Some(rest);
                    }
                    break;
                }
                "-d" | "--working-directory" => {
                    i += 1;
                    let dir = args
                        .get(i)
                        .ok_or_else(|| format!("Missing directory path after {arg}."))?
                        .as_ref();
                    if dir.is_empty() || dir.bytes().any(|b| b < 0x20 || b == 0x7f) {
                        return Err("Working directory path contains invalid characters.".into());
                    }
                    out.working_directory = Some(dir.to_string());
                }
                "-t" | "--title" => {
                    i += 1;
                    let title = args
                        .get(i)
                        .ok_or_else(|| format!("Missing title after {arg}."))?
                        .as_ref();
                    out.title = Some(sanitize_title(title));
                }
                "--scheme" => {
                    i += 1;
                    let name = args
                        .get(i)
                        .ok_or_else(|| "Missing scheme name after --scheme.".to_string())?
                        .as_ref();
                    let scheme = ColorScheme::from_id(name)
                        .ok_or_else(|| format!("Unknown color scheme '{name}'."))?;
                    out.scheme = Some(scheme);
                }
                "--font-size" => {
                    i += 1;
                    let raw = args
                        .get(i)
                        .ok_or_else(|| "Missing size after --font-size.".to_string())?
                        .as_ref();
                    let sz = parse_f32_clean(raw)
                        .ok_or_else(|| format!("Invalid font size '{raw}'."))?;
                    out.font_size = Some(sz.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE));
                }
                other if other.starts_with('-') => {
                    return Err(format!("Unknown option '{other}'. Use --help for usage."));
                }
                other => {
                    // Positional command fallback.
                    let rest: Vec<String> =
                        args[i..].iter().map(|s| s.as_ref().to_string()).collect();
                    let _ = other;
                    out.command = Some(rest);
                    break;
                }
            }
            i += 1;
        }
        Ok(out)
    }

    /// Short plain-text usage summary for `--help`.
    pub fn usage() -> &'static str {
        "Usage: terminal [OPTIONS] [-e COMMAND [ARGS...]]\n\
         \n\
         Options:\n\
           -e, --command CMD [ARGS...]   Run COMMAND instead of the login shell\n\
           -d, --working-directory DIR   Start in DIR\n\
           -t, --title TITLE             Set initial window title\n\
           --scheme NAME                 Select color scheme (theme, ferrite-dark,\n\
                                         ferrite-light, solarized-dark, solarized-light,\n\
                                         nord, high-contrast)\n\
           --font-size PT                Initial font size in points (8 to 32)\n\
           -h, --help                    Show this help text\n"
    }
}

/// Strips ASCII control bytes and bounds window/tab titles to 120 characters.
pub fn sanitize_title(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if out.chars().count() >= 120 {
            break;
        }
        if ch == '\t' {
            out.push(' ');
        } else if !ch.is_control() {
            out.push(ch);
        }
    }
    out
}

/// Streams a UTF-8 text file up to `max_bytes`, failing with `EFBIG` if larger.
pub fn read_bounded_text(file_path: &str, max_bytes: usize) -> fe_ulib::Result<String> {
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
    String::from_utf8(out).map_err(|_| Errno::EINVAL)
}

fn parse_bool(s: &str) -> Option<bool> {
    match s.trim() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn parse_f32_clean(s: &str) -> Option<f32> {
    let v = s.trim().parse::<f32>().ok()?;
    v.is_finite().then_some(v)
}

fn format_font_pt(v: f32) -> String {
    let tenths = round_i32(v * 10.0);
    let whole = tenths / 10;
    let frac = (tenths % 10).abs();
    if frac == 0 {
        format!("{whole}")
    } else {
        format!("{whole}.{frac}")
    }
}

/// Rounds a finite `f32` to the nearest `i32` without requiring `std`.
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
