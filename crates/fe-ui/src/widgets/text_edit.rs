//! Single-line and multi-line UTF-8 text editing widgets.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::time::Duration;

use fe_abi::input::{
    KEY_A, KEY_BACKSPACE, KEY_C, KEY_DELETE, KEY_DOWN, KEY_END, KEY_ENTER, KEY_HOME, KEY_KPENTER,
    KEY_LEFT, KEY_PAGEDOWN, KEY_PAGEUP, KEY_RIGHT, KEY_UP, KEY_V, KEY_X, KEY_Y, KEY_Z,
};
use fe_display::PointerShape;
use fe_font::{Align, Ellipsis, FontSet, LayoutOptions, TextStyle, Wrap, layout_text};
use fe_gfx::{Point, RectF};

use crate::context::{PopupSpec, Ui};
use crate::event::{InputState, Response};
use crate::geom::Size;
use crate::id::Id;
use crate::text::{EditBuffer, Selection};

use super::{TextFieldOptions, draw_focus_ring};

const CARET_BLINK_MS: u64 = 530;
const PASSWORD_MASK_CHAR: char = '\u{2022}';

#[derive(Clone, Debug)]
struct TextFieldState {
    buffer: EditBuffer,
    scroll_x: f32,
    reveal_password: bool,
    last_activity_ms: u64,
    dragging: bool,
}

