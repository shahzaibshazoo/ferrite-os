//! Graphical user interface for the Ferrite OS calculator (`calculator`).
//!
//! Built exclusively on `fe-ui`, supporting Standard, Scientific, Programmer,
//! and Unit Converter modes with exact decimal arithmetic, interactive bit
//! inspection, reusable history, memory registers, clipboard copy/paste, and
//! full keyboard and mouse operation.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::time::Duration;

use fe_abi::input::{KEY_BACKSPACE, KEY_DOWN, KEY_ENTER, KEY_ESC, KEY_KPENTER, KEY_UP};
use fe_font::{Align, Ellipsis, LayoutOptions, TextStyle, Wrap, layout_text};
use fe_gfx::{Color, Point, RectF};
use fe_ui::{
    App, BadgeTone, ButtonStyle, CrossAlign, Edges, LabelStyle, Length, MainAlign, Size,
    StackLayout, TextFieldOptions, ToastKind, Ui, UiEvent,
};

use crate::config::CalcConfig;
use crate::decimal::{Decimal, DecimalError};
use crate::engine::{
    AngleUnit, CalcError, EvalContext, EvalResult, NumBase, ProgEvalResult, WordSize, eval_expr,
    eval_programmer, format_prog_plain,
};
use crate::units::{UnitCategory, convert_unit};

const MAX_HISTORY: usize = 64;

fn inset_xy(rect: RectF, dx: f32, dy: f32) -> RectF {
    RectF::new(
        rect.x + dx,
        rect.y + dy,
        (rect.w - 2.0 * dx).max(0.0),
        (rect.h - 2.0 * dy).max(0.0),
    )
}

fn single_line_opts(max_width: f32, align: Align) -> LayoutOptions {
    LayoutOptions {
        max_width: Some(max_width.max(8.0)),
        wrap: Wrap::None,
        align,
        ellipsis: Ellipsis::End,
        max_lines: Some(1),
        ..LayoutOptions::default()
    }
}

fn decimal_err_text(err: DecimalError) -> String {
    match err {
        DecimalError::DivisionByZero => String::from("Cannot divide by zero"),
        DecimalError::Overflow => String::from("Result is too large to represent"),
        DecimalError::InvalidNumber => String::from("Invalid unit or number"),
    }
}

/// Active calculator workspace mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalcMode {
    Standard,
    Scientific,
    Programmer,
    Converter,
}

impl CalcMode {
    pub const ALL: [CalcMode; 4] = [
        CalcMode::Standard,
        CalcMode::Scientific,
        CalcMode::Programmer,
        CalcMode::Converter,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            CalcMode::Standard => "standard",
            CalcMode::Scientific => "scientific",
            CalcMode::Programmer => "programmer",
            CalcMode::Converter => "converter",
        }
    }

    pub const fn index(self) -> usize {
        match self {
            CalcMode::Standard => 0,
            CalcMode::Scientific => 1,
            CalcMode::Programmer => 2,
            CalcMode::Converter => 3,
        }
    }

    pub const fn from_index(idx: usize) -> CalcMode {
        match idx {
            0 => CalcMode::Standard,
            1 => CalcMode::Scientific,
            2 => CalcMode::Programmer,
            _ => CalcMode::Converter,
        }
    }

    pub fn from_str_opt(s: &str) -> Option<CalcMode> {
        match s.trim().to_ascii_lowercase().as_str() {
            "standard" | "std" => Some(CalcMode::Standard),
            "scientific" | "sci" => Some(CalcMode::Scientific),
            "programmer" | "prog" => Some(CalcMode::Programmer),
            "converter" | "units" | "unit" => Some(CalcMode::Converter),
            _ => None,
        }
    }
}

/// One completed evaluation recorded in history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryEntry {
    pub mode: CalcMode,
    pub expression: String,
    pub result: String,
    pub prog_base: Option<NumBase>,
}

/// Main `fe-ui` application state for `calculator`.
pub struct CalcApp {
    config: CalcConfig,
    persist_config: bool,
    config_dirty: bool,
    last_window_size: (u32, u32),

    // Standard / Scientific state
    expression: String,
    previous_expr: String,
    last_result: Option<EvalResult>,
    last_error: Option<String>,
    just_evaluated: bool,
    memory: Decimal,
    sci_inverse: bool,

    // Programmer state
    prog_expr: String,
    prog_previous_expr: String,
    prog_result: ProgEvalResult,
    prog_error: Option<String>,
    prog_just_evaluated: bool,

    // Unit Converter state
    unit_input: String,
    unit_result: Option<String>,
    unit_error: Option<String>,

    // History & UI feedback
    history: Vec<HistoryEntry>,
    history_cursor: Option<usize>,
    pending_paste: bool,
    toast_msg: Option<(String, ToastKind, f32)>,
    focus_input_next: bool,
}

impl CalcApp {
    /// Construct a new calculator application from persisted settings.
    pub fn new(config: CalcConfig) -> CalcApp {
        Self::new_with_persistence(config, true)
    }

    /// Construct a calculator application with optional disk config saving
    /// (disabled in automated UI tests so tests never touch host `~/.config`).
    pub fn new_with_persistence(config: CalcConfig, persist_config: bool) -> CalcApp {
        let prog_result = ProgEvalResult::from_raw(0, config.prog_word_size, config.prog_signed);
        let mut app = CalcApp {
            last_window_size: (config.window_width, config.window_height),
            config,
            persist_config,
            config_dirty: false,
            expression: String::new(),
            previous_expr: String::new(),
            last_result: None,
            last_error: None,
            just_evaluated: false,
            memory: Decimal::ZERO,
            sci_inverse: false,
            prog_expr: String::new(),
            prog_previous_expr: String::new(),
            prog_result,
            prog_error: None,
            prog_just_evaluated: false,
            unit_input: String::from("1"),
            unit_result: None,
            unit_error: None,
            history: Vec::new(),
            history_cursor: None,
            pending_paste: false,
            toast_msg: None,
            focus_input_next: true,
        };
        app.recompute_unit_conversion();
        app
    }

    pub fn mode(&self) -> CalcMode {
        self.config.mode
    }

    pub fn set_mode(&mut self, mode: CalcMode) {
        if self.config.mode != mode {
            self.config.mode = mode;
            self.config_dirty = true;
            self.focus_input_next = true;
        }
    }

    pub fn expression(&self) -> &str {
        &self.expression
    }

    pub fn last_result_text(&self) -> Option<&str> {
        self.last_result.as_ref().map(|r| r.formatted.as_str())
    }

    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    pub fn memory(&self) -> Decimal {
        self.memory
    }

    pub fn prog_result(&self) -> &ProgEvalResult {
        &self.prog_result
    }

    pub fn prog_error(&self) -> Option<&str> {
        self.prog_error.as_deref()
    }

    pub fn unit_result(&self) -> Option<&str> {
        self.unit_result.as_deref()
    }

    pub fn history(&self) -> &[HistoryEntry] {
        &self.history
    }

    pub fn config(&self) -> &CalcConfig {
        &self.config
    }

    fn show_toast(&mut self, msg: impl Into<String>, kind: ToastKind) {
        self.toast_msg = Some((msg.into(), kind, 2.5));
    }

    fn eval_context(&self) -> EvalContext {
        EvalContext {
            angle_unit: self.config.angle_unit,
            last_ans: self.last_result.as_ref().map(|r| r.decimal),
            memory: self.memory,
        }
    }

    fn live_preview_decimal(&self) -> Result<Option<EvalResult>, CalcError> {
        if self.expression.trim().is_empty() {
            return Ok(None);
        }
        eval_expr(&self.expression, self.eval_context()).map(Some)
    }

    fn commit_decimal_eval(&mut self) {
        let trimmed = self.expression.trim().to_string();
        if trimmed.is_empty() {
            self.last_error = None;
            return;
        }
        match eval_expr(&trimmed, self.eval_context()) {
            Ok(res) => {
                self.previous_expr = trimmed.clone();
                self.push_history(self.config.mode, trimmed, res.formatted.clone(), None);
                self.expression = res.formatted.clone();
                self.last_result = Some(res);
                self.last_error = None;
                self.just_evaluated = true;
                self.history_cursor = None;
            }
            Err(err) => {
                self.last_error = Some(err.to_string());
                self.just_evaluated = false;
            }
        }
    }

    fn commit_prog_eval(&mut self) {
        let trimmed = self.prog_expr.trim().to_string();
        if trimmed.is_empty() {
            self.prog_result =
                ProgEvalResult::from_raw(0, self.config.prog_word_size, self.config.prog_signed);
            self.prog_error = None;
            return;
        }
        match eval_programmer(
            &trimmed,
            self.config.prog_base,
            self.config.prog_word_size,
            self.config.prog_signed,
        ) {
            Ok(res) => {
                let plain = res.raw_literal_for(self.config.prog_base);
                self.prog_previous_expr = trimmed.clone();
                self.push_history(
                    CalcMode::Programmer,
                    format!("{} ({})", trimmed, self.config.prog_base.label()),
                    format!(
                        "{} ({})",
                        res.formatted_for(self.config.prog_base),
                        self.config.prog_base.label()
                    ),
                    Some(self.config.prog_base),
                );
                self.prog_expr = plain;
                self.prog_result = res;
                self.prog_error = None;
                self.prog_just_evaluated = true;
            }
            Err(err) => {
                self.prog_error = Some(err.to_string());
                self.prog_just_evaluated = false;
            }
        }
    }

