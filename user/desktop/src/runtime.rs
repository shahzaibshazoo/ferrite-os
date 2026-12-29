//! Live `fe-display` multi-window compositor client runtime for greeter, lock and session roles.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::time::Duration;

use fe_display::{
    Connection, Event, Request, Size as DisplaySize, WindowBuffer, WindowId, WindowKind, WindowSpec,
};
use fe_font::{FontSet, GlyphCache};
use fe_gfx::{ShadowCache, Surface};
use fe_ui::{
    DamageTracker, Id, InputState, PaintList, Size, StateStore, ThemeContext, Ui, UiEvent,
    WidgetRecord, load_system_fonts, render_paint_list, to_display_rect,
};
use fe_ulib::env;
use fe_ulib::prelude::eprintln;
use fe_ulib::time::Instant;
use fe_users::{Database, User};

use crate::apps::HandlerTable;
use crate::auth::{AuthBackend, CheckpassAuthBackend, DatabaseAuthBackend};
use crate::bar::BAR_HEIGHT;
use crate::config::BarEdge;
use crate::ipc::{
    CommandLauncher, INIT_CONTROL_SOCKET, LiveSystemProbe, ProcessLauncher, SystemProbe,
};
use crate::shell::{DesktopMode, DesktopOutbound, DesktopShell, ShellConfig};

/// Compositor application identifier for the desktop shell.
pub const DESKTOP_APP_ID: &str = "org.ferrite.desktop";

/// Options for launching the live compositor runtime.
#[derive(Clone, Debug)]
pub struct RuntimeOptions {
    /// Lifecycle mode (`Session`, `Greeter`, `Locked`, `FirstBoot`).
    pub mode: DesktopMode,
    /// Root filesystem prefix (`"/"` on live system).
    pub root_dir: String,
    /// Active home directory (`None` for greeter).
    pub home_dir: Option<String>,
    /// Compositor socket name (`None` uses `fe_display::socket_name()`).
    pub display_socket: Option<String>,
    /// Init control socket name (`"init"` by default).
    pub init_socket: String,
    /// Connection timeout when attaching to the compositor.
    pub connect_timeout: Duration,
    /// Optional explicit active user (for `Session` or `Locked`).
    pub active_user: Option<User>,
}

impl Default for RuntimeOptions {
    fn default() -> RuntimeOptions {
        RuntimeOptions {
            mode: DesktopMode::Session,
            root_dir: String::from("/"),
            home_dir: env::var("HOME").ok(),
            display_socket: None,
            init_socket: String::from(INIT_CONTROL_SOCKET),
            connect_timeout: fe_display::CONNECT_TIMEOUT,
            active_user: None,
        }
    }
}

/// Outcome returned when a [`DesktopRuntime`] loop exits cleanly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuntimeExit {
    /// Greeter authenticated `user` and should spawn their desktop session.
    StartSession(User),
    /// User logged out or unlocked a standalone lock process.
    SessionEnded,
    /// Compositor disconnected or closed the primary window.
    Disconnected,
}

struct LayerWindow {
    id: WindowId,
    key: Id,
    buffer: WindowBuffer,
    state: StateStore,
    input: InputState,
    paint: PaintList,
    damage: DamageTracker,
    widgets: Vec<WidgetRecord>,
    pixel_size: DisplaySize,
    logical_size: Size,
    needs_redraw: bool,
}

impl LayerWindow {
    fn new(id: WindowId, key: Id, pixel_size: DisplaySize, logical_size: Size) -> LayerWindow {
        LayerWindow {
            id,
            key,
            buffer: WindowBuffer::new(id),
            state: StateStore::new(),
            input: InputState::default(),
            paint: PaintList::new(),
            damage: DamageTracker::new(),
            widgets: Vec::new(),
            pixel_size,
            logical_size,
            needs_redraw: true,
        }
    }
}

