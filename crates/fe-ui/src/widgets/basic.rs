//! Core interactive controls, labels, buttons, toggles, sliders, tabs, and chrome.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::time::Duration;

use fe_abi::input::{
    KEY_BACKSPACE, KEY_C, KEY_DELETE, KEY_DOWN, KEY_END, KEY_ENTER, KEY_ESC, KEY_HOME, KEY_KPENTER,
    KEY_LEFT, KEY_PAGEDOWN, KEY_PAGEUP, KEY_RIGHT, KEY_UP,
};
use fe_display::PointerShape;
use fe_font::{Align, Ellipsis, LayoutOptions, Run, Wrap, layout as layout_runs, layout_text};
use fe_gfx::{Color, Point, RectF};
use fe_theme::{ThemeId, motion};

use crate::context::{PopupSpec, Ui};
use crate::event::Response;
use crate::geom::{Direction, Edges, Size, floor_f32};
use crate::layout::StackLayout;
use crate::text::{EditBuffer, Selection};

use super::menus::draw_popup_menu_with_options;
use super::text_edit::{ctrl_shortcut_key, measure_caret_x, measure_hit_test_x, word_range_at};
use super::{
    BadgeTone, ButtonStyle, LabelStyle, MenuItem, ToastKind, draw_focus_ring, resolve_label_style,
    tint_color,
};

#[derive(Clone, Copy, Debug)]
struct ToggleAnim {
    target: bool,
    start_pos: f32,
    pos: f32,
    start_ms: u64,
}

#[derive(Clone, Debug)]
struct NumberFieldState {
    buffer: EditBuffer,
    last_value_bits: u64,
    pre_edit_value: f64,
    editing: bool,
}

#[derive(Clone, Copy, Debug, Default)]
struct SelectableLabelState {
    selection: Selection,
}

