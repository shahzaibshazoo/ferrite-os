//! Theme context, per-scope styling, persistent widget state, and the immediate mode [`Ui`].

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::any::Any;
use core::hash::Hash;
use core::time::Duration;

use fe_abi::input::{
    KEY_DOWN, KEY_END, KEY_ENTER, KEY_ESC, KEY_HOME, KEY_LEFT, KEY_PAGEDOWN, KEY_PAGEUP, KEY_RIGHT,
    KEY_SPACE, KEY_TAB, KEY_UP,
};
use fe_display::{Appearance, PointerShape, WindowId};
use fe_font::{FontSet, LayoutOptions, TextStyle, layout_text};
use fe_gfx::{Color, Point, RectF};
use fe_theme::{Colors, Fonts, Metrics, Shadows, Theme, scaled};
use fe_util::config::Config;

use crate::app::{PRIMARY_WINDOW, WindowCommand, WindowOptions, primary_window_key};
use crate::event::{InputState, PointerButton, Response};
use crate::geom::{CrossAlign, Direction, Edges, Length, MainAlign, Size, Vec2};
use crate::id::Id;
use crate::layout::{
    GridSpec, LayoutCursor, PanelSide, ScrollOptions, ScrollPhysics, ScrollState, SplitState,
    StackLayout, VirtualListRange, flex_sizes,
};
use crate::paint::{PaintList, Painter};

/// Active visual theme, display scale, and user accessibility preferences.
#[derive(Clone, Debug, PartialEq)]
pub struct ThemeContext {
    /// Resolved theme palette, typography, metrics, and shadows.
    pub theme: Theme,
    /// Display scale factor in `1.0..=2.0`.
    pub scale: f32,
    /// Disables transitions and animations when true.
    pub reduce_motion: bool,
    /// Uses 24-hour clock formatting when true.
    pub clock_24h: bool,
    /// Configured wallpaper name or path.
    pub wallpaper: String,
}

impl Default for ThemeContext {
    fn default() -> ThemeContext {
        ThemeContext {
            theme: Theme::default(),
            scale: 1.0,
            reduce_motion: false,
            clock_24h: true,
            wallpaper: String::new(),
        }
    }
}

impl ThemeContext {
    /// Creates a theme context with explicit `theme` and display `scale`.
    pub fn new(theme: Theme, scale: f32) -> ThemeContext {
        ThemeContext {
            theme,
            scale: clamp_scale(scale),
            ..ThemeContext::default()
        }
    }

    /// Builds a theme context from a compositor [`Appearance`] event.
    pub fn from_appearance(appearance: &Appearance) -> ThemeContext {
        let mut ctx = ThemeContext::default();
        ctx.apply_appearance(appearance);
        ctx
    }

    /// Parses `~/.config/appearance.conf` content into a [`ThemeContext`].
    pub fn from_config_str(text: &str) -> ThemeContext {
        let cfg = Config::parse(text);
        let theme_name = cfg.str_or("theme", "core-light");
        let accent_name = cfg.str_or("accent", "enamel");
        let font_size = cfg
            .get("font_size")
            .and_then(|v| v.parse::<u32>().ok())
            .filter(|&s| s > 0)
            .unwrap_or(fe_theme::DEFAULT_FONT_SIZE);
        let scale = cfg
            .get("scale")
            .and_then(|v| v.parse::<f32>().ok())
            .unwrap_or(1.0);
        let reduce_motion = cfg.bool_or("reduce_motion", false);
        let clock_24h = cfg.bool_or("clock_24h", true);
        let wallpaper = cfg.str_or("wallpaper", "").to_string();
        ThemeContext {
            theme: Theme::load_or_default(theme_name, accent_name, font_size),
            scale: clamp_scale(scale),
            reduce_motion,
            clock_24h,
            wallpaper,
        }
    }

    /// Applies an [`Appearance`] update immediately.
    pub fn apply_appearance(&mut self, appearance: &Appearance) {
        let font_size = if appearance.font_size == 0 {
            fe_theme::DEFAULT_FONT_SIZE
        } else {
            appearance.font_size
        };
        self.theme = Theme::load_or_default(&appearance.theme, &appearance.accent, font_size);
        self.scale = clamp_scale(appearance.scale());
        self.reduce_motion = appearance.reduce_motion;
        self.clock_24h = appearance.clock_24h;
        self.wallpaper = appearance.wallpaper.clone();
    }

    /// Active color palette.
    pub fn colors(&self) -> &Colors {
        &self.theme.colors
    }

    /// Active spacing and control metrics.
    pub fn metrics(&self) -> &Metrics {
        &self.theme.metrics
    }

    /// Active logical typography ramp.
    pub fn fonts(&self) -> &Fonts {
        &self.theme.fonts
    }

    /// Active floating shadow definitions.
    pub fn shadows(&self) -> &Shadows {
        &self.theme.shadows
    }

    /// Scales a logical [`TextStyle`] for device-pixel rasterization.
    pub fn scaled_style(&self, style: TextStyle) -> TextStyle {
        scaled(style, self.scale)
    }

    /// Returns `0` when `reduce_motion` is enabled, otherwise `normal_ms`.
    pub fn motion_ms(&self, normal_ms: u32) -> u32 {
        if self.reduce_motion { 0 } else { normal_ms }
    }
}

fn clamp_scale(scale: f32) -> f32 {
    if scale.is_finite() {
        scale.clamp(1.0, 2.0)
    } else {
        1.0
    }
}

/// Scoped visual styling overrides active inside a [`Ui`] container.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Style {
    /// Default spacing between items in logical pixels.
    pub spacing: f32,
    /// Default container padding in logical pixels.
    pub padding: Edges,
    /// Control corner radius in logical pixels.
    pub radius: f32,
    /// Active text color override.
    pub text_color: Color,
    /// Active surface background color.
    pub surface_color: Color,
    /// Active border color.
    pub border_color: Color,
    /// Whether interactive controls accept input in this scope.
    pub enabled: bool,
}

impl Style {
    /// Derives default scoped style values from a [`Theme`].
    pub fn from_theme(theme: &Theme) -> Style {
        Style {
            spacing: theme.metrics.space_2,
            padding: Edges::all(theme.metrics.space_3),
            radius: theme.metrics.radius_control,
            text_color: theme.colors.text,
            surface_color: theme.colors.surface,
            border_color: theme.colors.line,
            enabled: true,
        }
    }
}

/// Descriptor for a floating popup window (menu, tooltip, dropdown).
#[derive(Clone, Debug, PartialEq)]
pub struct PopupSpec {
    /// Stable identifier for this popup.
    pub id: Id,
    /// Anchor rectangle in parent logical coordinates.
    pub anchor: RectF,
    /// Desired popup size in logical pixels.
    pub size: Size,
    /// Optional title or debug label.
    pub label: String,
}

/// Descriptor for a modal or window-backed dialog.
#[derive(Clone, Debug, PartialEq)]
pub struct DialogSpec {
    /// Stable identifier for this dialog.
    pub id: Id,
    /// Dialog title shown in the header.
    pub title: String,
    /// Desired logical size.
    pub size: Size,
    /// True when the dialog blocks interaction with the parent window.
    pub modal: bool,
    /// True to open as a real compositor dialog window when supported.
    pub native_window: bool,
}

/// Kind of floating overlay recorded by [`Ui::popup`] or [`Ui::dialog`].
#[derive(Clone, Debug, PartialEq)]
pub enum OverlayKind {
    /// Anchored popup (menu, tooltip, dropdown, popover).
    Popup(PopupSpec),
    /// Modal or modeless dialog.
    Dialog(DialogSpec),
}

/// Recorded floating overlay layer containing its own paint commands and widget tree.
#[derive(Clone, Debug, PartialEq)]
pub struct OverlayLayer {
    /// Popup or dialog descriptor.
    pub kind: OverlayKind,
    /// Bounding rectangle in parent-window logical coordinates.
    pub rect: RectF,
    /// Drawing commands in parent-window logical coordinates.
    pub paint: PaintList,
    /// Widgets recorded inside this overlay in parent-window logical coordinates.
    pub widgets: Vec<WidgetRecord>,
}

impl OverlayLayer {
    /// Stable identifier of this popup or dialog.
    pub fn id(&self) -> Id {
        match &self.kind {
            OverlayKind::Popup(spec) => spec.id,
            OverlayKind::Dialog(spec) => spec.id,
        }
    }

    /// True if this overlay is a popup.
    pub fn is_popup(&self) -> bool {
        matches!(self.kind, OverlayKind::Popup(_))
    }

    /// True if this overlay is a dialog.
    pub fn is_dialog(&self) -> bool {
        matches!(self.kind, OverlayKind::Dialog(_))
    }

    /// True if this overlay is a modal dialog that blocks interaction with the parent window.
    pub fn is_modal(&self) -> bool {
        matches!(&self.kind, OverlayKind::Dialog(spec) if spec.modal)
    }

    /// True if the compositor runtime should back this overlay with a native child window.
    pub fn is_native_window(&self) -> bool {
        match &self.kind {
            OverlayKind::Popup(_) => true,
            OverlayKind::Dialog(spec) => spec.native_window,
        }
    }

