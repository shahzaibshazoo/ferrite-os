//! Standard widget library for Ferrite OS.
//!
//! Ownership boundary: Track 19 owns `crates/fe-ui/src/widgets` and expands all
//! widget implementations, visual states, popups, and polish here while keeping
//! these public types and method signatures compatible with Track 18 and
//! application Tracks 32 to 39.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use fe_abi::input::{KEY_BACKSPACE, KEY_DELETE, KEY_END, KEY_HOME, KEY_LEFT, KEY_RIGHT};
use fe_font::{Align, Ellipsis, LayoutOptions, TextStyle, Wrap};
use fe_gfx::{Color, Point, RectF};

use crate::context::Ui;
use crate::event::Response;
use crate::geom::{Edges, Size};
use crate::id::Id;
use crate::layout::StackLayout;
use crate::text::EditBuffer;

/// Visual emphasis variant for [`Ui::button_styled`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ButtonStyle {
    /// Standard bordered surface button.
    #[default]
    Normal,
    /// Accent-filled primary action button.
    Primary,
    /// Destructive action button using the theme danger role.
    Danger,
    /// Borderless button that reveals a surface on hover.
    Flat,
    /// Compact icon-only button.
    Icon,
}

/// Typographic and semantic role for [`Ui::label_styled`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LabelStyle {
    /// 13 px body text.
    #[default]
    Body,
    /// 11 px caption or hint text.
    Caption,
    /// 13 px semibold emphasis text.
    Strong,
    /// 15 px emphasized body text.
    Emphasis,
    /// 15 px semibold dialog title.
    DialogTitle,
    /// 20 px semibold section title.
    SectionTitle,
    /// 28 px semibold page title.
    PageTitle,
    /// 13 px monospaced text.
    Mono,
    /// Secondary muted body text.
    Secondary,
    /// Accent-colored text.
    Accent,
    /// Success-colored text.
    Ok,
    /// Warning-colored text.
    Warn,
    /// Error-colored text.
    Danger,
}

/// Semantic color tone for [`Ui::badge`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BadgeTone {
    /// Neutral surface badge.
    #[default]
    Neutral,
    /// Theme accent badge.
    Accent,
    /// Secondary copper highlight badge.
    Copper,
    /// Success status badge.
    Ok,
    /// Warning status badge.
    Warn,
    /// Error status badge.
    Danger,
    /// Informational status badge.
    Info,
}

/// Semantic severity for [`Ui::toast`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ToastKind {
    /// Informational toast.
    #[default]
    Info,
    /// Success toast.
    Ok,
    /// Warning toast.
    Warn,
    /// Error toast.
    Danger,
}

/// Configuration for [`Ui::text_field_with`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextFieldOptions<'a> {
    /// Placeholder text shown when empty.
    pub placeholder: &'a str,
    /// Optional leading icon name from `fe-theme`.
    pub icon: Option<&'a str>,
    /// Show a clear button when text is non-empty.
    pub clear_button: bool,
    /// Mask characters for password entry.
    pub password: bool,
}

/// Column definition for [`Ui::table_header`].
#[derive(Clone, Debug, PartialEq)]
pub struct TableColumn<'a> {
    /// Column heading text.
    pub title: &'a str,
    /// Column width in logical pixels.
    pub width: f32,
    /// Whether clicking the header toggles sort order.
    pub sortable: bool,
    /// Whether the column divider can be dragged.
    pub resizable: bool,
}

/// Sort direction for table columns.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SortOrder {
    /// Smallest or earliest first.
    #[default]
    Ascending,
    /// Largest or latest first.
    Descending,
}

/// Menu entry for menu bars and context menus.
#[derive(Clone, Debug, PartialEq)]
pub struct MenuItem {
    /// Display label.
    pub label: String,
    /// Optional icon name from `fe-theme`.
    pub icon: Option<String>,
    /// Optional shortcut hint such as `"Ctrl+S"`.
    pub shortcut: Option<String>,
    /// Optional check mark state.
    pub checked: Option<bool>,
    /// True when the entry can be activated.
    pub enabled: bool,
    /// Nested submenu items.
    pub submenu: Vec<MenuItem>,
}

impl MenuItem {
    /// Creates an enabled plain menu item.
    pub fn new(label: impl Into<String>) -> MenuItem {
        MenuItem {
            label: label.into(),
            icon: None,
            shortcut: None,
            checked: None,
            enabled: true,
            submenu: Vec::new(),
        }
    }

    /// Attaches a shortcut hint string.
    pub fn shortcut(mut self, shortcut: impl Into<String>) -> MenuItem {
        self.shortcut = Some(shortcut.into());
        self
    }

    /// Attaches a line icon name.
    pub fn icon(mut self, icon: impl Into<String>) -> MenuItem {
        self.icon = Some(icon.into());
        self
    }
}

