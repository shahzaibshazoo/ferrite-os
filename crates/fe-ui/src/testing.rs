//! Headless offscreen test harness for `fe-ui` and Ferrite GUI applications.
//!
//! Renders any [`App`] without a compositor into offscreen pixel surfaces at
//! a chosen logical size, display scale, and [`Theme`]. Supports scripted input
//! simulation (pointer moves, clicks by coordinate or label, drags, scrolling,
//! typing, key presses, shortcuts, theme/scale changes, multi-window switching,
//! and popup dismissal), widget snapshot queries, standalone overlay rendering,
//! damage verification, and PNG export via `fe-image`.

use alloc::boxed::Box;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::fmt;
use core::time::Duration;

use fe_display::keyboard::{Shortcut, ShortcutKey};
use fe_display::{Appearance, KeyAction, Modifiers, PointerShape, WindowId, WindowState};
use fe_font::{FontSet, GlyphCache};
use fe_gfx::{Point, RectF, Region, ShadowCache, Surface};
use fe_image::{Image, PngCompression, encode_png};
use fe_theme::{Accent, DEFAULT_FONT_SIZE, Theme, ThemeId};
use fe_ulib::{Errno, fs};

use crate::app::{
    App, PRIMARY_WINDOW, WindowCommand, WindowOptions, load_system_fonts, primary_window_key,
};
use crate::context::{OverlayLayer, StateStore, ThemeContext, Ui, WidgetRecord};
use crate::event::{InputState, KeyEvent, PointerButton, ScrollDelta, UiEvent};
use crate::geom::{Size, round_f32};
use crate::id::Id;
use crate::paint::{DamageTracker, PaintList, render_paint_list};

/// Alias for a recorded widget snapshot returned by [`TestApp::widgets`].
pub type WidgetSnapshot = WidgetRecord;

/// Errors returned by [`TestApp`] and [`TestSurface`] operations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TestError {
    /// No recorded widget matched the requested label.
    WidgetNotFound(String),
    /// No open window matched the requested [`WindowId`].
    WindowNotFound(WindowId),
    /// No open window matched the requested application key [`Id`].
    WindowKeyNotFound(Id),
    /// No active popup or dialog overlay matched the requested [`Id`].
    OverlayNotFound(Id),
    /// Image conversion or PNG encoding failed.
    Image(fe_image::Error),
    /// Writing a PNG file to disk failed.
    Io(Errno),
    /// Requested logical size or scale produced an empty or out-of-range surface.
    InvalidSize,
    /// Shortcut specification could not be parsed.
    InvalidShortcut(String),
    /// Incremental damage rendering differed from a full surface render.
    DamageMismatch {
        /// First differing pixel index in row-major order.
        pixel_index: usize,
        /// Pixel produced by incremental damage rendering.
        incremental: u32,
        /// Pixel produced by full surface rendering.
        full: u32,
    },
}

impl fmt::Display for TestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TestError::WidgetNotFound(label) => write!(f, "widget not found: {label}"),
            TestError::WindowNotFound(id) => write!(f, "window not found: {id}"),
            TestError::WindowKeyNotFound(key) => write!(f, "window key not found: {key}"),
            TestError::OverlayNotFound(id) => write!(f, "overlay not found: {id}"),
            TestError::Image(err) => write!(f, "image error: {err}"),
            TestError::Io(err) => write!(f, "io error: {err}"),
            TestError::InvalidSize => f.write_str("invalid test surface size"),
            TestError::InvalidShortcut(spec) => write!(f, "invalid shortcut: {spec}"),
            TestError::DamageMismatch {
                pixel_index,
                incremental,
                full,
            } => write!(
                f,
                "damage redraw mismatch at pixel {pixel_index}: incremental {incremental:#010x}, full {full:#010x}"
            ),
        }
    }
}

impl core::error::Error for TestError {}

impl From<fe_image::Error> for TestError {
    fn from(value: fe_image::Error) -> TestError {
        TestError::Image(value)
    }
}

impl From<Errno> for TestError {
    fn from(value: Errno) -> TestError {
        TestError::Io(value)
    }
}

/// Configuration for initializing a headless [`TestApp`].
pub struct TestConfig {
    /// Logical window width.
    pub width: f32,
    /// Logical window height.
    pub height: f32,
    /// Display scale factor in `1.0..=2.0`.
    pub scale: f32,
    /// Visual theme.
    pub theme: Theme,
    /// Reduced motion preference.
    pub reduce_motion: bool,
    /// Optional preloaded font set. Defaults to system Plex fonts when available.
    pub fonts: Option<FontSet>,
}

impl Default for TestConfig {
    fn default() -> TestConfig {
        TestConfig {
            width: 900.0,
            height: 600.0,
            scale: 1.0,
            theme: Theme::default(),
            reduce_motion: false,
            fonts: None,
        }
    }
}

impl TestConfig {
    /// Creates a test configuration for a logical `width` by `height` window.
    pub fn new(width: f32, height: f32) -> TestConfig {
        TestConfig {
            width,
            height,
            ..TestConfig::default()
        }
    }

    /// Sets the display scale factor (clamped to `1.0..=2.0`).
    pub fn scale(mut self, scale: f32) -> TestConfig {
        self.scale = if scale.is_finite() {
            scale.clamp(1.0, 2.0)
        } else {
            1.0
        };
        self
    }

    /// Sets an explicit [`Theme`].
    pub fn theme(mut self, theme: Theme) -> TestConfig {
        self.theme = theme;
        self
    }

    /// Selects a theme by [`ThemeId`] and [`Accent`] at the default body font size.
    pub fn theme_id(mut self, id: ThemeId, accent: Accent) -> TestConfig {
        self.theme = Theme::new(id, accent, DEFAULT_FONT_SIZE);
        self
    }

