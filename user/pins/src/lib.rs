//! Graphical 40-pin Raspberry Pi header monitor and bus controller (`pins`).
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::time::Duration;

use fe_abi::pins::{
    GPIO_EDGE_NONE, GPIO_FUNC_INPUT, GPIO_FUNC_OUTPUT, GPIO_HEADER_PINS, GPIO_PULL_DOWN,
    GPIO_PULL_NONE, GPIO_PULL_UP, GpioConfig, GpioPinInfo, PwmConfig,
};
use fe_font::{Align, Ellipsis, LayoutOptions, TextStyle, Wrap, layout_text};
use fe_gfx::{Color, Point, RectF};
use fe_pins::{
    DeviceTransport, HEADER_PINS, HeaderPin, HeaderPinKind, PinTransport, func_name, i2c_scan,
    owner_label_str, pull_name, pwm_config_from_freq_duty,
};
use fe_ui::{App, Ui};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinsTab {
    Header,
    I2c,
    Pwm,
}

impl PinsTab {
    pub fn from_str_opt(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "header" | "gpio" | "pins" => Some(Self::Header),
            "i2c" => Some(Self::I2c),
            "pwm" => Some(Self::Pwm),
            _ => None,
        }
    }
}

/// Top-level Ferrite OS 40-pin GPIO and bus monitor application.
pub struct PinsApp {
    transport: Box<dyn PinTransport>,
    tab: PinsTab,
    snapshot: [GpioPinInfo; GPIO_HEADER_PINS],
    claimed_by_me: [bool; GPIO_HEADER_PINS],
    selected_physical: u8,
    auto_poll: bool,
    i2c_found: Vec<u8>,
    i2c_scanned: bool,
    pwm_state: [PwmConfig; 2],
    pwm_freq_hz: [u32; 2],
    pwm_duty_pct: [u32; 2],
    status_line: String,
    status_is_err: bool,
}

impl PinsApp {
    pub fn new(initial_tab: PinsTab) -> Self {
        Self::with_transport(Box::new(DeviceTransport::new()), initial_tab)
    }

    pub fn with_transport(transport: Box<dyn PinTransport>, initial_tab: PinsTab) -> Self {
        let mut app = Self {
            transport,
            tab: initial_tab,
            snapshot: [GpioPinInfo::default(); GPIO_HEADER_PINS],
            claimed_by_me: [false; GPIO_HEADER_PINS],
            selected_physical: 11, // GPIO17 default selection
            auto_poll: true,
            i2c_found: Vec::new(),
            i2c_scanned: false,
            pwm_state: [
                PwmConfig {
                    channel: 0,
                    ..PwmConfig::default()
                },
                PwmConfig {
                    channel: 1,
                    ..PwmConfig::default()
                },
            ],
            pwm_freq_hz: [50, 1_000],
            pwm_duty_pct: [50, 50],
            status_line: String::from("Ready"),
            status_is_err: false,
        };
        app.refresh_snapshot();
        app.refresh_pwm();
        app
    }

    pub fn tab(&self) -> PinsTab {
        self.tab
    }

    pub fn selected_physical(&self) -> u8 {
        self.selected_physical
    }

    pub fn i2c_found(&self) -> &[u8] {
        &self.i2c_found
    }

    pub fn status_line(&self) -> &str {
        &self.status_line
    }

    pub fn refresh_snapshot(&mut self) {
        match self.transport.gpio_snapshot() {
            Ok(snap) => {
                self.snapshot = snap;
                if self.status_is_err && self.status_line.starts_with("GPIO") {
                    self.status_line = String::from("GPIO snapshot updated");
                    self.status_is_err = false;
                }
            }
            Err(e) => {
                self.status_line = format!("GPIO unavailable: {e}");
                self.status_is_err = true;
            }
        }
    }

    fn refresh_pwm(&mut self) {
        for ch in 0u32..2 {
            if let Ok(st) = self.transport.pwm_status(ch) {
                self.pwm_state[ch as usize] = st;
            }
        }
    }

    fn set_ok(&mut self, msg: String) {
        self.status_line = msg;
        self.status_is_err = false;
    }

    fn set_err(&mut self, msg: String) {
        self.status_line = msg;
        self.status_is_err = true;
    }

