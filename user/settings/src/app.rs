//! Graphical nine-page system settings control centre built purely on `fe-ui`.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::time::Duration;

use fe_abi::input::{KEY_DOWN, KEY_ENTER, KEY_ESC, KEY_F5, KEY_KPENTER, KEY_UP};
use fe_display::Appearance;
use fe_display::keyboard::Layout;
use fe_gfx::{Canvas, Point, RectF, Surface};
use fe_image::Image;
use fe_theme::{
    Accent, LogoColors, LogoStyle, MAX_FONT_SIZE, MIN_FONT_SIZE, Theme, ThemeId, Wallpaper,
    WallpaperColors, draw_logo_lockup,
};
use fe_ui::{
    App, BadgeTone, ButtonStyle, DialogSpec, FileChooserMode, FileChooserResult, LabelStyle, Proxy,
    Size, StackLayout, TextFieldOptions, ToastKind, Ui,
};
use fe_ulib::time::Instant;

use crate::config::{
    AppearanceState, InputPrefs, MAX_POINTER_SPEED, MIN_POINTER_SPEED, MIN_WINDOW_H, MIN_WINDOW_W,
    SettingsConfig, SettingsPage, default_appearance_path, default_input_path,
    default_settings_path, is_valid_wallpaper_value, valid_secret_bytes, zero_string, zero_vec,
};
use crate::system::{
    AboutSnapshot, DateTimeSnapshot, LICENCES, NetworkConfigState, RemoteAccessSnapshot,
    ServiceEntry, StorageMount, StorageUsageItem, SystemEnv, UserEntry, add_authorized_key,
    format_bytes, format_datetime, format_datetime_input_utc, format_uptime, load_about,
    load_datetime, load_network, load_remote_access, load_service_log, load_services,
    load_storage_mounts, load_users, parse_datetime_utc, remove_authorized_key,
    scan_storage_breakdown, search_timezones, timezone_offset_mins, validate_hostname,
    validate_static_network,
};
use crate::worker::{
    FullRefresh, SettingsWorker, WorkerOutcome, WorkerTask, decode_wallpaper_thumb,
};

const SCALE_OPTIONS: [f32; 4] = [1.0, 1.25, 1.5, 2.0];
const SCALE_LABELS: [&str; 4] = ["100%", "125%", "150%", "200%"];
const RESIZE_SAVE_DEBOUNCE_MS: u64 = 500;

/// Callback type for intercepting desktop appearance broadcasts in tests.
pub type AppearanceHook = Box<dyn FnMut(&Appearance)>;
/// Callback type for intercepting keyboard layout broadcasts in tests.
pub type KeyboardHook = Box<dyn FnMut(&str)>;
/// Callback type for intercepting privileged `sudo settings --apply` operations in tests.
pub type PrivilegedHook =
    Box<dyn FnMut(&str, &str, &[u8], Option<&[u8]>) -> Result<String, String>>;

/// Testable hooks invoked when running in synchronous `SettingsBackend::Test` mode.
#[derive(Default)]
pub struct SettingsHooks {
    pub on_appearance: Option<AppearanceHook>,
    pub on_keyboard: Option<KeyboardHook>,
    pub on_privileged: Option<PrivilegedHook>,
}

/// Execution backend for system inspection and privileged mutations.
pub enum SettingsBackend {
    /// Production background thread + `sudo settings --apply` + compositor IPC.
    Live(SettingsWorker),
    /// Deterministic in-process backend used by UI tests.
    Test(SettingsHooks),
}

#[derive(Debug)]
struct PendingPrivileged {
    key: String,
    value: String,
    description: String,
    secret_stdin: Option<Vec<u8>>,
}

impl PendingPrivileged {
    fn zero_secret(&mut self) {
        if let Some(sec) = &mut self.secret_stdin {
            zero_vec(sec);
        }
    }
}

impl Drop for PendingPrivileged {
    fn drop(&mut self) {
        self.zero_secret();
    }
}

#[derive(Debug, Default)]
enum ActiveModal {
    #[default]
    None,
    SudoPrompt {
        pending: PendingPrivileged,
        password: String,
        error: Option<String>,
        focus_pending: bool,
    },
    ChangePassword {
        username: String,
        new_pw: String,
        confirm_pw: String,
        error: Option<String>,
        focus_pending: bool,
    },
    ConfirmRemoveUser {
        username: String,
    },
    WallpaperChooser,
}

impl ActiveModal {
    fn is_open(&self) -> bool {
        !matches!(self, ActiveModal::None)
    }

    fn zero_secrets(&mut self) {
        match self {
            ActiveModal::SudoPrompt {
                pending, password, ..
            } => {
                pending.zero_secret();
                zero_string(password);
            }
            ActiveModal::ChangePassword {
                new_pw, confirm_pw, ..
            } => {
                zero_string(new_pw);
                zero_string(confirm_pw);
            }
            ActiveModal::None
            | ActiveModal::ConfirmRemoveUser { .. }
            | ActiveModal::WallpaperChooser => {}
        }
    }
}

impl Drop for ActiveModal {
    fn drop(&mut self) {
        self.zero_secrets();
    }
}

#[derive(Clone, Debug)]
struct StatusBanner {
    text: String,
    kind: ToastKind,
}

struct VisualCache {
    theme_id: ThemeId,
    accent: Accent,
    wallpapers: Vec<(Wallpaper, Image)>,
    logo: Option<Image>,
}

/// Main Ferrite OS Settings application state.
pub struct SettingsApp {
    env: SystemEnv,
    backend: SettingsBackend,

    // Persisted paths and user configs.
    settings_path: Option<String>,
    appearance_path: Option<String>,
    input_path: Option<String>,
    pub config: SettingsConfig,
    pub appearance: AppearanceState,
    pub input_prefs: InputPrefs,

    // Navigation & search.
    pub active_page: SettingsPage,
    pub search_query: String,
    focus_search_next: bool,
    text_field_focused_prev: bool,
    text_field_focused_cur: bool,

    // Live system snapshots.
    pub network: NetworkConfigState,
    pub remote: RemoteAccessSnapshot,
    pub users: Result<Vec<UserEntry>, String>,
    pub datetime: DateTimeSnapshot,
    pub mounts: Vec<StorageMount>,
    pub storage_usage: Vec<StorageUsageItem>,
    pub storage_scanning: bool,
    pub services: Vec<ServiceEntry>,
    pub services_error: Option<String>,
    pub about: AboutSnapshot,

    // Editable form buffers.
    hostname_draft: String,
    net_mode_static: bool,
    static_ip_draft: String,
    static_prefix_draft: String,
    static_gateway_draft: String,
    static_dns_draft: String,

    ssh_port_draft: String,
    remoted_port_draft: String,
    new_ssh_key_draft: String,

    my_fullname_draft: String,
    new_user_name: String,
    new_user_full: String,
    new_user_pw: String,
    new_user_pw_confirm: String,
    new_user_admin: bool,

    tz_search: String,
    selected_tz: String,
    manual_dt_draft: String,

    keyboard_test_text: String,

    selected_service_log: Option<String>,
    service_log_text: Option<Result<String, String>>,
    service_log_loading: bool,

    // Wallpaper previews and chooser.
    visual_cache: Option<VisualCache>,
    custom_wallpaper_thumb: Option<(String, Image)>,
    custom_wallpaper_error: Option<String>,
    wallpaper_picker_path: String,

    // Modal and status feedback.
    modal: ActiveModal,
    banner: Option<StatusBanner>,

    // Live clock reference timestamp from the last datetime refresh.
    datetime_refreshed_at: Option<Instant>,

    // Debounced window resize persistence.
    last_window_size: Size,
    pending_resize_save: Option<Instant>,
}

impl SettingsApp {
    /// Creates a production `SettingsApp` connected to the live environment and worker thread.
    pub fn new(initial_page: Option<SettingsPage>, proxy: Option<Proxy>) -> SettingsApp {
        let env = SystemEnv::detect();
        let settings_path = default_settings_path();
        let appearance_path = default_appearance_path();
        let input_path = default_input_path();
        let worker = SettingsWorker::spawn(env.clone(), proxy);
        let mut app = Self::build(
            env,
            SettingsBackend::Live(worker),
            settings_path,
            appearance_path,
            input_path,
            initial_page,
        );
        app.request_refresh();
        app
    }

    /// Creates a deterministic `SettingsApp` backed by `SettingsBackend::Test` for unit and UI tests.
    pub fn new_for_test(
        env: SystemEnv,
        settings_path: Option<String>,
        appearance_path: Option<String>,
        input_path: Option<String>,
        initial_page: Option<SettingsPage>,
        hooks: SettingsHooks,
    ) -> SettingsApp {
        let mut app = Self::build(
            env,
            SettingsBackend::Test(hooks),
            settings_path,
            appearance_path,
            input_path,
            initial_page,
        );
        app.request_refresh();
        app
    }

    fn build(
        env: SystemEnv,
        backend: SettingsBackend,
        settings_path: Option<String>,
        appearance_path: Option<String>,
        input_path: Option<String>,
        initial_page: Option<SettingsPage>,
    ) -> SettingsApp {
        let config = settings_path
            .as_deref()
            .map(SettingsConfig::load_from)
            .unwrap_or_default();
        let appearance = appearance_path
            .as_deref()
            .map(AppearanceState::load_from)
            .unwrap_or_default();
        let input_prefs = input_path
            .as_deref()
            .map(InputPrefs::load_from)
            .unwrap_or_default();
        let active_page = initial_page.unwrap_or(config.last_page);
        let init_size = Size::new(
            config.window_width.max(MIN_WINDOW_W),
            config.window_height.max(MIN_WINDOW_H),
        );
        let wallpaper_picker_path = if appearance.wallpaper.starts_with('/') {
            appearance.wallpaper.clone()
        } else {
            env.home.clone()
        };

        let mut app = SettingsApp {
            env,
            backend,
            settings_path,
            appearance_path,
            input_path,
            config,
            appearance,
            input_prefs,
            active_page,
            search_query: String::new(),
            focus_search_next: false,
            text_field_focused_prev: false,
            text_field_focused_cur: false,
            network: NetworkConfigState::default(),
            remote: RemoteAccessSnapshot::default(),
            users: Ok(Vec::new()),
            datetime: DateTimeSnapshot::default(),
            mounts: Vec::new(),
            storage_usage: Vec::new(),
            storage_scanning: false,
            services: Vec::new(),
            services_error: None,
            about: AboutSnapshot::default(),
            hostname_draft: String::new(),
            net_mode_static: false,
            static_ip_draft: String::new(),
            static_prefix_draft: String::from("24"),
            static_gateway_draft: String::new(),
            static_dns_draft: String::new(),
            ssh_port_draft: String::from("22"),
            remoted_port_draft: String::from("5900"),
            new_ssh_key_draft: String::new(),
            my_fullname_draft: String::new(),
            new_user_name: String::new(),
            new_user_full: String::new(),
            new_user_pw: String::new(),
            new_user_pw_confirm: String::new(),
            new_user_admin: false,
            tz_search: String::new(),
            selected_tz: String::from("UTC"),
            manual_dt_draft: String::from("2026-12-29 12:00:00"),
            keyboard_test_text: String::new(),
            selected_service_log: None,
            service_log_text: None,
            service_log_loading: false,
            visual_cache: None,
            custom_wallpaper_thumb: None,
            custom_wallpaper_error: None,
            wallpaper_picker_path,
            modal: ActiveModal::None,
            banner: None,
            datetime_refreshed_at: None,
            last_window_size: init_size,
            pending_resize_save: None,
        };
        if app.appearance.wallpaper.starts_with('/') {
            let p = app.appearance.wallpaper.clone();
            app.request_wallpaper_preview(p);
        }
        if app.active_page == SettingsPage::Storage {
            app.request_storage_scan();
        }
        app
    }

    /// Selects a settings page and saves `last_page` in `~/.config/settings.conf`.
    pub fn select_page(&mut self, page: SettingsPage) {
        if self.active_page != page {
            self.active_page = page;
            if self
                .banner
                .as_ref()
                .is_some_and(|b| b.kind == ToastKind::Ok)
            {
                self.banner = None;
            }
            self.config.last_page = page;
            self.save_settings_config();
            if page == SettingsPage::Storage
                && self.storage_usage.is_empty()
                && !self.storage_scanning
            {
                self.request_storage_scan();
            }
        }
    }

    /// Returns true if any modal dialog or file chooser is currently open.
    pub fn has_modal_open(&self) -> bool {
        self.modal.is_open()
    }

    /// Returns true while a live background worker has queued or active tasks.
    pub fn is_busy(&self) -> bool {
        match &self.backend {
            SettingsBackend::Live(w) => w.is_busy(),
            SettingsBackend::Test(_) => false,
        }
    }

    /// Returns the most recent banner message, if any.
    pub fn status_message(&self) -> Option<&str> {
        self.banner.as_ref().map(|b| b.text.as_str())
    }

