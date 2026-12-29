//! Visual widgets: image view, system monitor line chart, bar meter, and HSV color picker.

use alloc::format;
use alloc::string::String;

use fe_abi::input::KEY_ESC;
use fe_display::PointerShape;
use fe_font::{Align, Ellipsis, LayoutOptions, Wrap};
use fe_gfx::{Color, Point, RectF};
use fe_theme::{Accent, ThemeId};

use crate::context::{PopupSpec, Ui};
use crate::event::Response;
use crate::geom::{Size, floor_f32};
use crate::layout::StackLayout;

use super::ChartSeries;
use super::{LabelStyle, TextFieldOptions, draw_focus_ring};

#[derive(Clone, Debug)]
struct ColorPickerState {
    open: bool,
    hue: f32,
    sat: f32,
    val: f32,
    hex_input: String,
    last_color: Color,
    popup_rect: RectF,
}

impl ColorPickerState {
    fn from_color(c: Color) -> ColorPickerState {
        let (h, s, v) = rgb_to_hsv(c);
        ColorPickerState {
            open: false,
            hue: h,
            sat: s,
            val: v,
            hex_input: format_hex(c),
            last_color: c,
            popup_rect: RectF::new(0.0, 0.0, 0.0, 0.0),
        }
    }
}

impl Ui<'_> {
    /// Draws a premultiplied `fe-image::Image` scaled into `size`.
    pub fn image_view(&mut self, image: &fe_image::Image, size: Size) -> Response {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let rect = self.allocate(size);
        let id = self.make_id(("image_view", image.width, image.height));
        let resp = self.interact(id, rect, false);
        self.record_widget(id, "image_view", "", rect);
        let mut p = self.painter();
        p.fill_round_rect(rect, metrics.radius_small, colors.surface2);
        p.image(rect, image);
        p.stroke_round_rect(rect, metrics.radius_small, metrics.line, colors.line);
        resp
    }

    /// Draws a multi-series line chart with gridlines and legend (used by the system monitor).
    pub fn line_chart(&mut self, series: &[ChartSeries<'_>], size: Size) -> Response {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let rect = self.allocate(Size::new(size.w.max(80.0), size.h.max(56.0)));
        let id = self.make_id(("line_chart", series.len()));
        self.record_widget(id, "line_chart", "", rect);

        let has_legend = series.iter().any(|s| !s.label.is_empty()) && rect.h >= 72.0;
        let legend_h = if has_legend { 20.0 } else { 0.0 };
        let inner = RectF::new(
            rect.x + metrics.space_2,
            rect.y + metrics.space_2,
            (rect.w - metrics.space_4).max(16.0),
            (rect.h - metrics.space_4 - legend_h).max(16.0),
        );

        let global_max = series
            .iter()
            .flat_map(|s| s.values.iter().copied())
            .filter(|v| v.is_finite())
            .fold(0.0_f32, f32::max);
        let scale_max = if global_max > 0.0 { global_max } else { 1.0 };

        let legend_style = self.fonts().caption.color(colors.text2.premultiplied());
        let mut p = self.painter();
        p.fill_round_rect(rect, metrics.radius_control, colors.surface2);
        p.stroke_round_rect(rect, metrics.radius_control, metrics.line, colors.line);

        // Horizontal reference gridlines at 25%, 50%, 75%.
        let grid_color = colors.line.fade(0.6);
        for step in 1..4 {
            let y = inner.y + inner.h * (step as f32 / 4.0);
            p.hline(inner.x, y, inner.w, grid_color);
        }

        p.with_clip(inner, |cp| {
            for s in series {
                if s.values.len() < 2 {
                    continue;
                }
                let step_x = inner.w / (s.values.len() - 1) as f32;
                for i in 0..s.values.len() - 1 {
                    let v0 = if s.values[i].is_finite() {
                        s.values[i].max(0.0)
                    } else {
                        0.0
                    };
                    let v1 = if s.values[i + 1].is_finite() {
                        s.values[i + 1].max(0.0)
                    } else {
                        0.0
                    };
                    let x0 = inner.x + i as f32 * step_x;
                    let y0 = inner.bottom() - (v0 / scale_max).clamp(0.0, 1.0) * inner.h;
                    let x1 = inner.x + (i + 1) as f32 * step_x;
                    let y1 = inner.bottom() - (v1 / scale_max).clamp(0.0, 1.0) * inner.h;
                    cp.line(Point::new(x0, y0), Point::new(x1, y1), 1.75, s.color);
                }
            }
        });

        if has_legend {
            let ly = inner.bottom() + metrics.space_1;
            let mut lx = inner.x;
            for s in series {
                if s.label.is_empty() {
                    continue;
                }
                if lx + 24.0 > inner.right() {
                    break;
                }
                p.fill_circle(Point::new(lx + 4.0, ly + 8.0), 3.5, s.color);
                lx += 11.0;
                let max_lw = (inner.right() - lx).max(0.0);
                let opts = LayoutOptions {
                    max_width: Some(max_lw),
                    ellipsis: Ellipsis::End,
                    align: Align::Left,
                    wrap: Wrap::None,
                    ..LayoutOptions::default()
                };
                p.text_layout(Point::new(lx, ly + 1.0), s.label, legend_style, &opts);
                lx += (s.label.chars().count() as f32 * 6.5).min(max_lw) + metrics.space_3;
            }
        }

        Response::new(id, rect)
    }

    /// Draws a horizontal bar meter with a label, percentage readout, and semantic threshold fill.
    pub fn bar_meter(&mut self, label: &str, fraction: f32) -> Response {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let is_hc = self.theme().id == ThemeId::HighContrast;
        let width = self.available_size().w.max(100.0);
        let f = if fraction.is_finite() {
            fraction.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let pct = (f * 100.0 + 0.5) as u32;
        let pct_text = format!("{pct}%");

        let cap_style = self.fonts().caption.color(colors.text2.premultiplied());
        let val_style = self.fonts().caption.color(colors.text.premultiplied());
        let lm = self.measure_text(label, cap_style);
        let vm = self.measure_text(&pct_text, val_style);
        let header_h = lm.h.max(vm.h);
        let bar_h = 8.0_f32;
        let total_h = header_h + metrics.space_1 + bar_h;
        let rect = self.allocate(Size::new(width, total_h));
        let id = self.make_id(("bar_meter", label));
        self.record_widget(id, "bar_meter", label, rect);

        let fill_color = if f >= 0.90 {
            colors.danger
        } else if f >= 0.75 {
            colors.warn
        } else {
            colors.accent
        };

        let bar_rect = RectF::new(rect.x, rect.y + header_h + metrics.space_1, rect.w, bar_h);
        let max_label_w = (rect.w - vm.w - metrics.space_2).max(0.0);
        let opts = LayoutOptions {
            max_width: Some(max_label_w),
            ellipsis: Ellipsis::End,
            align: Align::Left,
            wrap: Wrap::None,
            ..LayoutOptions::default()
        };
        let mut p = self.painter();
        p.text_layout(Point::new(rect.x, rect.y), label, cap_style, &opts);
        p.text(
            Point::new((rect.right() - vm.w).max(rect.x), rect.y),
            pct_text,
            val_style,
        );
        p.fill_round_rect(bar_rect, 4.0, colors.surface3);
        if is_hc {
            p.stroke_round_rect(bar_rect, 4.0, 1.0, colors.line);
        }
        if f > 0.0 {
            let fill_w = (bar_rect.w * f).max(6.0).min(bar_rect.w);
            p.fill_round_rect(
                RectF::new(bar_rect.x, bar_rect.y, fill_w, bar_rect.h),
                4.0,
                fill_color,
            );
        }
        Response::new(id, rect)
    }

    /// Draws an interactive color swatch that opens a full HSV, preset palette, and hex color picker popup.
    pub fn color_picker(&mut self, label: &str, color: &mut Color) -> Response {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let enabled = self.is_enabled();
        let theme_id = self.theme().id;

        let hex_label = format_hex(*color);
        let hex_style = self
            .fonts()
            .mono
            .color(if enabled { colors.text } else { colors.text3 }.premultiplied());
        let hm = self.measure_text(&hex_label, hex_style);
        let swatch_side = (metrics.control_height - 8.0).max(16.0);
        let width = (swatch_side + metrics.space_2 * 3.0 + hm.w).max(108.0);
        let rect = self.allocate(Size::new(width, metrics.control_height));
        let id = self.make_id(("color_picker", label));
        let popup_id = id.with_str("popup");
        let mut resp = self.interact(id, rect, true);
        self.record_widget(id, "color_picker", label, rect);

        if resp.hovered && enabled {
            self.set_pointer(PointerShape::Hand);
        }

        let mut st = self
            .state_mut()
            .get_or_insert_with(id, || ColorPickerState::from_color(*color))
            .clone();

        if st.last_color != *color {
            let (h, s, v) = rgb_to_hsv(*color);
            st.hue = h;
            st.sat = s;
            st.val = v;
            st.hex_input = format_hex(*color);
            st.last_color = *color;
        }

        if st.open {
            let outside_click = self.input().pointer.primary_pressed()
                && self.input().pointer.pos.is_some_and(|pt| {
                    !st.popup_rect.contains(pt.x, pt.y) && !rect.contains(pt.x, pt.y)
                });
            if self.input().popup_dismissed || self.input().key_pressed(KEY_ESC) || outside_click {
                st.open = false;
                self.request_repaint();
            }
        }

        if resp.clicked && enabled {
            st.open = !st.open;
            self.request_repaint();
        }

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
        let swatch_rect = RectF::new(rect.x + 4.0, rect.y + 4.0, swatch_side, swatch_side);
        {
            let mut p = self.painter();
            p.fill_round_rect(rect, metrics.radius_control, bg);
            p.stroke_round_rect(rect, metrics.radius_control, metrics.line, border);
            p.fill_round_rect(swatch_rect, metrics.radius_small, *color);
            p.stroke_round_rect(
                swatch_rect,
                metrics.radius_small,
                metrics.line,
                colors.line_strong,
            );
            p.text(
                Point::new(
                    swatch_rect.right() + metrics.space_2,
                    rect.y + (rect.h - hm.h) * 0.5,
                ),
                hex_label,
                hex_style,
            );
        }
        if resp.keyboard_focused {
            draw_focus_ring(self, rect, metrics.radius_control);
        }

        if st.open && enabled {
            let popup_size = Size::new(224.0, 256.0);
            let mut captured_rect = RectF::new(0.0, 0.0, 0.0, 0.0);
            let mut changed = false;

            self.popup(
                PopupSpec {
                    id: popup_id,
                    anchor: rect,
                    size: popup_size,
                    label: format!("{label} picker"),
                },
                |pui| {
                    captured_rect = pui.clip_rect();
                    let inner_w = pui.available_size().w;

                    // 1. 2D Saturation-Value area (rendered as 12x10 flat tiles).
                    let sv_rect = pui.allocate(Size::new(inner_w, 110.0));
                    let sv_id = popup_id.with_str("sv");
                    let sv_resp = pui.interact(sv_id, sv_rect, false);
                    pui.record_widget(sv_id, "color_sv", "Saturation and value", sv_rect);
                    if sv_resp.hovered || sv_resp.dragged {
                        pui.set_pointer(PointerShape::Crosshair);
                    }
                    if (sv_resp.pressed || sv_resp.dragged || sv_resp.clicked)
                        && let Some(pos) = pui.input().pointer.pos
                    {
                        st.sat = ((pos.x - sv_rect.x) / sv_rect.w.max(1.0)).clamp(0.0, 1.0);
                        st.val = (1.0 - (pos.y - sv_rect.y) / sv_rect.h.max(1.0)).clamp(0.0, 1.0);
                        let next = hsv_to_rgb(st.hue, st.sat, st.val, color.a);
                        if next != *color {
                            *color = next;
                            st.hex_input = format_hex(next);
                            st.last_color = next;
                            changed = true;
                        }
                    }

                    {
                        let cols = 12usize;
                        let rows = 10usize;
                        let cell_w = sv_rect.w / cols as f32;
                        let cell_h = sv_rect.h / rows as f32;
                        let mut p = pui.painter();
                        for r in 0..rows {
                            let v = 1.0 - (r as f32 + 0.5) / rows as f32;
                            for c in 0..cols {
                                let s = (c as f32 + 0.5) / cols as f32;
                                let tile = RectF::new(
                                    sv_rect.x + c as f32 * cell_w,
                                    sv_rect.y + r as f32 * cell_h,
                                    cell_w + 0.5,
                                    cell_h + 0.5,
                                );
                                p.fill_rect(tile, hsv_to_rgb(st.hue, s, v, 255));
                            }
                        }
                        p.stroke_rect(sv_rect, metrics.line, colors.line_strong);
                        let cx = sv_rect.x + st.sat * sv_rect.w;
                        let cy = sv_rect.y + (1.0 - st.val) * sv_rect.h;
                        p.stroke_circle(Point::new(cx, cy), 5.0, 2.0, Color::WHITE);
                        p.stroke_circle(Point::new(cx, cy), 6.0, 1.0, Color::BLACK);
                    }

                    // 2. Hue strip (0..360 deg).
                    let hue_rect = pui.allocate(Size::new(inner_w, 16.0));
                    let hue_id = popup_id.with_str("hue");
                    let hue_resp = pui.interact(hue_id, hue_rect, false);
                    pui.record_widget(hue_id, "color_hue", "Hue", hue_rect);
                    if hue_resp.hovered || hue_resp.dragged {
                        pui.set_pointer(PointerShape::Hand);
                    }
                    if (hue_resp.pressed || hue_resp.dragged || hue_resp.clicked)
                        && let Some(pos) = pui.input().pointer.pos
                    {
                        st.hue =
                            ((pos.x - hue_rect.x) / hue_rect.w.max(1.0)).clamp(0.0, 1.0) * 360.0;
                        let next = hsv_to_rgb(st.hue, st.sat, st.val, color.a);
                        if next != *color {
                            *color = next;
                            st.hex_input = format_hex(next);
                            st.last_color = next;
                            changed = true;
                        }
                    }

                    {
                        let bands = 18usize;
                        let bw = hue_rect.w / bands as f32;
                        let mut p = pui.painter();
                        for b in 0..bands {
                            let h = (b as f32 + 0.5) / bands as f32 * 360.0;
                            p.fill_rect(
                                RectF::new(
                                    hue_rect.x + b as f32 * bw,
                                    hue_rect.y,
                                    bw + 0.5,
                                    hue_rect.h,
                                ),
                                hsv_to_rgb(h, 1.0, 1.0, 255),
                            );
                        }
                        p.stroke_rect(hue_rect, metrics.line, colors.line_strong);
                        let hx = hue_rect.x + (st.hue / 360.0).clamp(0.0, 1.0) * hue_rect.w;
                        p.fill_rect(
                            RectF::new(hx - 2.0, hue_rect.y - 1.0, 4.0, hue_rect.h + 2.0),
                            Color::WHITE,
                        );
                        p.stroke_rect(
                            RectF::new(hx - 2.0, hue_rect.y - 1.0, 4.0, hue_rect.h + 2.0),
                            1.0,
                            Color::BLACK,
                        );
                    }

                    // 3. Preset Ferrite palette swatches.
                    let presets: [(&str, Color); 8] = [
                        ("Enamel", Accent::Enamel.color_in(theme_id)),
                        ("Copper", Accent::Copper.color_in(theme_id)),
                        ("Cobalt", Accent::Cobalt.color_in(theme_id)),
                        ("Plum", Accent::Plum.color_in(theme_id)),
                        ("Amber", Accent::Amber.color_in(theme_id)),
                        ("Steel", Accent::Steel.color_in(theme_id)),
                        ("Ok", colors.ok),
                        ("Danger", colors.danger),
                    ];
                    pui.row_with(StackLayout::row(metrics.space_1), |row| {
                        for (i, &(name, preset)) in presets.iter().enumerate() {
                            let sr = row.allocate(Size::splat(20.0));
                            let sid = popup_id.with_str("preset").with_index(i);
                            let sresp = row.interact(sid, sr, false);
                            row.record_widget(sid, "color_swatch", name, sr);
                            if sresp.hovered {
                                row.set_pointer(PointerShape::Hand);
                            }
                            if sresp.clicked {
                                *color = preset;
                                let (h, s, v) = rgb_to_hsv(preset);
                                st.hue = h;
                                st.sat = s;
                                st.val = v;
                                st.hex_input = format_hex(preset);
                                st.last_color = preset;
                                changed = true;
                            }
                            let mut p = row.painter();
                            p.fill_round_rect(sr, metrics.radius_small, preset);
                            let outline = if *color == preset {
                                colors.text
                            } else {
                                colors.line_strong
                            };
                            p.stroke_round_rect(sr, metrics.radius_small, metrics.line, outline);
                        }
                    });

                    // 4. Hex input row.
                    pui.row(|row| {
                        row.label_styled("Hex", LabelStyle::Caption);
                        let hex_opts = TextFieldOptions::default().placeholder("#RRGGBB");
                        let hresp = row.text_field_with("Hex", &mut st.hex_input, &hex_opts);
                        if hresp.changed
                            && let Some(parsed) = Color::from_hex(&st.hex_input)
                        {
                            *color = parsed;
                            let (h, s, v) = rgb_to_hsv(parsed);
                            st.hue = h;
                            st.sat = s;
                            st.val = v;
                            st.last_color = parsed;
                            changed = true;
                        }
                    });
                },
            );

            st.popup_rect = captured_rect;
            if changed {
                resp.changed = true;
                self.request_repaint();
            }
        }

        *self
            .state_mut()
            .get_or_insert_with(id, || ColorPickerState::from_color(*color)) = st;
        resp
    }
}

pub(crate) fn format_hex(c: Color) -> String {
    format!("#{:02X}{:02X}{:02X}", c.r, c.g, c.b)
}

pub(crate) fn rgb_to_hsv(c: Color) -> (f32, f32, f32) {
    let r = c.r as f32 / 255.0;
    let g = c.g as f32 / 255.0;
    let b = c.b as f32 / 255.0;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = max - min;

    let h = if delta <= 1e-6 {
        0.0
    } else if (max - r).abs() <= 1e-6 {
        60.0 * (((g - b) / delta) % 6.0)
    } else if (max - g).abs() <= 1e-6 {
        60.0 * ((b - r) / delta + 2.0)
    } else {
        60.0 * ((r - g) / delta + 4.0)
    };
    let hue = if h < 0.0 { h + 360.0 } else { h };
    let sat = if max <= 1e-6 { 0.0 } else { delta / max };
    (hue, sat, max)
}

pub(crate) fn hsv_to_rgb(h: f32, s: f32, v: f32, a: u8) -> Color {
    let hue = ((h % 360.0) + 360.0) % 360.0;
    let sat = s.clamp(0.0, 1.0);
    let val = v.clamp(0.0, 1.0);
    let c = val * sat;
    let sector = hue / 60.0;
    let frac = sector - 2.0 * floor_f32(sector * 0.5);
    let x = c * (1.0 - (frac - 1.0).abs());
    let m = val - c;
    let (r1, g1, b1) = if sector < 1.0 {
        (c, x, 0.0)
    } else if sector < 2.0 {
        (x, c, 0.0)
    } else if sector < 3.0 {
        (0.0, c, x)
    } else if sector < 4.0 {
        (0.0, x, c)
    } else if sector < 5.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    let to_u8 = |ch: f32| ((ch + m).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
    Color::rgba(to_u8(r1), to_u8(g1), to_u8(b1), a)
}
