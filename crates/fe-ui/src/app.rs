//! Application trait, window configuration, background thread wake proxy, and compositor loop.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use core::time::Duration;

pub use fe_display::WindowId;
use fe_display::{
    Appearance, Connection, Event, Notification, PointerShape, Request, StateRequest, WindowBuffer,
    WindowKind, WindowSpec,
};
use fe_font::{Family, FontSet, GlyphCache};
use fe_gfx::{Point, RectF, ShadowCache, Surface};
use fe_theme::Theme;
use fe_ulib::fs;
use fe_ulib::time::Instant;

use crate::context::{
    DialogSpec, OverlayKind, OverlayLayer, PopupSpec, StateStore, ThemeContext, Ui, WidgetRecord,
};
use crate::event::{InputState, UiEvent};
use crate::geom::{Size, round_f32, to_display_rect};
use crate::id::Id;
use crate::paint::{DamageTracker, PaintList, render_paint_list};

/// Default [`WindowId`] assigned to the primary application window.
pub const PRIMARY_WINDOW: WindowId = 1;

/// Returns the stable application key assigned to the primary window.
pub fn primary_window_key() -> Id {
    Id::new("primary_window")
}

/// Core trait implemented by every Ferrite graphical application.
pub trait App {
    /// Describes the primary window UI for the current frame.
    fn update(&mut self, ui: &mut Ui<'_>);

    /// Describes the UI for a specific window (`window_id`, with [`Ui::window_key`] set).
    ///
    /// Single-window applications only need to implement [`App::update`]. Multi-window
    /// applications can override this method or inspect [`Ui::window_id`] / [`Ui::window_key`]
    /// directly inside [`App::update`].
    fn update_window(&mut self, window_id: WindowId, ui: &mut Ui<'_>) {
        let _ = window_id;
        self.update(ui);
    }

    /// Called when the user or compositor requests closing the window.
    ///
    /// Return `true` to allow closing or `false` to keep the window open.
    fn on_close_requested(&mut self) -> bool {
        true
    }

    /// Called when the user or compositor requests closing a specific window.
    ///
    /// Defaults to [`App::on_close_requested`].
    fn on_window_close_requested(&mut self, window_id: WindowId) -> bool {
        let _ = window_id;
        self.on_close_requested()
    }

    /// Optional low-level hook invoked for each normalized [`UiEvent`] before [`App::update`].
    fn on_event(&mut self, _event: &UiEvent) {}

    /// Optional low-level hook invoked for each normalized [`UiEvent`] targeting `window_id`.
    ///
    /// Defaults to [`App::on_event`].
    fn on_window_event(&mut self, window_id: WindowId, event: &UiEvent) {
        let _ = window_id;
        self.on_event(event);
    }

    /// Optional hook invoked after a secondary window identified by `key` is created.
    fn on_window_opened(&mut self, _window_id: WindowId, _key: Id) {}

    /// Optional hook invoked after a window identified by `key` is closed.
    fn on_window_closed(&mut self, _window_id: WindowId, _key: Id) {}

    /// Optional hook invoked when global theme, accent, or scale changes.
    fn on_appearance_changed(&mut self, _appearance: &Appearance) {}
}

/// Configuration for creating a top-level or secondary application window.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowOptions {
    /// Reverse-DNS application identifier such as `"org.ferrite.files"`.
    pub app_id: String,
    /// Window title displayed in the title bar and taskbar.
    pub title: String,
    /// Optional icon name from `fe-theme`.
    pub icon: String,
    /// Initial logical content size.
    pub size: Size,
    /// Minimum logical content size (`0` means unconstrained).
    pub min_size: Size,
    /// Maximum logical content size (`0` means unconstrained).
    pub max_size: Size,
    /// Compositor window role.
    pub kind: WindowKind,
    /// Optional theme override (defaults to the compositor's appearance).
    pub theme: Option<Theme>,
    /// Optional display scale override (defaults to the compositor's appearance).
    pub scale: Option<f32>,
}

impl Default for WindowOptions {
    fn default() -> WindowOptions {
        WindowOptions {
            app_id: String::from("org.ferrite.app"),
            title: String::from("Ferrite"),
            icon: String::new(),
            size: Size::new(900.0, 600.0),
            min_size: Size::new(320.0, 240.0),
            max_size: Size::ZERO,
            kind: WindowKind::Normal,
            theme: None,
            scale: None,
        }
    }
}

impl WindowOptions {
    /// Creates default window options with `app_id` and `title`.
    pub fn new(app_id: impl Into<String>, title: impl Into<String>) -> WindowOptions {
        WindowOptions {
            app_id: app_id.into(),
            title: title.into(),
            ..WindowOptions::default()
        }
    }

    /// Sets the initial logical window size.
    pub fn size(mut self, width: f32, height: f32) -> WindowOptions {
        self.size = Size::new(width, height);
        self
    }

