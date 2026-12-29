//! Combo boxes, menu bars, and popup context menus with keyboard navigation and submenus.

use alloc::string::{String, ToString};

use fe_abi::input::{
    KEY_DOWN, KEY_END, KEY_ENTER, KEY_ESC, KEY_HOME, KEY_KPENTER, KEY_LEFT, KEY_RIGHT, KEY_SPACE,
    KEY_UP,
};
use fe_display::PointerShape;
use fe_font::{Align, Ellipsis, LayoutOptions, Wrap};
use fe_gfx::{Color, Point, RectF};

use crate::context::{PopupSpec, Ui};
use crate::event::Response;
use crate::geom::Size;
use crate::id::Id;
use crate::layout::{ScrollState, StackLayout};

use super::{MenuItem, draw_focus_ring};

#[derive(Clone, Copy, Debug, Default)]
struct ComboState {
    open: bool,
    highlighted: usize,
    popup_rect: RectF,
}

#[derive(Clone, Copy, Debug, Default)]
struct PopupMenuState {
    highlighted: Option<usize>,
    open_submenu: Option<usize>,
    menu_rect: RectF,
    submenu_rect: Option<RectF>,
    hover_suppressed_pos: Option<Point>,
}

#[derive(Clone, Copy, Debug, Default)]
struct ContextMenuAnchorState {
    was_open: bool,
    anchor: RectF,
}

#[derive(Clone, Copy, Debug, Default)]
struct MenuBarState {
    open_menu: Option<usize>,
    menu_rects: [RectF; 16],
}