    /// Returns a standalone [`PaintList`] translated so `(self.rect.x, self.rect.y)` maps to `(0, 0)`.
    pub fn local_paint_list(&self, clear_color: Color) -> PaintList {
        let mut out = PaintList::new();
        out.push(crate::paint::PaintCmd::Clear { color: clear_color });
        let shifted = self.paint.translated(-self.rect.x, -self.rect.y);
        out.extend_from_list(&shifted);
        out
    }
}

/// Complete output of a single [`Ui`] update pass returned by [`Ui::finish_frame`].
#[derive(Clone, Debug)]
pub struct FrameOutput {
    /// Optional follow-up repaint delay requested during this frame.
    pub repaint_after: Option<Duration>,
    /// Pointer cursor shape requested for this frame.
    pub pointer_shape: PointerShape,
    /// Window-level commands queued during this frame.
    pub commands: Vec<WindowCommand>,
    /// Floating popup and dialog layers emitted during this frame in z-order.
    pub overlays: Vec<OverlayLayer>,
}

/// Snapshot metadata recorded for each widget emitted during a frame.
///
/// Consumed by [`crate::testing`] for label queries and coordinate assertions.
#[derive(Clone, Debug, PartialEq)]
pub struct WidgetRecord {
    /// Stable widget identifier.
    pub id: Id,
    /// Widget kind tag such as `"button"`, `"label"`, or `"text_field"`.
    pub kind: &'static str,
    /// Accessible or visible label text.
    pub label: String,
    /// Bounding rectangle in logical pixels.
    pub rect: RectF,
    /// True if the widget was enabled this frame.
    pub enabled: bool,
    /// True if the widget held focus this frame.
    pub focused: bool,
}

impl WidgetRecord {
    /// Logical center point of this widget rectangle.
    pub fn center(&self) -> Point {
        self.rect.center()
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct RowLayoutMemory {
    column_count: usize,
    item_count: usize,
    items_main_sum: f32,
    cross_extent: f32,
}

#[derive(Clone, Copy, Debug, Default)]
struct ColumnLayoutMemory {
    item_count: usize,
    items_main_sum: f32,
}

/// Persistent cross-frame widget state, focus tracking, and interaction memory.
#[derive(Default)]
pub struct StateStore {
    entries: BTreeMap<Id, Box<dyn Any>>,
    focused: Option<Id>,
    keyboard_focus: bool,
    active_pointer: Option<Id>,
    tab_order: Vec<Id>,
    prev_overlay_rects: Vec<(Id, RectF)>,
    prev_modal_active: bool,
}

impl StateStore {
    /// Creates an empty state store.
    pub fn new() -> StateStore {
        StateStore::default()
    }

    /// Reads immutable typed state stored under `id`.
    pub fn get<T: 'static>(&self, id: Id) -> Option<&T> {
        self.entries.get(&id).and_then(|v| v.downcast_ref::<T>())
    }

    /// Reads mutable typed state stored under `id`.
    pub fn get_mut<T: 'static>(&mut self, id: Id) -> Option<&mut T> {
        self.entries
            .get_mut(&id)
            .and_then(|v| v.downcast_mut::<T>())
    }

    /// Gets or initializes typed state stored under `id`.
    pub fn get_or_insert_with<T: 'static>(&mut self, id: Id, init: impl FnOnce() -> T) -> &mut T {
        let needs_insert = self.entries.get(&id).is_none_or(|v| !v.is::<T>());
        if needs_insert {
            self.entries.insert(id, Box::new(init()));
        }
        self.entries
            .get_mut(&id)
            .and_then(|v| v.downcast_mut::<T>())
            .expect("inserted value matches requested type")
    }

    /// Removes any state stored under `id`.
    pub fn remove(&mut self, id: Id) {
        self.entries.remove(&id);
    }

    /// Returns the currently focused widget identifier, if any.
    pub fn focused(&self) -> Option<Id> {
        self.focused
    }

    /// True if `id` currently holds input focus.
    pub fn is_focused(&self, id: Id) -> bool {
        self.focused == Some(id)
    }

    /// True if `id` holds keyboard focus (should display the 2-pixel focus ring).
    pub fn is_keyboard_focused(&self, id: Id) -> bool {
        self.keyboard_focus && self.focused == Some(id)
    }

    /// Moves focus to `id`. Set `via_keyboard` to display the visible focus ring.
    pub fn request_focus(&mut self, id: Id, via_keyboard: bool) {
        self.focused = Some(id);
        self.keyboard_focus = via_keyboard;
    }

    /// Clears focus from all widgets.
    pub fn clear_focus(&mut self) {
        self.focused = None;
        self.keyboard_focus = false;
    }

    /// Returns the widget id currently capturing an active pointer press/drag.
    pub fn active_pointer(&self) -> Option<Id> {
        self.active_pointer
    }

    /// Clears the current frame's tab order list before a new update pass.
    pub(crate) fn begin_frame(&mut self) {
        self.tab_order.clear();
    }

    /// Registers a focusable widget in this frame's tab order.
    pub(crate) fn register_focusable(&mut self, id: Id) {
        self.tab_order.push(id);
    }

    /// Clears the active tab order (used so modal dialogs capture keyboard focus cycling).
    pub(crate) fn clear_tab_order(&mut self) {
        self.tab_order.clear();
    }

    /// Stores the overlay geometry and modal status observed at the end of a frame.
    pub(crate) fn set_overlay_state(
        &mut self,
        rects: Vec<(Id, RectF)>,
        modal_active: bool,
    ) -> bool {
        let changed = self.prev_overlay_rects != rects || self.prev_modal_active != modal_active;
        self.prev_overlay_rects = rects;
        self.prev_modal_active = modal_active;
        changed
    }

    /// Returns the previous-frame rectangle of overlay `id`, if it was open.
    pub(crate) fn prev_overlay_rect(&self, id: Id) -> Option<RectF> {
        self.prev_overlay_rects
            .iter()
            .find(|(oid, _)| *oid == id)
            .map(|(_, r)| *r)
    }

    /// True if `point` falls inside any overlay rendered on the previous frame.
    pub(crate) fn point_in_prev_overlay(&self, point: Point) -> bool {
        self.prev_overlay_rects
            .iter()
            .any(|(_, r)| r.contains(point.x, point.y))
    }

    /// True if a modal dialog was active on the previous frame.
    pub(crate) fn prev_modal_active(&self) -> bool {
        self.prev_modal_active
    }

    /// Cycles keyboard focus forward or backward across registered focusable widgets.
    pub(crate) fn cycle_focus(&mut self, backward: bool) {
        if self.tab_order.is_empty() {
            return;
        }
        let next = match self
            .focused
            .and_then(|f| self.tab_order.iter().position(|&id| id == f))
        {
            None => {
                if backward {
                    self.tab_order.len() - 1
                } else {
                    0
                }
            }
            Some(idx) => {
                if backward {
                    if idx == 0 {
                        self.tab_order.len() - 1
                    } else {
                        idx - 1
                    }
                } else {
                    (idx + 1) % self.tab_order.len()
                }
            }
        };
        self.focused = Some(self.tab_order[next]);
        self.keyboard_focus = true;
    }
}

/// Immediate mode UI context passed into [`crate::App::update`].
pub struct Ui<'a> {
    window_id: WindowId,
    window_key: Id,
    window_size: Size,
    theme_ctx: &'a ThemeContext,
    style: Style,
    input: &'a InputState,
    state: &'a mut StateStore,
    paint: &'a mut PaintList,
    fonts: &'a FontSet,
    layout_stack: Vec<LayoutCursor>,
    clip_stack: Vec<RectF>,
    id_stack: Vec<Id>,
    widgets: &'a mut Vec<WidgetRecord>,
    repaint_after: Option<Duration>,
    pointer_shape: PointerShape,
    commands: Vec<WindowCommand>,
    overlays: Vec<OverlayLayer>,
    overlay_depth: usize,
    native_overlays: bool,
    registered_shortcuts: Vec<String>,
    tab_captured: bool,
}