    fn draw_text(
        ui: &mut Ui<'_>,
        rect: RectF,
        text: &str,
        style: TextStyle,
        color: Color,
        align: Align,
    ) {
        let style = style.color(color.premultiplied());
        let opts = LayoutOptions {
            max_width: Some(rect.w.max(1.0)),
            align,
            wrap: Wrap::None,
            ellipsis: Ellipsis::End,
            ..LayoutOptions::default()
        };
        let measured = layout_text(ui.font_set(), text, style, &opts);
        let ty = rect.y + ((rect.h - measured.height() as f32) * 0.5).max(0.0);
        ui.painter()
            .text_layout(Point::new(rect.x, ty), text, style, &opts);
    }

    fn draw_button(
        ui: &mut Ui<'_>,
        id_salt: (&str, u32),
        rect: RectF,
        label: &str,
        active: bool,
        disabled: bool,
    ) -> bool {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        let id = ui.make_id(id_salt);
        let resp = ui.interact(id, rect, !disabled);
        ui.record_widget(id, "button", label, rect);

        let (bg, fg, border) = if disabled {
            (colors.surface2, colors.text3, colors.line)
        } else if active {
            (colors.accent, colors.on_accent, colors.accent)
        } else if resp.hovered || resp.pressed {
            (colors.surface3, colors.text, colors.line_strong)
        } else {
            (colors.surface, colors.text, colors.line)
        };

        {
            let mut p = ui.painter();
            p.fill_round_rect(rect, metrics.radius_control, bg);
            p.stroke_round_rect(rect, metrics.radius_control, 1.0, border);
        }
        Self::draw_text(
            ui,
            RectF::new(rect.x + 6.0, rect.y, (rect.w - 12.0).max(8.0), rect.h),
            label,
            ui.fonts().strong,
            fg,
            Align::Center,
        );
        if resp.clicked && !disabled {
            ui.request_repaint();
            true
        } else {
            false
        }
    }

    fn pin_dot_color(&self, hp: &HeaderPin) -> Color {
        match hp.kind {
            HeaderPinKind::Power3V3 => Color::rgb(230, 145, 45),
            HeaderPinKind::Power5V => Color::rgb(215, 65, 65),
            HeaderPinKind::Ground => Color::rgb(70, 75, 85),
            HeaderPinKind::Gpio(bcm) => {
                let info = &self.snapshot[usize::from(bcm)];
                match u32::from(info.function) {
                    GPIO_FUNC_OUTPUT if info.level != 0 => Color::rgb(46, 184, 92),
                    GPIO_FUNC_OUTPUT => Color::rgb(90, 115, 130),
                    GPIO_FUNC_INPUT if info.level != 0 => Color::rgb(58, 148, 232),
                    GPIO_FUNC_INPUT => Color::rgb(72, 108, 165),
                    _ => Color::rgb(154, 102, 214),
                }
            }
        }
    }

