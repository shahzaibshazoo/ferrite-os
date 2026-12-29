//! Main `fe-ui` terminal application: tabs, PTY sessions, input encoding, selection,
//! search bar, context menu, clickable links, zoom, themes, preferences, and close guard.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::time::Duration;

use fe_abi::input::{
    KEY_0, KEY_1, KEY_2, KEY_3, KEY_4, KEY_5, KEY_6, KEY_7, KEY_8, KEY_9, KEY_A, KEY_BACKSPACE,
    KEY_C, KEY_COMMA, KEY_DELETE, KEY_DOWN, KEY_END, KEY_ENTER, KEY_EQUAL, KEY_ESC, KEY_F, KEY_F1,
    KEY_F2, KEY_F3, KEY_F4, KEY_F5, KEY_F6, KEY_F7, KEY_F8, KEY_F9, KEY_F10, KEY_F11, KEY_F12,
    KEY_HOME, KEY_INSERT, KEY_K, KEY_KP0, KEY_KP1, KEY_KP2, KEY_KP3, KEY_KP4, KEY_KP5, KEY_KP6,
    KEY_KP7, KEY_KP8, KEY_KP9, KEY_KPASTERISK, KEY_KPDOT, KEY_KPENTER, KEY_KPEQUAL, KEY_KPMINUS,
    KEY_KPPLUS, KEY_KPSLASH, KEY_LEFT, KEY_MINUS, KEY_PAGEDOWN, KEY_PAGEUP, KEY_RIGHT, KEY_T,
    KEY_TAB, KEY_UP, KEY_V, KEY_W,
};
use fe_font::{Align, Ellipsis, LayoutOptions, Wrap};
use fe_gfx::{Color, Point, RectF};
use fe_term::{
    CursorShape, Event as TermEvent, Key, Match, Mods, MouseButton, MouseEvent, MouseKind,
    MouseMode, SelectMode,
};
use fe_ui::{
    App, DialogSpec, KeyEvent, LabelStyle, MenuItem, Modifiers, PointerButton, PointerShape, Proxy,
    Size, StackLayout, Ui, UiEvent,
};

use crate::config::{
    DEFAULT_FONT_SIZE, LaunchArgs, MAX_FONT_SIZE, MIN_FONT_SIZE, TerminalConfig, round_i32,
    sanitize_title,
};
use crate::links::{DetectedLink, LinkOpener, SystemLinkOpener, link_at, validate_uri};
use crate::palette::ColorScheme;
use crate::render::{CellGeometry, OverlayInputs, RenderMetrics, RowRenderer};
use crate::session::{MockSession, PtySession, SessionConfig, TabSession};

/// Maximum search matches collected per tab.
const MAX_SEARCH_MATCHES: usize = 2_000;
/// Cursor blink half-period (530 ms).
const CURSOR_BLINK_PERIOD: Duration = Duration::from_millis(530);
/// Visual bell flash duration (160 ms).
const BELL_FLASH_DURATION: Duration = Duration::from_millis(160);
/// Maximum time to honor DEC synchronized update mode 2026 before forcing a paint.
const SYNC_UPDATE_TIMEOUT: Duration = Duration::from_millis(150);
/// Top tab bar height in logical pixels.
const TAB_BAR_HEIGHT: f32 = 36.0;
/// Search bar height in logical pixels.
const SEARCH_BAR_HEIGHT: f32 = 38.0;
/// Status / error banner height in logical pixels.
const BANNER_HEIGHT: f32 = 32.0;
/// Scrollbar width in logical pixels.
const SCROLLBAR_WIDTH: f32 = 12.0;
/// Inner padding around the terminal character grid in logical pixels.
const VIEWPORT_PAD: f32 = 8.0;

/// Construction options for [`TerminalApp`].
pub struct TerminalAppOptions {
    /// Initial terminal settings.
    pub config: TerminalConfig,
    /// Optional path to `~/.config/terminal.conf` for saving changes (`None` disables disk writes).
    pub config_path: Option<String>,
    /// Parsed CLI arguments (`-e`, `--working-directory`, `--title`, etc.).
    pub launch: LaunchArgs,
    /// Optional `fe-ui` wakeup proxy for background PTY reader threads.
    pub proxy: Option<Proxy>,
    /// Injectable link opener (defaults to [`SystemLinkOpener`]).
    pub link_opener: Box<dyn LinkOpener>,
    /// When true, newly opened tabs spawn mock sessions instead of real PTYs (for UI tests).
    pub use_mock_sessions: bool,
}

impl Default for TerminalAppOptions {
    fn default() -> TerminalAppOptions {
        TerminalAppOptions {
            config: TerminalConfig::default(),
            config_path: TerminalConfig::default_path(),
            launch: LaunchArgs::default(),
            proxy: None,
            link_opener: Box::new(SystemLinkOpener::default()),
            use_mock_sessions: false,
        }
    }
}

/// Pending close confirmation target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingClose {
    Tab(usize),
    Window,
}

/// Drag state inside the terminal viewport or scrollbar.
#[derive(Clone, Copy, Debug, PartialEq)]
enum DragState {
    None,
    /// Armed left-button press waiting for motion before starting a character/block selection.
    SelectPending {
        row: usize,
        col: usize,
        mode: SelectMode,
    },
    /// Active selection drag.
    Selecting,
    /// Active scrollbar thumb drag.
    Scrollbar {
        grab_offset_y: f32,
    },
}

/// One terminal tab.
pub struct Tab {
    /// Unique monotonically increasing identifier.
    pub id: u64,
    /// Underlying PTY or mock session.
    pub session: TabSession,
    /// Incremental per-row software renderer.
    pub renderer: RowRenderer,
    /// Program-supplied title (OSC 0 / OSC 2), empty when default.
    pub program_title: String,
    /// Initial title override (`--title`).
    pub explicit_title: Option<String>,
    /// Last working directory reported via OSC 7 or inherited at launch.
    pub working_directory: Option<String>,
    /// Cached geometry for this tab.
    pub last_geom: Option<CellGeometry>,
    /// Cached palette theme signature so theme changes trigger `term.set_palette`.
    applied_scheme_key: Option<(ColorScheme, bool, u32, u32, u32)>,
    /// Search match cache.
    search_matches: Vec<Match>,
    active_match: Option<usize>,
    /// `(query, case_sensitive, bytes_read, rows, cols, content_epoch)`.
    search_query_key: (String, bool, u64, usize, usize, u64),
    /// Monotonic counter bumped on screen clear or resize to invalidate search highlights.
    content_epoch: u64,
    /// Optional cursor shape preference applied until the program changes cursor shape via DECSCUSR.
    cursor_shape_override: Option<CursorShape>,
    /// Last cursor shape observed from `fe-term` to detect program DECSCUSR changes.
    last_term_cursor_shape: CursorShape,
    /// Bell flash expiry timestamp (relative to `InputState::elapsed`).
    bell_until: Option<Duration>,
    /// Timestamp when synchronized update mode 2026 started.
    sync_started: Option<Duration>,
    /// Exit or error notice banner for this tab.
    notice: Option<String>,
    /// True if notice banner was dismissed by user.
    notice_dismissed: bool,
}

impl Tab {
    /// Effective display title for the tab bar and window title.
    pub fn display_title(&self) -> String {
        if !self.program_title.is_empty() {
            return self.program_title.clone();
        }
        if let Some(ref explicit) = self.explicit_title
            && !explicit.is_empty()
        {
            return explicit.clone();
        }
        let base = self.session.default_label();
        if let Some(ref cwd) = self.working_directory
            && !cwd.is_empty()
        {
            let short = fe_ulib::path::file_name(cwd).unwrap_or(cwd);
            if !short.is_empty() && short != "/" {
                return format!("{base}: {short}");
            }
        }
        base.to_string()
    }
}

/// Complete Ferrite OS terminal emulator application implementing [`fe_ui::App`].
pub struct TerminalApp {
    config: TerminalConfig,
    config_path: Option<String>,
    proxy: Option<Proxy>,
    link_opener: Box<dyn LinkOpener>,
    use_mock_sessions: bool,

    tabs: Vec<Tab>,
    active_tab: usize,
    next_tab_id: u64,

    // Search bar state
    search_open: bool,
    search_focus_pending: bool,
    search_query: String,
    search_case_sensitive: bool,

    // Preferences dialog state
    settings_open: bool,

    // Context menu state
    context_menu_open: bool,
    context_menu_anchor: RectF,
    context_menu_link: Option<DetectedLink>,

    // Close confirmation state
    pending_close: Option<PendingClose>,
    close_confirmed: bool,
    close_warning_text: String,

    // Pointer / selection / link hover state
    drag: DragState,
    hovered_link: Option<DetectedLink>,
    primary_selection: String,
    last_clipboard: String,
    pending_paste_from_clipboard: bool,

    // Cursor blink & timing
    cursor_blink_on: bool,
    last_blink_toggle: Duration,
    last_elapsed: Duration,
    last_window_focused: bool,

    // Window tracking & error toast
    last_window_title: String,
    last_saved_window_size: (i32, i32),
    config_dirty: bool,
    last_error: Option<String>,
    /// Last grid geometry computed for the active tab (useful for tests).
    last_viewport_rect: RectF,
}

impl TerminalApp {
    /// Creates a new [`TerminalApp`] with an initial tab matching `options.launch`.
    pub fn new(mut options: TerminalAppOptions) -> TerminalApp {
        options.config.sanitize();
        if let Some(scheme) = options.launch.scheme {
            options.config.scheme = scheme;
        }
        if let Some(sz) = options.launch.font_size {
            options.config.font_size = sz;
        }
        options.config.sanitize();

        let saved_size = (
            round_i32(options.config.window_width),
            round_i32(options.config.window_height),
        );

        let mut app = TerminalApp {
            config: options.config,
            config_path: options.config_path,
            proxy: options.proxy,
            link_opener: options.link_opener,
            use_mock_sessions: options.use_mock_sessions,
            tabs: Vec::new(),
            active_tab: 0,
            next_tab_id: 1,
            search_open: false,
            search_focus_pending: false,
            search_query: String::new(),
            search_case_sensitive: false,
            settings_open: false,
            context_menu_open: false,
            context_menu_anchor: RectF::new(0.0, 0.0, 0.0, 0.0),
            context_menu_link: None,
            pending_close: None,
            close_confirmed: false,
            close_warning_text: String::new(),
            drag: DragState::None,
            hovered_link: None,
            primary_selection: String::new(),
            last_clipboard: String::new(),
            pending_paste_from_clipboard: false,
            cursor_blink_on: true,
            last_blink_toggle: Duration::ZERO,
            last_elapsed: Duration::ZERO,
            last_window_focused: true,
            last_window_title: String::new(),
            last_saved_window_size: saved_size,
            config_dirty: false,
            last_error: None,
            last_viewport_rect: RectF::new(0.0, 0.0, 0.0, 0.0),
        };

        app.open_tab_with(
            options.launch.command,
            options.launch.working_directory,
            options.launch.title,
        );
        app
    }