impl<'a> Ui<'a> {
    /// Creates a frame `Ui` targeting the primary logical window of `window_size`.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        window_size: Size,
        theme_ctx: &'a ThemeContext,
        input: &'a InputState,
        state: &'a mut StateStore,
        paint: &'a mut PaintList,
        fonts: &'a FontSet,
        widgets: &'a mut Vec<WidgetRecord>,
    ) -> Ui<'a> {
        Ui::new_for_window(
            PRIMARY_WINDOW,
            primary_window_key(),
            window_size,
            theme_ctx,
            input,
            state,
            paint,
            fonts,
            widgets,
        )
    }

    /// Creates a frame `Ui` targeting a specific window identified by `window_id` and `window_key`.
    #[allow(clippy::too_many_arguments)]
    pub fn new_for_window(
        window_id: WindowId,
        window_key: Id,
        window_size: Size,
        theme_ctx: &'a ThemeContext,
        input: &'a InputState,
        state: &'a mut StateStore,
        paint: &'a mut PaintList,
        fonts: &'a FontSet,
        widgets: &'a mut Vec<WidgetRecord>,
    ) -> Ui<'a> {
        state.begin_frame();
        widgets.clear();
        let style = Style::from_theme(&theme_ctx.theme);
        let root_rect = RectF::new(0.0, 0.0, window_size.w, window_size.h);
        paint.clear();
        paint.push(crate::paint::PaintCmd::Clear {
            color: theme_ctx.theme.colors.surface,
        });
        let root_layout = StackLayout::column(theme_ctx.theme.metrics.space_2)
            .padding(Edges::all(theme_ctx.theme.metrics.space_4));
        Ui {
            window_id,
            window_key,
            window_size,
            theme_ctx,
            style,
            input,
            state,
            paint,
            fonts,
            layout_stack: vec![LayoutCursor::new(root_rect, root_layout)],
            clip_stack: vec![root_rect],
            id_stack: vec![window_key],
            widgets,
            repaint_after: None,
            pointer_shape: PointerShape::Arrow,
            commands: Vec::new(),
            overlays: Vec::new(),
            overlay_depth: 0,
            native_overlays: false,
            registered_shortcuts: Vec::new(),
            tab_captured: false,
        }
    }

    /// Configures whether native-window overlays (popups and `native_window: true` dialogs) are
    /// omitted from the parent paint list because the runtime renders them in dedicated child windows.
    pub fn set_native_overlays(&mut self, enabled: bool) {
        self.native_overlays = enabled;
    }

    /// Finalizes frame-level keyboard navigation, composites inline overlays in z-order, and returns full [`FrameOutput`].
    pub fn finish_frame(mut self) -> FrameOutput {
        if !self.tab_captured
            && self.input.key_pressed(KEY_TAB)
            && !self.input.modifiers.ctrl
            && !self.input.modifiers.alt
            && !self.input.modifiers.meta
        {
            self.state.cycle_focus(self.input.modifiers.shift);
            self.request_repaint();
        }
        if self.input.pointer.primary_released() || !self.input.pointer.primary_down {
            self.state.active_pointer = None;
        }

        let overlay_rects: Vec<(Id, RectF)> = self
            .overlays
            .iter()
            .map(|layer| (layer.id(), layer.rect))
            .collect();
        let any_modal = self.overlays.iter().any(OverlayLayer::is_modal);
        if self.state.set_overlay_state(overlay_rects, any_modal) {
            self.request_repaint();
        }

        let scrim_rect = RectF::new(0.0, 0.0, self.window_size.w, self.window_size.h);
        for layer in &self.overlays {
            if !self.native_overlays || !layer.is_native_window() {
                if layer.is_modal() {
                    self.paint.push(crate::paint::PaintCmd::FillRect {
                        rect: scrim_rect,
                        color: Color::rgba(15, 23, 42, 96),
                    });
                }
                self.paint.extend_from_list(&layer.paint);
            }
            self.widgets.extend(layer.widgets.iter().cloned());
        }

        FrameOutput {
            repaint_after: self.repaint_after,
            pointer_shape: self.pointer_shape,
            commands: self.commands,
            overlays: self.overlays,
        }
    }

    /// Finalizes frame-level keyboard navigation (Tab / Shift+Tab) and returns pending commands.
    pub fn finish(self) -> (Option<Duration>, PointerShape, Vec<WindowCommand>) {
        let out = self.finish_frame();
        (out.repaint_after, out.pointer_shape, out.commands)
    }

    /// Compositor identifier of the window currently being drawn.
    pub fn window_id(&self) -> WindowId {
        self.window_id
    }

    /// Stable application key of the window currently being drawn.
    pub fn window_key(&self) -> Id {
        self.window_key
    }

    /// Returns true when the currently drawing window is the primary application window.
    pub fn is_primary_window(&self) -> bool {
        self.window_id == PRIMARY_WINDOW
    }

    /// Logical window dimensions.
    pub fn window_size(&self) -> Size {
        self.window_size
    }

    /// Active theme and display settings.
    pub fn theme_ctx(&self) -> &ThemeContext {
        self.theme_ctx
    }

    /// Active [`Theme`].
    pub fn theme(&self) -> &Theme {
        &self.theme_ctx.theme
    }

    /// Active theme color palette.
    pub fn colors(&self) -> &Colors {
        &self.theme_ctx.theme.colors
    }

    /// Active theme spacing and sizing metrics.
    pub fn metrics(&self) -> &Metrics {
        &self.theme_ctx.theme.metrics
    }

    /// Active theme text style ramp.
    pub fn fonts(&self) -> &Fonts {
        &self.theme_ctx.theme.fonts
    }

    /// Active font set used for text measurement and rendering.
    pub fn font_set(&self) -> &FontSet {
        self.fonts
    }

    /// Current display scale factor.
    pub fn scale(&self) -> f32 {
        self.theme_ctx.scale
    }

    /// Current scoped style settings.
    pub fn style(&self) -> &Style {
        &self.style
    }

    /// Mutable access to scoped style settings.
    pub fn style_mut(&mut self) -> &mut Style {
        &mut self.style
    }

    /// Returns whether interactive widgets are enabled in the current scope.
    pub fn is_enabled(&self) -> bool {
        self.style.enabled
    }

    /// Runs `f` with interactivity disabled when `disabled` is true.
    pub fn with_disabled(&mut self, disabled: bool, f: impl FnOnce(&mut Ui<'_>)) {
        let prev = self.style.enabled;
        if disabled {
            self.style.enabled = false;
        }
        f(self);
        self.style.enabled = prev;
    }

    /// Frame input snapshot.
    pub fn input(&self) -> &InputState {
        self.input
    }

    /// Immutable access to persistent widget state.
    pub fn state(&self) -> &StateStore {
        self.state
    }

    /// Mutable access to persistent widget state.
    pub fn state_mut(&mut self) -> &mut StateStore {
        self.state
    }

    /// Derives a scoped stable identifier from `key`.
    pub fn make_id(&self, key: impl Hash) -> Id {
        let parent = self.id_stack.last().copied().unwrap_or(Id::NULL);
        parent.with(key)
    }

    /// Pushes a nested identifier scope for the duration of `f`.
    pub fn push_id<R>(&mut self, key: impl Hash, f: impl FnOnce(&mut Ui<'_>) -> R) -> R {
        let child = self.make_id(key);
        self.id_stack.push(child);
        let out = f(self);
        self.id_stack.pop();
        out
    }

    /// Remaining unallocated logical rectangle in the current layout cursor.
    pub fn available_rect(&self) -> RectF {
        self.current_cursor().available()
    }

    /// Remaining unallocated logical size in the current layout cursor.
    pub fn available_size(&self) -> Size {
        let r = self.available_rect();
        Size::new(r.w, r.h)
    }

    /// Allocates a rectangle of `size` from the active layout cursor.
    pub fn allocate(&mut self, size: Size) -> RectF {
        self.current_cursor_mut().allocate(size)
    }

    /// Allocates a rectangle using [`Length`] rules on width and height.
    pub fn allocate_sized(&mut self, width: Length, height: Length, intrinsic: Size) -> RectF {
        self.current_cursor_mut()
            .allocate_sized(width, height, intrinsic)
    }

    /// Adds blank spacing along the current layout direction.
    pub fn space(&mut self, amount: f32) {
        self.current_cursor_mut().add_space(amount);
    }

    /// Lays out children horizontally with default theme spacing.
    pub fn row(&mut self, f: impl FnOnce(&mut Ui<'_>)) -> RectF {
        let layout = StackLayout::row(self.theme().metrics.space_2);
        self.row_with(layout, f)
    }

    /// Returns the active layout container's primary flow direction.
    pub fn layout_direction(&self) -> Direction {
        self.current_cursor().direction()
    }

    /// Lays out children horizontally with explicit [`StackLayout`] parameters.
    pub fn row_with(&mut self, layout: StackLayout, f: impl FnOnce(&mut Ui<'_>)) -> RectF {
        let avail = self.available_rect();
        let parent_dir = self.current_cursor().direction();
        let slot_idx = self.current_cursor().item_count();
        let row_id = self.make_id(("row_layout", slot_idx));
        let prev_mem = self
            .state
            .get::<RowLayoutMemory>(row_id)
            .copied()
            .unwrap_or_default();

        let mut cursor = LayoutCursor::new_auto_cross(avail, layout);
        cursor.set_expected_columns(prev_mem.column_count);
        if layout.main_align != MainAlign::Start && prev_mem.item_count > 0 && avail.w < 1_000_000.0
        {
            cursor = cursor.with_main_hint(prev_mem.items_main_sum, prev_mem.item_count);
        }
        if layout.cross_align != CrossAlign::Start && prev_mem.cross_extent > 0.0 {
            cursor = cursor.with_cross_hint(prev_mem.cross_extent);
        }
        self.layout_stack.push(cursor);
        self.id_stack.push(row_id);
        f(self);
        self.id_stack.pop();
        let finished = self
            .layout_stack
            .pop()
            .expect("pushed layout cursor exists");
        let content = finished.content_size();
        let new_mem = RowLayoutMemory {
            column_count: finished.seen_columns(),
            item_count: finished.item_count(),
            items_main_sum: finished.items_main_sum(),
            cross_extent: finished.max_child_cross(),
        };

        let cols_changed = new_mem.column_count != prev_mem.column_count;
        let main_changed = new_mem.item_count != prev_mem.item_count
            || (new_mem.items_main_sum - prev_mem.items_main_sum).abs() > 0.5;
        let cross_changed = (new_mem.cross_extent - prev_mem.cross_extent).abs() > 0.5;
        if cols_changed || main_changed || cross_changed {
            *self
                .state
                .get_or_insert_with(row_id, RowLayoutMemory::default) = new_mem;
            let needs_col_repaint = cols_changed && new_mem.column_count > 1;
            let needs_main_repaint = layout.main_align != MainAlign::Start
                && main_changed
                && new_mem.item_count > 0
                && avail.w < 1_000_000.0;
            let needs_cross_repaint = layout.cross_align != CrossAlign::Start
                && cross_changed
                && finished.item_count() > 1
                && finished.min_child_cross() + 0.5 < finished.max_child_cross();
            if needs_col_repaint || needs_main_repaint || needs_cross_repaint {
                self.request_repaint();
            }
        }

        let total_w = content.w + layout.padding.horizontal();
        let total_h = content.h + layout.padding.vertical();
        let alloc_w = match parent_dir {
            Direction::Horizontal => total_w.min(avail.w),
            Direction::Vertical => avail.w,
        };
        self.allocate(Size::new(alloc_w, total_h))
    }

    /// Lays out children vertically with default theme spacing.
    pub fn column(&mut self, f: impl FnOnce(&mut Ui<'_>)) -> RectF {
        let layout = StackLayout::column(self.theme().metrics.space_2);
        self.column_with(layout, f)
    }

    /// Lays out children vertically with explicit [`StackLayout`] parameters.
    pub fn column_with(&mut self, layout: StackLayout, f: impl FnOnce(&mut Ui<'_>)) -> RectF {
        let avail = self.available_rect();
        let parent_dir = self.current_cursor().direction();
        let slot_idx = self.current_cursor().item_count();
        match parent_dir {
            Direction::Vertical => {
                let col_id = self.make_id(("col_layout", slot_idx));
                let prev_mem = self
                    .state
                    .get::<ColumnLayoutMemory>(col_id)
                    .copied()
                    .unwrap_or_default();
                let mut cursor = LayoutCursor::new(avail, layout);
                if layout.main_align != MainAlign::Start
                    && prev_mem.item_count > 0
                    && avail.h < 1_000_000.0
                {
                    cursor = cursor.with_main_hint(prev_mem.items_main_sum, prev_mem.item_count);
                }
                self.layout_stack.push(cursor);
                self.id_stack.push(col_id);
                f(self);
                self.id_stack.pop();
                let finished = self
                    .layout_stack
                    .pop()
                    .expect("pushed layout cursor exists");
                let content = finished.content_size();
                if layout.main_align != MainAlign::Start && avail.h < 1_000_000.0 {
                    let new_mem = ColumnLayoutMemory {
                        item_count: finished.item_count(),
                        items_main_sum: finished.items_main_sum(),
                    };
                    if new_mem.item_count != prev_mem.item_count
                        || (new_mem.items_main_sum - prev_mem.items_main_sum).abs() > 0.5
                    {
                        *self
                            .state
                            .get_or_insert_with(col_id, ColumnLayoutMemory::default) = new_mem;
                        if new_mem.item_count > 0 {
                            self.request_repaint();
                        }
                    }
                }
                let total_h = content.h + layout.padding.vertical();
                self.allocate(Size::new(avail.w, total_h))
            }
            Direction::Horizontal => {
                let row_gap = self.current_cursor().gap();
                let (col_idx, expected_cols) = self.current_cursor_mut().next_column_share();
                let col_avail_w = if expected_cols > 1 {
                    let remaining = expected_cols.saturating_sub(col_idx).max(1);
                    let gaps = row_gap * (remaining.saturating_sub(1) as f32);
                    ((avail.w - gaps) / remaining as f32).max(0.0)
                } else {
                    avail.w
                };
                let col_id = self.make_id(("col_layout", slot_idx));
                let col_box = RectF::new(avail.x, avail.y, col_avail_w, avail.h);
                self.id_stack.push(col_id);
                let content = self.run_sub_layout(col_box, layout, f);
                self.id_stack.pop();
                let content_w = content.w + layout.padding.horizontal();
                let total_h = content.h + layout.padding.vertical();
                let alloc_w = if expected_cols > 1 {
                    col_avail_w.max(content_w).min(avail.w)
                } else {
                    content_w.min(avail.w)
                };
                self.allocate(Size::new(alloc_w, total_h))
            }
        }
    }

    /// Lays out horizontal slots sized according to [`Length`] specs (including weighted `Fill`)
    /// in a single pass with zero frame latency.
    pub fn flex_row(
        &mut self,
        specs: &[Length],
        mut f: impl FnMut(&mut Ui<'_>, usize, RectF),
    ) -> RectF {
        let avail = self.available_rect();
        if specs.is_empty() {
            return self.allocate(Size::new(avail.w, 0.0));
        }
        let gap = self.theme().metrics.space_2;
        let widths = flex_sizes(avail.w, gap, specs, &[]);
        let slot_layout = StackLayout::column(gap);
        let mut x = avail.x;
        let mut max_h = 0.0_f32;
        for (idx, &w) in widths.iter().enumerate() {
            let slot = RectF::new(x, avail.y, w, avail.h);
            let content = self.push_id(idx, |ui| {
                ui.with_rect(slot, slot_layout, |ui| f(ui, idx, slot))
            });
            max_h = max_h.max(content.h);
            x += w + gap;
        }
        self.allocate(Size::new(avail.w, max_h))
    }

    /// Lays out vertical slots inside `height` sized according to [`Length`] specs (including
    /// weighted `Fill`) in a single pass.
    pub fn flex_column(
        &mut self,
        height: f32,
        specs: &[Length],
        mut f: impl FnMut(&mut Ui<'_>, usize, RectF),
    ) -> RectF {
        let avail = self.available_rect();
        let rect = self.allocate(Size::new(avail.w, height.max(0.0)));
        if specs.is_empty() {
            return rect;
        }
        let gap = self.theme().metrics.space_2;
        let heights = flex_sizes(rect.h, gap, specs, &[]);
        let slot_layout = StackLayout::column(gap);
        let mut y = rect.y;
        for (idx, &h) in heights.iter().enumerate() {
            let slot = RectF::new(rect.x, y, rect.w, h);
            self.push_id(idx, |ui| {
                ui.with_rect(slot, slot_layout, |ui| f(ui, idx, slot));
            });
            y += h + gap;
        }
        rect
    }

    /// Flows pre-sized items horizontally across multiple wrapped lines inside the available width.
    pub fn wrap_row(
        &mut self,
        item_sizes: &[Size],
        gap_x: f32,
        gap_y: f32,
        mut f: impl FnMut(&mut Ui<'_>, usize, RectF),
    ) -> RectF {
        let avail = self.available_rect();
        if item_sizes.is_empty() {
            return self.allocate(Size::new(avail.w, 0.0));
        }
        let gx = gap_x.max(0.0);
        let gy = gap_y.max(0.0);
        let max_w = avail.w.max(0.0);
        let mut rects = Vec::with_capacity(item_sizes.len());
        let mut x = 0.0_f32;
        let mut y = 0.0_f32;
        let mut line_h = 0.0_f32;
        for &sz in item_sizes {
            let w = sz.w.max(0.0);
            let h = sz.h.max(0.0);
            if x > 0.0 && x + w > max_w {
                x = 0.0;
                y += line_h + gy;
                line_h = 0.0;
            }
            rects.push(RectF::new(avail.x + x, avail.y + y, w, h));
            x += w + gx;
            line_h = line_h.max(h);
        }
        let total_h = y + line_h;
        let bounds = self.allocate(Size::new(avail.w, total_h));
        let item_layout = StackLayout::column(0.0);
        for (idx, item_rect) in rects.into_iter().enumerate() {
            self.push_id(idx, |ui| {
                ui.with_rect(item_rect, item_layout, |ui| f(ui, idx, item_rect));
            });
        }
        bounds
    }

    /// Runs `f` inside an explicit logical `rect` with `layout`.
    pub fn with_rect(
        &mut self,
        rect: RectF,
        layout: StackLayout,
        f: impl FnOnce(&mut Ui<'_>),
    ) -> Size {
        self.run_sub_layout(rect, layout, f)
    }

    /// Returns the active hit-testing clip rectangle in logical window coordinates.
    pub fn clip_rect(&self) -> RectF {
        self.clip_stack
            .last()
            .copied()
            .unwrap_or_else(|| RectF::new(0.0, 0.0, self.window_size.w, self.window_size.h))
    }

    /// Runs `f` with pointer hit-testing clipped to the intersection of `rect` and the active clip rectangle.
    pub fn with_clip_rect<R>(&mut self, rect: RectF, f: impl FnOnce(&mut Ui<'_>) -> R) -> R {
        let next = intersect_rectf(self.clip_rect(), rect);
        self.clip_stack.push(next);
        let out = f(self);
        self.clip_stack.pop();
        out
    }

    /// Splits a docked panel (`Left`, `Right`, `Top`, `Bottom`, `Center`) from the current container.
    pub fn panel(&mut self, side: PanelSide, extent: f32, f: impl FnOnce(&mut Ui<'_>)) -> RectF {
        let panel_idx = self.current_cursor().panel_count();
        let panel_rect = self.current_cursor_mut().take_panel(side, extent);
        let layout = StackLayout::column(self.theme().metrics.space_2)
            .padding(Edges::all(self.theme().metrics.space_2));
        self.push_id(("panel", side, panel_idx), |ui| {
            ui.run_sub_layout(panel_rect, layout, f);
        });
        panel_rect
    }

    /// Lays out `count` cells according to `spec` and calls `f(ui, index, cell_rect)`.
    pub fn grid(
        &mut self,
        spec: GridSpec,
        count: usize,
        mut f: impl FnMut(&mut Ui<'_>, usize, RectF),
    ) -> RectF {
        let avail = self.available_rect();
        let total_h = spec.total_height(count);
        let rect = self.allocate(Size::new(avail.w, total_h));
        let cell_layout = StackLayout::column(self.theme().metrics.space_2);
        for index in 0..count {
            let cell = spec.cell_rect(rect, index);
            self.push_id(index, |ui| {
                ui.with_rect(cell, cell_layout, |ui| f(ui, index, cell));
            });
        }
        rect
    }

    /// Creates a clipped scrollable viewport persisting its [`ScrollState`] under `id`.
    pub fn scroll_area(&mut self, id: Id, size: Size, f: impl FnOnce(&mut Ui<'_>)) -> ScrollState {
        self.scroll_area_with(id, size, ScrollOptions::default(), f)
    }

    /// Creates a configurable clipped scrollable viewport with kinetic scrolling, interactive
    /// overlay scrollbars, Shift+wheel horizontal scrolling, and optional keyboard navigation.
    pub fn scroll_area_with(
        &mut self,
        id: Id,
        size: Size,
        options: ScrollOptions,
        f: impl FnOnce(&mut Ui<'_>),
    ) -> ScrollState {
        let rect = self.allocate(size);
        let mut scroll = *self.state.get_or_insert_with(id, ScrollState::default);
        scroll.viewport_size = Size::new(rect.w, rect.h);
        if scroll.content_size.w > 0.0 || scroll.content_size.h > 0.0 {
            scroll.clamp();
        }

        let bar_interaction = self.update_scroll_controls(id, rect, &mut scroll, options);

        let explicit_content_w = options.content_width.filter(|&w| w.is_finite() && w >= 0.0);
        let content_w = explicit_content_w.unwrap_or(if options.horizontal {
            10_000_000.0
        } else {
            rect.w
        });
        let content_h = if options.vertical {
            10_000_000.0
        } else {
            rect.h
        };
        let content_rect = RectF::new(
            rect.x - scroll.offset.x,
            rect.y - scroll.offset.y,
            content_w,
            content_h,
        );
        let hit_clip = bar_interaction.content_hit_clip(rect);
        self.paint.push(crate::paint::PaintCmd::PushClip { rect });
        let layout = StackLayout::column(options.gap.unwrap_or(self.theme().metrics.space_2))
            .padding(options.padding);
        let content_size =
            self.with_clip_rect(hit_clip, |ui| ui.run_sub_layout(content_rect, layout, f));

        let measured = Size::new(
            (content_size.w + options.padding.horizontal()).max(explicit_content_w.unwrap_or(0.0)),
            content_size.h + options.padding.vertical(),
        );
        scroll.content_size = measured;
        let before_clamp = scroll.offset;
        scroll.clamp();
        if (scroll.offset.x - before_clamp.x).abs() > 0.5
            || (scroll.offset.y - before_clamp.y).abs() > 0.5
        {
            self.request_repaint();
        }

        if options.show_scrollbars {
            self.paint_scrollbars(rect, &scroll, options, bar_interaction);
        }
        self.paint.push(crate::paint::PaintCmd::PopClip);

        *self.state.get_or_insert_with(id, ScrollState::default) = scroll;
        scroll
    }

    /// Reads the persisted [`ScrollState`] for scrollable container `id`, if initialized.
    pub fn scroll_state(&self, id: Id) -> Option<ScrollState> {
        self.state.get::<ScrollState>(id).copied()
    }

    /// Programmatically sets the scroll offset for container `id` and stops kinetic velocity.
    pub fn set_scroll_offset(&mut self, id: Id, offset: Vec2) {
        let clamped = Vec2::new(offset.x.max(0.0), offset.y.max(0.0));
        let scroll = self.state.get_or_insert_with(id, ScrollState::default);
        scroll.offset = clamped;
        if scroll.content_size.w > 0.0 || scroll.content_size.h > 0.0 {
            scroll.clamp();
        }
        let phys_id = scroll_physics_id(id);
        if let Some(phys) = self.state.get_mut::<ScrollPhysics>(phys_id) {
            phys.stop();
        }
        self.request_repaint();
    }

    /// Creates a draggable split pane persisting its [`SplitState`] under `id`.
    pub fn split_pane(
        &mut self,
        id: Id,
        direction: Direction,
        default_ratio: f32,
        first: impl FnOnce(&mut Ui<'_>),
        second: impl FnOnce(&mut Ui<'_>),
    ) {
        let bounds = self.available_rect();
        let rect = self.allocate(Size::new(bounds.w, bounds.h));
        let mut split = *self.state.get_or_insert_with(id, || SplitState {
            ratio: default_ratio,
            direction,
            ..SplitState::default()
        });
        split.direction = direction;
        let handle_thickness = self.theme().metrics.space_1;
        let (r1, handle, r2) = split.split_rects(rect, handle_thickness);
        let handle_resp = self.interact(id.with_str("handle"), handle, false);
        if handle_resp.hovered || handle_resp.dragged {
            self.set_pointer(match direction {
                Direction::Horizontal => PointerShape::ResizeHorizontal,
                Direction::Vertical => PointerShape::ResizeVertical,
            });
        }
        if handle_resp.dragged {
            let delta = handle_resp.drag_delta;
            match direction {
                Direction::Horizontal if rect.w > handle_thickness => {
                    split.ratio =
                        (split.ratio + delta.x / (rect.w - handle_thickness)).clamp(0.05, 0.95);
                }
                Direction::Vertical if rect.h > handle_thickness => {
                    split.ratio =
                        (split.ratio + delta.y / (rect.h - handle_thickness)).clamp(0.05, 0.95);
                }
                _ => {}
            }
            *self.state.get_or_insert_with(id, SplitState::default) = split;
        }
        let col = StackLayout::column(self.theme().metrics.space_2);
        self.push_id(("split_pane", id, 0u8), |ui| {
            ui.run_sub_layout(r1, col, first);
        });
        let line_color = self.colors().line;
        self.painter().fill_rect(handle, line_color);
        self.push_id(("split_pane", id, 1u8), |ui| {
            ui.run_sub_layout(r2, col, second);
        });
    }

    /// Renders only the visible subset of a potentially huge list (`item_count` rows),
    /// with kinetic scrolling and an interactive overlay scrollbar.
    pub fn virtual_list(
        &mut self,
        id: Id,
        item_count: usize,
        item_height: f32,
        viewport_height: f32,
        mut draw_row: impl FnMut(&mut Ui<'_>, usize, RectF),
    ) -> VirtualListRange {
        let row_h = if item_height.is_finite() && item_height > 0.0 {
            item_height
        } else {
            0.0
        };
        let avail = self.available_rect();
        let rect = self.allocate(Size::new(avail.w, viewport_height));
        let mut scroll = *self.state.get_or_insert_with(id, ScrollState::default);
        scroll.viewport_size = Size::new(rect.w, rect.h);
        scroll.content_size = Size::new(rect.w, item_count as f32 * row_h);
        scroll.clamp();

        let options = ScrollOptions::vertical();
        let bar_interaction = self.update_scroll_controls(id, rect, &mut scroll, options);
        scroll.clamp();

        let range = VirtualListRange::compute(item_count, row_h, scroll.offset.y, rect.h, 1);
        let hit_clip = bar_interaction.content_hit_clip(rect);

        self.paint.push(crate::paint::PaintCmd::PushClip { rect });
        let row_layout = StackLayout::column(0.0);
        self.with_clip_rect(hit_clip, |ui| {
            for idx in range.first_index..range.end_index {
                let y = rect.y + idx as f32 * row_h - scroll.offset.y;
                let row_rect = RectF::new(rect.x, y, rect.w, row_h);
                ui.push_id(idx, |ui| {
                    ui.with_rect(row_rect, row_layout, |ui| draw_row(ui, idx, row_rect));
                });
            }
        });
        if options.show_scrollbars {
            self.paint_scrollbars(rect, &scroll, options, bar_interaction);
        }
        self.paint.push(crate::paint::PaintCmd::PopClip);

        *self.state.get_or_insert_with(id, ScrollState::default) = scroll;
        range
    }

    /// Evaluates pointer hover, click, drag, and keyboard activation for a widget region.
    pub fn interact(&mut self, id: Id, rect: RectF, focusable: bool) -> Response {
        let mut resp = Response::new(id, rect);
        if !self.style.enabled || self.modal_blocks_background() {
            return resp;
        }
        if focusable {
            self.state.register_focusable(id);
        }

        let hovered = self.pointer_in_rect(rect);
        resp.hovered = hovered;

        if hovered && self.input.pointer.primary_pressed() {
            self.state.active_pointer = Some(id);
            if focusable {
                self.state.request_focus(id, false);
            }
        }

        let is_active = self.state.active_pointer == Some(id);
        resp.pressed = is_active && self.input.pointer.primary_down;

        if is_active && self.input.pointer.primary_down {
            let delta = self.input.pointer.delta();
            if delta.x != 0.0 || delta.y != 0.0 {
                resp.dragged = true;
                resp.drag_delta = delta;
            }
        }

        if hovered && is_active && self.input.pointer.primary_released() {
            resp.clicked = true;
            if self.input.pointer.clicks >= 2 {
                resp.double_clicked = true;
            }
        }

        if hovered && self.input.pointer.secondary_released() {
            resp.secondary_clicked = true;
        }

        resp.focused = self.state.is_focused(id);
        resp.keyboard_focused = self.state.is_keyboard_focused(id);

        if resp.focused
            && focusable
            && (self.input.key_pressed(KEY_ENTER) || self.input.key_pressed(KEY_SPACE))
        {
            resp.clicked = true;
        }

        let mut interacted =
            resp.clicked || resp.double_clicked || resp.secondary_clicked || resp.dragged;
        if hovered && self.input.pointer.primary_pressed() {
            interacted = true;
        }
        if hovered && self.input.pointer.just_pressed == Some(PointerButton::Secondary) && focusable
        {
            self.state.request_focus(id, false);
            interacted = true;
        }
        if interacted {
            self.request_repaint();
        }

        resp
    }

    /// Records a widget's visible label and bounds for inspection and testing.
    pub fn record_widget(
        &mut self,
        id: Id,
        kind: &'static str,
        label: impl Into<String>,
        rect: RectF,
    ) {
        self.widgets.push(WidgetRecord {
            id,
            kind,
            label: label.into(),
            rect,
            enabled: self.style.enabled,
            focused: !self.modal_blocks_background() && self.state.is_focused(id),
        });
    }

    /// Moves focus directly to `id` (non-keyboard focus).
    pub fn request_focus(&mut self, id: Id) {
        self.state.request_focus(id, false);
    }

    /// Moves focus to `id` and enables the keyboard focus ring.
    pub fn request_keyboard_focus(&mut self, id: Id) {
        self.state.request_focus(id, true);
    }

    /// Clears input focus from all widgets.
    pub fn clear_focus(&mut self) {
        self.state.clear_focus();
    }

    /// Returns the identifier of the currently focused widget, if any.
    pub fn focused_id(&self) -> Option<Id> {
        self.state.focused()
    }

    /// Returns true if `id` currently holds input focus.
    pub fn is_focused(&self, id: Id) -> bool {
        self.state.is_focused(id)
    }

    /// Returns true if `id` currently holds keyboard focus (driving the 2 px focus ring).
    pub fn is_keyboard_focused(&self, id: Id) -> bool {
        self.state.is_keyboard_focused(id)
    }

    /// Returns true if key `code` was pressed this frame.
    pub fn key_pressed(&self, code: u16) -> bool {
        self.input.key_pressed(code)
    }

    /// Returns true if key `code` was pressed or repeated this frame.
    pub fn key_pressed_or_repeat(&self, code: u16) -> bool {
        self.input.key_pressed_or_repeat(code)
    }

    /// Handles standard Up/Down/Home/End/PageUp/PageDown list selection when `id` is focused.
    ///
    /// Returns true and schedules a repaint if `*selected` changed.
    pub fn navigate_list(
        &mut self,
        id: Id,
        selected: &mut usize,
        count: usize,
        page_size: usize,
    ) -> bool {
        if count == 0 || self.modal_blocks_background() || !self.state.is_focused(id) {
            return false;
        }
        let max_idx = count - 1;
        let step = page_size.max(1);
        let prev = (*selected).min(max_idx);
        let mut next = prev;
        if self.input.key_pressed_or_repeat(KEY_UP) {
            next = next.saturating_sub(1);
        } else if self.input.key_pressed_or_repeat(KEY_DOWN) {
            next = (next + 1).min(max_idx);
        } else if self.input.key_pressed_or_repeat(KEY_PAGEUP) {
            next = next.saturating_sub(step);
        } else if self.input.key_pressed_or_repeat(KEY_PAGEDOWN) {
            next = (next + step).min(max_idx);
        } else if self.input.key_pressed(KEY_HOME) {
            next = 0;
        } else if self.input.key_pressed(KEY_END) {
            next = max_idx;
        }
        if next != prev || *selected != next {
            *selected = next;
            self.request_repaint();
            true
        } else {
            false
        }
    }

    /// Draws the active theme's 2-pixel keyboard focus ring around `rect`.
    pub fn draw_focus_ring(&mut self, rect: RectF, radius: f32) {
        let metrics = *self.metrics();
        let color = self.colors().focus_ring;
        self.painter()
            .focus_ring(rect, radius, metrics.focus_width, metrics.focus_gap, color);
    }

    /// Marks Tab / Shift+Tab as captured for this frame so focus does not cycle away.
    pub fn capture_tab(&mut self) {
        self.tab_captured = true;
    }

    /// Captures Tab / Shift+Tab for this frame if `id` currently holds focus, returning true if focused.
    pub fn wants_tab(&mut self, id: Id) -> bool {
        if self.state.is_focused(id) {
            self.tab_captured = true;
            true
        } else {
            false
        }
    }

    /// Captures Tab / Shift+Tab while `id` is focused and returns true if a Tab press occurred this frame.
    pub fn consume_tab(&mut self, id: Id) -> bool {
        if !self.wants_tab(id) {
            return false;
        }
        if self.input.key_pressed_or_repeat(KEY_TAB)
            && !self.input.modifiers.ctrl
            && !self.input.modifiers.alt
            && !self.input.modifiers.meta
        {
            self.request_repaint();
            true
        } else {
            false
        }
    }

    /// Returns true when a widget has captured Tab for this frame.
    pub fn tab_captured(&self) -> bool {
        self.tab_captured
    }

    /// Registers a keyboard shortcut such as `"Ctrl+S"` and returns true when pressed this frame.
    pub fn shortcut(&mut self, spec: &str) -> bool {
        if !self.registered_shortcuts.iter().any(|s| s == spec) {
            self.registered_shortcuts.push(spec.to_string());
        }
        let triggered = self.input.shortcut_pressed(spec);
        if triggered {
            self.request_repaint();
        }
        triggered
    }

    /// Requests a pointer cursor shape for this frame.
    pub fn set_pointer(&mut self, shape: PointerShape) {
        self.pointer_shape = shape;
    }

    /// Returns a [`Painter`] targeting the current container's bounds.
    pub fn painter(&mut self) -> Painter<'_> {
        let clip = self.current_cursor().bounds();
        Painter::new(self.paint, clip)
    }

    /// Measures single-line text in logical pixels using the loaded [`FontSet`].
    pub fn measure_text(&self, text: &str, style: TextStyle) -> Size {
        if text.is_empty() {
            return Size::new(0.0, style.size * 1.35);
        }
        let layout = layout_text(self.fonts, text, style, &LayoutOptions::default());
        let w = layout.width();
        let h = layout.height() as f32;
        // Fallback estimate when no font files are loaded in a minimal headless test.
        let est_w = if w > 0.0 {
            w
        } else {
            text.chars().count() as f32 * style.size * 0.56
        };
        let est_h = if h > 0.0 { h } else { style.size * 1.35 };
        Size::new(est_w, est_h)
    }

    /// Allocates a custom drawing area of `size`, runs `draw`, and returns its [`Response`].
    pub fn canvas(
        &mut self,
        size: Size,
        draw: impl FnOnce(&mut Painter<'_>, RectF, Response),
    ) -> Response {
        let rect = self.allocate(size);
        let id = self.make_id(("canvas", self.widgets.len()));
        let resp = self.interact(id, rect, false);
        self.record_widget(id, "canvas", "", rect);
        let mut painter = Painter::new(self.paint, rect);
        painter.with_clip(rect, |p| draw(p, rect, resp));
        resp
    }

    /// Requests an immediate repaint on the next turn of the event loop.
    pub fn request_repaint(&mut self) {
        self.request_repaint_after(Duration::ZERO);
    }

    /// Requests a repaint after `delay` (for clocks, cursors, and short animations).
    pub fn request_repaint_after(&mut self, delay: Duration) {
        self.repaint_after = Some(match self.repaint_after {
            Some(prev) => prev.min(delay),
            None => delay,
        });
    }

    /// Queues a window title update.
    pub fn set_title(&mut self, title: impl Into<String>) {
        self.commands.push(WindowCommand::SetTitle(title.into()));
    }

    /// Queues copying `text` to the system clipboard.
    pub fn set_clipboard(&mut self, text: impl Into<String>) {
        self.commands.push(WindowCommand::SetClipboard(text.into()));
    }

    /// Requests the current system clipboard text (delivered via `UiEvent::Clipboard`).
    pub fn request_clipboard(&mut self) {
        self.commands.push(WindowCommand::RequestClipboard);
    }

    /// Requests opening a secondary application window identified by `key`.
    ///
    /// Opening a key that is already open is idempotent. Secondary windows are drawn through
    /// [`crate::App::update_window`] with [`Ui::window_key`] equal to `key`.
    pub fn open_window(&mut self, key: Id, options: WindowOptions) {
        self.commands.push(WindowCommand::OpenWindow {
            key,
            options: Box::new(options),
        });
    }

    /// Requests closing the window currently being drawn.
    pub fn close_window(&mut self) {
        self.commands.push(WindowCommand::Close);
    }

    /// Requests closing a specific window identified by `key`.
    pub fn close_window_by_key(&mut self, key: Id) {
        self.commands.push(WindowCommand::CloseWindow(key));
    }

    /// Draws an immediate-mode floating popup anchored at `spec.anchor` with `content`.
    ///
    /// The popup is recorded as an [`OverlayLayer`] so the runtime can display it in a real
    /// compositor popup window or composite it above the parent window in headless tests.
    pub fn popup<R>(&mut self, spec: PopupSpec, content: impl FnOnce(&mut Ui<'_>) -> R) -> R {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let shadow = self.theme().shadows.popup;
        let rect = place_popup_rect(spec.anchor, spec.size, self.window_size, metrics.space_1);

        let mut overlay_paint = PaintList::new();
        let mut overlay_widgets = Vec::new();
        core::mem::swap(self.paint, &mut overlay_paint);
        core::mem::swap(self.widgets, &mut overlay_widgets);

        {
            let mut p = Painter::new(self.paint, rect);
            p.shadow(rect, metrics.radius_window, shadow);
            p.fill_round_rect(rect, metrics.radius_window, colors.surface2);
            p.stroke_round_rect(
                rect,
                metrics.radius_window,
                metrics.line,
                colors.line_strong,
            );
        }

        let inner = rect.inset(metrics.space_2);
        let layout = StackLayout::column(metrics.space_1);
        let popup_id = spec.id;
        self.overlay_depth += 1;
        let out = self.push_id(popup_id, |ui| {
            ui.with_overlay_clip_rect(rect, |ui| {
                ui.layout_stack.push(LayoutCursor::new(inner, layout));
                let result = content(ui);
                ui.layout_stack.pop();
                result
            })
        });
        self.overlay_depth -= 1;

        core::mem::swap(self.paint, &mut overlay_paint);
        core::mem::swap(self.widgets, &mut overlay_widgets);

        self.overlays.push(OverlayLayer {
            kind: OverlayKind::Popup(spec),
            rect,
            paint: overlay_paint,
            widgets: overlay_widgets,
        });
        out
    }

    /// Draws an immediate-mode modal or modeless dialog centered over the parent window with `content`.
    ///
    /// When `spec.modal` is true, background pointer input is blocked and Tab focus cycling is
    /// restricted to controls inside the dialog.
    pub fn dialog<R>(&mut self, spec: DialogSpec, content: impl FnOnce(&mut Ui<'_>) -> R) -> R {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let shadow = self.theme().shadows.dialog;
        let title_style = self.fonts().strong;
        let w = spec.size.w.max(120.0);
        let h = spec.size.h.max(80.0);
        let x = ((self.window_size.w - w) * 0.5).max(0.0);
        let y = ((self.window_size.h - h) * 0.5).max(0.0);
        let rect = RectF::new(x, y, w, h);

        if spec.modal {
            if !self.state.prev_modal_active() {
                self.state.clear_focus();
            }
            self.state.clear_tab_order();
        }

        let mut overlay_paint = PaintList::new();
        let mut overlay_widgets = Vec::new();
        core::mem::swap(self.paint, &mut overlay_paint);
        core::mem::swap(self.widgets, &mut overlay_widgets);

        let header_h = if spec.title.is_empty() {
            0.0
        } else {
            metrics.title_height
        };
        {
            let mut p = Painter::new(self.paint, rect);
            p.shadow(rect, metrics.radius_window, shadow);
            p.fill_round_rect(rect, metrics.radius_window, colors.surface);
            p.stroke_round_rect(
                rect,
                metrics.radius_window,
                metrics.line,
                colors.line_strong,
            );
            if header_h > 0.0 {
                p.text(
                    Point::new(
                        rect.x + metrics.space_4,
                        rect.y + (header_h - title_style.size * 1.35) * 0.5,
                    ),
                    &spec.title,
                    title_style,
                );
                p.hline(rect.x, rect.y + header_h, rect.w, colors.line);
            }
        }

        let body = RectF::new(
            rect.x + metrics.space_4,
            rect.y + header_h + metrics.space_3,
            (rect.w - metrics.space_4 * 2.0).max(0.0),
            (rect.h - header_h - metrics.space_3 - metrics.space_4).max(0.0),
        );
        let layout = StackLayout::column(metrics.space_2);
        let dialog_id = spec.id;
        self.overlay_depth += 1;
        let out = self.push_id(dialog_id, |ui| {
            ui.with_overlay_clip_rect(rect, |ui| {
                ui.layout_stack.push(LayoutCursor::new(body, layout));
                let result = content(ui);
                ui.layout_stack.pop();
                result
            })
        });
        self.overlay_depth -= 1;

        core::mem::swap(self.paint, &mut overlay_paint);
        core::mem::swap(self.widgets, &mut overlay_widgets);

        self.overlays.push(OverlayLayer {
            kind: OverlayKind::Dialog(spec),
            rect,
            paint: overlay_paint,
            widgets: overlay_widgets,
        });
        out
    }

    /// Returns true if popup `id` should be dismissed this frame (compositor dismissal, Escape key,
    /// or primary click outside the popup's previous-frame rectangle).
    pub fn popup_dismissed(&self, id: Id) -> bool {
        if self.input.popup_dismissed || self.input.key_pressed(KEY_ESC) {
            return true;
        }
        if self.input.pointer.primary_pressed()
            && let Some(prev_rect) = self.state.prev_overlay_rect(id)
            && let Some(pos) = self.input.pointer.pos
        {
            return !prev_rect.contains(pos.x, pos.y);
        }
        false
    }

    /// Requests opening a popup window descriptor without inline content.
    ///
    /// Prefer [`Ui::popup`] when rendering immediate-mode popup content.
    pub fn open_popup(&mut self, spec: PopupSpec) {
        self.commands.push(WindowCommand::OpenPopup(spec));
    }

    /// Requests opening a dialog window descriptor without inline content.
    ///
    /// Prefer [`Ui::dialog`] when rendering immediate-mode dialog content.
    pub fn open_dialog(&mut self, spec: DialogSpec) {
        self.commands.push(WindowCommand::OpenDialog(spec));
    }

    /// Queues a raw [`WindowCommand`].
    pub fn send_command(&mut self, cmd: WindowCommand) {
        self.commands.push(cmd);
    }

    fn update_scroll_controls(
        &mut self,
        id: Id,
        rect: RectF,
        scroll: &mut ScrollState,
        options: ScrollOptions,
    ) -> ScrollBarInteraction {
        let metrics = *self.metrics();
        let thickness = metrics.scrollbar_width;
        let min_thumb = metrics.scrollbar_min_thumb;
        let margin = 2.0;

        let show_v = options.show_scrollbars && options.vertical && scroll.can_scroll_y();
        let show_h = options.show_scrollbars && options.horizontal && scroll.can_scroll_x();
        let corner = if show_v && show_h {
            thickness + margin
        } else {
            0.0
        };

        let mut bar_info = ScrollBarInteraction {
            v_reserve: if show_v { thickness + margin } else { 0.0 },
            h_reserve: if show_h { thickness + margin } else { 0.0 },
            v_hot: false,
            h_hot: false,
        };

        let phys_id = scroll_physics_id(id);
        let mut phys = *self.state.get_or_insert_with(phys_id, ScrollPhysics::new);
        let reduce_motion = self.theme_ctx.reduce_motion;
        let mut manual_scroll = false;

        if show_v
            && let Some((track, thumb)) =
                scroll.vertical_scrollbar(rect, thickness, margin, min_thumb, corner)
        {
            let v_id = id.with_str("__fe_vscroll");
            let v_resp = self.interact(v_id, track, false);
            bar_info.v_hot = v_resp.hovered || v_resp.pressed || v_resp.dragged;
            let max_y = scroll.max_offset().y;
            if v_resp.dragged {
                let dy = ScrollState::offset_delta_from_thumb(
                    track.h,
                    thumb.h,
                    v_resp.drag_delta.y,
                    max_y,
                );
                scroll.scroll_by(Vec2::new(0.0, dy));
                phys.stop();
                manual_scroll = true;
                self.request_repaint();
            } else if v_resp.hovered
                && self.input.pointer.primary_pressed()
                && let Some(pos) = self.input.pointer.pos
                && !thumb.contains(pos.x, pos.y)
            {
                let page = (rect.h * 0.85).max(24.0);
                let dir = if pos.y < thumb.y { -1.0 } else { 1.0 };
                scroll.scroll_by(Vec2::new(0.0, dir * page));
                phys.stop();
                manual_scroll = true;
                self.request_repaint();
            }
        }

        if show_h
            && let Some((track, thumb)) =
                scroll.horizontal_scrollbar(rect, thickness, margin, min_thumb, corner)
        {
            let h_id = id.with_str("__fe_hscroll");
            let h_resp = self.interact(h_id, track, false);
            bar_info.h_hot = h_resp.hovered || h_resp.pressed || h_resp.dragged;
            let max_x = scroll.max_offset().x;
            if h_resp.dragged {
                let dx = ScrollState::offset_delta_from_thumb(
                    track.w,
                    thumb.w,
                    h_resp.drag_delta.x,
                    max_x,
                );
                scroll.scroll_by(Vec2::new(dx, 0.0));
                phys.stop();
                manual_scroll = true;
                self.request_repaint();
            } else if h_resp.hovered
                && self.input.pointer.primary_pressed()
                && let Some(pos) = self.input.pointer.pos
                && !thumb.contains(pos.x, pos.y)
            {
                let page = (rect.w * 0.85).max(24.0);
                let dir = if pos.x < thumb.x { -1.0 } else { 1.0 };
                scroll.scroll_by(Vec2::new(dir * page, 0.0));
                phys.stop();
                manual_scroll = true;
                self.request_repaint();
            }
        }

        let hovered = self.pointer_in_rect(rect);
        let delta = self.input.pointer.scroll_delta;
        if hovered && (delta.x != 0.0 || delta.y != 0.0) {
            let (dx, dy) = if options.horizontal
                && self.input.modifiers.shift
                && delta.x == 0.0
                && delta.y != 0.0
            {
                (-delta.y, 0.0)
            } else {
                (
                    if options.horizontal { -delta.x } else { 0.0 },
                    if options.vertical { -delta.y } else { 0.0 },
                )
            };
            let prev_offset = scroll.offset;
            scroll.scroll_by(Vec2::new(dx, dy));
            if options.kinetic {
                let impulse = Vec2::new(
                    if scroll.can_scroll_x() { dx } else { 0.0 },
                    if scroll.can_scroll_y() { dy } else { 0.0 },
                );
                phys.impulse(impulse, reduce_motion);
            } else {
                phys.stop();
            }
            if scroll.offset != prev_offset || phys.is_moving() {
                self.request_repaint();
            }
        }

        if options.keyboard_scroll && !self.modal_blocks_background() && self.state.is_focused(id) {
            let prev = scroll.offset;
            let page_y = (rect.h * 0.85).max(32.0);
            if options.vertical {
                if self.input.key_pressed_or_repeat(KEY_PAGEUP) {
                    scroll.scroll_by(Vec2::new(0.0, -page_y));
                } else if self.input.key_pressed_or_repeat(KEY_PAGEDOWN) {
                    scroll.scroll_by(Vec2::new(0.0, page_y));
                } else if self.input.key_pressed(KEY_HOME) {
                    scroll.offset.y = 0.0;
                    scroll.clamp();
                } else if self.input.key_pressed(KEY_END) {
                    scroll.offset.y = scroll.max_offset().y;
                    scroll.clamp();
                } else if self.input.key_pressed_or_repeat(KEY_UP) {
                    scroll.scroll_by(Vec2::new(0.0, -36.0));
                } else if self.input.key_pressed_or_repeat(KEY_DOWN) {
                    scroll.scroll_by(Vec2::new(0.0, 36.0));
                }
            }
            if options.horizontal {
                if self.input.key_pressed_or_repeat(KEY_LEFT) {
                    scroll.scroll_by(Vec2::new(-36.0, 0.0));
                } else if self.input.key_pressed_or_repeat(KEY_RIGHT) {
                    scroll.scroll_by(Vec2::new(36.0, 0.0));
                }
            }
            if scroll.offset != prev {
                phys.stop();
                manual_scroll = true;
                self.request_repaint();
            }
        }

        if options.kinetic && !manual_scroll {
            if reduce_motion {
                phys.stop();
            } else if phys.is_moving() {
                if self.input.dt > Duration::ZERO {
                    phys.step(scroll, self.input.dt.as_secs_f32(), false);
                }
                if phys.is_moving() {
                    self.request_repaint_after(Duration::from_millis(16));
                }
            }
        } else if !options.kinetic {
            phys.stop();
        }

        *self.state.get_or_insert_with(phys_id, ScrollPhysics::new) = phys;
        bar_info
    }

    fn paint_scrollbars(
        &mut self,
        rect: RectF,
        scroll: &ScrollState,
        options: ScrollOptions,
        bar_info: ScrollBarInteraction,
    ) {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let thickness = metrics.scrollbar_width;
        let min_thumb = metrics.scrollbar_min_thumb;
        let margin = 2.0;
        let show_v = options.vertical && scroll.can_scroll_y();
        let show_h = options.horizontal && scroll.can_scroll_x();
        let corner = if show_v && show_h {
            thickness + margin
        } else {
            0.0
        };
        let radius = thickness * 0.5;

        let mut p = Painter::new(self.paint, rect);
        if show_v
            && let Some((track, thumb)) =
                scroll.vertical_scrollbar(rect, thickness, margin, min_thumb, corner)
        {
            if colors.scrollbar_track.a > 0 {
                p.fill_round_rect(track, radius, colors.scrollbar_track);
            }
            let thumb_color = if bar_info.v_hot {
                colors.scrollbar_thumb_hover
            } else {
                colors.scrollbar_thumb
            };
            p.fill_round_rect(thumb, radius, thumb_color);
        }
        if show_h
            && let Some((track, thumb)) =
                scroll.horizontal_scrollbar(rect, thickness, margin, min_thumb, corner)
        {
            if colors.scrollbar_track.a > 0 {
                p.fill_round_rect(track, radius, colors.scrollbar_track);
            }
            let thumb_color = if bar_info.h_hot {
                colors.scrollbar_thumb_hover
            } else {
                colors.scrollbar_thumb
            };
            p.fill_round_rect(thumb, radius, thumb_color);
        }
    }

    fn modal_blocks_background(&self) -> bool {
        self.overlay_depth == 0 && self.state.prev_modal_active()
    }

    fn with_overlay_clip_rect<R>(&mut self, rect: RectF, f: impl FnOnce(&mut Ui<'_>) -> R) -> R {
        let win_rect = RectF::new(0.0, 0.0, self.window_size.w, self.window_size.h);
        let clamped = intersect_rectf(win_rect, rect);
        self.clip_stack.push(clamped);
        let out = f(self);
        self.clip_stack.pop();
        out
    }

    fn pointer_in_rect(&self, rect: RectF) -> bool {
        let Some(pos) = self.input.pointer.pos else {
            return false;
        };
        if self.overlay_depth == 0 {
            if self.state.prev_modal_active() {
                return false;
            }
            if self.state.point_in_prev_overlay(pos) {
                return false;
            }
        }
        let hit = intersect_rectf(rect, self.clip_rect());
        hit.w > 0.0 && hit.h > 0.0 && hit.contains(pos.x, pos.y)
    }

    fn current_cursor(&self) -> &LayoutCursor {
        self.layout_stack
            .last()
            .expect("Ui layout stack is never empty")
    }

    fn current_cursor_mut(&mut self) -> &mut LayoutCursor {
        self.layout_stack
            .last_mut()
            .expect("Ui layout stack is never empty")
    }

    fn run_sub_layout(
        &mut self,
        rect: RectF,
        layout: StackLayout,
        f: impl FnOnce(&mut Ui<'_>),
    ) -> Size {
        self.layout_stack.push(LayoutCursor::new(rect, layout));
        f(self);
        self.layout_stack
            .pop()
            .expect("pushed layout cursor exists")
            .content_size()
    }
}

fn intersect_rectf(a: RectF, b: RectF) -> RectF {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = a.right().min(b.right());
    let y1 = a.bottom().min(b.bottom());
    if x1 > x0 && y1 > y0 {
        RectF::new(x0, y0, x1 - x0, y1 - y0)
    } else {
        RectF::new(x0, y0, 0.0, 0.0)
    }
}

fn place_popup_rect(anchor: RectF, size: Size, window: Size, gap: f32) -> RectF {
    let w = size.w.max(1.0);
    let h = size.h.max(1.0);
    let mut x = anchor.x;
    if x + w > window.w {
        x = (window.w - w).max(0.0);
    }
    let below_y = anchor.bottom() + gap;
    let y = if below_y + h <= window.h {
        below_y
    } else if anchor.y - gap - h >= 0.0 {
        anchor.y - gap - h
    } else {
        (window.h - h).max(0.0)
    };
    RectF::new(x.max(0.0), y.max(0.0), w, h)
}

#[derive(Clone, Copy, Debug, Default)]
struct ScrollBarInteraction {
    v_reserve: f32,
    h_reserve: f32,
    v_hot: bool,
    h_hot: bool,
}

impl ScrollBarInteraction {
    fn content_hit_clip(self, rect: RectF) -> RectF {
        RectF::new(
            rect.x,
            rect.y,
            (rect.w - self.v_reserve).max(0.0),
            (rect.h - self.h_reserve).max(0.0),
        )
    }
}

fn scroll_physics_id(id: Id) -> Id {
    id.with_str("__fe_scroll_physics")
}