    /// Sets the minimum logical window size.
    pub fn min_size(mut self, width: f32, height: f32) -> WindowOptions {
        self.min_size = Size::new(width, height);
        self
    }

    /// Sets the maximum logical window size.
    pub fn max_size(mut self, width: f32, height: f32) -> WindowOptions {
        self.max_size = Size::new(width, height);
        self
    }

    /// Sets the application icon name from `fe-theme`.
    pub fn icon(mut self, icon: impl Into<String>) -> WindowOptions {
        self.icon = icon.into();
        self
    }

    /// Sets the compositor [`WindowKind`].
    pub fn kind(mut self, kind: WindowKind) -> WindowOptions {
        self.kind = kind;
        self
    }

    /// Converts logical window options into a screen-pixel `fe-display` [`WindowSpec`].
    pub fn to_window_spec(&self, scale: f32) -> WindowSpec {
        let s = if scale > 0.0 && scale.is_finite() {
            scale
        } else {
            1.0
        };
        let px = |v: f32, min_px: u32| -> u32 {
            let scaled = round_f32(v * s);
            if scaled <= 0.0 {
                min_px
            } else {
                (scaled as u32).max(min_px)
            }
        };
        WindowSpec {
            size: fe_display::Size::new(px(self.size.w, 1), px(self.size.h, 1)),
            min_size: fe_display::Size::new(px(self.min_size.w, 0), px(self.min_size.h, 0)),
            max_size: fe_display::Size::new(px(self.max_size.w, 0), px(self.max_size.h, 0)),
            title: self.title.clone(),
            icon: self.icon.clone(),
            kind: self.kind,
        }
    }
}

/// Commands emitted by [`Ui`] during an update pass and executed by the runtime loop.
#[derive(Clone, Debug, PartialEq)]
pub enum WindowCommand {
    /// Update the window title bar text.
    SetTitle(String),
    /// Change the active pointer cursor shape.
    SetPointer(PointerShape),
    /// Place UTF-8 text into the compositor clipboard.
    SetClipboard(String),
    /// Ask the compositor for the current clipboard text.
    RequestClipboard,
    /// Ask the compositor to maximize, minimize, restore, or fullscreen the window.
    SetState(StateRequest),
    /// Post a desktop notification.
    Notify(Notification),
    /// Open an additional application window identified by `key`.
    OpenWindow {
        /// Stable application key for the secondary window.
        key: Id,
        /// Initial window specification.
        options: Box<WindowOptions>,
    },
    /// Close an open window identified by `key`.
    CloseWindow(Id),
    /// Open a floating popup descriptor without inline content.
    OpenPopup(PopupSpec),
    /// Open a modal or child dialog descriptor without inline content.
    OpenDialog(DialogSpec),
    /// Close the window currently being updated.
    Close,
}

#[derive(Debug, Default)]
struct ProxyInner {
    pending: AtomicBool,
    wake_count: AtomicU64,
}

/// Thread-safe handle allowing background worker threads to wake the UI event loop.
#[derive(Clone, Debug)]
pub struct Proxy {
    inner: Arc<ProxyInner>,
}

impl Default for Proxy {
    fn default() -> Proxy {
        Proxy::new()
    }
}

impl Proxy {
    /// Creates a new wake proxy.
    pub fn new() -> Proxy {
        Proxy {
            inner: Arc::new(ProxyInner::default()),
        }
    }

    /// Signals the UI loop that background work produced new state and a repaint is needed.
    pub fn wake(&self) {
        self.inner.pending.store(true, Ordering::Release);
        self.inner.wake_count.fetch_add(1, Ordering::Relaxed);
    }

    /// Returns true if a wake signal is pending without clearing it.
    pub fn has_pending_wake(&self) -> bool {
        self.inner.pending.load(Ordering::Acquire)
    }

    /// Consumes a pending wake signal, returning true if one was set.
    pub fn take_wake(&self) -> bool {
        self.inner.pending.swap(false, Ordering::AcqRel)
    }

    /// Total number of times [`Proxy::wake`] has been called.
    pub fn wake_count(&self) -> u64 {
        self.inner.wake_count.load(Ordering::Relaxed)
    }
}

/// Loads the system IBM Plex font files from `/usr/share/fonts/plex` when present,
/// falling back to the repository `third_party/fonts/plex` directory on host runs.
pub fn load_system_fonts() -> FontSet {
    let mut set = FontSet::new();
    let dirs = [
        "/usr/share/fonts/plex",
        "third_party/fonts/plex",
        "../../third_party/fonts/plex",
    ];
    let files = [
        (Family::Sans, "IBMPlexSans-Regular.ttf"),
        (Family::Sans, "IBMPlexSans-Medium.ttf"),
        (Family::Sans, "IBMPlexSans-SemiBold.ttf"),
        (Family::Mono, "IBMPlexMono-Regular.ttf"),
        (Family::Mono, "IBMPlexMono-SemiBold.ttf"),
    ];
    for (family, name) in files {
        for dir in dirs {
            let mut path = String::with_capacity(dir.len() + 1 + name.len());
            path.push_str(dir);
            path.push('/');
            path.push_str(name);
            if let Ok(bytes) = fs::read(&path) {
                let _ = set.add(family, bytes);
                break;
            }
        }
    }
    set
}