    fn draw_header_tab(&mut self, ui: &mut Ui<'_>, area: RectF) {
        let colors = *ui.colors();
        let left_w = (area.w * 0.56).clamp(320.0, 480.0);
        let board_rect = RectF::new(area.x, area.y, left_w, area.h);
        let insp_rect = RectF::new(
            area.x + left_w + 12.0,
            area.y,
            (area.w - left_w - 12.0).max(200.0),
            area.h,
        );

        // Left: 40-pin physical header (20 rows x 2 columns)
        {
            let mut p = ui.painter();
            p.fill_round_rect(board_rect, 8.0, colors.surface2);
            p.stroke_round_rect(board_rect, 8.0, 1.0, colors.line);
        }

        let pad = 8.0;
        let row_h = ((board_rect.h - pad * 2.0) / 20.0).max(18.0);
        let col_w = (board_rect.w - pad * 3.0) * 0.5;

        for row in 0..20usize {
            let y = board_rect.y + pad + (row as f32) * row_h;
            for col in 0..2usize {
                let idx = row * 2 + col;
                let hp = &HEADER_PINS[idx];
                let x = board_rect.x + pad + (col as f32) * (col_w + pad);
                let cell = RectF::new(x, y + 1.0, col_w, (row_h - 2.0).max(16.0));
                let selected = self.selected_physical == hp.physical;
                let id = ui.make_id(("hdr_pin", u32::from(hp.physical)));
                let resp = ui.interact(id, cell, true);
                let label = format!("Pin {} {}", hp.physical, hp.name);
                ui.record_widget(id, "pin", &label, cell);

                if resp.clicked {
                    self.selected_physical = hp.physical;
                    ui.request_repaint();
                }

                let bg = if selected {
                    colors.accent_soft
                } else if resp.hovered {
                    colors.surface3
                } else {
                    colors.surface
                };
                let border = if selected { colors.accent } else { colors.line };
                let dot_color = self.pin_dot_color(hp);

                {
                    let mut p = ui.painter();
                    p.fill_round_rect(cell, 4.0, bg);
                    p.stroke_round_rect(cell, 4.0, if selected { 1.5 } else { 1.0 }, border);
                    let dot_x = if col == 0 {
                        cell.x + cell.w - 14.0
                    } else {
                        cell.x + 6.0
                    };
                    p.fill_round_rect(
                        RectF::new(dot_x, cell.y + (cell.h - 8.0) * 0.5, 8.0, 8.0),
                        4.0,
                        dot_color,
                    );
                }

                let text_rect = if col == 0 {
                    RectF::new(cell.x + 6.0, cell.y, cell.w - 24.0, cell.h)
                } else {
                    RectF::new(cell.x + 18.0, cell.y, cell.w - 24.0, cell.h)
                };
                let line_txt = match hp.kind {
                    HeaderPinKind::Gpio(bcm) => {
                        let info = &self.snapshot[usize::from(bcm)];
                        let star = if info.owner_pid != 0 { "*" } else { "" };
                        if col == 0 {
                            format!("{} {} [{}] {:>2}", hp.name, star, info.level, hp.physical)
                        } else {
                            format!("{:<2} [{}] {} {}", hp.physical, info.level, hp.name, star)
                        }
                    }
                    _ => {
                        if col == 0 {
                            format!("{} {:>2}", hp.name, hp.physical)
                        } else {
                            format!("{:<2} {}", hp.physical, hp.name)
                        }
                    }
                };
                Self::draw_text(
                    ui,
                    text_rect,
                    &line_txt,
                    ui.fonts().mono,
                    colors.text,
                    if col == 0 { Align::Right } else { Align::Left },
                );
            }
        }

        // Right: Inspector for selected physical pin
        {
            let mut p = ui.painter();
            p.fill_round_rect(insp_rect, 8.0, colors.surface2);
            p.stroke_round_rect(insp_rect, 8.0, 1.0, colors.line);
        }

        let hp = &HEADER_PINS[(self.selected_physical.saturating_sub(1) as usize).min(39)];
        let ix = insp_rect.x + 14.0;
        let iw = (insp_rect.w - 28.0).max(160.0);
        let mut y = insp_rect.y + 14.0;

        let heading = format!("Physical Pin {} - {}", hp.physical, hp.name);
        Self::draw_text(
            ui,
            RectF::new(ix, y, iw, 24.0),
            &heading,
            ui.fonts().dialog_title,
            colors.text,
            Align::Left,
        );
        y += 30.0;

        match hp.kind {
            HeaderPinKind::Power3V3 => {
                Self::draw_text(
                    ui,
                    RectF::new(ix, y, iw, 22.0),
                    "Power rail: 3.3V regulated supply (not software-controlled)",
                    ui.fonts().body,
                    colors.text2,
                    Align::Left,
                );
            }
            HeaderPinKind::Power5V => {
                Self::draw_text(
                    ui,
                    RectF::new(ix, y, iw, 22.0),
                    "Power rail: 5V supply (not software-controlled)",
                    ui.fonts().body,
                    colors.text2,
                    Align::Left,
                );
            }
            HeaderPinKind::Ground => {
                Self::draw_text(
                    ui,
                    RectF::new(ix, y, iw, 22.0),
                    "Ground reference (0V)",
                    ui.fonts().body,
                    colors.text2,
                    Align::Left,
                );
            }
            HeaderPinKind::Gpio(bcm) => {
                let info = self.snapshot[usize::from(bcm)];
                let mine = self.claimed_by_me[usize::from(bcm)];
                let alt_txt = if hp.alt0.is_empty() { "-" } else { hp.alt0 };
                let owner_txt = if info.owner_pid == 0 {
                    String::from("Unclaimed")
                } else {
                    let lbl = owner_label_str(&info);
                    if lbl.is_empty() {
                        format!("PID {}", info.owner_pid)
                    } else {
                        format!("{lbl} (PID {})", info.owner_pid)
                    }
                };

                let rows = [
                    format!("BCM GPIO: {}", bcm),
                    format!("Alt0 role: {}", alt_txt),
                    format!("Function: {}", func_name(u32::from(info.function))),
                    format!("Pull: {}", pull_name(u32::from(info.pull))),
                    format!(
                        "Level: {}",
                        if info.level != 0 {
                            "HIGH (1)"
                        } else {
                            "LOW (0)"
                        }
                    ),
                    format!("Owner: {}", owner_txt),
                ];
                for line in &rows {
                    Self::draw_text(
                        ui,
                        RectF::new(ix, y, iw, 20.0),
                        line,
                        ui.fonts().body,
                        colors.text,
                        Align::Left,
                    );
                    y += 22.0;
                }
                y += 10.0;

                // Claim / Release button
                let btn_w = (iw - 8.0) * 0.5;
                if Self::draw_button(
                    ui,
                    ("claim", u32::from(bcm)),
                    RectF::new(ix, y, btn_w, 30.0),
                    if mine { "Release Pin" } else { "Claim Pin" },
                    mine,
                    false,
                ) {
                    if mine {
                        match self.transport.gpio_release(bcm) {
                            Ok(()) => {
                                self.claimed_by_me[usize::from(bcm)] = false;
                                self.set_ok(format!("Released GPIO{bcm}"));
                                self.refresh_snapshot();
                            }
                            Err(e) => self.set_err(format!("Release GPIO{bcm}: {e}")),
                        }
                    } else {
                        match self.transport.gpio_claim(bcm, "pins-app") {
                            Ok(()) => {
                                self.claimed_by_me[usize::from(bcm)] = true;
                                self.set_ok(format!("Claimed GPIO{bcm}"));
                                self.refresh_snapshot();
                            }
                            Err(e) => self.set_err(format!("Claim GPIO{bcm}: {e}")),
                        }
                    }
                }
                if Self::draw_button(
                    ui,
                    ("refresh", 0),
                    RectF::new(ix + btn_w + 8.0, y, btn_w, 30.0),
                    "Refresh",
                    false,
                    false,
                ) {
                    self.refresh_snapshot();
                    self.set_ok(String::from("Refreshed GPIO snapshot"));
                }
                y += 40.0;

                // Mode buttons (only active when claimed by this app)
                let is_out = u32::from(info.function) == GPIO_FUNC_OUTPUT;
                if Self::draw_button(
                    ui,
                    ("mode_in", u32::from(bcm)),
                    RectF::new(ix, y, btn_w, 28.0),
                    "Set Input",
                    !is_out && mine,
                    !mine,
                ) {
                    let cfg = GpioConfig {
                        pin: u32::from(bcm),
                        function: GPIO_FUNC_INPUT,
                        pull: u32::from(info.pull),
                        edge: GPIO_EDGE_NONE,
                        initial_level: 0,
                    };
                    match self.transport.gpio_configure(cfg) {
                        Ok(()) => {
                            self.set_ok(format!("GPIO{bcm} set to INPUT"));
                            self.refresh_snapshot();
                        }
                        Err(e) => self.set_err(format!("Configure GPIO{bcm}: {e}")),
                    }
                }
                if Self::draw_button(
                    ui,
                    ("mode_out", u32::from(bcm)),
                    RectF::new(ix + btn_w + 8.0, y, btn_w, 28.0),
                    "Set Output",
                    is_out && mine,
                    !mine,
                ) {
                    let cfg = GpioConfig {
                        pin: u32::from(bcm),
                        function: GPIO_FUNC_OUTPUT,
                        pull: GPIO_PULL_NONE,
                        edge: GPIO_EDGE_NONE,
                        initial_level: u32::from(info.level),
                    };
                    match self.transport.gpio_configure(cfg) {
                        Ok(()) => {
                            self.set_ok(format!("GPIO{bcm} set to OUTPUT"));
                            self.refresh_snapshot();
                        }
                        Err(e) => self.set_err(format!("Configure GPIO{bcm}: {e}")),
                    }
                }
                y += 38.0;

                // Output level toggle
                if Self::draw_button(
                    ui,
                    ("toggle", u32::from(bcm)),
                    RectF::new(ix, y, iw, 30.0),
                    if info.level != 0 {
                        "Drive LOW (0)"
                    } else {
                        "Drive HIGH (1)"
                    },
                    info.level != 0 && is_out && mine,
                    !(mine && is_out),
                ) {
                    let next = info.level == 0;
                    match self.transport.gpio_write(bcm, next) {
                        Ok(()) => {
                            self.set_ok(format!(
                                "GPIO{bcm} driven {}",
                                if next { "HIGH" } else { "LOW" }
                            ));
                            self.refresh_snapshot();
                        }
                        Err(e) => self.set_err(format!("Write GPIO{bcm}: {e}")),
                    }
                }
                y += 40.0;

                // Pull buttons
                let pull_w = (iw - 12.0) / 3.0;
                for (pi, (lbl, code)) in [
                    ("Pull None", GPIO_PULL_NONE),
                    ("Pull Up", GPIO_PULL_UP),
                    ("Pull Down", GPIO_PULL_DOWN),
                ]
                .iter()
                .enumerate()
                {
                    let px = ix + (pi as f32) * (pull_w + 6.0);
                    if Self::draw_button(
                        ui,
                        ("pull", u32::from(bcm) * 4 + pi as u32),
                        RectF::new(px, y, pull_w, 28.0),
                        lbl,
                        u32::from(info.pull) == *code && mine,
                        !mine,
                    ) {
                        let cfg = GpioConfig {
                            pin: u32::from(bcm),
                            function: u32::from(info.function),
                            pull: *code,
                            edge: u32::from(info.edge),
                            initial_level: u32::from(info.level),
                        };
                        match self.transport.gpio_configure(cfg) {
                            Ok(()) => {
                                self.set_ok(format!("GPIO{bcm} pull set to {}", pull_name(*code)));
                                self.refresh_snapshot();
                            }
                            Err(e) => self.set_err(format!("Pull GPIO{bcm}: {e}")),
                        }
                    }
                }
            }
        }
    }