impl TextFieldState {
    fn new(initial: &str, now_ms: u64) -> TextFieldState {
        TextFieldState {
            buffer: EditBuffer::from_text(initial),
            scroll_x: 0.0,
            reveal_password: false,
            last_activity_ms: now_ms,
            dragging: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct TextAreaState {
    scroll_y: f32,
    preferred_x: Option<f32>,
    last_activity_ms: u64,
    dragging: bool,
}

impl Ui<'_> {
    /// Draws a single-line editable text field backed by `text`.
    pub fn text_field(&mut self, label: &str, text: &mut String) -> Response {
        self.text_field_with(label, text, &TextFieldOptions::default())
    }

    /// Draws a single-line editable text field with placeholder, icon, clear button, or password masking.
    pub fn text_field_with(
        &mut self,
        label: &str,
        text: &mut String,
        options: &TextFieldOptions<'_>,
    ) -> Response {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let enabled = self.is_enabled();
        let width = self.available_size().w.clamp(120.0, 280.0);
        let rect = self.allocate(Size::new(width, metrics.control_height));
        let id = self.make_id(("text_field", label));

        let now_ms = self.input().elapsed.as_millis() as u64;
        let mut st = self
            .state_mut()
            .get_or_insert_with(id, || TextFieldState::new(text, now_ms))
            .clone();

        if st.buffer.as_str() != text.as_str() {
            st.buffer.set_text(text);
        }

        // Compute leading icon and trailing action button slots.
        let mut left_x = rect.x + metrics.space_2;
        let leading_icon_rect = options.icon.map(|_| {
            let r = RectF::new(
                left_x,
                rect.y + (rect.h - metrics.icon_small) * 0.5,
                metrics.icon_small,
                metrics.icon_small,
            );
            left_x = r.right() + metrics.space_1;
            r
        });

        let btn_side = (rect.h - 6.0).max(18.0);
        let mut right_x = rect.right() - metrics.space_1;

        let reveal_rect = if options.password && enabled {
            let r = RectF::new(
                right_x - btn_side,
                rect.y + (rect.h - btn_side) * 0.5,
                btn_side,
                btn_side,
            );
            right_x = r.x - 2.0;
            Some(r)
        } else {
            None
        };

        let clear_rect = if options.clear_button && !text.is_empty() && enabled {
            let r = RectF::new(
                right_x - btn_side,
                rect.y + (rect.h - btn_side) * 0.5,
                btn_side,
                btn_side,
            );
            right_x = r.x - 2.0;
            Some(r)
        } else {
            None
        };

        let text_rect = RectF::new(
            left_x,
            rect.y + 2.0,
            (right_x - left_x - 2.0).max(12.0),
            (rect.h - 4.0).max(12.0),
        );

        let reveal_id = id.with_str("reveal");
        let clear_id = id.with_str("clear");
        let reveal_resp = reveal_rect.map(|r| {
            let rr = self.interact(reveal_id, r, false);
            self.record_widget(reveal_id, "icon_button", format_reveal_label(label), r);
            rr
        });
        let clear_resp = clear_rect.map(|r| {
            let cr = self.interact(clear_id, r, false);
            self.record_widget(clear_id, "icon_button", format_clear_label(label), r);
            cr
        });

        let pointer_on_action = reveal_resp.is_some_and(|r| r.hovered || r.pressed)
            || clear_resp.is_some_and(|r| r.hovered || r.pressed);

        let hit_rect = RectF::new(rect.x, rect.y, (right_x - rect.x).max(12.0), rect.h);
        let mut resp = self.interact(id, hit_rect, true);
        resp.rect = rect;
        self.record_widget(id, "text_field", label, rect);

        if enabled {
            if pointer_on_action && !st.dragging {
                self.set_pointer(PointerShape::Hand);
            } else if resp.hovered || st.dragging {
                self.set_pointer(PointerShape::Text);
            }
        }

        if let Some(rr) = reveal_resp
            && rr.clicked
            && enabled
        {
            st.reveal_password = !st.reveal_password;
            st.last_activity_ms = now_ms;
            self.request_focus(id);
            resp.focused = true;
            self.request_repaint();
        }

        let mut changed = false;
        let mut cursor_moved = false;

        if let Some(cr) = clear_resp
            && cr.clicked
            && enabled
        {
            st.buffer.select_all();
            if st.buffer.delete_backward() {
                changed = true;
                cursor_moved = true;
            }
            st.scroll_x = 0.0;
            st.last_activity_ms = now_ms;
            self.request_focus(id);
            resp.focused = true;
            self.request_repaint();
        }

        let masked = options.password && !st.reveal_password;
        let text_style = self
            .fonts()
            .body
            .color(if !enabled { colors.text3 } else { colors.text }.premultiplied());

        // Pointer placement and drag selection inside text_rect.
        if enabled {
            let display_now = build_display_string(st.buffer.as_str(), masked);
            if !pointer_on_action
                && resp.hovered
                && self.input().pointer.primary_pressed()
                && let Some(pos) = self.input().pointer.pos
            {
                let local_x = (pos.x - text_rect.x + st.scroll_x).max(0.0);
                let disp_idx =
                    measure_hit_test_x(self.font_set(), &display_now, text_style, local_x);
                let real_idx = map_display_to_real_offset(st.buffer.as_str(), disp_idx, masked);
                let clicks = self.input().pointer.clicks;
                if clicks >= 3 || (clicks == 2 && masked) {
                    st.buffer.select_all();
                } else if clicks == 2 {
                    let (a, b) = word_range_at(st.buffer.as_str(), real_idx);
                    st.buffer.set_cursor(a, false);
                    st.buffer.set_cursor(b, true);
                } else {
                    st.buffer.set_cursor(real_idx, self.input().modifiers.shift);
                }
                st.dragging = true;
                cursor_moved = true;
                st.last_activity_ms = now_ms;
                self.request_repaint();
            } else if st.dragging && self.input().pointer.primary_down {
                if let Some(pos) = self.input().pointer.pos {
                    let local_x = (pos.x - text_rect.x + st.scroll_x).max(0.0);
                    let disp_idx =
                        measure_hit_test_x(self.font_set(), &display_now, text_style, local_x);
                    let real_idx = map_display_to_real_offset(st.buffer.as_str(), disp_idx, masked);
                    st.buffer.set_cursor(real_idx, true);
                    cursor_moved = true;
                    st.last_activity_ms = now_ms;
                    self.request_repaint();
                }
            } else if !self.input().pointer.primary_down {
                st.dragging = false;
            }
        } else if !self.input().pointer.primary_down {
            st.dragging = false;
        }

        // Keyboard editing when focused.
        if resp.focused && enabled {
            let input = self.input().clone();
            let frame_has_cmd_key = input.keys.iter().any(|k| {
                k.is_pressed_or_repeat()
                    && (k.modifiers.ctrl || k.modifiers.alt || k.modifiers.meta)
            });

            if ctrl_shortcut_key(&input, KEY_A, 'a', false) {
                st.buffer.select_all();
                cursor_moved = true;
            } else if ctrl_shortcut_key(&input, KEY_Z, 'z', true)
                || ctrl_shortcut_key(&input, KEY_Y, 'y', false)
            {
                if st.buffer.redo() {
                    changed = true;
                    cursor_moved = true;
                }
            } else if ctrl_shortcut_key(&input, KEY_Z, 'z', false) {
                if st.buffer.undo() {
                    changed = true;
                    cursor_moved = true;
                }
            } else if ctrl_shortcut_key(&input, KEY_C, 'c', false) {
                if !masked && !st.buffer.selection().is_empty() {
                    let copied = st.buffer.selected_text().to_string();
                    self.set_clipboard(copied);
                }
            } else if ctrl_shortcut_key(&input, KEY_X, 'x', false) {
                if !masked && !st.buffer.selection().is_empty() {
                    let cut = st.buffer.selected_text().to_string();
                    self.set_clipboard(cut);
                    changed |= st.buffer.delete_backward();
                    cursor_moved = true;
                }
            } else if ctrl_shortcut_key(&input, KEY_V, 'v', false) {
                self.request_clipboard();
            } else {
                if let Some(ref pasted) = input.clipboard_received {
                    let clean = sanitize_single_line(pasted);
                    if !clean.is_empty() {
                        changed |= st.buffer.insert(&clean);
                        cursor_moved = true;
                    }
                }
                if !input.text.is_empty() && !frame_has_cmd_key {
                    let clean = sanitize_single_line(&input.text);
                    if !clean.is_empty() {
                        changed |= st.buffer.insert(&clean);
                        cursor_moved = true;
                    }
                }
                if let Some(m) = key_pressed_mods(&input, KEY_BACKSPACE, true) {
                    let ctrl = m.ctrl && !m.alt && !m.meta;
                    if ctrl && st.buffer.selection().is_empty() {
                        st.buffer.move_word_left(true);
                    }
                    changed |= st.buffer.delete_backward();
                    cursor_moved = true;
                }
                if let Some(m) = key_pressed_mods(&input, KEY_DELETE, true) {
                    let ctrl = m.ctrl && !m.alt && !m.meta;
                    if ctrl && st.buffer.selection().is_empty() {
                        st.buffer.move_word_right(true);
                    }
                    changed |= st.buffer.delete_forward();
                    cursor_moved = true;
                }
                if let Some(m) = key_pressed_mods(&input, KEY_LEFT, true) {
                    let ctrl = m.ctrl && !m.alt && !m.meta;
                    if ctrl {
                        st.buffer.move_word_left(m.shift);
                    } else {
                        st.buffer.move_left(m.shift);
                    }
                    cursor_moved = true;
                }
                if let Some(m) = key_pressed_mods(&input, KEY_RIGHT, true) {
                    let ctrl = m.ctrl && !m.alt && !m.meta;
                    if ctrl {
                        st.buffer.move_word_right(m.shift);
                    } else {
                        st.buffer.move_right(m.shift);
                    }
                    cursor_moved = true;
                }
                if let Some(m) = key_pressed_mods(&input, KEY_HOME, false) {
                    st.buffer.move_line_start(m.shift);
                    cursor_moved = true;
                }
                if let Some(m) = key_pressed_mods(&input, KEY_END, false) {
                    st.buffer.move_line_end(m.shift);
                    cursor_moved = true;
                }
            }

            if changed || cursor_moved {
                st.last_activity_ms = now_ms;
                self.request_repaint();
            }
        }

        if changed {
            *text = st.buffer.as_str().to_string();
            resp.changed = true;
        }

        // Compute display string, caret offset, selection range, and horizontal scroll.
        let is_empty = text.is_empty();
        let display_text = if is_empty {
            options.placeholder.to_string()
        } else {
            build_display_string(text, masked)
        };
        let draw_style = self.fonts().body.color(
            if is_empty || !enabled {
                colors.text3
            } else {
                colors.text
            }
            .premultiplied(),
        );

        let disp_cursor = map_real_to_display_offset(text, st.buffer.cursor(), masked);
        let caret_local_x = if is_empty {
            0.0
        } else {
            measure_caret_x(self.font_set(), &display_text, draw_style, disp_cursor)
        };
        let total_text_w = if is_empty {
            0.0
        } else {
            self.measure_text(&display_text, draw_style).w
        };

        let margin = 4.0_f32;
        if resp.focused {
            if caret_local_x < st.scroll_x + margin {
                st.scroll_x = (caret_local_x - margin).max(0.0);
            } else if caret_local_x > st.scroll_x + text_rect.w - margin {
                st.scroll_x = (caret_local_x - text_rect.w + margin).max(0.0);
            }
        }
        let max_scroll = (total_text_w - text_rect.w + margin * 2.0).max(0.0);
        st.scroll_x = st.scroll_x.clamp(0.0, max_scroll);

        let sel = st.buffer.selection();
        let sel_span = if resp.focused && enabled && !is_empty && !sel.is_empty() {
            let s0 = map_real_to_display_offset(text, sel.start(), masked);
            let s1 = map_real_to_display_offset(text, sel.end(), masked);
            let x0 = measure_caret_x(self.font_set(), &display_text, draw_style, s0);
            let x1 = measure_caret_x(self.font_set(), &display_text, draw_style, s1);
            Some((x0, x1))
        } else {
            None
        };

        let show_caret = resp.focused
            && enabled
            && caret_visible(now_ms, st.last_activity_ms, self.theme_ctx().reduce_motion);
        if resp.focused && enabled && !self.theme_ctx().reduce_motion {
            self.request_repaint_after(Duration::from_millis(CARET_BLINK_MS));
        }

        let scroll_x = st.scroll_x;
        let reveal_now = st.reveal_password;
        if let Some(slot) = self.state_mut().get_mut::<TextFieldState>(id) {
            *slot = st;
        }

        let bg = if enabled {
            colors.surface3
        } else {
            colors.surface2
        };
        let border = if !enabled {
            colors.line
        } else if resp.focused {
            colors.accent
        } else if resp.hovered {
            colors.text2
        } else {
            colors.line_strong
        };

        let text_h = draw_style.size * 1.35;
        let text_y = rect.y + (rect.h - text_h) * 0.5;

        {
            let mut p = self.painter();
            p.fill_round_rect(rect, metrics.radius_control, bg);
            p.stroke_round_rect(rect, metrics.radius_control, metrics.line, border);

            if let (Some(icon_name), Some(ir)) = (options.icon, leading_icon_rect) {
                p.icon(
                    icon_name,
                    ir,
                    if enabled { colors.text2 } else { colors.text3 },
                );
            }

            p.with_clip(text_rect, |cp| {
                if let Some((sx0, sx1)) = sel_span {
                    let rx = text_rect.x + sx0 - scroll_x;
                    let rw = (sx1 - sx0).max(2.0);
                    cp.fill_round_rect(
                        RectF::new(rx, text_rect.y + 2.0, rw, (text_rect.h - 4.0).max(4.0)),
                        2.0,
                        colors.text_selection,
                    );
                }

                if is_empty {
                    let opts = LayoutOptions {
                        max_width: Some(text_rect.w),
                        ellipsis: Ellipsis::End,
                        align: Align::Left,
                        wrap: Wrap::None,
                        ..LayoutOptions::default()
                    };
                    cp.text_layout(
                        Point::new(text_rect.x, text_y),
                        display_text,
                        draw_style,
                        &opts,
                    );
                } else {
                    cp.text(
                        Point::new(text_rect.x - scroll_x, text_y),
                        display_text,
                        draw_style,
                    );
                }

                if show_caret {
                    let cx = text_rect.x + caret_local_x - scroll_x;
                    cp.fill_rect(
                        RectF::new(cx, text_rect.y + 3.0, 1.5, (text_rect.h - 6.0).max(6.0)),
                        colors.accent,
                    );
                }
            });

            if let (Some(cr), Some(cresp)) = (clear_rect, clear_resp) {
                if cresp.pressed {
                    p.fill_round_rect(cr, metrics.radius_small, colors.pressed);
                } else if cresp.hovered {
                    p.fill_round_rect(cr, metrics.radius_small, colors.hover);
                }
                p.icon("close", cr.inset(3.0), colors.text2);
            }

            if let (Some(rr), Some(rresp)) = (reveal_rect, reveal_resp) {
                if rresp.pressed {
                    p.fill_round_rect(rr, metrics.radius_small, colors.pressed);
                } else if rresp.hovered {
                    p.fill_round_rect(rr, metrics.radius_small, colors.hover);
                }
                p.icon(
                    if reveal_now { "eye-off" } else { "eye" },
                    rr.inset(3.0),
                    colors.text2,
                );
            }
        }

        if resp.keyboard_focused {
            draw_focus_ring(self, rect, metrics.radius_control);
        }
        resp
    }

    /// Draws a search input field with a search icon, clear button, and placeholder.
    pub fn search_field(&mut self, query: &mut String, placeholder: &str) -> Response {
        let opts = TextFieldOptions {
            placeholder,
            icon: Some("search"),
            clear_button: true,
            password: false,
        };
        self.text_field_with("search", query, &opts)
    }

    /// Draws a search field with a floating dropdown list of matching `results`, returning the chosen index.
    pub fn search_field_with_results(
        &mut self,
        query: &mut String,
        placeholder: &str,
        results: &[&str],
    ) -> (Response, Option<usize>) {
        #[derive(Clone, Default)]
        struct SearchPopupState {
            open: bool,
            dismissed: bool,
            was_focused: bool,
            last_query: String,
            popup_rect: RectF,
        }

        let mut resp = self.search_field(query, placeholder);
        let popup_id = resp.id.with_str("search_results");
        let mut st = self
            .state_mut()
            .get_or_insert_with(popup_id, SearchPopupState::default)
            .clone();

        let query_changed = resp.changed || st.last_query != *query;
        let newly_focused = resp.focused && !st.was_focused;
        if query_changed || newly_focused {
            st.dismissed = false;
        }

        let can_show = !query.is_empty() && !results.is_empty() && self.is_enabled();
        let outside_click = st.open
            && self.input().pointer.primary_pressed()
            && self.input().pointer.pos.is_some_and(|p| {
                !st.popup_rect.contains(p.x, p.y) && !resp.rect.contains(p.x, p.y)
            });
        let dismissed_now = self.input().popup_dismissed
            || self.input().key_pressed(fe_abi::input::KEY_ESC)
            || outside_click;

        if !can_show {
            st.open = false;
        } else if dismissed_now {
            if st.open {
                self.request_repaint();
            }
            st.open = false;
            st.dismissed = true;
        } else if resp.focused && !st.dismissed {
            st.open = true;
        } else if !resp.focused {
            let interacting_with_popup = st.open
                && (self.input().pointer.primary_down || self.input().pointer.primary_released())
                && self
                    .input()
                    .pointer
                    .pos
                    .is_some_and(|p| st.popup_rect.contains(p.x, p.y));
            if !interacting_with_popup {
                st.open = false;
            }
        }

        let mut chosen = None;
        if st.open && can_show {
            let metrics = *self.metrics();
            let visible = results.len().min(6);
            let popup_h = visible as f32 * metrics.row_height
                + metrics.space_2 * 2.0
                + (visible.saturating_sub(1) as f32) * metrics.space_1;
            let popup_w = resp.rect.w.max(180.0);
            let mut captured = RectF::new(0.0, 0.0, 0.0, 0.0);
            self.popup(
                PopupSpec {
                    id: popup_id,
                    anchor: resp.rect,
                    size: Size::new(popup_w, popup_h),
                    label: String::from("Search results"),
                },
                |ui| {
                    captured = ui.clip_rect();
                    for (i, &item) in results.iter().take(visible).enumerate() {
                        if ui.list_item(item, Some("search"), false).clicked {
                            chosen = Some(i);
                            *query = item.to_string();
                            resp.changed = true;
                            st.open = false;
                            st.dismissed = true;
                        }
                    }
                },
            );
            st.popup_rect = captured;
            if chosen.is_some() {
                self.request_repaint();
            }
        }
        st.last_query = query.clone();
        st.was_focused = resp.focused;
        if let Some(slot) = self.state_mut().get_mut::<SearchPopupState>(popup_id) {
            *slot = st;
        }
        (resp, chosen)
    }

    /// Draws a multi-line editable text area backed by an [`EditBuffer`].
    pub fn text_area(&mut self, id: Id, buffer: &mut EditBuffer, height: f32) -> Response {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let enabled = self.is_enabled();
        let width = self.available_size().w.max(160.0);
        let rect = self.allocate(Size::new(width, height.max(metrics.control_height * 2.0)));
        let mut resp = self.interact(id, rect, true);
        self.record_widget(id, "text_area", "", rect);

        let now_ms = self.input().elapsed.as_millis() as u64;
        let mut st = *self
            .state_mut()
            .get_or_insert_with(id, TextAreaState::default);

        if (resp.hovered || st.dragging) && enabled {
            self.set_pointer(PointerShape::Text);
        }

        let style = self
            .fonts()
            .body
            .color(if enabled { colors.text } else { colors.text3 }.premultiplied());
        let pad = metrics.space_2;
        let scrollbar_reserve = metrics.scrollbar_width + 2.0;
        let inner_w = (rect.w - pad * 2.0 - scrollbar_reserve).max(24.0);
        let inner_h = (rect.h - pad * 2.0).max(24.0);
        let inner_rect = RectF::new(rect.x + pad, rect.y + pad, inner_w, inner_h);

        let layout_opts = LayoutOptions {
            max_width: Some(inner_w),
            wrap: Wrap::Word,
            ..LayoutOptions::default()
        };

        // Mouse wheel vertical scrolling.
        if resp.hovered && self.input().pointer.scroll_delta.y != 0.0 {
            st.scroll_y = (st.scroll_y - self.input().pointer.scroll_delta.y).max(0.0);
            self.request_repaint();
        }

        let mut changed = false;
        let mut cursor_moved = false;

        // Pointer click / double-click / triple-click / drag selection.
        if enabled {
            if resp.hovered
                && self.input().pointer.primary_pressed()
                && let Some(pos) = self.input().pointer.pos
            {
                let local_x = (pos.x - inner_rect.x).max(0.0);
                let local_y = (pos.y - inner_rect.y + st.scroll_y).max(0.0);
                let idx = hit_test_multiline(
                    self.font_set(),
                    buffer.as_str(),
                    style,
                    &layout_opts,
                    local_x,
                    local_y,
                );
                let clicks = self.input().pointer.clicks;
                if clicks >= 3 {
                    let (a, b) = line_range_at(buffer.as_str(), idx);
                    buffer.set_cursor(a, false);
                    buffer.set_cursor(b, true);
                } else if clicks == 2 {
                    let (a, b) = word_range_at(buffer.as_str(), idx);
                    buffer.set_cursor(a, false);
                    buffer.set_cursor(b, true);
                } else {
                    buffer.set_cursor(idx, self.input().modifiers.shift);
                }
                st.dragging = true;
                st.preferred_x = None;
                cursor_moved = true;
                st.last_activity_ms = now_ms;
                self.request_repaint();
            } else if st.dragging && self.input().pointer.primary_down {
                if let Some(pos) = self.input().pointer.pos {
                    let local_x = (pos.x - inner_rect.x).max(0.0);
                    let local_y = (pos.y - inner_rect.y + st.scroll_y).max(0.0);
                    let idx = hit_test_multiline(
                        self.font_set(),
                        buffer.as_str(),
                        style,
                        &layout_opts,
                        local_x,
                        local_y,
                    );
                    buffer.set_cursor(idx, true);
                    st.preferred_x = None;
                    cursor_moved = true;
                    st.last_activity_ms = now_ms;
                    self.request_repaint();
                }
            } else if !self.input().pointer.primary_down {
                st.dragging = false;
            }
        } else if !self.input().pointer.primary_down {
            st.dragging = false;
        }

        // Keyboard editing when focused.
        if resp.focused && enabled {
            let input = self.input().clone();
            let frame_has_cmd_key = input.keys.iter().any(|k| {
                k.is_pressed_or_repeat()
                    && (k.modifiers.ctrl || k.modifiers.alt || k.modifiers.meta)
            });

            if ctrl_shortcut_key(&input, KEY_A, 'a', false) {
                buffer.select_all();
                st.preferred_x = None;
                cursor_moved = true;
            } else if ctrl_shortcut_key(&input, KEY_Z, 'z', true)
                || ctrl_shortcut_key(&input, KEY_Y, 'y', false)
            {
                if buffer.redo() {
                    changed = true;
                    cursor_moved = true;
                    st.preferred_x = None;
                }
            } else if ctrl_shortcut_key(&input, KEY_Z, 'z', false) {
                if buffer.undo() {
                    changed = true;
                    cursor_moved = true;
                    st.preferred_x = None;
                }
            } else if ctrl_shortcut_key(&input, KEY_C, 'c', false) {
                if !buffer.selection().is_empty() {
                    self.set_clipboard(buffer.selected_text().to_string());
                }
            } else if ctrl_shortcut_key(&input, KEY_X, 'x', false) {
                if !buffer.selection().is_empty() {
                    self.set_clipboard(buffer.selected_text().to_string());
                    changed |= buffer.delete_backward();
                    cursor_moved = true;
                    st.preferred_x = None;
                }
            } else if ctrl_shortcut_key(&input, KEY_V, 'v', false) {
                self.request_clipboard();
            } else {
                if let Some(ref pasted) = input.clipboard_received {
                    let clean = normalize_multiline(pasted);
                    if !clean.is_empty() {
                        changed |= buffer.insert(&clean);
                        cursor_moved = true;
                        st.preferred_x = None;
                    }
                }
                if !input.text.is_empty() && !frame_has_cmd_key {
                    let clean = normalize_multiline(&input.text);
                    if !clean.is_empty() {
                        changed |= buffer.insert(&clean);
                        cursor_moved = true;
                        st.preferred_x = None;
                    }
                }
                if (input.key_pressed_or_repeat(KEY_ENTER)
                    || input.key_pressed_or_repeat(KEY_KPENTER))
                    && !input.text.contains('\n')
                    && !input.text.contains('\r')
                {
                    changed |= buffer.insert("\n");
                    cursor_moved = true;
                    st.preferred_x = None;
                }
                if let Some(m) = key_pressed_mods(&input, KEY_BACKSPACE, true) {
                    let ctrl = m.ctrl && !m.alt && !m.meta;
                    if ctrl && buffer.selection().is_empty() {
                        buffer.move_word_left(true);
                    }
                    changed |= buffer.delete_backward();
                    cursor_moved = true;
                    st.preferred_x = None;
                }
                if let Some(m) = key_pressed_mods(&input, KEY_DELETE, true) {
                    let ctrl = m.ctrl && !m.alt && !m.meta;
                    if ctrl && buffer.selection().is_empty() {
                        buffer.move_word_right(true);
                    }
                    changed |= buffer.delete_forward();
                    cursor_moved = true;
                    st.preferred_x = None;
                }
                if let Some(m) = key_pressed_mods(&input, KEY_LEFT, true) {
                    let ctrl = m.ctrl && !m.alt && !m.meta;
                    if ctrl {
                        buffer.move_word_left(m.shift);
                    } else {
                        buffer.move_left(m.shift);
                    }
                    st.preferred_x = None;
                    cursor_moved = true;
                }
                if let Some(m) = key_pressed_mods(&input, KEY_RIGHT, true) {
                    let ctrl = m.ctrl && !m.alt && !m.meta;
                    if ctrl {
                        buffer.move_word_right(m.shift);
                    } else {
                        buffer.move_right(m.shift);
                    }
                    st.preferred_x = None;
                    cursor_moved = true;
                }
                if let Some(m) = key_pressed_mods(&input, KEY_HOME, false) {
                    let ctrl = m.ctrl && !m.alt && !m.meta;
                    if ctrl {
                        buffer.set_cursor(0, m.shift);
                    } else {
                        buffer.move_line_start(m.shift);
                    }
                    st.preferred_x = None;
                    cursor_moved = true;
                }
                if let Some(m) = key_pressed_mods(&input, KEY_END, false) {
                    let ctrl = m.ctrl && !m.alt && !m.meta;
                    if ctrl {
                        buffer.set_cursor(buffer.len_bytes(), m.shift);
                    } else {
                        buffer.move_line_end(m.shift);
                    }
                    st.preferred_x = None;
                    cursor_moved = true;
                }
                if let Some(m) = key_pressed_mods(&input, KEY_UP, true) {
                    move_vertical_multiline(
                        self.font_set(),
                        buffer,
                        style,
                        &layout_opts,
                        -1,
                        m.shift,
                        &mut st.preferred_x,
                    );
                    cursor_moved = true;
                }
                if let Some(m) = key_pressed_mods(&input, KEY_DOWN, true) {
                    move_vertical_multiline(
                        self.font_set(),
                        buffer,
                        style,
                        &layout_opts,
                        1,
                        m.shift,
                        &mut st.preferred_x,
                    );
                    cursor_moved = true;
                }
                if let Some(m) = key_pressed_mods(&input, KEY_PAGEUP, true) {
                    let page_lines = ((inner_h / (style.size * 1.35)).max(1.0) as isize).max(1);
                    move_vertical_multiline(
                        self.font_set(),
                        buffer,
                        style,
                        &layout_opts,
                        -page_lines,
                        m.shift,
                        &mut st.preferred_x,
                    );
                    cursor_moved = true;
                }
                if let Some(m) = key_pressed_mods(&input, KEY_PAGEDOWN, true) {
                    let page_lines = ((inner_h / (style.size * 1.35)).max(1.0) as isize).max(1);
                    move_vertical_multiline(
                        self.font_set(),
                        buffer,
                        style,
                        &layout_opts,
                        page_lines,
                        m.shift,
                        &mut st.preferred_x,
                    );
                    cursor_moved = true;
                }
            }

            if changed || cursor_moved {
                st.last_activity_ms = now_ms;
                self.request_repaint();
            }
        }

        if changed {
            resp.changed = true;
        }

        // Lay out current text to get caret geometry, selection rects, and content height.
        let laid = layout_text(self.font_set(), buffer.as_str(), style, &layout_opts);
        let fallback_line_h = style.size * 1.35;
        let content_h = if laid.height() > 0 {
            laid.height() as f32
        } else {
            buffer.line_count() as f32 * fallback_line_h
        };
        let (caret_x, caret_y, caret_h) =
            caret_geometry_multiline(&laid, buffer, style, fallback_line_h);

        if cursor_moved && resp.focused {
            if caret_y < st.scroll_y {
                st.scroll_y = caret_y.max(0.0);
            } else if caret_y + caret_h > st.scroll_y + inner_h {
                st.scroll_y = (caret_y + caret_h - inner_h).max(0.0);
            }
        }
        let max_scroll_y = (content_h - inner_h).max(0.0);
        st.scroll_y = st.scroll_y.clamp(0.0, max_scroll_y);

        let sel = buffer.selection();
        let sel_rects: Vec<RectF> = if resp.focused && enabled && !sel.is_empty() {
            let rects = laid.selection(sel.range());
            if !rects.is_empty() {
                rects
                    .into_iter()
                    .map(|(x, y, w, h)| {
                        RectF::new(
                            inner_rect.x + x as f32,
                            inner_rect.y + y as f32 - st.scroll_y,
                            (w as f32).max(2.0),
                            (h as f32).max(fallback_line_h),
                        )
                    })
                    .collect()
            } else {
                fallback_selection_rects(buffer, sel, inner_rect, st.scroll_y, style)
            }
        } else {
            Vec::new()
        };

        let show_caret = resp.focused
            && enabled
            && caret_visible(now_ms, st.last_activity_ms, self.theme_ctx().reduce_motion);
        if resp.focused && enabled && !self.theme_ctx().reduce_motion {
            self.request_repaint_after(Duration::from_millis(CARET_BLINK_MS));
        }

        let scroll_y = st.scroll_y;
        *self
            .state_mut()
            .get_or_insert_with(id, TextAreaState::default) = st;

        let bg = if enabled {
            colors.surface3
        } else {
            colors.surface2
        };
        let border = if !enabled {
            colors.line
        } else if resp.focused {
            colors.accent
        } else {
            colors.line_strong
        };

        {
            let mut p = self.painter();
            p.fill_round_rect(rect, metrics.radius_control, bg);
            p.stroke_round_rect(rect, metrics.radius_control, metrics.line, border);
            p.with_clip(rect.inset(metrics.line), |cp| {
                for sr in sel_rects {
                    cp.fill_round_rect(sr, 2.0, colors.text_selection);
                }
                cp.text_layout(
                    Point::new(inner_rect.x, inner_rect.y - scroll_y),
                    buffer.as_str(),
                    style,
                    &layout_opts,
                );
                if show_caret {
                    cp.fill_rect(
                        RectF::new(
                            inner_rect.x + caret_x,
                            inner_rect.y + caret_y - scroll_y,
                            1.5,
                            caret_h.max(12.0),
                        ),
                        colors.accent,
                    );
                }
            });

            if max_scroll_y > 0.0 {
                let track_h = (rect.h - pad * 2.0).max(16.0);
                let thumb_h = ((inner_h / content_h.max(1.0)) * track_h)
                    .max(metrics.scrollbar_min_thumb)
                    .min(track_h);
                let frac = (scroll_y / max_scroll_y).clamp(0.0, 1.0);
                let thumb_y = rect.y + pad + (track_h - thumb_h) * frac;
                let thumb_rect = RectF::new(
                    rect.right() - metrics.scrollbar_width + 2.0,
                    thumb_y,
                    (metrics.scrollbar_width - 4.0).max(4.0),
                    thumb_h,
                );
                p.fill_round_rect(thumb_rect, thumb_rect.w * 0.5, colors.scrollbar_thumb);
            }
        }

        if resp.keyboard_focused {
            draw_focus_ring(self, rect, metrics.radius_control);
        }
        resp
    }
}

fn key_pressed_mods(
    input: &InputState,
    code: u16,
    allow_repeat: bool,
) -> Option<fe_display::Modifiers> {
    input
        .keys
        .iter()
        .find(|k| {
            k.navigation_code() == code
                && if allow_repeat {
                    k.is_pressed_or_repeat()
                } else {
                    k.is_pressed()
                }
        })
        .map(|k| k.modifiers)
}

pub(crate) fn ctrl_shortcut_key(input: &InputState, code: u16, ch: char, shift: bool) -> bool {
    let target = ch.to_ascii_lowercase();
    input.keys.iter().any(|k| {
        k.is_pressed_or_repeat()
            && k.modifiers.ctrl
            && !k.modifiers.alt
            && !k.modifiers.meta
            && k.modifiers.shift == shift
            && (k.code == code || k.symbol.is_some_and(|s| s.to_ascii_lowercase() == target))
    })
}

pub(crate) fn measure_caret_x(
    fonts: &FontSet,
    text: &str,
    style: TextStyle,
    byte_idx: usize,
) -> f32 {
    if text.is_empty() || byte_idx == 0 {
        return 0.0;
    }
    let idx = clamp_boundary(text, byte_idx);
    let laid = layout_text(fonts, text, style, &LayoutOptions::default());
    if laid.width() > 0.0 {
        laid.caret(idx).x
    } else {
        text[..idx].chars().count() as f32 * style.size * 0.56
    }
}

pub(crate) fn measure_hit_test_x(
    fonts: &FontSet,
    text: &str,
    style: TextStyle,
    local_x: f32,
) -> usize {
    if text.is_empty() || local_x <= 0.0 {
        return 0;
    }
    let laid = layout_text(fonts, text, style, &LayoutOptions::default());
    if laid.width() > 0.0 {
        clamp_boundary(text, laid.hit_test(local_x, 0))
    } else {
        let char_w = (style.size * 0.56).max(1.0);
        let char_idx = ((local_x / char_w) + 0.5) as usize;
        char_index_to_byte(text, char_idx)
    }
}

pub(crate) fn word_range_at(text: &str, byte_idx: usize) -> (usize, usize) {
    if text.is_empty() {
        return (0, 0);
    }
    let idx = clamp_boundary(text, byte_idx);
    let mut start = idx;
    let mut end = idx;

    let probe = if idx < text.len() {
        text[idx..].chars().next()
    } else {
        text[..idx].chars().next_back()
    };
    let Some(pivot) = probe else {
        return (idx, idx);
    };
    let want_word = is_word_char(pivot);

    while start > 0 {
        let prev = prev_boundary(text, start);
        let ch = text[prev..start].chars().next().unwrap_or(' ');
        if is_word_char(ch) != want_word {
            break;
        }
        start = prev;
    }
    while end < text.len() {
        let next = next_boundary(text, end);
        let ch = text[end..next].chars().next().unwrap_or(' ');
        if is_word_char(ch) != want_word {
            break;
        }
        end = next;
    }
    (start, end)
}

fn line_range_at(text: &str, byte_idx: usize) -> (usize, usize) {
    let idx = clamp_boundary(text, byte_idx);
    let start = text[..idx].rfind('\n').map_or(0, |i| i + 1);
    let end = text[idx..].find('\n').map_or(text.len(), |i| idx + i);
    (start, end)
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn clamp_boundary(text: &str, byte_idx: usize) -> usize {
    let mut idx = byte_idx.min(text.len());
    while idx > 0 && !text.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn prev_boundary(text: &str, byte_idx: usize) -> usize {
    if byte_idx == 0 {
        return 0;
    }
    let mut idx = byte_idx.min(text.len()) - 1;
    while idx > 0 && !text.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn next_boundary(text: &str, byte_idx: usize) -> usize {
    let len = text.len();
    if byte_idx >= len {
        return len;
    }
    let mut idx = byte_idx + 1;
    while idx < len && !text.is_char_boundary(idx) {
        idx += 1;
    }
    idx
}

fn char_index_to_byte(text: &str, char_idx: usize) -> usize {
    text.char_indices()
        .nth(char_idx)
        .map_or(text.len(), |(b, _)| b)
}

fn build_display_string(real: &str, masked: bool) -> String {
    if !masked {
        return real.to_string();
    }
    let count = real.chars().count();
    let mut out = String::with_capacity(count * PASSWORD_MASK_CHAR.len_utf8());
    for _ in 0..count {
        out.push(PASSWORD_MASK_CHAR);
    }
    out
}

fn map_real_to_display_offset(real: &str, real_byte: usize, masked: bool) -> usize {
    let clamped = clamp_boundary(real, real_byte);
    if !masked {
        return clamped;
    }
    let chars_before = real[..clamped].chars().count();
    chars_before * PASSWORD_MASK_CHAR.len_utf8()
}

fn map_display_to_real_offset(real: &str, display_byte: usize, masked: bool) -> usize {
    if !masked {
        return clamp_boundary(real, display_byte);
    }
    let step = PASSWORD_MASK_CHAR.len_utf8();
    let char_idx = display_byte / step;
    char_index_to_byte(real, char_idx)
}

fn sanitize_single_line(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push(' ');
            }
            '\n' | '\t' => out.push(' '),
            ch if !ch.is_control() => out.push(ch),
            _ => {}
        }
    }
    out
}

fn normalize_multiline(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
        } else if ch == '\n' || ch == '\t' || !ch.is_control() {
            out.push(ch);
        }
    }
    out
}