struct NativeOverlayWindow {
    id: Id,
    window: WindowId,
    rect: RectF,
    buffer: WindowBuffer,
    damage_tracker: DamageTracker,
}

struct RuntimeWindow {
    id: WindowId,
    key: Id,
    buffer: WindowBuffer,
    state: StateStore,
    input: InputState,
    paint: PaintList,
    damage_tracker: DamageTracker,
    widgets: Vec<WidgetRecord>,
    logical_size: Size,
    needs_update: bool,
    last_pointer: PointerShape,
    overlays: Vec<NativeOverlayWindow>,
}

impl RuntimeWindow {
    fn new(id: WindowId, key: Id, logical_size: Size) -> RuntimeWindow {
        RuntimeWindow {
            id,
            key,
            buffer: WindowBuffer::new(id),
            state: StateStore::new(),
            input: InputState::default(),
            paint: PaintList::new(),
            damage_tracker: DamageTracker::new(),
            widgets: Vec::new(),
            logical_size,
            needs_update: true,
            last_pointer: PointerShape::Arrow,
            overlays: Vec::new(),
        }
    }
}

/// Runs a Ferrite graphical application against the display compositor.
pub fn run<A: App>(app: A, options: WindowOptions) -> fe_ulib::Result<()> {
    run_with_proxy(options, |_| app)
}