    /// Creates a test-ready [`TerminalApp`] backed by deterministic mock sessions (no disk writes).
    pub fn new_mock(config: TerminalConfig, link_opener: Box<dyn LinkOpener>) -> TerminalApp {
        TerminalApp::new(TerminalAppOptions {
            config,
            config_path: None,
            launch: LaunchArgs::default(),
            proxy: None,
            link_opener,
            use_mock_sessions: true,
        })
    }

    /// Current cursor blink visibility phase (for tests).
    pub fn cursor_blink_visible(&self) -> bool {
        self.cursor_blink_on
    }

    /// Last clipboard text written by the terminal (including OSC 52, for tests).
    pub fn last_clipboard_text(&self) -> &str {
        &self.last_clipboard
    }

    /// Active terminal configuration.
    pub fn config(&self) -> &TerminalConfig {
        &self.config
    }

    /// Mutable terminal configuration (marks dirty for persistence and refreshes palettes).
    pub fn config_mut(&mut self) -> &mut TerminalConfig {
        self.config_dirty = true;
        &mut self.config
    }

    /// Number of open tabs.
    pub fn tab_count(&self) -> usize {
        self.tabs.len()
    }

    /// Index of the active tab.
    pub fn active_tab_index(&self) -> usize {
        self.active_tab
    }

    /// Immutable reference to all open tabs.
    pub fn tabs(&self) -> &[Tab] {
        &self.tabs
    }

    /// Mutable reference to all open tabs.
    pub fn tabs_mut(&mut self) -> &mut [Tab] {
        &mut self.tabs
    }

    /// Mutable reference to the currently active tab.
    pub fn active_tab_mut(&mut self) -> Option<&mut Tab> {
        self.tabs.get_mut(self.active_tab)
    }

    /// Immutable reference to the currently active tab.
    pub fn active_tab(&self) -> Option<&Tab> {
        self.tabs.get(self.active_tab)
    }

    /// Last rendering telemetry for the active tab.
    pub fn active_render_metrics(&self) -> RenderMetrics {
        self.tabs
            .get(self.active_tab)
            .map(|t| t.renderer.metrics())
            .unwrap_or_default()
    }

    /// Last viewport logical rectangle computed for the active tab.
    pub fn last_viewport_rect(&self) -> RectF {
        self.last_viewport_rect
    }

    /// True if the search bar is open.
    pub fn is_search_open(&self) -> bool {
        self.search_open
    }

    /// Current search match count on the active tab.
    pub fn search_match_count(&self) -> usize {
        self.tabs
            .get(self.active_tab)
            .map(|t| t.search_matches.len())
            .unwrap_or(0)
    }

    /// True if the preferences dialog is open.
    pub fn is_settings_open(&self) -> bool {
        self.settings_open
    }

    /// True if the close-confirmation dialog is currently visible.
    pub fn is_close_confirmation_open(&self) -> bool {
        self.pending_close.is_some()
    }

    /// Last plain-words error reported by the app, if any.
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Injects a failed-to-start tab (useful for testing and demonstrating error states).
    pub fn push_failed_tab(&mut self, error: impl Into<String>) {
        let cfg = self.default_session_config(None, None);
        let err_str = error.into();
        let tab = self.wrap_session(TabSession::failed(&cfg, err_str.clone()), None, None);
        self.tabs.push(tab);
        self.active_tab = self.tabs.len() - 1;
        if let Some(t) = self.tabs.get_mut(self.active_tab) {
            t.notice = Some(err_str);
        }
    }

    /// Opens a new tab, optionally running `command` in `working_directory`.
    pub fn open_tab_with(
        &mut self,
        command: Option<Vec<String>>,
        working_directory: Option<String>,
        explicit_title: Option<String>,
    ) {
        let inherited_cwd = working_directory.or_else(|| {
            self.tabs
                .get(self.active_tab)
                .and_then(|t| t.working_directory.clone())
        });
        let cfg = self.default_session_config(command.clone(), inherited_cwd.clone());
        let session = if self.use_mock_sessions {
            let label = command
                .as_ref()
                .and_then(|c| c.first())
                .map(|s| fe_ulib::path::file_name(s).unwrap_or(s).to_string())
                .unwrap_or_else(|| String::from("sh"));
            TabSession::Mock(MockSession::new(&cfg, label))
        } else {
            match PtySession::spawn(&cfg, self.proxy.clone()) {
                Ok(pty) => TabSession::Pty(pty),
                Err(err) => {
                    self.last_error = Some(err.clone());
                    TabSession::failed(&cfg, err)
                }
            }
        };
        let mut tab = self.wrap_session(session, inherited_cwd, explicit_title);
        if let Some(err) = tab.session.error_message() {
            tab.notice = Some(err.to_string());
        }
        self.tabs.push(tab);
        self.active_tab = self.tabs.len() - 1;
        self.drag = DragState::None;
        self.hovered_link = None;
    }

    fn default_session_config(
        &self,
        command: Option<Vec<String>>,
        working_directory: Option<String>,
    ) -> SessionConfig {
        let (rows, cols, cell_pixels) = self
            .tabs
            .get(self.active_tab)
            .and_then(|t| t.last_geom)
            .map(|g| {
                (
                    g.rows,
                    g.cols,
                    (g.metrics.width as u16, g.metrics.height as u16),
                )
            })
            .unwrap_or((24, 80, (8, 16)));
        SessionConfig {
            rows,
            cols,
            cell_pixels,
            scrollback_lines: self.config.scrollback_lines,
            allow_clipboard_write: self.config.allow_clipboard_write,
            cursor_shape: self.config.cursor_shape,
            cursor_blink: self.config.cursor_blink,
            command,
            working_directory,
        }
    }

    fn wrap_session(
        &mut self,
        session: TabSession,
        working_directory: Option<String>,
        explicit_title: Option<String>,
    ) -> Tab {
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        Tab {
            id,
            session,
            renderer: RowRenderer::new(),
            program_title: String::new(),
            explicit_title,
            working_directory,
            last_geom: None,
            applied_scheme_key: None,
            search_matches: Vec::new(),
            active_match: None,
            search_query_key: (String::new(), false, u64::MAX, 0, 0, 0),
            content_epoch: 0,
            cursor_shape_override: None,
            last_term_cursor_shape: self.config.cursor_shape,
            bell_until: None,
            sync_started: None,
            notice: None,
            notice_dismissed: false,
        }
    }

    fn save_config_if_dirty(&mut self) {
        if !self.config_dirty {
            return;
        }
        self.config_dirty = false;
        if let Some(ref path) = self.config_path
            && let Err(e) = self.config.save_file(path)
        {
            self.last_error = Some(format!("Could not save settings to {path} ({e:?})."));
        }
    }

    fn apply_config_to_tabs(&mut self) {
        self.config.sanitize();
        let sb_lines = self.config.scrollback_lines;
        self.cursor_blink_on = true;
        self.last_blink_toggle = self.last_elapsed;
        for tab in &mut self.tabs {
            tab.applied_scheme_key = None;
            tab.renderer.invalidate_all();
            tab.session.with_shared(|sh| {
                sh.term.set_scrollback_limit(sb_lines, 32 * 1024 * 1024);
            });
        }
        self.config_dirty = true;
    }

    fn zoom_by(&mut self, delta: f32) {
        let next = (self.config.font_size + delta).clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
        if (next - self.config.font_size).abs() > 0.01 {
            self.config.font_size = next;
            for tab in &mut self.tabs {
                tab.renderer.invalidate_all();
            }
            self.config_dirty = true;
        }
    }

    fn reset_zoom(&mut self) {
        if (self.config.font_size - DEFAULT_FONT_SIZE).abs() > 0.01 {
            self.config.font_size = DEFAULT_FONT_SIZE;
            for tab in &mut self.tabs {
                tab.renderer.invalidate_all();
            }
            self.config_dirty = true;
        }
    }

    fn request_close_tab(&mut self, idx: usize, ui: &mut Ui<'_>) {
        if idx >= self.tabs.len() {
            return;
        }
        if self.config.confirm_close && self.tabs[idx].session.has_running_program() {
            let title = self.tabs[idx].display_title();
            self.close_warning_text = format!(
                "A program is still running in \"{title}\". Closing this tab will stop it."
            );
            self.pending_close = Some(PendingClose::Tab(idx));
            return;
        }
        self.close_tab_now(idx, ui);
    }

    fn close_tab_now(&mut self, idx: usize, ui: &mut Ui<'_>) {
        if idx >= self.tabs.len() {
            return;
        }
        self.tabs.remove(idx);
        self.drag = DragState::None;
        self.hovered_link = None;
        if self.tabs.is_empty() {
            self.close_confirmed = true;
            ui.close_window();
            return;
        }
        if idx < self.active_tab {
            self.active_tab -= 1;
        } else if self.active_tab >= self.tabs.len() {
            self.active_tab = self.tabs.len() - 1;
        }
    }

    fn copy_selection(&mut self, ui: &mut Ui<'_>) {
        let Some(tab) = self.tabs.get_mut(self.active_tab) else {
            return;
        };
        let text = tab.session.with_shared(|sh| sh.term.selection_text());
        if let Some(t) = text
            && !t.is_empty()
        {
            self.primary_selection = t.clone();
            self.last_clipboard = t.clone();
            ui.set_clipboard(t);
        }
    }