    /// Toggles reduced motion.
    pub fn reduce_motion(mut self, enabled: bool) -> TestConfig {
        self.reduce_motion = enabled;
        self
    }

    /// Supplies a custom [`FontSet`] for text layout and rasterization.
    pub fn fonts(mut self, fonts: FontSet) -> TestConfig {
        self.fonts = Some(fonts);
        self
    }
}

/// Offscreen software pixel buffer with PNG encoding and dump helpers.
pub struct TestSurface {
    surface: Surface<'static>,
    logical_size: Size,
    scale: f32,
}

impl TestSurface {
    /// Allocates an offscreen surface sized for `logical_size` at `scale`.
    pub fn new(logical_size: Size, scale: f32) -> Result<TestSurface, TestError> {
        let s = if scale.is_finite() {
            scale.clamp(1.0, 2.0)
        } else {
            return Err(TestError::InvalidSize);
        };
        if !(logical_size.w > 0.0 && logical_size.h > 0.0) {
            return Err(TestError::InvalidSize);
        }
        let px_w = round_f32(logical_size.w * s) as i32;
        let px_h = round_f32(logical_size.h * s) as i32;
        if px_w <= 0 || px_h <= 0 {
            return Err(TestError::InvalidSize);
        }
        let surface = Surface::try_new(px_w, px_h).ok_or(TestError::InvalidSize)?;
        Ok(TestSurface {
            surface,
            logical_size,
            scale: s,
        })
    }

    /// Width in physical device pixels.
    pub fn width_px(&self) -> i32 {
        self.surface.width()
    }

    /// Height in physical device pixels.
    pub fn height_px(&self) -> i32 {
        self.surface.height()
    }

    /// Logical window dimensions.
    pub fn logical_size(&self) -> Size {
        self.logical_size
    }

    /// Display scale factor.
    pub fn scale(&self) -> f32 {
        self.scale
    }

    /// Premultiplied `0xAARRGGBB` pixel at device coordinates `(x, y)`.
    pub fn pixel(&self, x: i32, y: i32) -> Option<u32> {
        if x < 0 || y < 0 || x >= self.surface.width() || y >= self.surface.height() {
            return None;
        }
        self.surface.row(y).get(x as usize).copied()
    }

    /// Raw pixel slice of the underlying surface.
    pub fn pixels(&self) -> &[u32] {
        self.surface.pixels()
    }

    /// Immutable access to the underlying `fe-gfx` [`Surface`].
    pub fn surface(&self) -> &Surface<'static> {
        &self.surface
    }

    /// Mutable access to the underlying `fe-gfx` [`Surface`].
    pub fn surface_mut(&mut self) -> &mut Surface<'static> {
        &mut self.surface
    }

    /// Copies the surface into a packed `fe-image::Image`.
    pub fn to_image(&self) -> Result<Image, TestError> {
        let w = u32::try_from(self.surface.width()).map_err(|_| TestError::InvalidSize)?;
        let h = u32::try_from(self.surface.height()).map_err(|_| TestError::InvalidSize)?;
        let mut pixels = Vec::with_capacity(w as usize * h as usize);
        for y in 0..self.surface.height() {
            let row = self.surface.row(y);
            pixels.extend_from_slice(&row[..w as usize]);
        }
        Ok(Image::from_pixels(w, h, pixels)?)
    }

    /// Encodes the offscreen surface as PNG bytes using `fe-image`.
    pub fn encode_png(&self) -> Result<Vec<u8>, TestError> {
        let img = self.to_image()?;
        Ok(encode_png(&img, PngCompression::Fast)?)
    }

    /// Encodes and writes the offscreen surface as a PNG file at `path`.
    pub fn save_png(&self, path: &str) -> Result<(), TestError> {
        let bytes = self.encode_png()?;
        fs::write(path, &bytes)?;
        Ok(())
    }
}

/// One action in a deterministic [`InputScript`].
#[derive(Clone, Debug, PartialEq)]
pub enum TestStep {
    /// Move pointer to logical `(x, y)`.
    MoveTo(f32, f32),
    /// Primary click at logical `(x, y)`.
    ClickAt(f32, f32),
    /// Double primary click at logical `(x, y)`.
    DoubleClickAt(f32, f32),
    /// Triple primary click at logical `(x, y)`.
    TripleClickAt(f32, f32),
    /// Secondary (right) click at logical `(x, y)`.
    RightClickAt(f32, f32),
    /// Find a rendered widget by exact label and click its center.
    ClickLabel(String),
    /// Drag with the primary button from `from` to `to`.
    Drag {
        /// Starting logical position.
        from: Point,
        /// Ending logical position.
        to: Point,
    },
    /// Scroll wheel at the current pointer position.
    Scroll {
        /// Horizontal logical delta.
        dx: f32,
        /// Vertical logical delta (positive scrolls up).
        dy: f32,
    },
    /// Inject UTF-8 typed text into the focused widget.
    TypeText(String),
    /// Press and release a key code with modifiers.
    PressKey {
        /// Evdev `KEY_*` code.
        code: u16,
        /// Active modifiers.
        modifiers: Modifiers,
    },
    /// Trigger a parsed keyboard shortcut such as `"Ctrl+S"`.
    Shortcut(String),
    /// Advance synthetic monotonic time by `Duration`.
    Advance(Duration),
    /// Resize the offscreen window to logical `(width, height)`.
    Resize(f32, f32),
    /// Switch the active [`Theme`].
    SetTheme(Box<Theme>),
    /// Switch the display scale factor.
    SetScale(f32),
    /// Apply a full compositor [`Appearance`] update (theme, accent, scale, font size, reduce_motion).
    ApplyAppearance(Box<Appearance>),
    /// Deliver clipboard text to the active window.
    SetClipboard(String),
    /// Switch active input target to the open window with the given application key.
    FocusWindow(Id),
    /// Deliver a compositor popup dismissal event to the active window.
    DismissPopup,
    /// Run one idle frame update.
    Step,
}