impl Ui<'_> {
    /// Draws a combo box selector over `items` backed by a floating popup menu.
    pub fn combo_box(&mut self, label: &str, items: &[&str], selected: &mut usize) -> Response {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let enabled = self.is_enabled();
        let width = self.available_size().w.clamp(120.0, 240.0);
        let rect = self.allocate(Size::new(width, metrics.control_height));
        let id = self.make_id(("combo_box", label));
        let popup_id = id.with_str("popup");
        let mut resp = self.interact(id, rect, true);
        self.record_widget(id, "combo_box", label, rect);

        if resp.hovered && enabled {
            self.set_pointer(PointerShape::Hand);
        }

        let mut st = *self.state_mut().get_or_insert_with(id, || ComboState {
            open: false,
            highlighted: (*selected).min(items.len().saturating_sub(1)),
            popup_rect: RectF::new(0.0, 0.0, 0.0, 0.0),
        });
        st.highlighted = st.highlighted.min(items.len().saturating_sub(1));

        if st.open {
            let outside_click =
                self.input().pointer.primary_pressed()
                    && self.input().pointer.pos.is_some_and(|p| {
                        !st.popup_rect.contains(p.x, p.y) && !rect.contains(p.x, p.y)
                    });
            if self.input().popup_dismissed || self.input().key_pressed(KEY_ESC) || outside_click {
                st.open = false;
                self.request_repaint();
            }
        }

        let mut committed_open_key = false;
        let mut scroll_to_highlighted = false;
        if st.open && enabled && !items.is_empty() {
            if self.input().key_pressed_or_repeat(KEY_DOWN) {
                st.highlighted = (st.highlighted + 1) % items.len();
                scroll_to_highlighted = true;
                self.request_repaint();
            } else if self.input().key_pressed_or_repeat(KEY_UP) {
                st.highlighted = if st.highlighted == 0 {
                    items.len() - 1
                } else {
                    st.highlighted - 1
                };
                scroll_to_highlighted = true;
                self.request_repaint();
            } else if self.input().key_pressed(KEY_HOME) {
                st.highlighted = 0;
                scroll_to_highlighted = true;
                self.request_repaint();
            } else if self.input().key_pressed(KEY_END) {
                st.highlighted = items.len() - 1;
                scroll_to_highlighted = true;
                self.request_repaint();
            } else if self.input().key_pressed(KEY_ENTER) || self.input().key_pressed(KEY_KPENTER) {
                if *selected != st.highlighted {
                    *selected = st.highlighted;
                    resp.changed = true;
                }
                st.open = false;
                committed_open_key = true;
                self.request_repaint();
            }
        }

        if enabled && !items.is_empty() && !committed_open_key {
            if resp.clicked {
                st.open = !st.open;
                st.highlighted = (*selected).min(items.len() - 1);
                if st.open {
                    scroll_to_highlighted = true;
                }
                self.request_repaint();
            } else if resp.focused && !st.open {
                let prev = *selected;
                if self.input().key_pressed(KEY_DOWN) {
                    *selected = selected.saturating_add(1).min(items.len() - 1);
                } else if self.input().key_pressed(KEY_UP) {
                    *selected = selected.saturating_sub(1).min(items.len() - 1);
                } else if self.input().key_pressed(KEY_HOME) {
                    *selected = 0;
                } else if self.input().key_pressed(KEY_END) {
                    *selected = items.len() - 1;
                }
                if *selected != prev {
                    resp.changed = true;
                    st.highlighted = *selected;
                    self.request_repaint();
                }
            }
        }

        let current_text = items.get(*selected).copied().unwrap_or(label);
        let text_style = self.fonts().body.color(
            if !enabled || items.get(*selected).is_none() {
                colors.text3
            } else {
                colors.text
            }
            .premultiplied(),
        );
        let bg = if !enabled {
            colors.surface2
        } else if resp.pressed || st.open {
            colors.pressed
        } else if resp.hovered {
            colors.hover
        } else {
            colors.surface2
        };
        let border = if !enabled {
            colors.line
        } else if st.open || resp.focused {
            colors.accent
        } else {
            colors.line_strong
        };

        {
            let mut p = self.painter();
            p.fill_round_rect(rect, metrics.radius_control, bg);
            p.stroke_round_rect(rect, metrics.radius_control, metrics.line, border);
            let max_text_w =
                (rect.w - metrics.space_3 - metrics.icon_small - metrics.space_2).max(0.0);
            let opts = LayoutOptions {
                max_width: Some(max_text_w),
                ellipsis: Ellipsis::End,
                align: Align::Left,
                wrap: Wrap::None,
                ..LayoutOptions::default()
            };
            p.text_layout(
                Point::new(
                    rect.x + metrics.space_2,
                    rect.y + (rect.h - text_style.size * 1.35) * 0.5,
                ),
                current_text,
                text_style,
                &opts,
            );
            let icon_rect = RectF::new(
                rect.right() - metrics.space_2 - metrics.icon_small,
                rect.y + (rect.h - metrics.icon_small) * 0.5,
                metrics.icon_small,
                metrics.icon_small,
            );
            p.icon(
                if st.open {
                    "chevron-up"
                } else {
                    "chevron-down"
                },
                icon_rect,
                if enabled { colors.text2 } else { colors.text3 },
            );
        }
        if resp.keyboard_focused {
            draw_focus_ring(self, rect, metrics.radius_control);
        }

        if st.open && enabled && !items.is_empty() {
            let row_h = metrics.menu_row_height;
            let visible = items.len().min(8);
            let scrollable = items.len() > 8;
            let viewport_h = if scrollable {
                visible as f32 * row_h
            } else {
                visible as f32 * row_h + (visible.saturating_sub(1) as f32) * metrics.space_1
            };
            let popup_h = viewport_h + metrics.space_2 * 2.0;
            let popup_w = rect.w.max(140.0);
            let popup_size = Size::new(popup_w, popup_h);
            let scroll_id = popup_id.with_str("scroll");
            if scrollable && scroll_to_highlighted {
                let scroll = self
                    .state_mut()
                    .get_or_insert_with(scroll_id, ScrollState::default);
                let item_top = st.highlighted as f32 * row_h;
                let item_bottom = item_top + row_h;
                if item_top < scroll.offset.y {
                    scroll.offset.y = item_top;
                } else if item_bottom > scroll.offset.y + viewport_h {
                    scroll.offset.y = (item_bottom - viewport_h).max(0.0);
                }
                let max_y = (items.len() as f32 * row_h - viewport_h).max(0.0);
                scroll.offset.y = scroll.offset.y.clamp(0.0, max_y);
            }

            let mut chosen = None;
            let mut hovered_idx = None;
            let mut captured_rect = RectF::new(0.0, 0.0, 0.0, 0.0);

            self.popup(
                PopupSpec {
                    id: popup_id,
                    anchor: rect,
                    size: popup_size,
                    label: label.to_string(),
                },
                |ui| {
                    captured_rect = ui.clip_rect();
                    if scrollable {
                        ui.virtual_list(scroll_id, items.len(), row_h, viewport_h, |vui, i, _| {
                            let row_rect = vui.allocate(Size::new(vui.available_size().w, row_h));
                            draw_combo_row(
                                vui,
                                popup_id,
                                i,
                                items[i],
                                row_rect,
                                *selected == i,
                                st.highlighted == i,
                                &mut hovered_idx,
                                &mut chosen,
                            );
                        });
                    } else {
                        for (i, &item) in items.iter().enumerate() {
                            let row_rect = ui.allocate(Size::new(ui.available_size().w, row_h));
                            draw_combo_row(
                                ui,
                                popup_id,
                                i,
                                item,
                                row_rect,
                                *selected == i,
                                st.highlighted == i,
                                &mut hovered_idx,
                                &mut chosen,
                            );
                        }
                    }
                },
            );
            st.popup_rect = captured_rect;
            if let Some(hi) = hovered_idx
                && st.highlighted != hi
            {
                st.highlighted = hi;
                self.request_repaint();
            }
            if let Some(idx) = chosen {
                if *selected != idx {
                    *selected = idx;
                    resp.changed = true;
                }
                st.open = false;
                self.request_repaint();
            }
        }

        *self.state_mut().get_or_insert_with(id, ComboState::default) = st;
        resp
    }

    /// Draws a styled horizontal top menu bar returning the activated top-level menu index, if any.
    pub fn menu_bar(&mut self, menus: &[&str]) -> Option<usize> {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let enabled = self.is_enabled();
        let avail_w = self.available_size().w.max(80.0);
        let bar_rect = self.allocate(Size::new(avail_w, metrics.control_height));
        let root_id = self.make_id(("menu_bar", menus.len()));
        self.record_widget(root_id, "menu_bar", "", bar_rect);

        {
            let mut p = self.painter();
            p.fill_rect(bar_rect, colors.surface2);
            p.hline(bar_rect.x, bar_rect.bottom() - 1.0, bar_rect.w, colors.line);
        }

        let mut activated = None;
        let inner = RectF::new(
            bar_rect.x + metrics.space_1,
            bar_rect.y + 2.0,
            (bar_rect.w - metrics.space_2).max(0.0),
            (bar_rect.h - 4.0).max(0.0),
        );
        self.with_rect(inner, StackLayout::row(metrics.space_1), |ui| {
            let label_style = ui.fonts().body;
            for (i, &name) in menus.iter().enumerate() {
                let m = ui.measure_text(name, label_style);
                let item_rect = ui.allocate(Size::new(m.w + metrics.space_3 * 2.0, inner.h));
                let item_id = root_id.with_index(i);
                let resp = ui.interact(item_id, item_rect, true);
                ui.record_widget(item_id, "menu_bar_item", name, item_rect);
                if resp.hovered && enabled {
                    ui.set_pointer(PointerShape::Hand);
                }
                if resp.clicked && enabled {
                    activated = Some(i);
                }
                let bg = if !enabled {
                    Color::TRANSPARENT
                } else if resp.pressed {
                    colors.pressed
                } else if resp.hovered {
                    colors.hover
                } else {
                    Color::TRANSPARENT
                };
                let fg = if enabled { colors.text } else { colors.text3 };
                {
                    let mut p = ui.painter();
                    if bg != Color::TRANSPARENT {
                        p.fill_round_rect(item_rect, metrics.radius_small, bg);
                    }
                    p.text(
                        Point::new(
                            item_rect.x + metrics.space_3,
                            item_rect.y + (item_rect.h - m.h) * 0.5,
                        ),
                        name,
                        label_style.color(fg.premultiplied()),
                    );
                }
                if resp.keyboard_focused {
                    draw_focus_ring(ui, item_rect, metrics.radius_small);
                }
            }
        });
        activated
    }

    /// Draws a full interactive menu bar with dropdown popup menus, returning `(menu_index, item_index)`.
    pub fn menu_bar_with_items(&mut self, menus: &[(&str, &[MenuItem])]) -> Option<(usize, usize)> {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let enabled = self.is_enabled();
        let avail_w = self.available_size().w.max(80.0);
        let bar_rect = self.allocate(Size::new(avail_w, metrics.control_height));
        let root_id = self.make_id(("menu_bar_full", menus.len()));
        self.record_widget(root_id, "menu_bar", "", bar_rect);

        let mut st = *self
            .state_mut()
            .get_or_insert_with(root_id, MenuBarState::default);

        {
            let mut p = self.painter();
            p.fill_rect(bar_rect, colors.surface2);
            p.hline(bar_rect.x, bar_rect.bottom() - 1.0, bar_rect.w, colors.line);
        }

        let inner = RectF::new(
            bar_rect.x + metrics.space_1,
            bar_rect.y + 2.0,
            (bar_rect.w - metrics.space_2).max(0.0),
            (bar_rect.h - 4.0).max(0.0),
        );

        let mut hovered_top = None;
        let mut clicked_top = None;
        self.with_rect(inner, StackLayout::row(metrics.space_1), |ui| {
            let label_style = ui.fonts().body;
            for (i, &(name, _)) in menus.iter().enumerate() {
                let m = ui.measure_text(name, label_style);
                let item_rect = ui.allocate(Size::new(m.w + metrics.space_3 * 2.0, inner.h));
                if i < st.menu_rects.len() {
                    st.menu_rects[i] = item_rect;
                }
                let item_id = root_id.with_index(i);
                let resp = ui.interact(item_id, item_rect, true);
                ui.record_widget(item_id, "menu_bar_item", name, item_rect);
                if resp.hovered && enabled {
                    ui.set_pointer(PointerShape::Hand);
                    hovered_top = Some(i);
                }
                if resp.clicked && enabled {
                    clicked_top = Some(i);
                }
                let is_open = st.open_menu == Some(i);
                let bg = if !enabled {
                    Color::TRANSPARENT
                } else if is_open || resp.pressed {
                    colors.pressed
                } else if resp.hovered {
                    colors.hover
                } else {
                    Color::TRANSPARENT
                };
                let fg = if enabled { colors.text } else { colors.text3 };
                {
                    let mut p = ui.painter();
                    if bg != Color::TRANSPARENT {
                        p.fill_round_rect(item_rect, metrics.radius_small, bg);
                    }
                    p.text(
                        Point::new(
                            item_rect.x + metrics.space_3,
                            item_rect.y + (item_rect.h - m.h) * 0.5,
                        ),
                        name,
                        label_style.color(fg.premultiplied()),
                    );
                }
                if resp.keyboard_focused {
                    draw_focus_ring(ui, item_rect, metrics.radius_small);
                }
            }
        });

        if let Some(i) = clicked_top {
            st.open_menu = if st.open_menu == Some(i) {
                None
            } else {
                Some(i)
            };
            self.request_repaint();
        } else if st.open_menu.is_some()
            && let Some(hi) = hovered_top
            && st.open_menu != Some(hi)
        {
            st.open_menu = Some(hi);
            self.request_repaint();
        }

        let mut activated = None;
        if let Some(menu_idx) = st.open_menu
            && let Some(&(_, items)) = menus.get(menu_idx)
        {
            let popup_id = root_id.with_str("dropdown").with_index(menu_idx);
            let anchor = st.menu_rects.get(menu_idx).copied().unwrap_or(bar_rect);
            let mut open = true;
            if let Some(item_idx) = draw_popup_menu(self, popup_id, anchor, items, &mut open) {
                activated = Some((menu_idx, item_idx));
                st.open_menu = None;
            } else if !open {
                st.open_menu = None;
            }
        }

        *self
            .state_mut()
            .get_or_insert_with(root_id, MenuBarState::default) = st;
        activated
    }

    /// Draws a floating context menu popup when `open` is true and returns the clicked item index.
    pub fn context_menu(&mut self, open: &mut bool, items: &[MenuItem]) -> Option<usize> {
        let id = self.make_id(("context_menu", items.len()));
        let mut anchor_st = *self
            .state_mut()
            .get_or_insert_with(id, ContextMenuAnchorState::default);

        if *open && !anchor_st.was_open {
            let pos = self.input().pointer.pos.unwrap_or_else(|| {
                let avail = self.available_rect();
                Point::new(avail.x, avail.y)
            });
            anchor_st.anchor = RectF::new(pos.x, pos.y, 1.0, 1.0);
        }
        anchor_st.was_open = *open;
        let anchor = anchor_st.anchor;
        *self
            .state_mut()
            .get_or_insert_with(id, ContextMenuAnchorState::default) = anchor_st;

        if !*open {
            return None;
        }
        self.context_menu_at(id.with_str("popup"), anchor, open, items)
    }

    /// Draws a floating context menu popup anchored at `anchor` with icons, shortcuts, checkmarks, and submenus.
    pub fn context_menu_at(
        &mut self,
        popup_id: Id,
        anchor: RectF,
        open: &mut bool,
        items: &[MenuItem],
    ) -> Option<usize> {
        if !*open || items.is_empty() {
            return None;
        }
        draw_popup_menu(self, popup_id, anchor, items, open)
    }
}