/// Multi-window `fe-display` compositor client driving [`DesktopShell`].
pub struct DesktopRuntime {
    conn: Connection,
    shell: DesktopShell,
    theme_ctx: ThemeContext,
    fonts: FontSet,
    glyphs: GlyphCache,
    shadows: ShadowCache,
    screen: DisplaySize,
    start: Instant,
    last_frame: Instant,
    desktop_win: Option<LayerWindow>,
    bar_win: Option<LayerWindow>,
    overlay_win: Option<LayerWindow>,
    notif_win: Option<LayerWindow>,
    lock_win: Option<LayerWindow>,
    last_reserved_edge: Option<(BarEdge, u32)>,
}

impl DesktopRuntime {
    /// Connects to the compositor and initializes desktop windows for `opts`.
    pub fn connect(
        opts: RuntimeOptions,
        backend: Box<dyn AuthBackend>,
        probe: Box<dyn SystemProbe>,
        launcher: Box<dyn CommandLauncher>,
    ) -> fe_ulib::Result<DesktopRuntime> {
        let socket = opts
            .display_socket
            .clone()
            .unwrap_or_else(fe_display::socket_name);
        let mut conn = Connection::connect_to(&socket, DESKTOP_APP_ID, opts.connect_timeout)?;
        let welcome = conn.welcome().clone();
        let screen = if welcome.screen.width > 0 && welcome.screen.height > 0 {
            welcome.screen
        } else {
            DisplaySize::new(1280, 720)
        };

        let is_session = opts.mode == DesktopMode::Session;
        let has_home = opts.home_dir.is_some();
        let shell_cfg = ShellConfig {
            mode: opts.mode,
            root_dir: opts.root_dir,
            home_dir: opts.home_dir,
            active_user: opts.active_user,
            cache_dir: None,
            init_socket: opts.init_socket,
            execute_init_power: true,
        };
        let mut shell = DesktopShell::new(shell_cfg, backend, probe, launcher);
        if is_session {
            // In session mode, the user's ~/.config/appearance.conf is authoritative: push it to
            // the compositor instead of letting welcome.appearance overwrite user preferences.
            let _ = conn.send(&Request::SetAppearance(
                shell.appearance().to_display_appearance(),
            ));
        } else if !has_home
            && (!welcome.appearance.theme.is_empty() || !welcome.appearance.wallpaper.is_empty())
        {
            shell.on_appearance_changed(&welcome.appearance);
        }
        let theme_ctx = shell.appearance().to_theme_context();

        // Subscribe to window list, notifications and lock state from the compositor.
        let _ = conn.send(&Request::WatchWindows);

        let now = Instant::now();
        let mut rt = DesktopRuntime {
            conn,
            shell,
            theme_ctx,
            fonts: load_system_fonts(),
            glyphs: GlyphCache::default(),
            shadows: ShadowCache::new(),
            screen,
            start: now,
            last_frame: now,
            desktop_win: None,
            bar_win: None,
            overlay_win: None,
            notif_win: None,
            lock_win: None,
            last_reserved_edge: None,
        };
        rt.sync_windows()?;
        Ok(rt)
    }

    /// Underlying [`DesktopShell`].
    pub fn shell(&self) -> &DesktopShell {
        &self.shell
    }

    /// Mutable access to [`DesktopShell`].
    pub fn shell_mut(&mut self) -> &mut DesktopShell {
        &mut self.shell
    }

    /// Active screen pixel dimensions reported by the compositor.
    pub fn screen(&self) -> DisplaySize {
        self.screen
    }

    fn logical_screen(&self) -> Size {
        let s = self.theme_ctx.scale.max(1.0);
        Size::new(self.screen.width as f32 / s, self.screen.height as f32 / s)
    }