/// Chainable script of simulated user actions replayed by [`TestApp::run_script`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct InputScript {
    steps: Vec<TestStep>,
}

impl InputScript {
    /// Creates an empty script.
    pub fn new() -> InputScript {
        InputScript::default()
    }

    /// Appends a pointer move step.
    pub fn move_to(mut self, x: f32, y: f32) -> InputScript {
        self.steps.push(TestStep::MoveTo(x, y));
        self
    }

    /// Appends a primary click at logical coordinates.
    pub fn click_at(mut self, x: f32, y: f32) -> InputScript {
        self.steps.push(TestStep::ClickAt(x, y));
        self
    }

    /// Appends a double primary click at logical coordinates.
    pub fn double_click_at(mut self, x: f32, y: f32) -> InputScript {
        self.steps.push(TestStep::DoubleClickAt(x, y));
        self
    }

    /// Appends a triple primary click at logical coordinates.
    pub fn triple_click_at(mut self, x: f32, y: f32) -> InputScript {
        self.steps.push(TestStep::TripleClickAt(x, y));
        self
    }

    /// Appends a secondary click at logical coordinates.
    pub fn right_click_at(mut self, x: f32, y: f32) -> InputScript {
        self.steps.push(TestStep::RightClickAt(x, y));
        self
    }

    /// Appends a click targeting a widget by its exact label.
    pub fn click_label(mut self, label: impl Into<String>) -> InputScript {
        self.steps.push(TestStep::ClickLabel(label.into()));
        self
    }

    /// Appends a primary-button drag from `from` to `to`.
    pub fn drag(mut self, from: Point, to: Point) -> InputScript {
        self.steps.push(TestStep::Drag { from, to });
        self
    }

    /// Appends a wheel scroll step.
    pub fn scroll(mut self, dx: f32, dy: f32) -> InputScript {
        self.steps.push(TestStep::Scroll { dx, dy });
        self
    }

    /// Appends a text typing step.
    pub fn type_text(mut self, text: impl Into<String>) -> InputScript {
        self.steps.push(TestStep::TypeText(text.into()));
        self
    }

    /// Appends a key press step.
    pub fn press_key(mut self, code: u16, modifiers: Modifiers) -> InputScript {
        self.steps.push(TestStep::PressKey { code, modifiers });
        self
    }

    /// Appends a keyboard shortcut step such as `"Ctrl+S"`.
    pub fn shortcut(mut self, spec: impl Into<String>) -> InputScript {
        self.steps.push(TestStep::Shortcut(spec.into()));
        self
    }

    /// Appends a synthetic clock advance.
    pub fn advance(mut self, dt: Duration) -> InputScript {
        self.steps.push(TestStep::Advance(dt));
        self
    }

    /// Appends a logical resize.
    pub fn resize(mut self, width: f32, height: f32) -> InputScript {
        self.steps.push(TestStep::Resize(width, height));
        self
    }

    /// Appends a theme switch.
    pub fn set_theme(mut self, theme: Theme) -> InputScript {
        self.steps.push(TestStep::SetTheme(Box::new(theme)));
        self
    }

    /// Appends a display scale switch.
    pub fn set_scale(mut self, scale: f32) -> InputScript {
        self.steps.push(TestStep::SetScale(scale));
        self
    }

    /// Appends a full compositor [`Appearance`] update.
    pub fn apply_appearance(mut self, appearance: Appearance) -> InputScript {
        self.steps
            .push(TestStep::ApplyAppearance(Box::new(appearance)));
        self
    }

    /// Appends a clipboard delivery step.
    pub fn set_clipboard(mut self, text: impl Into<String>) -> InputScript {
        self.steps.push(TestStep::SetClipboard(text.into()));
        self
    }

    /// Appends a focus switch to the open window identified by `key`.
    pub fn focus_window_by_key(mut self, key: Id) -> InputScript {
        self.steps.push(TestStep::FocusWindow(key));
        self
    }

    /// Appends a popup dismissal step.
    pub fn dismiss_popup(mut self) -> InputScript {
        self.steps.push(TestStep::DismissPopup);
        self
    }

    /// Appends an idle frame update.
    pub fn step(mut self) -> InputScript {
        self.steps.push(TestStep::Step);
        self
    }

    /// Returns the recorded steps.
    pub fn steps(&self) -> &[TestStep] {
        &self.steps
    }
}

struct TestWindow {
    id: WindowId,
    key: Id,
    title: String,
    surface: TestSurface,
    state: StateStore,
    input: InputState,
    paint: PaintList,
    damage: DamageTracker,
    last_damage: Region,
    widgets: Vec<WidgetSnapshot>,
    commands: Vec<WindowCommand>,
    overlays: Vec<OverlayLayer>,
    repaint_after: Option<Duration>,
    pointer_shape: PointerShape,
    frame_count: u64,
}

impl TestWindow {
    fn new(id: WindowId, key: Id, title: String, surface: TestSurface) -> TestWindow {
        TestWindow {
            id,
            key,
            title,
            surface,
            state: StateStore::new(),
            input: InputState::default(),
            paint: PaintList::new(),
            damage: DamageTracker::new(),
            last_damage: Region::new(),
            widgets: Vec::new(),
            commands: Vec::new(),
            overlays: Vec::new(),
            repaint_after: None,
            pointer_shape: PointerShape::Arrow,
            frame_count: 0,
        }
    }
}

/// Headless driver that runs an [`App`] against offscreen [`TestSurface`] windows.
pub struct TestApp<A: App> {
    app: A,
    windows: Vec<TestWindow>,
    active_window: WindowId,
    next_window_id: WindowId,
    theme_ctx: ThemeContext,
    fonts: FontSet,
    glyphs: GlyphCache,
    shadows: ShadowCache,
}