/// Runs an application while providing a [`Proxy`] handle for background threads to wake the UI.
pub fn run_with_proxy<A: App>(
    options: WindowOptions,
    make_app: impl FnOnce(Proxy) -> A,
) -> fe_ulib::Result<()> {
    let proxy = Proxy::new();
    let mut app = make_app(proxy.clone());

    let mut conn = Connection::connect(&options.app_id)?;
    let mut theme_ctx = ThemeContext::from_appearance(&conn.welcome().appearance);
    if let Some(theme) = options.theme {
        theme_ctx.theme = theme;
    }
    if let Some(scale) = options.scale {
        theme_ctx.scale = scale.clamp(1.0, 2.0);
    }

    let primary_id = conn.create_window(options.to_window_spec(theme_ctx.scale))?;
    let mut windows = vec![RuntimeWindow::new(
        primary_id,
        primary_window_key(),
        options.size,
    )];

    let fonts = load_system_fonts();
    let mut glyphs = GlyphCache::default();
    let mut shadows = ShadowCache::new();
    let mut next_deadline: Option<Instant> = None;
    let mut last_tick = Instant::now();

    loop {
        let any_ready_to_draw = windows
            .iter()
            .any(|w| w.needs_update && !w.buffer.is_pending());
        let timeout = if any_ready_to_draw || proxy.has_pending_wake() {
            Some(Duration::ZERO)
        } else if let Some(deadline) = next_deadline {
            let now = Instant::now();
            Some(
                deadline
                    .saturating_duration_since(now)
                    .min(Duration::from_millis(50)),
            )
        } else {
            Some(Duration::from_millis(50))
        };

        for win in &mut windows {
            win.input.begin_frame();
        }
        let mut received_event = false;
        if let Some(event) = conn.next_event(timeout)? {
            received_event = true;
            handle_compositor_event(&event, &mut windows, &mut theme_ctx, &mut app)?;
            while let Some(more) = conn.next_event(Some(Duration::ZERO))? {
                handle_compositor_event(&more, &mut windows, &mut theme_ctx, &mut app)?;
            }
        }

        if proxy.take_wake() {
            app.on_event(&UiEvent::Wake);
            for win in &mut windows {
                win.needs_update = true;
            }
        }

        let now = Instant::now();
        if let Some(deadline) = next_deadline
            && now >= deadline
        {
            let dt = now.saturating_duration_since(last_tick);
            last_tick = now;
            next_deadline = None;
            for win in &mut windows {
                win.input.apply_event(UiEvent::Tick(dt));
                app.on_window_event(win.id, &UiEvent::Tick(dt));
                win.needs_update = true;
            }
        }

        // Process window close requests.
        let mut close_indices = Vec::new();
        for (idx, win) in windows.iter().enumerate() {
            if win.input.close_requested && app.on_window_close_requested(win.id) {
                close_indices.push(idx);
            }
        }
        for idx in close_indices.into_iter().rev() {
            let win = windows.remove(idx);
            close_runtime_window(&mut conn, win, &mut app);
        }
        if windows.is_empty() || !windows.iter().any(|w| w.id == primary_id) {
            break;
        }

        if !received_event && !windows.iter().any(|w| w.needs_update) {
            continue;
        }

        let mut pending_opens: Vec<(Id, WindowOptions)> = Vec::new();
        let mut pending_close_ids: Vec<WindowId> = Vec::new();
        let mut pending_close_keys: Vec<Id> = Vec::new();

        for win in &mut windows {
            if !win.needs_update || win.buffer.width() == 0 || win.buffer.height() == 0 {
                continue;
            }

            let mut ui = Ui::new_for_window(
                win.id,
                win.key,
                win.logical_size,
                &theme_ctx,
                &win.input,
                &mut win.state,
                &mut win.paint,
                &fonts,
                &mut win.widgets,
            );
            ui.set_native_overlays(true);
            app.update_window(win.id, &mut ui);
            let frame_out = ui.finish_frame();

            if let Some(delay) = frame_out.repaint_after {
                let candidate = Instant::now().checked_add(delay);
                next_deadline = match (next_deadline, candidate) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
            }
            if frame_out.pointer_shape != win.last_pointer {
                win.last_pointer = frame_out.pointer_shape;
                conn.send(&Request::SetPointer {
                    window: win.id,
                    shape: frame_out.pointer_shape,
                })?;
            }
            for cmd in frame_out.commands {
                match cmd {
                    WindowCommand::SetTitle(title) => {
                        conn.send(&Request::SetTitle {
                            window: win.id,
                            title,
                        })?;
                    }
                    WindowCommand::SetPointer(shape) => {
                        win.last_pointer = shape;
                        conn.send(&Request::SetPointer {
                            window: win.id,
                            shape,
                        })?;
                    }
                    WindowCommand::SetClipboard(text) => {
                        conn.send(&Request::SetClipboard { text })?;
                    }
                    WindowCommand::RequestClipboard => {
                        conn.send(&Request::RequestClipboard)?;
                    }
                    WindowCommand::SetState(req) => {
                        conn.send(&Request::SetState {
                            window: win.id,
                            state: req,
                        })?;
                    }
                    WindowCommand::Notify(notification) => {
                        conn.send(&Request::Notify(notification))?;
                    }
                    WindowCommand::OpenWindow { key, options } => {
                        pending_opens.push((key, *options));
                    }
                    WindowCommand::CloseWindow(key) => {
                        pending_close_keys.push(key);
                    }
                    WindowCommand::Close => {
                        pending_close_ids.push(win.id);
                    }
                    WindowCommand::OpenPopup(_) | WindowCommand::OpenDialog(_) => {}
                }
            }

            sync_native_overlays(
                &mut conn,
                win,
                &frame_out.overlays,
                &theme_ctx,
                &fonts,
                &mut glyphs,
                &mut shadows,
            )?;

            if let Some(frame) = win.buffer.frame()? {
                let w = frame.width as i32;
                let h = frame.height as i32;
                let damage =
                    win.damage_tracker
                        .diff(&win.paint, w, h, theme_ctx.scale, frame.fresh);
                if frame.fresh || !damage.is_empty() {
                    if let Some(mut surface) =
                        Surface::borrowed(frame.pixels, w, h, frame.width as usize)
                    {
                        let damage_opt = if frame.fresh { None } else { Some(&damage) };
                        render_paint_list(
                            &win.paint,
                            &mut surface,
                            theme_ctx.scale,
                            damage_opt,
                            &fonts,
                            &mut glyphs,
                            &mut shadows,
                        );
                    }
                    let wire_damage: Vec<fe_display::Rect> = damage
                        .rects()
                        .iter()
                        .copied()
                        .map(to_display_rect)
                        .collect();
                    win.buffer.commit(&mut conn, &wire_damage)?;
                }
                win.needs_update = false;
            }
        }

        // Open requested secondary windows (idempotent by key).
        for (key, win_opts) in pending_opens {
            if windows.iter().any(|w| w.key == key) {
                continue;
            }
            let new_id = conn.create_window(win_opts.to_window_spec(theme_ctx.scale))?;
            windows.push(RuntimeWindow::new(new_id, key, win_opts.size));
            app.on_window_opened(new_id, key);
        }

        // Close windows requested via commands.
        let mut idx = windows.len();
        while idx > 0 {
            idx -= 1;
            let should_remove = pending_close_ids.contains(&windows[idx].id)
                || pending_close_keys.contains(&windows[idx].key);
            if should_remove {
                let win = windows.remove(idx);
                close_runtime_window(&mut conn, win, &mut app);
            }
        }

        if windows.is_empty() || !windows.iter().any(|w| w.id == primary_id) {
            break;
        }
    }

    for win in windows {
        for ov in win.overlays {
            let _ = conn.send(&Request::Close { window: ov.window });
        }
        let _ = conn.send(&Request::Close { window: win.id });
    }
    Ok(())
}

fn close_runtime_window<A: App>(conn: &mut Connection, win: RuntimeWindow, app: &mut A) {
    for ov in win.overlays {
        let _ = conn.send(&Request::Close { window: ov.window });
    }
    let _ = conn.send(&Request::Close { window: win.id });
    app.on_window_closed(win.id, win.key);
}

