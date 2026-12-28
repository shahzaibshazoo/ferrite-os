//! Headless offscreen test harness for `fe-ui` and Ferrite GUI applications.
//!
//! Renders any [`App`] without a compositor into an offscreen pixel surface at
//! a chosen logical size, display scale, and [`Theme`]. Supports scripted input
//! simulation (pointer moves, clicks by coordinate or label, drags, scrolling,
//! typing, key presses, shortcuts, theme/scale changes), widget snapshot
//! queries, damage verification, and PNG export via `fe-image`.

use alloc::boxed::Box;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt;
use core::time::Duration;

use fe_display::keyboard::{Shortcut, ShortcutKey};
use fe_display::{KeyAction, Modifiers, PointerShape};
use fe_font::{FontSet, GlyphCache};
use fe_gfx::{Point, RectF, Region, ShadowCache, Surface};
use fe_image::{Image, PngCompression, encode_png};
use fe_theme::{Accent, DEFAULT_FONT_SIZE, Theme, ThemeId};
use fe_ulib::{Errno, fs};

use crate::app::{App, WindowCommand, load_system_fonts};
use crate::context::{StateStore, ThemeContext, Ui, WidgetRecord};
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

/// Headless driver that runs an [`App`] against an offscreen [`TestSurface`].
pub struct TestApp<A: App> {
    app: A,
    surface: TestSurface,
    theme_ctx: ThemeContext,
    state: StateStore,
    input: InputState,
    paint: PaintList,
    damage: DamageTracker,
    last_damage: Region,
    fonts: FontSet,
    glyphs: GlyphCache,
    shadows: ShadowCache,
    widgets: Vec<WidgetSnapshot>,
    commands: Vec<WindowCommand>,
    repaint_after: Option<Duration>,
    pointer_shape: PointerShape,
    frame_count: u64,
}

