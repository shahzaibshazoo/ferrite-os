//! Theme context, per-scope styling, persistent widget state, and the immediate mode [`Ui`].

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::any::Any;
use core::hash::Hash;
use core::time::Duration;

use fe_abi::input::{KEY_ENTER, KEY_SPACE, KEY_TAB};
use fe_display::{Appearance, PointerShape};
use fe_font::{FontSet, LayoutOptions, TextStyle, layout_text};
use fe_gfx::{Color, Point, RectF};
use fe_theme::{Colors, Fonts, Metrics, Shadows, Theme, scaled};
use fe_util::config::Config;

use crate::app::WindowCommand;
use crate::event::{InputState, PointerButton, Response};
use crate::geom::{Direction, Edges, Length, Size, Vec2};
use crate::id::Id;
use crate::layout::{
    GridSpec, LayoutCursor, PanelSide, ScrollState, SplitState, StackLayout, VirtualListRange,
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
}

/// Persistent cross-frame widget state, focus tracking, and interaction memory.
#[derive(Default)]
pub struct StateStore {
    entries: BTreeMap<Id, Box<dyn Any>>,
    focused: Option<Id>,
    keyboard_focus: bool,
    active_pointer: Option<Id>,
    tab_order: Vec<Id>,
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
    registered_shortcuts: Vec<String>,
    tab_captured: bool,
}