impl<A: App> TestApp<A> {
    /// Creates a headless test driver and immediately renders the initial primary window frame.
    pub fn new(app: A, config: TestConfig) -> Result<TestApp<A>, TestError> {
        let logical = Size::new(config.width, config.height);
        let surface = TestSurface::new(logical, config.scale)?;
        let mut theme_ctx = ThemeContext::new(config.theme, config.scale);
        theme_ctx.reduce_motion = config.reduce_motion;
        let fonts = config.fonts.unwrap_or_else(load_system_fonts);

        let primary = TestWindow::new(
            PRIMARY_WINDOW,
            primary_window_key(),
            String::from("Ferrite"),
            surface,
        );
        let mut harness = TestApp {
            app,
            windows: vec![primary],
            active_window: PRIMARY_WINDOW,
            next_window_id: PRIMARY_WINDOW + 1,
            theme_ctx,
            fonts,
            glyphs: GlyphCache::default(),
            shadows: ShadowCache::new(),
        };
        harness.run_frame_for(PRIMARY_WINDOW, true);
        Ok(harness)
    }

    /// Immutable reference to the application under test.
    pub fn app(&self) -> &A {
        &self.app
    }

    /// Mutable reference to the application under test.
    pub fn app_mut(&mut self) -> &mut A {
        &mut self.app
    }

    /// Active window identifier targeted by input and query helpers.
    pub fn active_window_id(&self) -> WindowId {
        self.active_window
    }

    /// Active window application key targeted by input and query helpers.
    pub fn active_window_key(&self) -> Id {
        self.active_win().key
    }

    /// Returns the identifiers of all currently open windows.
    pub fn window_ids(&self) -> Vec<WindowId> {
        self.windows.iter().map(|w| w.id).collect()
    }

    /// Returns the application keys of all currently open windows.
    pub fn window_keys(&self) -> Vec<Id> {
        self.windows.iter().map(|w| w.key).collect()
    }

    /// Number of currently open windows (including the primary window).
    pub fn window_count(&self) -> usize {
        self.windows.len()
    }

    /// Looks up the open [`WindowId`] for a secondary or primary window `key`.
    pub fn window_id_for_key(&self, key: Id) -> Option<WindowId> {
        self.windows.iter().find(|w| w.key == key).map(|w| w.id)
    }

    /// Returns the title of window `id`, if open.
    pub fn window_title(&self, id: WindowId) -> Option<&str> {
        self.find_win(id).map(|w| w.title.as_str())
    }

    /// Switches input and query helpers to an open window identified by `id`.
    pub fn focus_window(&mut self, id: WindowId) -> Result<(), TestError> {
        if !self.windows.iter().any(|w| w.id == id) {
            return Err(TestError::WindowNotFound(id));
        }
        self.active_window = id;
        for win in &mut self.windows {
            win.input.window_focused = win.id == id;
        }
        Ok(())
    }

    /// Switches input and query helpers to an open window identified by application `key`.
    pub fn focus_window_by_key(&mut self, key: Id) -> Result<(), TestError> {
        let Some(id) = self.window_id_for_key(key) else {
            return Err(TestError::WindowKeyNotFound(key));
        };
        self.focus_window(id)
    }

    /// Simulates a compositor close request for window `id`.
    ///
    /// Returns `Ok(true)` if the app permitted closing the window. Secondary windows are removed
    /// immediately and [`App::on_window_closed`] is invoked.
    pub fn close_window(&mut self, id: WindowId) -> Result<bool, TestError> {
        let Some(pos) = self.windows.iter().position(|w| w.id == id) else {
            return Err(TestError::WindowNotFound(id));
        };
        let allowed = self.app.on_window_close_requested(id);
        if allowed && id != PRIMARY_WINDOW {
            let removed = self.windows.remove(pos);
            self.app.on_window_closed(removed.id, removed.key);
            if self.active_window == id {
                self.active_window = PRIMARY_WINDOW;
            }
        }
        Ok(allowed)
    }

    /// Current offscreen surface of the active window.
    pub fn surface(&self) -> &TestSurface {
        &self.active_win().surface
    }

    /// Offscreen surface of a specific window `id`.
    pub fn window_surface(&self, id: WindowId) -> Option<&TestSurface> {
        self.find_win(id).map(|w| &w.surface)
    }

    /// Active theme context.
    pub fn theme_ctx(&self) -> &ThemeContext {
        &self.theme_ctx
    }

    /// All widget snapshots recorded on the active window's most recent frame.
    pub fn widgets(&self) -> &[WidgetSnapshot] {
        &self.active_win().widgets
    }

    /// All widget snapshots recorded for window `id` on its most recent frame.
    pub fn window_widgets(&self, id: WindowId) -> Option<&[WidgetSnapshot]> {
        self.find_win(id).map(|w| w.widgets.as_slice())
    }

    /// All non-empty widget labels recorded on the active window's most recent frame in draw order.
    pub fn labels(&self) -> Vec<&str> {
        self.active_win()
            .widgets
            .iter()
            .filter(|w| !w.label.is_empty())
            .map(|w| w.label.as_str())
            .collect()
    }

    /// All non-empty widget labels recorded for window `id` on its most recent frame.
    pub fn window_labels(&self, id: WindowId) -> Option<Vec<&str>> {
        self.find_win(id).map(|win| {
            win.widgets
                .iter()
                .filter(|w| !w.label.is_empty())
                .map(|w| w.label.as_str())
                .collect()
        })
    }

    /// Finds the topmost recorded widget on the active window whose label matches `label` exactly.
    pub fn find_by_label(&self, label: &str) -> Option<&WidgetSnapshot> {
        self.active_win()
            .widgets
            .iter()
            .rev()
            .find(|w| w.label == label)
    }

    /// Finds every recorded widget on the active window whose label matches `label` exactly.
    pub fn find_all_by_label(&self, label: &str) -> Vec<&WidgetSnapshot> {
        self.active_win()
            .widgets
            .iter()
            .filter(|w| w.label == label)
            .collect()
    }