impl<A: App> TestApp<A> {
    /// Creates a headless test driver and immediately renders the initial frame.
    pub fn new(app: A, config: TestConfig) -> Result<TestApp<A>, TestError> {
        let logical = Size::new(config.width, config.height);
        let surface = TestSurface::new(logical, config.scale)?;
        let mut theme_ctx = ThemeContext::new(config.theme, config.scale);
        theme_ctx.reduce_motion = config.reduce_motion;
        let fonts = config.fonts.unwrap_or_else(load_system_fonts);

        let mut harness = TestApp {
            app,
            surface,
            theme_ctx,
            state: StateStore::new(),
            input: InputState::default(),
            paint: PaintList::new(),
            damage: DamageTracker::new(),
            last_damage: Region::new(),
            fonts,
            glyphs: GlyphCache::default(),
            shadows: ShadowCache::new(),
            widgets: Vec::new(),
            commands: Vec::new(),
            repaint_after: None,
            pointer_shape: PointerShape::Arrow,
            frame_count: 0,
        };
        harness.run_frame(true);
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

    /// Current offscreen surface.
    pub fn surface(&self) -> &TestSurface {
        &self.surface
    }

    /// Active theme context.
    pub fn theme_ctx(&self) -> &ThemeContext {
        &self.theme_ctx
    }

    /// All widget snapshots recorded on the most recent frame.
    pub fn widgets(&self) -> &[WidgetSnapshot] {
        &self.widgets
    }

    /// All non-empty widget labels recorded on the most recent frame in draw order.
    pub fn labels(&self) -> Vec<&str> {
        self.widgets
            .iter()
            .filter(|w| !w.label.is_empty())
            .map(|w| w.label.as_str())
            .collect()
    }

    /// Finds the first recorded widget whose label matches `label` exactly.
    pub fn find_by_label(&self, label: &str) -> Option<&WidgetSnapshot> {
        self.widgets.iter().find(|w| w.label == label)
    }

    /// Finds every recorded widget whose label matches `label` exactly.
    pub fn find_all_by_label(&self, label: &str) -> Vec<&WidgetSnapshot> {
        self.widgets.iter().filter(|w| w.label == label).collect()
    }

    /// Returns the logical bounding rectangle of the first widget matching `label`.
    pub fn widget_rect(&self, label: &str) -> Option<RectF> {
        self.find_by_label(label).map(|w| w.rect)
    }

    /// Returns the currently focused widget identifier, if any.
    pub fn focused_id(&self) -> Option<Id> {
        self.state.focused()
    }

    /// Device-pixel damage region redrawn during the last frame.
    pub fn last_damage(&self) -> &Region {
        &self.last_damage
    }

    /// Window commands emitted during the most recent frame.
    pub fn last_commands(&self) -> &[WindowCommand] {
        &self.commands
    }

    /// Repaint timer requested by the app during the most recent frame.
    pub fn repaint_after(&self) -> Option<Duration> {
        self.repaint_after
    }

    /// Pointer shape requested during the most recent frame.
    pub fn pointer_shape(&self) -> PointerShape {
        self.pointer_shape
    }

    /// Total frames rendered since construction.
    pub fn frame_count(&self) -> u64 {
        self.frame_count
    }

    /// Runs one idle update frame with incremental damage rendering.
    pub fn step(&mut self) {
        self.input.begin_frame();
        self.run_frame(false);
    }

    /// Forces a full redraw of the offscreen surface on a new frame.
    pub fn render_full(&mut self) {
        self.input.begin_frame();
        self.run_frame(true);
    }

    /// Delivers a single [`UiEvent`] and executes one frame update.
    pub fn send_event(&mut self, event: UiEvent) {
        self.input.begin_frame();
        self.app.on_event(&event);
        self.input.apply_event(event);
        self.run_frame(false);
    }

    /// Moves the pointer to logical coordinates `(x, y)` and updates.
    pub fn move_to(&mut self, x: f32, y: f32) {
        self.send_event(UiEvent::PointerMove {
            pos: Point::new(x, y),
        });
    }

    /// Presses a pointer button at logical `(x, y)` and updates.
    pub fn mouse_down(&mut self, x: f32, y: f32, button: PointerButton) {
        self.send_event(UiEvent::PointerButton {
            pos: Point::new(x, y),
            button,
            pressed: true,
            clicks: 1,
            modifiers: self.input.modifiers,
        });
    }

    /// Releases a pointer button at logical `(x, y)` and updates.
    pub fn mouse_up(&mut self, x: f32, y: f32, button: PointerButton) {
        self.send_event(UiEvent::PointerButton {
            pos: Point::new(x, y),
            button,
            pressed: false,
            clicks: 1,
            modifiers: self.input.modifiers,
        });
    }

    /// Performs a primary button press and release at logical `(x, y)`.
    pub fn click_at(&mut self, x: f32, y: f32) {
        self.mouse_down(x, y, PointerButton::Primary);
        self.mouse_up(x, y, PointerButton::Primary);
    }

    /// Performs a double primary click at logical `(x, y)`.
    pub fn double_click_at(&mut self, x: f32, y: f32) {
        self.click_at(x, y);
        let pos = Point::new(x, y);
        self.send_event(UiEvent::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed: true,
            clicks: 2,
            modifiers: self.input.modifiers,
        });
        self.send_event(UiEvent::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed: false,
            clicks: 2,
            modifiers: self.input.modifiers,
        });
    }

    /// Performs a secondary (right) click at logical `(x, y)`.
    pub fn right_click_at(&mut self, x: f32, y: f32) {
        self.mouse_down(x, y, PointerButton::Secondary);
        self.mouse_up(x, y, PointerButton::Secondary);
    }

    /// Looks up the first widget matching `label` and clicks its logical center.
    pub fn click_label(&mut self, label: &str) -> Result<(), TestError> {
        let Some(widget) = self.find_by_label(label) else {
            return Err(TestError::WidgetNotFound(label.to_string()));
        };
        let c = widget.center();
        self.click_at(c.x, c.y);
        Ok(())
    }

    /// Drags with the primary button from `from` to `to`.
    pub fn drag(&mut self, from: Point, to: Point) {
        self.mouse_down(from.x, from.y, PointerButton::Primary);
        self.move_to(to.x, to.y);
        self.mouse_up(to.x, to.y, PointerButton::Primary);
    }

    /// Emits a logical scroll delta at the current pointer position (or window center).
    pub fn scroll(&mut self, dx: f32, dy: f32) {
        let pos = self.input.pointer.pos.unwrap_or_else(|| {
            let s = self.surface.logical_size();
            Point::new(s.w * 0.5, s.h * 0.5)
        });
        self.send_event(UiEvent::Scroll {
            pos,
            delta: ScrollDelta { x: dx, y: dy },
            modifiers: self.input.modifiers,
        });
    }

    /// Types UTF-8 text into the currently focused widget.
    pub fn type_text(&mut self, text: &str) {
        self.send_event(UiEvent::Text(text.to_string()));
    }

    /// Presses and releases a key code with explicit modifiers.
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

    /// Resizes the offscreen surface and renders a fresh frame.
    pub fn resize(&mut self, width: f32, height: f32) -> Result<(), TestError> {
        let next = TestSurface::new(Size::new(width, height), self.theme_ctx.scale)?;
        self.surface = next;
        self.damage.invalidate();
        self.input.begin_frame();
        self.run_frame(true);
        Ok(())
    }

    /// Switches the active [`Theme`] immediately and renders a fresh frame.
    pub fn set_theme(&mut self, theme: Theme) {
        self.theme_ctx.theme = theme;
        self.damage.invalidate();
        self.input.begin_frame();
        self.run_frame(true);
    }

    /// Switches the display scale factor, reallocates the surface, and renders a fresh frame.
    pub fn set_scale(&mut self, scale: f32) -> Result<(), TestError> {
        let logical = self.surface.logical_size();
        let next = TestSurface::new(logical, scale)?;
        self.theme_ctx.scale = next.scale();
        self.surface = next;
        self.damage.invalidate();
        self.input.begin_frame();
        self.run_frame(true);
        Ok(())
    }

    /// Replays every step in `script` in order.
    pub fn run_script(&mut self, script: &InputScript) -> Result<(), TestError> {
        for step in script.steps() {
            match step {
                TestStep::MoveTo(x, y) => self.move_to(*x, *y),
                TestStep::ClickAt(x, y) => self.click_at(*x, *y),
                TestStep::DoubleClickAt(x, y) => self.double_click_at(*x, *y),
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
                TestStep::Step => self.step(),
            }
        }
        Ok(())
    }

    /// Encodes the current offscreen surface as PNG bytes.
    pub fn encode_png(&self) -> Result<Vec<u8>, TestError> {
        self.surface.encode_png()
    }

    /// Writes the current offscreen surface as a PNG file to `path`.
    pub fn save_png(&self, path: &str) -> Result<(), TestError> {
        self.surface.save_png(path)
    }

    /// Verifies that the incrementally drawn offscreen pixels equal a full redraw of the same frame.
    pub fn assert_damage_matches_full(&mut self) -> Result<(), TestError> {
        let w = self.surface.width_px();
        let h = self.surface.height_px();
        let mut full = Surface::try_new(w, h).ok_or(TestError::InvalidSize)?;
        render_paint_list(
            &self.paint,
            &mut full,
            self.theme_ctx.scale,
            None,
            &self.fonts,
            &mut self.glyphs,
            &mut self.shadows,
        );
        let inc = self.surface.pixels();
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

    fn run_frame(&mut self, force_full: bool) {
        let logical = self.surface.logical_size();
        let mut ui = Ui::new(
            logical,
            &self.theme_ctx,
            &self.input,
            &mut self.state,
            &mut self.paint,
            &self.fonts,
            &mut self.widgets,
        );
        self.app.update(&mut ui);
        let (repaint_after, pointer_shape, commands) = ui.finish();
        self.repaint_after = repaint_after;
        self.pointer_shape = pointer_shape;
        self.commands = commands;

        let w = self.surface.width_px();
        let h = self.surface.height_px();
        let damage = self
            .damage
            .diff(&self.paint, w, h, self.theme_ctx.scale, force_full);
        if force_full || !damage.is_empty() {
            let opt = if force_full { None } else { Some(&damage) };
            render_paint_list(
                &self.paint,
                self.surface.surface_mut(),
                self.theme_ctx.scale,
                opt,
                &self.fonts,
                &mut self.glyphs,
                &mut self.shadows,
            );
        }
        self.last_damage = damage;
        self.frame_count += 1;
    }
}