pub(crate) fn draw_popup_menu(
    ui: &mut Ui<'_>,
    popup_id: Id,
    anchor: RectF,
    items: &[MenuItem],
    open: &mut bool,
) -> Option<usize> {
    draw_popup_menu_with_options(ui, popup_id, anchor, items, open, false)
}

pub(crate) fn draw_popup_menu_with_options(
    ui: &mut Ui<'_>,
    popup_id: Id,
    anchor: RectF,
    items: &[MenuItem],
    open: &mut bool,
    suppress_keyboard: bool,
) -> Option<usize> {
    if !*open || items.is_empty() {
        return None;
    }

    let metrics = *ui.metrics();
    let colors = *ui.colors();
    let mut st = *ui
        .state_mut()
        .get_or_insert_with(popup_id, PopupMenuState::default);

    if st.hover_suppressed_pos.is_some() && ui.input().pointer.pos != st.hover_suppressed_pos {
        st.hover_suppressed_pos = None;
    }

    // Check dismissal against both parent menu rect and active submenu rect.
    if ui.input().popup_dismissed {
        *open = false;
        st.highlighted = None;
        st.open_submenu = None;
        st.submenu_rect = None;
        st.hover_suppressed_pos = None;
        *ui.state_mut()
            .get_or_insert_with(popup_id, PopupMenuState::default) = st;
        ui.request_repaint();
        return None;
    }

    let mut closed_submenu_this_frame = false;
    if !suppress_keyboard && ui.input().key_pressed(KEY_ESC) {
        if st.open_submenu.is_some() {
            st.open_submenu = None;
            st.submenu_rect = None;
            closed_submenu_this_frame = true;
            st.hover_suppressed_pos = ui.input().pointer.pos;
            ui.request_repaint();
        } else {
            *open = false;
            st.highlighted = None;
            st.open_submenu = None;
            st.submenu_rect = None;
            st.hover_suppressed_pos = None;
            *ui.state_mut()
                .get_or_insert_with(popup_id, PopupMenuState::default) = st;
            ui.request_repaint();
            return None;
        }
    }

    if ui.input().pointer.primary_pressed()
        && let Some(pos) = ui.input().pointer.pos
    {
        let in_main = st.menu_rect.w > 0.0 && st.menu_rect.contains(pos.x, pos.y);
        let in_sub = st
            .submenu_rect
            .is_some_and(|r| r.w > 0.0 && r.contains(pos.x, pos.y));
        let in_anchor = anchor.w > 1.0 && anchor.h > 1.0 && anchor.contains(pos.x, pos.y);
        if st.menu_rect.w > 0.0 && !in_main && !in_sub && !in_anchor {
            *open = false;
            st.highlighted = None;
            st.open_submenu = None;
            st.submenu_rect = None;
            st.hover_suppressed_pos = None;
            *ui.state_mut()
                .get_or_insert_with(popup_id, PopupMenuState::default) = st;
            ui.request_repaint();
            return None;
        }
    }

    // Keyboard navigation when no submenu currently owns navigation.
    let mut kb_activate = None;
    let mut opened_submenu_this_frame = false;
    if !suppress_keyboard && !closed_submenu_this_frame {
        if st.open_submenu.is_none() {
            if ui.input().key_pressed_or_repeat(KEY_DOWN) {
                st.highlighted = next_enabled_item(items, st.highlighted, true);
                ui.request_repaint();
            } else if ui.input().key_pressed_or_repeat(KEY_UP) {
                st.highlighted = next_enabled_item(items, st.highlighted, false);
                ui.request_repaint();
            } else if ui.input().key_pressed(KEY_RIGHT)
                && let Some(idx) = st.highlighted
                && items
                    .get(idx)
                    .is_some_and(|it| it.enabled && !it.submenu.is_empty())
            {
                st.open_submenu = Some(idx);
                st.hover_suppressed_pos = None;
                opened_submenu_this_frame = true;
                ui.request_repaint();
            } else if (ui.input().key_pressed(KEY_ENTER)
                || ui.input().key_pressed(KEY_KPENTER)
                || ui.input().key_pressed(KEY_SPACE))
                && let Some(idx) = st.highlighted
                && let Some(it) = items.get(idx)
                && it.enabled
            {
                if !it.submenu.is_empty() {
                    st.open_submenu = Some(idx);
                    st.hover_suppressed_pos = None;
                    opened_submenu_this_frame = true;
                } else {
                    kb_activate = Some(idx);
                }
                ui.request_repaint();
            }
        } else if ui.input().key_pressed(KEY_LEFT) {
            st.open_submenu = None;
            st.submenu_rect = None;
            closed_submenu_this_frame = true;
            st.hover_suppressed_pos = ui.input().pointer.pos;
            ui.request_repaint();
        }
    }

    let prev_highlighted = st.highlighted;
    let prev_open_submenu = st.open_submenu;
    let size = measure_menu_size(ui, items);
    let mut chosen = kb_activate;
    let mut hovered_row = None;
    let mut hovered_row_rect = None;
    let mut submenu_anchor = None;
    let mut menu_rect = RectF::new(0.0, 0.0, 0.0, 0.0);

    ui.popup(
        PopupSpec {
            id: popup_id,
            anchor,
            size,
            label: String::from("Menu"),
        },
        |pui| {
            menu_rect = pui.clip_rect();
            let row_w = pui.available_size().w;
            let has_leading = items
                .iter()
                .any(|it| it.icon.is_some() || it.checked.is_some());

            for (i, item) in items.iter().enumerate() {
                if item.is_separator() {
                    let sep_r = pui.allocate(Size::new(row_w, 9.0));
                    pui.painter().hline(
                        sep_r.x + metrics.space_1,
                        sep_r.y + 4.0,
                        (sep_r.w - metrics.space_2).max(0.0),
                        colors.line,
                    );
                    continue;
                }

                let row_r = pui.allocate(Size::new(row_w, metrics.menu_row_height));
                let row_id = popup_id.with_index(i);
                let row_resp = if item.enabled {
                    pui.interact(row_id, row_r, false)
                } else {
                    Response::new(row_id, row_r)
                };
                pui.record_widget(row_id, "menu_item", item.label.as_str(), row_r);

                if item.enabled && row_resp.hovered {
                    pui.set_pointer(PointerShape::Hand);
                    hovered_row = Some(i);
                    hovered_row_rect = Some(row_r);
                }
                if item.enabled && row_resp.clicked {
                    if !item.submenu.is_empty() {
                        if st.open_submenu != Some(i) {
                            opened_submenu_this_frame = true;
                        }
                        st.open_submenu = Some(i);
                        st.hover_suppressed_pos = None;
                        submenu_anchor = Some(row_r);
                    } else {
                        chosen = Some(i);
                    }
                }
                if st.open_submenu == Some(i) {
                    submenu_anchor = Some(row_r);
                }

                let highlighted = item.enabled
                    && (row_resp.hovered
                        || st.highlighted == Some(i)
                        || st.open_submenu == Some(i));
                let fg = if item.enabled {
                    colors.text
                } else {
                    colors.text3
                };
                let label_style = pui.fonts().body.color(fg.premultiplied());
                let sc_style = pui.fonts().caption.color(
                    if item.enabled {
                        colors.text2
                    } else {
                        colors.text3
                    }
                    .premultiplied(),
                );

                let sc_measured = item
                    .shortcut
                    .as_deref()
                    .map(|sc| pui.measure_text(sc, sc_style));
                let mut p = pui.painter();
                if highlighted {
                    p.fill_round_rect(row_r, metrics.radius_small, colors.hover);
                }

                let mut x = row_r.x + metrics.space_2;
                if has_leading {
                    let icon_r = RectF::new(
                        x,
                        row_r.y + (row_r.h - metrics.icon_small) * 0.5,
                        metrics.icon_small,
                        metrics.icon_small,
                    );
                    if item.checked == Some(true) {
                        p.icon(
                            "check",
                            icon_r,
                            if item.enabled {
                                colors.accent
                            } else {
                                colors.text3
                            },
                        );
                    } else if let Some(ref icon_name) = item.icon {
                        p.icon(
                            icon_name,
                            icon_r,
                            if item.enabled {
                                colors.text2
                            } else {
                                colors.text3
                            },
                        );
                    }
                    x += metrics.icon_small + metrics.space_2;
                }

                let mut right_edge = row_r.right() - metrics.space_2;
                if !item.submenu.is_empty() {
                    let chev_r = RectF::new(
                        right_edge - 14.0,
                        row_r.y + (row_r.h - 14.0) * 0.5,
                        14.0,
                        14.0,
                    );
                    p.icon(
                        "chevron-right",
                        chev_r,
                        if item.enabled {
                            colors.text2
                        } else {
                            colors.text3
                        },
                    );
                    right_edge = chev_r.x - metrics.space_2;
                } else if let (Some(sc), Some(sm)) = (item.shortcut.as_deref(), sc_measured) {
                    let sx = (right_edge - sm.w).max(x);
                    p.text(
                        Point::new(sx, row_r.y + (row_r.h - sm.h) * 0.5),
                        sc,
                        sc_style,
                    );
                    right_edge = sx - metrics.space_3;
                }

                let max_lbl_w = (right_edge - x).max(16.0);
                let opts = LayoutOptions {
                    max_width: Some(max_lbl_w),
                    ellipsis: Ellipsis::End,
                    align: Align::Left,
                    wrap: Wrap::None,
                    ..LayoutOptions::default()
                };
                p.text_layout(
                    Point::new(x, row_r.y + (row_r.h - label_style.size * 1.35) * 0.5),
                    item.label.as_str(),
                    label_style,
                    &opts,
                );
            }
        },
    );

    st.menu_rect = menu_rect;
    let suppress_hover_submenu = closed_submenu_this_frame || st.hover_suppressed_pos.is_some();
    if let Some(hi) = hovered_row {
        st.highlighted = Some(hi);
        if items.get(hi).is_some_and(|it| !it.submenu.is_empty()) {
            if !suppress_hover_submenu {
                if st.open_submenu != Some(hi) {
                    opened_submenu_this_frame = true;
                }
                st.open_submenu = Some(hi);
                if submenu_anchor.is_none() {
                    submenu_anchor = hovered_row_rect;
                }
            }
        } else if st.open_submenu.is_some() {
            st.open_submenu = None;
            st.submenu_rect = None;
        }
    }
    if st.highlighted != prev_highlighted || st.open_submenu != prev_open_submenu {
        ui.request_repaint();
    }

    // Render active nested submenu as a side-anchored popup.
    if let Some(sub_idx) = st.open_submenu
        && let Some(parent_item) = items.get(sub_idx)
        && !parent_item.submenu.is_empty()
        && let Some(row_r) = submenu_anchor
    {
        let sub_id = popup_id.with_str("sub").with_index(sub_idx);
        if opened_submenu_this_frame
            && let Some(sub_st) = ui.state_mut().get_mut::<PopupMenuState>(sub_id)
        {
            sub_st.highlighted = None;
            sub_st.open_submenu = None;
            sub_st.submenu_rect = None;
        }
        let sub_anchor = RectF::new(row_r.right() + 2.0, row_r.y - metrics.space_2, 1.0, 1.0);
        let mut sub_open = true;
        let sub_choice = draw_popup_menu_with_options(
            ui,
            sub_id,
            sub_anchor,
            &parent_item.submenu,
            &mut sub_open,
            opened_submenu_this_frame,
        );
        let sub_rect = ui
            .state()
            .get::<PopupMenuState>(sub_id)
            .map(|s| s.menu_rect);
        st.submenu_rect = sub_rect;
        if sub_choice.is_some() {
            // Submenu item activated: report parent index and close whole menu tree.
            chosen = Some(sub_idx);
            st.open_submenu = None;
            st.submenu_rect = None;
        } else if !sub_open {
            st.open_submenu = None;
            st.submenu_rect = None;
        }
    } else {
        st.submenu_rect = None;
    }

    if chosen.is_some() {
        *open = false;
        st.highlighted = None;
        st.open_submenu = None;
        st.submenu_rect = None;
        st.hover_suppressed_pos = None;
        ui.request_repaint();
    }

    *ui.state_mut()
        .get_or_insert_with(popup_id, PopupMenuState::default) = st;
    chosen
}