#[allow(clippy::too_many_arguments)]
fn sync_native_overlays(
    conn: &mut Connection,
    win: &mut RuntimeWindow,
    overlays: &[OverlayLayer],
    theme_ctx: &ThemeContext,
    fonts: &FontSet,
    glyphs: &mut GlyphCache,
    shadows: &mut ShadowCache,
) -> fe_ulib::Result<()> {
    let native_layers: Vec<&OverlayLayer> = overlays
        .iter()
        .filter(|layer| layer.is_native_window())
        .collect();

    // Close overlay windows no longer emitted this frame.
    let mut i = win.overlays.len();
    while i > 0 {
        i -= 1;
        if !native_layers.iter().any(|l| l.id() == win.overlays[i].id) {
            let removed = win.overlays.remove(i);
            let _ = conn.send(&Request::Close {
                window: removed.window,
            });
        }
    }

    let scale = theme_ctx.scale;
    for layer in native_layers {
        let id = layer.id();
        let pos = if let Some(idx) = win.overlays.iter().position(|o| o.id == id) {
            let old_rect = win.overlays[idx].rect;
            let ov_win = win.overlays[idx].window;
            if layer.is_popup() {
                let old_x = round_f32(old_rect.x * scale) as i32;
                let old_y = round_f32(old_rect.y * scale) as i32;
                let new_x = round_f32(layer.rect.x * scale) as i32;
                let new_y = round_f32(layer.rect.y * scale) as i32;
                if old_x != new_x || old_y != new_y {
                    conn.send(&Request::Move {
                        window: ov_win,
                        x: new_x,
                        y: new_y,
                    })?;
                }
            }
            let old_w = (round_f32(old_rect.w * scale) as u32).max(1);
            let old_h = (round_f32(old_rect.h * scale) as u32).max(1);
            let new_w = (round_f32(layer.rect.w * scale) as u32).max(1);
            let new_h = (round_f32(layer.rect.h * scale) as u32).max(1);
            if old_w != new_w || old_h != new_h {
                conn.send(&Request::Resize {
                    window: ov_win,
                    width: new_w,
                    height: new_h,
                })?;
                win.overlays[idx].damage_tracker.invalidate();
            }
            win.overlays[idx].rect = layer.rect;
            idx
        } else {
            let px_w = (round_f32(layer.rect.w * scale) as u32).max(1);
            let px_h = (round_f32(layer.rect.h * scale) as u32).max(1);
            let (title, kind) = match &layer.kind {
                OverlayKind::Popup(spec) => (
                    spec.label.clone(),
                    WindowKind::Popup {
                        parent: win.id,
                        x: round_f32(layer.rect.x * scale) as i32,
                        y: round_f32(layer.rect.y * scale) as i32,
                    },
                ),
                OverlayKind::Dialog(spec) => {
                    (spec.title.clone(), WindowKind::Dialog { parent: win.id })
                }
            };
            let spec = WindowSpec::new(kind, px_w, px_h, &title);
            let ov_win = conn.create_window(spec)?;
            win.overlays.push(NativeOverlayWindow {
                id,
                window: ov_win,
                rect: layer.rect,
                buffer: WindowBuffer::new(ov_win),
                damage_tracker: DamageTracker::new(),
            });
            win.overlays.len() - 1
        };

        let ov = &mut win.overlays[pos];
        if ov.buffer.width() == 0 || ov.buffer.height() == 0 {
            continue;
        }
        if let Some(frame) = ov.buffer.frame()? {
            let bg = if layer.is_popup() {
                theme_ctx.colors().surface2
            } else {
                theme_ctx.colors().surface
            };
            let local_paint = layer.local_paint_list(bg);
            let w = frame.width as i32;
            let h = frame.height as i32;
            let damage = ov
                .damage_tracker
                .diff(&local_paint, w, h, scale, frame.fresh);
            if frame.fresh || !damage.is_empty() {
                if let Some(mut surface) =
                    Surface::borrowed(frame.pixels, w, h, frame.width as usize)
                {
                    let damage_opt = if frame.fresh { None } else { Some(&damage) };
                    render_paint_list(
                        &local_paint,
                        &mut surface,
                        scale,
                        damage_opt,
                        fonts,
                        glyphs,
                        shadows,
                    );
                }
                let wire_damage: Vec<fe_display::Rect> = damage
                    .rects()
                    .iter()
                    .copied()
                    .map(to_display_rect)
                    .collect();
                ov.buffer.commit(conn, &wire_damage)?;
            }
        }
    }
    Ok(())
}

