//! Configuration, command-line parsing and resource quotas for the compositor.

use fe_display::keyboard::Layout;
use fe_display::{Appearance, MAX_SIDE, Size, socket_name};
use fe_theme::{Accent, ThemeId};
use fe_ulib::prelude::*;
use fe_ulib::{env, fs, process};
use fe_util::args::Command;
use fe_util::config::Config as KvConfig;

/// Default screen width when headless or no framebuffer is present.
pub const DEFAULT_WIDTH: u32 = 1280;
/// Default screen height when headless or no framebuffer is present.
pub const DEFAULT_HEIGHT: u32 = 720;
/// Maximum frame rate in frames per second.
pub const MAX_FPS: u32 = 60;
/// Minimum interval between composed frames (~16.67 ms).
pub const FRAME_INTERVAL: Duration = Duration::from_nanos(1_000_000_000 / MAX_FPS as u64);
/// Maximum concurrent client connections accepted.
pub const DEFAULT_MAX_CLIENTS: usize = 64;
/// Maximum open windows allowed per client connection.
pub const DEFAULT_MAX_WINDOWS_PER_CLIENT: usize = 32;
/// Maximum open windows across all clients.
pub const DEFAULT_MAX_TOTAL_WINDOWS: usize = fe_display::MAX_WINDOWS;
/// Maximum total shared-memory buffer bytes mapped across all clients.
pub const DEFAULT_MAX_TOTAL_BUFFER_BYTES: usize = 256 * 1024 * 1024;
/// Maximum shared-memory buffer bytes mapped for one client.
pub const DEFAULT_MAX_CLIENT_BUFFER_BYTES: usize = 64 * 1024 * 1024;
/// Time before an unanswered close request marks a window as unresponsive.
pub const DEFAULT_CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum concurrent active notifications tracked by the compositor.
pub const DEFAULT_MAX_NOTIFICATIONS: usize = 64;
/// Maximum concurrent active notifications owned by one client.
pub const DEFAULT_MAX_NOTIFICATIONS_PER_CLIENT: usize = 8;
/// Maximum concurrent connections allowed for one unprivileged user id.
pub const DEFAULT_MAX_CLIENTS_PER_UID: usize = 16;
/// Maximum queued outgoing events retained per client inside compositor state.
pub const DEFAULT_MAX_OUTBOX_EVENTS: usize = 1024;

/// Resource limits that protect the compositor against hostile or runaway clients.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Maximum simultaneous client connections.
    pub max_clients: usize,
    /// Maximum simultaneous windows owned by one client.
    pub max_windows_per_client: usize,
    /// Maximum simultaneous windows across all clients.
    pub max_total_windows: usize,
    /// Maximum total buffer bytes mapped across all clients.
    pub max_total_buffer_bytes: usize,
    /// Maximum buffer bytes mapped for a single client.
    pub max_client_buffer_bytes: usize,
    /// Wait before an ignored close request marks the window unresponsive.
    pub close_timeout: Duration,
    /// Maximum active notifications stored at once.
    pub max_notifications: usize,
    /// Maximum active notifications owned by a single client.
    pub max_notifications_per_client: usize,
    /// Maximum simultaneous connections for one unprivileged user id.
    pub max_clients_per_uid: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_clients: DEFAULT_MAX_CLIENTS,
            max_windows_per_client: DEFAULT_MAX_WINDOWS_PER_CLIENT,
            max_total_windows: DEFAULT_MAX_TOTAL_WINDOWS,
            max_total_buffer_bytes: DEFAULT_MAX_TOTAL_BUFFER_BYTES,
            max_client_buffer_bytes: DEFAULT_MAX_CLIENT_BUFFER_BYTES,
            close_timeout: DEFAULT_CLOSE_TIMEOUT,
            max_notifications: DEFAULT_MAX_NOTIFICATIONS,
            max_notifications_per_client: DEFAULT_MAX_NOTIFICATIONS_PER_CLIENT,
            max_clients_per_uid: DEFAULT_MAX_CLIENTS_PER_UID,
        }
    }
}

