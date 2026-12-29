//! Layout containers, cursors, flex sizing, panels, grids, scroll state, split panes, and virtual lists.

use alloc::vec::Vec;

use crate::geom::{
    CrossAlign, Direction, Edges, Length, MainAlign, RectF, Size, Vec2, ceil_f32, exp_neg_f32,
    floor_f32,
};

/// Edge where a docked panel attaches inside a window or container.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PanelSide {
    /// Left sidebar.
    Left,
    /// Right inspector or side panel.
    Right,
    /// Top toolbar or menu bar.
    Top,
    /// Bottom status bar.
    Bottom,
    /// Remaining center content area.
    Center,
}

/// Configuration for a linear row or column container.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StackLayout {
    /// Flow axis.
    pub direction: Direction,
    /// Spacing between consecutive children in logical pixels.
    pub gap: f32,
    /// Inner padding inside the container bounds.
    pub padding: Edges,
    /// Distribution along the primary axis.
    pub main_align: MainAlign,
    /// Alignment along the perpendicular axis.
    pub cross_align: CrossAlign,
}

impl StackLayout {
    /// Vertical column with `gap` spacing.
    pub const fn column(gap: f32) -> StackLayout {
        StackLayout {
            direction: Direction::Vertical,
            gap,
            padding: Edges::ZERO,
            main_align: MainAlign::Start,
            cross_align: CrossAlign::Start,
        }
    }

    /// Horizontal row with `gap` spacing.
    pub const fn row(gap: f32) -> StackLayout {
        StackLayout {
            direction: Direction::Horizontal,
            gap,
            padding: Edges::ZERO,
            main_align: MainAlign::Start,
            cross_align: CrossAlign::Center,
        }
    }

    /// Sets inner padding.
    pub const fn padding(mut self, padding: Edges) -> StackLayout {
        self.padding = padding;
        self
    }

    /// Sets cross-axis alignment.
    pub const fn cross_align(mut self, align: CrossAlign) -> StackLayout {
        self.cross_align = align;
        self
    }

    /// Sets main-axis alignment.
    pub const fn main_align(mut self, align: MainAlign) -> StackLayout {
        self.main_align = align;
        self
    }
}

/// Resolves main-axis sizes for a slice of [`Length`] items within `total` logical pixels.
///
/// Non-flexible items (`Auto`, `Fixed`, `Fraction`) are resolved first; any remaining space
/// after subtracting inter-item `gap`s is divided proportionally among `Fill(weight)` items.
pub fn flex_sizes(total: f32, gap: f32, specs: &[Length], intrinsics: &[f32]) -> Vec<f32> {
    let n = specs.len();
    if n == 0 {
        return Vec::new();
    }
    let gap = gap.max(0.0);
    let total_gaps = gap * (n.saturating_sub(1) as f32);
    let avail = (total.max(0.0) - total_gaps).max(0.0);

    let mut out = Vec::with_capacity(n);
    let mut fixed_used = 0.0_f32;
    let mut total_weight = 0.0_f32;

    for (idx, &spec) in specs.iter().enumerate() {
        match spec {
            Length::Auto => {
                let sz = intrinsics.get(idx).copied().unwrap_or(0.0).max(0.0);
                out.push(sz);
                fixed_used += sz;
            }
            Length::Fixed(px) => {
                let sz = if px.is_finite() { px.max(0.0) } else { 0.0 };
                out.push(sz);
                fixed_used += sz;
            }
            Length::Fraction(frac) => {
                let f = if frac.is_finite() {
                    frac.clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let sz = (avail * f).max(0.0);
                out.push(sz);
                fixed_used += sz;
            }
            Length::Fill(weight) => {
                let w = if weight.is_finite() {
                    weight.max(0.0)
                } else {
                    0.0
                };
                out.push(0.0);
                total_weight += w;
            }
        }
    }

    let remaining = (avail - fixed_used).max(0.0);
    if total_weight > 0.0 && remaining > 0.0 {
        for (idx, &spec) in specs.iter().enumerate() {
            if let Length::Fill(weight) = spec {
                let w = if weight.is_finite() {
                    weight.max(0.0)
                } else {
                    0.0
                };
                out[idx] = remaining * (w / total_weight);
            }
        }
    }
    out
}

/// Configuration for a fixed-column grid layout.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GridSpec {
    /// Number of columns (clamped to at least 1).
    pub columns: usize,
    /// Horizontal gap between columns in logical pixels.
    pub column_gap: f32,
    /// Vertical gap between rows in logical pixels.
    pub row_gap: f32,
    /// Height of each grid row in logical pixels.
    pub row_height: f32,
}