    fn ensure_layer_size(
        conn: &mut Connection,
        win: &mut LayerWindow,
        width: u32,
        height: u32,
        logical_size: Size,
    ) {
        if win.pixel_size.width != width || win.pixel_size.height != height {
            let _ = conn.send(&Request::Resize {
                window: win.id,
                width,
                height,
            });
            let _ = win.buffer.resize(width, height);
            win.pixel_size = DisplaySize::new(width, height);
            win.logical_size = logical_size;
            win.damage.invalidate();
            win.needs_redraw = true;
        } else if (win.logical_size.w - logical_size.w).abs() > 0.5
            || (win.logical_size.h - logical_size.h).abs() > 0.5
        {
            win.logical_size = logical_size;
            win.damage.invalidate();
            win.needs_redraw = true;
        }
    }

    /// Ensures the right set of compositor layer windows exist and match screen size for the current [`DesktopMode`].
    pub fn sync_windows(&mut self) -> fe_ulib::Result<()> {
        let scale = self.theme_ctx.scale.max(1.0);
        let logical = self.logical_screen();
        let bar_px = (crate::config::round_f32(BAR_HEIGHT * scale)).max(1) as u32;

        match self.shell.mode() {
            DesktopMode::Session => {
                // Close lock window if returning from lock screen.
                if let Some(lw) = self.lock_win.take() {
                    let _ = self.conn.send(&Request::Close { window: lw.id });
                }
                // Ensure Desktop background window.
                if self.desktop_win.is_none() {
                    let id = self.conn.create_window(WindowSpec::new(
                        WindowKind::Desktop,
                        self.screen.width,
                        self.screen.height,
                        "Desktop",
                    ))?;
                    let mut lw = LayerWindow::new(id, Id::new("desktop_bg"), self.screen, logical);
                    let _ = lw.buffer.resize(self.screen.width, self.screen.height);
                    self.desktop_win = Some(lw);
                } else if let Some(ref mut dw) = self.desktop_win {
                    Self::ensure_layer_size(
                        &mut self.conn,
                        dw,
                        self.screen.width,
                        self.screen.height,
                        logical,
                    );
                }
                // Ensure Bar window + reserved screen inset.
                if self.bar_win.is_none() {
                    let id = self.conn.create_window(WindowSpec::new(
                        WindowKind::Bar,
                        self.screen.width,
                        bar_px,
                        "Panel",
                    ))?;
                    let mut lw = LayerWindow::new(
                        id,
                        Id::new("desktop_bar"),
                        DisplaySize::new(self.screen.width, bar_px),
                        Size::new(logical.w, BAR_HEIGHT),
                    );
                    let _ = lw.buffer.resize(self.screen.width, bar_px);
                    self.bar_win = Some(lw);
                    self.last_reserved_edge = None;
                } else if let Some(ref mut bw) = self.bar_win {
                    Self::ensure_layer_size(
                        &mut self.conn,
                        bw,
                        self.screen.width,
                        bar_px,
                        Size::new(logical.w, BAR_HEIGHT),
                    );
                }
                if let Some(ref bw) = self.bar_win {
                    let edge = self.shell.bar().edge();
                    if self.last_reserved_edge != Some((edge, bar_px)) {
                        let y = match edge {
                            BarEdge::Top => 0,
                            BarEdge::Bottom => self.screen.height.saturating_sub(bar_px) as i32,
                        };
                        let _ = self.conn.send(&Request::Move {
                            window: bw.id,
                            x: 0,
                            y,
                        });
                        let req = self.shell.bar().reserved_request(bw.id, scale);
                        let _ = self.conn.send(&req);
                        self.last_reserved_edge = Some((edge, bar_px));
                    }
                }
                // Ensure Overlay window when launcher, bar popovers, or power dialog is active.
                if self.shell.needs_overlay_window() {
                    if self.overlay_win.is_none() {
                        let id = self.conn.create_window(WindowSpec::new(
                            WindowKind::Overlay,
                            self.screen.width,
                            self.screen.height,
                            "Overlay",
                        ))?;
                        let mut lw =
                            LayerWindow::new(id, Id::new("desktop_overlay"), self.screen, logical);
                        let _ = lw.buffer.resize(self.screen.width, self.screen.height);
                        self.overlay_win = Some(lw);
                    } else if let Some(ref mut ow) = self.overlay_win {
                        Self::ensure_layer_size(
                            &mut self.conn,
                            ow,
                            self.screen.width,
                            self.screen.height,
                            logical,
                        );
                    }
                } else if let Some(ow) = self.overlay_win.take() {
                    let _ = self.conn.send(&Request::Close { window: ow.id });
                }
                // Ensure compact Notification window when toasts or notification center panel are open.
                if self.shell.needs_notification_window() {
                    let notif_logical = self.shell.notification_window_size(logical);
                    let notif_w = crate::config::round_f32(notif_logical.w * scale).max(1) as u32;
                    let notif_h = crate::config::round_f32(notif_logical.h * scale).max(1) as u32;
                    let notif_phys = fe_display::Size::new(
                        notif_w.min(self.screen.width.max(1)),
                        notif_h.min(self.screen.height.max(1)),
                    );
                    if self.notif_win.is_none() {
                        let id = self.conn.create_window(WindowSpec::new(
                            WindowKind::Notification,
                            notif_phys.width,
                            notif_phys.height,
                            "Notifications",
                        ))?;
                        let mut lw = LayerWindow::new(
                            id,
                            Id::new("desktop_notif"),
                            notif_phys,
                            notif_logical,
                        );
                        let _ = lw.buffer.resize(notif_phys.width, notif_phys.height);
                        self.notif_win = Some(lw);
                    } else if let Some(ref mut nw) = self.notif_win {
                        Self::ensure_layer_size(
                            &mut self.conn,
                            nw,
                            notif_phys.width,
                            notif_phys.height,
                            notif_logical,
                        );
                    }
                } else if let Some(nw) = self.notif_win.take() {
                    let _ = self.conn.send(&Request::Close { window: nw.id });
                }
            }
            DesktopMode::Locked | DesktopMode::Greeter | DesktopMode::FirstBoot => {
                // Hide bar, overlays and notifications while locked or in greeter/first-boot.
                if let Some(bw) = self.bar_win.take() {
                    let _ = self.conn.send(&Request::Close { window: bw.id });
                    self.last_reserved_edge = None;
                }
                if let Some(ow) = self.overlay_win.take() {
                    let _ = self.conn.send(&Request::Close { window: ow.id });
                }
                if let Some(nw) = self.notif_win.take() {
                    let _ = self.conn.send(&Request::Close { window: nw.id });
                }
                if self.lock_win.is_none() {
                    let title = match self.shell.mode() {
                        DesktopMode::Locked => "Lock Screen",
                        DesktopMode::Greeter => "Sign In",
                        DesktopMode::FirstBoot => "Ferrite Setup",
                        DesktopMode::Session => "Desktop",
                    };
                    let id = self.conn.create_window(WindowSpec::new(
                        WindowKind::LockScreen,
                        self.screen.width,
                        self.screen.height,
                        title,
                    ))?;
                    let mut lw =
                        LayerWindow::new(id, Id::new("desktop_lock"), self.screen, logical);
                    let _ = lw.buffer.resize(self.screen.width, self.screen.height);
                    self.lock_win = Some(lw);
                    let _ = self.conn.send(&Request::SetLocked { locked: true });
                } else if let Some(ref mut lw) = self.lock_win {
                    Self::ensure_layer_size(
                        &mut self.conn,
                        lw,
                        self.screen.width,
                        self.screen.height,
                        logical,
                    );
                }
            }
        }
        Ok(())
    }

