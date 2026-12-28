//! Layout containers, cursors, panels, grids, scroll state, split panes, and virtual lists.

use crate::geom::{
    CrossAlign, Direction, Edges, Length, MainAlign, RectF, Size, Vec2, ceil_f32, floor_f32,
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
    cross_align: CrossAlign,
    auto_cross: bool,
    cursor_x: f32,
    cursor_y: f32,
    max_x: f32,
    max_y: f32,
    item_count: usize,
    expected_columns: usize,
    seen_columns: usize,
}

impl LayoutCursor {
    /// Starts laying out children inside `bounds` according to `layout`.
    pub fn new(bounds: RectF, layout: StackLayout) -> LayoutCursor {
        let inner = layout.padding.inset_rect(bounds);
        LayoutCursor {
            bounds: inner,
            direction: layout.direction,
            gap: layout.gap.max(0.0),
            cross_align: layout.cross_align,
            auto_cross: false,
            cursor_x: inner.x,
            cursor_y: inner.y,
            max_x: inner.x,
            max_y: inner.y,
            item_count: 0,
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

    /// Returns the total inner bounds of this cursor.
    pub fn bounds(&self) -> RectF {
        self.bounds
    }

    /// Returns the primary flow direction of this cursor.
    pub fn direction(&self) -> Direction {
        self.direction
    }

    /// Returns the spacing between consecutive children in logical pixels.
    pub fn gap(&self) -> f32 {
        self.gap
    }

    pub(crate) fn item_count(&self) -> usize {
        self.item_count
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
                let gap = if self.item_count > 0 { self.gap } else { 0.0 };
                let y = (self.cursor_y + gap).min(self.bounds.bottom());
                RectF::new(
                    self.bounds.x,
                    y,
                    self.bounds.w,
                    (self.bounds.bottom() - y).max(0.0),
                )
            }
            Direction::Horizontal => {
                let gap = if self.item_count > 0 { self.gap } else { 0.0 };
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
        let gap = if self.item_count > 0 { self.gap } else { 0.0 };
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
                RectF::new(x, y, final_w, h)
            }
            Direction::Horizontal => {
                let x = self.cursor_x + gap;
                let (y, final_h) = if self.auto_cross {
                    (self.bounds.y, h)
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
        let px = amount.max(0.0);
        match self.direction {
            Direction::Vertical => self.cursor_y += px,
            Direction::Horizontal => self.cursor_x += px,
        }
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