    /// Triggers an asynchronous (or synchronous in test mode) full system refresh.
    pub fn request_refresh(&mut self) {
        match &self.backend {
            SettingsBackend::Live(w) => w.enqueue(WorkerTask::RefreshAll),
            SettingsBackend::Test(_) => {
                let network = load_network(&self.env);
                let (services, services_error) = load_services(&self.env);
                let remote = load_remote_access(&self.env, &network, &services);
                let users = load_users(&self.env);
                let datetime = load_datetime(&self.env);
                let mounts = load_storage_mounts(&self.env);
                let about = load_about(&self.env);
                self.apply_refresh(FullRefresh {
                    network,
                    remote,
                    users,
                    datetime,
                    mounts,
                    services,
                    services_error,
                    about,
                });
            }
        }
    }

    fn request_storage_scan(&mut self) {
        self.storage_scanning = true;
        match &self.backend {
            SettingsBackend::Live(w) => w.enqueue(WorkerTask::ScanStorage),
            SettingsBackend::Test(_) => {
                self.storage_usage = scan_storage_breakdown(&self.env);
                self.storage_scanning = false;
            }
        }
    }

    fn request_service_log(&mut self, service: String) {
        self.selected_service_log = Some(service.clone());
        self.service_log_loading = true;
        match &self.backend {
            SettingsBackend::Live(w) => w.enqueue(WorkerTask::LoadServiceLog(service)),
            SettingsBackend::Test(_) => {
                let res = load_service_log(&self.env, &service);
                self.service_log_text = Some(res);
                self.service_log_loading = false;
            }
        }
    }

    fn request_wallpaper_preview(&mut self, path: String) {
        self.custom_wallpaper_error = None;
        match &self.backend {
            SettingsBackend::Live(w) => w.enqueue(WorkerTask::LoadWallpaperPreview(path)),
            SettingsBackend::Test(_) => match decode_wallpaper_thumb(&path) {
                Ok(img) => {
                    self.custom_wallpaper_thumb = Some((path, img));
                    self.custom_wallpaper_error = None;
                }
                Err(e) => {
                    self.custom_wallpaper_thumb = None;
                    self.custom_wallpaper_error = Some(e);
                }
            },
        }
    }

    fn apply_refresh(&mut self, r: FullRefresh) {
        let initial = self.datetime_refreshed_at.is_none();

        if initial || self.hostname_draft == self.network.hostname || self.hostname_draft.is_empty()
        {
            self.hostname_draft = r.network.hostname.clone();
        }
        if initial || self.net_mode_static == self.network.mode_static {
            self.net_mode_static = r.network.mode_static;
        }
        if initial || self.static_ip_draft == self.network.static_ip {
            self.static_ip_draft = r.network.static_ip.clone();
        }
        let prev_pfx = if self.network.static_prefix.is_empty() {
            "24"
        } else {
            self.network.static_prefix.as_str()
        };
        if initial || self.static_prefix_draft == prev_pfx {
            self.static_prefix_draft = if r.network.static_prefix.is_empty() {
                String::from("24")
            } else {
                r.network.static_prefix.clone()
            };
        }
        if initial || self.static_gateway_draft == self.network.static_gateway {
            self.static_gateway_draft = r.network.static_gateway.clone();
        }
        if initial || self.static_dns_draft == self.network.static_dns {
            self.static_dns_draft = r.network.static_dns.clone();
        }

        if initial || self.ssh_port_draft == self.remote.ssh_port.to_string() {
            self.ssh_port_draft = r.remote.ssh_port.to_string();
        }
        if initial || self.remoted_port_draft == self.remote.remoted_port.to_string() {
            self.remoted_port_draft = r.remote.remoted_port.to_string();
        }

        let prev_full = self
            .users
            .as_ref()
            .ok()
            .and_then(|l| l.iter().find(|u| u.is_current))
            .map(|u| u.full_name.as_str());
        if let Ok(ref list) = r.users
            && let Some(me) = list.iter().find(|u| u.is_current)
            && (initial || prev_full.is_none_or(|p| self.my_fullname_draft == p))
        {
            self.my_fullname_draft = me.full_name.clone();
        }

        if initial || self.selected_tz == self.datetime.timezone {
            self.selected_tz = r.datetime.timezone.clone();
        }
        if r.datetime.utc_seconds > 0
            && (initial
                || self.datetime.utc_seconds == 0
                || self.manual_dt_draft == format_datetime_input_utc(self.datetime.utc_seconds))
        {
            self.manual_dt_draft = format_datetime_input_utc(r.datetime.utc_seconds);
        }

        self.network = r.network;
        self.remote = r.remote;
        self.users = r.users;
        self.datetime = r.datetime;
        self.datetime_refreshed_at = Some(Instant::now());
        self.mounts = r.mounts;
        self.services = r.services;
        self.services_error = r.services_error;
        self.about = r.about;
    }

    fn poll_worker(&mut self) {
        let outcomes = match &self.backend {
            SettingsBackend::Live(w) => w.drain_outcomes(),
            SettingsBackend::Test(_) => return,
        };
        for outcome in outcomes {
            match outcome {
                WorkerOutcome::Refreshed(r) => self.apply_refresh(*r),
                WorkerOutcome::StorageScanned(items) => {
                    self.storage_usage = items;
                    self.storage_scanning = false;
                }
                WorkerOutcome::ServiceLog { service, result } => {
                    if self.selected_service_log.as_deref() == Some(service.as_str()) {
                        self.service_log_text = Some(result);
                        self.service_log_loading = false;
                    }
                }
                WorkerOutcome::WallpaperPreview { path, result } => {
                    if self.appearance.wallpaper == path {
                        match result {
                            Ok(img) => {
                                self.custom_wallpaper_thumb = Some((path, img));
                                self.custom_wallpaper_error = None;
                            }
                            Err(e) => {
                                self.custom_wallpaper_thumb = None;
                                self.custom_wallpaper_error = Some(e);
                            }
                        }
                    }
                }
                WorkerOutcome::PrivilegedDone { key: _, result } => match result {
                    Ok(msg) => {
                        self.set_banner(msg, ToastKind::Ok);
                        self.request_refresh();
                    }
                    Err(e) => self.set_banner(e, ToastKind::Danger),
                },
                WorkerOutcome::AppearanceSent(Err(e)) => {
                    // Saved locally even if compositor is offline; show informative note only on real errors.
                    if !e.contains("unavailable") {
                        self.set_banner(e, ToastKind::Warn);
                    }
                }
                WorkerOutcome::AppearanceSent(Ok(())) => {}
                WorkerOutcome::KeyboardLayoutSent(Err(e)) => {
                    if !e.contains("unavailable") {
                        self.set_banner(e, ToastKind::Warn);
                    }
                }
                WorkerOutcome::KeyboardLayoutSent(Ok(())) => {}
                WorkerOutcome::WorkerUnavailable(msg) => {
                    self.storage_scanning = false;
                    self.service_log_loading = false;
                    self.set_banner(msg, ToastKind::Danger);
                }
            }
        }
    }

    fn set_banner(&mut self, text: impl Into<String>, kind: ToastKind) {
        self.banner = Some(StatusBanner {
            text: text.into(),
            kind,
        });
    }

    fn save_settings_config(&mut self) {
        if let Some(ref p) = self.settings_path
            && let Err(e) = self.config.save_to(p)
        {
            self.set_banner(e, ToastKind::Warn);
        }
    }

    fn save_and_broadcast_appearance(&mut self) {
        if let Some(ref p) = self.appearance_path
            && let Err(e) = self.appearance.save_to(p)
        {
            self.set_banner(e, ToastKind::Danger);
            return;
        }
        let disp = self.appearance.to_display_appearance();
        match &mut self.backend {
            SettingsBackend::Live(w) => w.enqueue(WorkerTask::BroadcastAppearance(disp)),
            SettingsBackend::Test(hooks) => {
                if let Some(cb) = hooks.on_appearance.as_mut() {
                    cb(&disp);
                }
            }
        }
    }

    fn save_and_broadcast_input(&mut self, broadcast_layout: bool) {
        if let Some(ref p) = self.input_path
            && let Err(e) = self.input_prefs.save_to(p)
        {
            self.set_banner(e, ToastKind::Danger);
            return;
        }
        if broadcast_layout {
            let layout = self.input_prefs.layout.clone();
            match &mut self.backend {
                SettingsBackend::Live(w) => w.enqueue(WorkerTask::BroadcastKeyboardLayout(layout)),
                SettingsBackend::Test(hooks) => {
                    if let Some(cb) = hooks.on_keyboard.as_mut() {
                        cb(&layout);
                    }
                }
            }
        }
    }

    /// Opens the modal administrator password prompt for a privileged system setting change.
    fn prompt_privileged(
        &mut self,
        key: impl Into<String>,
        value: impl Into<String>,
        description: impl Into<String>,
        secret_stdin: Option<Vec<u8>>,
    ) {
        self.modal.zero_secrets();
        self.modal = ActiveModal::SudoPrompt {
            pending: PendingPrivileged {
                key: key.into(),
                value: value.into(),
                description: description.into(),
                secret_stdin,
            },
            password: String::new(),
            error: None,
            focus_pending: true,
        };
    }

    fn execute_privileged(&mut self, mut pending: PendingPrivileged, mut sudo_pw_bytes: Vec<u8>) {
        match &mut self.backend {
            SettingsBackend::Live(w) => {
                let sec = pending.secret_stdin.take();
                w.enqueue(WorkerTask::RunPrivileged {
                    key: pending.key.clone(),
                    value: pending.value.clone(),
                    sudo_password: sudo_pw_bytes,
                    secret_stdin: sec,
                });
                self.set_banner(
                    format!("Applying '{}'...", pending.description),
                    ToastKind::Info,
                );
            }
            SettingsBackend::Test(hooks) => {
                let res = if let Some(cb) = hooks.on_privileged.as_mut() {
                    cb(
                        &pending.key,
                        &pending.value,
                        &sudo_pw_bytes,
                        pending.secret_stdin.as_deref(),
                    )
                } else {
                    Err(String::from("No test privileged handler configured."))
                };
                zero_vec(&mut sudo_pw_bytes);
                pending.zero_secret();
                match res {
                    Ok(msg) => {
                        self.set_banner(msg, ToastKind::Ok);
                        self.request_refresh();
                    }
                    Err(e) => self.set_banner(e, ToastKind::Danger),
                }
            }
        }
    }

    fn ensure_visual_cache(&mut self, theme: &Theme) {
        let needs_rebuild = match &self.visual_cache {
            Some(c) => c.theme_id != theme.id || c.accent != theme.accent,
            None => true,
        };
        if !needs_rebuild {
            return;
        }
        let wp_colors = WallpaperColors::for_theme(theme);
        let mut wallpapers = Vec::with_capacity(Wallpaper::ALL.len());
        for &wp in &Wallpaper::ALL {
            if let Some(surf) = wp.to_surface(144, 84, &wp_colors)
                && let Ok(img) = Image::from_pixels(144, 84, surf.pixels().to_vec())
            {
                wallpapers.push((wp, img));
            }
        }
        // Pre-render the real Ferrite OS logo lockup for the About page.
        let mut logo_surf = Surface::new(220, 64);
        {
            let mut canvas = Canvas::new(&mut logo_surf);
            draw_logo_lockup(
                &mut canvas,
                RectF::new(4.0, 4.0, 212.0, 56.0),
                LogoStyle::Flat,
                LogoColors::from_theme(theme),
                theme.colors.text,
            );
        }
        let logo = Image::from_pixels(220, 64, logo_surf.pixels().to_vec()).ok();
        self.visual_cache = Some(VisualCache {
            theme_id: theme.id,
            accent: theme.accent,
            wallpapers,
            logo,
        });
    }

    fn check_resize_debounce(&mut self, ui: &mut Ui<'_>) {
        let cur = ui.window_size();
        if (cur.w - self.last_window_size.w).abs() >= 1.0
            || (cur.h - self.last_window_size.h).abs() >= 1.0
        {
            self.last_window_size = cur;
            self.config.window_width = cur.w.max(MIN_WINDOW_W);
            self.config.window_height = cur.h.max(MIN_WINDOW_H);
            self.pending_resize_save = Some(Instant::now());
        }
        if let Some(since) = self.pending_resize_save {
            if since.elapsed() >= Duration::from_millis(RESIZE_SAVE_DEBOUNCE_MS) {
                self.pending_resize_save = None;
                self.save_settings_config();
            } else {
                ui.request_repaint_after(Duration::from_millis(120));
            }
        }
    }