#[allow(clippy::too_many_arguments)]
fn draw_combo_row(
    ui: &mut Ui<'_>,
    popup_id: Id,
    i: usize,
    item: &str,
    row_rect: RectF,
    is_sel: bool,
    is_highlighted: bool,
    hovered_idx: &mut Option<usize>,
    chosen: &mut Option<usize>,
) {
    let metrics = *ui.metrics();
    let colors = *ui.colors();
    let row_id = popup_id.with_index(i);
    let row_resp = ui.interact(row_id, row_rect, false);
    ui.record_widget(row_id, "combo_item", item, row_rect);
    if row_resp.hovered {
        ui.set_pointer(PointerShape::Hand);
        *hovered_idx = Some(i);
    }
    if row_resp.clicked {
        *chosen = Some(i);
    }
    let is_hl = is_highlighted || row_resp.hovered;
    let bg = if is_hl {
        colors.hover
    } else if is_sel {
        colors.accent_soft
    } else {
        Color::TRANSPARENT
    };
    let item_style = if is_sel {
        ui.fonts().strong.color(colors.text.premultiplied())
    } else {
        ui.fonts().body.color(colors.text.premultiplied())
    };
    let mut p = ui.painter();
    if bg != Color::TRANSPARENT {
        p.fill_round_rect(row_rect, metrics.radius_small, bg);
    }
    let check_w = metrics.icon_small;
    if is_sel {
        p.icon(
            "check",
            RectF::new(
                row_rect.x + metrics.space_1,
                row_rect.y + (row_rect.h - check_w) * 0.5,
                check_w,
                check_w,
            ),
            colors.accent,
        );
    }
    let tx = row_rect.x + metrics.space_2 + check_w;
    let opts = LayoutOptions {
        max_width: Some((row_rect.right() - tx - metrics.space_2).max(0.0)),
        ellipsis: Ellipsis::End,
        align: Align::Left,
        wrap: Wrap::None,
        ..LayoutOptions::default()
    };
    p.text_layout(
        Point::new(tx, row_rect.y + (row_rect.h - item_style.size * 1.35) * 0.5),
        item,
        item_style,
        &opts,
    );
}