    /// Finds every recorded widget on the active window matching `kind` (e.g. `"button"`).
    pub fn find_by_kind(&self, kind: &str) -> Vec<&WidgetSnapshot> {
        self.active_win()
            .widgets
            .iter()
            .filter(|w| w.kind == kind)
            .collect()
    }

    /// Finds the recorded widget on the active window with exact [`Id`] `id`.
    pub fn find_by_id(&self, id: Id) -> Option<&WidgetSnapshot> {
        self.active_win().widgets.iter().find(|w| w.id == id)
    }

    /// Returns the logical bounding rectangle of the topmost widget matching `label`.
    pub fn widget_rect(&self, label: &str) -> Option<RectF> {
        self.find_by_label(label).map(|w| w.rect)
    }

    /// Floating popup and dialog overlays emitted on the active window's most recent frame.
    pub fn overlays(&self) -> &[OverlayLayer] {
        &self.active_win().overlays
    }

    /// Floating popup and dialog overlays emitted on window `id`.
    pub fn window_overlays(&self, id: WindowId) -> Option<&[OverlayLayer]> {
        self.find_win(id).map(|w| w.overlays.as_slice())
    }

    /// Finds an active popup or dialog overlay by `id` on the active window.
    pub fn find_overlay(&self, id: Id) -> Option<&OverlayLayer> {
        self.active_win().overlays.iter().find(|o| o.id() == id)
    }

    /// Returns non-empty widget labels inside overlay `id` on the active window.
    pub fn overlay_labels(&self, id: Id) -> Option<Vec<&str>> {
        self.find_overlay(id).map(|ov| {
            ov.widgets
                .iter()
                .filter(|w| !w.label.is_empty())
                .map(|w| w.label.as_str())
                .collect()
        })
    }

    /// Renders overlay `id` independently into a standalone offscreen [`TestSurface`] at `(0, 0)`.
    pub fn render_overlay(&mut self, id: Id) -> Result<TestSurface, TestError> {
        let layer = self
            .find_overlay(id)
            .cloned()
            .ok_or(TestError::OverlayNotFound(id))?;
        let bg = if layer.is_popup() {
            self.theme_ctx.colors().surface2
        } else {
            self.theme_ctx.colors().surface
        };
        let local_paint = layer.local_paint_list(bg);
        let mut surface =
            TestSurface::new(Size::new(layer.rect.w, layer.rect.h), self.theme_ctx.scale)?;
        render_paint_list(
            &local_paint,
            surface.surface_mut(),
            self.theme_ctx.scale,
            None,
            &self.fonts,
            &mut self.glyphs,
            &mut self.shadows,
        );
        Ok(surface)
    }

    /// Returns the currently focused widget identifier on the active window, if any.
    pub fn focused_id(&self) -> Option<Id> {
        self.active_win().state.focused()
    }

    /// Returns true if `id` currently holds keyboard focus on the active window.
    pub fn is_keyboard_focused(&self, id: Id) -> bool {
        self.active_win().state.is_keyboard_focused(id)
    }

    /// Device-pixel damage region redrawn during the active window's last frame.
    pub fn last_damage(&self) -> &Region {
        &self.active_win().last_damage
    }

    /// Returns true when the last frame performed a non-empty partial redraw smaller than the full surface.
    pub fn is_damage_partial(&self) -> bool {
        let win = self.active_win();
        if win.last_damage.is_empty() {
            return false;
        }
        let b = win.last_damage.bounds();
        let full_area = (win.surface.width_px() as i64) * (win.surface.height_px() as i64);
        let dmg_area = (b.w as i64) * (b.h as i64);
        dmg_area > 0 && dmg_area < full_area
    }

    /// Returns the most recent text written via [`WindowCommand::SetClipboard`] on the last frame.
    pub fn last_clipboard_written(&self) -> Option<&str> {
        self.active_win()
            .commands
            .iter()
            .rev()
            .find_map(|c| match c {
                WindowCommand::SetClipboard(text) => Some(text.as_str()),
                _ => None,
            })
    }

    /// Runs follow-up idle frames while immediate repaints (`Duration::ZERO`) are requested,
    /// returning the number of frames executed (capped at `max_frames`).
    pub fn drain_repaints(&mut self, max_frames: usize) -> usize {
        let mut ran = 0;
        while ran < max_frames && self.repaint_after() == Some(Duration::ZERO) {
            self.step();
            ran += 1;
        }
        ran
    }

    /// Window commands emitted during the active window's most recent frame.
    pub fn last_commands(&self) -> &[WindowCommand] {
        &self.active_win().commands
    }

    /// Repaint timer requested during the active window's most recent frame.
    pub fn repaint_after(&self) -> Option<Duration> {
        self.active_win().repaint_after
    }

    /// Pointer shape requested during the active window's most recent frame.
    pub fn pointer_shape(&self) -> PointerShape {
        self.active_win().pointer_shape
    }

    /// Total frames rendered on the active window since construction.
    pub fn frame_count(&self) -> u64 {
        self.active_win().frame_count
    }

    /// Runs one idle update frame on the active window with incremental damage rendering.
    pub fn step(&mut self) {
        let id = self.active_window;
        self.active_win_mut().input.begin_frame();
        self.run_frame_for(id, false);
    }

    /// Forces a full redraw of the active window's offscreen surface on a new frame.
    pub fn render_full(&mut self) {
        let id = self.active_window;
        self.active_win_mut().input.begin_frame();
        self.run_frame_for(id, true);
    }

    /// Delivers a single [`UiEvent`] to the active window and executes one frame update.
    pub fn send_event(&mut self, event: UiEvent) {
        let id = self.active_window;
        self.active_win_mut().input.begin_frame();
        self.app.on_window_event(id, &event);
        self.active_win_mut().input.apply_event(event);
        self.run_frame_for(id, false);
    }