    fn paste_text_into_active(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let scroll_on_key = self.config.scroll_on_key;
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            let encoded = tab.session.with_shared(|sh| {
                if scroll_on_key {
                    sh.term.scroll_to_bottom();
                }
                sh.term.encode_paste(text)
            });
            tab.session.write_input(&encoded);
        }
    }

    fn paste_primary_selection(&mut self, ui: &mut Ui<'_>) {
        if !self.primary_selection.is_empty() {
            let text = self.primary_selection.clone();
            self.paste_text_into_active(&text);
        } else if !self.last_clipboard.is_empty() {
            let text = self.last_clipboard.clone();
            self.paste_text_into_active(&text);
        } else {
            self.pending_paste_from_clipboard = true;
            ui.request_clipboard();
        }
    }

    fn select_all_active(&mut self) {
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            tab.session.with_shared(|sh| sh.term.select_all());
        }
    }

    fn clear_active_screen(&mut self) {
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            tab.session.with_shared(|sh| {
                sh.term.clear_selection();
                sh.term.clear_history();
                sh.term.feed(b"\x1b[2J\x1b[H");
            });
            tab.content_epoch = tab.content_epoch.wrapping_add(1);
            tab.renderer.invalidate_all();
        }
    }

    fn open_detected_link(&mut self, uri: &str) {
        if let Err(e) = validate_uri(uri) {
            self.last_error = Some(e);
            return;
        }
        if let Err(e) = self.link_opener.open(uri) {
            self.last_error = Some(e);
        }
    }

    fn sync_tab_events_and_theme(&mut self, ui: &mut Ui<'_>, elapsed: Duration) {
        let theme = *ui.theme();
        let scheme = self.config.scheme;
        let scheme_key = (
            scheme,
            theme.is_dark(),
            theme.colors.accent.premultiplied(),
            theme.colors.surface.premultiplied(),
            theme.colors.text.premultiplied(),
        );
        let allow_osc52 = self.config.allow_clipboard_write;

        let mut set_clip: Option<String> = None;

        for tab in &mut self.tabs {
            // Apply theme palette if scheme or system theme changed.
            if tab.applied_scheme_key != Some(scheme_key) {
                let pal = scheme.build_palette(&theme);
                tab.session.with_shared(|sh| {
                    sh.term.set_palette(pal);
                });
                tab.applied_scheme_key = Some(scheme_key);
                tab.renderer.invalidate_all();
            }

            // Drain events and check synchronized update timeout.
            let (events, read_err, is_sync) = tab.session.with_shared(|sh| {
                let evs = core::mem::take(&mut sh.pending_events);
                let err = sh.read_error.take();
                let sync = sh.term.synchronized();
                (evs, err, sync)
            });

            if is_sync {
                let start = *tab.sync_started.get_or_insert(elapsed);
                if elapsed.saturating_sub(start) >= SYNC_UPDATE_TIMEOUT {
                    tab.session
                        .with_shared(|sh| sh.term.end_synchronized_update());
                    tab.sync_started = None;
                } else {
                    ui.request_repaint_after(Duration::from_millis(32));
                }
            } else {
                tab.sync_started = None;
            }

            if let Some(err) = read_err {
                tab.notice = Some(err);
                tab.notice_dismissed = false;
            }

            for ev in events {
                match ev {
                    TermEvent::Bell => {
                        tab.bell_until = Some(elapsed + BELL_FLASH_DURATION);
                        ui.request_repaint_after(BELL_FLASH_DURATION);
                    }
                    TermEvent::Title(title) => {
                        tab.program_title = sanitize_title(&title);
                    }
                    TermEvent::WorkingDirectory(cwd) => {
                        let clean = sanitize_title(&cwd);
                        if !clean.is_empty() {
                            tab.working_directory = Some(clean);
                        }
                    }
                    TermEvent::ClipboardWrite { primary, text } => {
                        if allow_osc52 {
                            if primary {
                                self.primary_selection = text;
                            } else {
                                self.last_clipboard = text.clone();
                                set_clip = Some(text);
                            }
                        }
                    }
                    TermEvent::ColorsChanged => {
                        tab.renderer.invalidate_all();
                    }
                }
            }

            if tab.notice.is_none()
                && let Some(exit_msg) = tab.session.exit_notice()
            {
                tab.notice = Some(exit_msg);
                tab.notice_dismissed = false;
            }
        }

        if let Some(clip) = set_clip {
            ui.set_clipboard(clip);
        }

        // Keep window title in sync with active tab.
        if let Some(active) = self.tabs.get(self.active_tab) {
            let wanted = format!("{} - Terminal", active.display_title());
            if wanted != self.last_window_title {
                self.last_window_title = wanted.clone();
                ui.set_title(wanted);
            }
        }
    }

    fn update_search_matches(&mut self) {
        if !self.search_open || self.search_query.is_empty() {
            if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                tab.search_matches.clear();
                tab.active_match = None;
                tab.search_query_key = (String::new(), self.search_case_sensitive, 0, 0, 0, 0);
            }
            return;
        }
        let Some(tab) = self.tabs.get_mut(self.active_tab) else {
            return;
        };
        let (bytes, rows, cols) = tab
            .session
            .with_shared(|sh| (sh.bytes_read, sh.term.rows(), sh.term.cols()));
        let epoch = tab.content_epoch;
        let query_changed = tab.search_query_key.0 != self.search_query
            || tab.search_query_key.1 != self.search_case_sensitive;
        let key = (
            self.search_query.clone(),
            self.search_case_sensitive,
            bytes,
            rows,
            cols,
            epoch,
        );
        if tab.search_query_key == key {
            return;
        }
        let matches = tab.session.with_shared(|sh| {
            sh.term.search(
                &self.search_query,
                self.search_case_sensitive,
                MAX_SEARCH_MATCHES,
            )
        });
        tab.search_query_key = key;
        tab.search_matches = matches;
        if tab.search_matches.is_empty() {
            tab.active_match = None;
        } else {
            let idx = if query_changed {
                tab.search_matches.len() - 1
            } else {
                tab.active_match
                    .map(|i| i.min(tab.search_matches.len() - 1))
                    .unwrap_or(tab.search_matches.len() - 1)
            };
            tab.active_match = Some(idx);
            if query_changed {
                let target_line = tab.search_matches[idx].start.line;
                tab.session
                    .with_shared(|sh| sh.term.scroll_to_line(target_line));
            }
        }
    }

    fn step_search(&mut self, forward: bool) {
        self.update_search_matches();
        let Some(tab) = self.tabs.get_mut(self.active_tab) else {
            return;
        };
        let n = tab.search_matches.len();
        if n == 0 {
            tab.active_match = None;
            return;
        }
        let next = match tab.active_match {
            None => {
                if forward {
                    0
                } else {
                    n - 1
                }
            }
            Some(cur) => {
                if forward {
                    (cur + 1) % n
                } else if cur == 0 {
                    n - 1
                } else {
                    cur - 1
                }
            }
        };
        tab.active_match = Some(next);
        let line = tab.search_matches[next].start.line;
        tab.session.with_shared(|sh| sh.term.scroll_to_line(line));
    }

    fn draw_tab_bar(&mut self, ui: &mut Ui<'_>, rect: RectF) {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        let fonts = *ui.fonts();

        {
            let mut p = ui.painter();
            p.fill_rect(rect, colors.surface2);
            p.hline(rect.x, rect.bottom() - 1.0, rect.w, colors.line);
        }

        let btn_w = 28.0;
        let btn_h = 26.0;
        let right_tools_w = btn_w * 3.0 + metrics.space_2 * 3.0 + 8.0;
        let tab_area_w = (rect.w - right_tools_w - 8.0).max(80.0);
        let tab_count = self.tabs.len().max(1);
        let per_tab_w = (tab_area_w / tab_count as f32).clamp(96.0, 210.0);
        let tab_y = rect.y + 4.0;
        let tab_h = (rect.h - 5.0).max(24.0);

        let mut switch_to: Option<usize> = None;
        let mut close_idx: Option<usize> = None;

        for idx in 0..self.tabs.len() {
            let tx = rect.x + 6.0 + idx as f32 * (per_tab_w + 4.0);
            if tx + 48.0 > rect.x + tab_area_w {
                break;
            }
            let actual_w = per_tab_w.min((rect.x + tab_area_w - tx).max(48.0));
            let tab_rect = RectF::new(tx, tab_y, actual_w, tab_h);
            let close_sz = 18.0;
            let close_rect = RectF::new(
                tab_rect.right() - close_sz - 6.0,
                tab_rect.y + (tab_rect.h - close_sz) * 0.5,
                close_sz,
                close_sz,
            );
            let active = idx == self.active_tab;
            let title = self.tabs[idx].display_title();
            let running = self.tabs[idx].session.has_running_program();
            let has_err = self.tabs[idx].session.error_message().is_some();

            let close_id = ui.make_id(("tab_close", self.tabs[idx].id));
            let tab_id = ui.make_id(("tab_pill", self.tabs[idx].id));

            let tab_hit_rect = RectF::new(
                tab_rect.x,
                tab_rect.y,
                (close_rect.x - tab_rect.x - 2.0).max(0.0),
                tab_rect.h,
            );
            let close_resp = ui.interact(close_id, close_rect, true);
            ui.record_widget(close_id, "button", format!("Close {title}"), close_rect);
            let tab_resp = ui.interact(tab_id, tab_hit_rect, true);
            ui.record_widget(tab_id, "tab", title.clone(), tab_hit_rect);

            if close_resp.clicked {
                close_idx = Some(idx);
            } else if tab_resp.clicked {
                switch_to = Some(idx);
            } else if (tab_resp.hovered || close_resp.hovered)
                && ui.input().pointer.just_pressed == Some(PointerButton::Middle)
            {
                close_idx = Some(idx);
            }

            let bg = if active {
                colors.surface
            } else if tab_resp.hovered {
                colors.hover
            } else {
                colors.surface2
            };
            let dot_color = if has_err {
                colors.danger
            } else if running {
                colors.accent
            } else {
                colors.ok
            };

            let mut p = ui.painter();
            p.fill_round_rect(tab_rect, metrics.radius_control, bg);
            if active {
                p.stroke_round_rect(tab_rect, metrics.radius_control, 1.0, colors.line_strong);
                p.fill_rect(
                    RectF::new(
                        tab_rect.x + 8.0,
                        tab_rect.bottom() - 2.0,
                        tab_rect.w - 16.0,
                        2.0,
                    ),
                    colors.accent,
                );
            }
            p.fill_circle(
                Point::new(tab_rect.x + 12.0, tab_rect.y + tab_rect.h * 0.5),
                3.5,
                dot_color,
            );
            let text_x = tab_rect.x + 22.0;
            let text_w = (close_rect.x - text_x - 4.0).max(16.0);
            let mut label_style = if active { fonts.strong } else { fonts.label };
            label_style.color = if active { colors.text } else { colors.text2 }.premultiplied();
            p.text_layout(
                Point::new(text_x, tab_rect.y + (tab_rect.h - 16.0) * 0.5),
                &title,
                label_style,
                &LayoutOptions {
                    max_width: Some(text_w),
                    ellipsis: Ellipsis::End,
                    align: Align::Left,
                    wrap: Wrap::None,
                    ..LayoutOptions::default()
                },
            );

            if close_resp.hovered {
                p.fill_round_rect(close_rect, 4.0, colors.hover);
            }
            p.icon(
                "close",
                close_rect.inset(3.0),
                if close_resp.hovered {
                    colors.text
                } else {
                    colors.text2
                },
            );
        }

        // Right-aligned action icons: New Tab (+), Find (search), Preferences (menu).
        let tools_y = rect.y + (rect.h - btn_h) * 0.5;
        let menu_x = rect.right() - btn_w - 6.0;
        let search_x = menu_x - btn_w - metrics.space_2;
        let add_x = search_x - btn_w - metrics.space_2;

        let add_rect = RectF::new(add_x, tools_y, btn_w, btn_h);
        let search_rect = RectF::new(search_x, tools_y, btn_w, btn_h);
        let menu_rect = RectF::new(menu_x, tools_y, btn_w, btn_h);

        if draw_bar_icon_button(ui, "add", "New Tab", add_rect, false) {
            self.open_tab_with(None, None, None);
        }
        if draw_bar_icon_button(ui, "search", "Find", search_rect, self.search_open) {
            self.search_open = !self.search_open;
            if self.search_open {
                self.search_focus_pending = true;
            }
        }
        if draw_bar_icon_button(ui, "menu", "Preferences", menu_rect, self.settings_open) {
            self.settings_open = !self.settings_open;
        }

        if let Some(idx) = switch_to
            && idx < self.tabs.len()
        {
            self.active_tab = idx;
            self.hovered_link = None;
            self.drag = DragState::None;
        }
        if let Some(idx) = close_idx {
            self.request_close_tab(idx, ui);
        }
    }

    fn draw_search_bar(&mut self, ui: &mut Ui<'_>, rect: RectF) {
        let colors = *ui.colors();
        {
            let mut p = ui.painter();
            p.fill_rect(rect, colors.surface2);
            p.hline(rect.x, rect.bottom() - 1.0, rect.w, colors.line);
        }

        let mut close_search = false;
        let mut step_next = false;
        let mut step_prev = false;

        let match_status = self
            .tabs
            .get(self.active_tab)
            .map(|t| {
                if self.search_query.is_empty() {
                    String::new()
                } else if t.search_matches.is_empty() {
                    String::from("No matches")
                } else {
                    let cur = t.active_match.map(|i| i + 1).unwrap_or(0);
                    format!("{cur} / {}", t.search_matches.len())
                }
            })
            .unwrap_or_default();

        let layout = StackLayout::row(6.0).cross_align(fe_ui::CrossAlign::Center);
        ui.with_rect(rect.inset(4.0), layout, |ui| {
            let field_w = (rect.w - 290.0).clamp(140.0, 360.0);
            let field_rect = ui.allocate(Size::new(field_w, 28.0));
            let mut resp = None;
            ui.with_rect(field_rect, StackLayout::column(0.0), |ui| {
                resp = Some(ui.search_field(&mut self.search_query, "Find in terminal..."));
            });
            if let Some(resp) = resp {
                if self.search_focus_pending {
                    ui.request_focus(resp.id);
                    self.search_focus_pending = false;
                }
                if resp.focused {
                    if ui.input().key_pressed(KEY_ESC) {
                        close_search = true;
                    } else if ui.input().key_pressed(KEY_ENTER)
                        || ui.input().key_pressed(KEY_KPENTER)
                    {
                        if ui.input().modifiers.shift {
                            step_prev = true;
                        } else {
                            step_next = true;
                        }
                    }
                }
            }
            if !match_status.is_empty() {
                ui.label_styled(&match_status, LabelStyle::Secondary);
            }
            if ui.button("Prev").clicked {
                step_prev = true;
            }
            if ui.button("Next").clicked {
                step_next = true;
            }
            let aa_label = if self.search_case_sensitive {
                "Aa (on)"
            } else {
                "Aa"
            };
            if ui.button(aa_label).clicked {
                self.search_case_sensitive = !self.search_case_sensitive;
            }
            if ui.button("Done").clicked {
                close_search = true;
            }
        });

        if step_next {
            self.step_search(true);
        }
        if step_prev {
            self.step_search(false);
        }
        if close_search {
            self.search_open = false;
            self.search_query.clear();
            self.update_search_matches();
        }
    }

    fn draw_banner(&mut self, ui: &mut Ui<'_>, rect: RectF, text: &str, is_error: bool) {
        let colors = *ui.colors();
        let bg = if is_error {
            colors.danger_soft
        } else {
            colors.info_soft
        };
        let fg = if is_error {
            colors.danger_text
        } else {
            colors.info_text
        };
        let icon = if is_error { "error" } else { "info" };

        {
            let mut st = ui.fonts().label;
            let mut p = ui.painter();
            p.fill_rect(rect, bg);
            p.hline(rect.x, rect.bottom() - 1.0, rect.w, colors.line);
            p.icon(
                icon,
                RectF::new(rect.x + 10.0, rect.y + (rect.h - 16.0) * 0.5, 16.0, 16.0),
                fg,
            );
            st.color = fg.premultiplied();
            p.text_layout(
                Point::new(rect.x + 32.0, rect.y + (rect.h - 16.0) * 0.5),
                text,
                st,
                &LayoutOptions {
                    max_width: Some((rect.w - 110.0).max(40.0)),
                    ellipsis: Ellipsis::End,
                    align: Align::Left,
                    wrap: Wrap::None,
                    ..LayoutOptions::default()
                },
            );
        }

        let dismiss_rect = RectF::new(rect.right() - 72.0, rect.y + 3.0, 64.0, rect.h - 6.0);
        let mut dismissed = false;
        ui.with_rect(dismiss_rect, StackLayout::row(0.0), |ui| {
            dismissed = ui.flat_button("Dismiss").clicked;
        });
        if dismissed {
            if is_error && self.last_error.is_some() {
                self.last_error = None;
            }
            if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                tab.notice_dismissed = true;
            }
        }
    }

    fn draw_terminal_viewport(&mut self, ui: &mut Ui<'_>, area: RectF) {
        let Some(tab_idx) = (self.active_tab < self.tabs.len()).then_some(self.active_tab) else {
            return;
        };

        let (history_len, view_offset, rows, on_alt, bg_color) =
            self.tabs[tab_idx].session.with_shared(|sh| {
                let pal = sh.term.palette();
                let bg = if sh.term.modes().reverse_screen {
                    pal.foreground
                } else {
                    pal.background
                };
                (
                    sh.term.history_len(),
                    sh.term.view_offset(),
                    sh.term.rows(),
                    sh.term.alternate_screen(),
                    Color::rgb(bg.r, bg.g, bg.b),
                )
            });

        let show_scrollbar = !on_alt && history_len > 0;
        let scrollbar_w = if show_scrollbar { SCROLLBAR_WIDTH } else { 0.0 };
        let term_outer = RectF::new(area.x, area.y, (area.w - scrollbar_w).max(40.0), area.h);
        let grid_rect = RectF::new(
            term_outer.x + VIEWPORT_PAD,
            term_outer.y + VIEWPORT_PAD,
            (term_outer.w - VIEWPORT_PAD * 2.0).max(16.0),
            (term_outer.h - VIEWPORT_PAD * 2.0).max(16.0),
        );
        self.last_viewport_rect = grid_rect;

        // Compute exact pixel-snapped cell geometry for current viewport, font size, and scale.
        let geom =
            CellGeometry::compute(ui.font_set(), grid_rect, self.config.font_size, ui.scale());

        // Reflow & notify PTY whenever grid dimensions or cell pixels change.
        let size_changed = self.tabs[tab_idx].last_geom.is_none_or(|prev| {
            prev.rows != geom.rows
                || prev.cols != geom.cols
                || prev.metrics.width != geom.metrics.width
                || prev.metrics.height != geom.metrics.height
        });
        if size_changed {
            self.tabs[tab_idx].last_geom = Some(geom);
            let cw = geom.metrics.width as u16;
            let ch = geom.metrics.height as u16;
            self.tabs[tab_idx].session.with_shared(|sh| {
                sh.term.set_cell_pixels(cw, ch);
                if sh.term.rows() != geom.rows || sh.term.cols() != geom.cols {
                    sh.term.resize(geom.rows, geom.cols);
                }
            });
            self.tabs[tab_idx]
                .session
                .resize_pty(geom.rows, geom.cols, cw, ch);
            self.tabs[tab_idx].content_epoch = self.tabs[tab_idx].content_epoch.wrapping_add(1);
            self.tabs[tab_idx].renderer.invalidate_all();
        }

        // Fill terminal background across full viewport (including padding and unused remainder pixels).
        {
            let mut p = ui.painter();
            p.fill_rect(area, bg_color);
        }

        // Interactive widget registration for the terminal canvas.
        let vp_id = ui.make_id("terminal_viewport");
        let modal_open = self.settings_open || self.pending_close.is_some();
        let vp_resp = if !modal_open {
            let r = ui.interact(vp_id, term_outer, true);
            ui.record_widget(vp_id, "terminal", "Terminal", term_outer);
            // Default focus to terminal when nothing else (such as search input) is focused.
            if ui.focused_id().is_none() && !self.search_open {
                ui.request_focus(vp_id);
            }
            if r.pressed {
                ui.request_focus(vp_id);
            }
            if ui.is_focused(vp_id) && !self.search_open && !self.context_menu_open {
                ui.consume_tab(vp_id);
            }
            Some(r)
        } else {
            None
        };

        // Handle pointer & keyboard interactions when no modal blocks input.
        if let Some(ref resp) = vp_resp {
            self.handle_viewport_pointer(ui, tab_idx, term_outer, geom, resp);
            if !self.context_menu_open && ui.is_focused(vp_id) && !self.tabs.is_empty() {
                self.handle_terminal_keyboard(ui);
            }
        }

        // Keyboard/pointer shortcuts may have opened, switched, or closed a tab.
        if self.tabs.is_empty() {
            return;
        }
        let tab_idx = self.active_tab.min(self.tabs.len() - 1);
        self.active_tab = tab_idx;
        let geom =
            CellGeometry::compute(ui.font_set(), grid_rect, self.config.font_size, ui.scale());
        if self.tabs[tab_idx].last_geom.is_none_or(|prev| {
            prev.rows != geom.rows
                || prev.cols != geom.cols
                || prev.metrics.width != geom.metrics.width
                || prev.metrics.height != geom.metrics.height
        }) {
            self.tabs[tab_idx].last_geom = Some(geom);
            let cw = geom.metrics.width as u16;
            let ch = geom.metrics.height as u16;
            self.tabs[tab_idx].session.with_shared(|sh| {
                sh.term.set_cell_pixels(cw, ch);
                if sh.term.rows() != geom.rows || sh.term.cols() != geom.cols {
                    sh.term.resize(geom.rows, geom.cols);
                }
            });
            self.tabs[tab_idx]
                .session
                .resize_pty(geom.rows, geom.cols, cw, ch);
            self.tabs[tab_idx].content_epoch = self.tabs[tab_idx].content_epoch.wrapping_add(1);
            self.tabs[tab_idx].renderer.invalidate_all();
        }

        // Refresh search matches after any input/output updates.
        self.update_search_matches();

        // Update cursor blink state and schedule timer only while cursor is visible and blinking.
        let elapsed = ui.input().elapsed;
        let window_focused = ui.input().window_focused;
        let reduce_motion = ui.theme_ctx().reduce_motion;
        if window_focused != self.last_window_focused {
            self.last_window_focused = window_focused;
            let focus_seq = self.tabs[tab_idx]
                .session
                .with_shared(|sh| sh.term.encode_focus(window_focused));
            if !focus_seq.is_empty() {
                self.tabs[tab_idx].session.write_input(&focus_seq);
            }
        }
        let cursor_blinks = self.config.cursor_blink
            && !reduce_motion
            && window_focused
            && self.tabs[tab_idx]
                .session
                .with_shared(|sh| sh.term.cursor().is_some_and(|c| c.blinking));
        if cursor_blinks {
            let since = elapsed.saturating_sub(self.last_blink_toggle);
            if since >= CURSOR_BLINK_PERIOD {
                let toggles = (since.as_millis() / CURSOR_BLINK_PERIOD.as_millis().max(1)) as u64;
                if toggles % 2 == 1 {
                    self.cursor_blink_on = !self.cursor_blink_on;
                }
                self.last_blink_toggle = elapsed;
                ui.request_repaint_after(CURSOR_BLINK_PERIOD);
            } else {
                ui.request_repaint_after(CURSOR_BLINK_PERIOD.saturating_sub(since));
            }
        } else {
            self.cursor_blink_on = true;
        }

        // Paint damaged terminal rows via incremental RowRenderer.
        let theme = *ui.theme();
        let selection_color = self.config.scheme.selection_color(&theme);
        let search_colors = self.config.scheme.search_colors(&theme);
        let link_color = theme.colors.accent_text;
        let bold_is_bright = self.config.bold_is_bright;
        let hovered_link = self.hovered_link.clone();
        let blink_on = self.cursor_blink_on;

        let mut row_cmds = fe_ui::PaintList::new();
        {
            let mut row_painter = fe_ui::Painter::new(&mut row_cmds, term_outer);
            let tab = &mut self.tabs[tab_idx];
            let term_cur_shape = tab
                .session
                .with_shared(|sh| sh.term.cursor().map(|c| c.shape));
            if let Some(cur_shape) = term_cur_shape
                && cur_shape != tab.last_term_cursor_shape
            {
                tab.last_term_cursor_shape = cur_shape;
                tab.cursor_shape_override = None;
            }
            let cursor_shape_override = tab.cursor_shape_override;
            let matches = &tab.search_matches;
            let active_match = tab.active_match;
            let overlays = OverlayInputs {
                search_matches: matches,
                active_match,
                hovered_link: hovered_link.as_ref(),
                window_focused,
                cursor_blink_on: blink_on,
                bold_is_bright,
                selection_color,
                search_colors,
                link_color,
                cursor_shape_override,
            };
            let renderer = &mut tab.renderer;
            let fonts = ui.font_set();
            tab.session.with_shared(|sh| {
                renderer.paint(&mut row_painter, fonts, &mut sh.term, geom, &overlays);
            });
        }
        if self.tabs[tab_idx].session.error_message().is_none() {
            let mut p = ui.painter();
            p.with_clip(term_outer, |p| {
                for cmd in row_cmds.commands() {
                    p.push(cmd.clone());
                }
            });
        }

        // Plain-words empty state card when this tab failed to launch a session.
        if let Some(err_msg) = self.tabs[tab_idx].session.error_message().map(String::from) {
            let colors = *ui.colors();
            let card_w = (term_outer.w - 48.0).clamp(260.0, 500.0);
            let card_h = 124.0;
            let card_rect = RectF::new(
                term_outer.x + (term_outer.w - card_w) * 0.5,
                term_outer.y + ((term_outer.h - card_h) * 0.42).max(20.0),
                card_w,
                card_h,
            );
            {
                let mut p = ui.painter();
                p.fill_round_rect(card_rect, 8.0, colors.surface2);
                p.stroke_round_rect(card_rect, 8.0, 1.0, colors.line);
            }
            let mut retry_new_tab = false;
            ui.with_rect(card_rect.inset(16.0), StackLayout::column(8.0), |ui| {
                ui.label_styled("Session could not be started", LabelStyle::Strong);
                ui.label_wrapped(&err_msg, LabelStyle::Secondary);
                ui.row(|ui| {
                    if ui.primary_button("New Tab").clicked {
                        retry_new_tab = true;
                    }
                });
            });
            if retry_new_tab {
                self.open_tab_with(None, None, None);
            }
        }

        // Bell visual flash overlay.
        if let Some(until) = self.tabs[tab_idx].bell_until {
            if elapsed < until {
                let rem_ms = until.saturating_sub(elapsed).as_millis() as f32;
                let frac = (rem_ms / BELL_FLASH_DURATION.as_millis() as f32).clamp(0.0, 1.0);
                let accent = ui.colors().accent;
                let mut p = ui.painter();
                if reduce_motion {
                    p.stroke_rect(term_outer.inset(1.0), 2.0, accent);
                } else {
                    let alpha = round_i32(42.0 * frac).clamp(0, 64) as u8;
                    p.fill_rect(term_outer, Color::rgba(accent.r, accent.g, accent.b, alpha));
                }
                ui.request_repaint_after(Duration::from_millis(24));
            } else {
                self.tabs[tab_idx].bell_until = None;
            }
        }

        // URL preview pill at bottom-left when Ctrl-hovering a clickable link.
        if let Some(ref link) = self.hovered_link {
            let colors = *ui.colors();
            let fonts = *ui.fonts();
            let label = format!("Ctrl+Click: {}", link.uri);
            let pill_w = (ui.measure_text(&label, fonts.caption).w + 16.0)
                .clamp(120.0, (term_outer.w - 24.0).max(120.0));
            let pill_h = 22.0;
            let pill_rect = RectF::new(
                term_outer.x + 8.0,
                term_outer.bottom() - pill_h - 6.0,
                pill_w,
                pill_h,
            );
            let mut p = ui.painter();
            p.fill_round_rect(pill_rect, 4.0, colors.surface2);
            p.stroke_round_rect(pill_rect, 4.0, 1.0, colors.line_strong);
            let mut st = fonts.caption;
            st.color = colors.accent_text.premultiplied();
            p.text_layout(
                Point::new(pill_rect.x + 8.0, pill_rect.y + 4.0),
                &label,
                st,
                &LayoutOptions {
                    max_width: Some((pill_w - 16.0).max(20.0)),
                    ellipsis: Ellipsis::End,
                    align: Align::Left,
                    wrap: Wrap::None,
                    ..LayoutOptions::default()
                },
            );
        }

        // Right-side scrollback scrollbar.
        if show_scrollbar {
            let sb_rect = RectF::new(term_outer.right(), area.y, SCROLLBAR_WIDTH, area.h);
            self.draw_scrollbar(ui, tab_idx, sb_rect, history_len, view_offset, rows);
        }
    }

    fn draw_scrollbar(
        &mut self,
        ui: &mut Ui<'_>,
        tab_idx: usize,
        track: RectF,
        history_len: usize,
        view_offset: usize,
        rows: usize,
    ) {
        let total = history_len.saturating_add(rows).max(1) as f32;
        let thumb_h = ((rows as f32 / total) * track.h).clamp(24.0, track.h);
        let travel = (track.h - thumb_h).max(1.0);
        // view_offset == 0 is bottom (thumb at bottom), view_offset == history_len is top.
        let frac_from_top = 1.0 - (view_offset as f32 / history_len.max(1) as f32).clamp(0.0, 1.0);
        let thumb_y = track.y + frac_from_top * travel;
        let thumb_rect = RectF::new(track.x + 2.0, thumb_y, (track.w - 4.0).max(4.0), thumb_h);

        let sb_id = ui.make_id(("terminal_scrollbar", self.tabs[tab_idx].id));
        let resp = ui.interact(sb_id, track, false);
        ui.record_widget(sb_id, "scrollbar", "Scrollback", track);

        let ptr = ui.input().pointer;
        if resp.pressed
            && let Some(pos) = ptr.pos
        {
            if thumb_rect.contains(pos.x, pos.y) {
                self.drag = DragState::Scrollbar {
                    grab_offset_y: pos.y - thumb_rect.y,
                };
            } else {
                // Jump directly to clicked track fraction.
                let new_y = (pos.y - thumb_h * 0.5 - track.y).clamp(0.0, travel);
                let top_frac = new_y / travel;
                let target_offset = round_i32((1.0 - top_frac) * history_len as f32)
                    .clamp(0, history_len as i32) as usize;
                self.set_view_offset(tab_idx, target_offset);
                self.drag = DragState::Scrollbar {
                    grab_offset_y: thumb_h * 0.5,
                };
            }
        }
        if let DragState::Scrollbar { grab_offset_y } = self.drag {
            if ptr.primary_down {
                if let Some(pos) = ptr.pos {
                    let new_y = (pos.y - grab_offset_y - track.y).clamp(0.0, travel);
                    let top_frac = new_y / travel;
                    let target_offset = round_i32((1.0 - top_frac) * history_len as f32)
                        .clamp(0, history_len as i32)
                        as usize;
                    self.set_view_offset(tab_idx, target_offset);
                }
            } else {
                self.drag = DragState::None;
            }
        }

        let colors = *ui.colors();
        let dragging = matches!(self.drag, DragState::Scrollbar { .. });
        let thumb_color = if dragging {
            colors.accent
        } else if resp.hovered {
            colors.text2
        } else {
            colors.line_strong
        };
        let mut p = ui.painter();
        p.fill_rect(track, colors.surface2);
        p.vline(track.x, track.y, track.h, colors.line);
        p.fill_round_rect(thumb_rect, thumb_rect.w * 0.5, thumb_color);
    }

    fn set_view_offset(&mut self, tab_idx: usize, target_offset: usize) {
        if let Some(tab) = self.tabs.get_mut(tab_idx) {
            tab.session.with_shared(|sh| {
                let cur = sh.term.view_offset() as isize;
                let delta = target_offset as isize - cur;
                if delta != 0 {
                    sh.term.scroll_view(delta);
                }
            });
        }
    }

    fn handle_viewport_pointer(
        &mut self,
        ui: &mut Ui<'_>,
        tab_idx: usize,
        term_outer: RectF,
        geom: CellGeometry,
        resp: &fe_ui::Response,
    ) {
        let input = ui.input().clone();
        let ptr = input.pointer;
        let mods = to_term_mods(input.modifiers);

        let (mouse_mode, on_alt, alt_scroll) = self.tabs[tab_idx].session.with_shared(|sh| {
            let m = sh.term.modes();
            (m.mouse, sh.term.alternate_screen(), m.alternate_scroll)
        });
        let report_mouse = mouse_mode != MouseMode::Off && !input.modifiers.shift;

        // Pointer hover cursor shape and Ctrl-link detection.
        if let Some(pos) = ptr.pos
            && term_outer.contains(pos.x, pos.y)
            && !self.context_menu_open
        {
            let (row, col) = geom.point_to_cell(pos.x, pos.y);
            if input.modifiers.ctrl && !report_mouse {
                let found = self.tabs[tab_idx]
                    .session
                    .with_shared(|sh| link_at(&sh.term, row, col));
                self.hovered_link = found;
            } else {
                self.hovered_link = None;
            }
            if self.hovered_link.is_some() {
                ui.set_pointer(PointerShape::Hand);
            } else if !report_mouse {
                ui.set_pointer(PointerShape::Text);
            } else {
                ui.set_pointer(PointerShape::Arrow);
            }
        } else if !matches!(
            self.drag,
            DragState::Selecting | DragState::SelectPending { .. }
        ) {
            self.hovered_link = None;
        }

        // Vertical scroll wheel handling (ignore pure horizontal gestures).
        if ptr.scroll_delta.y.abs() > 0.01 && ptr.pos.is_some_and(|p| term_outer.contains(p.x, p.y))
        {
            if input.modifiers.ctrl {
                if ptr.scroll_delta.y > 0.0 {
                    self.zoom_by(1.0);
                } else if ptr.scroll_delta.y < 0.0 {
                    self.zoom_by(-1.0);
                }
            } else if report_mouse {
                if let Some(pos) = ptr.pos {
                    let (row, col) = geom.point_to_cell(pos.x, pos.y);
                    let btn = if ptr.scroll_delta.y > 0.0 {
                        MouseButton::WheelUp
                    } else {
                        MouseButton::WheelDown
                    };
                    let encoded = self.tabs[tab_idx].session.with_shared(|sh| {
                        sh.term.encode_mouse(MouseEvent {
                            kind: MouseKind::Press(btn),
                            row,
                            col,
                            mods,
                        })
                    });
                    self.tabs[tab_idx].session.write_input(&encoded);
                }
            } else if on_alt && alt_scroll {
                let steps = ((ptr.scroll_delta.y.abs() / 12.0).max(1.0)) as usize;
                let key = if ptr.scroll_delta.y > 0.0 {
                    Key::Up
                } else {
                    Key::Down
                };
                let mut seq = Vec::new();
                self.tabs[tab_idx].session.with_shared(|sh| {
                    for _ in 0..steps.min(6) {
                        seq.extend_from_slice(&sh.term.encode_key(key, Mods::NONE, ""));
                    }
                });
                self.tabs[tab_idx].session.write_input(&seq);
            } else {
                // Positive scroll_delta.y scrolls up (towards older history lines).
                let lines = round_i32(ptr.scroll_delta.y / 12.0);
                let lines = if lines == 0 {
                    if ptr.scroll_delta.y > 0.0 { 1 } else { -1 }
                } else {
                    lines
                };
                self.tabs[tab_idx]
                    .session
                    .with_shared(|sh| sh.term.scroll_view(lines as isize));
            }
        }

        // Mouse reporting mode (when program asked for mouse events and Shift is not held).
        if report_mouse {
            if let Some(pos) = ptr.pos
                && term_outer.contains(pos.x, pos.y)
            {
                let (row, col) = geom.point_to_cell(pos.x, pos.y);
                if let Some(btn) = ptr.just_pressed
                    && let Some(tbtn) = to_term_button(btn)
                {
                    let seq = self.tabs[tab_idx].session.with_shared(|sh| {
                        sh.term.encode_mouse(MouseEvent {
                            kind: MouseKind::Press(tbtn),
                            row,
                            col,
                            mods,
                        })
                    });
                    self.tabs[tab_idx].session.write_input(&seq);
                }
                if let Some(btn) = ptr.just_released
                    && let Some(tbtn) = to_term_button(btn)
                {
                    let seq = self.tabs[tab_idx].session.with_shared(|sh| {
                        sh.term.encode_mouse(MouseEvent {
                            kind: MouseKind::Release(tbtn),
                            row,
                            col,
                            mods,
                        })
                    });
                    self.tabs[tab_idx].session.write_input(&seq);
                }
                let moved = ptr.delta().x.abs() > 0.01 || ptr.delta().y.abs() > 0.01;
                if moved {
                    let held = if ptr.primary_down {
                        Some(MouseButton::Left)
                    } else if ptr.middle_down {
                        Some(MouseButton::Middle)
                    } else if ptr.secondary_down {
                        Some(MouseButton::Right)
                    } else {
                        None
                    };
                    let seq = self.tabs[tab_idx].session.with_shared(|sh| {
                        sh.term.encode_mouse(MouseEvent {
                            kind: MouseKind::Motion(held),
                            row,
                            col,
                            mods,
                        })
                    });
                    self.tabs[tab_idx].session.write_input(&seq);
                }
            }
            return;
        }

        // Right-click opens context menu.
        if resp.secondary_clicked
            && let Some(pos) = ptr.pos
        {
            let (row, col) = geom.point_to_cell(pos.x, pos.y);
            self.context_menu_link = self.tabs[tab_idx]
                .session
                .with_shared(|sh| link_at(&sh.term, row, col));
            self.context_menu_anchor = RectF::new(pos.x, pos.y, 1.0, 1.0);
            self.context_menu_open = true;
            return;
        }

        // Middle-click pastes primary selection.
        if ptr.just_pressed == Some(PointerButton::Middle)
            && ptr.pos.is_some_and(|p| term_outer.contains(p.x, p.y))
        {
            self.paste_primary_selection(ui);
            return;
        }

        // Left button press: Ctrl+Click link, double/triple click word/line selection, or arm char/block selection.
        if ptr.primary_pressed()
            && let Some(pos) = ptr.pos
            && term_outer.contains(pos.x, pos.y)
            && !self.context_menu_open
        {
            let (row, col) = geom.point_to_cell(pos.x, pos.y);
            if input.modifiers.ctrl {
                let target = self.tabs[tab_idx]
                    .session
                    .with_shared(|sh| link_at(&sh.term, row, col));
                if let Some(link) = target {
                    self.open_detected_link(&link.uri);
                    return;
                }
            }
            let clicks = ptr.clicks.max(1);
            if clicks >= 3 {
                self.tabs[tab_idx]
                    .session
                    .with_shared(|sh| sh.term.select_start(row, col, SelectMode::Line));
                self.drag = DragState::Selecting;
            } else if clicks == 2 {
                self.tabs[tab_idx]
                    .session
                    .with_shared(|sh| sh.term.select_start(row, col, SelectMode::Word));
                self.drag = DragState::Selecting;
            } else {
                let mode = if input.modifiers.alt {
                    SelectMode::Block
                } else {
                    SelectMode::Char
                };
                self.tabs[tab_idx]
                    .session
                    .with_shared(|sh| sh.term.clear_selection());
                self.drag = DragState::SelectPending { row, col, mode };
            }
        }

        // Dragging updates selection and auto-scrolls outside viewport bounds.
        if ptr.primary_down
            && let Some(pos) = ptr.pos
        {
            match self.drag {
                DragState::SelectPending { row, col, mode } => {
                    let (cur_r, cur_c) = geom.point_to_cell(pos.x, pos.y);
                    let moved_enough = cur_r != row
                        || cur_c != col
                        || ptr.press_origin.is_some_and(|o| {
                            (pos.x - o.x).abs() > 3.0 || (pos.y - o.y).abs() > 3.0
                        });
                    if moved_enough {
                        self.tabs[tab_idx].session.with_shared(|sh| {
                            sh.term.select_start(row, col, mode);
                            sh.term.select_extend(cur_r, cur_c);
                        });
                        self.drag = DragState::Selecting;
                    }
                }
                DragState::Selecting => {
                    if pos.y < term_outer.y {
                        self.tabs[tab_idx]
                            .session
                            .with_shared(|sh| sh.term.scroll_view(2));
                    } else if pos.y > term_outer.bottom() {
                        self.tabs[tab_idx]
                            .session
                            .with_shared(|sh| sh.term.scroll_view(-2));
                    }
                    let (cur_r, cur_c) = geom.point_to_cell(pos.x, pos.y);
                    self.tabs[tab_idx]
                        .session
                        .with_shared(|sh| sh.term.select_extend(cur_r, cur_c));
                }
                _ => {}
            }
        }

        // Releasing finalizes primary selection.
        if ptr.primary_released() {
            if matches!(self.drag, DragState::Selecting)
                && let Some(sel) = self.tabs[tab_idx]
                    .session
                    .with_shared(|sh| sh.term.selection_text())
                && !sel.is_empty()
            {
                self.primary_selection = sel;
            }
            if matches!(
                self.drag,
                DragState::Selecting | DragState::SelectPending { .. }
            ) {
                self.drag = DragState::None;
            }
        }
    }

    fn handle_terminal_keyboard(&mut self, ui: &mut Ui<'_>) {
        let keys = ui.input().keys.clone();
        let loose_text = ui.input().text.clone();
        let elapsed = ui.input().elapsed;

        let mut sent_any = false;
        let mut consumed_text_from_keys = false;

        for ev in &keys {
            if !ev.is_pressed_or_repeat() {
                continue;
            }
            if self.tabs.is_empty() {
                break;
            }
            // App-level shortcuts handled first (must not forward to child).
            if self.try_handle_shortcut(ui, ev) {
                consumed_text_from_keys = true;
                if self.tabs.is_empty() {
                    break;
                }
                continue;
            }

            if !ev.text.is_empty() {
                consumed_text_from_keys = true;
            }
            let Some(tab) = self.tabs.get_mut(self.active_tab) else {
                break;
            };
            if let Some(term_key) = translate_key(ev) {
                let mods = to_term_mods(ev.modifiers);
                let encoded = tab
                    .session
                    .with_shared(|sh| sh.term.encode_key(term_key, mods, &ev.text));
                if !encoded.is_empty() {
                    if self.config.scroll_on_key {
                        tab.session.with_shared(|sh| sh.term.scroll_to_bottom());
                    }
                    tab.session.write_input(&encoded);
                    sent_any = true;
                }
            }
        }

        // Direct text injection events (e.g. `TestApp::type_text` or IME text without KeyEvent).
        if !consumed_text_from_keys
            && !loose_text.is_empty()
            && let Some(tab) = self.tabs.get_mut(self.active_tab)
        {
            if self.config.scroll_on_key {
                tab.session.with_shared(|sh| sh.term.scroll_to_bottom());
            }
            tab.session.write_input(loose_text.as_bytes());
            sent_any = true;
        }

        if sent_any {
            self.cursor_blink_on = true;
            self.last_blink_toggle = elapsed;
        }
    }

    fn try_handle_shortcut(&mut self, ui: &mut Ui<'_>, ev: &KeyEvent) -> bool {
        let m = ev.modifiers;

        // Ctrl+Shift shortcuts.
        if m.ctrl && m.shift && !m.alt && !m.meta {
            match ev.code {
                KEY_C => {
                    self.copy_selection(ui);
                    return true;
                }
                KEY_V => {
                    self.pending_paste_from_clipboard = true;
                    ui.request_clipboard();
                    return true;
                }
                KEY_A => {
                    self.select_all_active();
                    return true;
                }
                KEY_F => {
                    self.search_open = !self.search_open;
                    if self.search_open {
                        self.search_focus_pending = true;
                    }
                    return true;
                }
                KEY_T => {
                    self.open_tab_with(None, None, None);
                    return true;
                }
                KEY_W => {
                    self.request_close_tab(self.active_tab, ui);
                    return true;
                }
                KEY_K => {
                    self.clear_active_screen();
                    return true;
                }
                KEY_TAB => {
                    if self.tabs.len() > 1 {
                        self.active_tab = if self.active_tab == 0 {
                            self.tabs.len() - 1
                        } else {
                            self.active_tab - 1
                        };
                    }
                    return true;
                }
                KEY_EQUAL => {
                    // Ctrl+Shift+= is Ctrl+ on US keyboards.
                    self.zoom_by(1.0);
                    return true;
                }
                _ => {}
            }
        }

        // Ctrl shortcuts (without Shift/Alt).
        if m.ctrl && !m.shift && !m.alt && !m.meta {
            match ev.code {
                KEY_EQUAL | KEY_KPPLUS => {
                    self.zoom_by(1.0);
                    return true;
                }
                KEY_MINUS | KEY_KPMINUS => {
                    self.zoom_by(-1.0);
                    return true;
                }
                KEY_0 | KEY_KP0 => {
                    self.reset_zoom();
                    return true;
                }
                KEY_COMMA => {
                    self.settings_open = !self.settings_open;
                    return true;
                }
                KEY_TAB | KEY_PAGEDOWN => {
                    if self.tabs.len() > 1 {
                        self.active_tab = (self.active_tab + 1) % self.tabs.len();
                    }
                    return true;
                }
                KEY_PAGEUP => {
                    if self.tabs.len() > 1 {
                        self.active_tab = if self.active_tab == 0 {
                            self.tabs.len() - 1
                        } else {
                            self.active_tab - 1
                        };
                    }
                    return true;
                }
                _ => {
                    if ev.symbol == Some('+') {
                        self.zoom_by(1.0);
                        return true;
                    }
                }
            }
        }

        // Shift scrollback navigation when not on alternate screen.
        if m.shift
            && !m.ctrl
            && !m.alt
            && !m.meta
            && let Some(tab) = self.tabs.get_mut(self.active_tab)
        {
            let on_alt = tab.session.with_shared(|sh| sh.term.alternate_screen());
            if !on_alt {
                match ev.code {
                    KEY_PAGEUP => {
                        tab.session.with_shared(|sh| {
                            let step = sh.term.rows().saturating_sub(1).max(1) as isize;
                            sh.term.scroll_view(step);
                        });
                        return true;
                    }
                    KEY_PAGEDOWN => {
                        tab.session.with_shared(|sh| {
                            let step = sh.term.rows().saturating_sub(1).max(1) as isize;
                            sh.term.scroll_view(-step);
                        });
                        return true;
                    }
                    KEY_HOME => {
                        tab.session.with_shared(|sh| {
                            let max = sh.term.history_len() as isize;
                            sh.term.scroll_view(max);
                        });
                        return true;
                    }
                    KEY_END => {
                        tab.session.with_shared(|sh| sh.term.scroll_to_bottom());
                        return true;
                    }
                    _ => {}
                }
            }
        }

        // Alt+1..9 tab switching.
        if m.alt && !m.ctrl && !m.shift && !m.meta {
            let digit = match ev.code {
                KEY_1 => Some(0),
                KEY_2 => Some(1),
                KEY_3 => Some(2),
                KEY_4 => Some(3),
                KEY_5 => Some(4),
                KEY_6 => Some(5),
                KEY_7 => Some(6),
                KEY_8 => Some(7),
                KEY_9 => Some(8),
                _ => None,
            };
            if let Some(target) = digit
                && target < self.tabs.len()
            {
                self.active_tab = target;
                return true;
            }
        }

        false
    }

    fn draw_context_menu(&mut self, ui: &mut Ui<'_>) {
        if !self.context_menu_open {
            return;
        }
        let has_sel = self.tabs.get_mut(self.active_tab).is_some_and(|t| {
            t.session
                .with_shared(|sh| sh.term.selection_range().is_some())
        });
        let link_uri = self.context_menu_link.as_ref().map(|l| l.uri.clone());

        let mut items = Vec::new();
        items.push(
            MenuItem::new("Copy")
                .shortcut("Ctrl+Shift+C")
                .enabled(has_sel),
        );
        items.push(MenuItem::new("Paste").shortcut("Ctrl+Shift+V"));
        if link_uri.is_some() {
            items.push(MenuItem::new("Open Link"));
            items.push(MenuItem::new("Copy Link Address"));
        }
        items.push(MenuItem::new("Select All").shortcut("Ctrl+Shift+A"));
        items.push(MenuItem::separator());
        items.push(MenuItem::new("Find...").shortcut("Ctrl+Shift+F"));
        items.push(MenuItem::new("New Tab").shortcut("Ctrl+Shift+T"));
        items.push(MenuItem::new("Clear Screen").shortcut("Ctrl+Shift+K"));
        items.push(MenuItem::separator());
        items.push(MenuItem::new("Preferences...").shortcut("Ctrl+,"));
        items.push(MenuItem::new("Close Tab").shortcut("Ctrl+Shift+W"));

        let popup_id = ui.make_id("terminal_context_menu");
        let picked = ui.context_menu_at(
            popup_id,
            self.context_menu_anchor,
            &mut self.context_menu_open,
            &items,
        );
        if let Some(idx) = picked
            && let Some(item) = items.get(idx)
        {
            match item.label.as_str() {
                "Copy" => self.copy_selection(ui),
                "Paste" => {
                    self.pending_paste_from_clipboard = true;
                    ui.request_clipboard();
                }
                "Open Link" => {
                    if let Some(uri) = link_uri {
                        self.open_detected_link(&uri);
                    }
                }
                "Copy Link Address" => {
                    if let Some(uri) = link_uri {
                        self.primary_selection = uri.clone();
                        self.last_clipboard = uri.clone();
                        ui.set_clipboard(uri);
                    }
                }
                "Select All" => self.select_all_active(),
                "Find..." => {
                    self.search_open = true;
                    self.search_focus_pending = true;
                }
                "New Tab" => self.open_tab_with(None, None, None),
                "Clear Screen" => self.clear_active_screen(),
                "Preferences..." => self.settings_open = true,
                "Close Tab" => self.request_close_tab(self.active_tab, ui),
                _ => {}
            }
        }
    }

    fn draw_settings_dialog(&mut self, ui: &mut Ui<'_>) {
        if !self.settings_open {
            return;
        }
        if ui.input().key_pressed(KEY_ESC) {
            self.settings_open = false;
            return;
        }
        let win = ui.window_size();
        let dw = (win.w - 40.0).clamp(320.0, 440.0);
        let dh = (win.h - 40.0).clamp(340.0, 460.0);
        let spec = DialogSpec {
            id: ui.make_id("terminal_preferences_dialog"),
            title: String::from("Terminal Preferences"),
            size: Size::new(dw, dh),
            modal: true,
            native_window: false,
        };

        let mut close_now = false;
        let mut changed = false;

        ui.dialog(spec, |ui| {
            ui.section_title("Color Scheme");
            let names: Vec<&str> = ColorScheme::ALL.iter().map(|s| s.name()).collect();
            let mut selected = ColorScheme::ALL
                .iter()
                .position(|&s| s == self.config.scheme)
                .unwrap_or(0);
            if ui.combo_box("Scheme", &names, &mut selected).changed
                && let Some(&scheme) = ColorScheme::ALL.get(selected)
            {
                self.config.scheme = scheme;
                changed = true;
            }

            ui.space(6.0);
            ui.section_title("Text and Cursor");
            ui.row(|ui| {
                ui.label(&format!(
                    "Font size: {} pt",
                    round_i32(self.config.font_size)
                ));
                if ui.button("-").clicked {
                    self.zoom_by(-1.0);
                    changed = true;
                }
                if ui.button("+").clicked {
                    self.zoom_by(1.0);
                    changed = true;
                }
                if ui.flat_button("Reset").clicked {
                    self.reset_zoom();
                    changed = true;
                }
            });

            let shapes = ["Block", "Underline", "Bar"];
            let mut shape_idx = match self.config.cursor_shape {
                CursorShape::Block => 0,
                CursorShape::Underline => 1,
                CursorShape::Bar => 2,
            };
            if ui.segmented_control(&shapes, &mut shape_idx).changed {
                self.config.cursor_shape = match shape_idx {
                    1 => CursorShape::Underline,
                    2 => CursorShape::Bar,
                    _ => CursorShape::Block,
                };
                // Apply immediately via cursor_shape_override on open tabs without injecting PTY bytes.
                for tab in &mut self.tabs {
                    tab.cursor_shape_override = Some(self.config.cursor_shape);
                }
                changed = true;
            }

            if ui
                .toggle("Blinking cursor", &mut self.config.cursor_blink)
                .changed
            {
                changed = true;
            }
            if ui
                .toggle(
                    "Bold text uses bright colors",
                    &mut self.config.bold_is_bright,
                )
                .changed
            {
                changed = true;
            }
            if ui
                .toggle(
                    "Scroll to bottom on key press",
                    &mut self.config.scroll_on_key,
                )
                .changed
            {
                changed = true;
            }
            if ui
                .toggle(
                    "Confirm closing running programs",
                    &mut self.config.confirm_close,
                )
                .changed
            {
                changed = true;
            }
            if ui
                .toggle(
                    "Allow programs to write clipboard (OSC 52)",
                    &mut self.config.allow_clipboard_write,
                )
                .changed
            {
                changed = true;
            }

            ui.space(8.0);
            ui.row(|ui| {
                if ui.primary_button("Close").clicked {
                    close_now = true;
                }
            });
        });

        if changed {
            self.apply_config_to_tabs();
        }
        if close_now {
            self.settings_open = false;
        }
    }

    fn draw_close_confirmation(&mut self, ui: &mut Ui<'_>) {
        let Some(target) = self.pending_close else {
            return;
        };
        if ui.input().key_pressed(KEY_ESC) {
            self.pending_close = None;
            return;
        }
        let win = ui.window_size();
        let dw = (win.w - 40.0).clamp(280.0, 420.0);
        let dh = 176.0;
        let spec = DialogSpec {
            id: ui.make_id("terminal_close_confirm"),
            title: String::from("Close Running Program?"),
            size: Size::new(dw, dh),
            modal: true,
            native_window: false,
        };
        let body = self.close_warning_text.clone();
        let mut confirmed = false;
        let mut cancelled = false;

        ui.dialog(spec, |ui| {
            ui.label_wrapped(&body, LabelStyle::Body);
            ui.space(12.0);
            ui.row(|ui| {
                if ui.button("Cancel").clicked {
                    cancelled = true;
                }
                if ui.danger_button("Close Anyway").clicked {
                    confirmed = true;
                }
            });
        });

        if cancelled {
            self.pending_close = None;
        } else if confirmed {
            self.pending_close = None;
            match target {
                PendingClose::Tab(idx) => self.close_tab_now(idx, ui),
                PendingClose::Window => {
                    self.close_confirmed = true;
                    ui.close_window();
                }
            }
        }
    }
}