    fn handle_shortcuts(&mut self, ui: &mut Ui<'_>) {
        if self.has_modal_open() {
            return;
        }
        if ui.shortcut("Ctrl+F") {
            self.focus_search_next = true;
            return;
        }
        if ui.shortcut("Ctrl+R") || ui.key_pressed(KEY_F5) {
            self.request_refresh();
            return;
        }
        if ui.key_pressed(KEY_ESC) && !self.search_query.is_empty() {
            self.search_query.clear();
            return;
        }
        let tf_focused = self.text_field_focused_prev
            || ui.focused_id().is_some_and(|fid| {
                [
                    "settings_search",
                    "hostname",
                    "static_ip",
                    "static_prefix",
                    "static_gw",
                    "static_dns",
                    "ssh_port",
                    "new_ssh_key",
                    "vnc_port",
                    "my_fullname",
                    "new_user_name",
                    "new_user_full",
                    "new_user_pw",
                    "new_user_pw_confirm",
                    "manual_dt",
                    "tz_search",
                    "keyboard_test",
                ]
                .iter()
                .any(|lbl| ui.make_id(("text_field", *lbl)) == fid)
            });
        if !tf_focused {
            let visible: Vec<SettingsPage> = SettingsPage::ALL
                .iter()
                .copied()
                .filter(|p| p.matches_query(&self.search_query))
                .collect();
            if !visible.is_empty() {
                if ui.key_pressed(KEY_DOWN) {
                    let cur = visible
                        .iter()
                        .position(|p| *p == self.active_page)
                        .unwrap_or(0);
                    let next = (cur + 1) % visible.len();
                    self.select_page(visible[next]);
                } else if ui.key_pressed(KEY_UP) {
                    let cur = visible
                        .iter()
                        .position(|p| *p == self.active_page)
                        .unwrap_or(0);
                    let prev = if cur == 0 { visible.len() - 1 } else { cur - 1 };
                    self.select_page(visible[prev]);
                }
            }
        }
    }

    fn draw_sidebar(&mut self, ui: &mut Ui<'_>, rect: RectF) {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        {
            let mut p = ui.painter();
            p.fill_rect(rect, colors.surface2);
            p.vline(rect.right() - metrics.line, rect.y, rect.h, colors.line);
        }