    /// Delivers a compositor popup dismissal event to the active window.
    pub fn dismiss_popup(&mut self) {
        self.send_event(UiEvent::PopupDismissed);
    }

    /// Moves the pointer to logical coordinates `(x, y)` on the active window and updates.
    pub fn move_to(&mut self, x: f32, y: f32) {
        self.send_event(UiEvent::PointerMove {
            pos: Point::new(x, y),
        });
    }

    /// Presses a pointer button at logical `(x, y)` on the active window and updates.
    pub fn mouse_down(&mut self, x: f32, y: f32, button: PointerButton) {
        let modifiers = self.active_win().input.modifiers;
        self.send_event(UiEvent::PointerButton {
            pos: Point::new(x, y),
            button,
            pressed: true,
            clicks: 1,
            modifiers,
        });
    }

    /// Releases a pointer button at logical `(x, y)` on the active window and updates.
    pub fn mouse_up(&mut self, x: f32, y: f32, button: PointerButton) {
        let modifiers = self.active_win().input.modifiers;
        self.send_event(UiEvent::PointerButton {
            pos: Point::new(x, y),
            button,
            pressed: false,
            clicks: 1,
            modifiers,
        });
    }

    /// Performs a primary button press and release at logical `(x, y)` on the active window.
    pub fn click_at(&mut self, x: f32, y: f32) {
        self.mouse_down(x, y, PointerButton::Primary);
        self.mouse_up(x, y, PointerButton::Primary);
    }

