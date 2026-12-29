//! Unified desktop shell state machine and `fe-ui` `App` integration.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::time::Duration;

use fe_display::{Appearance, Notification, WindowHandle, WindowInfo};
use fe_gfx::{Color, RectF};
use fe_theme::ThemeId;
use fe_ui::{App, Ui, UiEvent};
use fe_ulib::abi::input::KEY_L;
use fe_users::User;
use fe_util::tz::TimeZone;

use crate::apps::{AppRegistry, HandlerTable};
use crate::auth::{AuthBackend, AuthScreen, AuthScreenAction, AuthScreenMode, FirstBootWizard};
use crate::bar::{BarAction, TopBar};
use crate::config::{AppearanceConfig, AppearanceWatcher, SystemConfig};
use crate::ipc::{
    CommandLauncher, INIT_CONTROL_SOCKET, PowerAction, SystemProbe, SystemSnapshot, send_init_power,
};
use crate::launcher::{Launcher, LauncherAction, SuperKeyTracker};
use crate::notifications::{NotificationAction, NotificationCenter};
use crate::wallpaper::{WallpaperAction, WallpaperManager};

/// Active top-level lifecycle mode of the desktop shell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesktopMode {
    /// Interactive user desktop session (wallpaper, bar, launcher, notifications).
    Session,
    /// Locked session covering and hiding all session state until unlocked.
    Locked,
    /// Boot login greeter selecting a user account.
    Greeter,
    /// First-boot setup assistant shown when no regular user account exists.
    FirstBoot,
}

/// Outbound protocol and OS actions produced by [`DesktopShell`] during frame updates.
#[derive(Clone, Debug, PartialEq)]
pub enum DesktopOutbound {
    /// Focus/restore a window via `Request::ActivateWindow`.
    ActivateWindow(WindowHandle),
    /// Minimise a window via `Request::MinimiseWindow`.
    MinimiseWindow(WindowHandle),
    /// Ask a window to close via `Request::CloseWindow`.
    CloseWindow(WindowHandle),
    /// Notify the compositor that a notification was closed.
    CloseNotification(u32),
    /// Broadcast updated appearance to the compositor (`Request::SetAppearance`).
    SetAppearance(Appearance),
    /// Inform the compositor of lock state (`Request::SetLocked`).
    SetLocked(bool),
    /// Switch system keyboard layout (`Request::SetKeyboardLayout`).
    SetKeyboardLayout(String),
    /// Start a user graphical session from the greeter.
    StartSession(User),
    /// End the active graphical session (`Logout`).
    EndSession,
    /// Request power transition (`Reboot` or `PowerOff`) from `init`.
    InitPower(PowerAction),
    /// Record that an application command was launched.
    Launched {
        /// Command line executed.
        exec: String,
    },
}

/// Configuration for building a [`DesktopShell`].
pub struct ShellConfig {
    /// Initial lifecycle mode.
    pub mode: DesktopMode,
    /// Root filesystem prefix (`"/"` on live system, temp dir in tests).
    pub root_dir: String,
    /// Active user home directory (`None` for greeter/first-boot).
    pub home_dir: Option<String>,
    /// Active session user account (for `Session` and `Locked` modes).
    pub active_user: Option<User>,
    /// Optional QOI wallpaper cache directory (defaults to `<home>/.cache`).
    pub cache_dir: Option<String>,
    /// Control socket name for `init` power commands (`"init"` by default).
    pub init_socket: String,
    /// Whether `DesktopShell` directly executes `send_init_power` when `PowerAction` fires.
    pub execute_init_power: bool,
}

impl Default for ShellConfig {
    fn default() -> ShellConfig {
        ShellConfig {
            mode: DesktopMode::Session,
            root_dir: String::from("/"),
            home_dir: None,
            active_user: None,
            cache_dir: None,
            init_socket: String::from(INIT_CONTROL_SOCKET),
            execute_init_power: false,
        }
    }
}