fn caret_visible(now_ms: u64, last_activity_ms: u64, reduce_motion: bool) -> bool {
    if reduce_motion {
        return true;
    }
    let since = now_ms.saturating_sub(last_activity_ms);
    if since < CARET_BLINK_MS {
        return true;
    }
    ((since / CARET_BLINK_MS) % 2) == 0
}

fn hit_test_multiline(
    fonts: &FontSet,
    text: &str,
    style: TextStyle,
    opts: &LayoutOptions,
    local_x: f32,
    local_y: f32,
) -> usize {
    if text.is_empty() {
        return 0;
    }
    let laid = layout_text(fonts, text, style, opts);
    if laid.height() > 0 && !laid.lines().is_empty() {
        clamp_boundary(text, laid.hit_test(local_x, local_y as i32))
    } else {
        let line_h = (style.size * 1.35).max(1.0);
        let target_line = (local_y / line_h).max(0.0) as usize;
        let char_w = (style.size * 0.56).max(1.0);
        let col = ((local_x / char_w) + 0.5) as usize;
        offset_for_line_col(text, target_line, col)
    }
}

fn caret_geometry_multiline(
    laid: &fe_font::Layout,
    buffer: &EditBuffer,
    style: TextStyle,
    fallback_line_h: f32,
) -> (f32, f32, f32) {
    if laid.height() > 0 && !laid.lines().is_empty() {
        let c = laid.caret(buffer.cursor());
        (c.x, c.top as f32, (c.height as f32).max(fallback_line_h))
    } else {
        let pos = buffer.cursor_pos();
        let x = pos.column as f32 * style.size * 0.56;
        let y = pos.line as f32 * fallback_line_h;
        (x, y, fallback_line_h)
    }
}