fn measure_menu_size(ui: &Ui<'_>, items: &[MenuItem]) -> Size {
    let metrics = *ui.metrics();
    let body = ui.fonts().body;
    let caption = ui.fonts().caption;
    let has_leading = items
        .iter()
        .any(|it| it.icon.is_some() || it.checked.is_some());
    let lead_w = if has_leading {
        metrics.icon_small + metrics.space_2
    } else {
        0.0
    };

    let mut max_w = 160.0_f32;
    let mut total_h = metrics.space_2 * 2.0;
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            total_h += metrics.space_1;
        }
        if item.is_separator() {
            total_h += 9.0;
            continue;
        }
        total_h += metrics.menu_row_height;
        let lw = ui.measure_text(&item.label, body).w;
        let right_w = if !item.submenu.is_empty() {
            metrics.space_3 + 14.0
        } else if let Some(ref sc) = item.shortcut {
            metrics.space_4 + ui.measure_text(sc, caption).w
        } else {
            0.0
        };
        max_w = max_w.max(metrics.space_4 * 2.0 + lead_w + lw + right_w + metrics.space_2);
    }
    Size::new(
        max_w.min(340.0),
        total_h.max(metrics.menu_row_height + metrics.space_4),
    )
}

fn next_enabled_item(items: &[MenuItem], current: Option<usize>, forward: bool) -> Option<usize> {
    let n = items.len();
    if n == 0 {
        return None;
    }
    let start = match current {
        Some(idx) => {
            if forward {
                (idx + 1) % n
            } else if idx == 0 {
                n - 1
            } else {
                idx - 1
            }
        }
        None => {
            if forward {
                0
            } else {
                n - 1
            }
        }
    };
    for step in 0..n {
        let idx = if forward {
            (start + step) % n
        } else {
            (start + n - step) % n
        };
        if items[idx].enabled && !items[idx].is_separator() {
            return Some(idx);
        }
    }
    None
}