/// Complete desktop shell coordinating wallpaper, bar, launcher, notifications,
/// authentication/lock screen, first-boot setup and appearance synchronization.
pub struct DesktopShell {
    mode: DesktopMode,
    root_dir: String,
    active_user: Option<User>,
    init_socket: String,
    execute_init_power: bool,
    watcher: AppearanceWatcher,
    timezone: TimeZone,
    registry: AppRegistry,
    handlers: HandlerTable,
    wallpaper: WallpaperManager,
    bar: TopBar,
    launcher: Launcher,
    super_tracker: SuperKeyTracker,
    notifications: NotificationCenter,
    auth_screen: AuthScreen,
    first_boot: FirstBootWizard,
    backend: Box<dyn AuthBackend>,
    probe: Box<dyn SystemProbe>,
    cmd_launcher: Box<dyn CommandLauncher>,
    snapshot: SystemSnapshot,
    last_probe_elapsed: Option<Duration>,
    last_watch_elapsed: Option<Duration>,
    outbound: Vec<DesktopOutbound>,
    last_error: Option<String>,
}

impl DesktopShell {
    /// Constructs a new [`DesktopShell`] wired to the provided backends.
    pub fn new(
        config: ShellConfig,
        backend: Box<dyn AuthBackend>,
        mut probe: Box<dyn SystemProbe>,
        cmd_launcher: Box<dyn CommandLauncher>,
    ) -> DesktopShell {
        let sys_conf = SystemConfig::load_from_root(&config.root_dir);
        let timezone = TimeZone::find(&sys_conf.timezone).unwrap_or_else(TimeZone::utc);

        let watcher = match &config.home_dir {
            Some(home) => AppearanceWatcher::for_home(home),
            None => {
                let mut w = AppearanceWatcher::new(crate::config::join_under_root(
                    &config.root_dir,
                    "/etc/appearance.conf",
                ));
                if let Some(tid) = ThemeId::from_name(&sys_conf.theme) {
                    let mut cfg = w.config().clone();
                    cfg.theme = tid;
                    let _ = w.apply_external(&cfg.to_display_appearance());
                }
                w
            }
        };

        let cache_dir = config.cache_dir.clone().or_else(|| {
            config
                .home_dir
                .as_ref()
                .map(|h| fe_ulib::path::join(h, ".cache"))
        });
        let appearance = watcher.config().clone();
        let registry = AppRegistry::load(&config.root_dir, config.home_dir.as_deref());
        let handlers = HandlerTable::load(&config.root_dir, config.home_dir.as_deref());
        let wallpaper = WallpaperManager::new(&appearance.wallpaper, cache_dir);
        let bar = TopBar::new(appearance.bar_edge, appearance.pinned_apps.clone());
        let mut notifications = NotificationCenter::new();
        notifications.set_do_not_disturb(appearance.do_not_disturb);

        let users = backend.list_users();
        let mode = match config.mode {
            DesktopMode::Greeter if users.is_empty() => DesktopMode::FirstBoot,
            other => other,
        };

        let auth_users = match mode {
            DesktopMode::Locked => config
                .active_user
                .clone()
                .map(|u| alloc::vec![u])
                .unwrap_or(users),
            _ => users,
        };
        let auth_mode = match mode {
            DesktopMode::Locked => AuthScreenMode::LockScreen,
            _ => AuthScreenMode::Greeter,
        };
        let auth_screen = AuthScreen::new(auth_mode, auth_users);
        let snapshot = probe.sample();

        DesktopShell {
            mode,
            root_dir: config.root_dir,
            active_user: config.active_user,
            init_socket: config.init_socket,
            execute_init_power: config.execute_init_power,
            watcher,
            timezone,
            registry,
            handlers,
            wallpaper,
            bar,
            launcher: Launcher::new(),
            super_tracker: SuperKeyTracker::new(),
            notifications,
            auth_screen,
            first_boot: FirstBootWizard::new(),
            backend,
            probe,
            cmd_launcher,
            snapshot,
            last_probe_elapsed: None,
            last_watch_elapsed: None,
            outbound: Vec::new(),
            last_error: None,
        }
    }

    /// Current desktop lifecycle mode.
    pub fn mode(&self) -> DesktopMode {
        self.mode
    }