    fn draw_i2c_tab(&mut self, ui: &mut Ui<'_>, area: RectF) {
        let colors = *ui.colors();
        {
            let mut p = ui.painter();
            p.fill_round_rect(area, 8.0, colors.surface2);
            p.stroke_round_rect(area, 8.0, 1.0, colors.line);
        }
        let x = area.x + 14.0;
        let mut y = area.y + 14.0;

        if Self::draw_button(
            ui,
            ("i2c_scan", 0),
            RectF::new(x, y, 160.0, 30.0),
            "Scan I2C1 Bus",
            false,
            false,
        ) {
            match i2c_scan(self.transport.as_ref()) {
                Ok(found) => {
                    let count = found.len();
                    self.i2c_found = found;
                    self.i2c_scanned = true;
                    self.set_ok(format!("I2C1 scan complete: {count} device(s) found"));
                }
                Err(e) => self.set_err(format!("I2C1 scan failed: {e}")),
            }
        }

        let summary = if !self.i2c_scanned {
            String::from("Click 'Scan I2C1 Bus' to probe 7-bit addresses 0x03..0x77")
        } else if self.i2c_found.is_empty() {
            String::from("No I2C devices responded on /dev/i2c1")
        } else {
            let list: Vec<String> = self
                .i2c_found
                .iter()
                .map(|a| format!("0x{a:02x}"))
                .collect();
            format!("Detected ({}): {}", self.i2c_found.len(), list.join(", "))
        };
        Self::draw_text(
            ui,
            RectF::new(x + 174.0, y, (area.w - 200.0).max(160.0), 30.0),
            &summary,
            ui.fonts().body,
            colors.text,
            Align::Left,
        );
        y += 44.0;

        // 16x8 address grid
        let cell_w = ((area.w - 64.0) / 16.0).clamp(24.0, 40.0);
        let cell_h = 28.0;
        for row in 0u8..8 {
            let ry = y + (row as f32) * (cell_h + 4.0);
            Self::draw_text(
                ui,
                RectF::new(x, ry, 34.0, cell_h),
                &format!("{:02x}:", row * 16),
                ui.fonts().mono,
                colors.text2,
                Align::Left,
            );
            for col in 0u8..16 {
                let addr = row * 16 + col;
                let cx = x + 38.0 + (col as f32) * cell_w;
                let cell = RectF::new(cx, ry, cell_w - 3.0, cell_h - 2.0);
                let valid = (0x03..=0x77).contains(&addr);
                let hit = valid && self.i2c_found.contains(&addr);
                let bg = if hit {
                    colors.accent
                } else if valid {
                    colors.surface
                } else {
                    colors.surface2
                };
                let fg = if hit { colors.on_accent } else { colors.text2 };
                {
                    let mut p = ui.painter();
                    p.fill_round_rect(cell, 4.0, bg);
                    if valid {
                        p.stroke_round_rect(cell, 4.0, 1.0, colors.line);
                    }
                }
                let txt = if !valid {
                    String::new()
                } else if hit {
                    format!("{addr:02x}")
                } else {
                    String::from("--")
                };
                Self::draw_text(ui, cell, &txt, ui.fonts().mono, fg, Align::Center);
            }
        }
    }