    /// Performs a double primary click at logical `(x, y)` on the active window.
    pub fn double_click_at(&mut self, x: f32, y: f32) {
        self.click_at(x, y);
        let pos = Point::new(x, y);
        let modifiers = self.active_win().input.modifiers;
        self.send_event(UiEvent::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed: true,
            clicks: 2,
            modifiers,
        });
        self.send_event(UiEvent::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed: false,
            clicks: 2,
            modifiers,
        });
    }

    /// Performs a triple primary click at logical `(x, y)` on the active window.
    pub fn triple_click_at(&mut self, x: f32, y: f32) {
        self.double_click_at(x, y);
        let pos = Point::new(x, y);
        let modifiers = self.active_win().input.modifiers;
        self.send_event(UiEvent::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed: true,
            clicks: 3,
            modifiers,
        });
        self.send_event(UiEvent::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed: false,
            clicks: 3,
            modifiers,
        });
    }

    /// Performs a secondary (right) click at logical `(x, y)` on the active window.
    pub fn right_click_at(&mut self, x: f32, y: f32) {
        self.mouse_down(x, y, PointerButton::Secondary);
        self.mouse_up(x, y, PointerButton::Secondary);
    }

    /// Looks up the topmost widget matching `label` on the active window and clicks its logical center.
    pub fn click_label(&mut self, label: &str) -> Result<(), TestError> {
        let Some(widget) = self.find_by_label(label) else {
            return Err(TestError::WidgetNotFound(label.to_string()));
        };
        let c = widget.center();
        self.click_at(c.x, c.y);
        Ok(())
    }

    /// Drags with the primary button from `from` to `to` on the active window.
    pub fn drag(&mut self, from: Point, to: Point) {
        self.mouse_down(from.x, from.y, PointerButton::Primary);
        self.move_to(to.x, to.y);
        self.mouse_up(to.x, to.y, PointerButton::Primary);
    }

    /// Emits a logical scroll delta at the current pointer position (or window center).
    pub fn scroll(&mut self, dx: f32, dy: f32) {
        let modifiers = self.active_win().input.modifiers;
        self.scroll_with_modifiers(dx, dy, modifiers);
    }

    /// Emits a logical scroll delta with explicit modifier keys (e.g. Shift+wheel).
    pub fn scroll_with_modifiers(&mut self, dx: f32, dy: f32, modifiers: Modifiers) {
        let win = self.active_win();
        let pos = win.input.pointer.pos.unwrap_or_else(|| {
            let s = win.surface.logical_size();
            Point::new(s.w * 0.5, s.h * 0.5)
        });
        self.send_event(UiEvent::Scroll {
            pos,
            delta: ScrollDelta { x: dx, y: dy },
            modifiers,
        });
    }

    /// Delivers clipboard text to the active window via [`UiEvent::Clipboard`].
    pub fn set_clipboard(&mut self, text: impl Into<String>) {
        self.send_event(UiEvent::Clipboard(text.into()));
    }

    /// Types UTF-8 text into the currently focused widget on the active window.
    pub fn type_text(&mut self, text: &str) {
        self.send_event(UiEvent::Text(text.to_string()));
    }

    /// Presses and releases a key code with explicit modifiers on the active window.
    pub fn press_key(&mut self, code: u16, modifiers: Modifiers) {
        self.send_event(UiEvent::Key(KeyEvent {
            code,
            action: KeyAction::Pressed,
            modifiers,
            symbol: None,
            text: String::new(),
        }));
        self.send_event(UiEvent::Key(KeyEvent {
            code,
            action: KeyAction::Released,
            modifiers,
            symbol: None,
            text: String::new(),
        }));
    }

    /// Parses a shortcut specification such as `"Ctrl+S"` and dispatches a matching key press.
    pub fn press_shortcut(&mut self, spec: &str) -> Result<(), TestError> {
        let shortcut =
            Shortcut::parse(spec).map_err(|_| TestError::InvalidShortcut(spec.to_string()))?;
        let modifiers = Modifiers {
            ctrl: shortcut.ctrl,
            alt: shortcut.alt,
            shift: shortcut.shift,
            meta: shortcut.meta,
            ..Modifiers::NONE
        };
        let (code, symbol) = match shortcut.key {
            ShortcutKey::Char(ch) => (0, Some(ch)),
            ShortcutKey::Code(code) => (code, None),
        };
        self.send_event(UiEvent::Key(KeyEvent {
            code,
            action: KeyAction::Pressed,
            modifiers,
            symbol,
            text: String::new(),
        }));
        Ok(())
    }

    /// Advances synthetic monotonic time by `dt` and executes an update frame.
    pub fn advance_time(&mut self, dt: Duration) {
        self.send_event(UiEvent::Tick(dt));
    }

    /// Resizes the active window's offscreen surface, delivers [`UiEvent::Configure`], and renders a fresh frame.
    pub fn resize(&mut self, width: f32, height: f32) -> Result<(), TestError> {
        let id = self.active_window;
        let next = TestSurface::new(Size::new(width, height), self.theme_ctx.scale)?;
        let win = self.active_win_mut();
        win.surface = next;
        win.damage.invalidate();
        win.input.begin_frame();
        let ev = UiEvent::Configure {
            width,
            height,
            state: WindowState::default(),
        };
        self.app.on_window_event(id, &ev);
        self.active_win_mut().input.apply_event(ev);
        self.run_frame_for(id, true);
        Ok(())
    }

    /// Applies a full compositor [`Appearance`] change, notifies [`App::on_appearance_changed`],
    /// updates surfaces if scale changed, and renders fresh frames across all open windows.
    pub fn apply_appearance(&mut self, appearance: Appearance) -> Result<(), TestError> {
        let prev_scale = self.theme_ctx.scale;
        self.theme_ctx.apply_appearance(&appearance);
        self.app.on_appearance_changed(&appearance);
        if (self.theme_ctx.scale - prev_scale).abs() > 1e-4 {
            self.set_scale(self.theme_ctx.scale)?;
        } else {
            let ids: Vec<WindowId> = self.windows.iter().map(|w| w.id).collect();
            for id in ids {
                if let Some(win) = self.find_win_mut(id) {
                    win.damage.invalidate();
                    win.input.begin_frame();
                }
                self.run_frame_for(id, true);
            }
        }
        Ok(())
    }

    /// Switches the active [`Theme`] immediately and renders fresh frames across all open windows.
    pub fn set_theme(&mut self, theme: Theme) {
        self.theme_ctx.theme = theme;
        let ids: Vec<WindowId> = self.windows.iter().map(|w| w.id).collect();
        for id in ids {
            if let Some(win) = self.find_win_mut(id) {
                win.damage.invalidate();
                win.input.begin_frame();
            }
            self.run_frame_for(id, true);
        }
    }

    /// Switches the display scale factor, reallocates all open window surfaces, and renders fresh frames.
    pub fn set_scale(&mut self, scale: f32) -> Result<(), TestError> {
        let mut next_surfaces = Vec::with_capacity(self.windows.len());
        for win in &self.windows {
            let logical = win.surface.logical_size();
            next_surfaces.push((win.id, TestSurface::new(logical, scale)?));
        }
        if let Some((_, first)) = next_surfaces.first() {
            self.theme_ctx.scale = first.scale();
        }
        let ids: Vec<WindowId> = next_surfaces.iter().map(|(id, _)| *id).collect();
        for (id, surface) in next_surfaces {
            if let Some(win) = self.find_win_mut(id) {
                win.surface = surface;
                win.damage.invalidate();
                win.input.begin_frame();
            }
        }
        for id in ids {
            self.run_frame_for(id, true);
        }
        Ok(())
    }

    /// Replays every step in `script` in order.
    pub fn run_script(&mut self, script: &InputScript) -> Result<(), TestError> {
        for step in script.steps() {
            match step {
                TestStep::MoveTo(x, y) => self.move_to(*x, *y),
                TestStep::ClickAt(x, y) => self.click_at(*x, *y),
                TestStep::DoubleClickAt(x, y) => self.double_click_at(*x, *y),
                TestStep::TripleClickAt(x, y) => self.triple_click_at(*x, *y),
                TestStep::RightClickAt(x, y) => self.right_click_at(*x, *y),
                TestStep::ClickLabel(label) => self.click_label(label)?,
                TestStep::Drag { from, to } => self.drag(*from, *to),
                TestStep::Scroll { dx, dy } => self.scroll(*dx, *dy),
                TestStep::TypeText(text) => self.type_text(text),
                TestStep::PressKey { code, modifiers } => self.press_key(*code, *modifiers),
                TestStep::Shortcut(spec) => self.press_shortcut(spec)?,
                TestStep::Advance(dt) => self.advance_time(*dt),
                TestStep::Resize(w, h) => self.resize(*w, *h)?,
                TestStep::SetTheme(theme) => self.set_theme(**theme),
                TestStep::SetScale(scale) => self.set_scale(*scale)?,
                TestStep::ApplyAppearance(appearance) => {
                    self.apply_appearance((**appearance).clone())?
                }
                TestStep::SetClipboard(text) => self.set_clipboard(text.clone()),
                TestStep::FocusWindow(key) => self.focus_window_by_key(*key)?,
                TestStep::DismissPopup => self.dismiss_popup(),
                TestStep::Step => self.step(),
            }
        }
        Ok(())
    }

    /// Encodes the active window's offscreen surface as PNG bytes.
    pub fn encode_png(&self) -> Result<Vec<u8>, TestError> {
        self.surface().encode_png()
    }

    /// Writes the active window's offscreen surface as a PNG file to `path`.
    pub fn save_png(&self, path: &str) -> Result<(), TestError> {
        self.surface().save_png(path)
    }

    /// Verifies that the active window's incrementally drawn pixels equal a full redraw of the same frame.
    pub fn assert_damage_matches_full(&mut self) -> Result<(), TestError> {
        let id = self.active_window;
        self.assert_window_damage_matches_full(id)
    }

    /// Verifies that window `id`'s incrementally drawn pixels equal a full redraw of the same frame.
    pub fn assert_window_damage_matches_full(&mut self, id: WindowId) -> Result<(), TestError> {
        let Some(pos) = self.windows.iter().position(|w| w.id == id) else {
            return Err(TestError::WindowNotFound(id));
        };
        let w = self.windows[pos].surface.width_px();
        let h = self.windows[pos].surface.height_px();
        let mut full = Surface::try_new(w, h).ok_or(TestError::InvalidSize)?;
        render_paint_list(
            &self.windows[pos].paint,
            &mut full,
            self.theme_ctx.scale,
            None,
            &self.fonts,
            &mut self.glyphs,
            &mut self.shadows,
        );
        let inc = self.windows[pos].surface.pixels();
        let ref_px = full.pixels();
        for (i, (&a, &b)) in inc.iter().zip(ref_px.iter()).enumerate() {
            if a != b {
                return Err(TestError::DamageMismatch {
                    pixel_index: i,
                    incremental: a,
                    full: b,
                });
            }
        }
        Ok(())
    }

    /// Verifies incremental damage rendering matches full rendering across every open window.
    pub fn assert_all_windows_damage_matches_full(&mut self) -> Result<(), TestError> {
        let ids: Vec<WindowId> = self.windows.iter().map(|w| w.id).collect();
        for id in ids {
            self.assert_window_damage_matches_full(id)?;
        }
        Ok(())
    }

    fn find_win(&self, id: WindowId) -> Option<&TestWindow> {
        self.windows.iter().find(|w| w.id == id)
    }

    fn find_win_mut(&mut self, id: WindowId) -> Option<&mut TestWindow> {
        self.windows.iter_mut().find(|w| w.id == id)
    }

    fn active_win(&self) -> &TestWindow {
        self.find_win(self.active_window)
            .or_else(|| self.windows.first())
            .expect("TestApp always retains primary window")
    }

    fn active_win_mut(&mut self) -> &mut TestWindow {
        let id = self.active_window;
        if let Some(pos) = self.windows.iter().position(|w| w.id == id) {
            &mut self.windows[pos]
        } else {
            &mut self.windows[0]
        }
    }

    fn run_frame_for(&mut self, id: WindowId, force_full: bool) {
        let Some(pos) = self.windows.iter().position(|w| w.id == id) else {
            return;
        };

        let frame_out = {
            let win = &mut self.windows[pos];
            let logical = win.surface.logical_size();
            let mut ui = Ui::new_for_window(
                win.id,
                win.key,
                logical,
                &self.theme_ctx,
                &win.input,
                &mut win.state,
                &mut win.paint,
                &self.fonts,
                &mut win.widgets,
            );
            self.app.update_window(win.id, &mut ui);
            let out = ui.finish_frame();

            let w = win.surface.width_px();
            let h = win.surface.height_px();
            let damage = win
                .damage
                .diff(&win.paint, w, h, self.theme_ctx.scale, force_full);
            if force_full || !damage.is_empty() {
                let opt = if force_full { None } else { Some(&damage) };
                render_paint_list(
                    &win.paint,
                    win.surface.surface_mut(),
                    self.theme_ctx.scale,
                    opt,
                    &self.fonts,
                    &mut self.glyphs,
                    &mut self.shadows,
                );
            }
            win.last_damage = damage;
            win.repaint_after = out.repaint_after;
            win.pointer_shape = out.pointer_shape;
            win.overlays = out.overlays.clone();
            win.commands = out.commands.clone();
            win.frame_count += 1;
            out
        };

        let mut newly_opened: Vec<WindowId> = Vec::new();
        let mut close_self = false;
        let mut close_keys: Vec<Id> = Vec::new();

        for cmd in frame_out.commands {
            match cmd {
                WindowCommand::SetTitle(title) => {
                    if let Some(win) = self.find_win_mut(id) {
                        win.title = title;
                    }
                }
                WindowCommand::OpenWindow { key, options } => {
                    if let Some(new_id) = self.open_secondary_window(key, *options) {
                        newly_opened.push(new_id);
                    }
                }
                WindowCommand::CloseWindow(key) => {
                    close_keys.push(key);
                }
                WindowCommand::Close => {
                    close_self = true;
                }
                WindowCommand::SetPointer(_)
                | WindowCommand::SetClipboard(_)
                | WindowCommand::RequestClipboard
                | WindowCommand::SetState(_)
                | WindowCommand::Notify(_)
                | WindowCommand::OpenPopup(_)
                | WindowCommand::OpenDialog(_) => {}
            }
        }

        for new_id in newly_opened {
            self.run_frame_for(new_id, true);
        }

        if close_self && id != PRIMARY_WINDOW {
            self.remove_secondary_window_by_id(id);
        }
        for key in close_keys {
            if let Some(target_id) = self.window_id_for_key(key)
                && target_id != PRIMARY_WINDOW
            {
                self.remove_secondary_window_by_id(target_id);
            }
        }
    }

    fn open_secondary_window(&mut self, key: Id, options: WindowOptions) -> Option<WindowId> {
        if self.windows.iter().any(|w| w.key == key) {
            return None;
        }
        let size = Size::new(options.size.w.max(1.0), options.size.h.max(1.0));
        let surface = TestSurface::new(size, self.theme_ctx.scale).ok()?;
        let new_id = self.next_window_id;
        self.next_window_id += 1;
        self.windows
            .push(TestWindow::new(new_id, key, options.title, surface));
        self.app.on_window_opened(new_id, key);
        Some(new_id)
    }

    fn remove_secondary_window_by_id(&mut self, id: WindowId) {
        if let Some(pos) = self.windows.iter().position(|w| w.id == id) {
            let removed = self.windows.remove(pos);
            self.app.on_window_closed(removed.id, removed.key);
            if self.active_window == id {
                self.active_window = PRIMARY_WINDOW;
            }
        }
    }
}