    fn refresh_prog_live(&mut self) {
        let trimmed = self.prog_expr.trim();
        if trimmed.is_empty() {
            self.prog_result =
                ProgEvalResult::from_raw(0, self.config.prog_word_size, self.config.prog_signed);
            self.prog_error = None;
            return;
        }
        match eval_programmer(
            trimmed,
            self.config.prog_base,
            self.config.prog_word_size,
            self.config.prog_signed,
        ) {
            Ok(res) => {
                self.prog_result = res;
                self.prog_error = None;
            }
            Err(err) => {
                self.prog_error = Some(err.to_string());
            }
        }
    }

    fn recompute_unit_conversion(&mut self) {
        let trimmed = self.unit_input.trim();
        if trimmed.is_empty() {
            self.unit_result = None;
            self.unit_error = None;
            return;
        }
        let parsed = Decimal::parse(trimmed).ok().or_else(|| {
            eval_expr(trimmed, self.eval_context())
                .ok()
                .map(|r| r.decimal)
        });
        match parsed {
            Some(val) => match convert_unit(
                self.config.unit_category,
                val,
                self.config.unit_from,
                self.config.unit_to,
            ) {
                Ok(out) => {
                    self.unit_result = Some(out.format_display());
                    self.unit_error = None;
                }
                Err(err) => {
                    self.unit_result = None;
                    self.unit_error = Some(decimal_err_text(err));
                }
            },
            None => {
                self.unit_result = None;
                self.unit_error = Some(String::from("Enter a valid number or expression"));
            }
        }
    }

    fn push_history(
        &mut self,
        mode: CalcMode,
        expression: String,
        result: String,
        prog_base: Option<NumBase>,
    ) {
        if let Some(first) = self.history.first()
            && first.mode == mode
            && first.expression == expression
            && first.result == result
            && first.prog_base == prog_base
        {
            return;
        }
        self.history.insert(
            0,
            HistoryEntry {
                mode,
                expression,
                result,
                prog_base,
            },
        );
        if self.history.len() > MAX_HISTORY {
            self.history.truncate(MAX_HISTORY);
        }
    }

    fn current_copy_text(&self) -> String {
        match self.config.mode {
            CalcMode::Standard | CalcMode::Scientific => {
                if let Ok(Some(res)) = self.live_preview_decimal() {
                    res.formatted
                } else if let Some(res) = &self.last_result {
                    res.formatted.clone()
                } else {
                    self.expression.clone()
                }
            }
            CalcMode::Programmer => self.prog_result.raw_literal_for(self.config.prog_base),
            CalcMode::Converter => self
                .unit_result
                .clone()
                .unwrap_or_else(|| self.unit_input.clone()),
        }
    }

    fn apply_paste_text(&mut self, raw: &str) {
        let cleaned: String = raw
            .chars()
            .filter(|&c| !c.is_control() && c != '\n' && c != '\r')
            .take(256)
            .collect();
        let trimmed = cleaned.trim();
        if trimmed.is_empty() {
            return;
        }
        match self.config.mode {
            CalcMode::Standard | CalcMode::Scientific => {
                if self.just_evaluated {
                    self.expression.clear();
                    self.just_evaluated = false;
                }
                self.expression.push_str(trimmed);
                self.last_error = None;
            }
            CalcMode::Programmer => {
                if self.prog_just_evaluated || self.prog_expr == "0" {
                    self.prog_expr.clear();
                    self.prog_just_evaluated = false;
                }
                self.prog_expr.push_str(trimmed);
                self.refresh_prog_live();
            }
            CalcMode::Converter => {
                self.unit_input = String::from(trimmed);
                self.recompute_unit_conversion();
            }
        }
        self.show_toast("Pasted from clipboard", ToastKind::Info);
    }

    fn insert_decimal_token(&mut self, token: &str, replace_after_eval: bool) {
        if self.just_evaluated && replace_after_eval {
            self.expression.clear();
        }
        self.just_evaluated = false;
        self.expression.push_str(token);
        self.last_error = None;
    }

    fn insert_prog_token(&mut self, token: &str, is_digit: bool) {
        if is_digit && (self.prog_just_evaluated || self.prog_expr == "0") {
            self.prog_expr.clear();
        }
        self.prog_just_evaluated = false;
        self.prog_expr.push_str(token);
        self.refresh_prog_live();
    }

    fn toggle_sign_decimal(&mut self) {
        let trimmed = self.expression.trim();
        if trimmed.is_empty() {
            self.expression.push('-');
        } else if let Some(rest) = trimmed.strip_prefix('-') {
            self.expression = String::from(rest);
        } else if trimmed.contains(' ')
            || trimmed.contains('+')
            || trimmed.contains('*')
            || trimmed.contains('/')
        {
            self.expression = format!("-({trimmed})");
        } else {
            self.expression = format!("-{trimmed}");
        }
        self.just_evaluated = false;
        self.last_error = None;
    }

    fn active_decimal_for_memory(&self) -> Option<Decimal> {
        if let Ok(Some(res)) = self.live_preview_decimal() {
            Some(res.decimal)
        } else {
            self.last_result.as_ref().map(|r| r.decimal)
        }
    }

    fn switch_prog_base(&mut self, new_base: NumBase) {
        if self.config.prog_base == new_base {
            return;
        }
        let current_raw = self.prog_result.raw;
        self.config.prog_base = new_base;
        self.config_dirty = true;
        self.prog_expr = format_prog_plain(
            current_raw,
            self.config.prog_word_size,
            self.config.prog_signed,
            new_base,
        );
        self.prog_error = None;
        self.prog_just_evaluated = false;
    }

    fn set_prog_word_size(&mut self, ws: WordSize) {
        if self.config.prog_word_size == ws {
            return;
        }
        self.config.prog_word_size = ws;
        self.config_dirty = true;
        self.prog_result =
            ProgEvalResult::from_raw(self.prog_result.raw, ws, self.config.prog_signed);
        self.prog_expr = self.prog_result.raw_literal_for(self.config.prog_base);
        self.prog_error = None;
    }

    fn toggle_prog_bit(&mut self, bit: u32) {
        if bit >= self.config.prog_word_size.bits() {
            return;
        }
        let toggled = self.prog_result.raw ^ (1u64 << bit);
        self.prog_result =
            ProgEvalResult::from_raw(toggled, self.config.prog_word_size, self.config.prog_signed);
        self.prog_expr = self.prog_result.raw_literal_for(self.config.prog_base);
        self.prog_error = None;
        self.prog_just_evaluated = false;
    }

    fn handle_global_shortcuts(&mut self, ui: &mut Ui<'_>, text_focused: bool) {
        if let Some(clip) = ui.input().clipboard_received.clone()
            && self.pending_paste
        {
            self.pending_paste = false;
            self.apply_paste_text(&clip);
        }

        if ui.input().shortcut_pressed("Ctrl+Shift+C")
            || (!text_focused && ui.input().shortcut_pressed("Ctrl+C"))
        {
            let text = self.current_copy_text();
            if !text.is_empty() {
                ui.set_clipboard(text);
                self.show_toast("Copied result to clipboard", ToastKind::Ok);
            }
        }

        if !text_focused && ui.input().shortcut_pressed("Ctrl+V") {
            self.pending_paste = true;
            ui.request_clipboard();
        }

        if ui.key_pressed(KEY_ENTER) || ui.key_pressed(KEY_KPENTER) {
            match self.config.mode {
                CalcMode::Standard | CalcMode::Scientific => self.commit_decimal_eval(),
                CalcMode::Programmer => self.commit_prog_eval(),
                CalcMode::Converter => self.recompute_unit_conversion(),
            }
        }

        if ui.key_pressed(KEY_ESC) {
            match self.config.mode {
                CalcMode::Standard | CalcMode::Scientific => {
                    self.expression.clear();
                    self.last_error = None;
                    self.just_evaluated = false;
                }
                CalcMode::Programmer => {
                    self.prog_expr.clear();
                    self.prog_result = ProgEvalResult::from_raw(
                        0,
                        self.config.prog_word_size,
                        self.config.prog_signed,
                    );
                    self.prog_error = None;
                    self.prog_just_evaluated = false;
                }
                CalcMode::Converter => {
                    self.unit_input.clear();
                    self.unit_result = None;
                    self.unit_error = None;
                }
            }
        }

        if matches!(self.config.mode, CalcMode::Standard | CalcMode::Scientific)
            && !self.history.is_empty()
        {
            let is_decimal_entry =
                |e: &HistoryEntry| matches!(e.mode, CalcMode::Standard | CalcMode::Scientific);
            if ui.key_pressed(KEY_UP) {
                let start = match self.history_cursor {
                    None => 0,
                    Some(i) => i + 1,
                };
                if let Some(rel) = self.history[start.min(self.history.len())..]
                    .iter()
                    .position(is_decimal_entry)
                {
                    let next = start + rel;
                    self.history_cursor = Some(next);
                    self.expression = self.history[next].expression.clone();
                    self.just_evaluated = false;
                    self.last_error = None;
                }
            } else if ui.key_pressed(KEY_DOWN)
                && let Some(i) = self.history_cursor
            {
                if let Some(prev) = self.history[..i].iter().rposition(is_decimal_entry) {
                    self.history_cursor = Some(prev);
                    self.expression = self.history[prev].expression.clone();
                    self.just_evaluated = false;
                    self.last_error = None;
                } else {
                    self.history_cursor = None;
                    self.expression.clear();
                }
            }
        }

        if !text_focused {
            if ui.key_pressed_or_repeat(KEY_BACKSPACE) {
                match self.config.mode {
                    CalcMode::Standard | CalcMode::Scientific => {
                        self.expression.pop();
                        self.just_evaluated = false;
                        self.last_error = None;
                    }
                    CalcMode::Programmer => {
                        self.prog_expr.pop();
                        self.refresh_prog_live();
                    }
                    CalcMode::Converter => {
                        self.unit_input.pop();
                        self.recompute_unit_conversion();
                    }
                }
            }
            let typed = ui.input().text.clone();
            if !typed.is_empty() {
                for ch in typed.chars() {
                    if ch == '=' {
                        match self.config.mode {
                            CalcMode::Standard | CalcMode::Scientific => {
                                self.commit_decimal_eval();
                            }
                            CalcMode::Programmer => self.commit_prog_eval(),
                            CalcMode::Converter => self.recompute_unit_conversion(),
                        }
                        continue;
                    }
                    if ch.is_control() {
                        continue;
                    }
                    match self.config.mode {
                        CalcMode::Standard | CalcMode::Scientific => {
                            let is_digit = ch.is_ascii_digit() || ch == '.';
                            let mut s = String::new();
                            s.push(ch);
                            self.insert_decimal_token(&s, is_digit);
                        }
                        CalcMode::Programmer => {
                            let is_digit = self.config.prog_base.allows_digit(ch);
                            let mut s = String::new();
                            s.push(ch);
                            self.insert_prog_token(&s, is_digit);
                        }
                        CalcMode::Converter => {
                            self.unit_input.push(ch);
                            self.recompute_unit_conversion();
                        }
                    }
                }
            }
        }
    }