    /// Runs one non-blocking poll/dispatch/render iteration, returning `Some(RuntimeExit)` when done.
    pub fn step(&mut self, wait: Option<Duration>) -> fe_ulib::Result<Option<RuntimeExit>> {
        let mut timeout = wait;
        while let Some(event) = self.conn.next_event(timeout)? {
            timeout = Some(Duration::ZERO);
            self.handle_display_event(event);
        }

        let now = Instant::now();
        let elapsed = now.saturating_duration_since(self.start);
        let dt = now.saturating_duration_since(self.last_frame);
        self.last_frame = now;
        self.shell.tick(elapsed, dt);

        self.theme_ctx = self.shell.appearance().to_theme_context();
        self.sync_windows()?;
        self.render_dirty_windows(elapsed, dt)?;

        let actions = self.shell.drain_outbound();
        for act in actions {
            match act {
                DesktopOutbound::ActivateWindow(window) => {
                    let _ = self.conn.send(&Request::ActivateWindow { window });
                }
                DesktopOutbound::MinimiseWindow(window) => {
                    let _ = self.conn.send(&Request::MinimiseWindow { window });
                }
                DesktopOutbound::CloseWindow(window) => {
                    let _ = self.conn.send(&Request::CloseWindow { window });
                }
                DesktopOutbound::CloseNotification(id) => {
                    let _ = self.conn.send(&Request::CloseNotification { id });
                }
                DesktopOutbound::SetAppearance(appearance) => {
                    self.theme_ctx.apply_appearance(&appearance);
                    let _ = self.conn.send(&Request::SetAppearance(appearance));
                }
                DesktopOutbound::SetLocked(locked) => {
                    let _ = self.conn.send(&Request::SetLocked { locked });
                }
                DesktopOutbound::SetKeyboardLayout(name) => {
                    let _ = self.conn.send(&Request::SetKeyboardLayout { name });
                }
                DesktopOutbound::StartSession(user) => {
                    let _ = self.conn.send(&Request::SetLocked { locked: false });
                    return Ok(Some(RuntimeExit::StartSession(user)));
                }
                DesktopOutbound::EndSession => {
                    return Ok(Some(RuntimeExit::SessionEnded));
                }
                DesktopOutbound::InitPower(_) | DesktopOutbound::Launched { .. } => {}
            }
        }
        Ok(None)
    }

