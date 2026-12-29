//! List rows, sidebar navigation items, and sortable resizable table headers.

use fe_display::PointerShape;
use fe_font::{Align, Ellipsis, LayoutOptions, Wrap};
use fe_gfx::{Color, Point, RectF};

use crate::context::Ui;
use crate::event::Response;
use crate::geom::Size;
use crate::id::Id;

use super::{SortOrder, TableColumn, draw_focus_ring};

const MIN_COLUMN_WIDTH: f32 = 48.0;

impl Ui<'_> {
    /// Draws a list row with optional icon and selection highlight.
    pub fn list_item(&mut self, label: &str, icon: Option<&str>, selected: bool) -> Response {
        self.list_item_with_trailing(label, icon, None, selected)
    }

    pub(crate) fn list_item_with_trailing(
        &mut self,
        label: &str,
        icon: Option<&str>,
        trailing: Option<&str>,
        selected: bool,
    ) -> Response {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let enabled = self.is_enabled();
        let width = self.available_size().w.max(120.0);
        let rect = self.allocate(Size::new(width, metrics.row_height));
        let id = self.make_id(("list_item", label));
        let resp = self.interact(id, rect, true);
        self.record_widget(id, "list_item", label, rect);

        if resp.hovered && enabled {
            self.set_pointer(PointerShape::Hand);
        }

        let bg = if !enabled {
            if selected {
                colors.selection_inactive
            } else {
                Color::TRANSPARENT
            }
        } else if selected {
            colors.selection
        } else if resp.pressed {
            colors.pressed
        } else if resp.hovered {
            colors.hover
        } else {
            Color::TRANSPARENT
        };
        let fg = if enabled { colors.text } else { colors.text3 };
        let icon_fg = if !enabled {
            colors.text3
        } else if selected {
            colors.accent_text
        } else {
            colors.text2
        };
        let style = if selected && enabled {
            self.fonts().strong.color(fg.premultiplied())
        } else {
            self.fonts().body.color(fg.premultiplied())
        };
        let trailing_style = self
            .fonts()
            .caption
            .color(if enabled { colors.text2 } else { colors.text3 }.premultiplied());
        let trailing_measured = trailing.map(|t| (t, self.measure_text(t, trailing_style)));

        {
            let mut p = self.painter();
            if bg != Color::TRANSPARENT {
                p.fill_round_rect(rect, metrics.radius_control, bg);
            }
            let mut tx = rect.x + metrics.space_2;
            if let Some(icon_name) = icon {
                let ir = RectF::new(
                    tx,
                    rect.y + (rect.h - metrics.icon_small) * 0.5,
                    metrics.icon_small,
                    metrics.icon_small,
                );
                p.icon(icon_name, ir, icon_fg);
                tx = ir.right() + metrics.space_2;
            }
            let right_limit = if let Some((_, tm)) = trailing_measured {
                (rect.right() - tm.w - metrics.space_2 * 2.0).max(tx)
            } else {
                rect.right() - metrics.space_2
            };
            let max_w = (right_limit - tx).max(0.0);
            let opts = LayoutOptions {
                max_width: Some(max_w),
                ellipsis: Ellipsis::End,
                align: Align::Left,
                wrap: Wrap::None,
                ..LayoutOptions::default()
            };
            p.text_layout(
                Point::new(tx, rect.y + (rect.h - style.size * 1.35) * 0.5),
                label,
                style,
                &opts,
            );
            if let Some((t, tm)) = trailing_measured {
                p.text(
                    Point::new(
                        (rect.right() - tm.w - metrics.space_2).max(rect.x),
                        rect.y + (rect.h - tm.h) * 0.5,
                    ),
                    t,
                    trailing_style,
                );
            }
        }
        if resp.keyboard_focused {
            draw_focus_ring(self, rect, metrics.radius_control);
        }
        resp
    }

    /// Draws a sidebar navigation item with icon, active pill highlight, and left accent bar.
    pub fn sidebar_item(&mut self, label: &str, icon: &str, active: bool) -> Response {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let enabled = self.is_enabled();
        let width = self.available_size().w.max(120.0);
        let rect = self.allocate(Size::new(width, metrics.row_height));
        let id = self.make_id(("sidebar_item", label));
        let resp = self.interact(id, rect, true);
        self.record_widget(id, "sidebar_item", label, rect);

        if resp.hovered && enabled {
            self.set_pointer(PointerShape::Hand);
        }

        let bg = if !enabled {
            Color::TRANSPARENT
        } else if active {
            colors.accent_soft
        } else if resp.pressed {
            colors.pressed
        } else if resp.hovered {
            colors.hover
        } else {
            Color::TRANSPARENT
        };
        let fg = if !enabled {
            colors.text3
        } else if active {
            colors.text
        } else {
            colors.text2
        };
        let icon_fg = if !enabled {
            colors.text3
        } else if active {
            colors.accent_text
        } else {
            colors.text2
        };
        let style = if active && enabled {
            self.fonts().strong.color(fg.premultiplied())
        } else {
            self.fonts().body.color(fg.premultiplied())
        };

        {
            let mut p = self.painter();
            if bg != Color::TRANSPARENT {
                p.fill_round_rect(rect, metrics.radius_control, bg);
            }
            if active {
                let rail = RectF::new(rect.x + 2.0, rect.y + 6.0, 3.0, (rect.h - 12.0).max(8.0));
                p.fill_round_rect(
                    rail,
                    1.5,
                    if enabled { colors.accent } else { colors.text3 },
                );
            }
            let ir = RectF::new(
                rect.x + metrics.space_3,
                rect.y + (rect.h - metrics.icon_small) * 0.5,
                metrics.icon_small,
                metrics.icon_small,
            );
            p.icon(icon, ir, icon_fg);
            let tx = ir.right() + metrics.space_2;
            let max_w = (rect.right() - tx - metrics.space_2).max(0.0);
            let opts = LayoutOptions {
                max_width: Some(max_w),
                ellipsis: Ellipsis::End,
                align: Align::Left,
                wrap: Wrap::None,
                ..LayoutOptions::default()
            };
            p.text_layout(
                Point::new(tx, rect.y + (rect.h - style.size * 1.35) * 0.5),
                label,
                style,
                &opts,
            );
        }
        if resp.keyboard_focused {
            draw_focus_ring(self, rect, metrics.radius_control);
        }
        resp
    }

    /// Draws a sortable table header row with sort direction indicators and returns the clicked column index.
    pub fn table_header(
        &mut self,
        columns: &[TableColumn<'_>],
        sort_col: Option<usize>,
        order: SortOrder,
    ) -> Option<usize> {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let enabled = self.is_enabled();
        let total_w: f32 = columns.iter().map(|c| c.width.max(MIN_COLUMN_WIDTH)).sum();
        let rect = self.allocate(Size::new(
            total_w.max(self.available_size().w),
            metrics.row_height,
        ));
        {
            let mut p = self.painter();
            p.fill_rect(rect, colors.surface2);
            p.hline(rect.x, rect.bottom() - 1.0, rect.w, colors.line);
        }

        let mut x = rect.x;
        let mut clicked = None;
        for (i, col) in columns.iter().enumerate() {
            let col_w = col.width.max(MIN_COLUMN_WIDTH);
            let cell = RectF::new(x, rect.y, col_w, rect.h);
            let id = self.make_id(("table_col", col.title, i));
            let resp = self.interact(id, cell, col.sortable);
            self.record_widget(id, "table_column", col.title, cell);

            if col.sortable && resp.hovered && enabled {
                self.set_pointer(PointerShape::Hand);
            }
            if col.sortable && resp.clicked && enabled {
                clicked = Some(i);
            }

            let is_sorted = sort_col == Some(i);
            let fg = if !enabled {
                colors.text3
            } else if is_sorted {
                colors.accent_text
            } else {
                colors.text
            };
            let style = self.fonts().strong.color(fg.premultiplied());
            let indicator_space = if is_sorted { 18.0 } else { 0.0 };
            let max_title_w = (cell.w - metrics.space_3 - indicator_space).max(0.0);
            let opts = LayoutOptions {
                max_width: Some(max_title_w),
                ellipsis: Ellipsis::End,
                align: Align::Left,
                wrap: Wrap::None,
                ..LayoutOptions::default()
            };

            {
                let mut p = self.painter();
                if col.sortable && enabled {
                    if resp.pressed {
                        p.fill_rect(cell, colors.pressed);
                    } else if resp.hovered {
                        p.fill_rect(cell, colors.hover);
                    }
                }
                p.text_layout(
                    Point::new(
                        cell.x + metrics.space_2,
                        cell.y + (cell.h - style.size * 1.35) * 0.5,
                    ),
                    col.title,
                    style,
                    &opts,
                );
                if is_sorted {
                    let icon_name = match order {
                        SortOrder::Ascending => "chevron-up",
                        SortOrder::Descending => "chevron-down",
                    };
                    p.icon(
                        icon_name,
                        RectF::new(
                            cell.right() - 18.0,
                            cell.y + (cell.h - 12.0) * 0.5,
                            12.0,
                            12.0,
                        ),
                        fg,
                    );
                }
                if i + 1 < columns.len() {
                    p.vline(
                        cell.right() - 1.0,
                        cell.y + 6.0,
                        (cell.h - 12.0).max(4.0),
                        colors.line,
                    );
                }
            }
            if resp.keyboard_focused {
                draw_focus_ring(self, cell.inset(1.0), metrics.radius_small);
            }
            x += col_w;
        }
        clicked
    }

    /// Draws a sortable and interactively resizable table header, mutating column widths in place.
    ///
    /// Returns `(clicked_sort_column, resized_any_column)`.
    pub fn table_header_resizable(
        &mut self,
        id: Id,
        columns: &mut [TableColumn<'_>],
        sort_col: Option<usize>,
        order: SortOrder,
    ) -> (Option<usize>, bool) {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let enabled = self.is_enabled();
        let total_w: f32 = columns.iter().map(|c| c.width.max(MIN_COLUMN_WIDTH)).sum();
        let rect = self.allocate(Size::new(
            total_w.max(self.available_size().w),
            metrics.row_height,
        ));
        {
            let mut p = self.painter();
            p.fill_rect(rect, colors.surface2);
            p.hline(rect.x, rect.bottom() - 1.0, rect.w, colors.line);
        }

        let mut x = rect.x;
        let mut clicked = None;
        let mut resized = false;
        let handle_w = 8.0_f32;
        let count = columns.len();
        let mut prev_resizable = false;

        for (i, col) in columns.iter_mut().enumerate() {
            let col_w = col.width.max(MIN_COLUMN_WIDTH);
            let mut cell = RectF::new(x, rect.y, col_w, rect.h);
            let handle_rect = RectF::new(cell.right() - handle_w * 0.5, cell.y, handle_w, cell.h);
            let handle_id = id.with_str("resize").with_index(i);

            let handle_resp = if col.resizable && enabled {
                let hr = self.interact(handle_id, handle_rect, false);
                if hr.hovered || hr.dragged {
                    self.set_pointer(PointerShape::ResizeHorizontal);
                }
                if hr.dragged && !self.input().pointer.primary_pressed() {
                    let raw_w = match self.input().pointer.pos {
                        Some(pos) => pos.x - cell.x,
                        None => col.width + hr.drag_delta.x,
                    };
                    let next_w = raw_w.clamp(MIN_COLUMN_WIDTH, 800.0);
                    if (next_w - col.width).abs() > 0.01 {
                        col.width = next_w;
                        resized = true;
                        self.request_repaint();
                    }
                }
                Some(hr)
            } else {
                None
            };
            cell.w = col.width.max(MIN_COLUMN_WIDTH);

            let left_inset = if prev_resizable { handle_w * 0.5 } else { 0.0 };
            let right_inset = if col.resizable { handle_w * 0.5 } else { 0.0 };
            let sort_rect = RectF::new(
                cell.x + left_inset,
                cell.y,
                (cell.w - left_inset - right_inset).max(16.0),
                cell.h,
            );
            prev_resizable = col.resizable;
            let col_id = id.with_str("col").with_index(i);
            let resp = self.interact(col_id, sort_rect, col.sortable);
            self.record_widget(col_id, "table_column", col.title, cell);

            let resizing_now = handle_resp.is_some_and(|h| h.hovered || h.dragged);
            if !resizing_now && col.sortable && resp.hovered && enabled {
                self.set_pointer(PointerShape::Hand);
            }
            if !resizing_now && col.sortable && resp.clicked && enabled {
                clicked = Some(i);
            }

            let is_sorted = sort_col == Some(i);
            let fg = if !enabled {
                colors.text3
            } else if is_sorted {
                colors.accent_text
            } else {
                colors.text
            };
            let style = self.fonts().strong.color(fg.premultiplied());
            let indicator_space = if is_sorted { 18.0 } else { 0.0 };
            let max_title_w = (cell.w - metrics.space_3 - indicator_space).max(0.0);
            let opts = LayoutOptions {
                max_width: Some(max_title_w),
                ellipsis: Ellipsis::End,
                align: Align::Left,
                wrap: Wrap::None,
                ..LayoutOptions::default()
            };

            {
                let mut p = self.painter();
                if col.sortable && enabled && !resizing_now {
                    if resp.pressed {
                        p.fill_rect(cell, colors.pressed);
                    } else if resp.hovered {
                        p.fill_rect(cell, colors.hover);
                    }
                }
                p.text_layout(
                    Point::new(
                        cell.x + metrics.space_2,
                        cell.y + (cell.h - style.size * 1.35) * 0.5,
                    ),
                    col.title,
                    style,
                    &opts,
                );
                if is_sorted {
                    let icon_name = match order {
                        SortOrder::Ascending => "chevron-up",
                        SortOrder::Descending => "chevron-down",
                    };
                    p.icon(
                        icon_name,
                        RectF::new(
                            cell.right() - 18.0,
                            cell.y + (cell.h - 12.0) * 0.5,
                            12.0,
                            12.0,
                        ),
                        fg,
                    );
                }
                if i + 1 < count || col.resizable {
                    let div_color = if resizing_now {
                        colors.accent
                    } else {
                        colors.line
                    };
                    p.vline(
                        cell.right() - 1.0,
                        cell.y + 5.0,
                        (cell.h - 10.0).max(4.0),
                        div_color,
                    );
                }
            }
            if resp.keyboard_focused {
                draw_focus_ring(self, cell.inset(1.0), metrics.radius_small);
            }
            x += col.width.max(MIN_COLUMN_WIDTH);
        }

        (clicked, resized)
    }
}