fn move_vertical_multiline(
    fonts: &FontSet,
    buffer: &mut EditBuffer,
    style: TextStyle,
    opts: &LayoutOptions,
    line_delta: isize,
    extend: bool,
    preferred_x: &mut Option<f32>,
) {
    let text = buffer.as_str();
    let laid = layout_text(fonts, text, style, opts);
    if laid.height() > 0 && !laid.lines().is_empty() {
        let c = laid.caret(buffer.cursor());
        let target_x = *preferred_x.get_or_insert(c.x);
        let line_h = (c.height as i32).max((style.size * 1.35) as i32).max(1);
        let target_y = c.top + line_delta as i32 * line_h + line_h / 2;
        if target_y < 0 {
            buffer.set_cursor(0, extend);
        } else if target_y > laid.height() {
            buffer.set_cursor(text.len(), extend);
        } else {
            let next = clamp_boundary(text, laid.hit_test(target_x, target_y));
            buffer.set_cursor(next, extend);
        }
    } else {
        let pos = buffer.cursor_pos();
        let target_col = (*preferred_x.get_or_insert(pos.column as f32)) as usize;
        let max_line = buffer.line_count().saturating_sub(1);
        let next_line = (pos.line as isize + line_delta).clamp(0, max_line as isize) as usize;
        let next = offset_for_line_col(text, next_line, target_col);
        buffer.set_cursor(next, extend);
    }
}

