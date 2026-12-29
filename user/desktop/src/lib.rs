//! Ferrite OS desktop shell library.
//!
//! Provides the wallpaper manager, panel bar, application launcher overlay,
//! notification center and toast stack, login greeter, lock screen, first-boot
//! setup assistant, appearance configuration watcher, file-type handler table
//! and live `fe-display` compositor runtime.
#![no_std]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

extern crate alloc;

pub mod apps;
pub mod auth;
pub mod bar;
pub mod config;
pub mod ipc;
pub mod launcher;
pub mod notifications;
pub mod runtime;
pub mod shell;
pub mod wallpaper;

#[cfg(test)]
mod tests;

pub use apps::{AppEntry, AppRegistry, HandlerTable, RecentFile, SettingsPage};
pub use auth::{
    AuthBackend, AuthRateLimiter, AuthResult, AuthScreen, AuthScreenAction, AuthScreenMode,
    CheckpassAuthBackend, DatabaseAuthBackend, FirstBootComplete, FirstBootStep, FirstBootWizard,
    constant_time_bytes_eq, is_valid_hostname, scrub_password_string, user_initials,
};
pub use bar::{BAR_HEIGHT, BarAction, BarPopover, TopBar, format_clock_time};
pub use config::{AppearanceConfig, AppearanceWatcher, BarEdge, SystemConfig};
pub use ipc::{
    CommandLauncher, INIT_CONTROL_SOCKET, LiveSystemProbe, MockLauncher, MockSystemProbe,
    NetworkStatus, PowerAction, ProcessLauncher, SystemMetrics, SystemProbe, SystemSnapshot,
    send_init_power, split_exec_line,
};
pub use launcher::{Launcher, LauncherAction, LauncherItem, LauncherKind, SuperKeyTracker};
pub use notifications::{
    LOW_TTL, MAX_ACTIVE_TOASTS, MAX_BODY_CHARS, MAX_HISTORY, MAX_TITLE_CHARS, NORMAL_TTL,
    NotificationAction, NotificationCenter, NotificationItem, sanitize_body, sanitize_icon,
    sanitize_title,
};
pub use runtime::{
    DESKTOP_APP_ID, DesktopRuntime, RuntimeExit, RuntimeOptions, open_with_handler,
    run_greeter_service, run_lock_service, run_session_service,
};
pub use shell::{DesktopApp, DesktopMode, DesktopOutbound, DesktopShell, ShellConfig};
pub use wallpaper::{
    WallpaperAction, WallpaperManager, WallpaperSource, parse_hex_color, scale_cover,
};