impl App for TerminalApp {
    fn on_close_requested(&mut self) -> bool {
        if self.close_confirmed || !self.config.confirm_close {
            self.save_config_if_dirty();
            return true;
        }
        let mut running_count = 0usize;
        for tab in &mut self.tabs {
            if tab.session.has_running_program() {
                running_count += 1;
            }
        }
        if running_count == 0 {
            self.save_config_if_dirty();
            return true;
        }
        self.close_warning_text = if running_count == 1 {
            String::from(
                "A program is still running in this terminal. Closing the window will stop it.",
            )
        } else {
            format!(
                "{running_count} programs are still running in open tabs. Closing the window will stop them."
            )
        };
        self.pending_close = Some(PendingClose::Window);
        false
    }

    fn on_event(&mut self, event: &UiEvent) {
        if let UiEvent::Configure { width, height, .. } = event {
            let w = round_i32(*width);
            let h = round_i32(*height);
            if w >= MIN_WINDOW_WIDTH_I32
                && h >= MIN_WINDOW_HEIGHT_I32
                && (w, h) != self.last_saved_window_size
            {
                self.config.window_width = *width;
                self.config.window_height = *height;
                self.last_saved_window_size = (w, h);
                self.config_dirty = true;
            }
        }
    }

    fn update(&mut self, ui: &mut Ui<'_>) {
        let elapsed = ui.input().elapsed;
        self.last_elapsed = elapsed;

        // Handle incoming clipboard text when a paste was requested.
        if let Some(clip) = ui.input().clipboard_received.clone() {
            self.last_clipboard = clip.clone();
            if self.pending_paste_from_clipboard {
                self.pending_paste_from_clipboard = false;
                self.paste_text_into_active(&clip);
            }
        }

        self.sync_tab_events_and_theme(ui, elapsed);

        let win = ui.window_size();
        let full_rect = RectF::new(0.0, 0.0, win.w, win.h);
        ui.with_rect(full_rect, StackLayout::column(0.0), |ui| {
            let mut y = 0.0f32;

            // 1. Top tab bar.
            let tab_rect = RectF::new(0.0, y, win.w, TAB_BAR_HEIGHT);
            self.draw_tab_bar(ui, tab_rect);
            y += TAB_BAR_HEIGHT;

            // 2. Optional search bar.
            if self.search_open {
                let search_rect = RectF::new(0.0, y, win.w, SEARCH_BAR_HEIGHT);
                self.draw_search_bar(ui, search_rect);
                y += SEARCH_BAR_HEIGHT;
            }

            // 3. Optional plain-words error or process-exit banner.
            let banner_info: Option<(String, bool)> = if let Some(ref err) = self.last_error {
                Some((err.clone(), true))
            } else if let Some(tab) = self.tabs.get(self.active_tab)
                && !tab.notice_dismissed
                && let Some(ref notice) = tab.notice
            {
                Some((notice.clone(), tab.session.error_message().is_some()))
            } else {
                None
            };
            if let Some((msg, is_err)) = banner_info {
                let banner_rect = RectF::new(0.0, y, win.w, BANNER_HEIGHT);
                self.draw_banner(ui, banner_rect, &msg, is_err);
                y += BANNER_HEIGHT;
            }

            // 4. Main terminal viewport + scrollbar.
            let vp_rect = RectF::new(0.0, y, win.w, (win.h - y).max(40.0));
            self.draw_terminal_viewport(ui, vp_rect);

            // 5. Overlays (context menu, preferences dialog, close confirmation dialog).
            self.draw_context_menu(ui);
            self.draw_settings_dialog(ui);
            self.draw_close_confirmation(ui);
        });

        // Persist config changes lazily.
        self.save_config_if_dirty();
    }
}