    /// Runs the event loop until exit.
    pub fn run(mut self) -> fe_ulib::Result<RuntimeExit> {
        loop {
            match self.step(Some(Duration::from_millis(50))) {
                Ok(Some(exit)) => return Ok(exit),
                Ok(None) => {}
                Err(fe_ulib::Errno::EPIPE | fe_ulib::Errno::ECONNRESET) => {
                    return Ok(RuntimeExit::Disconnected);
                }
                Err(e) => return Err(e),
            }
        }
    }

    fn handle_display_event(&mut self, event: Event) {
        let elapsed = Instant::now().saturating_duration_since(self.start);
        match event {
            Event::WindowList { windows } => {
                self.shell.on_window_list(windows);
                self.mark_all_dirty();
            }
            Event::WindowChanged(info) => {
                self.shell.on_window_changed(info);
                self.mark_all_dirty();
            }
            Event::WindowRemoved { window } => {
                self.shell.on_window_removed(window);
                self.mark_all_dirty();
            }
            Event::NotificationPosted {
                id,
                app_id,
                notification,
            } => {
                self.shell
                    .on_notification_posted(id, &app_id, &notification, elapsed);
                self.mark_all_dirty();
            }
            Event::NotificationClosed { id } => {
                self.shell.on_notification_closed(id);
                self.mark_all_dirty();
            }
            Event::AppearanceChanged(a) => {
                self.shell.on_appearance_changed(&a);
                self.theme_ctx = self.shell.appearance().to_theme_context();
                self.mark_all_dirty();
            }
            Event::ScreenChanged { screen } => {
                self.screen = screen;
                self.last_reserved_edge = None;
                self.mark_all_dirty();
            }
            Event::LockedChanged { locked } => {
                if locked && self.shell.mode() == DesktopMode::Session {
                    self.shell.lock();
                }
                self.mark_all_dirty();
            }
            other => {
                let scale = self.theme_ctx.scale.max(1.0);
                let target_id = other.window();
                for win in [
                    self.lock_win.as_mut(),
                    self.overlay_win.as_mut(),
                    self.notif_win.as_mut(),
                    self.bar_win.as_mut(),
                    self.desktop_win.as_mut(),
                ]
                .into_iter()
                .flatten()
                {
                    if target_id == Some(win.id) {
                        win.buffer.handle_event(&other);
                        if let Event::Configure { width, height, .. } = other {
                            let _ = win.buffer.resize(width, height);
                            win.pixel_size = DisplaySize::new(width, height);
                            win.logical_size =
                                Size::new(width as f32 / scale, height as f32 / scale);
                            win.damage.invalidate();
                        }
                        if let Some(ui_ev) = UiEvent::from_display(&other, scale) {
                            self.shell.handle_ui_event(&ui_ev);
                            win.input.apply_event(ui_ev);
                        }
                        win.needs_redraw = true;
                        break;
                    }
                }
            }
        }
    }