    /// Active appearance configuration.
    pub fn appearance(&self) -> &AppearanceConfig {
        self.watcher.config()
    }

    /// Active appearance watcher.
    pub fn watcher(&self) -> &AppearanceWatcher {
        &self.watcher
    }

    /// Mutable access to the wallpaper manager.
    pub fn wallpaper(&self) -> &WallpaperManager {
        &self.wallpaper
    }

    /// Mutable access to the wallpaper manager.
    pub fn wallpaper_mut(&mut self) -> &mut WallpaperManager {
        &mut self.wallpaper
    }

    /// Immutable access to the panel bar.
    pub fn bar(&self) -> &TopBar {
        &self.bar
    }

    /// Mutable access to the panel bar.
    pub fn bar_mut(&mut self) -> &mut TopBar {
        &mut self.bar
    }

    /// Immutable access to the application launcher.
    pub fn launcher(&self) -> &Launcher {
        &self.launcher
    }

    /// Mutable access to the application launcher.
    pub fn launcher_mut(&mut self) -> &mut Launcher {
        &mut self.launcher
    }

    /// Immutable access to the notification center.
    pub fn notifications(&self) -> &NotificationCenter {
        &self.notifications
    }

    /// Mutable access to the notification center.
    pub fn notifications_mut(&mut self) -> &mut NotificationCenter {
        &mut self.notifications
    }

    /// Immutable access to the greeter/lock authentication screen.
    pub fn auth_screen(&self) -> &AuthScreen {
        &self.auth_screen
    }

    /// Mutable access to the greeter/lock authentication screen.
    pub fn auth_screen_mut(&mut self) -> &mut AuthScreen {
        &mut self.auth_screen
    }

    /// Immutable access to the first-boot setup wizard.
    pub fn first_boot(&self) -> &FirstBootWizard {
        &self.first_boot
    }

    /// Mutable access to the first-boot setup wizard.
    pub fn first_boot_mut(&mut self) -> &mut FirstBootWizard {
        &mut self.first_boot
    }

    /// Installed application registry.
    pub fn registry(&self) -> &AppRegistry {
        &self.registry
    }

    /// Mutable access to the application registry.
    pub fn registry_mut(&mut self) -> &mut AppRegistry {
        &mut self.registry
    }

    /// File-type handler table.
    pub fn handlers(&self) -> &HandlerTable {
        &self.handlers
    }

    /// Most recent system telemetry snapshot.
    pub fn snapshot(&self) -> &SystemSnapshot {
        &self.snapshot
    }

    /// Last non-fatal error message (for status display or diagnostics).
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Drains all queued outbound compositor / OS actions.
    pub fn drain_outbound(&mut self) -> Vec<DesktopOutbound> {
        core::mem::take(&mut self.outbound)
    }

    /// Peeks at queued outbound actions without draining.
    pub fn pending_outbound(&self) -> &[DesktopOutbound] {
        &self.outbound
    }

    /// Locks the active session, hiding all session panels/toasts/launcher and notifying the compositor.
    pub fn lock(&mut self) {
        if self.mode != DesktopMode::Session {
            return;
        }
        self.launcher.close();
        self.bar.close_all_popups();
        self.notifications.set_panel_open(false);
        self.super_tracker.reset();
        let user = self
            .active_user
            .clone()
            .or_else(|| self.backend.list_users().into_iter().next())
            .unwrap_or_else(fallback_user);
        self.auth_screen.reset_for_lock(user);
        self.mode = DesktopMode::Locked;
        self.outbound.push(DesktopOutbound::SetLocked(true));
    }

    /// Handles a compositor `WindowList` update.
    pub fn on_window_list(&mut self, windows: Vec<WindowInfo>) {
        self.bar.set_windows(windows);
    }

    /// Handles a compositor `WindowChanged` update.
    pub fn on_window_changed(&mut self, info: WindowInfo) {
        self.bar.upsert_window(info);
    }

    /// Handles a compositor `WindowRemoved` update.
    pub fn on_window_removed(&mut self, handle: WindowHandle) {
        self.bar.remove_window(handle);
    }