/// Startup options for the display server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompositorConfig {
    /// Requested screen dimensions in pixels.
    pub screen: Size,
    /// Force memory-buffer output instead of opening the hardware framebuffer.
    pub headless: bool,
    /// User id of the graphical session owner for privileged protocol requests.
    pub session_uid: u32,
    /// Log per-frame composition and flush timings to standard error.
    pub stats: bool,
    /// Name of the local socket to listen on.
    pub socket: String,
    /// Initial appearance settings.
    pub appearance: Appearance,
    /// Initial keyboard layout.
    pub keyboard: Layout,
    /// Optional directory where Print-key screenshots are written.
    pub screenshot_dir: Option<String>,
    /// Resource limits and timeouts.
    pub limits: Limits,
}

impl Default for CompositorConfig {
    fn default() -> Self {
        Self {
            screen: Size::new(DEFAULT_WIDTH, DEFAULT_HEIGHT),
            headless: false,
            session_uid: process::getuid(),
            stats: false,
            socket: socket_name(),
            appearance: default_appearance(),
            keyboard: Layout::Us,
            screenshot_dir: None,
            limits: Limits::default(),
        }
    }
}

/// Default appearance matching Ferrite Core Light at 100 percent scale.
pub fn default_appearance() -> Appearance {
    Appearance {
        theme: ThemeId::CoreLight.id().to_owned(),
        accent: Accent::Enamel.id().to_owned(),
        scale_percent: 100,
        reduce_motion: false,
        wallpaper: "core-plane".to_owned(),
        font_size: fe_theme::DEFAULT_FONT_SIZE,
        clock_24h: true,
    }
}

/// Parses `WIDTHxHEIGHT` (case-insensitive `x`) into a validated [`Size`].
pub fn parse_size(text: &str) -> Result<Size, String> {
    let trimmed = text.trim();
    let (w_str, h_str) = trimmed
        .split_once('x')
        .or_else(|| trimmed.split_once('X'))
        .ok_or_else(|| format!("expected WIDTHxHEIGHT, got '{trimmed}'"))?;
    let width: u32 = w_str
        .parse()
        .map_err(|_| format!("invalid width '{w_str}'"))?;
    let height: u32 = h_str
        .parse()
        .map_err(|_| format!("invalid height '{h_str}'"))?;
    if !(64..=MAX_SIDE).contains(&width) || !(64..=MAX_SIDE).contains(&height) {
        return Err(format!(
            "size {width}x{height} out of range 64..={MAX_SIDE}"
        ));
    }
    Ok(Size::new(width, height))
}

/// Loads appearance defaults from `~/.config/appearance.conf` if readable.
pub fn load_appearance_from_disk() -> Appearance {
    let mut appearance = default_appearance();
    let Some(home) = env::home_dir() else {
        return appearance;
    };
    let path = format!("{home}/.config/appearance.conf");
    let Ok(text) = fs::read_to_string(&path) else {
        return appearance;
    };
    apply_appearance_config(&mut appearance, &text);
    appearance
}

/// Applies key-value lines in `appearance.conf` format to an [`Appearance`].
pub fn apply_appearance_config(appearance: &mut Appearance, text: &str) {
    let cfg = KvConfig::parse(text);
    if let Some(theme) = cfg.get("theme")
        && let Some(id) = ThemeId::from_name(theme)
    {
        appearance.theme = id.id().to_owned();
    }
    if let Some(accent) = cfg.get("accent")
        && let Some(id) = Accent::from_name(accent)
    {
        appearance.accent = id.id().to_owned();
    }
    if let Some(wallpaper) = cfg.get("wallpaper")
        && !wallpaper.is_empty()
        && wallpaper.len() <= fe_display::MAX_PATH
    {
        appearance.wallpaper = wallpaper.to_owned();
    }
    if let Some(scale) = cfg.get_float("scale") {
        let pct = crate::math::round_i32((scale as f32) * 100.0);
        if (100..=200).contains(&pct) {
            appearance.scale_percent = pct as u32;
        }
    } else if let Some(pct) = cfg.get_int("scale_percent")
        && (100..=200).contains(&pct)
    {
        appearance.scale_percent = pct as u32;
    }
    if let Some(reduce) = cfg.get_bool("reduce_motion") {
        appearance.reduce_motion = reduce;
    }
    if let Some(fs) = cfg.get_int("font_size")
        && (0..=96).contains(&fs)
    {
        appearance.font_size = fs as u32;
    }
    if let Some(clock_24h) = cfg.get_bool("clock_24h") {
        appearance.clock_24h = clock_24h;
    }
}