impl GridSpec {
    /// Computes the cell rectangle for `index` inside `bounds`.
    pub fn cell_rect(&self, bounds: RectF, index: usize) -> RectF {
        let cols = self.columns.max(1);
        let col = index % cols;
        let row = index / cols;
        let total_gaps = self.column_gap * (cols.saturating_sub(1) as f32);
        let cell_w = ((bounds.w - total_gaps) / cols as f32).max(0.0);
        let x = bounds.x + col as f32 * (cell_w + self.column_gap);
        let y = bounds.y + row as f32 * (self.row_height + self.row_gap);
        RectF::new(x, y, cell_w, self.row_height.max(0.0))
    }

    /// Computes total height needed for `item_count` grid items.
    pub fn total_height(&self, item_count: usize) -> f32 {
        if item_count == 0 {
            return 0.0;
        }
        let cols = self.columns.max(1);
        let rows = item_count.div_ceil(cols);
        rows as f32 * self.row_height.max(0.0) + (rows.saturating_sub(1) as f32) * self.row_gap
    }
}

/// Options controlling scroll axes, scrollbars, kinetic inertia, and keyboard scrolling.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollOptions {
    /// Allow vertical scrolling when content exceeds viewport height.
    pub vertical: bool,
    /// Allow horizontal scrolling when content exceeds viewport width.
    pub horizontal: bool,
    /// Render interactive overlay scrollbars when content overflows.
    pub show_scrollbars: bool,
    /// Enable kinetic inertia after wheel or trackpad gestures (disabled under `reduce_motion`).
    pub kinetic: bool,
    /// Allow PageUp, PageDown, Home, End, and Arrow keys to scroll when focused.
    pub keyboard_scroll: bool,
    /// Optional spacing between items inside the scroll container (`None` uses theme `space_2`).
    pub gap: Option<f32>,
    /// Inner padding inside the scrollable content container.
    pub padding: Edges,
    /// Optional explicit content layout width (`None` uses viewport width or unbounded when horizontal).
    pub content_width: Option<f32>,
}

impl Default for ScrollOptions {
    fn default() -> ScrollOptions {
        ScrollOptions {
            vertical: true,
            horizontal: false,
            show_scrollbars: true,
            kinetic: true,
            keyboard_scroll: true,
            gap: None,
            padding: Edges::ZERO,
            content_width: None,
        }
    }
}

impl ScrollOptions {
    /// Vertical scrolling with default scrollbars and kinetic inertia.
    pub const fn vertical() -> ScrollOptions {
        ScrollOptions {
            vertical: true,
            horizontal: false,
            show_scrollbars: true,
            kinetic: true,
            keyboard_scroll: true,
            gap: None,
            padding: Edges::ZERO,
            content_width: None,
        }
    }

    /// Both vertical and horizontal scrolling enabled.
    pub const fn both() -> ScrollOptions {
        ScrollOptions {
            vertical: true,
            horizontal: true,
            show_scrollbars: true,
            kinetic: true,
            keyboard_scroll: true,
            gap: None,
            padding: Edges::ZERO,
            content_width: None,
        }
    }

    /// Horizontal scrolling only.
    pub const fn horizontal_only() -> ScrollOptions {
        ScrollOptions {
            vertical: false,
            horizontal: true,
            show_scrollbars: true,
            kinetic: true,
            keyboard_scroll: true,
            gap: None,
            padding: Edges::ZERO,
            content_width: None,
        }
    }

    /// Enables or disables overlay scrollbars.
    pub const fn show_scrollbars(mut self, show: bool) -> ScrollOptions {
        self.show_scrollbars = show;
        self
    }

    /// Enables or disables kinetic scrolling inertia.
    pub const fn kinetic(mut self, enabled: bool) -> ScrollOptions {
        self.kinetic = enabled;
        self
    }