    fn draw_pwm_tab(&mut self, ui: &mut Ui<'_>, area: RectF) {
        let colors = *ui.colors();
        let card_h = ((area.h - 12.0) * 0.5).max(140.0);
        for ch in 0usize..2 {
            let cy = area.y + (ch as f32) * (card_h + 12.0);
            let card = RectF::new(area.x, cy, area.w, card_h);
            {
                let mut p = ui.painter();
                p.fill_round_rect(card, 8.0, colors.surface2);
                p.stroke_round_rect(card, 8.0, 1.0, colors.line);
            }
            let x = card.x + 14.0;
            let mut y = card.y + 12.0;
            let st = self.pwm_state[ch];
            let title = format!(
                "PWM0 Channel {} (GPIO {}) - {}  [{} Hz, {}%]",
                ch,
                if ch == 0 { "12 / 18" } else { "13 / 19" },
                if st.enabled != 0 { "ENABLED" } else { "OFF" },
                self.pwm_freq_hz[ch],
                self.pwm_duty_pct[ch]
            );
            Self::draw_text(
                ui,
                RectF::new(x, y, card.w - 28.0, 24.0),
                &title,
                ui.fonts().dialog_title,
                colors.text,
                Align::Left,
            );
            y += 32.0;

            // Frequency presets
            for (fi, &freq) in [50u32, 1_000, 10_000].iter().enumerate() {
                let lbl = if freq >= 1000 {
                    format!("CH{ch} {} kHz", freq / 1000)
                } else {
                    format!("CH{ch} {freq} Hz")
                };
                if Self::draw_button(
                    ui,
                    ("pwm_freq", (ch as u32) * 10 + fi as u32),
                    RectF::new(x + (fi as f32) * 116.0, y, 108.0, 28.0),
                    &lbl,
                    self.pwm_freq_hz[ch] == freq,
                    false,
                ) {
                    self.pwm_freq_hz[ch] = freq;
                }
            }
            y += 36.0;

            // Duty presets
            for (di, &duty) in [0u32, 25, 50, 75, 100].iter().enumerate() {
                let lbl = format!("CH{ch} {duty}%");
                if Self::draw_button(
                    ui,
                    ("pwm_duty", (ch as u32) * 10 + di as u32),
                    RectF::new(x + (di as f32) * 86.0, y, 78.0, 28.0),
                    &lbl,
                    self.pwm_duty_pct[ch] == duty,
                    false,
                ) {
                    self.pwm_duty_pct[ch] = duty;
                }
            }
            y += 36.0;

            // Apply / Disable
            if Self::draw_button(
                ui,
                ("pwm_apply", ch as u32),
                RectF::new(x, y, 130.0, 28.0),
                &format!("Enable PWM{ch}"),
                st.enabled != 0,
                false,
            ) {
                match pwm_config_from_freq_duty(
                    ch as u32,
                    self.pwm_freq_hz[ch],
                    self.pwm_duty_pct[ch] as f32,
                ) {
                    Ok(cfg) => match self.transport.pwm_configure(cfg) {
                        Ok(()) => {
                            self.pwm_state[ch] = cfg;
                            self.set_ok(format!(
                                "PWM{ch} enabled: {} Hz, {}%",
                                self.pwm_freq_hz[ch], self.pwm_duty_pct[ch]
                            ));
                        }
                        Err(e) => self.set_err(format!("PWM{ch}: {e}")),
                    },
                    Err(e) => self.set_err(format!("PWM{ch} config: {e}")),
                }
            }
            if Self::draw_button(
                ui,
                ("pwm_off", ch as u32),
                RectF::new(x + 140.0, y, 120.0, 28.0),
                &format!("Stop PWM{ch}"),
                st.enabled == 0,
                false,
            ) {
                let off = PwmConfig {
                    channel: ch as u32,
                    enabled: 0,
                    period_ns: 0,
                    duty_ns: 0,
                };
                match self.transport.pwm_configure(off) {
                    Ok(()) => {
                        self.pwm_state[ch] = off;
                        self.set_ok(format!("PWM{ch} stopped"));
                    }
                    Err(e) => self.set_err(format!("PWM{ch} stop: {e}")),
                }
            }
        }
    }
}