/// One data series for [`Ui::line_chart`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChartSeries<'a> {
    /// Series legend label.
    pub label: &'a str,
    /// Sample values ordered oldest to newest.
    pub values: &'a [f32],
    /// Stroke color.
    pub color: Color,
}

/// Mode for the standard file chooser dialog.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FileChooserMode {
    /// Select an existing file to open.
    #[default]
    OpenFile,
    /// Choose a path to save a file.
    SaveFile,
    /// Choose an existing directory.
    ChooseDirectory,
}

/// Outcome returned by [`Ui::file_chooser`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum FileChooserResult {
    /// Dialog is still open.
    #[default]
    Pending,
    /// User confirmed a path.
    Selected(String),
    /// User cancelled the dialog.
    Cancelled,
}

/// Button set for [`Ui::message_box`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MessageBoxButtons {
    /// Single OK button.
    #[default]
    Ok,
    /// OK and Cancel buttons.
    OkCancel,
    /// Yes and No buttons.
    YesNo,
    /// Yes, No, and Cancel buttons.
    YesNoCancel,
}

/// Outcome returned by [`Ui::message_box`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MessageBoxResult {
    /// Still waiting for user response.
    #[default]
    None,
    /// OK pressed.
    Ok,
    /// Cancel pressed.
    Cancel,
    /// Yes pressed.
    Yes,
    /// No pressed.
    No,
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
        let text_style = self.fonts().label;
        let measured = self.measure_text(label, text_style);
        let width = (measured.w + metrics.space_3 * 2.0).max(metrics.control_height * 2.0);
        let rect = self.allocate(Size::new(width, metrics.control_height));
        let id = self.make_id(("button", label));
        let resp = self.interact(id, rect, true);
        self.record_widget(id, "button", label, rect);

        let (bg, border, fg) = match variant {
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
            ButtonStyle::Danger => (colors.danger, None, colors.on_danger),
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
                (bg, Some(colors.line_strong), colors.text)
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
            p.focus_ring(
                rect,
                metrics.radius_control,
                metrics.focus_width,
                metrics.focus_gap,
                colors.focus_ring,
            );
        }
        resp
    }

    /// Draws an icon-only button with an accessible label/tooltip string.
    pub fn icon_button(&mut self, icon_name: &str, tooltip: &str) -> Response {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let rect = self.allocate(Size::splat(metrics.control_height));
        let id = self.make_id(("icon_button", icon_name, tooltip));
        let resp = self.interact(id, rect, true);
        self.record_widget(id, "icon_button", tooltip, rect);

        let bg = if resp.pressed {
            colors.pressed
        } else if resp.hovered {
            colors.hover
        } else {
            Color::TRANSPARENT
        };
        let icon_side = metrics.icon_small;
        let icon_rect = RectF::new(
            rect.x + (rect.w - icon_side) * 0.5,
            rect.y + (rect.h - icon_side) * 0.5,
            icon_side,
            icon_side,
        );
        let mut p = self.painter();
        if bg != Color::TRANSPARENT {
            p.fill_round_rect(rect, metrics.radius_control, bg);
        }
        p.icon(icon_name, icon_rect, colors.text);
        if resp.keyboard_focused {
            p.focus_ring(
                rect,
                metrics.radius_control,
                metrics.focus_width,
                metrics.focus_gap,
                colors.focus_ring,
            );
        }
        resp
    }

    /// Draws a check box with label and toggles `checked` when activated.
    pub fn checkbox(&mut self, label: &str, checked: &mut bool) -> Response {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let style = self.fonts().body;
        let measured = self.measure_text(label, style);
        let width = metrics.check_size + metrics.space_2 + measured.w;
        let rect = self.allocate(Size::new(width, metrics.control_height));
        let id = self.make_id(("checkbox", label));
        let mut resp = self.interact(id, rect, true);
        if resp.clicked {
            *checked = !*checked;
            resp.changed = true;
        }
        self.record_widget(id, "checkbox", label, rect);

        let box_rect = RectF::new(
            rect.x,
            rect.y + (rect.h - metrics.check_size) * 0.5,
            metrics.check_size,
            metrics.check_size,
        );
        let mut p = self.painter();
        if *checked {
            p.fill_round_rect(box_rect, metrics.radius_small, colors.accent);
            p.icon("check", box_rect.inset(2.0), colors.on_accent);
        } else {
            p.fill_round_rect(box_rect, metrics.radius_small, colors.surface3);
            p.stroke_round_rect(
                box_rect,
                metrics.radius_small,
                metrics.line,
                colors.line_strong,
            );
        }
        p.text(
            Point::new(
                box_rect.right() + metrics.space_2,
                rect.y + (rect.h - measured.h) * 0.5,
            ),
            label,
            style,
        );
        if resp.keyboard_focused {
            p.focus_ring(
                box_rect,
                metrics.radius_small,
                metrics.focus_width,
                metrics.focus_gap,
                colors.focus_ring,
            );
        }
        resp
    }

    /// Draws a pill-shaped toggle switch with label and toggles `on` when activated.
    pub fn toggle(&mut self, label: &str, on: &mut bool) -> Response {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let style = self.fonts().body;
        let measured = self.measure_text(label, style);
        let width = metrics.switch_width + metrics.space_2 + measured.w;
        let rect = self.allocate(Size::new(width, metrics.control_height));
        let id = self.make_id(("toggle", label));
        let mut resp = self.interact(id, rect, true);
        if resp.clicked {
            *on = !*on;
            resp.changed = true;
        }
        self.record_widget(id, "toggle", label, rect);

        let track = RectF::new(
            rect.x,
            rect.y + (rect.h - metrics.switch_height) * 0.5,
            metrics.switch_width,
            metrics.switch_height,
        );
        let radius = metrics.switch_height * 0.5;
        let knob_r = (metrics.switch_height - 4.0) * 0.5;
        let knob_cx = if *on {
            track.right() - radius
        } else {
            track.x + radius
        };
        let mut p = self.painter();
        p.fill_round_rect(
            track,
            radius,
            if *on { colors.accent } else { colors.surface3 },
        );
        p.fill_circle(
            Point::new(knob_cx, track.y + radius),
            knob_r,
            if *on { colors.on_accent } else { colors.text },
        );
        p.text(
            Point::new(
                track.right() + metrics.space_2,
                rect.y + (rect.h - measured.h) * 0.5,
            ),
            label,
            style,
        );
        resp
    }

    /// Draws a radio option button that selects `selected = true` when clicked.
    pub fn radio(&mut self, label: &str, selected: bool) -> Response {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let style = self.fonts().body;
        let measured = self.measure_text(label, style);
        let width = metrics.check_size + metrics.space_2 + measured.w;
        let rect = self.allocate(Size::new(width, metrics.control_height));
        let id = self.make_id(("radio", label));
        let mut resp = self.interact(id, rect, true);
        if resp.clicked && !selected {
            resp.changed = true;
        }
        self.record_widget(id, "radio", label, rect);

        let r = metrics.check_size * 0.5;
        let center = Point::new(rect.x + r, rect.y + rect.h * 0.5);
        let mut p = self.painter();
        p.fill_circle(center, r, colors.surface3);
        p.stroke_circle(
            center,
            r,
            metrics.line,
            if selected {
                colors.accent
            } else {
                colors.line_strong
            },
        );
        if selected {
            p.fill_circle(center, r * 0.5, colors.accent);
        }
        p.text(
            Point::new(
                rect.x + metrics.check_size + metrics.space_2,
                rect.y + (rect.h - measured.h) * 0.5,
            ),
            label,
            style,
        );
        resp
    }

    /// Draws a horizontal segmented control over `options`, mutating `selected` index.
    pub fn segmented_control(&mut self, options: &[&str], selected: &mut usize) -> Response {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let count = options.len().max(1);
        let avail_w = self.available_size().w.min(count as f32 * 96.0);
        let rect = self.allocate(Size::new(avail_w, metrics.control_height));
        let root_id = self.make_id(("segmented", options.first().copied().unwrap_or("")));
        let mut combined = Response::new(root_id, rect);
        let seg_w = rect.w / count as f32;
        self.painter()
            .fill_round_rect(rect, metrics.radius_control, colors.surface2);
        for (i, &opt) in options.iter().enumerate() {
            let seg = RectF::new(rect.x + i as f32 * seg_w, rect.y, seg_w, rect.h);
            let seg_id = root_id.with_index(i);
            let mut resp = self.interact(seg_id, seg, true);
            self.record_widget(seg_id, "segment", opt, seg);
            if resp.clicked && *selected != i {
                *selected = i;
                resp.changed = true;
            }
            let is_sel = *selected == i;
            let text_style = self.fonts().label.color(
                if is_sel {
                    colors.on_accent
                } else {
                    colors.text
                }
                .premultiplied(),
            );
            let m = self.measure_text(opt, text_style);
            let mut p = self.painter();
            if is_sel {
                p.fill_round_rect(seg.inset(2.0), metrics.radius_small, colors.accent);
            }
            p.text(
                Point::new(seg.x + (seg.w - m.w) * 0.5, seg.y + (seg.h - m.h) * 0.5),
                opt,
                text_style,
            );
            combined = combined.union(&resp);
        }
        combined
    }

    /// Draws a horizontal slider over `min..=max` and updates `value`.
    pub fn slider(&mut self, label: &str, value: &mut f32, min: f32, max: f32) -> Response {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let width = self.available_size().w.clamp(120.0, 220.0);
        let rect = self.allocate(Size::new(width, metrics.control_height));
        let id = self.make_id(("slider", label));
        let mut resp = self.interact(id, rect, true);
        self.record_widget(id, "slider", label, rect);

        let span = (max - min).max(f32::EPSILON);
        if (resp.pressed || resp.dragged || resp.clicked)
            && let Some(pos) = self.input().pointer.pos
        {
            let t = ((pos.x - rect.x) / rect.w.max(1.0)).clamp(0.0, 1.0);
            let next = min + t * span;
            if (next - *value).abs() > f32::EPSILON {
                *value = next;
                resp.changed = true;
                self.request_repaint();
            }
        }
        let frac = ((*value - min) / span).clamp(0.0, 1.0);
        let track_y = rect.y + rect.h * 0.5 - 2.0;
        let track = RectF::new(rect.x, track_y, rect.w, 4.0);
        let fill = RectF::new(rect.x, track_y, rect.w * frac, 4.0);
        let mut p = self.painter();
        p.fill_round_rect(track, 2.0, colors.surface3);
        p.fill_round_rect(fill, 2.0, colors.accent);
        p.fill_circle(
            Point::new(rect.x + rect.w * frac, rect.y + rect.h * 0.5),
            7.0,
            colors.accent,
        );
        resp
    }

    /// Draws a numeric input field clamped to `min..=max`.
    pub fn number_field(&mut self, label: &str, value: &mut f64, min: f64, max: f64) -> Response {
        let mut text = format!("{value}");
        let mut resp = self.text_field(label, &mut text);
        if resp.changed
            && let Ok(parsed) = text.trim().parse::<f64>()
        {
            *value = parsed.clamp(min, max);
        } else {
            resp.changed = false;
        }
        resp
    }

    /// Draws a determinate progress bar for `fraction` in `0.0..=1.0`.
    pub fn progress_bar(&mut self, fraction: f32) -> Response {
        let colors = *self.colors();
        let width = self.available_size().w.max(80.0);
        let rect = self.allocate(Size::new(width, 8.0));
        let id = self.make_id(("progress_bar", rect.y.to_bits()));
        self.record_widget(id, "progress_bar", "", rect);
        let f = fraction.clamp(0.0, 1.0);
        let mut p = self.painter();
        p.fill_round_rect(rect, 4.0, colors.surface3);
        if f > 0.0 {
            p.fill_round_rect(
                RectF::new(rect.x, rect.y, rect.w * f, rect.h),
                4.0,
                colors.accent,
            );
        }
        Response::new(id, rect)
    }

    /// Draws an indeterminate activity spinner.
    pub fn spinner(&mut self) -> Response {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let rect = self.allocate(Size::splat(metrics.icon));
        let id = self.make_id(("spinner", rect.x.to_bits(), rect.y.to_bits()));
        self.record_widget(id, "spinner", "", rect);
        let center = rect.center();
        let mut p = self.painter();
        p.stroke_circle(center, metrics.icon * 0.4, 2.0, colors.accent);
        Response::new(id, rect)
    }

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
        let width = self.available_size().w.clamp(120.0, 280.0);
        let rect = self.allocate(Size::new(width, metrics.control_height));
        let id = self.make_id(("text_field", label));
        let mut resp = self.interact(id, rect, true);
        self.record_widget(id, "text_field", label, rect);

        let typed = self.input().text.clone();
        let backspace = self.input().key_pressed_or_repeat(KEY_BACKSPACE);
        let delete = self.input().key_pressed_or_repeat(KEY_DELETE);
        let left = self.input().key_pressed_or_repeat(KEY_LEFT);
        let right = self.input().key_pressed_or_repeat(KEY_RIGHT);
        let home = self.input().key_pressed(KEY_HOME);
        let end = self.input().key_pressed(KEY_END);
        let shift = self.input().modifiers.shift;

        if resp.focused {
            let buf = self
                .state_mut()
                .get_or_insert_with(id, || EditBuffer::from_text(text));
            if buf.as_str() != text.as_str() {
                buf.set_text(text);
            }
            let mut changed = false;
            if !typed.is_empty() {
                changed |= buf.insert(&typed);
            }
            if backspace {
                changed |= buf.delete_backward();
            }
            if delete {
                changed |= buf.delete_forward();
            }
            if left {
                buf.move_left(shift);
            }
            if right {
                buf.move_right(shift);
            }
            if home {
                buf.move_line_start(shift);
            }
            if end {
                buf.move_line_end(shift);
            }
            if changed {
                *text = buf.as_str().to_string();
                resp.changed = true;
                self.request_repaint();
            }
        }

        let display_text: String = if text.is_empty() {
            options.placeholder.to_string()
        } else if options.password {
            "*".repeat(text.chars().count())
        } else {
            text.clone()
        };
        let text_color = if text.is_empty() {
            colors.text3
        } else {
            colors.text
        };
        let style = self.fonts().body.color(text_color.premultiplied());
        let mut p = self.painter();
        p.fill_round_rect(rect, metrics.radius_control, colors.surface3);
        p.stroke_round_rect(
            rect,
            metrics.radius_control,
            metrics.line,
            if resp.focused {
                colors.accent
            } else {
                colors.line_strong
            },
        );
        let text_x = rect.x + metrics.space_2;
        let text_y = rect.y + (rect.h - style.size * 1.35) * 0.5;
        let layout_opts = LayoutOptions {
            max_width: Some((rect.w - metrics.space_4).max(0.0)),
            ellipsis: Ellipsis::End,
            align: Align::Left,
            wrap: Wrap::None,
            ..LayoutOptions::default()
        };
        p.text_layout(
            Point::new(text_x, text_y),
            display_text,
            style,
            &layout_opts,
        );
        if resp.keyboard_focused {
            p.focus_ring(
                rect,
                metrics.radius_control,
                metrics.focus_width,
                metrics.focus_gap,
                colors.focus_ring,
            );
        }
        resp
    }

    /// Draws a search input field with a search icon and placeholder.
    pub fn search_field(&mut self, query: &mut String, placeholder: &str) -> Response {
        let opts = TextFieldOptions {
            placeholder,
            icon: Some("search"),
            clear_button: true,
            password: false,
        };
        self.text_field_with("search", query, &opts)
    }

    /// Draws a multi-line editable text area backed by an [`EditBuffer`].
    pub fn text_area(&mut self, id: Id, buffer: &mut EditBuffer, height: f32) -> Response {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let width = self.available_size().w.max(160.0);
        let rect = self.allocate(Size::new(width, height.max(metrics.control_height * 2.0)));
        let mut resp = self.interact(id, rect, true);
        self.record_widget(id, "text_area", "", rect);

        if resp.focused {
            if !self.input().text.is_empty() {
                let s = self.input().text.clone();
                resp.changed |= buffer.insert(&s);
            }
            if self.input().key_pressed_or_repeat(KEY_BACKSPACE) {
                resp.changed |= buffer.delete_backward();
            }
            if self.input().key_pressed_or_repeat(KEY_DELETE) {
                resp.changed |= buffer.delete_forward();
            }
            if resp.changed {
                self.request_repaint();
            }
        }
        let style = self.fonts().body;
        let mut p = self.painter();
        p.fill_round_rect(rect, metrics.radius_control, colors.surface3);
        p.stroke_round_rect(
            rect,
            metrics.radius_control,
            metrics.line,
            if resp.focused {
                colors.accent
            } else {
                colors.line_strong
            },
        );
        let opts = LayoutOptions {
            max_width: Some((rect.w - metrics.space_4).max(0.0)),
            wrap: Wrap::Word,
            ..LayoutOptions::default()
        };
        p.with_clip(rect.inset(metrics.line), |cp| {
            cp.text_layout(
                Point::new(rect.x + metrics.space_2, rect.y + metrics.space_2),
                buffer.as_str(),
                style,
                &opts,
            );
        });
        resp
    }

    /// Draws a combo box selector over `items` (stub baseline cycles on click until Track 19 adds popup menu).
    pub fn combo_box(&mut self, label: &str, items: &[&str], selected: &mut usize) -> Response {
        let current = items.get(*selected).copied().unwrap_or(label);
        let mut resp = self.button(current);
        if resp.clicked && !items.is_empty() {
            *selected = (*selected + 1) % items.len();
            resp.changed = true;
        }
        resp
    }

    /// Draws a list row with optional icon and selection highlight.
    pub fn list_item(&mut self, label: &str, icon: Option<&str>, selected: bool) -> Response {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let width = self.available_size().w.max(120.0);
        let rect = self.allocate(Size::new(width, metrics.row_height));
        let id = self.make_id(("list_item", label));
        let resp = self.interact(id, rect, true);
        self.record_widget(id, "list_item", label, rect);

        let bg = if selected {
            colors.selection
        } else if resp.hovered {
            colors.hover
        } else {
            Color::TRANSPARENT
        };
        let style = self.fonts().body;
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
            p.icon(icon_name, ir, colors.text2);
            tx = ir.right() + metrics.space_2;
        }
        p.text(
            Point::new(tx, rect.y + (rect.h - style.size * 1.35) * 0.5),
            label,
            style,
        );
        resp
    }

    /// Draws a sidebar navigation item with icon and active state.
    pub fn sidebar_item(&mut self, label: &str, icon: &str, active: bool) -> Response {
        self.list_item(label, Some(icon), active)
    }

    /// Draws a horizontal tab strip and updates `active` tab index.
    pub fn tabs(&mut self, titles: &[&str], active: &mut usize) -> Response {
        self.segmented_control(titles, active)
    }

    /// Draws clickable path breadcrumbs and returns the clicked segment index, if any.
    pub fn breadcrumbs(&mut self, segments: &[&str]) -> Option<usize> {
        let mut clicked = None;
        self.row(|ui| {
            for (i, &seg) in segments.iter().enumerate() {
                if i > 0 {
                    ui.label_styled("/", LabelStyle::Secondary);
                }
                if ui.flat_button(seg).clicked {
                    clicked = Some(i);
                }
            }
        });
        clicked
    }

    /// Draws a 1-pixel horizontal separator line.
    pub fn separator(&mut self) {
        let colors = *self.colors();
        let width = self.available_size().w.max(1.0);
        let rect = self.allocate(Size::new(width, 1.0));
        self.painter().hline(rect.x, rect.y, rect.w, colors.line);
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
            crate::geom::Direction::Horizontal => (content_size.w + pad.horizontal()).min(avail.w),
            crate::geom::Direction::Vertical => avail.w,
        };
        let card_rect = self.allocate(Size::new(
            card_w,
            (content_size.h + pad.vertical()).max(metrics.control_height),
        ));
        let mut p = self.painter();
        p.stroke_round_rect(card_rect, metrics.radius_window, metrics.line, colors.line);
        card_rect
    }

    /// Draws a collapsible section header and renders `f` when `open` is true.
    pub fn collapsible(
        &mut self,
        title: &str,
        open: &mut bool,
        f: impl FnOnce(&mut Ui<'_>),
    ) -> Response {
        let resp = self.flat_button(title);
        if resp.clicked {
            *open = !*open;
        }
        if *open {
            self.column(f);
        }
        resp
    }

    /// Draws a small status pill badge.
    pub fn badge(&mut self, text: &str, tone: BadgeTone) -> Response {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let (bg, fg) = match tone {
            BadgeTone::Neutral => (colors.surface3, colors.text2),
            BadgeTone::Accent => (colors.accent_soft, colors.accent_text),
            BadgeTone::Copper => (colors.copper_soft, colors.copper_text),
            BadgeTone::Ok => (colors.ok_soft, colors.ok_text),
            BadgeTone::Warn => (colors.warn_soft, colors.warn_text),
            BadgeTone::Danger => (colors.danger_soft, colors.danger_text),
            BadgeTone::Info => (colors.info_soft, colors.info_text),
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
        p.text(
            Point::new(
                rect.x + metrics.space_2 * 0.75,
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
        let style = self.fonts().caption;
        let right_m = self.measure_text(right, style);
        let mut p = self.painter();
        p.fill_rect(rect, colors.surface2);
        p.hline(rect.x, rect.y, rect.w, colors.line);
        p.text(
            Point::new(rect.x + metrics.space_2, rect.y + 5.0),
            left,
            style,
        );
        p.text(
            Point::new(
                (rect.right() - right_m.w - metrics.space_2).max(rect.x),
                rect.y + 5.0,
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
        let rect = self.allocate(Size::new(self.available_size().w, 120.0));
        let icon_rect = RectF::new(
            rect.x + (rect.w - metrics.icon_large) * 0.5,
            rect.y + metrics.space_3,
            metrics.icon_large,
            metrics.icon_large,
        );
        let title_style = self.fonts().emphasis;
        let detail_style = self.fonts().caption;
        let tm = self.measure_text(title, title_style);
        let dm = self.measure_text(detail, detail_style);
        let mut p = self.painter();
        p.icon(icon, icon_rect, colors.text3);
        p.text(
            Point::new(
                rect.x + (rect.w - tm.w) * 0.5,
                icon_rect.bottom() + metrics.space_2,
            ),
            title,
            title_style,
        );
        p.text(
            Point::new(
                rect.x + (rect.w - dm.w) * 0.5,
                icon_rect.bottom() + metrics.space_2 + tm.h + metrics.space_1,
            ),
            detail,
            detail_style,
        );
        rect
    }

    /// Shows a tooltip near the pointer when `response.hovered` is true.
    pub fn tooltip(&mut self, response: &Response, text: &str) {
        if !response.hovered {
            return;
        }
        let metrics = *self.metrics();
        let colors = *self.colors();
        let style = self
            .fonts()
            .caption
            .color(colors.tooltip_text.premultiplied());
        let measured = self.measure_text(text, style);
        let rect = RectF::new(
            response.rect.x,
            response.rect.bottom() + metrics.space_1,
            measured.w + metrics.space_3,
            measured.h + metrics.space_2,
        );
        let mut p = self.painter();
        p.fill_round_rect(rect, metrics.radius_small, colors.tooltip);
        p.stroke_round_rect(
            rect,
            metrics.radius_small,
            metrics.line,
            colors.tooltip_border,
        );
        p.text(
            Point::new(rect.x + metrics.space_2 * 0.75, rect.y + metrics.space_1),
            text,
            style,
        );
    }

    /// Draws an inline notification toast banner.
    pub fn toast(&mut self, message: &str, kind: ToastKind) -> Response {
        let tone = match kind {
            ToastKind::Info => BadgeTone::Info,
            ToastKind::Ok => BadgeTone::Ok,
            ToastKind::Warn => BadgeTone::Warn,
            ToastKind::Danger => BadgeTone::Danger,
        };
        self.badge(message, tone)
    }

    /// Draws a premultiplied `fe-image::Image` scaled into `size`.
    pub fn image_view(&mut self, image: &fe_image::Image, size: Size) -> Response {
        let rect = self.allocate(size);
        let id = self.make_id(("image_view", image.width, image.height));
        let resp = self.interact(id, rect, false);
        self.record_widget(id, "image_view", "", rect);
        self.painter().image(rect, image);
        resp
    }

    /// Draws a multi-series line chart (used by the system monitor).
    pub fn line_chart(&mut self, series: &[ChartSeries<'_>], size: Size) -> Response {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let rect = self.allocate(size);
        let id = self.make_id(("line_chart", series.len()));
        self.record_widget(id, "line_chart", "", rect);

        let mut p = self.painter();
        p.fill_round_rect(rect, metrics.radius_control, colors.surface2);
        p.stroke_round_rect(rect, metrics.radius_control, metrics.line, colors.line);
        let inner = rect.inset(metrics.space_2);
        for s in series {
            if s.values.len() < 2 {
                continue;
            }
            let max_v = s.values.iter().copied().fold(1.0_f32, f32::max);
            let step = inner.w / (s.values.len() - 1) as f32;
            for i in 0..s.values.len() - 1 {
                let x0 = inner.x + i as f32 * step;
                let y0 = inner.bottom() - (s.values[i].max(0.0) / max_v).clamp(0.0, 1.0) * inner.h;
                let x1 = inner.x + (i + 1) as f32 * step;
                let y1 =
                    inner.bottom() - (s.values[i + 1].max(0.0) / max_v).clamp(0.0, 1.0) * inner.h;
                p.line(Point::new(x0, y0), Point::new(x1, y1), 1.75, s.color);
            }
        }
        Response::new(id, rect)
    }

    /// Draws a horizontal bar meter with a label and normalized fraction in `0.0..=1.0`.
    pub fn bar_meter(&mut self, label: &str, fraction: f32) -> Response {
        let mut resp = self.label_styled(label, LabelStyle::Caption);
        resp = resp.union(&self.progress_bar(fraction));
        resp
    }

    /// Draws a swatch color picker stub (Track 19 adds full HSV/palette picker).
    pub fn color_picker(&mut self, label: &str, color: &mut Color) -> Response {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let rect = self.allocate(Size::new(metrics.control_height, metrics.control_height));
        let id = self.make_id(("color_picker", label));
        let resp = self.interact(id, rect, true);
        self.record_widget(id, "color_picker", label, rect);
        let mut p = self.painter();
        p.fill_round_rect(rect, metrics.radius_control, *color);
        p.stroke_round_rect(
            rect,
            metrics.radius_control,
            metrics.line,
            colors.line_strong,
        );
        resp
    }

    /// Draws a sortable table header row and returns the clicked column index, if any.
    pub fn table_header(
        &mut self,
        columns: &[TableColumn<'_>],
        sort_col: Option<usize>,
        _order: SortOrder,
    ) -> Option<usize> {
        let metrics = *self.metrics();
        let colors = *self.colors();
        let total_w: f32 = columns.iter().map(|c| c.width).sum();
        let rect = self.allocate(Size::new(
            total_w.max(self.available_size().w),
            metrics.row_height,
        ));
        self.painter().fill_rect(rect, colors.surface2);
        let mut x = rect.x;
        let mut clicked = None;
        for (i, col) in columns.iter().enumerate() {
            let cell = RectF::new(x, rect.y, col.width, rect.h);
            let id = self.make_id(("table_col", col.title, i));
            let resp = self.interact(id, cell, col.sortable);
            self.record_widget(id, "table_column", col.title, cell);
            if col.sortable && resp.clicked {
                clicked = Some(i);
            }
            let style = if sort_col == Some(i) {
                self.fonts()
                    .strong
                    .color(colors.accent_text.premultiplied())
            } else {
                self.fonts().strong
            };
            self.painter().text(
                Point::new(
                    cell.x + metrics.space_2,
                    cell.y + (cell.h - style.size * 1.35) * 0.5,
                ),
                col.title,
                style,
            );
            x += col.width;
        }
        clicked
    }

    /// Draws a top menu bar stub returning the activated top-level menu label, if any.
    pub fn menu_bar(&mut self, menus: &[&str]) -> Option<usize> {
        let mut activated = None;
        self.row(|ui| {
            for (i, &name) in menus.iter().enumerate() {
                if ui.flat_button(name).clicked {
                    activated = Some(i);
                }
            }
        });
        activated
    }

    /// Draws a context menu stub when `open` is true and returns the clicked item index.
    pub fn context_menu(&mut self, open: &mut bool, items: &[MenuItem]) -> Option<usize> {
        if !*open {
            return None;
        }
        let mut chosen = None;
        for (i, item) in items.iter().enumerate() {
            let resp = self.with_disabled_ret(!item.enabled, |ui| ui.flat_button(&item.label));
            if resp.clicked {
                chosen = Some(i);
                *open = false;
            }
        }
        chosen
    }

    /// Draws an inline modal message box and returns which button was pressed.
    pub fn message_box(
        &mut self,
        title: &str,
        body: &str,
        buttons: MessageBoxButtons,
    ) -> MessageBoxResult {
        let mut result = MessageBoxResult::None;
        self.card(|ui| {
            ui.label_styled(title, LabelStyle::DialogTitle);
            ui.label(body);
            ui.row(|row| match buttons {
                MessageBoxButtons::Ok => {
                    if row.primary_button("OK").clicked {
                        result = MessageBoxResult::Ok;
                    }
                }
                MessageBoxButtons::OkCancel => {
                    if row.button("Cancel").clicked {
                        result = MessageBoxResult::Cancel;
                    }
                    if row.primary_button("OK").clicked {
                        result = MessageBoxResult::Ok;
                    }
                }
                MessageBoxButtons::YesNo => {
                    if row.button("No").clicked {
                        result = MessageBoxResult::No;
                    }
                    if row.primary_button("Yes").clicked {
                        result = MessageBoxResult::Yes;
                    }
                }
                MessageBoxButtons::YesNoCancel => {
                    if row.button("Cancel").clicked {
                        result = MessageBoxResult::Cancel;
                    }
                    if row.button("No").clicked {
                        result = MessageBoxResult::No;
                    }
                    if row.primary_button("Yes").clicked {
                        result = MessageBoxResult::Yes;
                    }
                }
            });
        });
        result
    }

    /// Draws a baseline file chooser dialog stub (Track 19 adds directory browsing and preview).
    pub fn file_chooser(
        &mut self,
        mode: FileChooserMode,
        path_input: &mut String,
    ) -> FileChooserResult {
        let title = match mode {
            FileChooserMode::OpenFile => "Open file",
            FileChooserMode::SaveFile => "Save file",
            FileChooserMode::ChooseDirectory => "Choose folder",
        };
        let mut result = FileChooserResult::Pending;
        self.card(|ui| {
            ui.label_styled(title, LabelStyle::DialogTitle);
            ui.text_field("Path", path_input);
            ui.row(|row| {
                if row.button("Cancel").clicked {
                    result = FileChooserResult::Cancelled;
                }
                if row.primary_button("Select").clicked && !path_input.is_empty() {
                    result = FileChooserResult::Selected(path_input.clone());
                }
            });
        });
        result
    }

    fn with_disabled_ret<R>(&mut self, disabled: bool, f: impl FnOnce(&mut Ui<'_>) -> R) -> R {
        let prev = self.style().enabled;
        if disabled {
            self.style_mut().enabled = false;
        }
        let out = f(self);
        self.style_mut().enabled = prev;
        out
    }
}

fn resolve_label_style(ui: &Ui<'_>, kind: LabelStyle) -> TextStyle {
    let f = ui.fonts();
    let c = ui.colors();
    match kind {
        LabelStyle::Body => f.body,
        LabelStyle::Caption => f.caption,
        LabelStyle::Strong => f.strong,
        LabelStyle::Emphasis => f.emphasis,
        LabelStyle::DialogTitle => f.dialog_title,
        LabelStyle::SectionTitle => f.section_title,
        LabelStyle::PageTitle => f.page_title,
        LabelStyle::Mono => f.mono,
        LabelStyle::Secondary => f.body.color(c.text2.premultiplied()),
        LabelStyle::Accent => f.body.color(c.accent_text.premultiplied()),
        LabelStyle::Ok => f.body.color(c.ok_text.premultiplied()),
        LabelStyle::Warn => f.body.color(c.warn_text.premultiplied()),
        LabelStyle::Danger => f.body.color(c.danger_text.premultiplied()),
    }
}