    /// Enables or disables keyboard scroll navigation when focused.
    pub const fn keyboard_scroll(mut self, enabled: bool) -> ScrollOptions {
        self.keyboard_scroll = enabled;
        self
    }

    /// Overrides the vertical spacing between children.
    pub const fn gap(mut self, gap: f32) -> ScrollOptions {
        self.gap = Some(gap);
        self
    }

    /// Sets inner padding for the scrolled content.
    pub const fn padding(mut self, padding: Edges) -> ScrollOptions {
        self.padding = padding;
        self
    }

    /// Sets an explicit layout width for the scrolled content.
    pub const fn content_width(mut self, width: f32) -> ScrollOptions {
        self.content_width = Some(width);
        self
    }
}

/// Persisted scroll offset and content bounds for a scrollable area.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ScrollState {
    /// Current scroll offset in logical pixels (non-negative).
    pub offset: Vec2,
    /// Total size of the scrolled content.
    pub content_size: Size,
    /// Visible viewport size.
    pub viewport_size: Size,
}

impl ScrollState {
    /// Maximum reachable scroll offset along both axes.
    pub fn max_offset(&self) -> Vec2 {
        Vec2::new(
            (self.content_size.w - self.viewport_size.w).max(0.0),
            (self.content_size.h - self.viewport_size.h).max(0.0),
        )
    }

    /// Returns true if content overflows horizontally.
    pub fn can_scroll_x(&self) -> bool {
        self.max_offset().x > 0.5
    }

    /// Returns true if content overflows vertically.
    pub fn can_scroll_y(&self) -> bool {
        self.max_offset().y > 0.5
    }

    /// Normalized scroll progress in `0.0..=1.0` along each axis.
    pub fn fraction(&self) -> Vec2 {
        let max = self.max_offset();
        Vec2::new(
            if max.x > 0.0 {
                (self.offset.x / max.x).clamp(0.0, 1.0)
            } else {
                0.0
            },
            if max.y > 0.0 {
                (self.offset.y / max.y).clamp(0.0, 1.0)
            } else {
                0.0
            },
        )
    }

    /// Clamps `offset` into `0..=max_offset()`.
    pub fn clamp(&mut self) {
        self.offset = self.offset.clamp(Vec2::ZERO, self.max_offset());
    }

    /// Applies a logical scroll delta and clamps the result.
    pub fn scroll_by(&mut self, delta: Vec2) {
        self.offset = self.offset + delta;
        self.clamp();
    }

    /// Adjusts `offset` minimally so `target` (in content coordinates) is visible.
    pub fn scroll_to_rect(&mut self, target: RectF) {
        if target.x < self.offset.x {
            self.offset.x = target.x;
        } else if target.right() > self.offset.x + self.viewport_size.w {
            self.offset.x = target.right() - self.viewport_size.w;
        }
        if target.y < self.offset.y {
            self.offset.y = target.y;
        } else if target.bottom() > self.offset.y + self.viewport_size.h {
            self.offset.y = target.bottom() - self.viewport_size.h;
        }
        self.clamp();
    }

    /// Computes `(track_rect, thumb_rect)` for a vertical overlay scrollbar inside `viewport`.
    ///
    /// Returns `None` when content fits vertically or the viewport is too small.
    pub fn vertical_scrollbar(
        &self,
        viewport: RectF,
        thickness: f32,
        margin: f32,
        min_thumb: f32,
        reserve_corner: f32,
    ) -> Option<(RectF, RectF)> {
        let max_y = self.max_offset().y;
        if max_y <= 0.5 || viewport.w <= thickness + margin || viewport.h <= margin * 2.0 + 4.0 {
            return None;
        }
        let track_h = (viewport.h - margin * 2.0 - reserve_corner.max(0.0)).max(0.0);
        if track_h <= 4.0 {
            return None;
        }
        let track_x = viewport.right() - margin - thickness;
        let track_y = viewport.y + margin;
        let track = RectF::new(track_x, track_y, thickness, track_h);

        let ratio = (self.viewport_size.h / self.content_size.h.max(1.0)).clamp(0.0, 1.0);
        let thumb_h = (track_h * ratio).max(min_thumb.min(track_h)).min(track_h);
        let travel = (track_h - thumb_h).max(0.0);
        let frac = (self.offset.y / max_y).clamp(0.0, 1.0);
        let thumb = RectF::new(track_x, track_y + travel * frac, thickness, thumb_h);
        Some((track, thumb))
    }