    /// Handles an incoming compositor `NotificationPosted` event.
    pub fn on_notification_posted(
        &mut self,
        id: u32,
        app_id: &str,
        notif: &Notification,
        elapsed: Duration,
    ) {
        let (_, evicted) =
            self.notifications
                .post(Some(id), app_id, notif, elapsed, self.snapshot.unix_secs);
        for eid in evicted {
            self.outbound.push(DesktopOutbound::CloseNotification(eid));
        }
    }

    /// Handles an incoming compositor `NotificationClosed` event.
    pub fn on_notification_closed(&mut self, id: u32) {
        self.notifications.remove(id);
    }

    /// Handles an incoming compositor `AppearanceChanged` event.
    pub fn on_appearance_changed(&mut self, appearance: &Appearance) {
        if self.watcher.apply_external(appearance) {
            self.sync_from_config();
        }
    }

    /// Polls `~/.config/appearance.conf` immediately and syncs changes if edited on disk.
    pub fn poll_appearance_config(&mut self) -> bool {
        if self.watcher.poll().is_some() {
            self.sync_from_config();
            let disp = self.watcher.config().to_display_appearance();
            self.outbound.push(DesktopOutbound::SetAppearance(disp));
            true
        } else {
            false
        }
    }

    /// Refreshes live telemetry snapshot from the configured [`SystemProbe`].
    pub fn poll_system_probe(&mut self) {
        self.snapshot = self.probe.sample();
    }

    fn sync_from_config(&mut self) {
        let cfg = self.watcher.config().clone();
        self.wallpaper.set_spec(&cfg.wallpaper);
        self.bar.set_edge(cfg.bar_edge);
        self.bar.set_pinned_apps(cfg.pinned_apps);
        self.notifications.set_do_not_disturb(cfg.do_not_disturb);
    }

    fn mutate_appearance(&mut self, edit: impl FnOnce(&mut AppearanceConfig)) {
        let mut next = self.watcher.config().clone();
        edit(&mut next);
        let _ = self.watcher.update_and_save(next);
        self.sync_from_config();
        let disp = self.watcher.config().to_display_appearance();
        self.outbound.push(DesktopOutbound::SetAppearance(disp));
    }

    fn launch_exec(&mut self, exec: &str) {
        match self.cmd_launcher.launch(exec) {
            Ok(_) => {
                self.last_error = None;
                self.outbound.push(DesktopOutbound::Launched {
                    exec: exec.to_string(),
                });
            }
            Err(msg) => {
                self.last_error = Some(msg);
            }
        }
    }

    fn launch_item(&mut self, exec: &str, args: Option<&[String]>) {
        match args {
            Some(argv) => match self.cmd_launcher.launch_argv(exec, argv) {
                Ok(_) => {
                    self.last_error = None;
                    let mut summary = exec.to_string();
                    for a in argv {
                        summary.push(' ');
                        summary.push_str(a);
                    }
                    self.outbound
                        .push(DesktopOutbound::Launched { exec: summary });
                }
                Err(msg) => {
                    self.last_error = Some(msg);
                }
            },
            None => self.launch_exec(exec),
        }
    }

    /// True when the live multi-window runtime should display a `WindowKind::Overlay` window.
    ///
    /// Night light is intentionally excluded because `WindowKind::Overlay` is an interactive
    /// layer without click-through input passthrough; mapping a permanent full-screen overlay
    /// would block pointer input across the entire desktop.
    pub fn needs_overlay_window(&self) -> bool {
        self.mode == DesktopMode::Session
            && (self.launcher.is_open() || self.bar.has_active_overlay())
    }

    /// True when the live multi-window runtime should display a `WindowKind::Notification` window.
    pub fn needs_notification_window(&self) -> bool {
        self.mode == DesktopMode::Session
            && (!self.notifications.active().is_empty() || self.notifications.is_panel_open())
    }