fn offset_for_line_col(text: &str, target_line: usize, target_col: usize) -> usize {
    let mut byte_offset = 0usize;
    for (line_idx, line) in text.split('\n').enumerate() {
        if line_idx == target_line {
            return byte_offset + char_index_to_byte(line, target_col);
        }
        byte_offset += line.len() + 1;
    }
    text.len()
}

fn fallback_selection_rects(
    buffer: &EditBuffer,
    sel: Selection,
    inner_rect: RectF,
    scroll_y: f32,
    style: TextStyle,
) -> Vec<RectF> {
    let mut out = Vec::new();
    let line_h = style.size * 1.35;
    let char_w = style.size * 0.56;
    let mut byte_offset = 0usize;
    for (line_idx, line) in buffer.as_str().split('\n').enumerate() {
        let line_start = byte_offset;
        let line_end = byte_offset + line.len();
        if sel.end() > line_start && sel.start() < line_end {
            let a = sel.start().max(line_start) - line_start;
            let b = sel.end().min(line_end) - line_start;
            let x0 = line[..a].chars().count() as f32 * char_w;
            let x1 = line[..b].chars().count() as f32 * char_w;
            out.push(RectF::new(
                inner_rect.x + x0,
                inner_rect.y + line_idx as f32 * line_h - scroll_y,
                (x1 - x0).max(2.0),
                line_h,
            ));
        }
        byte_offset = line_end + 1;
    }
    out
}

fn format_clear_label(label: &str) -> String {
    let mut out = String::from("Clear ");
    out.push_str(label);
    out
}

fn format_reveal_label(label: &str) -> String {
    let mut out = String::from("Toggle ");
    out.push_str(label);
    out.push_str(" visibility");
    out
}