impl App for PinsApp {
    fn update(&mut self, ui: &mut Ui<'_>) {
        let colors = *ui.colors();
        let sz = ui.window_size();
        let vp = RectF::new(0.0, 0.0, sz.w, sz.h);

        {
            let mut p = ui.painter();
            p.fill_rect(vp, colors.surface);
        }

        // Top tab bar
        let bar_y = vp.y + 10.0;
        let tabs = [
            ("Header", PinsTab::Header),
            ("I2C Scan", PinsTab::I2c),
            ("PWM", PinsTab::Pwm),
        ];
        for (idx, (label, tab)) in tabs.iter().enumerate() {
            if Self::draw_button(
                ui,
                ("tab", idx as u32),
                RectF::new(vp.x + 12.0 + (idx as f32) * 110.0, bar_y, 102.0, 30.0),
                label,
                self.tab == *tab,
                false,
            ) {
                self.tab = *tab;
            }
        }

        if Self::draw_button(
            ui,
            ("autopoll", 0),
            RectF::new(vp.x + vp.w - 134.0, bar_y, 122.0, 30.0),
            if self.auto_poll {
                "Live Poll: ON"
            } else {
                "Live Poll: OFF"
            },
            self.auto_poll,
            false,
        ) {
            self.auto_poll = !self.auto_poll;
        }

        let content = RectF::new(
            vp.x + 12.0,
            bar_y + 40.0,
            (vp.w - 24.0).max(300.0),
            (vp.h - 90.0).max(200.0),
        );
        match self.tab {
            PinsTab::Header => self.draw_header_tab(ui, content),
            PinsTab::I2c => self.draw_i2c_tab(ui, content),
            PinsTab::Pwm => self.draw_pwm_tab(ui, content),
        }

        // Bottom status bar
        let status_rect = RectF::new(vp.x + 12.0, vp.y + vp.h - 32.0, vp.w - 24.0, 24.0);
        Self::draw_text(
            ui,
            status_rect,
            &self.status_line,
            ui.fonts().caption,
            if self.status_is_err {
                colors.danger_text
            } else {
                colors.text2
            },
            Align::Left,
        );

        if self.auto_poll {
            ui.request_repaint_after(Duration::from_millis(250));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fe_pins::MockPinTransport;
    use fe_ui::testing::{InputScript, TestApp, TestConfig};

    #[test]
    fn pins_app_renders_and_controls_gpio_i2c_pwm() {
        let mock = MockPinTransport::new();
        mock.add_i2c_device(0x48, &[0x42]);
        let app = PinsApp::with_transport(Box::new(mock), PinsTab::Header);
        let mut harness = TestApp::new(app, TestConfig::new(820.0, 560.0)).unwrap();

        let script = InputScript::new()
            .click_label("Claim Pin")
            .click_label("Set Output")
            .click_label("Drive HIGH (1)")
            .click_label("I2C Scan")
            .click_label("Scan I2C1 Bus")
            .click_label("PWM")
            .click_label("Enable PWM0");

        harness.run_script(&script).unwrap();
        assert_eq!(harness.app().tab(), PinsTab::Pwm);
        assert_eq!(harness.app().i2c_found(), &[0x48]);
        assert!(harness.app().status_line().contains("PWM0 enabled"));
    }
}