const MIN_WINDOW_WIDTH_I32: i32 = 420;
const MIN_WINDOW_HEIGHT_I32: i32 = 260;

fn draw_bar_icon_button(
    ui: &mut Ui<'_>,
    icon: &str,
    label: &str,
    rect: RectF,
    active: bool,
) -> bool {
    let id = ui.make_id(("tabbar_btn", label));
    let resp = ui.interact(id, rect, true);
    ui.record_widget(id, "button", label, rect);
    let colors = *ui.colors();
    let bg = if active {
        colors.accent_soft
    } else if resp.pressed {
        colors.pressed
    } else if resp.hovered {
        colors.hover
    } else {
        Color::TRANSPARENT
    };
    let fg = if active {
        colors.accent_text
    } else if resp.hovered {
        colors.text
    } else {
        colors.text2
    };
    let mut p = ui.painter();
    if bg.a > 0 {
        p.fill_round_rect(rect, 4.0, bg);
    }
    p.icon(icon, rect.inset(5.0), fg);
    resp.clicked
}

fn to_term_mods(m: Modifiers) -> Mods {
    Mods {
        shift: m.shift,
        alt: m.alt,
        ctrl: m.ctrl,
        meta: m.meta,
    }
}

fn to_term_button(btn: PointerButton) -> Option<MouseButton> {
    match btn {
        PointerButton::Primary => Some(MouseButton::Left),
        PointerButton::Middle => Some(MouseButton::Middle),
        PointerButton::Secondary => Some(MouseButton::Right),
        _ => None,
    }
}