    fn draw_aligned_text(
        ui: &mut Ui<'_>,
        rect: RectF,
        text: &str,
        base_style: TextStyle,
        color: Color,
        align: Align,
    ) {
        let style = base_style.color(color.premultiplied());
        let opts = single_line_opts(rect.w, align);
        let measured = layout_text(ui.font_set(), text, style, &opts);
        let y = rect.y + ((rect.h - (measured.height() as f32)) * 0.5).max(0.0);
        let mut p = ui.painter();
        p.with_clip(rect, |p| {
            p.text_layout(Point::new(rect.x, y), text, style, &opts);
        });
    }

    fn draw_toolbar(&mut self, ui: &mut Ui<'_>) {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        let bar_rect =
            ui.allocate_sized(Length::Fill(1.0), Length::Fixed(46.0), Size::new(0.0, 46.0));
        {
            let mut p = ui.painter();
            p.fill_rect(bar_rect, colors.surface2);
            p.hline(bar_rect.x, bar_rect.bottom() - 1.0, bar_rect.w, colors.line);
        }

        let inner = inset_xy(bar_rect, metrics.space_3, metrics.space_2);
        ui.with_rect(inner, StackLayout::row(metrics.space_2), |ui| {
            let mut mode_idx = self.config.mode.index();
            let seg_w = (inner.w - 150.0).clamp(280.0, 440.0);
            let seg_rect = ui.allocate_sized(
                Length::Fixed(seg_w),
                Length::Fill(1.0),
                Size::new(seg_w, 30.0),
            );
            ui.with_rect(seg_rect, StackLayout::row(0.0), |ui| {
                ui.segmented_control(
                    &["Standard", "Scientific", "Programmer", "Units"],
                    &mut mode_idx,
                );
            });
            if mode_idx != self.config.mode.index() {
                self.set_mode(CalcMode::from_index(mode_idx));
            }

            let spacer_w = (ui.available_size().w - 116.0).max(4.0);
            ui.allocate(Size::new(spacer_w, 1.0));

            let copy_resp = ui.icon_button("copy", "Copy result (Ctrl+Shift+C)");
            if copy_resp.clicked {
                let text = self.current_copy_text();
                if !text.is_empty() {
                    ui.set_clipboard(text);
                    self.show_toast("Copied result to clipboard", ToastKind::Ok);
                }
            }

            let paste_resp = ui.icon_button("paste", "Paste (Ctrl+V)");
            if paste_resp.clicked {
                self.pending_paste = true;
                ui.request_clipboard();
            }

            if !matches!(self.config.mode, CalcMode::Converter) {
                let hist_resp = ui.icon_button("list", "Toggle history (Ctrl+H)");
                if hist_resp.clicked {
                    self.config.history_open = !self.config.history_open;
                    self.config_dirty = true;
                }
            }
        });
    }

    fn draw_keypad_button(
        &mut self,
        ui: &mut Ui<'_>,
        rect: RectF,
        label: &str,
        variant: ButtonStyle,
        disabled: bool,
    ) -> bool {
        let mut clicked = false;
        ui.with_disabled(disabled, |ui| {
            ui.with_rect(rect, StackLayout::column(0.0), |ui| {
                let btn_id = ui.make_id(("calc_key", label, rect.x as i32, rect.y as i32));
                let resp = ui.interact(btn_id, rect, !disabled);
                ui.record_widget(btn_id, "button", label, rect);

                let colors = *ui.colors();
                let metrics = *ui.metrics();
                let (bg, fg, border) = match variant {
                    ButtonStyle::Primary => {
                        let fill = if disabled {
                            colors.surface2
                        } else if resp.pressed {
                            colors.accent_pressed
                        } else if resp.hovered {
                            colors.accent_hover
                        } else {
                            colors.accent
                        };
                        let text_col = if disabled {
                            colors.text3
                        } else {
                            colors.on_accent
                        };
                        (fill, text_col, fill)
                    }
                    ButtonStyle::Danger => {
                        let fill = if disabled {
                            colors.surface2
                        } else if resp.pressed {
                            colors.danger
                        } else if resp.hovered {
                            colors.danger_soft
                        } else {
                            colors.surface
                        };
                        let text_col = if disabled {
                            colors.text3
                        } else if resp.pressed {
                            colors.on_danger
                        } else {
                            colors.danger_text
                        };
                        (fill, text_col, colors.line)
                    }
                    ButtonStyle::Flat => {
                        let fill = if disabled {
                            Color::TRANSPARENT
                        } else if resp.pressed || resp.hovered {
                            colors.surface3
                        } else {
                            colors.surface2
                        };
                        let text_col = if disabled { colors.text3 } else { colors.text };
                        (fill, text_col, colors.line)
                    }
                    ButtonStyle::Normal | ButtonStyle::Icon => {
                        let fill = if disabled {
                            colors.surface2
                        } else if resp.pressed || resp.hovered {
                            colors.surface3
                        } else {
                            colors.surface
                        };
                        let text_col = if disabled { colors.text3 } else { colors.text };
                        (fill, text_col, colors.line_strong)
                    }
                };

                let mut style = ui.fonts().strong;
                if label.chars().count() <= 2 && rect.h >= 34.0 {
                    style.size = (style.size + 1.5).min(16.0);
                }
                let style = style.color(fg.premultiplied());
                let opts = single_line_opts(rect.w - 8.0, Align::Center);
                let measured = layout_text(ui.font_set(), label, style, &opts);
                let tx = rect.x + 4.0;
                let ty = rect.y + ((rect.h - (measured.height() as f32)) * 0.5).max(0.0);

                let mut p = ui.painter();
                p.fill_round_rect(rect, metrics.radius_control, bg);
                p.stroke_round_rect(rect, metrics.radius_control, 1.0, border);
                if resp.keyboard_focused {
                    p.focus_ring(
                        rect,
                        metrics.radius_control,
                        metrics.focus_width,
                        metrics.focus_gap,
                        colors.accent,
                    );
                }
                p.with_clip(rect, |p| {
                    p.text_layout(Point::new(tx, ty), label, style, &opts);
                });

                clicked = resp.clicked;
            });
        });
        clicked
    }

