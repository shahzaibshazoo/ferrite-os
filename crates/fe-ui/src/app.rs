//! Application trait, window configuration, background thread wake proxy, and compositor loop.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use core::time::Duration;

use fe_display::{
    Appearance, Connection, Event, Notification, PointerShape, Request, StateRequest, WindowBuffer,
    WindowKind, WindowSpec,
};
use fe_font::{Family, FontSet, GlyphCache};
use fe_gfx::{ShadowCache, Surface};
use fe_theme::Theme;
use fe_ulib::fs;
use fe_ulib::time::Instant;

use crate::context::{DialogSpec, PopupSpec, StateStore, ThemeContext, Ui, WidgetRecord};
use crate::event::{InputState, UiEvent};
use crate::geom::{Size, round_f32, to_display_rect};
use crate::paint::{DamageTracker, PaintList, render_paint_list};

/// Core trait implemented by every Ferrite graphical application.
pub trait App {
    /// Describes the entire window UI for the current frame.
    fn update(&mut self, ui: &mut Ui<'_>);

    /// Called when the user or compositor requests closing the window.
    ///
    /// Return `true` to allow closing or `false` to keep the window open.
    fn on_close_requested(&mut self) -> bool {
        true
    }

    /// Optional low-level hook invoked for each normalized [`UiEvent`] before [`App::update`].
    fn on_event(&mut self, _event: &UiEvent) {}

    /// Optional hook invoked when global theme, accent, or scale changes.
    fn on_appearance_changed(&mut self, _appearance: &Appearance) {}
}

/// Configuration for creating a top-level application window.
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
    /// Open an additional application window.
    OpenWindow(Box<WindowOptions>),
    /// Open a floating popup window.
    OpenPopup(PopupSpec),
    /// Open a modal or child dialog window.
    OpenDialog(DialogSpec),
    /// Close the current window.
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

/// Loads the system IBM Plex font files from `/usr/share/fonts/plex` when present.
pub fn load_system_fonts() -> FontSet {
    let mut set = FontSet::new();
    let files = [
        (
            Family::Sans,
            "/usr/share/fonts/plex/IBMPlexSans-Regular.ttf",
        ),
        (Family::Sans, "/usr/share/fonts/plex/IBMPlexSans-Medium.ttf"),
        (
            Family::Sans,
            "/usr/share/fonts/plex/IBMPlexSans-SemiBold.ttf",
        ),
        (
            Family::Mono,
            "/usr/share/fonts/plex/IBMPlexMono-Regular.ttf",
        ),
        (
            Family::Mono,
            "/usr/share/fonts/plex/IBMPlexMono-SemiBold.ttf",
        ),
    ];
    for (family, path) in files {
        if let Ok(bytes) = fs::read(path) {
            let _ = set.add(family, bytes);
        }
    }
    set
}

/// Runs a single-window Ferrite graphical application against the display compositor.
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

    let window = conn.create_window(options.to_window_spec(theme_ctx.scale))?;
    let mut buffer = WindowBuffer::new(window);
    let fonts = load_system_fonts();
    let mut glyphs = GlyphCache::default();
    let mut shadows = ShadowCache::new();
    let mut state = StateStore::new();
    let mut input = InputState::default();
    let mut paint = PaintList::new();
    let mut damage_tracker = DamageTracker::new();
    let mut widgets: Vec<WidgetRecord> = Vec::new();
    let mut logical_size = options.size;
    let mut needs_update = true;
    let mut next_deadline: Option<Instant> = None;
    let mut last_pointer = PointerShape::Arrow;
    let mut last_tick = Instant::now();