    /// Logical bounding size for the dedicated `WindowKind::Notification` layer window so that
    /// active toasts and the notification drawer do not block clicks across the rest of the screen.
    pub fn notification_window_size(&self, screen_logical: fe_ui::Size) -> fe_ui::Size {
        let max_w = (screen_logical.w - 24.0).max(240.0);
        let max_h = (screen_logical.h - crate::bar::BAR_HEIGHT - 24.0).max(120.0);
        self.notifications.preferred_window_size(max_w, max_h)
    }

    fn apply_bar_actions(&mut self, bar_actions: Vec<BarAction>) {
        for act in bar_actions {
            match act {
                BarAction::ToggleLauncher => {
                    self.notifications.set_panel_open(false);
                    self.launcher.toggle();
                }
                BarAction::ActivateWindow(h) => {
                    self.outbound.push(DesktopOutbound::ActivateWindow(h));
                }
                BarAction::MinimiseWindow(h) => {
                    self.outbound.push(DesktopOutbound::MinimiseWindow(h));
                }
                BarAction::CloseWindow(h) => {
                    self.outbound.push(DesktopOutbound::CloseWindow(h));
                }
                BarAction::LaunchApp(exec) => self.launch_exec(&exec),
                BarAction::PinApp(id) => {
                    if self.bar.pin_app(&id) {
                        let pinned = self.bar.pinned_apps().to_vec();
                        self.mutate_appearance(|c| c.pinned_apps = pinned);
                    }
                }
                BarAction::UnpinApp(id) => {
                    if self.bar.unpin_app(&id) {
                        let pinned = self.bar.pinned_apps().to_vec();
                        self.mutate_appearance(|c| c.pinned_apps = pinned);
                    }
                }
                BarAction::ToggleNotifications => {
                    self.launcher.close();
                    self.notifications.toggle_panel();
                }
                BarAction::SetTheme(tid) => self.mutate_appearance(|c| c.theme = tid),
                BarAction::SetAccent(acc) => self.mutate_appearance(|c| c.accent = acc),
                BarAction::SetDoNotDisturb(on) => {
                    self.mutate_appearance(|c| c.do_not_disturb = on);
                }
                BarAction::SetNightLight(on) => self.mutate_appearance(|c| c.night_light = on),
                BarAction::Power(pa) => self.handle_power_action(pa),
            }
        }
    }

    fn apply_notification_actions(&mut self, notif_actions: Vec<NotificationAction>) {
        for na in notif_actions {
            match na {
                NotificationAction::Activated { app_id, .. } => {
                    if let Some(win) = self
                        .bar
                        .windows()
                        .iter()
                        .find(|w| w.app_id == app_id)
                        .map(|w| w.window)
                    {
                        self.outbound.push(DesktopOutbound::ActivateWindow(win));
                    }
                }
                NotificationAction::Closed(id) => {
                    self.outbound.push(DesktopOutbound::CloseNotification(id));
                }
            }
        }
    }

    fn handle_power_action(&mut self, action: PowerAction) {
        match action {
            PowerAction::Lock => self.lock(),
            PowerAction::Logout => {
                self.launcher.close();
                self.bar.close_all_popups();
                self.notifications.set_panel_open(false);
                self.outbound.push(DesktopOutbound::EndSession);
            }
            PowerAction::Reboot | PowerAction::PowerOff => {
                if self.execute_init_power
                    && let Err(e) = send_init_power(&self.init_socket, action)
                {
                    self.last_error = Some(format!("Power command failed: {e}"));
                }
                self.outbound.push(DesktopOutbound::InitPower(action));
            }
        }
    }

    /// Processes a normalized `fe-ui` input event (Super key tap, Super+L lock shortcut).
    pub fn handle_ui_event(&mut self, event: &UiEvent) {
        if self.mode != DesktopMode::Session {
            return;
        }
        if let UiEvent::Key(key) = event {
            if self.super_tracker.on_key(key) {
                self.bar.close_all_popups();
                self.notifications.set_panel_open(false);
                self.launcher.toggle();
            } else if key.is_pressed()
                && key.modifiers.meta
                && !key.modifiers.ctrl
                && !key.modifiers.alt
                && (key.code == KEY_L || key.symbol.is_some_and(|c| c.eq_ignore_ascii_case(&'l')))
            {
                self.lock();
            }
        }
    }