        let inner = RectF::new(
            rect.x + metrics.space_3,
            rect.y + metrics.space_3,
            (rect.w - metrics.space_3 * 2.0).max(80.0),
            (rect.h - metrics.space_3 * 2.0).max(80.0),
        );
        ui.with_rect(inner, StackLayout::column(0.0), |ui| {
            ui.column_with(StackLayout::column(metrics.space_2), |ui| {
                let search_id = ui.make_id(("text_field", "settings_search"));
                if self.focus_search_next {
                    ui.request_focus(search_id);
                    self.focus_search_next = false;
                }
                let opts = TextFieldOptions::default()
                    .placeholder("Search settings...")
                    .icon("search")
                    .clear_button(true);
                if ui
                    .text_field_with("settings_search", &mut self.search_query, &opts)
                    .focused
                {
                    self.text_field_focused_cur = true;
                }

                ui.space(metrics.space_1);

                let visible: Vec<SettingsPage> = SettingsPage::ALL
                    .iter()
                    .copied()
                    .filter(|p| p.matches_query(&self.search_query))
                    .collect();

                let list_h = (inner.h - metrics.control_height * 2.0 - metrics.space_6).max(80.0);
                let scroll_id = ui.make_id("sidebar_scroll");
                ui.scroll_area(scroll_id, Size::new(inner.w, list_h), |ui| {
                    ui.column_with(StackLayout::column(2.0), |ui| {
                        if visible.is_empty() {
                            ui.space(metrics.space_3);
                            ui.label_wrapped("No matching settings.", LabelStyle::Secondary);
                            ui.space(metrics.space_2);
                            if ui.button("Clear search").clicked {
                                self.search_query.clear();
                            }
                        } else {
                            for page in &visible {
                                let active = *page == self.active_page;
                                let resp = ui.sidebar_item(page.title(), page.icon_name(), active);
                                if resp.clicked {
                                    self.select_page(*page);
                                }
                            }
                        }
                    });
                });

                ui.separator();
                ui.row_with(StackLayout::row(metrics.space_2), |ui| {
                    if ui.button_styled("Refresh", ButtonStyle::Flat).clicked {
                        self.request_refresh();
                    }
                    if self.is_busy() {
                        ui.spinner();
                    }
                });
            });
        });
    }

    fn draw_content(&mut self, ui: &mut Ui<'_>, rect: RectF) {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        {
            let mut p = ui.painter();
            p.fill_rect(rect, colors.surface);
        }

        let pad = if rect.w < 560.0 {
            metrics.space_3
        } else {
            metrics.space_6
        };
        let scroll_id = ui.make_id(("page_scroll", self.active_page.id()));
        ui.with_rect(rect, StackLayout::column(0.0), |ui| {
            ui.scroll_area(scroll_id, Size::new(rect.w, rect.h), |ui| {
                let content_w =
                    (rect.w - pad * 2.0 - metrics.scrollbar_width - 4.0).clamp(280.0, 820.0);
                let inner_rect =
                    RectF::new(rect.x + pad, rect.y + metrics.space_4, content_w, 10_000.0);
                ui.with_rect(inner_rect, StackLayout::column(0.0), |ui| {
                    ui.column_with(StackLayout::column(metrics.space_4), |ui| {
                        // Page header.
                        ui.column_with(StackLayout::column(metrics.space_1), |ui| {
                            ui.heading(self.active_page.title());
                            ui.label_wrapped(self.active_page.subtitle(), LabelStyle::Secondary);
                        });

                        // Optional status banner with dismiss button.
                        if let Some(banner) = self.banner.clone() {
                            self.draw_status_banner(ui, &banner);
                        }

                        match self.active_page {
                            SettingsPage::Appearance => self.draw_appearance_page(ui, content_w),
                            SettingsPage::Network => self.draw_network_page(ui, content_w),
                            SettingsPage::RemoteAccess => self.draw_remote_access_page(ui),
                            SettingsPage::Users => self.draw_users_page(ui),
                            SettingsPage::DateTime => self.draw_datetime_page(ui),
                            SettingsPage::KeyboardMouse => self.draw_keyboard_mouse_page(ui),
                            SettingsPage::Storage => self.draw_storage_page(ui),
                            SettingsPage::Services => self.draw_services_page(ui),
                            SettingsPage::About => self.draw_about_page(ui),
                        }

                        ui.space(metrics.space_6);
                    });
                });
            });
        });
    }

    fn draw_status_banner(&mut self, ui: &mut Ui<'_>, banner: &StatusBanner) {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        let (accent_bar, text_style) = match banner.kind {
            ToastKind::Ok => (colors.ok, LabelStyle::Ok),
            ToastKind::Warn => (colors.warn, LabelStyle::Warn),
            ToastKind::Danger => (colors.danger, LabelStyle::Danger),
            ToastKind::Info => (colors.accent, LabelStyle::Body),
        };
        let mut dismiss = false;
        let card_rect = ui.card(|ui| {
            ui.column_with(StackLayout::column(metrics.space_2), |ui| {
                ui.label_wrapped(&banner.text, text_style);
                ui.row_with(StackLayout::row(metrics.space_2), |ui| {
                    if ui.button_styled("Dismiss", ButtonStyle::Flat).clicked {
                        dismiss = true;
                    }
                });
            });
        });
        {
            let mut p = ui.painter();
            p.stroke_round_rect(card_rect, metrics.radius_control, metrics.line, accent_bar);
            let bar = RectF::new(
                card_rect.x + 1.0,
                card_rect.y + 4.0,
                3.0,
                (card_rect.h - 8.0).max(4.0),
            );
            p.fill_round_rect(bar, 1.5, accent_bar);
        }
        if dismiss {
            self.banner = None;
        }
    }

    // =========================================================================
    // Page 1: Appearance
    // =========================================================================

    fn draw_appearance_page(&mut self, ui: &mut Ui<'_>, content_w: f32) {
        let metrics = *ui.metrics();
        let colors = *ui.colors();
        let mut changed = false;

        // 1. Theme cards with real miniature previews.
        ui.card(|ui| {
            ui.column_with(StackLayout::column(metrics.space_3), |ui| {
                ui.section_title("Theme");
                ui.label_wrapped(
                    "Choose a light, dark, or high-contrast theme. Changes apply across the desktop immediately.",
                    LabelStyle::Secondary,
                );

                let cols = if content_w >= 620.0 { 3 } else { 2 };
                let gap = metrics.space_3;
                let inner_w = (content_w - metrics.space_4 * 2.0).max(240.0);
                let card_w = (((inner_w - gap * (cols as f32 - 1.0)) / cols as f32) as i32 as f32).max(120.0);
                let card_h = 104.0;

                for chunk in ThemeId::ALL.chunks(cols) {
                    ui.row_with(StackLayout::row(gap), |ui| {
                        for &tid in chunk {
                            if self.draw_theme_preview_card(ui, tid, card_w, card_h) {
                                self.appearance.theme = tid;
                                changed = true;
                            }
                        }
                    });
                }
            });
        });

        // 2. Accent colour swatches.
        ui.card(|ui| {
            ui.column_with(StackLayout::column(metrics.space_3), |ui| {
                ui.section_title("Accent colour");
                ui.row_with(StackLayout::row(metrics.space_3), |ui| {
                    for &accent in &Accent::ALL {
                        if self.draw_accent_swatch(ui, accent) {
                            self.appearance.accent = accent;
                            changed = true;
                        }
                    }
                });
            });
        });

        // 3. Wallpaper gallery and own picture.
        ui.card(|ui| {
            ui.column_with(StackLayout::column(metrics.space_3), |ui| {
                ui.section_title("Wallpaper");
                ui.label_wrapped(
                    "Select a built-in wallpaper or pick your own PNG, JPEG, BMP, TGA, GIF, or QOI image.",
                    LabelStyle::Secondary,
                );

                let thumbs: Vec<(Wallpaper, Image)> = self
                    .visual_cache
                    .as_ref()
                    .map(|c| c.wallpapers.clone())
                    .unwrap_or_default();
                let cols = if content_w >= 620.0 { 4 } else { 2 };
                let gap = metrics.space_3;
                let inner_w = (content_w - metrics.space_4 * 2.0).max(240.0);
                let tile_w = (((inner_w - gap * (cols as f32 - 1.0)) / cols as f32) as i32 as f32).max(116.0);
                let tile_h = 92.0;

                for chunk in thumbs.chunks(cols) {
                    ui.row_with(StackLayout::row(gap), |ui| {
                        for (wp, img) in chunk {
                            let selected = self.appearance.wallpaper == wp.id();
                            if draw_wallpaper_tile(ui, wp.id(), wp.name(), img, selected, tile_w, tile_h) {
                                self.appearance.wallpaper = String::from(wp.id());
                                self.custom_wallpaper_error = None;
                                changed = true;
                            }
                        }
                    });
                }

                ui.separator();

                let is_custom = self.appearance.wallpaper.starts_with('/');
                ui.row_with(StackLayout::row(metrics.space_3), |ui| {
                    if let Some((ref path, ref img)) = self.custom_wallpaper_thumb
                        && *path == self.appearance.wallpaper
                    {
                        let thumb_rect = ui.allocate(Size::new(112.0, 66.0));
                        let mut p = ui.painter();
                        p.image(thumb_rect, img);
                        p.stroke_round_rect(
                            thumb_rect,
                            metrics.radius_small,
                            2.0,
                            colors.accent,
                        );
                    }
                    ui.column_with(StackLayout::column(metrics.space_2), |ui| {
                        let label = if is_custom {
                            format!("Custom image: {}", self.appearance.wallpaper)
                        } else {
                            String::from("Own picture: none selected")
                        };
                        ui.label_wrapped(&label, LabelStyle::Secondary);
                        if let Some(ref err) = self.custom_wallpaper_error {
                            ui.label_wrapped(err, LabelStyle::Danger);
                        }
                        ui.row_with(StackLayout::row(metrics.space_2), |ui| {
                            if ui.button("Choose picture...").clicked {
                                self.modal = ActiveModal::WallpaperChooser;
                            }
                            if is_custom && ui.button_styled("Reset to built-in", ButtonStyle::Flat).clicked {
                                self.appearance.wallpaper = String::from(Wallpaper::Strata.id());
                                self.custom_wallpaper_thumb = None;
                                self.custom_wallpaper_error = None;
                                changed = true;
                            }
                        });
                    });
                });
            });
        });

        // 4. Display scale, font size, reduced motion.
        ui.card(|ui| {
            ui.column_with(StackLayout::column(metrics.space_3), |ui| {
                ui.section_title("Scale, text, and motion");

                let mut scale_idx = SCALE_OPTIONS
                    .iter()
                    .enumerate()
                    .min_by(|(_, a), (_, b)| {
                        (**a - self.appearance.scale)
                            .abs()
                            .partial_cmp(&(**b - self.appearance.scale).abs())
                            .unwrap_or(core::cmp::Ordering::Equal)
                    })
                    .map(|(i, _)| i)
                    .unwrap_or(0);
                ui.label_styled("Display scale", LabelStyle::Strong);
                if ui.segmented_control(&SCALE_LABELS, &mut scale_idx).changed {
                    self.appearance.scale = SCALE_OPTIONS[scale_idx];
                    changed = true;
                }

                ui.space(metrics.space_1);

                let mut fs_f32 = self.appearance.font_size as f32;
                let fs_label = format!("Interface font size ({} px)", self.appearance.font_size);
                if ui
                    .slider(
                        &fs_label,
                        &mut fs_f32,
                        MIN_FONT_SIZE as f32,
                        MAX_FONT_SIZE as f32,
                    )
                    .changed
                {
                    let rounded = (fs_f32 + 0.5) as u32;
                    let clamped = rounded.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
                    if clamped != self.appearance.font_size {
                        self.appearance.font_size = clamped;
                        changed = true;
                    }
                }

                ui.space(metrics.space_1);

                if ui
                    .toggle(
                        "Reduce motion and animations",
                        &mut self.appearance.reduce_motion,
                    )
                    .changed
                {
                    changed = true;
                }
            });
        });

        if changed {
            self.save_and_broadcast_appearance();
            self.set_banner(
                format!(
                    "Appearance updated: {} ({}, {}%, {} px).",
                    self.appearance.theme.name(),
                    self.appearance.accent.name(),
                    self.appearance.scale_percent(),
                    self.appearance.font_size,
                ),
                ToastKind::Ok,
            );
        }
    }

    fn draw_theme_preview_card(
        &self,
        ui: &mut Ui<'_>,
        tid: ThemeId,
        width: f32,
        height: f32,
    ) -> bool {
        let metrics = *ui.metrics();
        let active_colors = *ui.colors();
        let fonts = *ui.fonts();
        let selected = self.appearance.theme == tid;
        let preview_theme = Theme::new(tid, self.appearance.accent, 13);
        let pc = preview_theme.colors;

        let rect = ui.allocate(Size::new(width, height));
        let id = ui.make_id(("theme_card", tid.id()));
        let resp = ui.interact(id, rect, true);
        ui.record_widget(id, "theme_card", tid.name(), rect);

        let mut p = ui.painter();
        let border_color = if selected {
            active_colors.accent
        } else if resp.hovered {
            active_colors.line_strong
        } else {
            active_colors.line
        };
        let border_w = if selected { 2.0 } else { metrics.line };

        p.fill_round_rect(rect, metrics.radius_control, active_colors.surface2);

        // Miniature desktop + window inside the upper area of the card.
        let mini = RectF::new(rect.x + 6.0, rect.y + 6.0, rect.w - 12.0, rect.h - 32.0);
        p.fill_round_rect(mini, metrics.radius_small, pc.desktop);

        let win = RectF::new(mini.x + 8.0, mini.y + 7.0, mini.w - 16.0, mini.h - 14.0);
        p.fill_round_rect(win, 4.0, pc.surface);
        p.stroke_round_rect(win, 4.0, 1.0, pc.window_border);

        // Title bar strip.
        let title_h = 11.0;
        let title_r = RectF::new(win.x, win.y, win.w, title_h);
        p.fill_rect(title_r, pc.title_active);
        p.fill_circle(Point::new(win.right() - 6.0, win.y + 5.5), 2.0, pc.danger);
        p.fill_circle(Point::new(win.right() - 13.0, win.y + 5.5), 2.0, pc.warn);

        // Miniature sidebar + active item.
        let sb_w = (win.w * 0.28).max(20.0);
        let sb_r = RectF::new(
            win.x + 1.0,
            win.y + title_h,
            sb_w,
            (win.h - title_h - 1.0).max(8.0),
        );
        p.fill_rect(sb_r, pc.surface2);
        p.fill_round_rect(
            RectF::new(sb_r.x + 3.0, sb_r.y + 4.0, sb_r.w - 6.0, 7.0),
            2.0,
            pc.accent_soft,
        );
        p.fill_round_rect(
            RectF::new(sb_r.x + 3.0, sb_r.y + 14.0, sb_r.w - 10.0, 5.0),
            2.0,
            pc.surface3,
        );

        // Miniature content text bars and accent primary button.
        let cx = sb_r.right() + 6.0;
        let cw = (win.right() - cx - 6.0).max(16.0);
        p.fill_round_rect(RectF::new(cx, sb_r.y + 5.0, cw * 0.65, 4.0), 2.0, pc.text);
        p.fill_round_rect(RectF::new(cx, sb_r.y + 12.0, cw * 0.88, 3.0), 1.5, pc.text2);
        let btn_w = (cw * 0.42).min(30.0);
        p.fill_round_rect(RectF::new(cx, sb_r.y + 20.0, btn_w, 8.0), 2.5, pc.accent);

        // Card footer label + active indicator dot.
        let label_y = rect.bottom() - 21.0;
        let mut style = fonts.label;
        style.color = if selected {
            active_colors.accent_text.premultiplied()
        } else {
            active_colors.text.premultiplied()
        };
        p.text(Point::new(rect.x + 8.0, label_y), tid.name(), style);

        if selected {
            let icon_r = RectF::new(rect.right() - 20.0, rect.bottom() - 22.0, 14.0, 14.0);
            p.icon("check", icon_r, active_colors.accent);
        }

        p.stroke_round_rect(rect, metrics.radius_control, border_w, border_color);
        if ui.is_keyboard_focused(id) {
            ui.draw_focus_ring(rect, metrics.radius_control);
        }
        resp.clicked
    }

    fn draw_accent_swatch(&self, ui: &mut Ui<'_>, accent: Accent) -> bool {
        let metrics = *ui.metrics();
        let colors = *ui.colors();
        let fonts = *ui.fonts();
        let selected = self.appearance.accent == accent;
        let swatch_color = accent.color_in(self.appearance.theme);

        let rect = ui.allocate(Size::new(72.0, 52.0));
        let id = ui.make_id(("accent_swatch", accent.id()));
        let resp = ui.interact(id, rect, true);
        ui.record_widget(id, "accent_swatch", accent.name(), rect);

        let mut st = fonts.caption;
        st.color = if selected {
            colors.accent_text.premultiplied()
        } else {
            colors.text2.premultiplied()
        };
        let tw = ui.measure_text(accent.name(), st).w;
        {
            let mut p = ui.painter();
            if resp.hovered || selected {
                p.fill_round_rect(
                    rect,
                    metrics.radius_control,
                    if selected {
                        colors.accent_soft
                    } else {
                        colors.hover
                    },
                );
            }
            let center = Point::new(rect.x + rect.w * 0.5, rect.y + 18.0);
            p.fill_circle(center, 11.0, swatch_color);
            if selected {
                p.stroke_circle(center, 14.0, 2.0, colors.accent);
            }
            p.text(
                Point::new(rect.x + ((rect.w - tw) * 0.5).max(2.0), rect.y + 34.0),
                accent.name(),
                st,
            );
        }
        if ui.is_keyboard_focused(id) {
            ui.draw_focus_ring(rect, metrics.radius_control);
        }
        resp.clicked
    }

    // =========================================================================
    // Page 2: Network
    // =========================================================================

    fn draw_network_page(&mut self, ui: &mut Ui<'_>, _content_w: f32) {
        let metrics = *ui.metrics();

        // Interfaces card.
        ui.card(|ui| {
            ui.column_with(StackLayout::column(metrics.space_3), |ui| {
                ui.section_title("Network state");
                if let Some(ref err) = self.network.interfaces_error {
                    ui.label_wrapped(err, LabelStyle::Secondary);
                } else if self.network.interfaces.is_empty() {
                    ui.empty_state(
                        "ethernet-off",
                        "No network interfaces found",
                        "Connect an Ethernet cable or check the network service.",
                    );
                } else {
                    for iface in &self.network.interfaces {
                        ui.row_with(StackLayout::row(metrics.space_2), |ui| {
                            ui.label_styled(&iface.name, LabelStyle::Strong);
                            if iface.up {
                                ui.badge("Connected", BadgeTone::Ok);
                            } else {
                                ui.badge("Down", BadgeTone::Neutral);
                            }
                            if iface.link_mbps > 0 {
                                ui.label_styled(
                                    &format!("{} Mbps", iface.link_mbps),
                                    LabelStyle::Secondary,
                                );
                            }
                        });
                        let ip_text = if iface.ip.is_empty() {
                            String::from("No IPv4 address assigned")
                        } else {
                            format!("{}/{}", iface.ip, iface.prefix)
                        };
                        draw_kv_row(ui, "IPv4 address", &ip_text);
                        if !iface.gateway.is_empty() {
                            draw_kv_row(ui, "Gateway", &iface.gateway);
                        }
                        if !iface.dns.is_empty() {
                            draw_kv_row(ui, "DNS servers", &iface.dns.join(", "));
                        }
                        if !iface.mac.is_empty() {
                            draw_kv_row(ui, "Hardware address", &iface.mac);
                        }
                        draw_kv_row(
                            ui,
                            "Traffic",
                            &format!(
                                "Received {}, sent {}",
                                format_bytes(iface.rx_bytes),
                                format_bytes(iface.tx_bytes)
                            ),
                        );
                        ui.separator();
                    }
                }
            });
        });

        // SSH connect address card.
        ui.card(|ui| {
            ui.column_with(StackLayout::column(metrics.space_2), |ui| {
                ui.section_title("Connect from another computer");
                let ssh_cmd = self
                    .network
                    .ssh_command(&self.env.current_user, self.remote.ssh_port);
                ui.label_wrapped(
                    "Use this address to connect over SSH from another device on the same network:",
                    LabelStyle::Secondary,
                );
                ui.row_with(StackLayout::row(metrics.space_2), |ui| {
                    ui.label_styled(&ssh_cmd, LabelStyle::Mono);
                    if ui.button("Copy").clicked {
                        ui.set_clipboard(ssh_cmd.clone());
                        self.set_banner("Copied SSH address to clipboard.", ToastKind::Ok);
                    }
                });
            });
        });

        // Computer name (hostname) card.
        ui.card(|ui| {
            ui.column_with(StackLayout::column(metrics.space_2), |ui| {
                ui.section_title("Computer name");
                let host_err = validate_hostname(&self.hostname_draft).err();
                ui.row_with(StackLayout::row(metrics.space_2), |ui| {
                    ui.text_field_with(
                        "hostname",
                        &mut self.hostname_draft,
                        &TextFieldOptions::default().placeholder("ferrite"),
                    );
                    ui.with_disabled(host_err.is_some(), |ui| {
                        if ui.primary_button("Apply name").clicked {
                            let name = self.hostname_draft.trim().to_string();
                            self.prompt_privileged(
                                "hostname",
                                name.clone(),
                                format!("Change computer name to '{name}'"),
                                None,
                            );
                        }
                    });
                });
                if let Some(err) = host_err {
                    ui.label_wrapped(&err, LabelStyle::Danger);
                }
            });
        });

        // Automatic / Fixed IP configuration card.
        ui.card(|ui| {
            ui.column_with(StackLayout::column(metrics.space_3), |ui| {
                ui.section_title("IPv4 configuration");
                let mut mode_idx = usize::from(self.net_mode_static);
                if ui
                    .segmented_control(&["Automatic (DHCP)", "Fixed (Static)"], &mut mode_idx)
                    .changed
                {
                    self.net_mode_static = mode_idx == 1;
                }

                if self.net_mode_static {
                    ui.label_styled("IPv4 address", LabelStyle::Strong);
                    ui.text_field_with(
                        "static_ip",
                        &mut self.static_ip_draft,
                        &TextFieldOptions::default().placeholder("192.168.1.50"),
                    );
                    ui.label_styled("Subnet prefix length (1-32)", LabelStyle::Strong);
                    ui.text_field_with(
                        "static_prefix",
                        &mut self.static_prefix_draft,
                        &TextFieldOptions::default().placeholder("24"),
                    );
                    ui.label_styled("Default gateway (optional)", LabelStyle::Strong);
                    ui.text_field_with(
                        "static_gw",
                        &mut self.static_gateway_draft,
                        &TextFieldOptions::default().placeholder("192.168.1.1"),
                    );
                    ui.label_styled("DNS servers (comma-separated)", LabelStyle::Strong);
                    ui.text_field_with(
                        "static_dns",
                        &mut self.static_dns_draft,
                        &TextFieldOptions::default().placeholder("1.1.1.1, 8.8.8.8"),
                    );

                    let validation = validate_static_network(
                        &self.static_ip_draft,
                        &self.static_prefix_draft,
                        &self.static_gateway_draft,
                        &self.static_dns_draft,
                    );
                    if let Err(ref err) = validation {
                        ui.label_wrapped(err, LabelStyle::Danger);
                    }
                    ui.with_disabled(validation.is_err(), |ui| {
                        if ui.primary_button("Apply fixed IP").clicked {
                            let val = format!(
                                "{}/{}|{}|{}",
                                self.static_ip_draft.trim(),
                                self.static_prefix_draft.trim(),
                                self.static_gateway_draft.trim(),
                                self.static_dns_draft.trim(),
                            );
                            self.prompt_privileged(
                                "network.static",
                                val,
                                format!(
                                    "Set fixed IPv4 address {}/{}",
                                    self.static_ip_draft.trim(),
                                    self.static_prefix_draft.trim()
                                ),
                                None,
                            );
                        }
                    });
                } else {
                    ui.label_wrapped(
                        "Obtains an IPv4 address, gateway, and DNS servers automatically via DHCP.",
                        LabelStyle::Secondary,
                    );
                    if ui.primary_button("Apply automatic (DHCP)").clicked {
                        self.prompt_privileged(
                            "network.auto",
                            "true",
                            "Switch network to automatic DHCP",
                            None,
                        );
                    }
                }
            });
        });
    }

    // =========================================================================
    // Page 3: Remote access
    // =========================================================================

    fn draw_remote_access_page(&mut self, ui: &mut Ui<'_>) {
        let metrics = *ui.metrics();

        // SSH service card.
        ui.card(|ui| {
            ui.column_with(StackLayout::column(metrics.space_3), |ui| {
                ui.row_with(StackLayout::row(metrics.space_2), |ui| {
                    ui.section_title("SSH server");
                    let tone = service_badge_tone(&self.remote.ssh_service_state);
                    ui.badge(&self.remote.ssh_service_state, tone);
                });

                let ssh_running = self.remote.ssh_service_state == "running";
                let services_unavailable = self.services_error.is_some();
                ui.row_with(StackLayout::row(metrics.space_2), |ui| {
                    ui.with_disabled(services_unavailable, |ui| {
                        if ssh_running {
                            if ui.button("Stop SSH").clicked {
                                self.prompt_privileged(
                                    "service.stop",
                                    "sshd",
                                    "Stop SSH server (sshd)",
                                    None,
                                );
                            }
                            if ui.button("Restart SSH").clicked {
                                self.prompt_privileged(
                                    "service.restart",
                                    "sshd",
                                    "Restart SSH server (sshd)",
                                    None,
                                );
                            }
                        } else if ui.primary_button("Start SSH").clicked {
                            self.prompt_privileged(
                                "service.start",
                                "sshd",
                                "Start SSH server (sshd)",
                                None,
                            );
                        }
                    });
                });

                let mut pw_auth = self.remote.ssh_password_auth;
                if ui
                    .toggle("Allow password login over SSH", &mut pw_auth)
                    .changed
                {
                    let flag = if pw_auth { "true" } else { "false" };
                    let desc = if pw_auth {
                        "Enable SSH password login"
                    } else {
                        "Disable SSH password login (keys only)"
                    };
                    self.prompt_privileged("sshd.password_auth", flag, desc, None);
                }

                let port_valid = self
                    .ssh_port_draft
                    .trim()
                    .parse::<u16>()
                    .is_ok_and(|p| p > 0);
                ui.row_with(StackLayout::row(metrics.space_2), |ui| {
                    ui.label_styled("SSH port", LabelStyle::Strong);
                    ui.text_field_with(
                        "ssh_port",
                        &mut self.ssh_port_draft,
                        &TextFieldOptions::default().placeholder("22"),
                    );
                    ui.with_disabled(!port_valid, |ui| {
                        if ui.button("Apply port").clicked {
                            let port = self.ssh_port_draft.trim().to_string();
                            self.prompt_privileged(
                                "sshd.port",
                                port.clone(),
                                format!("Set SSH listening port to {port}"),
                                None,
                            );
                        }
                    });
                });
                if !port_valid {
                    ui.label_wrapped("SSH port must be between 1 and 65535.", LabelStyle::Danger);
                }

                let ssh_cmd = self
                    .network
                    .ssh_command(&self.remote.current_user, self.remote.ssh_port);
                ui.row_with(StackLayout::row(metrics.space_2), |ui| {
                    ui.label_styled(&ssh_cmd, LabelStyle::Mono);
                    if ui.button("Copy").clicked {
                        ui.set_clipboard(ssh_cmd);
                        self.set_banner("Copied SSH command to clipboard.", ToastKind::Ok);
                    }
                });
            });
        });

        // Authorised SSH keys card (per-user ~/.ssh/authorized_keys, no sudo required).
        ui.card(|ui| {
            ui.column_with(StackLayout::column(metrics.space_3), |ui| {
                ui.section_title("Authorised SSH keys");
                if let Some(ref err) = self.remote.keys_error {
                    ui.label_wrapped(err, LabelStyle::Danger);
                } else if self.remote.authorized_keys.is_empty() {
                    ui.label_wrapped(
                        "No authorised SSH keys yet. Paste an ssh-ed25519 public key below to enable key-based sign-in.",
                        LabelStyle::Secondary,
                    );
                } else {
                    let keys = self.remote.authorized_keys.clone();
                    let mut remove_fp: Option<String> = None;
                    for (idx, entry) in keys.iter().enumerate() {
                        ui.push_id(("ssh_key", idx), |ui| {
                            ui.row_with(StackLayout::row(metrics.space_2), |ui| {
                                ui.badge(&entry.algorithm, BadgeTone::Info);
                                ui.label_styled(&entry.fingerprint, LabelStyle::Mono);
                                if !entry.comment.is_empty() {
                                    ui.label_styled(&entry.comment, LabelStyle::Secondary);
                                }
                                if ui.danger_button("Remove").clicked {
                                    remove_fp = Some(entry.fingerprint.clone());
                                }
                            });
                        });
                    }
                    if let Some(fp) = remove_fp {
                        match remove_authorized_key(&self.env.home, &fp) {
                            Ok(true) => {
                                self.set_banner("Removed authorised SSH key.", ToastKind::Ok);
                                self.request_refresh();
                            }
                            Ok(false) => {
                                self.set_banner("That SSH key was already removed.", ToastKind::Warn);
                            }
                            Err(e) => self.set_banner(e, ToastKind::Danger),
                        }
                    }
                }

                ui.separator();
                ui.label_styled("Add authorised public key", LabelStyle::Strong);
                ui.row_with(StackLayout::row(metrics.space_2), |ui| {
                    ui.text_field_with(
                        "new_ssh_key",
                        &mut self.new_ssh_key_draft,
                        &TextFieldOptions::default()
                            .placeholder("ssh-ed25519 AAAA... user@host"),
                    );
                    if ui.primary_button("Add key").clicked {
                        let raw = self.new_ssh_key_draft.trim().to_string();
                        match add_authorized_key(&self.env.home, &raw) {
                            Ok(added) => {
                                self.new_ssh_key_draft.clear();
                                self.set_banner(
                                    format!("Added SSH key ({}).", added.fingerprint),
                                    ToastKind::Ok,
                                );
                                self.request_refresh();
                            }
                            Err(e) => self.set_banner(e, ToastKind::Danger),
                        }
                    }
                });
            });
        });

        // Remote desktop (VNC) card.
        ui.card(|ui| {
            ui.column_with(StackLayout::column(metrics.space_3), |ui| {
                ui.row_with(StackLayout::row(metrics.space_2), |ui| {
                    ui.section_title("Remote desktop (VNC)");
                    let tone = service_badge_tone(&self.remote.remoted_service_state);
                    ui.badge(&self.remote.remoted_service_state, tone);
                });

                let vnc_running = self.remote.remoted_service_state == "running";
                let vnc_services_unavailable = self.services_error.is_some();
                ui.row_with(StackLayout::row(metrics.space_2), |ui| {
                    ui.with_disabled(vnc_services_unavailable, |ui| {
                        if vnc_running {
                            if ui.button("Stop remote desktop").clicked {
                                self.prompt_privileged(
                                    "service.stop",
                                    "remoted",
                                    "Stop remote desktop service (remoted)",
                                    None,
                                );
                            }
                        } else if ui.primary_button("Start remote desktop").clicked {
                            self.prompt_privileged(
                                "service.start",
                                "remoted",
                                "Start remote desktop service (remoted)",
                                None,
                            );
                        }
                    });
                });

                let vnc_port_ok = self
                    .remoted_port_draft
                    .trim()
                    .parse::<u16>()
                    .is_ok_and(|p| p >= 5900);
                ui.row_with(StackLayout::row(metrics.space_2), |ui| {
                    ui.label_styled("VNC port", LabelStyle::Strong);
                    ui.text_field_with(
                        "vnc_port",
                        &mut self.remoted_port_draft,
                        &TextFieldOptions::default().placeholder("5900"),
                    );
                    ui.with_disabled(!vnc_port_ok, |ui| {
                        if ui.button("Apply port").clicked {
                            let port = self.remoted_port_draft.trim().to_string();
                            self.prompt_privileged(
                                "remoted.port",
                                port.clone(),
                                format!("Set remote desktop port to {port}"),
                                None,
                            );
                        }
                    });
                });
                if !vnc_port_ok {
                    ui.label_wrapped(
                        "Remote desktop port must be between 5900 and 65535.",
                        LabelStyle::Danger,
                    );
                }

                let vnc_cmd = self.remote.vnc_connect_command();
                let tunnel_cmd = self.remote.vnc_tunnel_command();
                if self.remote.remoted_is_loopback() {
                    ui.label_styled(
                        "Step 1: Open encrypted SSH tunnel (loopback only)",
                        LabelStyle::Strong,
                    );
                    ui.row_with(StackLayout::row(metrics.space_2), |ui| {
                        ui.label_styled(&tunnel_cmd, LabelStyle::Mono);
                        if ui.button("Copy tunnel").clicked {
                            ui.set_clipboard(tunnel_cmd);
                            self.set_banner(
                                "Copied SSH tunnel command to clipboard.",
                                ToastKind::Ok,
                            );
                        }
                    });
                    ui.label_styled(
                        "Step 2: Connect VNC viewer through tunnel",
                        LabelStyle::Strong,
                    );
                    ui.row_with(StackLayout::row(metrics.space_2), |ui| {
                        ui.label_styled(&vnc_cmd, LabelStyle::Mono);
                        if ui.button("Copy VNC command").clicked {
                            ui.set_clipboard(vnc_cmd);
                            self.set_banner("Copied VNC command to clipboard.", ToastKind::Ok);
                        }
                    });
                } else {
                    ui.label_styled("Direct VNC connection", LabelStyle::Strong);
                    ui.row_with(StackLayout::row(metrics.space_2), |ui| {
                        ui.label_styled(&vnc_cmd, LabelStyle::Mono);
                        if ui.button("Copy direct").clicked {
                            ui.set_clipboard(vnc_cmd);
                            self.set_banner("Copied VNC command to clipboard.", ToastKind::Ok);
                        }
                    });
                    ui.label_styled("Encrypted SSH tunnel (recommended)", LabelStyle::Strong);
                    ui.row_with(StackLayout::row(metrics.space_2), |ui| {
                        ui.label_styled(&tunnel_cmd, LabelStyle::Mono);
                        if ui.button("Copy tunnel").clicked {
                            ui.set_clipboard(tunnel_cmd);
                            self.set_banner(
                                "Copied SSH tunnel command to clipboard.",
                                ToastKind::Ok,
                            );
                        }
                    });
                }
            });
        });
    }

    // =========================================================================
    // Page 4: Users
    // =========================================================================

    fn draw_users_page(&mut self, ui: &mut Ui<'_>) {
        let metrics = *ui.metrics();

        let users_list = match &self.users {
            Ok(list) => list.clone(),
            Err(err) => {
                ui.card(|ui| {
                    ui.empty_state("users", "User accounts unavailable", err);
                });
                return;
            }
        };

        // Current user card.
        if let Some(me) = users_list.iter().find(|u| u.is_current) {
            ui.card(|ui| {
                ui.column_with(StackLayout::column(metrics.space_2), |ui| {
                    ui.row_with(StackLayout::row(metrics.space_2), |ui| {
                        ui.section_title("Your account");
                        ui.badge(&me.name, BadgeTone::Accent);
                        if me.is_admin {
                            ui.badge("Administrator", BadgeTone::Copper);
                        }
                    });
                    draw_kv_row(ui, "Home folder", &me.home);
                    draw_kv_row(ui, "Shell", &me.shell);
                    let my_full_valid = fe_users::valid_full_name(self.my_fullname_draft.trim());
                    ui.row_with(StackLayout::row(metrics.space_2), |ui| {
                        ui.text_field_with(
                            "my_fullname",
                            &mut self.my_fullname_draft,
                            &TextFieldOptions::default().placeholder("Full name"),
                        );
                        ui.with_disabled(!my_full_valid, |ui| {
                            if ui.button("Update full name").clicked {
                                let val = format!("{}|{}", me.name, self.my_fullname_draft.trim());
                                self.prompt_privileged(
                                    "user.fullname",
                                    val,
                                    format!("Update full name for '{}'", me.name),
                                    None,
                                );
                            }
                        });
                        if ui.primary_button("Change password").clicked {
                            self.modal.zero_secrets();
                            self.modal = ActiveModal::ChangePassword {
                                username: me.name.clone(),
                                new_pw: String::new(),
                                confirm_pw: String::new(),
                                error: None,
                                focus_pending: true,
                            };
                        }
                    });
                    if !my_full_valid {
                        ui.label_wrapped(
                            "Full name cannot contain colons or control characters.",
                            LabelStyle::Danger,
                        );
                    }
                });
            });
        }

        // All user accounts list.
        ui.card(|ui| {
            ui.column_with(StackLayout::column(metrics.space_2), |ui| {
                ui.section_title("All accounts");
                let admin_count = users_list
                    .iter()
                    .filter(|u| u.uid >= 1000 && u.is_admin)
                    .count();
                if users_list.is_empty() {
                    ui.label_wrapped("No accounts found in /etc/passwd.", LabelStyle::Secondary);
                } else {
                    for (idx, user) in users_list.iter().enumerate() {
                        ui.push_id(("user_row", idx), |ui| {
                            ui.row_with(StackLayout::row(metrics.space_2), |ui| {
                                let title = if user.full_name.is_empty() {
                                    user.name.clone()
                                } else {
                                    format!("{} ({})", user.full_name, user.name)
                                };
                                ui.label_styled(&title, LabelStyle::Strong);
                                ui.label_styled(
                                    &format!("UID {}", user.uid),
                                    LabelStyle::Secondary,
                                );
                                if user.is_admin {
                                    ui.badge("Admin", BadgeTone::Copper);
                                }
                                ui.badge(&user.password_state, BadgeTone::Neutral);
                            });

                            ui.row_with(StackLayout::row(metrics.space_2), |ui| {
                                if ui.button("Password").clicked {
                                    self.modal.zero_secrets();
                                    self.modal = ActiveModal::ChangePassword {
                                        username: user.name.clone(),
                                        new_pw: String::new(),
                                        confirm_pw: String::new(),
                                        error: None,
                                        focus_pending: true,
                                    };
                                }
                                let can_toggle_admin =
                                    user.name != "root" && (!user.is_admin || admin_count > 1);
                                ui.with_disabled(!can_toggle_admin, |ui| {
                                    let lbl = if user.is_admin {
                                        "Remove admin"
                                    } else {
                                        "Make admin"
                                    };
                                    if ui.button(lbl).clicked {
                                        let next = !user.is_admin;
                                        self.prompt_privileged(
                                            "user.admin",
                                            format!("{}|{}", user.name, next),
                                            if next {
                                                format!(
                                                    "Grant administrator rights to '{}'",
                                                    user.name
                                                )
                                            } else {
                                                format!(
                                                    "Remove administrator rights from '{}'",
                                                    user.name
                                                )
                                            },
                                            None,
                                        );
                                    }
                                });
                                let can_remove = user.name != "root"
                                    && !user.is_current
                                    && (!user.is_admin || admin_count > 1);
                                ui.with_disabled(!can_remove, |ui| {
                                    if ui.danger_button("Remove").clicked {
                                        self.modal.zero_secrets();
                                        self.modal = ActiveModal::ConfirmRemoveUser {
                                            username: user.name.clone(),
                                        };
                                    }
                                });
                            });
                            ui.separator();
                        });
                    }
                }
            });
        });

        // Add user account card.
        ui.card(|ui| {
            ui.column_with(StackLayout::column(metrics.space_2), |ui| {
                ui.section_title("Add account");
                ui.text_field_with(
                    "new_user_name",
                    &mut self.new_user_name,
                    &TextFieldOptions::default().placeholder("Username (lowercase letters, digits)"),
                );
                ui.text_field_with(
                    "new_user_full",
                    &mut self.new_user_full,
                    &TextFieldOptions::default().placeholder("Full name (optional)"),
                );
                ui.text_field_with(
                    "new_user_pw",
                    &mut self.new_user_pw,
                    &TextFieldOptions::default()
                        .placeholder("Password (at least 4 characters)")
                        .password(true),
                );
                ui.text_field_with(
                    "new_user_pw_confirm",
                    &mut self.new_user_pw_confirm,
                    &TextFieldOptions::default()
                        .placeholder("Confirm password")
                        .password(true),
                );
                ui.checkbox("Administrator account (can use sudo)", &mut self.new_user_admin);

                let uname = self.new_user_name.trim();
                let form_error = if uname.is_empty() {
                    Some("Enter a username for the new account.")
                } else if !fe_users::valid_name(uname) {
                    Some("Username must start with a lowercase letter and use only letters, digits, '-' or '_'.")
                } else if !fe_users::valid_full_name(self.new_user_full.trim()) {
                    Some("Full name cannot contain colons or control characters.")
                } else if self.new_user_pw.len() < 4 {
                    Some("Password must be at least 4 characters long.")
                } else if !valid_secret_bytes(self.new_user_pw.as_bytes()) {
                    Some("Password cannot contain line breaks or NUL bytes.")
                } else if self.new_user_pw != self.new_user_pw_confirm {
                    Some("Passwords do not match.")
                } else {
                    None
                };

                if let Some(err) = form_error
                    && (!self.new_user_name.is_empty() || !self.new_user_pw.is_empty())
                {
                    ui.label_wrapped(err, LabelStyle::Danger);
                }

                ui.with_disabled(form_error.is_some(), |ui| {
                    if ui.primary_button("Add user").clicked {
                        let spec = format!(
                            "{}|{}|{}",
                            self.new_user_name.trim(),
                            self.new_user_admin,
                            self.new_user_full.trim()
                        );
                        let desc = format!("Create user account '{}'", self.new_user_name.trim());
                        let pw_bytes = self.new_user_pw.as_bytes().to_vec();
                        zero_string(&mut self.new_user_pw);
                        zero_string(&mut self.new_user_pw_confirm);
                        self.new_user_name.clear();
                        self.new_user_full.clear();
                        self.new_user_admin = false;
                        self.prompt_privileged("user.add", spec, desc, Some(pw_bytes));
                    }
                });
            });
        });
    }

    // =========================================================================
    // Page 5: Date and time
    // =========================================================================

    fn draw_datetime_page(&mut self, ui: &mut Ui<'_>) {
        let metrics = *ui.metrics();

        // Live clock preview + 24-hour preference.
        ui.card(|ui| {
            ui.column_with(StackLayout::column(metrics.space_2), |ui| {
                ui.section_title("Current time");
                let offset = timezone_offset_mins(&self.datetime.timezone);
                let elapsed_secs = self
                    .datetime_refreshed_at
                    .map_or(0, |since| since.elapsed().as_secs());
                let live_utc = self.datetime.utc_seconds.saturating_add(elapsed_secs);
                let (date_str, time_str) =
                    format_datetime(live_utc, offset, self.appearance.clock_24h);
                ui.label_styled(&time_str, LabelStyle::PageTitle);
                ui.label_styled(
                    &format!("{}  ({})", date_str, self.datetime.timezone),
                    LabelStyle::Secondary,
                );
                if matches!(self.backend, SettingsBackend::Live(_)) {
                    ui.request_repaint_after(Duration::from_secs(1));
                }
                if ui
                    .toggle("Use 24-hour clock", &mut self.appearance.clock_24h)
                    .changed
                {
                    self.save_and_broadcast_appearance();
                    self.set_banner(
                        if self.appearance.clock_24h {
                            "Clock switched to 24-hour format."
                        } else {
                            "Clock switched to 12-hour format."
                        },
                        ToastKind::Ok,
                    );
                }
            });
        });

        // Automatic NTP + manual clock.
        ui.card(|ui| {
            ui.column_with(StackLayout::column(metrics.space_3), |ui| {
                ui.section_title("Synchronisation");
                let mut ntp = self.datetime.ntp_enabled;
                if ui
                    .toggle("Set time automatically over the network (NTP)", &mut ntp)
                    .changed
                {
                    self.prompt_privileged(
                        "ntp.enabled",
                        if ntp { "true" } else { "false" },
                        if ntp {
                            "Enable automatic network time"
                        } else {
                            "Disable automatic network time"
                        },
                        None,
                    );
                }
                draw_kv_row(ui, "Time servers", &self.datetime.ntp_servers);

                ui.separator();
                ui.label_styled("Set date and time manually (UTC)", LabelStyle::Strong);
                let dt_err = parse_datetime_utc(&self.manual_dt_draft).err();
                ui.row_with(StackLayout::row(metrics.space_2), |ui| {
                    ui.text_field_with(
                        "manual_dt",
                        &mut self.manual_dt_draft,
                        &TextFieldOptions::default().placeholder("YYYY-MM-DD HH:MM:SS"),
                    );
                    ui.with_disabled(dt_err.is_some(), |ui| {
                        if ui.button("Set clock").clicked {
                            let val = self.manual_dt_draft.trim().to_string();
                            self.prompt_privileged(
                                "datetime",
                                val.clone(),
                                format!("Set system clock to {val} UTC"),
                                None,
                            );
                        }
                    });
                });
                if let Some(err) = dt_err {
                    ui.label_wrapped(&err, LabelStyle::Danger);
                }
            });
        });

        // Time zone search card.
        ui.card(|ui| {
            ui.column_with(StackLayout::column(metrics.space_2), |ui| {
                ui.section_title("Time zone");
                ui.text_field_with(
                    "tz_search",
                    &mut self.tz_search,
                    &TextFieldOptions::default()
                        .placeholder("Search city, region, or UTC offset...")
                        .icon("search")
                        .clear_button(true),
                );
                let matches = search_timezones(&self.tz_search);
                if matches.is_empty() {
                    ui.label_wrapped("No matching time zones.", LabelStyle::Secondary);
                } else {
                    let list_id = ui.make_id("tz_list_scroll");
                    let avail_w = ui.available_size().w.max(240.0);
                    ui.scroll_area(list_id, Size::new(avail_w, 180.0), |ui| {
                        ui.column_with(StackLayout::column(2.0), |ui| {
                            for tz in &matches {
                                let selected = self.selected_tz == tz.name;
                                let label = format!("{}  ({})", tz.name, tz.offset_label());
                                if ui.list_item(&label, Some("clock"), selected).clicked {
                                    self.selected_tz = String::from(tz.name);
                                }
                            }
                        });
                    });
                }

                ui.row_with(StackLayout::row(metrics.space_2), |ui| {
                    ui.label_styled(
                        &format!("Selected: {}", self.selected_tz),
                        LabelStyle::Secondary,
                    );
                    let changed_tz = self.selected_tz != self.datetime.timezone;
                    ui.with_disabled(!changed_tz, |ui| {
                        if ui.primary_button("Apply time zone").clicked {
                            let tz = self.selected_tz.clone();
                            self.prompt_privileged(
                                "timezone",
                                tz.clone(),
                                format!("Set time zone to {tz}"),
                                None,
                            );
                        }
                    });
                });
            });
        });
    }

    // =========================================================================
    // Page 6: Keyboard and mouse
    // =========================================================================

    fn draw_keyboard_mouse_page(&mut self, ui: &mut Ui<'_>) {
        let metrics = *ui.metrics();
        let mut prefs_changed = false;
        let mut layout_changed = false;

        // Keyboard layout & test field card.
        ui.card(|ui| {
            ui.column_with(StackLayout::column(metrics.space_3), |ui| {
                ui.section_title("Keyboard layout");
                let mut selected_idx = Layout::ALL
                    .iter()
                    .position(|l| l.name().eq_ignore_ascii_case(&self.input_prefs.layout))
                    .unwrap_or(0);
                let titles: Vec<&str> = Layout::ALL.iter().map(|l| l.title()).collect();
                let combo_resp = ui.combo_box("Layout", &titles, &mut selected_idx);
                if ui.is_focused(combo_resp.id) {
                    self.text_field_focused_cur = true;
                }
                if combo_resp.changed {
                    self.input_prefs.layout = String::from(Layout::ALL[selected_idx].name());
                    prefs_changed = true;
                    layout_changed = true;
                }

                ui.row_with(StackLayout::row(metrics.space_2), |ui| {
                    if ui.button("Set as system default").clicked {
                        let chosen = Layout::ALL[selected_idx];
                        self.prompt_privileged(
                            "keyboard.layout",
                            chosen.name(),
                            format!("Set system default keyboard layout to {}", chosen.title()),
                            None,
                        );
                    }
                });

                ui.separator();
                ui.label_styled("Test your keyboard", LabelStyle::Strong);
                ui.text_field_with(
                    "keyboard_test",
                    &mut self.keyboard_test_text,
                    &TextFieldOptions::default()
                        .placeholder("Type here to verify keys, symbols, and accents...")
                        .clear_button(true),
                );
            });
        });

        // Key repeat card.
        ui.card(|ui| {
            ui.column_with(StackLayout::column(metrics.space_3), |ui| {
                ui.section_title("Key repeat");
                let mut delay = self.input_prefs.repeat_delay_ms as f32;
                let delay_label = format!("Repeat delay ({} ms)", self.input_prefs.repeat_delay_ms);
                if ui.slider(&delay_label, &mut delay, 150.0, 1000.0).changed {
                    let next = ((delay / 10.0 + 0.5) as u32 * 10).clamp(150, 1000);
                    if next != self.input_prefs.repeat_delay_ms {
                        self.input_prefs.repeat_delay_ms = next;
                        prefs_changed = true;
                    }
                }

                let mut rate = self.input_prefs.repeat_rate_cps as f32;
                let rate_label = format!(
                    "Repeat rate ({} chars/sec)",
                    self.input_prefs.repeat_rate_cps
                );
                if ui.slider(&rate_label, &mut rate, 5.0, 60.0).changed {
                    let next = (rate + 0.5) as u32;
                    let next = next.clamp(5, 60);
                    if next != self.input_prefs.repeat_rate_cps {
                        self.input_prefs.repeat_rate_cps = next;
                        prefs_changed = true;
                    }
                }
            });
        });

        // Pointer & scrolling card.
        ui.card(|ui| {
            ui.column_with(StackLayout::column(metrics.space_3), |ui| {
                ui.section_title("Mouse and pointer");
                let mut speed = self.input_prefs.pointer_speed;
                let speed_label = format!("Pointer speed ({:.2}x)", self.input_prefs.pointer_speed);
                if ui
                    .slider(
                        &speed_label,
                        &mut speed,
                        MIN_POINTER_SPEED,
                        MAX_POINTER_SPEED,
                    )
                    .changed
                {
                    let quantized = ((speed * 20.0 + 0.5) as i32) as f32 / 20.0;
                    if (quantized - self.input_prefs.pointer_speed).abs() >= 0.01 {
                        self.input_prefs.pointer_speed =
                            quantized.clamp(MIN_POINTER_SPEED, MAX_POINTER_SPEED);
                        prefs_changed = true;
                    }
                }

                if ui
                    .toggle("Natural scrolling", &mut self.input_prefs.natural_scroll)
                    .changed
                {
                    prefs_changed = true;
                }
            });
        });

        if prefs_changed {
            self.save_and_broadcast_input(layout_changed);
            if layout_changed {
                self.set_banner(
                    format!("Keyboard layout switched to '{}'.", self.input_prefs.layout),
                    ToastKind::Ok,
                );
            }
        }
    }

    // =========================================================================
    // Page 7: Storage
    // =========================================================================

    fn draw_storage_page(&mut self, ui: &mut Ui<'_>) {
        let metrics = *ui.metrics();

        // Mounted disks card.
        ui.card(|ui| {
            ui.column_with(StackLayout::column(metrics.space_3), |ui| {
                ui.section_title("Disks and partitions");
                if self.mounts.is_empty() {
                    ui.empty_state(
                        "disk",
                        "Disk information unavailable",
                        "Could not read mounted filesystem statistics on this system.",
                    );
                } else {
                    for mount in &self.mounts {
                        ui.row_with(StackLayout::row(metrics.space_2), |ui| {
                            ui.label_styled(&mount.mount_point, LabelStyle::Strong);
                            ui.badge(&mount.fs_type, BadgeTone::Info);
                            if mount.read_only {
                                ui.badge("Read-only", BadgeTone::Warn);
                            }
                        });
                        if mount.total_bytes > 0 {
                            let frac = mount.used_fraction();
                            ui.progress_bar(frac);
                            let pct = (frac * 100.0 + 0.5) as u32;
                            ui.label_styled(
                                &format!(
                                    "{} used of {} ({}% full, {} free)",
                                    format_bytes(mount.used_bytes()),
                                    format_bytes(mount.total_bytes),
                                    pct,
                                    format_bytes(mount.free_bytes)
                                ),
                                LabelStyle::Secondary,
                            );
                        } else {
                            ui.label_styled(
                                "Capacity statistics unavailable for this mount.",
                                LabelStyle::Secondary,
                            );
                        }
                        ui.separator();
                    }
                }
            });
        });

        // Space breakdown card.
        ui.card(|ui| {
            ui.column_with(StackLayout::column(metrics.space_3), |ui| {
                ui.row_with(StackLayout::row(metrics.space_2), |ui| {
                    ui.section_title("What uses space");
                    ui.with_disabled(self.storage_scanning, |ui| {
                        if ui.button("Scan now").clicked {
                            self.request_storage_scan();
                        }
                    });
                    if self.storage_scanning {
                        ui.spinner();
                    }
                });

                if self.storage_scanning && self.storage_usage.is_empty() {
                    ui.label_wrapped("Scanning folders in the background...", LabelStyle::Secondary);
                } else if self.storage_usage.is_empty() {
                    ui.label_wrapped(
                        "Click 'Scan now' to measure disk space used by home, logs, and temporary folders.",
                        LabelStyle::Secondary,
                    );
                } else {
                    let max_bytes = self
                        .storage_usage
                        .iter()
                        .map(|i| i.bytes)
                        .max()
                        .unwrap_or(1)
                        .max(1);
                    for item in &self.storage_usage {
                        let suffix = if item.truncated { " (partial)" } else { "" };
                        ui.row_with(StackLayout::row(metrics.space_2), |ui| {
                            ui.label_styled(&item.label, LabelStyle::Strong);
                            ui.label_styled(&item.path, LabelStyle::Mono);
                            ui.label_styled(
                                &format!("{}{suffix}", format_bytes(item.bytes)),
                                LabelStyle::Secondary,
                            );
                        });
                        let frac = (item.bytes as f64 / max_bytes as f64) as f32;
                        ui.progress_bar(frac);
                    }
                }
            });
        });
    }

    // =========================================================================
    // Page 8: Services
    // =========================================================================

    fn draw_services_page(&mut self, ui: &mut Ui<'_>) {
        let metrics = *ui.metrics();

        ui.card(|ui| {
            ui.column_with(StackLayout::column(metrics.space_2), |ui| {
                ui.section_title("System services");
                let init_offline = self.services_error.is_some();
                if let Some(ref err) = self.services_error {
                    if self.services.is_empty() {
                        ui.empty_state("server", "Service supervisor unavailable", err);
                    } else {
                        ui.label_wrapped(err, LabelStyle::Warn);
                    }
                } else if self.services.is_empty() {
                    ui.empty_state(
                        "server",
                        "No managed services reported",
                        "The system supervisor returned an empty service list.",
                    );
                }
                if !self.services.is_empty() {
                    let list = self.services.clone();
                    for (idx, svc) in list.iter().enumerate() {
                        ui.push_id(("svc_row", idx), |ui| {
                            ui.row_with(StackLayout::row(metrics.space_2), |ui| {
                                ui.label_styled(&svc.name, LabelStyle::Strong);
                                ui.badge(&svc.state, service_badge_tone(&svc.state));
                                if !svc.detail.is_empty() {
                                    ui.label_styled(&svc.detail, LabelStyle::Secondary);
                                }
                            });
                            ui.row_with(StackLayout::row(metrics.space_2), |ui| {
                                let running = svc.state == "running";
                                ui.with_disabled(init_offline, |ui| {
                                    if !running && ui.primary_button("Start").clicked {
                                        self.prompt_privileged(
                                            "service.start",
                                            svc.name.clone(),
                                            format!("Start service '{}'", svc.name),
                                            None,
                                        );
                                    }
                                    if running && ui.button("Stop").clicked {
                                        self.prompt_privileged(
                                            "service.stop",
                                            svc.name.clone(),
                                            format!("Stop service '{}'", svc.name),
                                            None,
                                        );
                                    }
                                    if ui.button("Restart").clicked {
                                        self.prompt_privileged(
                                            "service.restart",
                                            svc.name.clone(),
                                            format!("Restart service '{}'", svc.name),
                                            None,
                                        );
                                    }
                                });
                                if ui.button_styled("Log", ButtonStyle::Flat).clicked {
                                    self.request_service_log(svc.name.clone());
                                }
                            });
                            ui.separator();
                        });
                    }
                }
            });
        });

        // Service log card.
        if let Some(ref svc_name) = self.selected_service_log.clone() {
            ui.card(|ui| {
                ui.column_with(StackLayout::column(metrics.space_2), |ui| {
                    ui.row_with(StackLayout::row(metrics.space_2), |ui| {
                        ui.section_title(&format!("Log: {svc_name}"));
                        if ui.button("Reload log").clicked {
                            self.request_service_log(svc_name.clone());
                        }
                        if self.service_log_loading {
                            ui.spinner();
                        }
                    });
                    match &self.service_log_text {
                        None => {
                            ui.label_styled("Loading log...", LabelStyle::Secondary);
                        }
                        Some(Err(err)) => {
                            ui.label_wrapped(err, LabelStyle::Danger);
                        }
                        Some(Ok(text)) => {
                            let avail_w = ui.available_size().w.max(240.0);
                            let log_scroll_id = ui.make_id(("svc_log_scroll", svc_name.as_str()));
                            ui.scroll_area(log_scroll_id, Size::new(avail_w, 180.0), |ui| {
                                ui.label_wrapped(text, LabelStyle::Mono);
                            });
                        }
                    }
                });
            });
        }
    }

    // =========================================================================
    // Page 9: About
    // =========================================================================

    fn draw_about_page(&mut self, ui: &mut Ui<'_>) {
        let metrics = *ui.metrics();

        // Hero brand + OS version card.
        ui.card(|ui| {
            ui.column_with(StackLayout::column(metrics.space_2), |ui| {
                if let Some(logo) = self.visual_cache.as_ref().and_then(|c| c.logo.clone()) {
                    let rect = ui.allocate(Size::new(220.0, 64.0));
                    ui.painter().image(rect, &logo);
                }
                ui.row_with(StackLayout::row(metrics.space_2), |ui| {
                    ui.label_styled(
                        &format!("{} {}", self.about.os_name, self.about.os_release),
                        LabelStyle::SectionTitle,
                    );
                    if self.about.emulated {
                        ui.badge("Emulated", BadgeTone::Info);
                    } else {
                        ui.badge("Hardware", BadgeTone::Ok);
                    }
                });
                ui.label_wrapped(
                    &format!("{} ({})", self.about.os_version, self.about.machine),
                    LabelStyle::Secondary,
                );
            });
        });

        // Hardware & system summary card.
        ui.card(|ui| {
            ui.column_with(StackLayout::column(metrics.space_2), |ui| {
                ui.section_title("Hardware and system");
                draw_kv_row(ui, "Model", &self.about.model);
                draw_kv_row(ui, "Computer name", &self.about.hostname);

                let cpu_str = if self.about.cpus > 0 && self.about.cpu_hz > 0 {
                    format!(
                        "{} cores at {} MHz",
                        self.about.cpus,
                        self.about.cpu_hz / 1_000_000
                    )
                } else if self.about.cpus > 0 {
                    format!("{} cores", self.about.cpus)
                } else {
                    String::from("Unavailable")
                };
                draw_kv_row(ui, "Processor", &cpu_str);

                let mem_str = if self.about.mem_total > 0 {
                    let used = self.about.mem_total.saturating_sub(self.about.mem_free);
                    format!(
                        "{} used of {} (kernel {})",
                        format_bytes(used),
                        format_bytes(self.about.mem_total),
                        format_bytes(self.about.mem_kernel)
                    )
                } else {
                    String::from("Unavailable")
                };
                draw_kv_row(ui, "Memory", &mem_str);

                let temp_str = if self.about.temp_milli_c > 0 {
                    let whole = self.about.temp_milli_c / 1000;
                    let tenths = (self.about.temp_milli_c % 1000) / 100;
                    format!("{whole}.{tenths} C")
                } else {
                    String::from("Unavailable")
                };
                draw_kv_row(ui, "Temperature", &temp_str);

                let up_str = if self.about.uptime_ns > 0 {
                    format_uptime(self.about.uptime_ns)
                } else {
                    String::from("Unavailable")
                };
                draw_kv_row(ui, "Uptime", &up_str);

                if let Some(ref err) = self.about.sysinfo_error {
                    ui.space(metrics.space_1);
                    ui.label_wrapped(err, LabelStyle::Secondary);
                }
            });
        });

        // Licences of fonts and libraries card.
        ui.card(|ui| {
            ui.column_with(StackLayout::column(metrics.space_2), |ui| {
                ui.section_title("Licences of fonts and libraries");
                for (name, licence, detail) in LICENCES {
                    ui.row_with(StackLayout::row(metrics.space_2), |ui| {
                        ui.label_styled(name, LabelStyle::Strong);
                        ui.badge(licence, BadgeTone::Neutral);
                    });
                    ui.label_wrapped(detail, LabelStyle::Secondary);
                }
            });
        });
    }

    // =========================================================================
    // Modal dialogs
    // =========================================================================

    fn draw_modals(&mut self, ui: &mut Ui<'_>) {
        let metrics = *ui.metrics();

        // Wallpaper file chooser renders its own modal dialog directly.
        if matches!(self.modal, ActiveModal::WallpaperChooser) {
            match ui.file_chooser(FileChooserMode::OpenFile, &mut self.wallpaper_picker_path) {
                FileChooserResult::Pending => {}
                FileChooserResult::Cancelled => {
                    self.modal = ActiveModal::None;
                }
                FileChooserResult::Selected(chosen) => {
                    self.modal = ActiveModal::None;
                    if !is_valid_wallpaper_value(&chosen) {
                        self.set_banner(
                            "Wallpaper path is too long or contains invalid control characters.",
                            ToastKind::Danger,
                        );
                    } else {
                        self.appearance.wallpaper = chosen.trim().to_string();
                        self.save_and_broadcast_appearance();
                        self.request_wallpaper_preview(self.appearance.wallpaper.clone());
                        self.set_banner("Updated desktop wallpaper.", ToastKind::Ok);
                    }
                }
            }
            return;
        }

        // Administrator sudo password prompt.
        if let ActiveModal::SudoPrompt { .. } = &self.modal {
            let mut action: Option<bool> = None; // Some(true)=submit, Some(false)=cancel
            let spec = DialogSpec {
                id: ui.make_id("sudo_prompt_dialog"),
                title: String::from("Administrator password required"),
                size: Size::new(430.0, 224.0),
                modal: true,
                native_window: false,
            };
            if let ActiveModal::SudoPrompt {
                pending,
                password,
                error,
                focus_pending,
            } = &mut self.modal
            {
                let desc = pending.description.clone();
                ui.dialog(spec, |ui| {
                    ui.column_with(StackLayout::column(metrics.space_3), |ui| {
                        ui.label_wrapped(&desc, LabelStyle::Body);
                        ui.label_wrapped(
                            "Enter your password to apply this system-wide change via sudo.",
                            LabelStyle::Secondary,
                        );
                        let pw_resp = ui.text_field_with(
                            "sudo_pw_field",
                            password,
                            &TextFieldOptions::default()
                                .placeholder("Password")
                                .password(true),
                        );
                        if *focus_pending {
                            ui.request_focus(pw_resp.id);
                            *focus_pending = false;
                        }
                        if let Some(err) = error.as_deref() {
                            ui.label_wrapped(err, LabelStyle::Danger);
                        }
                        ui.row_with(StackLayout::row(metrics.space_2), |ui| {
                            let auth_resp = ui.primary_button("Authenticate");
                            let cancel_resp = ui.button("Cancel");
                            let enter_submit = (ui.key_pressed(KEY_ENTER)
                                || ui.key_pressed(KEY_KPENTER))
                                && ui.focused_id() != Some(cancel_resp.id);
                            if auth_resp.clicked || enter_submit {
                                if password.is_empty() {
                                    *error = Some(String::from("Please enter your password."));
                                } else if !valid_secret_bytes(password.as_bytes()) {
                                    *error = Some(String::from(
                                        "Password cannot contain line breaks or NUL bytes.",
                                    ));
                                } else {
                                    action = Some(true);
                                }
                            }
                            if cancel_resp.clicked || ui.key_pressed(KEY_ESC) {
                                action = Some(false);
                            }
                        });
                    });
                });
            }
            match action {
                Some(true) => {
                    let mut old = core::mem::replace(&mut self.modal, ActiveModal::None);
                    if let ActiveModal::SudoPrompt {
                        pending, password, ..
                    } = &mut old
                    {
                        let taken = PendingPrivileged {
                            key: core::mem::take(&mut pending.key),
                            value: core::mem::take(&mut pending.value),
                            description: core::mem::take(&mut pending.description),
                            secret_stdin: pending.secret_stdin.take(),
                        };
                        let pw_bytes = password.as_bytes().to_vec();
                        zero_string(password);
                        drop(old);
                        self.execute_privileged(taken, pw_bytes);
                    }
                }
                Some(false) => {
                    self.modal.zero_secrets();
                    self.modal = ActiveModal::None;
                }
                None => {}
            }
            return;
        }

        // Change user password dialog.
        if let ActiveModal::ChangePassword { .. } = &self.modal {
            let mut proceed: Option<(String, Vec<u8>)> = None;
            let mut cancel = false;
            let spec = DialogSpec {
                id: ui.make_id("change_pw_dialog"),
                title: String::from("Change password"),
                size: Size::new(430.0, 250.0),
                modal: true,
                native_window: false,
            };
            if let ActiveModal::ChangePassword {
                username,
                new_pw,
                confirm_pw,
                error,
                focus_pending,
            } = &mut self.modal
            {
                let uname = username.clone();
                ui.dialog(spec, |ui| {
                    ui.column_with(StackLayout::column(metrics.space_3), |ui| {
                        ui.label_wrapped(
                            &format!("Set a new password for '{uname}'."),
                            LabelStyle::Body,
                        );
                        let new_resp = ui.text_field_with(
                            "chg_new_pw",
                            new_pw,
                            &TextFieldOptions::default()
                                .placeholder("New password (at least 4 characters)")
                                .password(true),
                        );
                        if *focus_pending {
                            ui.request_focus(new_resp.id);
                            *focus_pending = false;
                        }
                        ui.text_field_with(
                            "chg_confirm_pw",
                            confirm_pw,
                            &TextFieldOptions::default()
                                .placeholder("Confirm new password")
                                .password(true),
                        );
                        if let Some(err) = error.as_deref() {
                            ui.label_wrapped(err, LabelStyle::Danger);
                        }
                        ui.row_with(StackLayout::row(metrics.space_2), |ui| {
                            let cont_resp = ui.primary_button("Continue");
                            let cancel_resp = ui.button("Cancel");
                            let enter_submit = (ui.key_pressed(KEY_ENTER)
                                || ui.key_pressed(KEY_KPENTER))
                                && ui.focused_id() != Some(cancel_resp.id);
                            if cont_resp.clicked || enter_submit {
                                if new_pw.len() < 4 {
                                    *error = Some(String::from(
                                        "Password must be at least 4 characters long.",
                                    ));
                                } else if !valid_secret_bytes(new_pw.as_bytes()) {
                                    *error = Some(String::from(
                                        "Password cannot contain line breaks or NUL bytes.",
                                    ));
                                } else if *new_pw != *confirm_pw {
                                    *error = Some(String::from("Passwords do not match."));
                                } else {
                                    proceed = Some((uname.clone(), new_pw.as_bytes().to_vec()));
                                }
                            }
                            if cancel_resp.clicked || ui.key_pressed(KEY_ESC) {
                                cancel = true;
                            }
                        });
                    });
                });
            }
            if let Some((uname, pw_bytes)) = proceed {
                self.modal.zero_secrets();
                self.modal = ActiveModal::None;
                self.prompt_privileged(
                    "user.passwd",
                    uname.clone(),
                    format!("Change password for '{uname}'"),
                    Some(pw_bytes),
                );
            } else if cancel {
                self.modal.zero_secrets();
                self.modal = ActiveModal::None;
            }
            return;
        }

        // Confirm remove user dialog.
        if let ActiveModal::ConfirmRemoveUser { username } = &self.modal {
            let username = username.clone();
            let mut confirmed = false;
            let mut cancel = false;
            let spec = DialogSpec {
                id: ui.make_id("confirm_remove_user_dialog"),
                title: String::from("Remove user account"),
                size: Size::new(420.0, 180.0),
                modal: true,
                native_window: false,
            };
            ui.dialog(spec, |ui| {
                ui.column_with(StackLayout::column(metrics.space_3), |ui| {
                    ui.label_wrapped(
                        &format!(
                            "Remove account '{username}'? Their home folder will be kept on disk."
                        ),
                        LabelStyle::Body,
                    );
                    ui.row_with(StackLayout::row(metrics.space_2), |ui| {
                        if ui.danger_button("Remove account").clicked {
                            confirmed = true;
                        }
                        if ui.button("Cancel").clicked || ui.key_pressed(KEY_ESC) {
                            cancel = true;
                        }
                    });
                });
            });
            if confirmed {
                self.modal = ActiveModal::None;
                self.prompt_privileged(
                    "user.remove",
                    username.clone(),
                    format!("Remove user account '{username}'"),
                    None,
                );
            } else if cancel {
                self.modal = ActiveModal::None;
            }
        }
    }
}