    fn draw_standard_or_scientific(&mut self, ui: &mut Ui<'_>, scientific: bool) -> bool {
        let metrics = *ui.metrics();
        let avail = ui.available_rect();
        let show_history_side = self.config.history_open && avail.w >= 640.0;
        let history_w = if show_history_side {
            (avail.w * 0.28).clamp(210.0, 270.0)
        } else {
            0.0
        };
        let main_w = if show_history_side {
            (avail.w - history_w - metrics.space_3).max(320.0)
        } else {
            avail.w
        };

        let mut text_focused = false;
        let main_rect = RectF::new(avail.x, avail.y, main_w, avail.h);

        ui.with_rect(main_rect, StackLayout::column(metrics.space_2), |ui| {
            // 1. Elevated Display Card
            let card_h = if avail.h < 450.0 { 114.0 } else { 128.0 };
            let card_rect = ui.allocate_sized(
                Length::Fill(1.0),
                Length::Fixed(card_h),
                Size::new(0.0, card_h),
            );
            let colors = *ui.colors();
            {
                let mut p = ui.painter();
                p.fill_round_rect(card_rect, metrics.radius_window, colors.surface);
                p.stroke_round_rect(card_rect, metrics.radius_window, 1.0, colors.line);
            }

            let preview = self.live_preview_decimal();
            let card_inner = inset_xy(card_rect, metrics.space_3, metrics.space_2);
            ui.with_rect(card_inner, StackLayout::column(4.0), |ui| {
                let hdr_rect =
                    ui.allocate_sized(Length::Fill(1.0), Length::Fixed(20.0), Size::new(0.0, 20.0));
                ui.with_rect(
                    hdr_rect,
                    StackLayout::row(metrics.space_2).cross_align(CrossAlign::Center),
                    |ui| {
                        if !self.memory.is_zero() {
                            let mtxt = format!("M = {}", self.memory.format_display());
                            ui.badge(&mtxt, BadgeTone::Accent);
                        }
                        if let Ok(Some(ref r)) = preview {
                            ui.badge(
                                if r.exact { "Exact" } else { "Approx" },
                                if r.exact {
                                    BadgeTone::Ok
                                } else {
                                    BadgeTone::Neutral
                                },
                            );
                        }
                        let rem = ui.available_rect();
                        if !self.previous_expr.is_empty() && rem.w > 40.0 {
                            let prev_label = format!("{} =", self.previous_expr);
                            Self::draw_aligned_text(
                                ui,
                                rem,
                                &prev_label,
                                ui.fonts().caption,
                                colors.text3,
                                Align::Right,
                            );
                        }
                    },
                );

                let expr_opts = TextFieldOptions::default()
                    .placeholder("Type expression, e.g. (0.1 + 0.2) * 10")
                    .clear_button(true);
                let prev_expr_snapshot = self.expression.clone();
                let resp = ui.text_field_with("Expression", &mut self.expression, &expr_opts);
                if self.focus_input_next {
                    ui.request_focus(resp.id);
                    self.focus_input_next = false;
                }
                text_focused = ui.is_focused(resp.id);
                if self.expression != prev_expr_snapshot {
                    self.just_evaluated = false;
                    self.last_error = None;
                }

                let out_rect =
                    ui.allocate_sized(Length::Fill(1.0), Length::Fill(1.0), Size::new(0.0, 34.0));
                if let Some(err) = &self.last_error {
                    Self::draw_aligned_text(
                        ui,
                        out_rect,
                        err,
                        ui.fonts().strong,
                        colors.danger_text,
                        Align::Right,
                    );
                } else {
                    match preview {
                        Ok(Some(res)) => {
                            let mut style = ui.fonts().page_title;
                            if res.formatted.len() > 22 {
                                style = ui.fonts().section_title;
                            }
                            if res.formatted.len() > 34 {
                                style = ui.fonts().strong;
                            }
                            Self::draw_aligned_text(
                                ui,
                                out_rect,
                                &res.formatted,
                                style,
                                colors.text,
                                Align::Right,
                            );
                        }
                        Ok(None) => {
                            Self::draw_aligned_text(
                                ui,
                                out_rect,
                                "0",
                                ui.fonts().page_title,
                                colors.text3,
                                Align::Right,
                            );
                        }
                        Err(err) => {
                            let hint = err.to_string();
                            Self::draw_aligned_text(
                                ui,
                                out_rect,
                                &hint,
                                ui.fonts().caption,
                                colors.text3,
                                Align::Right,
                            );
                        }
                    }
                }
            });

            // 2. Memory & Scientific Modifier Bar
            let mem_rect =
                ui.allocate_sized(Length::Fill(1.0), Length::Fixed(30.0), Size::new(0.0, 30.0));
            ui.with_rect(
                mem_rect,
                StackLayout::row(metrics.space_1).cross_align(CrossAlign::Center),
                |ui| {
                    let mem_actions = ["MC", "MR", "M+", "M-", "MS"];
                    for act in mem_actions {
                        let disabled = matches!(act, "MC" | "MR") && self.memory.is_zero();
                        let r = ui.allocate_sized(
                            Length::Fixed(46.0),
                            Length::Fill(1.0),
                            Size::new(46.0, 28.0),
                        );
                        if self.draw_keypad_button(ui, r, act, ButtonStyle::Flat, disabled) {
                            match act {
                                "MC" => {
                                    self.memory = Decimal::ZERO;
                                    self.show_toast("Memory cleared", ToastKind::Info);
                                }
                                "MR" => {
                                    let val = self.memory.format_display();
                                    self.insert_decimal_token(&val, true);
                                }
                                "MS" => {
                                    if let Some(v) = self.active_decimal_for_memory() {
                                        self.memory = v;
                                        self.show_toast("Stored in memory", ToastKind::Ok);
                                    }
                                }
                                "M+" => {
                                    if let Some(v) = self.active_decimal_for_memory()
                                        && let Ok(sum) = self.memory.checked_add(v)
                                    {
                                        self.memory = sum;
                                    }
                                }
                                "M-" => {
                                    if let Some(v) = self.active_decimal_for_memory()
                                        && let Ok(diff) = self.memory.checked_sub(v)
                                    {
                                        self.memory = diff;
                                    }
                                }
                                _ => {}
                            }
                        }
                    }

                    if scientific {
                        ui.space(metrics.space_2);
                        let mut ang_idx = match self.config.angle_unit {
                            AngleUnit::Deg => 0,
                            AngleUnit::Rad => 1,
                            AngleUnit::Grad => 2,
                        };
                        let ang_rect = ui.allocate_sized(
                            Length::Fixed(156.0),
                            Length::Fill(1.0),
                            Size::new(156.0, 28.0),
                        );
                        ui.with_rect(ang_rect, StackLayout::row(0.0), |ui| {
                            ui.segmented_control(&["DEG", "RAD", "GRAD"], &mut ang_idx);
                        });
                        let new_ang = match ang_idx {
                            0 => AngleUnit::Deg,
                            1 => AngleUnit::Rad,
                            _ => AngleUnit::Grad,
                        };
                        if new_ang != self.config.angle_unit {
                            self.config.angle_unit = new_ang;
                            self.config_dirty = true;
                        }

                        ui.space(metrics.space_1);
                        let inv_rect = ui.allocate_sized(
                            Length::Fixed(54.0),
                            Length::Fill(1.0),
                            Size::new(54.0, 28.0),
                        );
                        let inv_style = if self.sci_inverse {
                            ButtonStyle::Primary
                        } else {
                            ButtonStyle::Flat
                        };
                        if self.draw_keypad_button(ui, inv_rect, "2nd", inv_style, false) {
                            self.sci_inverse = !self.sci_inverse;
                        }
                    }
                },
            );

            // 3. Keypad Grid
            let grid_rect = ui.available_rect();
            let gap = 6.0_f32;
            if !scientific {
                let rows: [[(&str, ButtonStyle); 5]; 5] = [
                    [
                        ("(", ButtonStyle::Flat),
                        (")", ButtonStyle::Flat),
                        ("%", ButtonStyle::Flat),
                        ("CE", ButtonStyle::Flat),
                        ("AC", ButtonStyle::Danger),
                    ],
                    [
                        ("7", ButtonStyle::Normal),
                        ("8", ButtonStyle::Normal),
                        ("9", ButtonStyle::Normal),
                        ("/", ButtonStyle::Flat),
                        ("Del", ButtonStyle::Flat),
                    ],
                    [
                        ("4", ButtonStyle::Normal),
                        ("5", ButtonStyle::Normal),
                        ("6", ButtonStyle::Normal),
                        ("*", ButtonStyle::Flat),
                        ("x^2", ButtonStyle::Flat),
                    ],
                    [
                        ("1", ButtonStyle::Normal),
                        ("2", ButtonStyle::Normal),
                        ("3", ButtonStyle::Normal),
                        ("-", ButtonStyle::Flat),
                        ("sqrt", ButtonStyle::Flat),
                    ],
                    [
                        ("+/-", ButtonStyle::Flat),
                        ("0", ButtonStyle::Normal),
                        (".", ButtonStyle::Normal),
                        ("+", ButtonStyle::Flat),
                        ("=", ButtonStyle::Primary),
                    ],
                ];
                let cols = 5usize;
                let row_count = rows.len();
                let cell_w = ((grid_rect.w - gap * (cols as f32 - 1.0)) / cols as f32).max(40.0);
                let cell_h = ((grid_rect.h - gap * (row_count as f32 - 1.0)) / row_count as f32)
                    .clamp(32.0, 64.0);
                for (r_idx, row) in rows.iter().enumerate() {
                    for (c_idx, (label, style)) in row.iter().enumerate() {
                        let x = grid_rect.x + c_idx as f32 * (cell_w + gap);
                        let y = grid_rect.y + r_idx as f32 * (cell_h + gap);
                        let cell = RectF::new(x, y, cell_w, cell_h);
                        if self.draw_keypad_button(ui, cell, label, *style, false) {
                            self.handle_decimal_key(label);
                        }
                    }
                }
            } else {
                let inv = self.sci_inverse;
                let rows: [[(&str, ButtonStyle); 7]; 5] = [
                    [
                        (if inv { "asin" } else { "sin" }, ButtonStyle::Flat),
                        (if inv { "acos" } else { "cos" }, ButtonStyle::Flat),
                        (if inv { "atan" } else { "tan" }, ButtonStyle::Flat),
                        ("(", ButtonStyle::Flat),
                        (")", ButtonStyle::Flat),
                        ("CE", ButtonStyle::Flat),
                        ("AC", ButtonStyle::Danger),
                    ],
                    [
                        (if inv { "exp" } else { "ln" }, ButtonStyle::Flat),
                        (if inv { "10^" } else { "log" }, ButtonStyle::Flat),
                        ("^", ButtonStyle::Flat),
                        ("7", ButtonStyle::Normal),
                        ("8", ButtonStyle::Normal),
                        ("9", ButtonStyle::Normal),
                        ("Del", ButtonStyle::Flat),
                    ],
                    [
                        ("sqrt", ButtonStyle::Flat),
                        ("n!", ButtonStyle::Flat),
                        ("pi", ButtonStyle::Flat),
                        ("4", ButtonStyle::Normal),
                        ("5", ButtonStyle::Normal),
                        ("6", ButtonStyle::Normal),
                        ("/", ButtonStyle::Flat),
                    ],
                    [
                        ("1/x", ButtonStyle::Flat),
                        ("abs", ButtonStyle::Flat),
                        ("e", ButtonStyle::Flat),
                        ("1", ButtonStyle::Normal),
                        ("2", ButtonStyle::Normal),
                        ("3", ButtonStyle::Normal),
                        ("*", ButtonStyle::Flat),
                    ],
                    [
                        ("ans", ButtonStyle::Flat),
                        ("+/-", ButtonStyle::Flat),
                        ("0", ButtonStyle::Normal),
                        (".", ButtonStyle::Normal),
                        ("-", ButtonStyle::Flat),
                        ("+", ButtonStyle::Flat),
                        ("=", ButtonStyle::Primary),
                    ],
                ];
                let cols = 7usize;
                let row_count = rows.len();
                let cell_w = ((grid_rect.w - gap * (cols as f32 - 1.0)) / cols as f32).max(40.0);
                let cell_h = ((grid_rect.h - gap * (row_count as f32 - 1.0)) / row_count as f32)
                    .clamp(30.0, 62.0);
                for (r_idx, row) in rows.iter().enumerate() {
                    for (c_idx, (label, style)) in row.iter().enumerate() {
                        let x = grid_rect.x + c_idx as f32 * (cell_w + gap);
                        let y = grid_rect.y + r_idx as f32 * (cell_h + gap);
                        let cell = RectF::new(x, y, cell_w, cell_h);
                        if self.draw_keypad_button(ui, cell, label, *style, false) {
                            self.handle_decimal_key(label);
                        }
                    }
                }
            }
        });

        if show_history_side {
            let hist_rect = RectF::new(
                avail.x + main_w + metrics.space_3,
                avail.y,
                history_w,
                avail.h,
            );
            self.draw_history_panel(ui, hist_rect);
        }

        text_focused
    }