    /// Periodic maintenance called once per frame (notification expiry, config watch, telemetry).
    pub fn tick(&mut self, elapsed: Duration, dt: Duration) {
        self.cmd_launcher.reap();

        // Advance notification auto-expiry even while locked so stale toasts do not linger forever.
        let expired = self.notifications.tick(dt);
        for id in expired {
            self.outbound.push(DesktopOutbound::CloseNotification(id));
        }

        // Poll system telemetry at 1 Hz.
        let probe_due = self
            .last_probe_elapsed
            .is_none_or(|prev| elapsed.saturating_sub(prev) >= Duration::from_secs(1));
        if probe_due {
            self.snapshot = self.probe.sample();
            self.last_probe_elapsed = Some(elapsed);
        }

        // Poll ~/.config/appearance.conf at 2 Hz.
        let watch_due = self
            .last_watch_elapsed
            .is_none_or(|prev| elapsed.saturating_sub(prev) >= Duration::from_millis(500));
        if watch_due {
            self.poll_appearance_config();
            self.last_watch_elapsed = Some(elapsed);
        }
    }

    /// Ticks periodic timers and renders the complete desktop layer stack into `ui`
    /// (used by the headless `TestApp` harness).
    pub fn render_composite(&mut self, ui: &mut Ui<'_>) {
        let elapsed = ui.input().elapsed;
        let dt = ui.input().dt;
        self.tick(elapsed, dt);
        self.render_composite_no_tick(ui);
    }