fn translate_overlay_event(event: UiEvent, origin: RectF) -> Option<UiEvent> {
    let shift = |p: Point| Point::new(p.x + origin.x, p.y + origin.y);
    match event {
        UiEvent::PointerEnter { pos } => Some(UiEvent::PointerEnter { pos: shift(pos) }),
        UiEvent::PointerMove { pos } => Some(UiEvent::PointerMove { pos: shift(pos) }),
        UiEvent::PointerLeave => Some(UiEvent::PointerLeave),
        UiEvent::PointerButton {
            pos,
            button,
            pressed,
            clicks,
            modifiers,
        } => Some(UiEvent::PointerButton {
            pos: shift(pos),
            button,
            pressed,
            clicks,
            modifiers,
        }),
        UiEvent::Scroll {
            pos,
            delta,
            modifiers,
        } => Some(UiEvent::Scroll {
            pos: shift(pos),
            delta,
            modifiers,
        }),
        UiEvent::Key(key) => Some(UiEvent::Key(key)),
        UiEvent::Text(text) => Some(UiEvent::Text(text)),
        UiEvent::PopupDismissed | UiEvent::CloseRequested => Some(UiEvent::PopupDismissed),
        UiEvent::Configure { .. }
        | UiEvent::Focus(_)
        | UiEvent::AppearanceChanged(_)
        | UiEvent::Clipboard(_)
        | UiEvent::Wake
        | UiEvent::Tick(_) => None,
    }
}