impl Drop for SettingsApp {
    fn drop(&mut self) {
        self.modal.zero_secrets();
        zero_string(&mut self.new_user_pw);
        zero_string(&mut self.new_user_pw_confirm);
        if self.pending_resize_save.is_some() {
            self.pending_resize_save = None;
            self.save_settings_config();
        }
    }
}

impl App for SettingsApp {
    fn update(&mut self, ui: &mut Ui<'_>) {
        self.poll_worker();
        self.check_resize_debounce(ui);

        let theme = *ui.theme();
        self.ensure_visual_cache(&theme);

        if self.is_busy() {
            ui.request_repaint_after(Duration::from_millis(60));
        }

        let win = ui.window_size();
        let sidebar_w = if win.w < 760.0 { 184.0 } else { 220.0 };
        let sidebar_rect = RectF::new(0.0, 0.0, sidebar_w, win.h);
        let content_rect = RectF::new(sidebar_w, 0.0, (win.w - sidebar_w).max(200.0), win.h);

        let modal_open = self.has_modal_open();
        self.text_field_focused_cur = false;
        ui.with_disabled(modal_open, |ui| {
            self.handle_shortcuts(ui);
            self.draw_sidebar(ui, sidebar_rect);
            self.draw_content(ui, content_rect);
        });
        self.text_field_focused_prev = self.text_field_focused_cur;

        if modal_open {
            self.draw_modals(ui);
        }
    }