    loop {
        let timeout = if buffer.is_pending() {
            Some(Duration::from_millis(50))
        } else if needs_update || proxy.has_pending_wake() {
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

        input.begin_frame();
        let mut received_event = false;
        if let Some(event) = conn.next_event(timeout)? {
            received_event = true;
            handle_compositor_event(
                &event,
                &mut buffer,
                &mut theme_ctx,
                &mut logical_size,
                &mut input,
                &mut app,
                &mut needs_update,
            )?;
            while let Some(more) = conn.next_event(Some(Duration::ZERO))? {
                handle_compositor_event(
                    &more,
                    &mut buffer,
                    &mut theme_ctx,
                    &mut logical_size,
                    &mut input,
                    &mut app,
                    &mut needs_update,
                )?;
            }
        }

        if proxy.take_wake() {
            app.on_event(&UiEvent::Wake);
            needs_update = true;
        }

        let now = Instant::now();
        if let Some(deadline) = next_deadline
            && now >= deadline
        {
            let dt = now.saturating_duration_since(last_tick);
            last_tick = now;
            input.apply_event(UiEvent::Tick(dt));
            app.on_event(&UiEvent::Tick(dt));
            next_deadline = None;
            needs_update = true;
        }

        if input.close_requested && app.on_close_requested() {
            break;
        }

        if !needs_update && !received_event {
            continue;
        }

        let mut should_close = false;
        if needs_update && buffer.width() > 0 && buffer.height() > 0 {
            let mut ui = Ui::new(
                logical_size,
                &theme_ctx,
                &input,
                &mut state,
                &mut paint,
                &fonts,
                &mut widgets,
            );
            app.update(&mut ui);
            let (repaint_after, pointer_shape, commands) = ui.finish();

            if let Some(delay) = repaint_after {
                let candidate = Instant::now().checked_add(delay);
                next_deadline = match (next_deadline, candidate) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
            }
            if pointer_shape != last_pointer {
                last_pointer = pointer_shape;
                conn.send(&Request::SetPointer {
                    window,
                    shape: pointer_shape,
                })?;
            }
            for cmd in commands {
                match cmd {
                    WindowCommand::SetTitle(title) => {
                        conn.send(&Request::SetTitle { window, title })?;
                    }
                    WindowCommand::SetPointer(shape) => {
                        last_pointer = shape;
                        conn.send(&Request::SetPointer { window, shape })?;
                    }
                    WindowCommand::SetClipboard(text) => {
                        conn.send(&Request::SetClipboard { text })?;
                    }
                    WindowCommand::RequestClipboard => {
                        conn.send(&Request::RequestClipboard)?;
                    }
                    WindowCommand::SetState(req) => {
                        conn.send(&Request::SetState { window, state: req })?;
                    }
                    WindowCommand::Notify(notification) => {
                        conn.send(&Request::Notify(notification))?;
                    }
                    WindowCommand::Close => {
                        should_close = true;
                    }
                    WindowCommand::OpenWindow(_)
                    | WindowCommand::OpenPopup(_)
                    | WindowCommand::OpenDialog(_) => {}
                }
            }

            if let Some(frame) = buffer.frame()? {
                let w = frame.width as i32;
                let h = frame.height as i32;
                let damage = damage_tracker.diff(&paint, w, h, theme_ctx.scale, frame.fresh);
                if frame.fresh || !damage.is_empty() {
                    if let Some(mut surface) =
                        Surface::borrowed(frame.pixels, w, h, frame.width as usize)
                    {
                        let damage_opt = if frame.fresh { None } else { Some(&damage) };
                        render_paint_list(
                            &paint,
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
                    buffer.commit(&mut conn, &wire_damage)?;
                }
                needs_update = false;
            }
        }

        if should_close {
            break;
        }
    }

    let _ = conn.send(&Request::Close { window });
    Ok(())
}

fn handle_compositor_event<A: App>(
    event: &Event,
    buffer: &mut WindowBuffer,
    theme_ctx: &mut ThemeContext,
    logical_size: &mut Size,
    input: &mut InputState,
    app: &mut A,
    needs_update: &mut bool,
) -> fe_ulib::Result<()> {
    if buffer.handle_event(event) {
        return Ok(());
    }
    match event {
        Event::Configure { width, height, .. } => {
            buffer.resize(*width, *height)?;
            let inv = 1.0 / theme_ctx.scale;
            *logical_size = Size::new(*width as f32 * inv, *height as f32 * inv);
            *needs_update = true;
        }
        Event::AppearanceChanged(appearance) => {
            theme_ctx.apply_appearance(appearance);
            app.on_appearance_changed(appearance);
            if buffer.width() > 0 && buffer.height() > 0 {
                let inv = 1.0 / theme_ctx.scale;
                *logical_size =
                    Size::new(buffer.width() as f32 * inv, buffer.height() as f32 * inv);
            }
            *needs_update = true;
        }
        _ => {}
    }
    if let Some(ui_event) = UiEvent::from_display(event, theme_ctx.scale) {
        app.on_event(&ui_event);
        input.apply_event(ui_event);
        *needs_update = true;
    }
    Ok(())
}