impl<'a> Ui<'a> {
    /// Creates a frame `Ui` targeting a logical window of `window_size`.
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
            window_size,
            theme_ctx,
            style,
            input,
            state,
            paint,
            fonts,
            layout_stack: vec![LayoutCursor::new(root_rect, root_layout)],
            clip_stack: vec![root_rect],
            id_stack: vec![Id::new("root")],
            widgets,
            repaint_after: None,
            pointer_shape: PointerShape::Arrow,
            commands: Vec::new(),
            registered_shortcuts: Vec::new(),
            tab_captured: false,
        }
    }

    /// Finalizes frame-level keyboard navigation (Tab / Shift+Tab) and returns pending commands.
    pub fn finish(mut self) -> (Option<Duration>, PointerShape, Vec<WindowCommand>) {
        if !self.tab_captured
            && self.input.key_pressed(KEY_TAB)
            && !self.input.modifiers.ctrl
            && !self.input.modifiers.alt
            && !self.input.modifiers.meta
        {
            self.state.cycle_focus(self.input.modifiers.shift);
            self.request_repaint();
        }
        if self.input.pointer.primary_released() {
            self.state.active_pointer = None;
        }
        (self.repaint_after, self.pointer_shape, self.commands)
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
        let expected_cols = self
            .state
            .get::<RowLayoutMemory>(row_id)
            .map_or(0, |m| m.column_count);

        let mut cursor = LayoutCursor::new_auto_cross(avail, layout);
        cursor.set_expected_columns(expected_cols);
        self.layout_stack.push(cursor);
        f(self);
        let finished = self
            .layout_stack
            .pop()
            .expect("pushed layout cursor exists");
        let content = finished.content_size();
        let seen_cols = finished.seen_columns();

        if seen_cols != expected_cols {
            *self
                .state
                .get_or_insert_with(row_id, RowLayoutMemory::default) = RowLayoutMemory {
                column_count: seen_cols,
            };
            if seen_cols > 1 {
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
        match parent_dir {
            Direction::Vertical => {
                let content = self.run_sub_layout(avail, layout, f);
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
                let col_box = RectF::new(avail.x, avail.y, col_avail_w, avail.h);
                let content = self.run_sub_layout(col_box, layout, f);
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
        let panel_rect = self.current_cursor_mut().take_panel(side, extent);
        let layout = StackLayout::column(self.theme().metrics.space_2)
            .padding(Edges::all(self.theme().metrics.space_2));
        self.run_sub_layout(panel_rect, layout, f);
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
        let rect = self.allocate(size);
        let hovered = self.pointer_in_rect(rect);
        let delta = self.input.pointer.scroll_delta;

        let mut scroll = *self.state.get_or_insert_with(id, ScrollState::default);
        scroll.viewport_size = Size::new(rect.w, rect.h);
        let prev_offset = scroll.offset;
        if hovered && (delta.x != 0.0 || delta.y != 0.0) {
            scroll.scroll_by(Vec2::new(-delta.x, -delta.y));
            if scroll.offset != prev_offset {
                self.request_repaint();
            }
        }

        let content_rect = RectF::new(
            rect.x - scroll.offset.x,
            rect.y - scroll.offset.y,
            rect.w,
            10_000_000.0,
        );
        self.paint.push(crate::paint::PaintCmd::PushClip { rect });
        let layout = StackLayout::column(self.theme().metrics.space_2);
        let content_size =
            self.with_clip_rect(rect, |ui| ui.run_sub_layout(content_rect, layout, f));
        self.paint.push(crate::paint::PaintCmd::PopClip);

        scroll.content_size = content_size;
        scroll.clamp();
        *self.state.get_or_insert_with(id, ScrollState::default) = scroll;
        scroll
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
        self.run_sub_layout(r1, col, first);
        let line_color = self.colors().line;
        self.painter().fill_rect(handle, line_color);
        self.run_sub_layout(r2, col, second);
    }

    /// Renders only the visible subset of a potentially huge list (`item_count` rows).
    pub fn virtual_list(
        &mut self,
        id: Id,
        item_count: usize,
        item_height: f32,
        viewport_height: f32,
        mut draw_row: impl FnMut(&mut Ui<'_>, usize, RectF),
    ) -> VirtualListRange {
        let avail = self.available_rect();
        let rect = self.allocate(Size::new(avail.w, viewport_height));
        let hovered = self.pointer_in_rect(rect);
        let mut scroll = *self.state.get_or_insert_with(id, ScrollState::default);
        scroll.viewport_size = Size::new(rect.w, rect.h);
        scroll.content_size = Size::new(rect.w, item_count as f32 * item_height.max(1.0));
        let prev_offset = scroll.offset;
        if hovered && self.input.pointer.scroll_delta.y != 0.0 {
            scroll.scroll_by(Vec2::new(0.0, -self.input.pointer.scroll_delta.y));
            if scroll.offset != prev_offset {
                self.request_repaint();
            }
        }
        scroll.clamp();
        let range = VirtualListRange::compute(item_count, item_height, scroll.offset.y, rect.h, 1);

        self.paint.push(crate::paint::PaintCmd::PushClip { rect });
        let row_layout = StackLayout::column(0.0);
        self.with_clip_rect(rect, |ui| {
            for idx in range.first_index..range.end_index {
                let y = rect.y + idx as f32 * item_height - scroll.offset.y;
                let row_rect = RectF::new(rect.x, y, rect.w, item_height);
                ui.push_id(idx, |ui| {
                    ui.with_rect(row_rect, row_layout, |ui| draw_row(ui, idx, row_rect));
                });
            }
        });
        self.paint.push(crate::paint::PaintCmd::PopClip);

        *self.state.get_or_insert_with(id, ScrollState::default) = scroll;
        range
    }

    /// Evaluates pointer hover, click, drag, and keyboard activation for a widget region.
    pub fn interact(&mut self, id: Id, rect: RectF, focusable: bool) -> Response {
        let mut resp = Response::new(id, rect);
        if !self.style.enabled {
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
            focused: self.state.is_focused(id),
        });
    }

    /// Moves focus directly to `id` (non-keyboard focus).
    pub fn request_focus(&mut self, id: Id) {
        self.state.request_focus(id, false);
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

    /// Requests closing the active window.
    pub fn close_window(&mut self) {
        self.commands.push(WindowCommand::Close);
    }

    /// Requests opening a popup window anchored at `spec.anchor`.
    pub fn open_popup(&mut self, spec: PopupSpec) {
        self.commands.push(WindowCommand::OpenPopup(spec));
    }

    /// Requests opening a dialog window or modal overlay.
    pub fn open_dialog(&mut self, spec: DialogSpec) {
        self.commands.push(WindowCommand::OpenDialog(spec));
    }

    /// Queues a raw [`WindowCommand`].
    pub fn send_command(&mut self, cmd: WindowCommand) {
        self.commands.push(cmd);
    }

    fn pointer_in_rect(&self, rect: RectF) -> bool {
        let hit = intersect_rectf(rect, self.clip_rect());
        hit.w > 0.0
            && hit.h > 0.0
            && self
                .input
                .pointer
                .pos
                .is_some_and(|p| hit.contains(p.x, p.y))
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