/// Loads keyboard layout from `/etc/ferrite.conf` if readable.
pub fn load_keyboard_from_disk() -> Layout {
    let Ok(text) = fs::read_to_string("/etc/ferrite.conf") else {
        return Layout::Us;
    };
    let cfg = KvConfig::parse(&text);
    cfg.get("keyboard")
        .and_then(Layout::from_name)
        .unwrap_or(Layout::Us)
}

/// Outcome of parsing compositor CLI arguments.
#[derive(Debug)]
#[allow(clippy::large_enum_variant)]
pub enum CliOutcome {
    /// Proceed with this configuration.
    Run(CompositorConfig),
    /// Print message and exit with the given status (0 for `--help`/`--version`, 2 for usage error).
    Exit {
        /// Process exit code.
        code: i32,
        /// Message to print to stdout (code 0) or stderr (non-zero).
        message: String,
    },
}

/// Builds the CLI command specification for `compositor`.
pub fn cli_command() -> Command {
    Command::new("compositor")
        .about("Ferrite OS display server")
        .version(env!("CARGO_PKG_VERSION"))
        .option(
            None,
            "headless",
            "WIDTHxHEIGHT",
            "Run without hardware display using a memory buffer of this size",
        )
        .option(
            None,
            "session-uid",
            "UID",
            "User id permitted to issue privileged compositor requests",
        )
        .flag(None, "stats", "Log frame composition timings to stderr")
        .option(None, "socket", "NAME", "Override the local socket name")
        .option(None, "theme", "NAME", "Initial theme name")
        .option(None, "keyboard", "LAYOUT", "Initial keyboard layout name")
        .option(
            None,
            "screenshot-dir",
            "DIR",
            "Directory for screenshots saved with the Print key",
        )
}

/// Parses command-line arguments (excluding argv[0]) into [`CompositorConfig`].
pub fn parse_args<S: AsRef<str>>(args: &[S]) -> CliOutcome {
    let cmd = cli_command();
    let matches = match cmd.parse(args) {
        Ok(m) => m,
        Err(e) => {
            return CliOutcome::Exit {
                code: e.exit_code(),
                message: e.to_string(),
            };
        }
    };

    let mut cfg = CompositorConfig {
        appearance: load_appearance_from_disk(),
        keyboard: load_keyboard_from_disk(),
        ..CompositorConfig::default()
    };

    if let Some(spec) = matches.value("headless") {
        match parse_size(spec) {
            Ok(size) => {
                cfg.headless = true;
                cfg.screen = size;
            }
            Err(reason) => {
                return CliOutcome::Exit {
                    code: 2,
                    message: format!("compositor: --headless: {reason}"),
                };
            }
        }
    }

    if let Some(uid_str) = matches.value("session-uid") {
        match uid_str.parse::<u32>() {
            Ok(uid) => cfg.session_uid = uid,
            Err(_) => {
                return CliOutcome::Exit {
                    code: 2,
                    message: format!("compositor: --session-uid: invalid uid '{uid_str}'"),
                };
            }
        }
    }

    cfg.stats = matches.flag("stats");

    if let Some(sock) = matches.value("socket") {
        if sock.is_empty() {
            return CliOutcome::Exit {
                code: 2,
                message: "compositor: --socket: name cannot be empty".to_owned(),
            };
        }
        cfg.socket = sock.to_owned();
    }

    if let Some(theme) = matches.value("theme") {
        match ThemeId::from_name(theme) {
            Some(id) => cfg.appearance.theme = id.id().to_owned(),
            None => {
                return CliOutcome::Exit {
                    code: 2,
                    message: format!("compositor: --theme: unknown theme '{theme}'"),
                };
            }
        }
    }

    if let Some(kb) = matches.value("keyboard") {
        match Layout::from_name(kb) {
            Some(layout) => cfg.keyboard = layout,
            None => {
                return CliOutcome::Exit {
                    code: 2,
                    message: format!("compositor: --keyboard: unknown layout '{kb}'"),
                };
            }
        }
    }

    if let Some(dir) = matches.value("screenshot-dir") {
        cfg.screenshot_dir = Some(dir.to_owned());
    }

    CliOutcome::Run(cfg)
}