    /// Computes `(track_rect, thumb_rect)` for a horizontal overlay scrollbar inside `viewport`.
    ///
    /// Returns `None` when content fits horizontally or the viewport is too small.
    pub fn horizontal_scrollbar(
        &self,
        viewport: RectF,
        thickness: f32,
        margin: f32,
        min_thumb: f32,
        reserve_corner: f32,
    ) -> Option<(RectF, RectF)> {
        let max_x = self.max_offset().x;
        if max_x <= 0.5 || viewport.h <= thickness + margin || viewport.w <= margin * 2.0 + 4.0 {
            return None;
        }
        let track_w = (viewport.w - margin * 2.0 - reserve_corner.max(0.0)).max(0.0);
        if track_w <= 4.0 {
            return None;
        }
        let track_x = viewport.x + margin;
        let track_y = viewport.bottom() - margin - thickness;
        let track = RectF::new(track_x, track_y, track_w, thickness);

        let ratio = (self.viewport_size.w / self.content_size.w.max(1.0)).clamp(0.0, 1.0);
        let thumb_w = (track_w * ratio).max(min_thumb.min(track_w)).min(track_w);
        let travel = (track_w - thumb_w).max(0.0);
        let frac = (self.offset.x / max_x).clamp(0.0, 1.0);
        let thumb = RectF::new(track_x + travel * frac, track_y, thumb_w, thickness);
        Some((track, thumb))
    }

    /// Converts a scrollbar thumb drag displacement in logical pixels into a content offset delta.
    pub fn offset_delta_from_thumb(
        track_len: f32,
        thumb_len: f32,
        drag_px: f32,
        max_offset: f32,
    ) -> f32 {
        let travel = track_len - thumb_len;
        if !(travel > 0.5 && max_offset > 0.0) {
            return 0.0;
        }
        drag_px * (max_offset / travel)
    }
}

/// Exponential-decay kinetic scrolling velocity state persisted separately from [`ScrollState`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollPhysics {
    /// Residual velocity in logical pixels per second.
    pub velocity: Vec2,
    /// Exponential damping rate in `1/s` (higher stops faster).
    pub friction: f32,
    /// Minimum speed in logical pixels per second below which motion settles to zero.
    pub stop_speed: f32,
}

impl Default for ScrollPhysics {
    fn default() -> ScrollPhysics {
        ScrollPhysics::new()
    }
}

impl ScrollPhysics {
    /// Default damping rate (`7.5 / s`, settling within roughly 350 to 500 ms).
    pub const DEFAULT_FRICTION: f32 = 7.5;
    /// Default stop threshold in logical pixels per second.
    pub const DEFAULT_STOP_SPEED: f32 = 12.0;
    /// Maximum kinetic speed in logical pixels per second.
    pub const MAX_SPEED: f32 = 2400.0;

    /// Creates stationary kinetic scroll physics with standard damping constants.
    pub const fn new() -> ScrollPhysics {
        ScrollPhysics {
            velocity: Vec2::ZERO,
            friction: Self::DEFAULT_FRICTION,
            stop_speed: Self::DEFAULT_STOP_SPEED,
        }
    }

    /// Adds a velocity impulse proportional to a scroll `delta` (in logical pixels).
    ///
    /// Clears velocity immediately when `reduce_motion` is true.
    pub fn impulse(&mut self, delta: Vec2, reduce_motion: bool) {
        if reduce_motion {
            self.velocity = Vec2::ZERO;
            return;
        }
        if !delta.x.is_finite() || !delta.y.is_finite() {
            return;
        }
        let boost = delta.scale(4.5);
        // If reversing direction on an axis, replace rather than fight old momentum.
        let vx = if boost.x != 0.0 && self.velocity.x * boost.x < 0.0 {
            boost.x
        } else {
            self.velocity.x + boost.x
        };
        let vy = if boost.y != 0.0 && self.velocity.y * boost.y < 0.0 {
            boost.y
        } else {
            self.velocity.y + boost.y
        };
        self.velocity = Vec2::new(
            vx.clamp(-Self::MAX_SPEED, Self::MAX_SPEED),
            vy.clamp(-Self::MAX_SPEED, Self::MAX_SPEED),
        );
    }