fn translate_key(ev: &KeyEvent) -> Option<Key> {
    let special = match ev.code {
        KEY_ENTER => Some(Key::Enter),
        KEY_KPENTER => Some(Key::KeypadEnter),
        KEY_TAB => Some(Key::Tab),
        KEY_BACKSPACE => Some(Key::Backspace),
        KEY_ESC => Some(Key::Escape),
        KEY_UP => Some(Key::Up),
        KEY_DOWN => Some(Key::Down),
        KEY_LEFT => Some(Key::Left),
        KEY_RIGHT => Some(Key::Right),
        KEY_HOME => Some(Key::Home),
        KEY_END => Some(Key::End),
        KEY_PAGEUP => Some(Key::PageUp),
        KEY_PAGEDOWN => Some(Key::PageDown),
        KEY_INSERT => Some(Key::Insert),
        KEY_DELETE => Some(Key::Delete),
        KEY_F1 => Some(Key::F(1)),
        KEY_F2 => Some(Key::F(2)),
        KEY_F3 => Some(Key::F(3)),
        KEY_F4 => Some(Key::F(4)),
        KEY_F5 => Some(Key::F(5)),
        KEY_F6 => Some(Key::F(6)),
        KEY_F7 => Some(Key::F(7)),
        KEY_F8 => Some(Key::F(8)),
        KEY_F9 => Some(Key::F(9)),
        KEY_F10 => Some(Key::F(10)),
        KEY_F11 => Some(Key::F(11)),
        KEY_F12 => Some(Key::F(12)),
        KEY_KP0 | KEY_KP1 | KEY_KP2 | KEY_KP3 | KEY_KP4 | KEY_KP5 | KEY_KP6 | KEY_KP7 | KEY_KP8
        | KEY_KP9 | KEY_KPDOT | KEY_KPPLUS | KEY_KPMINUS | KEY_KPASTERISK | KEY_KPSLASH
        | KEY_KPEQUAL
            if !ev.modifiers.num_lock =>
        {
            match ev.code {
                KEY_KP0 => Some(Key::Keypad('0')),
                KEY_KP1 => Some(Key::Keypad('1')),
                KEY_KP2 => Some(Key::Keypad('2')),
                KEY_KP3 => Some(Key::Keypad('3')),
                KEY_KP4 => Some(Key::Keypad('4')),
                KEY_KP5 => Some(Key::Keypad('5')),
                KEY_KP6 => Some(Key::Keypad('6')),
                KEY_KP7 => Some(Key::Keypad('7')),
                KEY_KP8 => Some(Key::Keypad('8')),
                KEY_KP9 => Some(Key::Keypad('9')),
                KEY_KPDOT => Some(Key::Keypad('.')),
                KEY_KPPLUS => Some(Key::Keypad('+')),
                KEY_KPMINUS => Some(Key::Keypad('-')),
                KEY_KPASTERISK => Some(Key::Keypad('*')),
                KEY_KPSLASH => Some(Key::Keypad('/')),
                KEY_KPEQUAL => Some(Key::Keypad('=')),
                _ => None,
            }
        }
        _ => None,
    };
    if special.is_some() {
        return special;
    }
    if let Some(sym) = ev.symbol {
        return Some(Key::Char(sym));
    }
    let mut chars = ev.text.chars();
    if let (Some(ch), None) = (chars.next(), chars.next()) {
        return Some(Key::Char(ch));
    }
    None
}