    fn on_close_requested(&mut self) -> bool {
        self.pending_resize_save = None;
        self.save_settings_config();
        true
    }

    fn on_appearance_changed(&mut self, appearance: &Appearance) {
        if let Some(tid) = ThemeId::from_name(&appearance.theme) {
            self.appearance.theme = tid;
        }
        if let Some(acc) = Accent::from_name(&appearance.accent) {
            self.appearance.accent = acc;
        }
        if is_valid_wallpaper_value(&appearance.wallpaper) {
            self.appearance.wallpaper = appearance.wallpaper.trim().to_string();
        }
        let sc = appearance.scale();
        if (0.5..=3.0).contains(&sc) {
            self.appearance.scale = sc;
        }
        if appearance.font_size >= MIN_FONT_SIZE && appearance.font_size <= MAX_FONT_SIZE {
            self.appearance.font_size = appearance.font_size;
        }
        self.appearance.reduce_motion = appearance.reduce_motion;
        self.appearance.clock_24h = appearance.clock_24h;
    }
}

fn draw_wallpaper_tile(
    ui: &mut Ui<'_>,
    id_key: &str,
    label: &str,
    img: &Image,
    selected: bool,
    width: f32,
    height: f32,
) -> bool {
    let metrics = *ui.metrics();
    let colors = *ui.colors();
    let fonts = *ui.fonts();
    let rect = ui.allocate(Size::new(width, height));
    let id = ui.make_id(("wallpaper_tile", id_key));
    let resp = ui.interact(id, rect, true);
    ui.record_widget(id, "wallpaper_tile", label, rect);

    let mut p = ui.painter();
    p.fill_round_rect(rect, metrics.radius_control, colors.surface2);
    let img_r = RectF::new(rect.x + 5.0, rect.y + 5.0, rect.w - 10.0, rect.h - 26.0);
    p.image(img_r, img);

    let mut st = fonts.caption;
    st.color = if selected {
        colors.accent_text.premultiplied()
    } else {
        colors.text.premultiplied()
    };
    p.text(Point::new(rect.x + 7.0, rect.bottom() - 17.0), label, st);
    if selected {
        p.icon(
            "check",
            RectF::new(rect.right() - 18.0, rect.bottom() - 18.0, 12.0, 12.0),
            colors.accent,
        );
    }

    let border = if selected {
        colors.accent
    } else if resp.hovered {
        colors.line_strong
    } else {
        colors.line
    };
    p.stroke_round_rect(
        rect,
        metrics.radius_control,
        if selected { 2.0 } else { metrics.line },
        border,
    );
    if ui.is_keyboard_focused(id) {
        ui.draw_focus_ring(rect, metrics.radius_control);
    }
    resp.clicked
}

fn draw_kv_row(ui: &mut Ui<'_>, key: &str, value: &str) {
    let metrics = *ui.metrics();
    ui.row_with(StackLayout::row(metrics.space_3), |ui| {
        ui.label_styled(key, LabelStyle::Secondary);
        ui.label_wrapped(value, LabelStyle::Body);
    });
}

fn service_badge_tone(state: &str) -> BadgeTone {
    match state {
        "running" => BadgeTone::Ok,
        "failed" | "error" => BadgeTone::Danger,
        "starting" | "restarting" | "stopping" => BadgeTone::Warn,
        _ => BadgeTone::Neutral,
    }
}