    /// Stops kinetic motion immediately.
    pub fn stop(&mut self) {
        self.velocity = Vec2::ZERO;
    }

    /// Returns true while kinetic inertia is still active.
    pub fn is_moving(&self) -> bool {
        let stop = if self.stop_speed > 0.0 {
            self.stop_speed
        } else {
            Self::DEFAULT_STOP_SPEED
        };
        self.velocity.x.abs() >= stop || self.velocity.y.abs() >= stop
    }

    /// Integrates velocity over `dt_secs` using analytical exponential decay, updating `scroll`.
    ///
    /// Returns true if the offset changed or motion remains active.
    pub fn step(&mut self, scroll: &mut ScrollState, dt_secs: f32, reduce_motion: bool) -> bool {
        if reduce_motion {
            self.velocity = Vec2::ZERO;
            return false;
        }
        if !(dt_secs > 0.0 && dt_secs.is_finite()) {
            return self.is_moving();
        }
        let friction = if self.friction > 0.0 && self.friction.is_finite() {
            self.friction
        } else {
            Self::DEFAULT_FRICTION
        };
        let stop = if self.stop_speed > 0.0 && self.stop_speed.is_finite() {
            self.stop_speed
        } else {
            Self::DEFAULT_STOP_SPEED
        };
        if self.velocity.x.abs() < stop && self.velocity.y.abs() < stop {
            self.velocity = Vec2::ZERO;
            return false;
        }

        let dt = dt_secs.min(0.1);
        let decay = exp_neg_f32(friction * dt);
        let factor = (1.0 - decay) / friction;
        let disp = self.velocity.scale(factor);

        let before = scroll.offset;
        scroll.scroll_by(disp);
        self.velocity = self.velocity.scale(decay);

        let max = scroll.max_offset();
        if (scroll.offset.x <= 0.0 && self.velocity.x < 0.0)
            || (scroll.offset.x >= max.x && self.velocity.x > 0.0)
            || self.velocity.x.abs() < stop
        {
            self.velocity.x = 0.0;
        }
        if (scroll.offset.y <= 0.0 && self.velocity.y < 0.0)
            || (scroll.offset.y >= max.y && self.velocity.y > 0.0)
            || self.velocity.y.abs() < stop
        {
            self.velocity.y = 0.0;
        }

        scroll.offset != before || self.is_moving()
    }
}

/// Persisted divider position for a draggable split pane.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SplitState {
    /// Fraction of space assigned to the first pane in `0.0..=1.0`.
    pub ratio: f32,
    /// Minimum size of the first pane in logical pixels.
    pub min_first: f32,
    /// Minimum size of the second pane in logical pixels.
    pub min_second: f32,
    /// Split axis (`Horizontal` means left/right panes, `Vertical` means top/bottom).
    pub direction: Direction,
}

impl Default for SplitState {
    fn default() -> SplitState {
        SplitState {
            ratio: 0.3,
            min_first: 80.0,
            min_second: 80.0,
            direction: Direction::Horizontal,
        }
    }
}

impl SplitState {
    /// Partitions `bounds` into `(first_pane, handle, second_pane)`.
    pub fn split_rects(&self, bounds: RectF, handle_thickness: f32) -> (RectF, RectF, RectF) {
        let handle = handle_thickness.max(1.0);
        match self.direction {
            Direction::Horizontal => {
                let avail = (bounds.w - handle).max(0.0);
                let max_first = (avail - self.min_second).max(0.0);
                let first_w = (avail * self.ratio.clamp(0.0, 1.0))
                    .max(self.min_first.min(max_first))
                    .min(max_first);
                let first = RectF::new(bounds.x, bounds.y, first_w, bounds.h);
                let divider = RectF::new(bounds.x + first_w, bounds.y, handle, bounds.h);
                let second = RectF::new(
                    bounds.x + first_w + handle,
                    bounds.y,
                    (avail - first_w).max(0.0),
                    bounds.h,
                );
                (first, divider, second)
            }
            Direction::Vertical => {
                let avail = (bounds.h - handle).max(0.0);
                let max_first = (avail - self.min_second).max(0.0);
                let first_h = (avail * self.ratio.clamp(0.0, 1.0))
                    .max(self.min_first.min(max_first))
                    .min(max_first);
                let first = RectF::new(bounds.x, bounds.y, bounds.w, first_h);
                let divider = RectF::new(bounds.x, bounds.y + first_h, bounds.w, handle);
                let second = RectF::new(
                    bounds.x,
                    bounds.y + first_h + handle,
                    bounds.w,
                    (avail - first_h).max(0.0),
                );
                (first, divider, second)
            }
        }
    }
}