    fn handle_decimal_key(&mut self, key: &str) {
        match key {
            "=" => self.commit_decimal_eval(),
            "AC" => {
                self.expression.clear();
                self.previous_expr.clear();
                self.last_error = None;
                self.just_evaluated = false;
            }
            "CE" => {
                self.expression.clear();
                self.last_error = None;
                self.just_evaluated = false;
            }
            "Del" => {
                self.expression.pop();
                self.last_error = None;
                self.just_evaluated = false;
            }
            "+/-" => self.toggle_sign_decimal(),
            "%" => self.insert_decimal_token("/100", false),
            "x^2" => self.insert_decimal_token("^2", false),
            "1/x" => {
                if self.expression.trim().is_empty() {
                    self.insert_decimal_token("1/(", false);
                } else {
                    self.expression = format!("1/({})", self.expression);
                    self.just_evaluated = false;
                }
            }
            "n!" => self.insert_decimal_token("!", false),
            "10^" => self.insert_decimal_token("10^(", true),
            "sin" | "cos" | "tan" | "asin" | "acos" | "atan" | "ln" | "log" | "exp" | "sqrt"
            | "abs" => {
                let call = format!("{key}(");
                self.insert_decimal_token(&call, true);
            }
            "pi" | "e" | "ans" => self.insert_decimal_token(key, true),
            "+" | "-" | "*" | "/" | "^" | "(" | ")" => self.insert_decimal_token(key, false),
            other => self.insert_decimal_token(other, true),
        }
    }