    /// Renders the complete desktop layer stack into `ui` without invoking `tick`
    /// (used when the caller already ticked this frame, such as `DesktopRuntime`).
    pub fn render_composite_no_tick(&mut self, ui: &mut Ui<'_>) {
        let screen = RectF::new(0.0, 0.0, ui.window_size().w, ui.window_size().h);

        // Background layer: wallpaper always covers the full screen.
        let allow_desktop_menu = self.mode == DesktopMode::Session
            && !self.launcher.is_open()
            && !self.bar.is_power_dialog_open()
            && !self.notifications.is_panel_open()
            && self.bar.active_popover() == crate::bar::BarPopover::None;
        let wp_action = self.wallpaper.show(ui, screen, allow_desktop_menu);
        if let Some(act) = wp_action {
            match act {
                WallpaperAction::CycleWallpaper => {
                    let next = self.wallpaper.cycle_computed().to_string();
                    self.mutate_appearance(|c| c.wallpaper = next);
                }
                WallpaperAction::OpenTerminal => self.launch_exec("/bin/terminal"),
                WallpaperAction::OpenSettings => self.launch_exec("/bin/settings appearance"),
            }
        }

        match self.mode {
            DesktopMode::Session => {
                let work_area = self.bar.work_area(screen);
                let appearance_clone = self.watcher.config().clone();
                let user_name = self
                    .active_user
                    .as_ref()
                    .map_or("", |u| u.name.as_str())
                    .to_string();

                // Bar layer (panel + popovers + power dialog).
                let bar_actions = self.bar.show(
                    ui,
                    screen,
                    &self.registry,
                    &self.snapshot,
                    &appearance_clone,
                    &self.timezone,
                    self.notifications.unread_count(),
                    self.launcher.is_open(),
                    &user_name,
                );
                self.apply_bar_actions(bar_actions);

                // Notification layer: toasts + optional drawer panel.
                let mut notif_actions = self.notifications.show_toasts(ui, work_area);
                if self.notifications.is_panel_open() {
                    let pw = 340.0f32.min((work_area.w - 16.0).max(240.0));
                    let ph = 380.0f32.min((work_area.h - 16.0).max(200.0));
                    let px = (work_area.x + work_area.w - pw - 8.0).max(work_area.x + 8.0);
                    let py = (work_area.y + work_area.h - ph - 8.0).max(work_area.y + 8.0);
                    let panel_rect = RectF::new(px, py, pw, ph);
                    notif_actions.extend(self.notifications.show_panel(
                        ui,
                        panel_rect,
                        self.snapshot.unix_secs,
                    ));
                }
                self.apply_notification_actions(notif_actions);

                // Overlay layer: application launcher.
                if let Some(la) = self
                    .launcher
                    .show(ui, work_area, &self.registry, &self.handlers)
                {
                    match la {
                        LauncherAction::Launch { exec, args, .. } => {
                            self.launch_item(&exec, args.as_deref());
                        }
                        LauncherAction::Power(PowerAction::PowerOff) => {
                            self.bar.set_power_dialog_open(true);
                        }
                        LauncherAction::Power(pa) => self.handle_power_action(pa),
                        LauncherAction::Closed => {}
                    }
                }

                // Optional subtle night light tint overlay (warm amber at ~6% alpha).
                if self.watcher.config().night_light {
                    let mut p = ui.painter();
                    p.fill_rect(screen, Color::rgba(255, 168, 76, 16));
                }
            }
            DesktopMode::Locked | DesktopMode::Greeter => {
                // While locked or in greeter, session widgets are strictly hidden and not drawn.
                let appearance_clone = self.watcher.config().clone();
                if let Some(act) = self.auth_screen.show(
                    ui,
                    screen,
                    &self.snapshot,
                    &appearance_clone,
                    &self.timezone,
                    self.backend.as_mut(),
                ) {
                    match act {
                        AuthScreenAction::Authenticated(user) => {
                            if self.mode == DesktopMode::Locked {
                                self.active_user = Some(user);
                                self.mode = DesktopMode::Session;
                                self.outbound.push(DesktopOutbound::SetLocked(false));
                            } else {
                                self.active_user = Some(user.clone());
                                self.mode = DesktopMode::Session;
                                self.outbound.push(DesktopOutbound::StartSession(user));
                            }
                        }
                        AuthScreenAction::Power(pa) => self.handle_power_action(pa),
                    }
                }
            }
            DesktopMode::FirstBoot => {
                if let Some(done) =
                    self.first_boot
                        .show(ui, screen, self.backend.as_mut(), &self.root_dir)
                {
                    self.timezone =
                        TimeZone::find(&done.system.timezone).unwrap_or_else(TimeZone::utc);
                    let _ = self.watcher.update_and_save(done.appearance.clone());
                    self.sync_from_config();
                    self.outbound.push(DesktopOutbound::SetKeyboardLayout(
                        done.system.keyboard.clone(),
                    ));
                    self.outbound.push(DesktopOutbound::SetAppearance(
                        done.appearance.to_display_appearance(),
                    ));
                    self.active_user = Some(done.user.clone());
                    self.auth_screen.set_users(alloc::vec![done.user.clone()]);
                    self.mode = DesktopMode::Session;
                    self.outbound.push(DesktopOutbound::StartSession(done.user));
                }
            }
        }

        // Schedule periodic wakeup for clock & config watcher.
        ui.request_repaint_after(Duration::from_secs(1));
    }

    /// Renders only the wallpaper background layer (for dedicated `WindowKind::Desktop` window).
    pub fn render_wallpaper_layer(&mut self, ui: &mut Ui<'_>) {
        let screen = RectF::new(0.0, 0.0, ui.window_size().w, ui.window_size().h);
        let allow_menu = self.mode == DesktopMode::Session;
        if let Some(act) = self.wallpaper.show(ui, screen, allow_menu) {
            match act {
                WallpaperAction::CycleWallpaper => {
                    let next = self.wallpaper.cycle_computed().to_string();
                    self.mutate_appearance(|c| c.wallpaper = next);
                }
                WallpaperAction::OpenTerminal => self.launch_exec("/bin/terminal"),
                WallpaperAction::OpenSettings => self.launch_exec("/bin/settings appearance"),
            }
        }
    }