    fn mark_all_dirty(&mut self) {
        for win in [
            self.lock_win.as_mut(),
            self.overlay_win.as_mut(),
            self.notif_win.as_mut(),
            self.bar_win.as_mut(),
            self.desktop_win.as_mut(),
        ]
        .into_iter()
        .flatten()
        {
            win.needs_redraw = true;
        }
    }

    fn render_dirty_windows(&mut self, elapsed: Duration, dt: Duration) -> fe_ulib::Result<()> {
        let scale = self.theme_ctx.scale.max(1.0);

        if let Some(mut lw) = self.lock_win.take() {
            if lw.needs_redraw {
                render_layer_window(
                    &mut lw,
                    &mut self.conn,
                    &self.theme_ctx,
                    &self.fonts,
                    &mut self.glyphs,
                    &mut self.shadows,
                    scale,
                    elapsed,
                    dt,
                    false,
                    |ui| self.shell.render_composite_no_tick(ui),
                )?;
            }
            self.lock_win = Some(lw);
            return Ok(());
        }

        if let Some(mut dw) = self.desktop_win.take() {
            if dw.needs_redraw {
                render_layer_window(
                    &mut dw,
                    &mut self.conn,
                    &self.theme_ctx,
                    &self.fonts,
                    &mut self.glyphs,
                    &mut self.shadows,
                    scale,
                    elapsed,
                    dt,
                    false,
                    |ui| self.shell.render_wallpaper_layer(ui),
                )?;
            }
            self.desktop_win = Some(dw);
        }

        if let Some(mut bw) = self.bar_win.take() {
            if bw.needs_redraw {
                render_layer_window(
                    &mut bw,
                    &mut self.conn,
                    &self.theme_ctx,
                    &self.fonts,
                    &mut self.glyphs,
                    &mut self.shadows,
                    scale,
                    elapsed,
                    dt,
                    false,
                    |ui| self.shell.render_bar_layer(ui),
                )?;
            }
            self.bar_win = Some(bw);
        }

        if let Some(mut ow) = self.overlay_win.take() {
            if ow.needs_redraw {
                render_layer_window(
                    &mut ow,
                    &mut self.conn,
                    &self.theme_ctx,
                    &self.fonts,
                    &mut self.glyphs,
                    &mut self.shadows,
                    scale,
                    elapsed,
                    dt,
                    true,
                    |ui| self.shell.render_overlay_layer(ui),
                )?;
            }
            self.overlay_win = Some(ow);
        }

        if let Some(mut nw) = self.notif_win.take() {
            if nw.needs_redraw {
                render_layer_window(
                    &mut nw,
                    &mut self.conn,
                    &self.theme_ctx,
                    &self.fonts,
                    &mut self.glyphs,
                    &mut self.shadows,
                    scale,
                    elapsed,
                    dt,
                    true,
                    |ui| self.shell.render_notification_layer(ui),
                )?;
            }
            self.notif_win = Some(nw);
        }

        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn render_layer_window(
    win: &mut LayerWindow,
    conn: &mut Connection,
    theme_ctx: &ThemeContext,
    fonts: &FontSet,
    glyphs: &mut GlyphCache,
    shadows: &mut ShadowCache,
    scale: f32,
    elapsed: Duration,
    dt: Duration,
    transparent: bool,
    draw: impl FnOnce(&mut Ui<'_>),
) -> fe_ulib::Result<()> {
    if win.buffer.is_pending() {
        return Ok(());
    }
    win.input.elapsed = elapsed;
    win.input.dt = dt;
    {
        let mut ui = Ui::new_for_window(
            win.id,
            win.key,
            win.logical_size,
            theme_ctx,
            &win.input,
            &mut win.state,
            &mut win.paint,
            fonts,
            &mut win.widgets,
        );
        draw(&mut ui);
        let _ = ui.finish_frame();
    }
    win.input.begin_frame();

    let Some(frame) = win.buffer.frame()? else {
        return Ok(());
    };
    let (w, h, fresh) = (frame.width as i32, frame.height as i32, frame.fresh);
    if fresh {
        win.damage.invalidate();
    }
    let region = win.damage.diff(&win.paint, w, h, scale, transparent);
    if transparent {
        frame.pixels.fill(0);
    }
    if let Some(mut surface) = Surface::borrowed(frame.pixels, w, h, w as usize) {
        let clip = if fresh || transparent {
            None
        } else {
            Some(&region)
        };
        render_paint_list(
            &win.paint,
            &mut surface,
            scale,
            clip,
            fonts,
            glyphs,
            shadows,
        );
    }
    let damage_rects: Vec<fe_display::Rect> =
        region.rects().iter().map(|r| to_display_rect(*r)).collect();
    if fresh || !damage_rects.is_empty() {
        let _ = win.buffer.commit(conn, &damage_rects)?;
    }
    win.needs_redraw = false;
    Ok(())
}

/// Runs the boot greeter loop: shows the greeter (or first-boot assistant), spawns
/// `/bin/desktop session` as the authenticated user with clean `fe_users::Session` environment,
/// waits for session exit, and returns to the greeter.
pub fn run_greeter_service(root_dir: &str, display_socket: Option<&str>) -> fe_ulib::Result<()> {
    let db = Database::at(root_dir);
    loop {
        let opts = RuntimeOptions {
            mode: DesktopMode::Greeter,
            root_dir: root_dir.to_string(),
            home_dir: None,
            display_socket: display_socket.map(ToString::to_string),
            init_socket: String::from(INIT_CONTROL_SOCKET),
            connect_timeout: fe_display::CONNECT_TIMEOUT,
            active_user: None,
        };
        let backend = Box::new(DatabaseAuthBackend::new(root_dir));
        let probe = Box::new(LiveSystemProbe::new());
        let launcher = Box::new(ProcessLauncher);
        let rt = DesktopRuntime::connect(opts, backend, probe, launcher)?;
        match rt.run()? {
            RuntimeExit::StartSession(user) => match db.session(&user, None) {
                Ok(mut session) => {
                    if let Some(sock) = display_socket {
                        session.set_var("FERRITE_DISPLAY", sock);
                    }
                    let mut cmd = session.command("/bin/desktop");
                    cmd.arg("session");
                    if root_dir != "/" {
                        cmd.arg("--root").arg(root_dir);
                    }
                    match cmd.spawn() {
                        Ok(mut child) => {
                            let _ = child.wait();
                        }
                        Err(e) => {
                            eprintln!(
                                "desktop greeter: failed to start session for {}: {e}",
                                user.name
                            );
                        }
                    }
                }
                Err(e) => {
                    eprintln!(
                        "desktop greeter: failed to open session for {}: {e}",
                        user.name
                    );
                }
            },
            RuntimeExit::SessionEnded | RuntimeExit::Disconnected => break,
        }
    }
    Ok(())
}

/// Runs the user's desktop session connected to the compositor.
pub fn run_session_service(
    root_dir: &str,
    home_dir: Option<&str>,
    display_socket: Option<&str>,
) -> fe_ulib::Result<()> {
    let db = Database::at(root_dir);
    let uid = fe_ulib::process::getuid();
    let user = db.user_by_id(uid).ok().flatten().unwrap_or_else(|| User {
        name: env::var("USER").unwrap_or_else(|_| String::from("user")),
        uid,
        gid: fe_ulib::process::getgid(),
        full_name: String::new(),
        home: home_dir
            .map(ToString::to_string)
            .or_else(|| env::var("HOME").ok())
            .unwrap_or_else(|| String::from("/home/user")),
        shell: String::from("/bin/sh"),
    });
    let home = home_dir
        .map(ToString::to_string)
        .unwrap_or_else(|| user.home.clone());
    let backend: Box<dyn AuthBackend> = if uid == 0 {
        Box::new(DatabaseAuthBackend::new(root_dir))
    } else {
        Box::new(CheckpassAuthBackend::new(user.clone()))
    };
    let opts = RuntimeOptions {
        mode: DesktopMode::Session,
        root_dir: root_dir.to_string(),
        home_dir: Some(home),
        display_socket: display_socket.map(ToString::to_string),
        init_socket: String::from(INIT_CONTROL_SOCKET),
        connect_timeout: fe_display::CONNECT_TIMEOUT,
        active_user: Some(user),
    };
    let rt = DesktopRuntime::connect(
        opts,
        backend,
        Box::new(LiveSystemProbe::new()),
        Box::new(ProcessLauncher),
    )?;
    let _ = rt.run()?;
    Ok(())
}

/// Runs a standalone lock screen process until the active user authenticates.
pub fn run_lock_service(
    root_dir: &str,
    home_dir: Option<&str>,
    display_socket: Option<&str>,
) -> fe_ulib::Result<()> {
    let db = Database::at(root_dir);
    let uid = fe_ulib::process::getuid();
    let user = db.user_by_id(uid).ok().flatten().unwrap_or_else(|| User {
        name: env::var("USER").unwrap_or_else(|_| String::from("user")),
        uid,
        gid: fe_ulib::process::getgid(),
        full_name: String::new(),
        home: home_dir
            .map(ToString::to_string)
            .or_else(|| env::var("HOME").ok())
            .unwrap_or_else(|| String::from("/home/user")),
        shell: String::from("/bin/sh"),
    });
    let home = home_dir
        .map(ToString::to_string)
        .unwrap_or_else(|| user.home.clone());
    let backend: Box<dyn AuthBackend> = if uid == 0 {
        Box::new(DatabaseAuthBackend::new(root_dir))
    } else {
        Box::new(CheckpassAuthBackend::new(user.clone()))
    };
    let opts = RuntimeOptions {
        mode: DesktopMode::Locked,
        root_dir: root_dir.to_string(),
        home_dir: Some(home),
        display_socket: display_socket.map(ToString::to_string),
        init_socket: String::from(INIT_CONTROL_SOCKET),
        connect_timeout: fe_display::CONNECT_TIMEOUT,
        active_user: Some(user),
    };
    let mut rt = DesktopRuntime::connect(
        opts,
        backend,
        Box::new(LiveSystemProbe::new()),
        Box::new(ProcessLauncher),
    )?;
    let _ = rt.conn.send(&Request::SetLocked { locked: true });
    while rt.shell.mode() == DesktopMode::Locked {
        match rt.step(Some(Duration::from_millis(50))) {
            Ok(Some(_)) => break,
            Ok(None) => {}
            Err(fe_ulib::Errno::EPIPE | fe_ulib::Errno::ECONNRESET) => break,
            Err(e) => return Err(e),
        }
    }
    if rt.shell.mode() == DesktopMode::Locked {
        return Err(fe_ulib::Errno::EACCES);
    }
    let _ = rt.conn.send(&Request::SetLocked { locked: false });
    Ok(())
}

/// Opens a file with its registered application handler, returning a descriptive error on failure.
pub fn open_with_handler(
    target: &str,
    root_dir: &str,
    home_dir: Option<&str>,
) -> Result<u32, String> {
    let handlers = HandlerTable::load(root_dir, home_dir);
    handlers
        .open_file(target)
        .map_err(|e| format!("open: {target}: {e}"))
}