    fn draw_programmer(&mut self, ui: &mut Ui<'_>) -> bool {
        let metrics = *ui.metrics();
        let avail = ui.available_rect();
        let show_history_side = self.config.history_open && avail.w >= 720.0;
        let history_w = if show_history_side {
            (avail.w * 0.25).clamp(200.0, 250.0)
        } else {
            0.0
        };
        let main_w = if show_history_side {
            (avail.w - history_w - metrics.space_3).max(400.0)
        } else {
            avail.w
        };
        let main_rect = RectF::new(avail.x, avail.y, main_w, avail.h);
        let mut text_focused = false;

        ui.with_rect(main_rect, StackLayout::column(6.0), |ui| {
            // 1. Controls bar: Word size + Signed
            let ctrl_rect =
                ui.allocate_sized(Length::Fill(1.0), Length::Fixed(30.0), Size::new(0.0, 30.0));
            ui.with_rect(
                ctrl_rect,
                StackLayout::row(metrics.space_2).cross_align(CrossAlign::Center),
                |ui| {
                    let mut ws_idx = match self.config.prog_word_size {
                        WordSize::Bits64 => 0,
                        WordSize::Bits32 => 1,
                        WordSize::Bits16 => 2,
                        WordSize::Bits8 => 3,
                    };
                    let ws_rect = ui.allocate_sized(
                        Length::Fixed(224.0),
                        Length::Fill(1.0),
                        Size::new(224.0, 28.0),
                    );
                    ui.with_rect(ws_rect, StackLayout::row(0.0), |ui| {
                        ui.segmented_control(&["64-bit", "32-bit", "16-bit", "8-bit"], &mut ws_idx);
                    });
                    let new_ws = match ws_idx {
                        0 => WordSize::Bits64,
                        1 => WordSize::Bits32,
                        2 => WordSize::Bits16,
                        _ => WordSize::Bits8,
                    };
                    self.set_prog_word_size(new_ws);

                    let mut sign_idx = if self.config.prog_signed { 0 } else { 1 };
                    let sign_rect = ui.allocate_sized(
                        Length::Fixed(148.0),
                        Length::Fill(1.0),
                        Size::new(148.0, 28.0),
                    );
                    ui.with_rect(sign_rect, StackLayout::row(0.0), |ui| {
                        ui.segmented_control(&["Signed", "Unsigned"], &mut sign_idx);
                    });
                    let new_signed = sign_idx == 0;
                    if new_signed != self.config.prog_signed {
                        self.config.prog_signed = new_signed;
                        self.config_dirty = true;
                        self.refresh_prog_live();
                    }
                },
            );

            // 2. Expression + 4-base Readout Card
            let colors = *ui.colors();
            let readout_h = if self.prog_error.is_some() {
                174.0_f32
            } else {
                158.0_f32
            };
            let readout_rect = ui.allocate_sized(
                Length::Fill(1.0),
                Length::Fixed(readout_h),
                Size::new(0.0, readout_h),
            );
            {
                let mut p = ui.painter();
                p.fill_round_rect(readout_rect, metrics.radius_window, colors.surface);
                p.stroke_round_rect(readout_rect, metrics.radius_window, 1.0, colors.line);
            }
            let inner = inset_xy(readout_rect, metrics.space_3, metrics.space_2);
            ui.with_rect(inner, StackLayout::column(4.0), |ui| {
                let expr_opts = TextFieldOptions::default()
                    .placeholder("e.g. 0xFF & 0x0F, 1 << 8, ~0x55")
                    .clear_button(true);
                let prev_prog = self.prog_expr.clone();
                let resp =
                    ui.text_field_with("Programmer Expression", &mut self.prog_expr, &expr_opts);
                if self.focus_input_next {
                    ui.request_focus(resp.id);
                    self.focus_input_next = false;
                }
                text_focused = ui.is_focused(resp.id);
                if self.prog_expr != prev_prog {
                    self.prog_just_evaluated = false;
                    self.refresh_prog_live();
                }

                if let Some(err) = &self.prog_error {
                    let err_rect = ui.allocate_sized(
                        Length::Fill(1.0),
                        Length::Fixed(16.0),
                        Size::new(0.0, 16.0),
                    );
                    Self::draw_aligned_text(
                        ui,
                        err_rect,
                        err,
                        ui.fonts().caption,
                        colors.danger_text,
                        Align::Right,
                    );
                }

                let bases = [
                    (NumBase::Hex, "HEX", self.prog_result.hex.clone()),
                    (NumBase::Dec, "DEC", self.prog_result.dec.clone()),
                    (NumBase::Oct, "OCT", self.prog_result.oct.clone()),
                    (NumBase::Bin, "BIN", self.prog_result.bin.clone()),
                ];
                let row_h = if self.prog_error.is_some() {
                    18.0
                } else {
                    21.0
                };
                for (base, lbl, val_str) in bases {
                    let active = self.config.prog_base == base;
                    let r = ui.allocate_sized(
                        Length::Fill(1.0),
                        Length::Fixed(row_h),
                        Size::new(0.0, row_h),
                    );
                    let bid = ui.make_id(("prog_base_row", lbl));
                    let br = ui.interact(bid, r, true);
                    ui.record_widget(bid, "button", lbl, r);
                    if br.clicked {
                        self.switch_prog_base(base);
                    }
                    let bg = if active {
                        colors.accent_soft
                    } else if br.hovered {
                        colors.surface3
                    } else {
                        Color::TRANSPARENT
                    };
                    if bg.a > 0 || active {
                        let mut p = ui.painter();
                        if bg.a > 0 {
                            p.fill_round_rect(r, 4.0, bg);
                        }
                        if active {
                            p.fill_rect(RectF::new(r.x, r.y + 2.0, 3.0, r.h - 4.0), colors.accent);
                        }
                    }
                    let lbl_rect = RectF::new(r.x + 8.0, r.y, 40.0, r.h);
                    Self::draw_aligned_text(
                        ui,
                        lbl_rect,
                        lbl,
                        if active {
                            ui.fonts().strong
                        } else {
                            ui.fonts().caption
                        },
                        if active {
                            colors.accent_text
                        } else {
                            colors.text3
                        },
                        Align::Left,
                    );
                    let val_rect = RectF::new(r.x + 52.0, r.y, (r.w - 58.0).max(20.0), r.h);
                    Self::draw_aligned_text(
                        ui,
                        val_rect,
                        &val_str,
                        ui.fonts().mono,
                        if active { colors.text } else { colors.text2 },
                        Align::Right,
                    );
                }
            });

            // 3. Interactive Bit Display Card
            let total_bits = self.config.prog_word_size.bits() as usize;
            let bit_rows = if total_bits > 32 { 2 } else { 1 };
            let bit_card_h = if bit_rows == 2 { 76.0 } else { 44.0 };
            let bit_card_rect = ui.allocate_sized(
                Length::Fill(1.0),
                Length::Fixed(bit_card_h),
                Size::new(0.0, bit_card_h),
            );
            {
                let mut p = ui.painter();
                p.fill_round_rect(bit_card_rect, metrics.radius_window, colors.surface);
                p.stroke_round_rect(bit_card_rect, metrics.radius_window, 1.0, colors.line);
            }
            let bit_inner = inset_xy(bit_card_rect, 8.0, 5.0);
            let nibbles_per_row = if total_bits > 32 {
                8usize
            } else {
                total_bits / 4
            };
            let row_h = (bit_inner.h - if bit_rows == 2 { 4.0 } else { 0.0 }) / bit_rows as f32;
            let nib_gap = 6.0_f32;
            let nib_w = ((bit_inner.w - nib_gap * (nibbles_per_row as f32 - 1.0))
                / nibbles_per_row as f32)
                .max(32.0);
            let bit_w = ((nib_w - 3.0) / 4.0).max(7.0);

            for row in 0..bit_rows {
                let row_y = bit_inner.y + row as f32 * (row_h + 4.0);
                for nib in 0..nibbles_per_row {
                    let msb_in_row = if total_bits > 32 {
                        if row == 0 { 63 } else { 31 }
                    } else {
                        total_bits - 1
                    };
                    let nib_msb = msb_in_row - nib * 4;
                    let nib_x = bit_inner.x + nib as f32 * (nib_w + nib_gap);

                    for offset in 0..4usize {
                        let bit_idx = (nib_msb - offset) as u32;
                        let bx = nib_x + offset as f32 * (bit_w + 1.0);
                        let br = RectF::new(bx, row_y, bit_w, (row_h - 11.0).max(16.0));
                        let bid = ui.make_id(("prog_bit", bit_idx));
                        let resp = ui.interact(bid, br, true);
                        ui.record_widget(bid, "button", format!("bit{bit_idx}"), br);
                        if resp.clicked {
                            self.toggle_prog_bit(bit_idx);
                            ui.request_repaint();
                        }
                        let is_one = ((self.prog_result.raw >> bit_idx) & 1) == 1;
                        let bg = if is_one {
                            colors.accent_soft
                        } else if resp.hovered {
                            colors.surface3
                        } else {
                            colors.surface2
                        };
                        let fg = if is_one {
                            colors.accent_text
                        } else {
                            colors.text3
                        };
                        {
                            let mut p = ui.painter();
                            p.fill_round_rect(br, 3.0, bg);
                        }
                        Self::draw_aligned_text(
                            ui,
                            br,
                            if is_one { "1" } else { "0" },
                            ui.fonts().mono,
                            fg,
                            Align::Center,
                        );
                    }

                    let cap_rect = RectF::new(nib_x, row_y + row_h - 11.0, nib_w, 11.0);
                    Self::draw_aligned_text(
                        ui,
                        cap_rect,
                        &format!("{}", nib_msb.saturating_sub(3)),
                        TextStyle {
                            size: 9.0,
                            ..ui.fonts().caption
                        },
                        colors.text3,
                        Align::Right,
                    );
                }
            }

            // 4. Programmer Keypad (7 cols x 5 rows)
            let grid_rect = ui.available_rect();
            let gap = 5.0_f32;
            let base = self.config.prog_base;
            let rows: [[(&str, ButtonStyle); 7]; 5] = [
                [
                    ("A", ButtonStyle::Normal),
                    ("B", ButtonStyle::Normal),
                    ("AND", ButtonStyle::Flat),
                    ("OR", ButtonStyle::Flat),
                    ("XOR", ButtonStyle::Flat),
                    ("NOT", ButtonStyle::Flat),
                    ("AC", ButtonStyle::Danger),
                ],
                [
                    ("C", ButtonStyle::Normal),
                    ("D", ButtonStyle::Normal),
                    ("7", ButtonStyle::Normal),
                    ("8", ButtonStyle::Normal),
                    ("9", ButtonStyle::Normal),
                    ("<<", ButtonStyle::Flat),
                    ("Del", ButtonStyle::Flat),
                ],
                [
                    ("E", ButtonStyle::Normal),
                    ("F", ButtonStyle::Normal),
                    ("4", ButtonStyle::Normal),
                    ("5", ButtonStyle::Normal),
                    ("6", ButtonStyle::Normal),
                    (">>", ButtonStyle::Flat),
                    ("/", ButtonStyle::Flat),
                ],
                [
                    ("ROL", ButtonStyle::Flat),
                    ("ROR", ButtonStyle::Flat),
                    ("1", ButtonStyle::Normal),
                    ("2", ButtonStyle::Normal),
                    ("3", ButtonStyle::Normal),
                    ("*", ButtonStyle::Flat),
                    ("-", ButtonStyle::Flat),
                ],
                [
                    ("(", ButtonStyle::Flat),
                    (")", ButtonStyle::Flat),
                    ("0", ButtonStyle::Normal),
                    ("%", ButtonStyle::Flat),
                    ("+/-", ButtonStyle::Flat),
                    ("+", ButtonStyle::Flat),
                    ("=", ButtonStyle::Primary),
                ],
            ];
            let cols = 7usize;
            let rcount = rows.len();
            let cell_w = ((grid_rect.w - gap * (cols as f32 - 1.0)) / cols as f32).max(40.0);
            let cell_h =
                ((grid_rect.h - gap * (rcount as f32 - 1.0)) / rcount as f32).clamp(26.0, 50.0);
            for (r_idx, row) in rows.iter().enumerate() {
                for (c_idx, (label, style)) in row.iter().enumerate() {
                    let disabled = match *label {
                        "A" | "B" | "C" | "D" | "E" | "F" => !matches!(base, NumBase::Hex),
                        "8" | "9" => matches!(base, NumBase::Oct | NumBase::Bin),
                        "2" | "3" | "4" | "5" | "6" | "7" => matches!(base, NumBase::Bin),
                        _ => false,
                    };
                    let x = grid_rect.x + c_idx as f32 * (cell_w + gap);
                    let y = grid_rect.y + r_idx as f32 * (cell_h + gap);
                    let cell = RectF::new(x, y, cell_w, cell_h);
                    if self.draw_keypad_button(ui, cell, label, *style, disabled) {
                        self.handle_prog_key(label);
                    }
                }
            }
        });

        if show_history_side {
            let hist_rect = RectF::new(
                avail.x + main_w + metrics.space_3,
                avail.y,
                history_w,
                avail.h,
            );
            self.draw_history_panel(ui, hist_rect);
        }

        text_focused
    }

    fn handle_prog_key(&mut self, key: &str) {
        match key {
            "=" => self.commit_prog_eval(),
            "AC" => {
                self.prog_expr.clear();
                self.prog_previous_expr.clear();
                self.prog_result = ProgEvalResult::from_raw(
                    0,
                    self.config.prog_word_size,
                    self.config.prog_signed,
                );
                self.prog_error = None;
                self.prog_just_evaluated = false;
            }
            "Del" => {
                self.prog_expr.pop();
                self.refresh_prog_live();
            }
            "AND" => self.insert_prog_token(" & ", false),
            "OR" => self.insert_prog_token(" | ", false),
            "XOR" => self.insert_prog_token(" ^ ", false),
            "NOT" => {
                let raw = self.config.prog_word_size.truncate(!self.prog_result.raw);
                self.prog_result = ProgEvalResult::from_raw(
                    raw,
                    self.config.prog_word_size,
                    self.config.prog_signed,
                );
                self.prog_expr = self.prog_result.raw_literal_for(self.config.prog_base);
                self.prog_error = None;
            }
            "<<" => self.insert_prog_token(" << ", false),
            ">>" => self.insert_prog_token(" >> ", false),
            "ROL" => self.insert_prog_token(" <<< ", false),
            "ROR" => self.insert_prog_token(" >>> ", false),
            "+/-" => {
                let neg = self
                    .config
                    .prog_word_size
                    .truncate(0u64.wrapping_sub(self.prog_result.raw));
                self.prog_result = ProgEvalResult::from_raw(
                    neg,
                    self.config.prog_word_size,
                    self.config.prog_signed,
                );
                self.prog_expr = self.prog_result.raw_literal_for(self.config.prog_base);
                self.prog_error = None;
            }
            "+" | "-" | "*" | "/" | "%" => {
                let op = format!(" {key} ");
                self.insert_prog_token(&op, false);
            }
            "(" | ")" => self.insert_prog_token(key, false),
            digit => self.insert_prog_token(digit, true),
        }
    }