/// Visible index window for virtualized lists and tables with large row counts.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VirtualListRange {
    /// First visible row index (inclusive).
    pub first_index: usize,
    /// Last visible row index (exclusive).
    pub end_index: usize,
    /// Total height of all rows in logical pixels.
    pub total_height: f32,
    /// Logical Y coordinate of `first_index` relative to the content origin.
    pub first_offset_y: f32,
}

impl VirtualListRange {
    /// Computes the visible row range in constant time for any row count.
    pub fn compute(
        item_count: usize,
        item_height: f32,
        scroll_y: f32,
        viewport_height: f32,
        overscan: usize,
    ) -> VirtualListRange {
        if item_count == 0 || !(item_height > 0.0 && item_height.is_finite()) {
            return VirtualListRange::default();
        }
        let total_height = item_count as f32 * item_height;
        let y0 = scroll_y.max(0.0);
        let y1 = y0 + viewport_height.max(0.0);
        let raw_first = (floor_f32(y0 / item_height) as isize).max(0) as usize;
        let raw_end = (ceil_f32(y1 / item_height) as isize).max(0) as usize;
        let first_index = raw_first.saturating_sub(overscan).min(item_count);
        let end_index = raw_end.saturating_add(overscan).min(item_count);
        VirtualListRange {
            first_index,
            end_index,
            total_height,
            first_offset_y: first_index as f32 * item_height,
        }
    }
}

/// Immediate-mode linear layout cursor used inside containers and [`crate::Ui`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LayoutCursor {
    bounds: RectF,
    direction: Direction,
    gap: f32,
    effective_gap: f32,
    main_align: MainAlign,
    cross_align: CrossAlign,
    auto_cross: bool,
    known_cross_extent: Option<f32>,
    cursor_x: f32,
    cursor_y: f32,
    max_x: f32,
    max_y: f32,
    items_main_sum: f32,
    min_child_cross: f32,
    max_child_cross: f32,
    item_count: usize,
    panel_count: usize,
    expected_columns: usize,
    seen_columns: usize,
}

impl LayoutCursor {
    /// Starts laying out children inside `bounds` according to `layout`.
    pub fn new(bounds: RectF, layout: StackLayout) -> LayoutCursor {
        let inner = layout.padding.inset_rect(bounds);
        let gap = layout.gap.max(0.0);
        LayoutCursor {
            bounds: inner,
            direction: layout.direction,
            gap,
            effective_gap: gap,
            main_align: layout.main_align,
            cross_align: layout.cross_align,
            auto_cross: false,
            known_cross_extent: None,
            cursor_x: inner.x,
            cursor_y: inner.y,
            max_x: inner.x,
            max_y: inner.y,
            items_main_sum: 0.0,
            min_child_cross: f32::INFINITY,
            max_child_cross: 0.0,
            item_count: 0,
            panel_count: 0,
            expected_columns: 0,
            seen_columns: 0,
        }
    }

    /// Starts an auto-sized container cursor whose cross axis grows to fit children naturally.
    pub(crate) fn new_auto_cross(bounds: RectF, layout: StackLayout) -> LayoutCursor {
        let mut cursor = LayoutCursor::new(bounds, layout);
        cursor.auto_cross = true;
        cursor
    }