fn handle_compositor_event<A: App>(
    event: &Event,
    windows: &mut [RuntimeWindow],
    theme_ctx: &mut ThemeContext,
    app: &mut A,
) -> fe_ulib::Result<()> {
    if let Event::AppearanceChanged(appearance) = event {
        theme_ctx.apply_appearance(appearance);
        app.on_appearance_changed(appearance);
        let inv = 1.0 / theme_ctx.scale;
        for win in windows.iter_mut() {
            if win.buffer.width() > 0 && win.buffer.height() > 0 {
                win.logical_size = Size::new(
                    win.buffer.width() as f32 * inv,
                    win.buffer.height() as f32 * inv,
                );
            }
            win.damage_tracker.invalidate();
            for ov in &mut win.overlays {
                ov.damage_tracker.invalidate();
            }
            win.needs_update = true;
        }
        return Ok(());
    }

    if let Some(target_win) = event.window() {
        for win in windows.iter_mut() {
            if win.id == target_win {
                if win.buffer.handle_event(event) {
                    return Ok(());
                }
                if let Event::Configure { width, height, .. } = event {
                    win.buffer.resize(*width, *height)?;
                    let inv = 1.0 / theme_ctx.scale;
                    win.logical_size = Size::new(*width as f32 * inv, *height as f32 * inv);
                    win.needs_update = true;
                }
                if let Some(ui_event) = UiEvent::from_display(event, theme_ctx.scale) {
                    app.on_window_event(win.id, &ui_event);
                    win.input.apply_event(ui_event);
                    win.needs_update = true;
                }
                return Ok(());
            }
            for ov in &mut win.overlays {
                if ov.window == target_win {
                    if ov.buffer.handle_event(event) {
                        return Ok(());
                    }
                    if let Event::Configure { width, height, .. } = event {
                        ov.buffer.resize(*width, *height)?;
                        ov.damage_tracker.invalidate();
                        win.needs_update = true;
                        return Ok(());
                    }
                    if let Some(ui_event) = UiEvent::from_display(event, theme_ctx.scale)
                        && let Some(mapped) = translate_overlay_event(ui_event, ov.rect)
                    {
                        app.on_window_event(win.id, &mapped);
                        win.input.apply_event(mapped);
                        win.needs_update = true;
                    }
                    return Ok(());
                }
            }
        }
        return Ok(());
    }

    if let Some(ui_event) = UiEvent::from_display(event, theme_ctx.scale)
        && !windows.is_empty()
    {
        let idx = windows
            .iter()
            .position(|w| w.input.window_focused)
            .unwrap_or(0);
        let target = &mut windows[idx];
        app.on_window_event(target.id, &ui_event);
        target.input.apply_event(ui_event);
        target.needs_update = true;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::{DialogSpec, OverlayKind, OverlayLayer, PopupSpec};
    use crate::event::{KeyAction, KeyEvent, Modifiers, PointerButton, WindowState};
    use crate::geom::{Point, RectF, Size};
    use alloc::format;
    use fe_display::Listener;
    use fe_ulib::process;

    #[derive(Default)]
    struct RecordingApp {
        events: Vec<(WindowId, UiEvent)>,
    }

    impl App for RecordingApp {
        fn update(&mut self, _ui: &mut Ui<'_>) {}

        fn on_window_event(&mut self, window_id: WindowId, event: &UiEvent) {
            self.events.push((window_id, event.clone()));
        }
    }

    fn drain_requests(client: &mut fe_display::ClientConn) -> Vec<Request> {
        let mut out = Vec::new();
        for _ in 0..20 {
            let _ = client.read();
            let mut got_any = false;
            while let Ok(Some(req)) = client.next_request(0) {
                out.push(req);
                got_any = true;
            }
            if !got_any && !out.is_empty() {
                break;
            }
            fe_ulib::thread::sleep(Duration::from_millis(2));
        }
        out
    }

    #[test]
    fn sync_native_overlays_moves_popups_but_never_moves_dialogs() {
        let sock = format!("fe-ui-ov-move-test-{}", process::id());
        let listener = Listener::bind(&sock).expect("bind test display socket");
        let server_thread = fe_ulib::thread::spawn(move || {
            let mut client = loop {
                if let Some(c) = listener.accept().expect("accept") {
                    break c;
                }
                fe_ulib::thread::sleep(Duration::from_millis(2));
            };
            loop {
                client.read().expect("read hello");
                if let Some(Request::Hello { .. }) = client.next_request(0).expect("decode hello") {
                    client
                        .send(&Event::Welcome(fe_display::Welcome {
                            version: fe_display::PROTOCOL_VERSION,
                            screen: fe_display::Size::new(1280, 720),
                            appearance: fe_display::Appearance::default(),
                            keyboard: String::from("us"),
                        }))
                        .expect("send welcome");
                    break;
                }
                fe_ulib::thread::sleep(Duration::from_millis(2));
            }
            client
        });

        let mut conn =
            Connection::connect_to(&sock, "org.ferrite.fe-ui-test", Duration::from_secs(2))
                .expect("client connects");
        let mut client = server_thread.join().expect("server handshake completes");

        let parent_id = conn
            .create_window(WindowSpec::new(WindowKind::Normal, 400, 300, "Parent"))
            .expect("create parent");
        let _ = drain_requests(&mut client);

        let mut win = RuntimeWindow::new(parent_id, primary_window_key(), Size::new(400.0, 300.0));
        let theme_ctx = ThemeContext::default();
        let fonts = FontSet::new();
        let mut glyphs = GlyphCache::new(64);
        let mut shadows = ShadowCache::new();

        let popup_id = Id::new("test_popup");
        let dialog_id = Id::new("test_dialog");
        let initial_layers = vec![
            OverlayLayer {
                kind: OverlayKind::Popup(PopupSpec {
                    id: popup_id,
                    anchor: RectF::new(10.0, 10.0, 80.0, 20.0),
                    size: Size::new(120.0, 80.0),
                    label: String::from("Menu"),
                }),
                rect: RectF::new(10.0, 34.0, 120.0, 80.0),
                paint: PaintList::new(),
                widgets: Vec::new(),
            },
            OverlayLayer {
                kind: OverlayKind::Dialog(DialogSpec {
                    id: dialog_id,
                    title: String::from("Settings"),
                    size: Size::new(200.0, 140.0),
                    modal: true,
                    native_window: true,
                }),
                rect: RectF::new(100.0, 80.0, 200.0, 140.0),
                paint: PaintList::new(),
                widgets: Vec::new(),
            },
        ];

        sync_native_overlays(
            &mut conn,
            &mut win,
            &initial_layers,
            &theme_ctx,
            &fonts,
            &mut glyphs,
            &mut shadows,
        )
        .expect("initial overlay sync");
        let _ = drain_requests(&mut client);

        let popup_win = win
            .overlays
            .iter()
            .find(|o| o.id == popup_id)
            .expect("popup window created")
            .window;
        let dialog_win = win
            .overlays
            .iter()
            .find(|o| o.id == dialog_id)
            .expect("dialog window created")
            .window;

        // Move both popup and dialog, and also resize the dialog.
        let updated_layers = vec![
            OverlayLayer {
                kind: initial_layers[0].kind.clone(),
                rect: RectF::new(42.0, 68.0, 120.0, 80.0),
                paint: PaintList::new(),
                widgets: Vec::new(),
            },
            OverlayLayer {
                kind: initial_layers[1].kind.clone(),
                rect: RectF::new(140.0, 110.0, 240.0, 140.0),
                paint: PaintList::new(),
                widgets: Vec::new(),
            },
        ];

        sync_native_overlays(
            &mut conn,
            &mut win,
            &updated_layers,
            &theme_ctx,
            &fonts,
            &mut glyphs,
            &mut shadows,
        )
        .expect("updated overlay sync");
        let reqs = drain_requests(&mut client);

        assert!(
            reqs.iter().any(|r| matches!(
                r,
                Request::Move { window, x: 42, y: 68 } if *window == popup_win
            )),
            "popup position change must send Request::Move: {reqs:?}"
        );
        assert!(
            !reqs
                .iter()
                .any(|r| matches!(r, Request::Move { window, .. } if *window == dialog_win)),
            "dialog must never receive Request::Move: {reqs:?}"
        );
        assert!(
            reqs.iter().any(|r| matches!(
                r,
                Request::Resize { window, width: 240, height: 140 } if *window == dialog_win
            )),
            "dialog size change should still send Request::Resize: {reqs:?}"
        );
    }

    #[test]
    fn overlay_compositor_events_configure_buffer_dismiss_close_and_filter_parent_events() {
        let parent_id: WindowId = 1;
        let ov_win_id: WindowId = 2;
        let ov_rect = RectF::new(100.0, 50.0, 180.0, 120.0);

        let mut win = RuntimeWindow::new(parent_id, primary_window_key(), Size::new(640.0, 480.0));
        win.input.window_focused = true;
        win.overlays.push(NativeOverlayWindow {
            id: Id::new("ov"),
            window: ov_win_id,
            rect: ov_rect,
            buffer: WindowBuffer::new(ov_win_id),
            damage_tracker: DamageTracker::new(),
        });

        let mut windows = vec![win];
        let mut theme_ctx = ThemeContext::default();
        let mut app = RecordingApp::default();

        // 1. Event::Configure updates ov.buffer only and emits NO parent UiEvent::Configure.
        handle_compositor_event(
            &Event::Configure {
                window: ov_win_id,
                width: 220,
                height: 150,
                state: WindowState::default(),
            },
            &mut windows,
            &mut theme_ctx,
            &mut app,
        )
        .expect("configure succeeds");
        assert_eq!(windows[0].overlays[0].buffer.width(), 220);
        assert_eq!(windows[0].overlays[0].buffer.height(), 150);
        assert_eq!(windows[0].logical_size, Size::new(640.0, 480.0));
        assert!(app.events.is_empty());

        // 2. Event::CloseRequested maps to PopupDismissed and never sets parent close_requested.
        handle_compositor_event(
            &Event::CloseRequested { window: ov_win_id },
            &mut windows,
            &mut theme_ctx,
            &mut app,
        )
        .expect("close requested succeeds");
        assert!(!windows[0].input.close_requested);
        assert!(windows[0].input.popup_dismissed);
        assert_eq!(app.events, vec![(parent_id, UiEvent::PopupDismissed)]);

        // 3. Event::Focus on overlay is NOT forwarded to parent.
        app.events.clear();
        handle_compositor_event(
            &Event::Focus {
                window: ov_win_id,
                focused: false,
            },
            &mut windows,
            &mut theme_ctx,
            &mut app,
        )
        .expect("focus event succeeds");
        assert!(windows[0].input.window_focused);
        assert!(app.events.is_empty());

        // 4. Pointer, scroll, key, and dismissal events are forwarded with translated coordinates.
        handle_compositor_event(
            &Event::Button {
                window: ov_win_id,
                x: 15,
                y: 25,
                button: fe_abi::input::BTN_LEFT,
                pressed: true,
                clicks: 1,
                modifiers: Modifiers::NONE,
            },
            &mut windows,
            &mut theme_ctx,
            &mut app,
        )
        .expect("button event succeeds");
        handle_compositor_event(
            &Event::Wheel {
                window: ov_win_id,
                x: 10,
                y: 20,
                dx: 0,
                dy: -2,
                modifiers: Modifiers::NONE,
            },
            &mut windows,
            &mut theme_ctx,
            &mut app,
        )
        .expect("wheel event succeeds");
        handle_compositor_event(
            &Event::Key {
                window: ov_win_id,
                code: fe_abi::input::KEY_ENTER,
                action: KeyAction::Pressed,
                modifiers: Modifiers::NONE,
                symbol: None,
                text: String::new(),
            },
            &mut windows,
            &mut theme_ctx,
            &mut app,
        )
        .expect("key event succeeds");
        handle_compositor_event(
            &Event::PopupDismissed { window: ov_win_id },
            &mut windows,
            &mut theme_ctx,
            &mut app,
        )
        .expect("popup dismissed succeeds");

        assert_eq!(app.events.len(), 4);
        assert_eq!(
            app.events[0],
            (
                parent_id,
                UiEvent::PointerButton {
                    pos: Point::new(115.0, 75.0),
                    button: PointerButton::Primary,
                    pressed: true,
                    clicks: 1,
                    modifiers: Modifiers::NONE,
                }
            )
        );
        assert!(matches!(
            app.events[1],
            (
                pid,
                UiEvent::Scroll {
                    pos,
                    ..
                }
            ) if pid == parent_id && pos == Point::new(110.0, 70.0)
        ));
        assert_eq!(
            app.events[2],
            (
                parent_id,
                UiEvent::Key(KeyEvent {
                    code: fe_abi::input::KEY_ENTER,
                    action: KeyAction::Pressed,
                    modifiers: Modifiers::NONE,
                    symbol: None,
                    text: String::new(),
                })
            )
        );
        assert_eq!(app.events[3], (parent_id, UiEvent::PopupDismissed));

        // 5. Direct Text event translation passes through, and non-input events return None.
        assert_eq!(
            translate_overlay_event(UiEvent::Text(String::from("hi")), ov_rect),
            Some(UiEvent::Text(String::from("hi")))
        );
        assert_eq!(
            translate_overlay_event(UiEvent::Focus(false), ov_rect),
            None
        );
        assert_eq!(
            translate_overlay_event(
                UiEvent::Configure {
                    width: 100.0,
                    height: 100.0,
                    state: WindowState::default(),
                },
                ov_rect
            ),
            None
        );
    }
}