impl Ui<'_> {
    /// Draws a single-line body text label.
    pub fn label(&mut self, text: &str) -> Response {
        self.label_styled(text, LabelStyle::Body)
    }

    /// Draws a text label with a semantic [`LabelStyle`].
    pub fn label_styled(&mut self, text: &str, style_kind: LabelStyle) -> Response {
        let style = resolve_label_style(self, style_kind);
        let measured = self.measure_text(text, style);
        let rect = self.allocate(measured);
        let id = self.make_id(("label", text));
        self.record_widget(id, "label", text, rect);
        self.painter().text(Point::new(rect.x, rect.y), text, style);
        Response::new(id, rect)
    }

    /// Draws a word-wrapped multi-line label constrained to the current container width.
    pub fn label_wrapped(&mut self, text: &str, style_kind: LabelStyle) -> Response {
        let style = resolve_label_style(self, style_kind);
        let max_w = self.available_size().w.max(40.0);
        let opts = LayoutOptions {
            max_width: Some(max_w),
            wrap: Wrap::Word,
            ..LayoutOptions::default()
        };
        let layout = layout_text(self.font_set(), text, style, &opts);
        let h = if layout.height() > 0 {
            layout.height() as f32
        } else {
            let line_h = style.size * 1.35;
            let chars_per_line = (max_w / (style.size * 0.56).max(1.0)).max(1.0);
            let lines = text
                .split('\n')
                .map(|l| {
                    let count = l.chars().count().max(1) as f32;
                    (floor_f32((count - 1.0) / chars_per_line) as usize) + 1
                })
                .sum::<usize>()
                .max(1);
            lines as f32 * line_h
        };
        let w = if layout.width() > 0.0 {
            layout.width().min(max_w)
        } else {
            max_w
        };
        let rect = self.allocate(Size::new(w, h));
        let id = self.make_id(("label_wrapped", text));
        self.record_widget(id, "label", text, rect);
        self.painter()
            .text_layout(Point::new(rect.x, rect.y), text, style, &opts);
        Response::new(id, rect)
    }

    /// Draws a single-line label truncated with a trailing ellipsis at `max_width`.
    pub fn label_ellipsis(
        &mut self,
        text: &str,
        style_kind: LabelStyle,
        max_width: f32,
    ) -> Response {
        let style = resolve_label_style(self, style_kind);
        let max_w = max_width.max(16.0).min(self.available_size().w.max(16.0));
        let measured = self.measure_text(text, style);
        let rect = self.allocate(Size::new(measured.w.min(max_w), measured.h));
        let id = self.make_id(("label_ellipsis", text));
        let resp = self.interact(id, rect, false);
        self.record_widget(id, "label", text, rect);
        let opts = LayoutOptions {
            max_width: Some(rect.w),
            ellipsis: Ellipsis::End,
            align: Align::Left,
            wrap: Wrap::None,
            ..LayoutOptions::default()
        };
        self.painter()
            .text_layout(Point::new(rect.x, rect.y), text, style, &opts);
        resp
    }

    /// Draws a rich label composed of styled inline text runs.
    pub fn label_rich(&mut self, runs: &[(&str, LabelStyle)]) -> Response {
        let styled_runs: Vec<(&str, fe_font::TextStyle)> = runs
            .iter()
            .map(|(txt, kind)| (*txt, resolve_label_style(self, *kind)))
            .collect();
        let font_runs: Vec<Run<'_>> = styled_runs
            .iter()
            .map(|(txt, st)| Run {
                text: txt,
                style: *st,
            })
            .collect();
        let full_text: String = runs.iter().map(|(t, _)| *t).collect();
        let laid = layout_runs(self.font_set(), &font_runs, &LayoutOptions::default());
        let total_w = if laid.width() > 0.0 {
            laid.width()
        } else {
            styled_runs
                .iter()
                .map(|(t, s)| self.measure_text(t, *s).w)
                .sum()
        };
        let total_h = if laid.height() > 0 {
            laid.height() as f32
        } else {
            styled_runs
                .iter()
                .map(|(_, s)| s.size * 1.35)
                .fold(16.0_f32, f32::max)
        };
        let rect = self.allocate(Size::new(total_w, total_h));
        let id = self.make_id(("label_rich", full_text.as_str()));
        self.record_widget(id, "label", full_text, rect);

        let mut x = rect.x;
        for (txt, st) in styled_runs {
            let m = self.measure_text(txt, st);
            let y = rect.y + (rect.h - m.h).max(0.0) * 0.5;
            self.painter().text(Point::new(x, y), txt, st);
            x += m.w;
        }
        Response::new(id, rect)
    }

    /// Draws a selectable read-only label supporting mouse drag selection and Ctrl+C copy.
    pub fn label_selectable(&mut self, text: &str, style_kind: LabelStyle) -> Response {
        let style = resolve_label_style(self, style_kind);
        let colors = *self.colors();
        let metrics = *self.metrics();
        let measured = self.measure_text(text, style);
        let rect = self.allocate(Size::new(measured.w.max(8.0), measured.h.max(16.0)));
        let id = self.make_id(("label_selectable", text));
        let resp = self.interact(id, rect, true);
        self.record_widget(id, "label", text, rect);

        if resp.hovered && self.is_enabled() {
            self.set_pointer(PointerShape::Text);
        }

        let mut sel = self
            .state()
            .get::<SelectableLabelState>(id)
            .map_or(Selection::collapsed(0), |s| s.selection);
        sel.anchor = clamp_utf8(text, sel.anchor);
        sel.cursor = clamp_utf8(text, sel.cursor);

        if self.is_enabled() {
            if resp.hovered
                && self.input().pointer.primary_pressed()
                && let Some(pos) = self.input().pointer.pos
            {
                let idx = measure_hit_test_x(self.font_set(), text, style, pos.x - rect.x);
                if self.input().pointer.clicks >= 3 {
                    sel = Selection {
                        anchor: 0,
                        cursor: text.len(),
                    };
                } else if self.input().pointer.clicks == 2 {
                    let (a, b) = word_range_at(text, idx);
                    sel = Selection {
                        anchor: a,
                        cursor: b,
                    };
                } else if self.input().modifiers.shift {
                    sel.cursor = idx;
                } else {
                    sel = Selection::collapsed(idx);
                }
                self.request_repaint();
            } else if resp.dragged
                && let Some(pos) = self.input().pointer.pos
            {
                let idx = measure_hit_test_x(self.font_set(), text, style, pos.x - rect.x);
                sel.cursor = idx;
                self.request_repaint();
            }

            if resp.focused {
                if ctrl_shortcut_key(self.input(), fe_abi::input::KEY_A, 'a', false) {
                    sel = Selection {
                        anchor: 0,
                        cursor: text.len(),
                    };
                    self.request_repaint();
                }
                if ctrl_shortcut_key(self.input(), KEY_C, 'c', false) && !sel.is_empty() {
                    let chosen = &text[sel.range()];
                    self.set_clipboard(chosen);
                }
            }
        }

        *self
            .state_mut()
            .get_or_insert_with(id, SelectableLabelState::default) =
            SelectableLabelState { selection: sel };

        if !sel.is_empty() {
            let x0 = rect.x + measure_caret_x(self.font_set(), text, style, sel.start());
            let x1 = rect.x + measure_caret_x(self.font_set(), text, style, sel.end());
            self.painter().fill_round_rect(
                RectF::new(x0, rect.y, (x1 - x0).max(2.0), rect.h),
                2.0,
                colors.text_selection,
            );
        }
        self.painter().text(Point::new(rect.x, rect.y), text, style);
        if resp.keyboard_focused {
            draw_focus_ring(self, rect, metrics.radius_small);
        }
        resp
    }

    /// Draws a page heading (28 px semibold).
    pub fn heading(&mut self, text: &str) -> Response {
        self.label_styled(text, LabelStyle::PageTitle)
    }

    /// Draws a section title (20 px semibold).
    pub fn section_title(&mut self, text: &str) -> Response {
        self.label_styled(text, LabelStyle::SectionTitle)
    }

    /// Draws a small caption (11 px muted).
    pub fn caption(&mut self, text: &str) -> Response {
        self.label_styled(text, LabelStyle::Caption)
    }

    /// Draws a standard button and returns its interaction [`Response`].
    pub fn button(&mut self, label: &str) -> Response {
        self.button_styled(label, ButtonStyle::Normal)
    }

    /// Draws an accent-filled primary button.
    pub fn primary_button(&mut self, label: &str) -> Response {
        self.button_styled(label, ButtonStyle::Primary)
    }

    /// Draws a destructive danger button.
    pub fn danger_button(&mut self, label: &str) -> Response {
        self.button_styled(label, ButtonStyle::Danger)
    }

    /// Draws a flat borderless button.
    pub fn flat_button(&mut self, label: &str) -> Response {
        self.button_styled(label, ButtonStyle::Flat)
    }

    /// Draws a button with explicit [`ButtonStyle`].
    pub fn button_styled(&mut self, label: &str, variant: ButtonStyle) -> Response {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let enabled = self.is_enabled();
        let text_style = self.fonts().label;
        let measured = self.measure_text(label, text_style);
        let min_w = if variant == ButtonStyle::Icon {
            metrics.control_height
        } else {
            metrics.control_height * 2.0
        };
        let width = (measured.w + metrics.space_3 * 2.0).max(min_w);
        let rect = self.allocate(Size::new(width, metrics.control_height));
        let id = self.make_id(("button", label));
        let resp = self.interact(id, rect, true);
        self.record_widget(id, "button", label, rect);

        if resp.hovered && enabled {
            self.set_pointer(PointerShape::Hand);
        }

        let (bg, border, fg) = if !enabled {
            match variant {
                ButtonStyle::Flat | ButtonStyle::Icon => (Color::TRANSPARENT, None, colors.text3),
                ButtonStyle::Primary | ButtonStyle::Danger | ButtonStyle::Normal => {
                    (colors.surface2, Some(colors.line), colors.text3)
                }
            }
        } else {
            match variant {
                ButtonStyle::Primary => {
                    let bg = if resp.pressed {
                        colors.accent_pressed
                    } else if resp.hovered {
                        colors.accent_hover
                    } else {
                        colors.accent
                    };
                    (bg, None, colors.on_accent)
                }
                ButtonStyle::Danger => {
                    let bg = if resp.pressed {
                        tint_color(colors.danger, Color::BLACK, 0.22)
                    } else if resp.hovered {
                        tint_color(colors.danger, Color::WHITE, 0.12)
                    } else {
                        colors.danger
                    };
                    (bg, None, colors.on_danger)
                }
                ButtonStyle::Flat => {
                    let bg = if resp.pressed {
                        colors.pressed
                    } else if resp.hovered {
                        colors.hover
                    } else {
                        Color::TRANSPARENT
                    };
                    (bg, None, colors.text)
                }
                ButtonStyle::Normal | ButtonStyle::Icon => {
                    let bg = if resp.pressed {
                        colors.pressed
                    } else if resp.hovered {
                        colors.hover
                    } else {
                        colors.surface2
                    };
                    let stroke = if resp.hovered || resp.focused {
                        colors.line_strong
                    } else {
                        colors.line
                    };
                    (bg, Some(stroke), colors.text)
                }
            }
        };

        let mut p = self.painter();
        if bg != Color::TRANSPARENT {
            p.fill_round_rect(rect, metrics.radius_control, bg);
        }
        if let Some(stroke) = border {
            p.stroke_round_rect(rect, metrics.radius_control, metrics.line, stroke);
        }
        let tx = rect.x + (rect.w - measured.w).max(0.0) * 0.5;
        let ty = rect.y + (rect.h - measured.h).max(0.0) * 0.5;
        p.text(
            Point::new(tx, ty),
            label,
            text_style.color(fg.premultiplied()),
        );
        if resp.keyboard_focused {
            draw_focus_ring(self, rect, metrics.radius_control);
        }
        resp
    }

    /// Draws an icon-only button with an accessible label and automatic hover tooltip.
    pub fn icon_button(&mut self, icon_name: &str, tooltip: &str) -> Response {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let enabled = self.is_enabled();
        let rect = self.allocate(Size::splat(metrics.control_height));
        let id = self.make_id(("icon_button", icon_name, tooltip));
        let resp = self.interact(id, rect, true);
        self.record_widget(id, "icon_button", tooltip, rect);

        if resp.hovered && enabled {
            self.set_pointer(PointerShape::Hand);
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
        let icon_side = metrics.icon_small;
        let icon_rect = RectF::new(
            rect.x + (rect.w - icon_side) * 0.5,
            rect.y + (rect.h - icon_side) * 0.5,
            icon_side,
            icon_side,
        );
        {
            let mut p = self.painter();
            if bg != Color::TRANSPARENT {
                p.fill_round_rect(rect, metrics.radius_control, bg);
            }
            p.icon(icon_name, icon_rect, fg);
        }
        if resp.keyboard_focused {
            draw_focus_ring(self, rect, metrics.radius_control);
        }
        if resp.hovered && enabled && !tooltip.is_empty() {
            self.tooltip(&resp, tooltip);
        }
        resp
    }

    /// Draws a button with a trailing chevron that opens a floating menu of `items`.
    pub fn button_with_menu(&mut self, label: &str, items: &[MenuItem]) -> Option<usize> {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let enabled = self.is_enabled();
        let text_style = self.fonts().label;
        let measured = self.measure_text(label, text_style);
        let width =
            (measured.w + metrics.space_3 * 2.0 + metrics.icon_small + metrics.space_1).max(80.0);
        let rect = self.allocate(Size::new(width, metrics.control_height));
        let id = self.make_id(("button_menu", label));
        let open_id = id.with_str("open");
        let popup_id = id.with_str("popup");
        let resp = self.interact(id, rect, true);
        self.record_widget(id, "button_menu", label, rect);

        if resp.hovered && enabled {
            self.set_pointer(PointerShape::Hand);
        }

        let mut open = self.state().get::<bool>(open_id).copied().unwrap_or(false);
        let mut opened_this_frame = false;
        if resp.clicked && enabled {
            open = !open;
            opened_this_frame = open;
            if !open {
                self.state_mut().remove(popup_id);
            }
            self.request_repaint();
        }

        let bg = if !enabled {
            colors.surface2
        } else if resp.pressed || open {
            colors.pressed
        } else if resp.hovered {
            colors.hover
        } else {
            colors.surface2
        };
        let fg = if enabled { colors.text } else { colors.text3 };
        let stroke = if !enabled {
            colors.line
        } else if open || resp.focused {
            colors.accent
        } else {
            colors.line_strong
        };
        {
            let mut p = self.painter();
            p.fill_round_rect(rect, metrics.radius_control, bg);
            p.stroke_round_rect(rect, metrics.radius_control, metrics.line, stroke);
            let ty = rect.y + (rect.h - measured.h).max(0.0) * 0.5;
            p.text(
                Point::new(rect.x + metrics.space_3, ty),
                label,
                text_style.color(fg.premultiplied()),
            );
            let icon_rect = RectF::new(
                rect.right() - metrics.space_2 - metrics.icon_small,
                rect.y + (rect.h - metrics.icon_small) * 0.5,
                metrics.icon_small,
                metrics.icon_small,
            );
            p.icon("chevron-down", icon_rect, fg);
        }
        if resp.keyboard_focused {
            draw_focus_ring(self, rect, metrics.radius_control);
        }

        let mut chosen = None;
        if open && enabled {
            if opened_this_frame {
                self.state_mut().remove(popup_id);
            }
            if let Some(idx) = draw_popup_menu_with_options(
                self,
                popup_id,
                rect,
                items,
                &mut open,
                opened_this_frame,
            ) {
                chosen = Some(idx);
                open = false;
            }
            if !open {
                self.state_mut().remove(popup_id);
            }
        }
        *self.state_mut().get_or_insert_with(open_id, || false) = open;
        chosen
    }

    /// Draws a check box with label and toggles `checked` when activated.
    pub fn checkbox(&mut self, label: &str, checked: &mut bool) -> Response {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let enabled = self.is_enabled();
        let style = resolve_label_style(self, LabelStyle::Body);
        let measured = self.measure_text(label, style);
        let width = metrics.check_size + metrics.space_2 + measured.w;
        let rect = self.allocate(Size::new(width, metrics.control_height));
        let id = self.make_id(("checkbox", label));
        let mut resp = self.interact(id, rect, true);
        if resp.clicked && enabled {
            *checked = !*checked;
            resp.changed = true;
            self.request_repaint();
        }
        if resp.hovered && enabled {
            self.set_pointer(PointerShape::Hand);
        }
        self.record_widget(id, "checkbox", label, rect);

        let box_rect = RectF::new(
            rect.x,
            rect.y + (rect.h - metrics.check_size) * 0.5,
            metrics.check_size,
            metrics.check_size,
        );
        {
            let mut p = self.painter();
            if *checked {
                let fill = if !enabled {
                    colors.surface3
                } else if resp.pressed {
                    colors.accent_pressed
                } else if resp.hovered {
                    colors.accent_hover
                } else {
                    colors.accent
                };
                let mark = if enabled {
                    colors.on_accent
                } else {
                    colors.text3
                };
                p.fill_round_rect(box_rect, metrics.radius_small, fill);
                p.icon("check", box_rect.inset(2.0), mark);
            } else {
                let fill = if !enabled {
                    colors.surface2
                } else if resp.pressed {
                    colors.pressed
                } else if resp.hovered {
                    colors.hover
                } else {
                    colors.surface3
                };
                let stroke = if !enabled {
                    colors.line
                } else if resp.hovered || resp.focused {
                    colors.accent
                } else {
                    colors.line_strong
                };
                p.fill_round_rect(box_rect, metrics.radius_small, fill);
                p.stroke_round_rect(box_rect, metrics.radius_small, metrics.line, stroke);
            }
            p.text(
                Point::new(
                    box_rect.right() + metrics.space_2,
                    rect.y + (rect.h - measured.h) * 0.5,
                ),
                label,
                style,
            );
        }
        if resp.keyboard_focused {
            draw_focus_ring(self, box_rect, metrics.radius_small);
        }
        resp
    }

    /// Draws a pill-shaped toggle switch with label and toggles `on` when activated.
    pub fn toggle(&mut self, label: &str, on: &mut bool) -> Response {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let enabled = self.is_enabled();
        let style = resolve_label_style(self, LabelStyle::Body);
        let measured = self.measure_text(label, style);
        let width = metrics.switch_width + metrics.space_2 + measured.w;
        let rect = self.allocate(Size::new(width, metrics.control_height));
        let id = self.make_id(("toggle", label));
        let mut resp = self.interact(id, rect, true);
        if resp.clicked && enabled {
            *on = !*on;
            resp.changed = true;
            self.request_repaint();
        }
        if resp.hovered && enabled {
            self.set_pointer(PointerShape::Hand);
        }
        self.record_widget(id, "toggle", label, rect);

        let now_ms = self.input().elapsed.as_millis() as u64;
        let dur_ms = self.theme_ctx().motion_ms(motion::FAST_MS) as u64;
        let target_pos = if *on { 1.0 } else { 0.0 };
        let anim = self.state_mut().get_or_insert_with(id, || ToggleAnim {
            target: *on,
            start_pos: target_pos,
            pos: target_pos,
            start_ms: now_ms,
        });
        if anim.target != *on {
            anim.target = *on;
            anim.start_pos = anim.pos;
            anim.start_ms = now_ms;
        }
        let pos = if dur_ms == 0 || (anim.pos - target_pos).abs() < 0.001 {
            anim.pos = target_pos;
            target_pos
        } else {
            let elapsed = now_ms.saturating_sub(anim.start_ms);
            let t = (elapsed as f32 / dur_ms as f32).clamp(0.0, 1.0);
            let eased = motion::ease_out(t);
            anim.pos = anim.start_pos + (target_pos - anim.start_pos) * eased;
            let p_now = anim.pos;
            if t < 1.0 {
                self.request_repaint_after(Duration::from_millis(16));
            }
            p_now
        };

        let track = RectF::new(
            rect.x,
            rect.y + (rect.h - metrics.switch_height) * 0.5,
            metrics.switch_width,
            metrics.switch_height,
        );
        let radius = metrics.switch_height * 0.5;
        let knob_r = (metrics.switch_height - 4.0) * 0.5;
        let min_cx = track.x + radius;
        let max_cx = track.right() - radius;
        let knob_cx = min_cx + (max_cx - min_cx) * pos;
        let track_color = if !enabled {
            colors.surface2
        } else if *on {
            if resp.pressed {
                colors.accent_pressed
            } else if resp.hovered {
                colors.accent_hover
            } else {
                colors.accent
            }
        } else if resp.pressed {
            colors.pressed
        } else if resp.hovered {
            colors.hover
        } else {
            colors.surface3
        };
        let knob_color = if !enabled {
            colors.text3
        } else if *on {
            colors.on_accent
        } else {
            colors.text
        };

        {
            let mut p = self.painter();
            p.fill_round_rect(track, radius, track_color);
            if !*on || !enabled {
                p.stroke_round_rect(track, radius, metrics.line, colors.line_strong);
            }
            p.fill_circle(Point::new(knob_cx, track.y + radius), knob_r, knob_color);
            p.text(
                Point::new(
                    track.right() + metrics.space_2,
                    rect.y + (rect.h - measured.h) * 0.5,
                ),
                label,
                style,
            );
        }
        if resp.keyboard_focused {
            draw_focus_ring(self, track, radius);
        }
        resp
    }

    /// Draws a radio option button that selects `selected = true` when clicked.
    pub fn radio(&mut self, label: &str, selected: bool) -> Response {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let enabled = self.is_enabled();
        let style = resolve_label_style(self, LabelStyle::Body);
        let measured = self.measure_text(label, style);
        let width = metrics.check_size + metrics.space_2 + measured.w;
        let rect = self.allocate(Size::new(width, metrics.control_height));
        let id = self.make_id(("radio", label));
        let mut resp = self.interact(id, rect, true);
        if resp.clicked && enabled && !selected {
            resp.changed = true;
            self.request_repaint();
        }
        if resp.hovered && enabled {
            self.set_pointer(PointerShape::Hand);
        }
        self.record_widget(id, "radio", label, rect);

        let r = metrics.check_size * 0.5;
        let circle_rect = RectF::new(
            rect.x,
            rect.y + (rect.h - metrics.check_size) * 0.5,
            metrics.check_size,
            metrics.check_size,
        );
        let center = circle_rect.center();
        let fill = if !enabled {
            colors.surface2
        } else if resp.pressed {
            colors.pressed
        } else if resp.hovered {
            colors.hover
        } else {
            colors.surface3
        };
        let ring = if !enabled {
            colors.line
        } else if selected || resp.hovered || resp.focused {
            colors.accent
        } else {
            colors.line_strong
        };
        {
            let mut p = self.painter();
            p.fill_circle(center, r, fill);
            p.stroke_circle(center, r, metrics.line, ring);
            if selected {
                p.fill_circle(
                    center,
                    r * 0.48,
                    if enabled { colors.accent } else { colors.text3 },
                );
            }
            p.text(
                Point::new(
                    rect.x + metrics.check_size + metrics.space_2,
                    rect.y + (rect.h - measured.h) * 0.5,
                ),
                label,
                style,
            );
        }
        if resp.keyboard_focused {
            draw_focus_ring(self, circle_rect, r);
        }
        resp
    }

    /// Draws a horizontal segmented control over `options`, mutating `selected` index.
    pub fn segmented_control(&mut self, options: &[&str], selected: &mut usize) -> Response {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let enabled = self.is_enabled();
        let count = options.len().max(1);
        let label_style = self.fonts().label;
        let max_item_w = options
            .iter()
            .map(|o| self.measure_text(o, label_style).w + metrics.space_4)
            .fold(64.0_f32, f32::max);
        let ideal_w = (max_item_w * count as f32).max(count as f32 * 64.0);
        let avail_w = self.available_size().w.max(64.0);
        let rect = self.allocate(Size::new(ideal_w.min(avail_w), metrics.control_height));
        let root_id = self.make_id(("segmented", options.first().copied().unwrap_or("")));
        let mut combined = Response::new(root_id, rect);
        let seg_w = rect.w / count as f32;

        {
            let mut p = self.painter();
            p.fill_round_rect(rect, metrics.radius_control, colors.surface2);
            p.stroke_round_rect(rect, metrics.radius_control, metrics.line, colors.line);
        }

        let mut focused_idx = None;
        let mut hovered_flags = Vec::with_capacity(options.len());
        for (i, &opt) in options.iter().enumerate() {
            let seg = RectF::new(rect.x + i as f32 * seg_w, rect.y, seg_w, rect.h);
            let seg_id = root_id.with_index(i);
            let mut resp = self.interact(seg_id, seg, true);
            self.record_widget(seg_id, "segment", opt, seg);
            hovered_flags.push(resp.hovered && enabled);
            if resp.hovered && enabled {
                self.set_pointer(PointerShape::Hand);
            }
            if resp.focused {
                focused_idx = Some(i);
            }
            if resp.clicked && enabled && *selected != i {
                *selected = i;
                resp.changed = true;
                self.request_repaint();
            }
            combined = combined.union(&resp);
        }

        if enabled && focused_idx.is_some() && !options.is_empty() {
            let len = options.len();
            let prev = *selected;
            let cur = (*selected).min(len - 1);
            if self.input().key_pressed(KEY_LEFT) {
                *selected = if cur == 0 { len - 1 } else { cur - 1 };
            } else if self.input().key_pressed(KEY_RIGHT) {
                *selected = (cur + 1) % len;
            } else if self.input().key_pressed(KEY_HOME) {
                *selected = 0;
            } else if self.input().key_pressed(KEY_END) {
                *selected = len - 1;
            }
            if *selected != prev {
                let next_id = root_id.with_index(*selected);
                self.state_mut().request_focus(next_id, true);
                combined.changed = true;
                self.request_repaint();
            }
        }

        for (i, &opt) in options.iter().enumerate() {
            let seg = RectF::new(rect.x + i as f32 * seg_w, rect.y, seg_w, rect.h);
            let seg_id = root_id.with_index(i);
            let is_sel = *selected == i;
            let hovered = hovered_flags.get(i).copied().unwrap_or(false);
            let fg = if !enabled {
                colors.text3
            } else if is_sel {
                colors.on_accent
            } else {
                colors.text
            };
            let text_style = label_style.color(fg.premultiplied());
            let m = self.measure_text(opt, text_style);
            {
                let mut p = self.painter();
                if is_sel {
                    let pill = if enabled {
                        colors.accent
                    } else {
                        colors.surface3
                    };
                    p.fill_round_rect(seg.inset(2.0), metrics.radius_small, pill);
                } else if hovered {
                    p.fill_round_rect(seg.inset(2.0), metrics.radius_small, colors.hover);
                }
                let max_text_w = (seg.w - metrics.space_2).max(0.0);
                let tx = seg.x + (seg.w - m.w.min(max_text_w)) * 0.5;
                let ty = seg.y + (seg.h - m.h) * 0.5;
                let opts = LayoutOptions {
                    max_width: Some(max_text_w),
                    ellipsis: Ellipsis::End,
                    align: Align::Left,
                    wrap: Wrap::None,
                    ..LayoutOptions::default()
                };
                p.text_layout(Point::new(tx, ty), opt, text_style, &opts);
            }
            if self.state().is_keyboard_focused(seg_id) {
                draw_focus_ring(self, seg.inset(1.0), metrics.radius_small);
            }
        }
        combined
    }

    /// Draws a horizontal slider over `min..=max` with live value readout and keyboard control.
    pub fn slider(&mut self, label: &str, value: &mut f32, min: f32, max: f32) -> Response {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let enabled = self.is_enabled();
        let width = self.available_size().w.clamp(140.0, 260.0);
        let rect = self.allocate(Size::new(width, metrics.control_height));
        let id = self.make_id(("slider", label));
        let mut resp = self.interact(id, rect, true);
        self.record_widget(id, "slider", label, rect);

        if (resp.hovered || resp.dragged) && enabled {
            self.set_pointer(PointerShape::Hand);
        }

        let lo = min.min(max);
        let hi = max.max(min);
        let range = (hi - lo).max(0.0);
        let readout_w = 44.0_f32;
        let thumb_pad = 7.0_f32;
        let track_x = rect.x + thumb_pad;
        let track_w = (rect.w - readout_w - thumb_pad * 2.0).max(32.0);

        if enabled {
            let pointer_active = resp.pressed
                || resp.dragged
                || (resp.hovered && self.input().pointer.primary_released());
            if pointer_active && let Some(pos) = self.input().pointer.pos {
                let t = ((pos.x - track_x) / track_w).clamp(0.0, 1.0);
                let next = (lo + t * range).clamp(lo, hi);
                if !value.is_finite() || (next - *value).abs() > f32::EPSILON {
                    *value = next;
                    resp.changed = true;
                    self.request_repaint();
                }
            }
            if resp.focused {
                let small_step = range
                    * if self.input().modifiers.shift {
                        0.1
                    } else {
                        0.02
                    };
                let big_step = range * 0.1;
                let base = if value.is_finite() {
                    value.clamp(lo, hi)
                } else {
                    lo
                };
                let mut next = base;
                let mut key_handled = false;
                if self.input().key_pressed_or_repeat(KEY_LEFT)
                    || self.input().key_pressed_or_repeat(KEY_DOWN)
                {
                    next = (base - small_step).clamp(lo, hi);
                    key_handled = true;
                } else if self.input().key_pressed_or_repeat(KEY_RIGHT)
                    || self.input().key_pressed_or_repeat(KEY_UP)
                {
                    next = (base + small_step).clamp(lo, hi);
                    key_handled = true;
                } else if self.input().key_pressed_or_repeat(KEY_PAGEDOWN) {
                    next = (base - big_step).clamp(lo, hi);
                    key_handled = true;
                } else if self.input().key_pressed_or_repeat(KEY_PAGEUP) {
                    next = (base + big_step).clamp(lo, hi);
                    key_handled = true;
                } else if self.input().key_pressed(KEY_HOME) {
                    next = lo;
                    key_handled = true;
                } else if self.input().key_pressed(KEY_END) {
                    next = hi;
                    key_handled = true;
                }
                if key_handled && (!value.is_finite() || (next - *value).abs() > f32::EPSILON) {
                    *value = next;
                    resp.changed = true;
                    self.request_repaint();
                }
            }
        }

        let clamped = if value.is_finite() {
            value.clamp(lo, hi)
        } else {
            lo
        };
        let frac = if range > 0.0 {
            ((clamped - lo) / range).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let cy = rect.y + rect.h * 0.5;
        let track = RectF::new(track_x, cy - 2.0, track_w, 4.0);
        let fill = RectF::new(track_x, cy - 2.0, track_w * frac, 4.0);
        let thumb_cx = track_x + track_w * frac;
        let thumb_r = if resp.pressed || resp.dragged {
            8.0
        } else if resp.hovered && enabled {
            7.5
        } else {
            6.5
        };
        let active_color = if !enabled {
            colors.text3
        } else if resp.pressed {
            colors.accent_pressed
        } else if resp.hovered {
            colors.accent_hover
        } else {
            colors.accent
        };

        let readout = format_slider_value(clamped, range);
        let readout_style = self
            .fonts()
            .caption
            .color(if enabled { colors.text2 } else { colors.text3 }.premultiplied());
        let rm = self.measure_text(&readout, readout_style);

        {
            let mut p = self.painter();
            p.fill_round_rect(track, 2.0, colors.surface3);
            if frac > 0.0 {
                p.fill_round_rect(fill, 2.0, active_color);
            }
            p.fill_circle(Point::new(thumb_cx, cy), thumb_r, active_color);
            if enabled {
                p.stroke_circle(Point::new(thumb_cx, cy), thumb_r, 1.0, colors.surface);
            }
            p.text(
                Point::new(
                    (rect.right() - rm.w).max(track.right() + metrics.space_1),
                    rect.y + (rect.h - rm.h) * 0.5,
                ),
                readout,
                readout_style,
            );
        }
        if resp.keyboard_focused {
            let ring_rect = RectF::new(
                thumb_cx - thumb_r,
                cy - thumb_r,
                thumb_r * 2.0,
                thumb_r * 2.0,
            );
            draw_focus_ring(self, ring_rect, thumb_r);
        }
        resp
    }

    /// Draws a numeric input field with stepper buttons and keyboard stepping clamped to `min..=max`.
    pub fn number_field(&mut self, label: &str, value: &mut f64, min: f64, max: f64) -> Response {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let enabled = self.is_enabled();
        let lo = min.min(max);
        let hi = max.max(min);
        let step = choose_number_step(hi - lo);

        let width = self.available_size().w.clamp(120.0, 220.0);
        let rect = self.allocate(Size::new(width, metrics.control_height));
        let id = self.make_id(("number_field", label));
        let step_w = 24.0_f32;
        let input_rect = RectF::new(rect.x, rect.y, (rect.w - step_w * 2.0).max(48.0), rect.h);
        let dec_rect = RectF::new(input_rect.right(), rect.y, step_w, rect.h);
        let inc_rect = RectF::new(dec_rect.right(), rect.y, step_w, rect.h);

        let mut resp = self.interact(id, input_rect, true);
        let dec_id = id.with_str("dec");
        let inc_id = id.with_str("inc");
        let dec_resp = self.interact(dec_id, dec_rect, false);
        let inc_resp = self.interact(inc_id, inc_rect, false);
        self.record_widget(id, "number_field", label, rect);
        self.record_widget(dec_id, "button", format!("{label} decrease"), dec_rect);
        self.record_widget(inc_id, "button", format!("{label} increase"), inc_rect);

        if enabled {
            if resp.hovered {
                self.set_pointer(PointerShape::Text);
            } else if dec_resp.hovered || inc_resp.hovered {
                self.set_pointer(PointerShape::Hand);
            }
        }

        let mut st = self
            .state_mut()
            .get_or_insert_with(id, || NumberFieldState {
                buffer: EditBuffer::from_text(&format_number(*value)),
                last_value_bits: value.to_bits(),
                pre_edit_value: *value,
                editing: false,
            })
            .clone();

        if st.last_value_bits != value.to_bits() {
            st.buffer.set_text(&format_number(*value));
            st.last_value_bits = value.to_bits();
            st.pre_edit_value = *value;
            st.editing = false;
        }

        let mut changed = false;
        let apply_step = |val: &mut f64, delta: f64, st: &mut NumberFieldState| -> bool {
            let base = if val.is_finite() {
                val.clamp(lo, hi)
            } else {
                lo
            };
            let next = (base + delta).clamp(lo, hi);
            if !val.is_finite() || (next - *val).abs() > f64::EPSILON {
                *val = next;
                st.buffer.set_text(&format_number(next));
                st.last_value_bits = next.to_bits();
                st.pre_edit_value = next;
                st.editing = false;
                true
            } else {
                false
            }
        };

        if enabled {
            if dec_resp.clicked {
                let mult = if self.input().modifiers.shift {
                    10.0
                } else {
                    1.0
                };
                changed |= apply_step(value, -step * mult, &mut st);
            }
            if inc_resp.clicked {
                let mult = if self.input().modifiers.shift {
                    10.0
                } else {
                    1.0
                };
                changed |= apply_step(value, step * mult, &mut st);
            }
            if resp.focused {
                if !st.editing {
                    st.editing = true;
                    st.pre_edit_value = *value;
                }
                let shift = self.input().modifiers.shift;
                let frame_has_cmd_key = self.input().keys.iter().any(|k| {
                    k.is_pressed_or_repeat()
                        && (k.modifiers.ctrl || k.modifiers.alt || k.modifiers.meta)
                });
                if ctrl_shortcut_key(self.input(), fe_abi::input::KEY_A, 'a', false) {
                    st.buffer.select_all();
                    self.request_repaint();
                }
                let typed = self.input().text.clone();
                if !typed.is_empty() && !frame_has_cmd_key {
                    let filtered: String = typed
                        .chars()
                        .filter(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E'))
                        .collect();
                    if !filtered.is_empty() {
                        st.buffer.insert(&filtered);
                        if let Ok(parsed) = st.buffer.as_str().trim().parse::<f64>()
                            && parsed.is_finite()
                        {
                            let clamped = parsed.clamp(lo, hi);
                            if !value.is_finite() || (clamped - *value).abs() > f64::EPSILON {
                                *value = clamped;
                                st.last_value_bits = clamped.to_bits();
                                changed = true;
                            }
                        }
                        self.request_repaint();
                    }
                }
                if self.input().key_pressed_or_repeat(KEY_BACKSPACE) && st.buffer.delete_backward()
                {
                    if let Ok(parsed) = st.buffer.as_str().trim().parse::<f64>()
                        && parsed.is_finite()
                    {
                        let clamped = parsed.clamp(lo, hi);
                        if !value.is_finite() || (clamped - *value).abs() > f64::EPSILON {
                            *value = clamped;
                            st.last_value_bits = clamped.to_bits();
                            changed = true;
                        }
                    }
                    self.request_repaint();
                }
                if self.input().key_pressed_or_repeat(KEY_DELETE) && st.buffer.delete_forward() {
                    if let Ok(parsed) = st.buffer.as_str().trim().parse::<f64>()
                        && parsed.is_finite()
                    {
                        let clamped = parsed.clamp(lo, hi);
                        if !value.is_finite() || (clamped - *value).abs() > f64::EPSILON {
                            *value = clamped;
                            st.last_value_bits = clamped.to_bits();
                            changed = true;
                        }
                    }
                    self.request_repaint();
                }
                if self.input().key_pressed_or_repeat(KEY_LEFT) {
                    st.buffer.move_left(shift);
                    self.request_repaint();
                }
                if self.input().key_pressed_or_repeat(KEY_RIGHT) {
                    st.buffer.move_right(shift);
                    self.request_repaint();
                }
                if self.input().key_pressed(KEY_HOME) {
                    st.buffer.move_line_start(shift);
                    self.request_repaint();
                }
                if self.input().key_pressed(KEY_END) {
                    st.buffer.move_line_end(shift);
                    self.request_repaint();
                }
                if self.input().key_pressed_or_repeat(KEY_UP) {
                    let mult = if shift { 10.0 } else { 1.0 };
                    changed |= apply_step(value, step * mult, &mut st);
                }
                if self.input().key_pressed_or_repeat(KEY_DOWN) {
                    let mult = if shift { 10.0 } else { 1.0 };
                    changed |= apply_step(value, -step * mult, &mut st);
                }
                if self.input().key_pressed(KEY_ENTER) || self.input().key_pressed(KEY_KPENTER) {
                    if let Ok(parsed) = st.buffer.as_str().trim().parse::<f64>()
                        && parsed.is_finite()
                    {
                        let clamped = parsed.clamp(lo, hi);
                        if !value.is_finite() || (clamped - *value).abs() > f64::EPSILON {
                            *value = clamped;
                            changed = true;
                        }
                    }
                    st.buffer.set_text(&format_number(*value));
                    st.last_value_bits = value.to_bits();
                    st.pre_edit_value = *value;
                    st.editing = false;
                    self.request_repaint();
                }
                if self.input().key_pressed(KEY_ESC) {
                    let restore = st.pre_edit_value;
                    if restore.to_bits() != value.to_bits() {
                        *value = restore;
                        changed = true;
                    }
                    st.buffer.set_text(&format_number(*value));
                    st.last_value_bits = value.to_bits();
                    st.editing = false;
                    self.request_repaint();
                }
            } else if st.editing {
                if let Ok(parsed) = st.buffer.as_str().trim().parse::<f64>()
                    && parsed.is_finite()
                {
                    let clamped = parsed.clamp(lo, hi);
                    if !value.is_finite() || (clamped - *value).abs() > f64::EPSILON {
                        *value = clamped;
                        changed = true;
                    }
                }
                st.buffer.set_text(&format_number(*value));
                st.last_value_bits = value.to_bits();
                st.pre_edit_value = *value;
                st.editing = false;
            }
        }

        if changed {
            resp.changed = true;
            self.request_repaint();
        }
        let display = st.buffer.as_str().to_string();
        let caret_pos = st.buffer.cursor();
        if let Some(slot) = self.state_mut().get_mut::<NumberFieldState>(id) {
            *slot = st;
        }

        let style = self
            .fonts()
            .mono
            .color(if enabled { colors.text } else { colors.text3 }.premultiplied());
        let border = if !enabled {
            colors.line
        } else if resp.focused {
            colors.accent
        } else {
            colors.line_strong
        };
        let caret_x = input_rect.x
            + metrics.space_2
            + measure_caret_x(self.font_set(), &display, style, caret_pos);
        {
            let mut p = self.painter();
            p.fill_round_rect(
                rect,
                metrics.radius_control,
                if enabled {
                    colors.surface3
                } else {
                    colors.surface2
                },
            );
            p.stroke_round_rect(rect, metrics.radius_control, metrics.line, border);
            if dec_resp.pressed && enabled {
                p.fill_rect(dec_rect.inset(1.0), colors.pressed);
            } else if dec_resp.hovered && enabled {
                p.fill_rect(dec_rect.inset(1.0), colors.hover);
            }
            if inc_resp.pressed && enabled {
                p.fill_rect(inc_rect.inset(1.0), colors.pressed);
            } else if inc_resp.hovered && enabled {
                p.fill_rect(inc_rect.inset(1.0), colors.hover);
            }
            p.vline(dec_rect.x, rect.y + 1.0, rect.h - 2.0, colors.line);
            p.vline(inc_rect.x, rect.y + 1.0, rect.h - 2.0, colors.line);
            let icon_fg = if enabled { colors.text2 } else { colors.text3 };
            p.icon(
                "minus",
                RectF::new(
                    dec_rect.x + (dec_rect.w - 12.0) * 0.5,
                    dec_rect.y + (dec_rect.h - 12.0) * 0.5,
                    12.0,
                    12.0,
                ),
                icon_fg,
            );
            p.icon(
                "plus",
                RectF::new(
                    inc_rect.x + (inc_rect.w - 12.0) * 0.5,
                    inc_rect.y + (inc_rect.h - 12.0) * 0.5,
                    12.0,
                    12.0,
                ),
                icon_fg,
            );
            let text_y = input_rect.y + (input_rect.h - style.size * 1.35) * 0.5;
            p.with_clip(input_rect.inset(metrics.line), |cp| {
                cp.text(
                    Point::new(input_rect.x + metrics.space_2, text_y),
                    display,
                    style,
                );
                if resp.focused && enabled {
                    cp.fill_rect(
                        RectF::new(caret_x, input_rect.y + 5.0, 1.5, input_rect.h - 10.0),
                        colors.accent,
                    );
                }
            });
        }
        if resp.keyboard_focused {
            draw_focus_ring(self, rect, metrics.radius_control);
        }
        resp.rect = rect;
        resp
    }

    /// Draws a determinate progress bar for `fraction` in `0.0..=1.0`.
    pub fn progress_bar(&mut self, fraction: f32) -> Response {
        let colors = *self.colors();
        let is_hc = self.theme().id == ThemeId::HighContrast;
        let width = if self.layout_direction() == Direction::Horizontal {
            self.available_size().w.clamp(80.0, 220.0)
        } else {
            self.available_size().w.max(80.0)
        };
        let rect = self.allocate(Size::new(width, 8.0));
        let id = self.make_id(("progress_bar", rect.x.to_bits(), rect.y.to_bits()));
        self.record_widget(id, "progress_bar", "", rect);
        let f = if fraction.is_finite() {
            fraction.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let mut p = self.painter();
        p.fill_round_rect(rect, 4.0, colors.surface3);
        if is_hc {
            p.stroke_round_rect(rect, 4.0, 1.0, colors.line);
        }
        if f > 0.0 {
            let fill_w = (rect.w * f).max(6.0).min(rect.w);
            p.fill_round_rect(
                RectF::new(rect.x, rect.y, fill_w, rect.h),
                4.0,
                colors.accent,
            );
        }
        Response::new(id, rect)
    }

    /// Draws an indeterminate activity spinner respecting `reduce_motion`.
    pub fn spinner(&mut self) -> Response {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let reduce = self.theme_ctx().reduce_motion;
        let rect = self.allocate(Size::splat(metrics.icon));
        let id = self.make_id(("spinner", rect.x.to_bits(), rect.y.to_bits()));
        self.record_widget(id, "spinner", "", rect);

        let center = rect.center();
        let r = metrics.icon * 0.38;
        let phase = if reduce {
            0usize
        } else {
            self.request_repaint_after(Duration::from_millis(60));
            ((self.input().elapsed.as_millis() / 90) % 8) as usize
        };

        // 8 evenly spaced unit circle directions (cos, sin).
        const DIRS: [(f32, f32); 8] = [
            (1.0, 0.0),
            (0.707_106_77, 0.707_106_77),
            (0.0, 1.0),
            (-0.707_106_77, 0.707_106_77),
            (-1.0, 0.0),
            (-0.707_106_77, -0.707_106_77),
            (0.0, -1.0),
            (0.707_106_77, -0.707_106_77),
        ];

        let mut p = self.painter();
        p.stroke_circle(center, r, 1.5, colors.line);
        for step in 0..4usize {
            let idx = (phase + step) % 8;
            let (dx, dy) = DIRS[idx];
            let alpha = match step {
                3 => 1.0,
                2 => 0.72,
                1 => 0.45,
                _ => 0.22,
            };
            let dot_r = if step == 3 { 2.2 } else { 1.7 };
            p.fill_circle(
                Point::new(center.x + dx * r, center.y + dy * r),
                dot_r,
                colors.accent.fade(alpha),
            );
        }
        Response::new(id, rect)
    }

    /// Draws a horizontal tab strip with an active underline indicator and keyboard navigation.
    pub fn tabs(&mut self, titles: &[&str], active: &mut usize) -> Response {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let enabled = self.is_enabled();
        let avail_w = self.available_size().w.max(80.0);
        let rect = self.allocate(Size::new(avail_w, metrics.control_height));
        let root_id = self.make_id(("tabs", titles.first().copied().unwrap_or("")));
        let mut combined = Response::new(root_id, rect);

        let mut focused_idx = None;
        let mut tab_rects: Vec<RectF> = Vec::with_capacity(titles.len());
        let mut hovered_flags: Vec<bool> = Vec::with_capacity(titles.len());
        let mut x = rect.x;
        let label_style = self.fonts().label;
        for (i, &title) in titles.iter().enumerate() {
            let m = self.measure_text(title, label_style);
            let w = (m.w + metrics.space_4 * 2.0).max(64.0);
            let clamped_w = w.min((rect.right() - x).max(0.0));
            let tab_rect = RectF::new(x, rect.y, clamped_w, rect.h);
            tab_rects.push(tab_rect);
            let tab_id = root_id.with_index(i);
            let mut resp = self.interact(tab_id, tab_rect, true);
            self.record_widget(tab_id, "tab", title, tab_rect);
            hovered_flags.push(resp.hovered && enabled);
            if resp.hovered && enabled {
                self.set_pointer(PointerShape::Hand);
            }
            if resp.focused {
                focused_idx = Some(i);
            }
            if resp.clicked && enabled && *active != i {
                *active = i;
                resp.changed = true;
                self.request_repaint();
            }
            combined = combined.union(&resp);
            x += clamped_w + metrics.space_1;
        }

        if enabled && focused_idx.is_some() && !titles.is_empty() {
            let len = titles.len();
            let prev = *active;
            let cur = (*active).min(len - 1);
            if self.input().key_pressed(KEY_LEFT) {
                *active = if cur == 0 { len - 1 } else { cur - 1 };
            } else if self.input().key_pressed(KEY_RIGHT) {
                *active = (cur + 1) % len;
            } else if self.input().key_pressed(KEY_HOME) {
                *active = 0;
            } else if self.input().key_pressed(KEY_END) {
                *active = len - 1;
            }
            if *active != prev {
                let next_id = root_id.with_index(*active);
                self.state_mut().request_focus(next_id, true);
                combined.changed = true;
                self.request_repaint();
            }
        }

        self.painter()
            .hline(rect.x, rect.bottom() - 1.0, rect.w, colors.line);

        for (i, (&title, &tab_rect)) in titles.iter().zip(tab_rects.iter()).enumerate() {
            if tab_rect.w <= 0.0 {
                continue;
            }
            let tab_id = root_id.with_index(i);
            let is_active = *active == i;
            let hovered = hovered_flags.get(i).copied().unwrap_or(false);
            let fg = if !enabled {
                colors.text3
            } else if is_active || hovered {
                colors.text
            } else {
                colors.text2
            };
            let style = if is_active {
                self.fonts().strong.color(fg.premultiplied())
            } else {
                self.fonts().body.color(fg.premultiplied())
            };
            let m = self.measure_text(title, style);
            {
                let mut p = self.painter();
                if hovered && !is_active {
                    p.fill_round_rect(
                        RectF::new(tab_rect.x, tab_rect.y + 2.0, tab_rect.w, tab_rect.h - 5.0),
                        metrics.radius_small,
                        colors.hover,
                    );
                }
                let max_text_w = (tab_rect.w - metrics.space_2).max(0.0);
                let tx = tab_rect.x + (tab_rect.w - m.w.min(max_text_w)) * 0.5;
                let ty = tab_rect.y + (tab_rect.h - m.h) * 0.5 - 1.0;
                let opts = LayoutOptions {
                    max_width: Some(max_text_w),
                    ellipsis: Ellipsis::End,
                    align: Align::Left,
                    wrap: Wrap::None,
                    ..LayoutOptions::default()
                };
                p.text_layout(Point::new(tx, ty), title, style, &opts);
                if is_active {
                    p.fill_rect(
                        RectF::new(
                            tab_rect.x + 2.0,
                            tab_rect.bottom() - 2.0,
                            tab_rect.w - 4.0,
                            2.0,
                        ),
                        if enabled { colors.accent } else { colors.text3 },
                    );
                }
            }
            if self.state().is_keyboard_focused(tab_id) {
                draw_focus_ring(self, tab_rect.inset(1.0), metrics.radius_small);
            }
        }
        combined
    }

    /// Draws clickable path breadcrumbs with chevron separators and returns the clicked index.
    pub fn breadcrumbs(&mut self, segments: &[&str]) -> Option<usize> {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let enabled = self.is_enabled();
        let mut clicked = None;
        let last = segments.len().saturating_sub(1);

        self.row_with(StackLayout::row(metrics.space_1), |ui| {
            for (i, &seg) in segments.iter().enumerate() {
                if i > 0 {
                    let sep_rect = ui.allocate(Size::new(14.0, metrics.control_height_small));
                    let icon_rect = RectF::new(
                        sep_rect.x + 1.0,
                        sep_rect.y + (sep_rect.h - 12.0) * 0.5,
                        12.0,
                        12.0,
                    );
                    ui.painter().icon("chevron-right", icon_rect, colors.text3);
                }
                let is_last = i == last;
                let style = if !enabled {
                    ui.fonts().body.color(colors.text3.premultiplied())
                } else if is_last {
                    ui.fonts().strong.color(colors.text.premultiplied())
                } else {
                    ui.fonts().body.color(colors.text2.premultiplied())
                };
                let m = ui.measure_text(seg, style);
                let btn_rect = ui.allocate(Size::new(
                    m.w + metrics.space_2 * 2.0,
                    metrics.control_height_small,
                ));
                let id = ui.make_id(("breadcrumb", i, seg));
                let resp = ui.interact(id, btn_rect, !is_last);
                ui.record_widget(id, "breadcrumb", seg, btn_rect);
                if resp.hovered && enabled && !is_last {
                    ui.set_pointer(PointerShape::Hand);
                }
                if resp.clicked && enabled && !is_last {
                    clicked = Some(i);
                }
                {
                    let mut p = ui.painter();
                    if !is_last && enabled {
                        if resp.pressed {
                            p.fill_round_rect(btn_rect, metrics.radius_small, colors.pressed);
                        } else if resp.hovered {
                            p.fill_round_rect(btn_rect, metrics.radius_small, colors.hover);
                        }
                    }
                    p.text(
                        Point::new(
                            btn_rect.x + metrics.space_2,
                            btn_rect.y + (btn_rect.h - m.h) * 0.5,
                        ),
                        seg,
                        style,
                    );
                }
                if resp.keyboard_focused {
                    draw_focus_ring(ui, btn_rect, metrics.radius_small);
                }
            }
        });
        clicked
    }

    /// Draws a crisp 1-pixel horizontal separator (or vertical when inside a horizontal row).
    pub fn separator(&mut self) {
        let colors = *self.colors();
        match self.layout_direction() {
            Direction::Vertical => {
                let width = self.available_size().w.max(1.0);
                let rect = self.allocate(Size::new(width, 1.0));
                self.painter().hline(rect.x, rect.y, rect.w, colors.line);
            }
            Direction::Horizontal => {
                let height = self
                    .available_size()
                    .h
                    .min(self.metrics().control_height)
                    .max(12.0);
                let rect = self.allocate(Size::new(1.0, height));
                self.painter().vline(rect.x, rect.y, rect.h, colors.line);
            }
        }
    }

    /// Draws a rounded card container around `f`.
    pub fn card(&mut self, f: impl FnOnce(&mut Ui<'_>)) -> RectF {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let avail = self.available_rect();
        let pad = Edges::all(metrics.space_3);
        let inner_layout = StackLayout::column(metrics.space_2).padding(pad);
        let content_size = self.with_rect(avail, inner_layout, f);
        let card_w = match self.layout_direction() {
            Direction::Horizontal => (content_size.w + pad.horizontal()).min(avail.w),
            Direction::Vertical => avail.w,
        };
        let card_rect = self.allocate(Size::new(
            card_w,
            (content_size.h + pad.vertical()).max(metrics.control_height),
        ));
        let id = self.make_id(("card", card_rect.x.to_bits(), card_rect.y.to_bits()));
        self.record_widget(id, "card", "", card_rect);
        self.painter().stroke_round_rect(
            card_rect,
            metrics.radius_window,
            metrics.line,
            colors.line,
        );
        card_rect
    }

    /// Draws a collapsible section header with chevron indicator and renders `f` when `open` is true.
    pub fn collapsible(
        &mut self,
        title: &str,
        open: &mut bool,
        f: impl FnOnce(&mut Ui<'_>),
    ) -> Response {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let enabled = self.is_enabled();
        let avail_w = self.available_size().w.max(80.0);
        let rect = self.allocate(Size::new(avail_w, metrics.control_height));
        let id = self.make_id(("collapsible", title));
        let mut resp = self.interact(id, rect, true);
        self.record_widget(id, "collapsible", title, rect);

        if resp.hovered && enabled {
            self.set_pointer(PointerShape::Hand);
        }
        if enabled {
            if resp.clicked {
                *open = !*open;
                resp.changed = true;
                self.request_repaint();
            } else if resp.focused {
                if self.input().key_pressed(KEY_RIGHT) && !*open {
                    *open = true;
                    resp.changed = true;
                    self.request_repaint();
                } else if self.input().key_pressed(KEY_LEFT) && *open {
                    *open = false;
                    resp.changed = true;
                    self.request_repaint();
                }
            }
        }

        let style = resolve_label_style(self, LabelStyle::Strong);
        let m = self.measure_text(title, style);
        let icon_name = if *open {
            "chevron-down"
        } else {
            "chevron-right"
        };
        let icon_rect = RectF::new(
            rect.x + metrics.space_2,
            rect.y + (rect.h - metrics.icon_small) * 0.5,
            metrics.icon_small,
            metrics.icon_small,
        );
        {
            let mut p = self.painter();
            if enabled {
                if resp.pressed {
                    p.fill_round_rect(rect, metrics.radius_control, colors.pressed);
                } else if resp.hovered {
                    p.fill_round_rect(rect, metrics.radius_control, colors.hover);
                }
            }
            p.icon(
                icon_name,
                icon_rect,
                if enabled { colors.text2 } else { colors.text3 },
            );
            p.text(
                Point::new(
                    icon_rect.right() + metrics.space_2,
                    rect.y + (rect.h - m.h) * 0.5,
                ),
                title,
                style,
            );
        }
        if resp.keyboard_focused {
            draw_focus_ring(self, rect, metrics.radius_control);
        }

        if *open {
            let body_layout = StackLayout::column(metrics.space_2).padding(Edges::new(
                metrics.space_4,
                metrics.space_1,
                0.0,
                metrics.space_1,
            ));
            let body_rect = self.column_with(body_layout, f);
            if body_rect.h > 2.0 {
                self.painter().vline(
                    body_rect.x + metrics.space_2,
                    body_rect.y + 2.0,
                    body_rect.h - 4.0,
                    colors.line,
                );
            }
        }
        resp
    }

    /// Draws a small status pill badge.
    pub fn badge(&mut self, text: &str, tone: BadgeTone) -> Response {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let is_hc = self.theme().id == ThemeId::HighContrast;
        let (bg, fg, border) = match tone {
            BadgeTone::Neutral => (colors.surface3, colors.text2, colors.line),
            BadgeTone::Accent => (colors.accent_soft, colors.accent_text, colors.accent),
            BadgeTone::Copper => (colors.copper_soft, colors.copper_text, colors.copper),
            BadgeTone::Ok => (colors.ok_soft, colors.ok_text, colors.ok),
            BadgeTone::Warn => (colors.warn_soft, colors.warn_text, colors.warn),
            BadgeTone::Danger => (colors.danger_soft, colors.danger_text, colors.danger),
            BadgeTone::Info => (colors.info_soft, colors.info_text, colors.info),
        };
        let style = self.fonts().caption.color(fg.premultiplied());
        let measured = self.measure_text(text, style);
        let rect = self.allocate(Size::new(
            measured.w + metrics.space_3,
            metrics.control_height_small,
        ));
        let id = self.make_id(("badge", text));
        self.record_widget(id, "badge", text, rect);
        let mut p = self.painter();
        p.fill_round_rect(rect, metrics.radius_small, bg);
        if is_hc {
            p.stroke_round_rect(rect, metrics.radius_small, metrics.line, border);
        }
        p.text(
            Point::new(
                rect.x + (rect.w - measured.w) * 0.5,
                rect.y + (rect.h - measured.h) * 0.5,
            ),
            text,
            style,
        );
        Response::new(id, rect)
    }

    /// Draws a bottom status bar strip with `left` and `right` text.
    pub fn status_bar(&mut self, left: &str, right: &str) -> RectF {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let rect = self.panel(
            crate::layout::PanelSide::Bottom,
            metrics.control_height_small,
            |_| {},
        );
        let id = self.make_id(("status_bar", left, right));
        self.record_widget(id, "status_bar", left, rect);
        let style = self.fonts().caption.color(colors.text2.premultiplied());
        let left_m = self.measure_text(left, style);
        let right_m = self.measure_text(right, style);
        let y = rect.y + (rect.h - left_m.h.max(right_m.h)) * 0.5;
        let max_left = (rect.w - right_m.w - metrics.space_4 * 2.0).max(0.0);
        let left_opts = LayoutOptions {
            max_width: Some(max_left),
            ellipsis: Ellipsis::End,
            align: Align::Left,
            wrap: Wrap::None,
            ..LayoutOptions::default()
        };
        let mut p = self.painter();
        p.fill_rect(rect, colors.surface2);
        p.hline(rect.x, rect.y, rect.w, colors.line);
        p.text_layout(
            Point::new(rect.x + metrics.space_2, y),
            left,
            style,
            &left_opts,
        );
        p.text(
            Point::new(
                (rect.right() - right_m.w - metrics.space_2).max(rect.x + metrics.space_2),
                y,
            ),
            right,
            style,
        );
        rect
    }

    /// Draws an empty-state placeholder with icon, title, and description.
    pub fn empty_state(&mut self, icon: &str, title: &str, detail: &str) -> RectF {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let width = self.available_size().w.max(160.0);
        let rect = self.allocate(Size::new(width, 136.0));
        let id = self.make_id(("empty_state", title));
        self.record_widget(id, "empty_state", title, rect);

        let badge_side = metrics.icon_large + metrics.space_4;
        let badge_rect = RectF::new(
            rect.x + (rect.w - badge_side) * 0.5,
            rect.y + metrics.space_3,
            badge_side,
            badge_side,
        );
        let icon_rect = RectF::new(
            badge_rect.x + (badge_rect.w - metrics.icon_large) * 0.5,
            badge_rect.y + (badge_rect.h - metrics.icon_large) * 0.5,
            metrics.icon_large,
            metrics.icon_large,
        );
        let title_style = self.fonts().emphasis;
        let detail_style = self.fonts().caption.color(colors.text2.premultiplied());
        let tm = self.measure_text(title, title_style);
        let max_detail_w = (rect.w - metrics.space_6).max(80.0);
        let detail_opts = LayoutOptions {
            max_width: Some(max_detail_w),
            align: Align::Center,
            wrap: Wrap::Word,
            ..LayoutOptions::default()
        };
        let mut p = self.painter();
        p.fill_round_rect(badge_rect, badge_side * 0.5, colors.surface2);
        p.stroke_round_rect(badge_rect, badge_side * 0.5, metrics.line, colors.line);
        p.icon(icon, icon_rect, colors.text3);
        p.text(
            Point::new(
                rect.x + (rect.w - tm.w).max(0.0) * 0.5,
                badge_rect.bottom() + metrics.space_3,
            ),
            title,
            title_style,
        );
        p.text_layout(
            Point::new(
                rect.x + (rect.w - max_detail_w) * 0.5,
                badge_rect.bottom() + metrics.space_3 + tm.h + metrics.space_1,
            ),
            detail,
            detail_style,
            &detail_opts,
        );
        rect
    }

    /// Shows a floating tooltip popup near `response.rect` when `response.hovered` is true.
    pub fn tooltip(&mut self, response: &Response, text: &str) {
        if !response.hovered || text.is_empty() {
            return;
        }
        let metrics = *self.metrics();
        let colors = *self.colors();
        let style = self
            .fonts()
            .caption
            .color(colors.tooltip_text.premultiplied());
        let measured = self.measure_text(text, style);
        let size = Size::new(
            (measured.w + metrics.space_4).max(40.0),
            (measured.h + metrics.space_3).max(24.0),
        );
        let popup_id = response.id.with_str("tooltip");
        self.popup(
            PopupSpec {
                id: popup_id,
                anchor: response.rect,
                size,
                label: text.to_string(),
            },
            |ui| {
                let r = ui.available_rect();
                let tip_id = ui.make_id("tip_text");
                ui.record_widget(tip_id, "tooltip", text, r);
                let mut p = ui.painter();
                p.fill_round_rect(
                    r.inset(-metrics.space_2),
                    metrics.radius_small,
                    colors.tooltip,
                );
                p.stroke_round_rect(
                    r.inset(-metrics.space_2),
                    metrics.radius_small,
                    metrics.line,
                    colors.tooltip_border,
                );
                p.text(
                    Point::new(r.x, r.y + (r.h - measured.h).max(0.0) * 0.5),
                    text,
                    style,
                );
            },
        );
    }

    /// Draws an inline notification toast banner with semantic icon and accent stripe.
    pub fn toast(&mut self, message: &str, kind: ToastKind) -> Response {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let (bg, stripe, icon_name, fg) = match kind {
            ToastKind::Info => (colors.info_soft, colors.info, "info", colors.info_text),
            ToastKind::Ok => (colors.ok_soft, colors.ok, "check-circle", colors.ok_text),
            ToastKind::Warn => (colors.warn_soft, colors.warn, "warning", colors.warn_text),
            ToastKind::Danger => (
                colors.danger_soft,
                colors.danger,
                "error",
                colors.danger_text,
            ),
        };
        let style = self.fonts().body.color(fg.premultiplied());
        let measured = self.measure_text(message, style);
        let avail_w = self.available_size().w.max(120.0);
        let desired_w = (measured.w + metrics.space_4 * 2.0 + metrics.icon_small + metrics.space_2)
            .min(avail_w);
        let rect = self.allocate(Size::new(desired_w.max(120.0), metrics.row_height + 4.0));
        let id = self.make_id(("toast", message));
        let resp = self.interact(id, rect, false);
        self.record_widget(id, "toast", message, rect);

        let stripe_rect = RectF::new(rect.x + 1.0, rect.y + 4.0, 3.0, (rect.h - 8.0).max(4.0));
        let icon_rect = RectF::new(
            stripe_rect.right() + metrics.space_2,
            rect.y + (rect.h - metrics.icon_small) * 0.5,
            metrics.icon_small,
            metrics.icon_small,
        );
        let text_x = icon_rect.right() + metrics.space_2;
        let max_text_w = (rect.right() - text_x - metrics.space_2).max(0.0);
        let opts = LayoutOptions {
            max_width: Some(max_text_w),
            ellipsis: Ellipsis::End,
            align: Align::Left,
            wrap: Wrap::None,
            ..LayoutOptions::default()
        };
        let mut p = self.painter();
        p.fill_round_rect(rect, metrics.radius_control, bg);
        p.stroke_round_rect(rect, metrics.radius_control, metrics.line, stripe);
        p.fill_round_rect(stripe_rect, 1.5, stripe);
        p.icon(icon_name, icon_rect, stripe);
        p.text_layout(
            Point::new(text_x, rect.y + (rect.h - measured.h) * 0.5),
            message,
            style,
            &opts,
        );
        resp
    }
}

fn clamp_utf8(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn format_slider_value(v: f32, span: f32) -> String {
    if span <= 2.0 {
        format!("{:.2}", v)
    } else if span <= 20.0 {
        format!("{:.1}", v)
    } else {
        format!("{:.0}", v)
    }
}

fn choose_number_step(span: f64) -> f64 {
    if !span.is_finite() || span <= 0.0 {
        1.0
    } else if span <= 2.0 {
        0.05
    } else if span <= 10.0 {
        0.5
    } else {
        1.0
    }
}

fn format_number(v: f64) -> String {
    if !v.is_finite() {
        return String::from("0");
    }
    if v == 0.0 {
        return String::from("0");
    }
    let abs = v.abs();
    if !(1e-3..1e12).contains(&abs) {
        return format!("{v:e}");
    }
    let scaled = v * 1000.0;
    let rounded_int = if scaled >= 0.0 {
        (scaled + 0.5) as i64
    } else {
        (scaled - 0.5) as i64
    };
    let rounded = rounded_int as f64 / 1000.0;
    if rounded_int % 1000 == 0 {
        format!("{}", rounded_int / 1000)
    } else {
        let s = format!("{rounded:.3}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}