    /// Applies a known main-axis total item size and item count so [`MainAlign`] can position items.
    ///
    /// Call before allocating any items from this cursor.
    pub fn with_main_hint(mut self, items_main_sum: f32, item_count: usize) -> LayoutCursor {
        if self.item_count > 0 || item_count == 0 || self.main_align == MainAlign::Start {
            return self;
        }
        let avail_main = match self.direction {
            Direction::Horizontal => self.bounds.w,
            Direction::Vertical => self.bounds.h,
        };
        let min_gaps = self.gap * (item_count.saturating_sub(1) as f32);
        let spare = (avail_main - items_main_sum.max(0.0) - min_gaps).max(0.0);
        let (lead, extra_gap) = match self.main_align {
            MainAlign::Start => (0.0, 0.0),
            MainAlign::Center => (spare * 0.5, 0.0),
            MainAlign::End => (spare, 0.0),
            MainAlign::SpaceBetween => {
                if item_count > 1 {
                    (0.0, spare / (item_count - 1) as f32)
                } else {
                    (0.0, 0.0)
                }
            }
            MainAlign::SpaceAround => {
                let unit = spare / item_count as f32;
                (unit * 0.5, unit)
            }
        };
        self.effective_gap = self.gap + extra_gap;
        match self.direction {
            Direction::Horizontal => self.cursor_x = self.bounds.x + lead,
            Direction::Vertical => self.cursor_y = self.bounds.y + lead,
        }
        self
    }

    /// Supplies a known cross-axis extent for an `auto_cross` cursor so shorter items can align
    /// without ever clamping taller items.
    pub(crate) fn with_cross_hint(mut self, cross_extent: f32) -> LayoutCursor {
        if cross_extent > 0.0 && cross_extent.is_finite() {
            self.known_cross_extent = Some(cross_extent);
        }
        self
    }

    /// Returns the total inner bounds of this cursor.
    pub fn bounds(&self) -> RectF {
        self.bounds
    }

    /// Returns the primary flow direction of this cursor.
    pub fn direction(&self) -> Direction {
        self.direction
    }

    /// Returns the base spacing between consecutive children in logical pixels.
    pub fn gap(&self) -> f32 {
        self.gap
    }

    /// Returns the configured main-axis alignment.
    pub fn main_align(&self) -> MainAlign {
        self.main_align
    }

    /// Returns the configured cross-axis alignment.
    pub fn cross_align(&self) -> CrossAlign {
        self.cross_align
    }

    pub(crate) fn item_count(&self) -> usize {
        self.item_count
    }

    pub(crate) fn panel_count(&self) -> usize {
        self.panel_count
    }

    pub(crate) fn items_main_sum(&self) -> f32 {
        self.items_main_sum
    }

    pub(crate) fn min_child_cross(&self) -> f32 {
        if self.item_count == 0 {
            0.0
        } else {
            self.min_child_cross
        }
    }

    pub(crate) fn max_child_cross(&self) -> f32 {
        self.max_child_cross
    }

    pub(crate) fn set_expected_columns(&mut self, count: usize) {
        self.expected_columns = count;
    }

    pub(crate) fn next_column_share(&mut self) -> (usize, usize) {
        let idx = self.seen_columns;
        self.seen_columns += 1;
        (idx, self.expected_columns)
    }

    pub(crate) fn seen_columns(&self) -> usize {
        self.seen_columns
    }

    /// Returns the remaining unallocated rectangle along the primary axis.
    pub fn available(&self) -> RectF {
        match self.direction {
            Direction::Vertical => {
                let gap = if self.item_count > 0 {
                    self.effective_gap
                } else {
                    0.0
                };
                let y = (self.cursor_y + gap).min(self.bounds.bottom());
                RectF::new(
                    self.bounds.x,
                    y,
                    self.bounds.w,
                    (self.bounds.bottom() - y).max(0.0),
                )
            }
            Direction::Horizontal => {
                let gap = if self.item_count > 0 {
                    self.effective_gap
                } else {
                    0.0
                };
                let x = (self.cursor_x + gap).min(self.bounds.right());
                RectF::new(
                    x,
                    self.bounds.y,
                    (self.bounds.right() - x).max(0.0),
                    self.bounds.h,
                )
            }
        }
    }