    /// Renders only the 44 px panel strip (for dedicated `WindowKind::Bar` window).
    pub fn render_bar_layer(&mut self, ui: &mut Ui<'_>) {
        if self.mode != DesktopMode::Session {
            return;
        }
        let rect = RectF::new(0.0, 0.0, ui.window_size().w, ui.window_size().h);
        let appearance_clone = self.watcher.config().clone();
        let bar_actions = self.bar.show_strip(
            ui,
            rect,
            &self.registry,
            &self.snapshot,
            &appearance_clone,
            &self.timezone,
            self.notifications.unread_count(),
            self.launcher.is_open(),
        );
        self.apply_bar_actions(bar_actions);
    }

    /// Renders interactive overlays above application windows (launcher, bar popovers, power dialog,
    /// and night-light tint) for the dedicated `WindowKind::Overlay` window.
    pub fn render_overlay_layer(&mut self, ui: &mut Ui<'_>) {
        if self.mode != DesktopMode::Session {
            return;
        }
        let screen = RectF::new(0.0, 0.0, ui.window_size().w, ui.window_size().h);
        let work_area = self.bar.work_area(screen);
        let appearance_clone = self.watcher.config().clone();
        let user_name = self
            .active_user
            .as_ref()
            .map_or("", |u| u.name.as_str())
            .to_string();

        let bar_actions = self.bar.show_overlays(
            ui,
            screen,
            &self.snapshot,
            &appearance_clone,
            &self.timezone,
            &user_name,
        );
        self.apply_bar_actions(bar_actions);

        if let Some(la) = self
            .launcher
            .show(ui, work_area, &self.registry, &self.handlers)
        {
            match la {
                LauncherAction::Launch { exec, args, .. } => {
                    self.launch_item(&exec, args.as_deref());
                }
                LauncherAction::Power(PowerAction::PowerOff) => {
                    self.bar.set_power_dialog_open(true);
                }
                LauncherAction::Power(pa) => self.handle_power_action(pa),
                LauncherAction::Closed => {}
            }
        }
    }

    /// Renders notification toasts and the notification center drawer for the dedicated
    /// `WindowKind::Notification` window, which the compositor anchors in the upper-right
    /// corner of the work area at a compact bounding size.
    pub fn render_notification_layer(&mut self, ui: &mut Ui<'_>) {
        if self.mode != DesktopMode::Session {
            return;
        }
        let bounds = RectF::new(0.0, 0.0, ui.window_size().w, ui.window_size().h);
        let mut notif_actions = self.notifications.show_toasts(ui, bounds);
        if self.notifications.is_panel_open() {
            let toast_h = self.notifications.toast_stack_height(bounds.h);
            let pw = 340.0f32.min((bounds.w - 16.0).max(220.0));
            let avail_h = (bounds.h - toast_h - 16.0).max(160.0);
            let ph = 380.0f32.min(avail_h);
            let px = (bounds.w - pw - 8.0).max(8.0);
            let py = (bounds.h - ph - 8.0)
                .max(toast_h + 4.0)
                .min((bounds.h - ph).max(0.0));
            let panel_rect = RectF::new(px, py, pw, ph);
            notif_actions.extend(self.notifications.show_panel(
                ui,
                panel_rect,
                self.snapshot.unix_secs,
            ));
        }
        self.apply_notification_actions(notif_actions);
    }
}

/// Thin `fe-ui::App` adapter around [`DesktopShell`] for headless testing and single-surface runs.
pub struct DesktopApp {
    /// Underlying desktop shell state machine.
    pub shell: DesktopShell,
}

impl DesktopApp {
    /// Wraps `shell` as a `fe-ui::App`.
    pub fn new(shell: DesktopShell) -> DesktopApp {
        DesktopApp { shell }
    }
}

impl App for DesktopApp {
    fn update(&mut self, ui: &mut Ui<'_>) {
        self.shell.render_composite(ui);
    }

    fn on_event(&mut self, event: &UiEvent) {
        self.shell.handle_ui_event(event);
    }

    fn on_appearance_changed(&mut self, appearance: &Appearance) {
        self.shell.on_appearance_changed(appearance);
    }
}

fn fallback_user() -> User {
    User {
        name: String::from("user"),
        uid: 1000,
        gid: 1000,
        full_name: String::from("User"),
        home: String::from("/home/user"),
        shell: String::from("/bin/sh"),
    }
}