    fn draw_converter(&mut self, ui: &mut Ui<'_>) -> bool {
        let metrics = *ui.metrics();
        let colors = *ui.colors();
        let avail = ui.available_rect();
        let mut text_focused = false;

        ui.with_rect(avail, StackLayout::column(metrics.space_3), |ui| {
            // 1. Category selector row
            let cat_rect =
                ui.allocate_sized(Length::Fill(1.0), Length::Fixed(34.0), Size::new(0.0, 34.0));
            ui.with_rect(
                cat_rect,
                StackLayout::row(6.0).cross_align(CrossAlign::Center),
                |ui| {
                    let chip_w = ((cat_rect.w - 6.0 * 8.0) / 9.0).clamp(58.0, 112.0);
                    for cat in UnitCategory::ALL {
                        let active = self.config.unit_category == cat;
                        let r = ui.allocate_sized(
                            Length::Fixed(chip_w),
                            Length::Fill(1.0),
                            Size::new(chip_w, 30.0),
                        );
                        let style = if active {
                            ButtonStyle::Primary
                        } else {
                            ButtonStyle::Flat
                        };
                        if self.draw_keypad_button(ui, r, cat.name(), style, false)
                            && self.config.unit_category != cat
                        {
                            self.config.unit_category = cat;
                            self.config.unit_from = 0;
                            self.config.unit_to = 1.min(cat.units().len().saturating_sub(1));
                            self.config_dirty = true;
                            self.recompute_unit_conversion();
                        }
                    }
                },
            );

            // 2. From -> Swap -> To conversion card
            let units = self.config.unit_category.units();
            let labels: Vec<String> = units
                .iter()
                .map(|u| format!("{} ({})", u.name, u.symbol))
                .collect();
            let label_refs: Vec<&str> = labels.iter().map(|s| s.as_str()).collect();

            let card_rect = ui.allocate_sized(
                Length::Fill(1.0),
                Length::Fixed(134.0),
                Size::new(0.0, 134.0),
            );
            {
                let mut p = ui.painter();
                p.fill_round_rect(card_rect, metrics.radius_window, colors.surface);
                p.stroke_round_rect(card_rect, metrics.radius_window, 1.0, colors.line);
            }
            let inner = inset_xy(card_rect, metrics.space_3, metrics.space_3);
            let swap_w = 72.0_f32;
            let col_w = ((inner.w - swap_w - metrics.space_3 * 2.0) * 0.5).max(160.0);

            ui.with_rect(
                inner,
                StackLayout::row(metrics.space_3).cross_align(CrossAlign::Center),
                |ui| {
                    let left_rect = ui.allocate_sized(
                        Length::Fixed(col_w),
                        Length::Fill(1.0),
                        Size::new(col_w, inner.h),
                    );
                    ui.with_rect(left_rect, StackLayout::column(metrics.space_2), |ui| {
                        let prev_from = self.config.unit_from;
                        ui.combo_box("From", &label_refs, &mut self.config.unit_from);
                        if self.config.unit_from != prev_from {
                            self.config_dirty = true;
                            self.recompute_unit_conversion();
                        }
                        let opts = TextFieldOptions::default()
                            .placeholder("Enter value")
                            .clear_button(true);
                        let prev_in = self.unit_input.clone();
                        let resp = ui.text_field_with("Value", &mut self.unit_input, &opts);
                        if self.focus_input_next {
                            ui.request_focus(resp.id);
                            self.focus_input_next = false;
                        }
                        text_focused = ui.is_focused(resp.id);
                        if self.unit_input != prev_in {
                            self.recompute_unit_conversion();
                        }
                    });

                    let mid_rect = ui.allocate_sized(
                        Length::Fixed(swap_w),
                        Length::Fixed(34.0),
                        Size::new(swap_w, 34.0),
                    );
                    if self.draw_keypad_button(ui, mid_rect, "Swap", ButtonStyle::Flat, false) {
                        core::mem::swap(&mut self.config.unit_from, &mut self.config.unit_to);
                        self.config_dirty = true;
                        self.recompute_unit_conversion();
                    }

                    let right_rect = ui.allocate_sized(
                        Length::Fill(1.0),
                        Length::Fill(1.0),
                        Size::new(col_w, inner.h),
                    );
                    ui.with_rect(right_rect, StackLayout::column(metrics.space_2), |ui| {
                        let prev_to = self.config.unit_to;
                        ui.combo_box("To", &label_refs, &mut self.config.unit_to);
                        if self.config.unit_to != prev_to {
                            self.config_dirty = true;
                            self.recompute_unit_conversion();
                        }
                        let out_box = ui.allocate_sized(
                            Length::Fill(1.0),
                            Length::Fixed(38.0),
                            Size::new(0.0, 38.0),
                        );
                        {
                            let mut p = ui.painter();
                            p.fill_round_rect(out_box, metrics.radius_control, colors.surface2);
                            p.stroke_round_rect(out_box, metrics.radius_control, 1.0, colors.line);
                        }
                        let out_pad = inset_xy(out_box, 10.0, 4.0);
                        if let Some(err) = &self.unit_error {
                            Self::draw_aligned_text(
                                ui,
                                out_pad,
                                err,
                                ui.fonts().body,
                                colors.danger_text,
                                Align::Right,
                            );
                        } else if let Some(res) = &self.unit_result {
                            let sym = units
                                .get(self.config.unit_to)
                                .map(|u| u.symbol)
                                .unwrap_or("");
                            let txt = format!("{res} {sym}");
                            Self::draw_aligned_text(
                                ui,
                                out_pad,
                                &txt,
                                ui.fonts().section_title,
                                colors.accent_text,
                                Align::Right,
                            );
                        } else {
                            Self::draw_aligned_text(
                                ui,
                                out_pad,
                                "--",
                                ui.fonts().body,
                                colors.text3,
                                Align::Right,
                            );
                        }
                    });
                },
            );

            // 3. All-units quick reference card
            let table_rect = ui.available_rect();
            {
                let mut p = ui.painter();
                p.fill_round_rect(table_rect, metrics.radius_window, colors.surface);
                p.stroke_round_rect(table_rect, metrics.radius_window, 1.0, colors.line);
            }
            let t_inner = inset_xy(table_rect, metrics.space_3, metrics.space_2);
            let parsed_input = Decimal::parse(self.unit_input.trim()).ok().or_else(|| {
                eval_expr(self.unit_input.trim(), self.eval_context())
                    .ok()
                    .map(|r| r.decimal)
            });

            ui.with_rect(t_inner, StackLayout::column(metrics.space_2), |ui| {
                ui.label_styled(
                    &format!(
                        "All {} units (click to copy)",
                        self.config.unit_category.name()
                    ),
                    LabelStyle::Strong,
                );
                let scroll_size = ui.available_size();
                let scroll_id = ui.make_id(("unit_ref_scroll", self.config.unit_category.id()));
                let mut copied_val: Option<String> = None;
                ui.scroll_area(scroll_id, scroll_size, |ui| {
                    for (idx, u) in units.iter().enumerate() {
                        let val_str = match parsed_input {
                            Some(v) => match convert_unit(
                                self.config.unit_category,
                                v,
                                self.config.unit_from,
                                idx,
                            ) {
                                Ok(out) => format!("{} {}", out.format_display(), u.symbol),
                                Err(_) => String::from("--"),
                            },
                            None => String::from("--"),
                        };
                        let row_r = ui.allocate_sized(
                            Length::Fill(1.0),
                            Length::Fixed(28.0),
                            Size::new(0.0, 28.0),
                        );
                        let rid = ui.make_id(("unit_row", idx));
                        let resp = ui.interact(rid, row_r, true);
                        ui.record_widget(rid, "list_item", u.name, row_r);
                        let bg = if idx == self.config.unit_to {
                            colors.accent_soft
                        } else if resp.hovered {
                            colors.surface3
                        } else if idx % 2 == 1 {
                            colors.surface2
                        } else {
                            Color::TRANSPARENT
                        };
                        if bg.a > 0 {
                            let mut p = ui.painter();
                            p.fill_round_rect(row_r, 4.0, bg);
                        }
                        let left_r = RectF::new(row_r.x + 8.0, row_r.y, row_r.w * 0.48, row_r.h);
                        Self::draw_aligned_text(
                            ui,
                            left_r,
                            &format!("{} ({})", u.name, u.symbol),
                            ui.fonts().body,
                            colors.text,
                            Align::Left,
                        );
                        let right_r = RectF::new(
                            row_r.x + row_r.w * 0.5,
                            row_r.y,
                            (row_r.w * 0.5 - 8.0).max(20.0),
                            row_r.h,
                        );
                        Self::draw_aligned_text(
                            ui,
                            right_r,
                            &val_str,
                            ui.fonts().mono,
                            if idx == self.config.unit_to {
                                colors.accent_text
                            } else {
                                colors.text2
                            },
                            Align::Right,
                        );
                        if resp.clicked && val_str != "--" {
                            copied_val = Some(val_str);
                        }
                    }
                });
                if let Some(v) = copied_val {
                    ui.set_clipboard(v);
                    self.show_toast("Copied conversion to clipboard", ToastKind::Ok);
                }
            });
        });

        text_focused
    }