    /// Allocates a child rectangle of `size` and advances the cursor.
    pub fn allocate(&mut self, size: Size) -> RectF {
        let w = size.w.max(0.0);
        let h = size.h.max(0.0);
        let gap = if self.item_count > 0 {
            self.effective_gap
        } else {
            0.0
        };
        let rect = match self.direction {
            Direction::Vertical => {
                let y = self.cursor_y + gap;
                let (x, final_w) = match self.cross_align {
                    CrossAlign::Start => (self.bounds.x, w.min(self.bounds.w)),
                    CrossAlign::Center => {
                        let cw = w.min(self.bounds.w);
                        (self.bounds.x + (self.bounds.w - cw) * 0.5, cw)
                    }
                    CrossAlign::End => {
                        let cw = w.min(self.bounds.w);
                        (self.bounds.right() - cw, cw)
                    }
                    CrossAlign::Stretch => (self.bounds.x, self.bounds.w),
                };
                self.cursor_y = y + h;
                self.items_main_sum += h;
                self.min_child_cross = self.min_child_cross.min(final_w);
                self.max_child_cross = self.max_child_cross.max(final_w);
                RectF::new(x, y, final_w, h)
            }
            Direction::Horizontal => {
                let x = self.cursor_x + gap;
                let (y, final_h) = if self.auto_cross {
                    match self.known_cross_extent {
                        Some(row_h) => match self.cross_align {
                            CrossAlign::Start => (self.bounds.y, h),
                            CrossAlign::Center => {
                                let dy = ((row_h - h) * 0.5).max(0.0);
                                (self.bounds.y + dy, h)
                            }
                            CrossAlign::End => {
                                let dy = (row_h - h).max(0.0);
                                (self.bounds.y + dy, h)
                            }
                            CrossAlign::Stretch => (self.bounds.y, h.max(row_h)),
                        },
                        None => (self.bounds.y, h),
                    }
                } else {
                    match self.cross_align {
                        CrossAlign::Start => (self.bounds.y, h.min(self.bounds.h)),
                        CrossAlign::Center => {
                            let ch = h.min(self.bounds.h);
                            (self.bounds.y + (self.bounds.h - ch) * 0.5, ch)
                        }
                        CrossAlign::End => {
                            let ch = h.min(self.bounds.h);
                            (self.bounds.bottom() - ch, ch)
                        }
                        CrossAlign::Stretch => (self.bounds.y, self.bounds.h),
                    }
                };
                self.cursor_x = x + w;
                self.items_main_sum += w;
                self.min_child_cross = self.min_child_cross.min(final_h);
                self.max_child_cross = self.max_child_cross.max(final_h);
                RectF::new(x, y, w, final_h)
            }
        };
        self.max_x = self.max_x.max(rect.right());
        self.max_y = self.max_y.max(rect.bottom());
        self.item_count += 1;
        rect
    }

    /// Allocates a child using [`Length`] rules on width and height.
    pub fn allocate_sized(&mut self, width: Length, height: Length, intrinsic: Size) -> RectF {
        let avail = self.available();
        let w = width.resolve(avail.w, intrinsic.w);
        let h = height.resolve(avail.h, intrinsic.h);
        self.allocate(Size::new(w, h))
    }

    /// Inserts extra spacing along the primary axis.
    pub fn add_space(&mut self, amount: f32) {
        let px = if amount.is_finite() {
            amount.max(0.0)
        } else {
            0.0
        };
        match self.direction {
            Direction::Vertical => self.cursor_y += px,
            Direction::Horizontal => self.cursor_x += px,
        }
        self.items_main_sum += px;
    }

    /// Splits a docked panel off the remaining available rectangle and shrinks this cursor.
    pub fn take_panel(&mut self, side: PanelSide, extent: f32) -> RectF {
        let (panel, rest) = match side {
            PanelSide::Left => self.bounds.split_left(extent),
            PanelSide::Right => self.bounds.split_right(extent),
            PanelSide::Top => self.bounds.split_top(extent),
            PanelSide::Bottom => self.bounds.split_bottom(extent),
            PanelSide::Center => (
                self.bounds,
                RectF::new(self.bounds.x, self.bounds.y, 0.0, 0.0),
            ),
        };
        self.bounds = rest;
        self.cursor_x = rest.x;
        self.cursor_y = rest.y;
        self.item_count = 0;
        self.panel_count += 1;
        panel
    }

    /// Returns the bounding size consumed by all allocated items so far.
    pub fn content_size(&self) -> Size {
        Size::new(
            (self.max_x - self.bounds.x).max(0.0),
            (self.max_y - self.bounds.y).max(0.0),
        )
    }
}