    fn draw_history_panel(&mut self, ui: &mut Ui<'_>, rect: RectF) {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        {
            let mut p = ui.painter();
            p.fill_round_rect(rect, metrics.radius_window, colors.surface);
            p.stroke_round_rect(rect, metrics.radius_window, 1.0, colors.line);
        }

        let inner = inset_xy(rect, metrics.space_2, metrics.space_2);
        let mut clicked_entry: Option<HistoryEntry> = None;
        let mut clear_clicked = false;

        ui.with_rect(inner, StackLayout::column(metrics.space_2), |ui| {
            let hdr =
                ui.allocate_sized(Length::Fill(1.0), Length::Fixed(26.0), Size::new(0.0, 26.0));
            ui.with_rect(
                hdr,
                StackLayout::row(metrics.space_2)
                    .main_align(MainAlign::SpaceBetween)
                    .cross_align(CrossAlign::Center),
                |ui| {
                    ui.label_styled("History", LabelStyle::Strong);
                    if !self.history.is_empty() {
                        let c_rect = ui.allocate_sized(
                            Length::Fixed(54.0),
                            Length::Fixed(24.0),
                            Size::new(54.0, 24.0),
                        );
                        if self.draw_keypad_button(ui, c_rect, "Clear", ButtonStyle::Flat, false) {
                            clear_clicked = true;
                        }
                    }
                },
            );

            ui.separator();

            if self.history.is_empty() {
                ui.empty_state(
                    "list",
                    "No history yet",
                    "Evaluated expressions appear here for quick reuse.",
                );
            } else {
                let scroll_sz = ui.available_size();
                let sid = ui.make_id("calc_history_scroll");
                ui.scroll_area(sid, scroll_sz, |ui| {
                    for (idx, item) in self.history.iter().enumerate() {
                        let item_r = ui.allocate_sized(
                            Length::Fill(1.0),
                            Length::Fixed(46.0),
                            Size::new(0.0, 46.0),
                        );
                        let iid = ui.make_id(("hist_item", idx));
                        let resp = ui.interact(iid, item_r, true);
                        ui.record_widget(iid, "list_item", &item.expression, item_r);
                        let bg = if resp.hovered {
                            colors.surface3
                        } else if idx % 2 == 1 {
                            colors.surface2
                        } else {
                            Color::TRANSPARENT
                        };
                        if bg.a > 0 {
                            let mut p = ui.painter();
                            p.fill_round_rect(item_r, 6.0, bg);
                        }
                        let pad = inset_xy(item_r, 6.0, 4.0);
                        let top_r = RectF::new(pad.x, pad.y, pad.w, 16.0);
                        Self::draw_aligned_text(
                            ui,
                            top_r,
                            &item.expression,
                            ui.fonts().caption,
                            colors.text3,
                            Align::Right,
                        );
                        let bot_r = RectF::new(pad.x, pad.y + 18.0, pad.w, 20.0);
                        Self::draw_aligned_text(
                            ui,
                            bot_r,
                            &item.result,
                            ui.fonts().strong,
                            colors.text,
                            Align::Right,
                        );
                        if resp.clicked {
                            clicked_entry = Some(item.clone());
                        }
                    }
                });
            }
        });

        if clear_clicked {
            self.history.clear();
            self.history_cursor = None;
        }
        if let Some(entry) = clicked_entry {
            match entry.mode {
                CalcMode::Standard | CalcMode::Scientific => {
                    if matches!(self.config.mode, CalcMode::Programmer | CalcMode::Converter) {
                        self.set_mode(entry.mode);
                    }
                    self.expression = entry.expression;
                    self.just_evaluated = false;
                    self.last_error = None;
                }
                CalcMode::Programmer => {
                    self.set_mode(CalcMode::Programmer);
                    if let Some(base) = entry.prog_base
                        && self.config.prog_base != base
                    {
                        self.config.prog_base = base;
                        self.config_dirty = true;
                    }
                    let cleaned = entry
                        .expression
                        .rsplit_once(" (")
                        .map(|(lhs, _)| lhs)
                        .unwrap_or(&entry.expression);
                    self.prog_expr = String::from(cleaned);
                    self.refresh_prog_live();
                }
                CalcMode::Converter => {}
            }
        }
    }
}

impl App for CalcApp {
    fn update(&mut self, ui: &mut Ui<'_>) {
        let win_sz = ui.window_size();
        let w_u32 = (win_sz.w as u32).clamp(480, 3840);
        let h_u32 = (win_sz.h as u32).clamp(420, 2160);
        if (w_u32, h_u32) != self.last_window_size {
            self.last_window_size = (w_u32, h_u32);
            self.config.window_width = w_u32;
            self.config.window_height = h_u32;
            self.config_dirty = true;
        }

        if let Some((_, _, ref mut ttl)) = self.toast_msg {
            *ttl -= ui.input().dt.as_secs_f32();
            if *ttl <= 0.0 {
                self.toast_msg = None;
            } else {
                ui.request_repaint_after(Duration::from_millis(250));
            }
        }

        if ui.input().shortcut_pressed("Ctrl+1") || ui.input().shortcut_pressed("Alt+1") {
            self.set_mode(CalcMode::Standard);
        } else if ui.input().shortcut_pressed("Ctrl+2") || ui.input().shortcut_pressed("Alt+2") {
            self.set_mode(CalcMode::Scientific);
        } else if ui.input().shortcut_pressed("Ctrl+3") || ui.input().shortcut_pressed("Alt+3") {
            self.set_mode(CalcMode::Programmer);
        } else if ui.input().shortcut_pressed("Ctrl+4") || ui.input().shortcut_pressed("Alt+4") {
            self.set_mode(CalcMode::Converter);
        } else if ui.input().shortcut_pressed("Ctrl+H") {
            self.config.history_open = !self.config.history_open;
            self.config_dirty = true;
        }

        let metrics = *ui.metrics();
        let full = ui.available_rect();
        let status_h = 26.0_f32;
        let top_h = 46.0_f32;
        let body_h = (full.h - top_h - status_h).max(160.0);

        let mut text_focused = false;
        ui.with_rect(full, StackLayout::column(0.0), |ui| {
            self.draw_toolbar(ui);

            let body_outer = ui.allocate_sized(
                Length::Fill(1.0),
                Length::Fixed(body_h),
                Size::new(0.0, body_h),
            );
            let body_inner = inset_xy(body_outer, metrics.space_3, metrics.space_2);
            ui.with_rect(body_inner, StackLayout::column(0.0), |ui| {
                text_focused = match self.config.mode {
                    CalcMode::Standard => self.draw_standard_or_scientific(ui, false),
                    CalcMode::Scientific => self.draw_standard_or_scientific(ui, true),
                    CalcMode::Programmer => self.draw_programmer(ui),
                    CalcMode::Converter => self.draw_converter(ui),
                };
            });

            let left_status = match self.config.mode {
                CalcMode::Standard => String::from("Standard  |  Exact decimal arithmetic"),
                CalcMode::Scientific => format!(
                    "Scientific  |  Angle: {}  |  Exact + IEEE-754",
                    self.config.angle_unit.label()
                ),
                CalcMode::Programmer => format!(
                    "Programmer  |  {} {}  |  Base: {}",
                    self.config.prog_word_size.label(),
                    if self.config.prog_signed {
                        "signed"
                    } else {
                        "unsigned"
                    },
                    self.config.prog_base.label()
                ),
                CalcMode::Converter => {
                    format!("Unit Converter  |  {}", self.config.unit_category.name())
                }
            };
            let right_status = if let Some((ref msg, _, _)) = self.toast_msg {
                msg.clone()
            } else {
                String::from("Enter: evaluate  |  Esc: clear  |  Ctrl+1..4: mode")
            };
            ui.status_bar(&left_status, &right_status);
        });

        self.handle_global_shortcuts(ui, text_focused);

        if let Some((ref msg, kind, _)) = self.toast_msg {
            let toast_w = 240.0_f32.min(full.w - 24.0);
            let toast_rect = RectF::new(
                full.right() - toast_w - 14.0,
                full.bottom() - status_h - 46.0,
                toast_w,
                36.0,
            );
            ui.with_rect(
                toast_rect,
                StackLayout::column(0.0).padding(Edges::ZERO),
                |ui| {
                    ui.toast(msg, kind);
                },
            );
        }

        if self.persist_config && self.config_dirty {
            self.config.save_default();
            self.config_dirty = false;
        }
    }

    fn on_event(&mut self, event: &UiEvent) {
        if let UiEvent::CloseRequested = event
            && self.persist_config
            && self.config_dirty
        {
            self.config.save_default();
            self.config_dirty = false;
        }
    }
}
