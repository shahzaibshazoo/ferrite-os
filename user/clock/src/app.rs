//! Graphical UI for the Ferrite OS Clock application (`clock`).

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::time::Duration;

use fe_abi::input::{KEY_ENTER, KEY_ESC, KEY_KPENTER, KEY_LEFT, KEY_RIGHT, KEY_SPACE};
use fe_display::Notification;
use fe_font::{Align, Ellipsis, Family, LayoutOptions, TextStyle, Weight, Wrap, layout_text};
use fe_gfx::{Color, Point, RectF};
use fe_ui::{App, Length, Size, StackLayout, TextFieldOptions, Ui, WindowCommand};
use fe_ulib::time::{Instant, SystemTime};
use fe_util::datetime::{Date, Weekday, days_in_year, month_name};
use fe_util::tz::TimeZone;

use crate::config::{ClockConfig, ClockTab};
use crate::model::{
    AlarmItem, StopwatchState, TimerItem, build_calendar_rows, format_duration_hms,
    format_stopwatch_ms,
};
use crate::world::{
    WorldClockRow, detect_local_timezone, format_time_parts, format_utc_offset, format_zone_city,
    search_timezones,
};

/// Time source abstraction so tests can drive exact wall-clock and monotonic timestamps.
#[derive(Clone, Debug)]
pub enum ClockSource {
    /// Live system wall clock (`SystemTime::now`) and monotonic clock (`Instant::now`).
    System,
    /// Deterministic clock for reproducible tests and screenshots.
    Fixed {
        unix_secs: i64,
        monotonic_ms: u64,
        local_tz_name: String,
    },
}

impl ClockSource {
    pub fn fixed(unix_secs: i64, local_tz_name: &str) -> ClockSource {
        ClockSource::Fixed {
            unix_secs,
            monotonic_ms: 0,
            local_tz_name: local_tz_name.to_string(),
        }
    }

    pub fn advance(&mut self, delta_ms: u64) {
        if let ClockSource::Fixed {
            unix_secs,
            monotonic_ms,
            ..
        } = self
        {
            let prev_s = *monotonic_ms / 1000;
            *monotonic_ms = monotonic_ms.saturating_add(delta_ms);
            let next_s = *monotonic_ms / 1000;
            *unix_secs = unix_secs.saturating_add((next_s - prev_s) as i64);
        }
    }

    pub fn set_unix_secs(&mut self, new_unix: i64) {
        if let ClockSource::Fixed { unix_secs, .. } = self {
            *unix_secs = new_unix;
        }
    }
}

/// Top-level application state for Ferrite OS Clock.
pub struct ClockApp {
    config: ClockConfig,
    persist_config: bool,
    config_dirty: bool,
    last_window_size: (u32, u32),
    source: ClockSource,
    local_tz: TimeZone,
    last_instant: Option<Instant>,
    last_fixed_ms: u64,

    // World clocks UI state
    zone_search: String,
    world_error: Option<String>,

    // Stopwatch
    stopwatch: StopwatchState,

    // Timers
    timers: Vec<TimerItem>,
    next_timer_id: u32,
    timer_hours: String,
    timer_minutes: String,
    timer_seconds: String,
    timer_label: String,
    timer_error: Option<String>,

    // Alarms
    next_alarm_id: u32,
    alarm_hour: String,
    alarm_minute: String,
    alarm_label: String,
    alarm_days_mask: u8,
    alarm_error: Option<String>,

    // Calendar
    cal_year: i32,
    cal_month: u8,
    cal_selected: Date,

    // Notifications sent (tracked for UI status & test assertions)
    notifications_sent: Vec<(String, String)>,
    status_banner: Option<(String, bool)>,
}

impl ClockApp {
    pub fn new(config: ClockConfig) -> ClockApp {
        Self::new_with_source(config, ClockSource::System, true)
    }

    pub fn new_with_source(
        config: ClockConfig,
        source: ClockSource,
        persist_config: bool,
    ) -> ClockApp {
        let local_tz = match &source {
            ClockSource::System => detect_local_timezone(),
            ClockSource::Fixed { local_tz_name, .. } => {
                TimeZone::find(local_tz_name).unwrap_or_else(TimeZone::utc)
            }
        };
        let now_unix = match &source {
            ClockSource::System => SystemTime::now().unix_nanos().div_euclid(1_000_000_000),
            ClockSource::Fixed { unix_secs, .. } => *unix_secs,
        };
        let today = local_tz.to_local(now_unix).datetime.date;
        let next_alarm_id = config
            .alarms
            .iter()
            .map(|a| a.id)
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        let last_window_size = (config.window_width, config.window_height);

        ClockApp {
            config,
            persist_config,
            config_dirty: false,
            last_window_size,
            source,
            local_tz,
            last_instant: None,
            last_fixed_ms: 0,
            zone_search: String::new(),
            world_error: None,
            stopwatch: StopwatchState::default(),
            timers: Vec::new(),
            next_timer_id: 1,
            timer_hours: String::from("0"),
            timer_minutes: String::from("5"),
            timer_seconds: String::from("0"),
            timer_label: String::new(),
            timer_error: None,
            next_alarm_id,
            alarm_hour: String::from("07"),
            alarm_minute: String::from("30"),
            alarm_label: String::from("Wake up"),
            alarm_days_mask: 0x1F,
            alarm_error: None,
            cal_year: today.year(),
            cal_month: today.month(),
            cal_selected: today,
            notifications_sent: Vec::new(),
            status_banner: None,
        }
    }

    pub fn tab(&self) -> ClockTab {
        self.config.tab
    }

    pub fn stopwatch(&self) -> &StopwatchState {
        &self.stopwatch
    }

    pub fn timers(&self) -> &[TimerItem] {
        &self.timers
    }

    pub fn alarms(&self) -> &[AlarmItem] {
        &self.config.alarms
    }

    pub fn world_zones(&self) -> &[String] {
        &self.config.world_zones
    }

    pub fn calendar_ym(&self) -> (i32, u8) {
        (self.cal_year, self.cal_month)
    }

    pub fn calendar_selected(&self) -> Date {
        self.cal_selected
    }

    pub fn notifications_sent(&self) -> &[(String, String)] {
        &self.notifications_sent
    }

    pub fn timer_error(&self) -> Option<&str> {
        self.timer_error.as_deref()
    }

    pub fn alarm_error(&self) -> Option<&str> {
        self.alarm_error.as_deref()
    }

    /// Advances deterministic time in tests (`ClockSource::Fixed`).
    pub fn advance_fixed_ms(&mut self, delta_ms: u64) {
        self.source.advance(delta_ms);
    }

    /// Sets deterministic Unix timestamp in tests (`ClockSource::Fixed`).
    pub fn set_fixed_unix_secs(&mut self, unix_secs: i64) {
        self.source.set_unix_secs(unix_secs);
    }

    fn current_unix_and_delta_ms(&mut self) -> (i64, u64) {
        match &self.source {
            ClockSource::System => {
                let now_inst = Instant::now();
                let delta_ms = match self.last_instant {
                    Some(prev) => now_inst.saturating_duration_since(prev).as_millis() as u64,
                    None => 0,
                };
                self.last_instant = Some(now_inst);
                let unix_secs = SystemTime::now().unix_nanos().div_euclid(1_000_000_000);
                (unix_secs, delta_ms)
            }
            ClockSource::Fixed {
                unix_secs,
                monotonic_ms,
                ..
            } => {
                let delta_ms = monotonic_ms.saturating_sub(self.last_fixed_ms);
                self.last_fixed_ms = *monotonic_ms;
                (*unix_secs, delta_ms)
            }
        }
    }

    fn emit_notification(&mut self, ui: &mut Ui<'_>, title: &str, body: &str) {
        let mut notif = Notification::new(title, body);
        notif.icon = String::from("clock");
        ui.send_command(WindowCommand::Notify(notif));
        self.notifications_sent
            .push((title.to_string(), body.to_string()));
        self.status_banner = Some((format!("{title}: {body}"), false));
    }

    fn save_config_if_dirty(&mut self) {
        if self.config_dirty && self.persist_config {
            let _ = self.config.save_default();
        }
        self.config_dirty = false;
    }

    fn set_tab(&mut self, tab: ClockTab) {
        if self.config.tab != tab {
            self.config.tab = tab;
            self.config_dirty = true;
        }
    }

    fn add_world_zone(&mut self, zone: &str) {
        let Some(tz) = TimeZone::find(zone) else {
            self.world_error = Some(format!("Unknown timezone: {zone}"));
            return;
        };
        let canonical = tz.name().to_string();
        if self.config.world_zones.iter().any(|z| z == &canonical) {
            self.world_error = Some(format!("{} is already in your world clocks.", canonical));
            return;
        }
        self.config.world_zones.push(canonical);
        self.world_error = None;
        self.zone_search.clear();
        self.config_dirty = true;
    }

    fn add_timer_from_secs(&mut self, secs: u64, label: String) {
        match TimerItem::new(self.next_timer_id, label, secs) {
            Ok(item) => {
                self.next_timer_id = self.next_timer_id.saturating_add(1);
                self.timers.insert(0, item);
                self.timer_error = None;
            }
            Err(msg) => {
                self.timer_error = Some(msg.to_string());
            }
        }
    }

    fn add_custom_timer(&mut self) {
        let h = parse_nonneg_u64(&self.timer_hours);
        let m = parse_nonneg_u64(&self.timer_minutes);
        let s = parse_nonneg_u64(&self.timer_seconds);
        let (Ok(h), Ok(m), Ok(s)) = (h, m, s) else {
            self.timer_error = Some(String::from(
                "Enter whole numbers for hours, minutes, and seconds.",
            ));
            return;
        };
        if m > 59 || s > 59 {
            self.timer_error = Some(String::from(
                "Minutes and seconds must be between 0 and 59.",
            ));
            return;
        }
        let total = h
            .saturating_mul(3600)
            .saturating_add(m.saturating_mul(60))
            .saturating_add(s);
        let label = self.timer_label.clone();
        self.add_timer_from_secs(total, label);
        if self.timer_error.is_none() {
            self.timer_label.clear();
        }
    }

    fn add_custom_alarm(&mut self) {
        let Ok(h) = self.alarm_hour.trim().parse::<u8>() else {
            self.alarm_error = Some(String::from("Alarm hour must be a whole number (0-23)."));
            return;
        };
        let Ok(m) = self.alarm_minute.trim().parse::<u8>() else {
            self.alarm_error = Some(String::from("Alarm minute must be a whole number (0-59)."));
            return;
        };
        match AlarmItem::new(
            self.next_alarm_id,
            h,
            m,
            self.alarm_label.clone(),
            self.alarm_days_mask,
        ) {
            Ok(item) => {
                self.next_alarm_id = self.next_alarm_id.saturating_add(1);
                self.config.alarms.push(item);
                self.config.alarms.sort_by_key(|a| (a.hour, a.minute, a.id));
                self.alarm_error = None;
                self.config_dirty = true;
            }
            Err(msg) => {
                self.alarm_error = Some(msg.to_string());
            }
        }
    }

    fn step_calendar_month(&mut self, delta_months: i32) {
        let total = self.cal_year * 12 + (self.cal_month as i32 - 1) + delta_months;
        let new_year = total.div_euclid(12).clamp(1970, 2999);
        let new_month = (total.rem_euclid(12) + 1) as u8;
        self.cal_year = new_year;
        self.cal_month = new_month;
    }

    fn draw_aligned_text(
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

    fn draw_pill_button(
        ui: &mut Ui<'_>,
        id_salt: (&str, u32),
        rect: RectF,
        label: &str,
        active: bool,
        danger: bool,
    ) -> bool {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        let id = ui.make_id(id_salt);
        let resp = ui.interact(id, rect, true);
        ui.record_widget(id, "button", label, rect);

        let (bg, fg, border) = if danger {
            if resp.pressed {
                (colors.danger, colors.on_danger, colors.danger)
            } else if resp.hovered {
                (colors.danger_soft, colors.danger_text, colors.danger)
            } else {
                (colors.surface, colors.danger_text, colors.line)
            }
        } else if active {
            if resp.pressed {
                (
                    colors.accent_pressed,
                    colors.on_accent,
                    colors.accent_pressed,
                )
            } else if resp.hovered {
                (colors.accent_hover, colors.on_accent, colors.accent_hover)
            } else {
                (colors.accent, colors.on_accent, colors.accent)
            }
        } else if resp.pressed || resp.hovered {
            (colors.surface3, colors.text, colors.line_strong)
        } else {
            (colors.surface, colors.text, colors.line)
        };

        {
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
        }
        Self::draw_aligned_text(
            ui,
            RectF::new(rect.x + 6.0, rect.y, (rect.w - 12.0).max(8.0), rect.h),
            label,
            ui.fonts().strong,
            fg,
            Align::Center,
        );
        if resp.clicked {
            ui.request_repaint();
        }
        resp.clicked
    }

    fn draw_toolbar(&mut self, ui: &mut Ui<'_>) {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        let rect = ui.allocate_sized(Length::Fill(1.0), Length::Fixed(48.0), Size::new(0.0, 48.0));
        {
            let mut p = ui.painter();
            p.fill_rect(rect, colors.surface2);
            p.hline(rect.x, rect.bottom() - 1.0, rect.w, colors.line);
        }

        let inner = inset_xy(rect, metrics.space_3, metrics.space_2);
        let seg_w = (inner.w - 190.0).clamp(320.0, 480.0);
        let seg_rect = RectF::new(inner.x, inner.y, seg_w, inner.h);
        let mut tab_idx = self.config.tab.index();
        ui.with_rect(seg_rect, StackLayout::row(0.0), |ui| {
            ui.segmented_control(
                &["Clock", "Stopwatch", "Timers", "Alarms", "Calendar"],
                &mut tab_idx,
            );
        });
        let chosen = ClockTab::from_index(tab_idx);
        if chosen != self.config.tab {
            self.set_tab(chosen);
            ui.request_repaint();
        }

        // Right-aligned format toggles: 24h/12h and Seconds
        let sec_w = 72.0_f32;
        let fmt_w = 64.0_f32;
        let sec_rect = RectF::new(inner.right() - sec_w, inner.y + 1.0, sec_w, inner.h - 2.0);
        let fmt_rect = RectF::new(
            sec_rect.x - 8.0 - fmt_w,
            inner.y + 1.0,
            fmt_w,
            inner.h - 2.0,
        );
        if Self::draw_pill_button(
            ui,
            ("tb_fmt", 0),
            fmt_rect,
            if self.config.use_24h { "24h" } else { "12h" },
            self.config.use_24h,
            false,
        ) {
            self.config.use_24h = !self.config.use_24h;
            self.config_dirty = true;
        }
        if Self::draw_pill_button(
            ui,
            ("tb_sec", 1),
            sec_rect,
            if self.config.show_seconds {
                "Sec on"
            } else {
                "Sec off"
            },
            self.config.show_seconds,
            false,
        ) {
            self.config.show_seconds = !self.config.show_seconds;
            self.config_dirty = true;
        }
    }

    fn draw_clock_tab(&mut self, ui: &mut Ui<'_>, body: RectF, unix_secs: i64) -> bool {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        let local_zoned = self.local_tz.to_local(unix_secs);
        let (hm, sec, period) = format_time_parts(&local_zoned, self.config.use_24h);
        let date = local_zoned.datetime.date;
        let iso = date.iso_week();
        let full_date = format!(
            "{}, {} {} {}",
            date.weekday().name(),
            date.day(),
            month_name(date.month()),
            date.year()
        );
        let (local_city, _) = format_zone_city(self.local_tz.name());
        let tz_meta = format!(
            "{} ({})  |  {}  |  ISO Week {}",
            local_city,
            local_zoned.abbreviation.as_str(),
            format_utc_offset(local_zoned.offset),
            iso.week
        );

        let mut search_focused = false;
        let padded = inset_xy(body, metrics.space_4, metrics.space_3);
        let wide = padded.w >= 760.0;

        let (hero_rect, world_rect) = if wide {
            let hero_w = (padded.w * 0.48).clamp(340.0, 560.0);
            let gap = metrics.space_4;
            (
                RectF::new(padded.x, padded.y, hero_w, padded.h),
                RectF::new(
                    padded.x + hero_w + gap,
                    padded.y,
                    (padded.w - hero_w - gap).max(240.0),
                    padded.h,
                ),
            )
        } else {
            let hero_h = 220.0_f32.min(padded.h * 0.44);
            let gap = metrics.space_3;
            (
                RectF::new(padded.x, padded.y, padded.w, hero_h),
                RectF::new(
                    padded.x,
                    padded.y + hero_h + gap,
                    padded.w,
                    (padded.h - hero_h - gap).max(160.0),
                ),
            )
        };

        // 1. Local Digital Clock Hero Card (IBM Plex Sans, crisp typographic hierarchy)
        {
            let mut p = ui.painter();
            p.fill_round_rect(hero_rect, metrics.radius_window, colors.surface);
            p.stroke_round_rect(hero_rect, metrics.radius_window, 1.0, colors.line);
        }

        let hero_inner = inset_xy(hero_rect, metrics.space_4, metrics.space_4);
        let big_size = if hero_inner.w >= 420.0 {
            82.0_f32
        } else if hero_inner.w >= 320.0 {
            66.0_f32
        } else {
            52.0_f32
        };
        let sec_size = (big_size * 0.40).clamp(22.0, 34.0);

        let block_h = big_size + 78.0;
        let top_y = hero_inner.y + ((hero_inner.h - block_h) * 0.45).max(0.0);

        // Local caption badge
        let badge_rect = RectF::new(hero_inner.x, top_y, 118.0, 24.0);
        {
            let mut p = ui.painter();
            p.fill_round_rect(badge_rect, 12.0, colors.accent_soft);
        }
        Self::draw_aligned_text(
            ui,
            badge_rect,
            "LOCAL TIME",
            TextStyle {
                family: Family::Sans,
                weight: Weight::MEDIUM,
                size: 11.0,
                ..ui.fonts().caption
            },
            colors.accent_text,
            Align::Center,
        );

        // Large Plex Sans digits (HH:MM + optional :SS + AM/PM)
        let time_y = top_y + 34.0;
        let hm_style = TextStyle {
            family: Family::Sans,
            weight: Weight::BOLD,
            size: big_size,
            color: colors.text.premultiplied(),
            ..ui.fonts().page_title
        };
        let hm_opts = LayoutOptions {
            max_width: Some(hero_inner.w),
            align: Align::Left,
            wrap: Wrap::None,
            ellipsis: Ellipsis::None,
            ..LayoutOptions::default()
        };
        let hm_layout = layout_text(ui.font_set(), &hm, hm_style, &hm_opts);
        let hm_w = hm_layout.width() as f32;
        let hm_h = hm_layout.height() as f32;
        ui.painter()
            .text_layout(Point::new(hero_inner.x, time_y), &hm, hm_style, &hm_opts);

        let mut cursor_x = hero_inner.x + hm_w + 6.0;
        if self.config.show_seconds {
            let sec_text = format!(":{sec}");
            let sec_style = TextStyle {
                family: Family::Sans,
                weight: Weight::MEDIUM,
                size: sec_size,
                color: colors.text2.premultiplied(),
                ..ui.fonts().section_title
            };
            let sec_opts = LayoutOptions {
                max_width: Some((hero_inner.right() - cursor_x).max(20.0)),
                align: Align::Left,
                wrap: Wrap::None,
                ellipsis: Ellipsis::None,
                ..LayoutOptions::default()
            };
            let sec_layout = layout_text(ui.font_set(), &sec_text, sec_style, &sec_opts);
            let sec_y = time_y + (hm_h - sec_layout.height() as f32) * 0.72;
            ui.painter()
                .text_layout(Point::new(cursor_x, sec_y), &sec_text, sec_style, &sec_opts);
            cursor_x += sec_layout.width() as f32 + 10.0;
        }
        if !period.is_empty() {
            let per_style = TextStyle {
                family: Family::Sans,
                weight: Weight::BOLD,
                size: (sec_size * 0.65).max(16.0),
                color: colors.accent_text.premultiplied(),
                ..ui.fonts().section_title
            };
            let per_opts = LayoutOptions {
                max_width: Some((hero_inner.right() - cursor_x).max(20.0)),
                align: Align::Left,
                wrap: Wrap::None,
                ellipsis: Ellipsis::None,
                ..LayoutOptions::default()
            };
            let per_y = time_y + hm_h * 0.24;
            ui.painter()
                .text_layout(Point::new(cursor_x, per_y), period, per_style, &per_opts);
        }

        // Date line & timezone metadata below digits
        let date_rect = RectF::new(hero_inner.x, time_y + hm_h + 12.0, hero_inner.w, 26.0);
        Self::draw_aligned_text(
            ui,
            date_rect,
            &full_date,
            ui.fonts().section_title,
            colors.text,
            Align::Left,
        );
        let tz_rect = RectF::new(hero_inner.x, date_rect.bottom() + 4.0, hero_inner.w, 20.0);
        Self::draw_aligned_text(
            ui,
            tz_rect,
            &tz_meta,
            ui.fonts().caption,
            colors.text3,
            Align::Left,
        );

        // Quick summary footer inside hero card (active timers / enabled alarms)
        let active_timers = self.timers.iter().filter(|t| t.running).count();
        let enabled_alarms = self.config.alarms.iter().filter(|a| a.enabled).count();
        let footer_y = (hero_inner.bottom() - 42.0).max(tz_rect.bottom() + 18.0);
        if footer_y + 34.0 <= hero_inner.bottom() + 4.0 {
            let foot_rect = RectF::new(hero_inner.x, footer_y, hero_inner.w, 34.0);
            {
                let mut p = ui.painter();
                p.hline(foot_rect.x, foot_rect.y, foot_rect.w, colors.line);
            }
            let summary = format!(
                "{} world clocks  |  {} running timers  |  {} active alarms",
                self.config.world_zones.len(),
                active_timers,
                enabled_alarms
            );
            Self::draw_aligned_text(
                ui,
                RectF::new(foot_rect.x, foot_rect.y + 8.0, foot_rect.w, 24.0),
                &summary,
                ui.fonts().caption,
                colors.text2,
                Align::Left,
            );
        }

        // 2. World Clocks Card (search + add + live rows with day difference)
        {
            let mut p = ui.painter();
            p.fill_round_rect(world_rect, metrics.radius_window, colors.surface);
            p.stroke_round_rect(world_rect, metrics.radius_window, 1.0, colors.line);
        }
        let w_inner = inset_xy(world_rect, metrics.space_3, metrics.space_3);
        ui.with_rect(w_inner, StackLayout::column(8.0), |ui| {
            // Header + Search box
            let hdr_rect =
                ui.allocate_sized(Length::Fill(1.0), Length::Fixed(24.0), Size::new(0.0, 24.0));
            Self::draw_aligned_text(
                ui,
                hdr_rect,
                "World Clocks",
                ui.fonts().section_title,
                colors.text,
                Align::Left,
            );

            let search_opts = TextFieldOptions::default()
                .placeholder("Search city or timezone (e.g. Tokyo, Berlin, UTC+5)...")
                .clear_button(true);
            let s_resp =
                ui.text_field_with("Search World Clocks", &mut self.zone_search, &search_opts);
            search_focused = ui.is_focused(s_resp.id);

            if let Some(err) = &self.world_error {
                let er =
                    ui.allocate_sized(Length::Fill(1.0), Length::Fixed(18.0), Size::new(0.0, 18.0));
                Self::draw_aligned_text(
                    ui,
                    er,
                    err,
                    ui.fonts().caption,
                    colors.danger_text,
                    Align::Left,
                );
            }

            // Search results panel when query is non-empty
            if !self.zone_search.trim().is_empty() {
                let matches = search_timezones(&self.zone_search, unix_secs, 5);
                if matches.is_empty() {
                    let empty_r = ui.allocate_sized(
                        Length::Fill(1.0),
                        Length::Fixed(28.0),
                        Size::new(0.0, 28.0),
                    );
                    Self::draw_aligned_text(
                        ui,
                        empty_r,
                        "No matching timezones found.",
                        ui.fonts().caption,
                        colors.text3,
                        Align::Left,
                    );
                } else {
                    let mut to_add: Option<&'static str> = None;
                    for (idx, zone) in matches.iter().enumerate() {
                        let rr = ui.allocate_sized(
                            Length::Fill(1.0),
                            Length::Fixed(32.0),
                            Size::new(0.0, 32.0),
                        );
                        let already = self.config.world_zones.iter().any(|z| z == zone);
                        {
                            let mut p = ui.painter();
                            p.fill_round_rect(rr, metrics.radius_small, colors.surface2);
                        }
                        let (city, region) = format_zone_city(zone);
                        let off_txt = TimeZone::find(zone)
                            .map(|tz| format_utc_offset(tz.utc_offset(unix_secs)))
                            .unwrap_or_default();
                        let label_txt = format!("{city} ({region})  {off_txt}");
                        Self::draw_aligned_text(
                            ui,
                            RectF::new(rr.x + 8.0, rr.y, (rr.w - 86.0).max(40.0), rr.h),
                            &label_txt,
                            ui.fonts().body,
                            colors.text,
                            Align::Left,
                        );
                        let btn_r = RectF::new(rr.right() - 72.0, rr.y + 3.0, 68.0, rr.h - 6.0);
                        let btn_lbl = if already { "Added" } else { "+ Add" };
                        if !already
                            && Self::draw_pill_button(
                                ui,
                                ("add_tz", idx as u32),
                                btn_r,
                                btn_lbl,
                                true,
                                false,
                            )
                        {
                            to_add = Some(*zone);
                        } else if already {
                            Self::draw_aligned_text(
                                ui,
                                btn_r,
                                "Added",
                                ui.fonts().caption,
                                colors.text3,
                                Align::Center,
                            );
                        }
                    }
                    if let Some(z) = to_add {
                        self.add_world_zone(z);
                    }
                }
            }

            // Pinned world clocks list
            let list_avail = ui.available_rect();
            let zones_snapshot = self.config.world_zones.clone();
            if zones_snapshot.is_empty() {
                Self::draw_aligned_text(
                    ui,
                    RectF::new(list_avail.x, list_avail.y + 24.0, list_avail.w, 24.0),
                    "No world clocks pinned. Search above to add cities.",
                    ui.fonts().body,
                    colors.text3,
                    Align::Center,
                );
            } else {
                let mut remove_idx: Option<usize> = None;
                let row_h = 62.0_f32;
                ui.scroll_area(
                    ui.make_id("world_scroll"),
                    Size::new(list_avail.w, list_avail.h.max(80.0)),
                    |ui| {
                        for (idx, zone_name) in zones_snapshot.iter().enumerate() {
                            let Some(row) = WorldClockRow::evaluate(
                                zone_name,
                                unix_secs,
                                &local_zoned,
                                self.config.use_24h,
                            ) else {
                                continue;
                            };
                            let rr = ui.allocate_sized(
                                Length::Fill(1.0),
                                Length::Fixed(row_h),
                                Size::new(0.0, row_h),
                            );
                            {
                                let mut p = ui.painter();
                                p.fill_round_rect(rr, metrics.radius_control, colors.surface2);
                                p.stroke_round_rect(rr, metrics.radius_control, 1.0, colors.line);
                            }

                            // Left side: City + Region + offset delta & day diff badge
                            let left_w = (rr.w - 196.0).max(80.0);
                            Self::draw_aligned_text(
                                ui,
                                RectF::new(rr.x + 12.0, rr.y + 7.0, left_w, 22.0),
                                &row.city,
                                ui.fonts().strong,
                                colors.text,
                                Align::Left,
                            );
                            let sub = format!(
                                "{}  |  {}  |  {}",
                                row.region, row.abbreviation, row.offset_delta
                            );
                            Self::draw_aligned_text(
                                ui,
                                RectF::new(rr.x + 12.0, rr.y + 31.0, left_w, 20.0),
                                &sub,
                                ui.fonts().caption,
                                colors.text3,
                                Align::Left,
                            );

                            // Day difference pill
                            let day_w = 78.0_f32;
                            let time_w = 94.0_f32;
                            let rm_w = 24.0_f32;
                            let rm_r = RectF::new(rr.right() - rm_w - 8.0, rr.y + 19.0, rm_w, 24.0);
                            let time_r =
                                RectF::new(rm_r.x - time_w - 6.0, rr.y + 8.0, time_w, 28.0);
                            let day_r = RectF::new(rm_r.x - day_w - 6.0, rr.y + 36.0, day_w, 18.0);

                            let time_str = if self.config.show_seconds {
                                if row.period.is_empty() {
                                    format!("{}:{}", row.time_hm, row.seconds)
                                } else {
                                    format!("{}:{} {}", row.time_hm, row.seconds, row.period)
                                }
                            } else if row.period.is_empty() {
                                row.time_hm.clone()
                            } else {
                                format!("{} {}", row.time_hm, row.period)
                            };
                            Self::draw_aligned_text(
                                ui,
                                time_r,
                                &time_str,
                                TextStyle {
                                    family: Family::Sans,
                                    weight: Weight::BOLD,
                                    size: 18.0,
                                    ..ui.fonts().section_title
                                },
                                colors.text,
                                Align::Right,
                            );

                            let day_col = if row.day_delta > 0 {
                                colors.accent_text
                            } else if row.day_delta < 0 {
                                colors.warn
                            } else {
                                colors.text3
                            };
                            Self::draw_aligned_text(
                                ui,
                                day_r,
                                &row.day_diff,
                                ui.fonts().caption,
                                day_col,
                                Align::Right,
                            );

                            if Self::draw_pill_button(
                                ui,
                                ("rm_tz", idx as u32),
                                rm_r,
                                "x",
                                false,
                                true,
                            ) {
                                remove_idx = Some(idx);
                            }
                        }
                    },
                );
                if let Some(i) = remove_idx
                    && i < self.config.world_zones.len()
                {
                    self.config.world_zones.remove(i);
                    self.config_dirty = true;
                }
            }
        });

        search_focused
    }

    fn draw_stopwatch_tab(&mut self, ui: &mut Ui<'_>, body: RectF) {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        let padded = inset_xy(body, metrics.space_4, metrics.space_3);

        ui.with_rect(padded, StackLayout::column(12.0), |ui| {
            // Readout + Controls Card
            let card_h = 188.0_f32;
            let card = ui.allocate_sized(
                Length::Fill(1.0),
                Length::Fixed(card_h),
                Size::new(0.0, card_h),
            );
            {
                let mut p = ui.painter();
                p.fill_round_rect(card, metrics.radius_window, colors.surface);
                p.stroke_round_rect(card, metrics.radius_window, 1.0, colors.line);
            }

            let disp = format_stopwatch_ms(self.stopwatch.elapsed_ms);
            let disp_rect = RectF::new(card.x + 16.0, card.y + 18.0, card.w - 32.0, 96.0);
            Self::draw_aligned_text(
                ui,
                disp_rect,
                &disp,
                TextStyle {
                    family: Family::Sans,
                    weight: Weight::BOLD,
                    size: if card.w >= 640.0 { 68.0 } else { 50.0 },
                    ..ui.fonts().page_title
                },
                colors.text,
                Align::Center,
            );

            // Control buttons centered: Start/Pause, Lap, Reset
            let btn_w = 116.0_f32;
            let btn_h = 36.0_f32;
            let gap = 12.0_f32;
            let total_w = btn_w * 3.0 + gap * 2.0;
            let start_x = card.x + (card.w - total_w) * 0.5;
            let btn_y = card.bottom() - btn_h - 20.0;

            let start_lbl = if self.stopwatch.running {
                "Pause"
            } else if self.stopwatch.elapsed_ms > 0 {
                "Resume"
            } else {
                "Start"
            };
            if Self::draw_pill_button(
                ui,
                ("sw_toggle", 0),
                RectF::new(start_x, btn_y, btn_w, btn_h),
                start_lbl,
                true,
                false,
            ) {
                self.stopwatch.toggle();
            }
            if Self::draw_pill_button(
                ui,
                ("sw_lap", 1),
                RectF::new(start_x + btn_w + gap, btn_y, btn_w, btn_h),
                "Lap",
                false,
                false,
            ) {
                self.stopwatch.record_lap();
            }
            if Self::draw_pill_button(
                ui,
                ("sw_reset", 2),
                RectF::new(start_x + (btn_w + gap) * 2.0, btn_y, btn_w, btn_h),
                "Reset",
                false,
                true,
            ) {
                self.stopwatch.reset();
            }

            // Laps card
            let laps_rect = ui.available_rect();
            {
                let mut p = ui.painter();
                p.fill_round_rect(laps_rect, metrics.radius_window, colors.surface);
                p.stroke_round_rect(laps_rect, metrics.radius_window, 1.0, colors.line);
            }
            let inner = inset_xy(laps_rect, metrics.space_3, metrics.space_3);
            ui.with_rect(inner, StackLayout::column(6.0), |ui| {
                let hdr =
                    ui.allocate_sized(Length::Fill(1.0), Length::Fixed(24.0), Size::new(0.0, 24.0));
                let col_w = hdr.w / 3.0;
                Self::draw_aligned_text(
                    ui,
                    RectF::new(hdr.x + 8.0, hdr.y, col_w - 8.0, hdr.h),
                    "Lap",
                    ui.fonts().strong,
                    colors.text2,
                    Align::Left,
                );
                Self::draw_aligned_text(
                    ui,
                    RectF::new(hdr.x + col_w, hdr.y, col_w, hdr.h),
                    "Lap Split",
                    ui.fonts().strong,
                    colors.text2,
                    Align::Right,
                );
                Self::draw_aligned_text(
                    ui,
                    RectF::new(hdr.x + col_w * 2.0, hdr.y, col_w - 8.0, hdr.h),
                    "Total",
                    ui.fonts().strong,
                    colors.text2,
                    Align::Right,
                );
                ui.painter().hline(hdr.x, hdr.bottom(), hdr.w, colors.line);

                let avail = ui.available_rect();
                if self.stopwatch.laps.is_empty() {
                    Self::draw_aligned_text(
                        ui,
                        RectF::new(avail.x, avail.y + 24.0, avail.w, 24.0),
                        "No laps recorded yet. Press Space to start and L to record a lap.",
                        ui.fonts().body,
                        colors.text3,
                        Align::Center,
                    );
                } else {
                    let extremes = self.stopwatch.extremes();
                    let laps_rev: Vec<_> = self.stopwatch.laps.iter().rev().cloned().collect();
                    let row_h = 30.0_f32;
                    ui.scroll_area(
                        ui.make_id("lap_scroll"),
                        Size::new(avail.w, avail.h.max(60.0)),
                        |ui| {
                            for lap in &laps_rev {
                                let rr = ui.allocate_sized(
                                    Length::Fill(1.0),
                                    Length::Fixed(row_h),
                                    Size::new(0.0, row_h),
                                );
                                let tag = match extremes {
                                    Some((fast, _)) if fast == lap.index => {
                                        Some(("Fastest", colors.ok))
                                    }
                                    Some((_, slow)) if slow == lap.index => {
                                        Some(("Slowest", colors.warn))
                                    }
                                    _ => None,
                                };
                                let label_txt = match tag {
                                    Some((t, _)) => format!("Lap {}  ({t})", lap.index),
                                    None => format!("Lap {}", lap.index),
                                };
                                let fg = tag.map(|(_, c)| c).unwrap_or(colors.text);
                                let cw = rr.w / 3.0;
                                Self::draw_aligned_text(
                                    ui,
                                    RectF::new(rr.x + 8.0, rr.y, cw - 8.0, rr.h),
                                    &label_txt,
                                    ui.fonts().body,
                                    fg,
                                    Align::Left,
                                );
                                Self::draw_aligned_text(
                                    ui,
                                    RectF::new(rr.x + cw, rr.y, cw, rr.h),
                                    &format_stopwatch_ms(lap.lap_ms),
                                    ui.fonts().mono,
                                    fg,
                                    Align::Right,
                                );
                                Self::draw_aligned_text(
                                    ui,
                                    RectF::new(rr.x + cw * 2.0, rr.y, cw - 8.0, rr.h),
                                    &format_stopwatch_ms(lap.total_ms),
                                    ui.fonts().mono,
                                    colors.text2,
                                    Align::Right,
                                );
                            }
                        },
                    );
                }
            });
        });
    }

    fn draw_timers_tab(&mut self, ui: &mut Ui<'_>, body: RectF) -> bool {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        let padded = inset_xy(body, metrics.space_4, metrics.space_3);
        let mut any_input_focused = false;

        ui.with_rect(padded, StackLayout::column(12.0), |ui| {
            // Creation & Quick Presets Card
            let form_h = if self.timer_error.is_some() {
                164.0_f32
            } else {
                140.0_f32
            };
            let card = ui.allocate_sized(
                Length::Fill(1.0),
                Length::Fixed(form_h),
                Size::new(0.0, form_h),
            );
            {
                let mut p = ui.painter();
                p.fill_round_rect(card, metrics.radius_window, colors.surface);
                p.stroke_round_rect(card, metrics.radius_window, 1.0, colors.line);
            }
            let inner = inset_xy(card, metrics.space_3, metrics.space_3);
            ui.with_rect(inner, StackLayout::column(6.0), |ui| {
                // Quick presets row
                let presets: [(&str, u64); 6] = [
                    ("1 min", 60),
                    ("3 min", 180),
                    ("5 min", 300),
                    ("10 min", 600),
                    ("15 min", 900),
                    ("30 min", 1800),
                ];
                let prow =
                    ui.allocate_sized(Length::Fill(1.0), Length::Fixed(30.0), Size::new(0.0, 30.0));
                let pw = ((prow.w - 30.0) / 6.0).clamp(58.0, 110.0);
                for (i, (lbl, secs)) in presets.iter().enumerate() {
                    let r = RectF::new(prow.x + i as f32 * (pw + 6.0), prow.y, pw, prow.h);
                    if Self::draw_pill_button(ui, ("preset", i as u32), r, lbl, false, false) {
                        self.add_timer_from_secs(*secs, (*lbl).to_string());
                    }
                }

                // Column labels for custom timer inputs (`text_field_with` clamps width >= 120px)
                let hrow =
                    ui.allocate_sized(Length::Fill(1.0), Length::Fixed(16.0), Size::new(0.0, 16.0));
                let num_w = 124.0_f32;
                let add_w = 112.0_f32;
                let lbl_w = (hrow.w - num_w * 3.0 - add_w - 32.0).max(124.0);
                let mut hx = hrow.x;
                for (col_lbl, col_w) in [
                    ("Hours", num_w),
                    ("Minutes", num_w),
                    ("Seconds", num_w),
                    ("Label", lbl_w),
                ] {
                    Self::draw_aligned_text(
                        ui,
                        RectF::new(hx + 2.0, hrow.y, col_w - 4.0, hrow.h),
                        col_lbl,
                        ui.fonts().caption,
                        colors.text3,
                        Align::Left,
                    );
                    hx += col_w + 8.0;
                }

                // Custom H / M / S / Label / Start row
                let frow =
                    ui.allocate_sized(Length::Fill(1.0), Length::Fixed(34.0), Size::new(0.0, 34.0));
                let mut x = frow.x;

                ui.with_rect(
                    RectF::new(x, frow.y, num_w, frow.h),
                    StackLayout::row(0.0),
                    |ui| {
                        let r = ui.text_field_with(
                            "Timer Hours",
                            &mut self.timer_hours,
                            &TextFieldOptions::default().placeholder("Hrs"),
                        );
                        any_input_focused |= ui.is_focused(r.id);
                    },
                );
                x += num_w + 8.0;
                ui.with_rect(
                    RectF::new(x, frow.y, num_w, frow.h),
                    StackLayout::row(0.0),
                    |ui| {
                        let r = ui.text_field_with(
                            "Timer Minutes",
                            &mut self.timer_minutes,
                            &TextFieldOptions::default().placeholder("Min"),
                        );
                        any_input_focused |= ui.is_focused(r.id);
                    },
                );
                x += num_w + 8.0;
                ui.with_rect(
                    RectF::new(x, frow.y, num_w, frow.h),
                    StackLayout::row(0.0),
                    |ui| {
                        let r = ui.text_field_with(
                            "Timer Seconds",
                            &mut self.timer_seconds,
                            &TextFieldOptions::default().placeholder("Sec"),
                        );
                        any_input_focused |= ui.is_focused(r.id);
                    },
                );
                x += num_w + 8.0;
                ui.with_rect(
                    RectF::new(x, frow.y, lbl_w, frow.h),
                    StackLayout::row(0.0),
                    |ui| {
                        let r = ui.text_field_with(
                            "Timer Label",
                            &mut self.timer_label,
                            &TextFieldOptions::default().placeholder("Label (e.g. Tea, Build)"),
                        );
                        any_input_focused |= ui.is_focused(r.id);
                    },
                );
                x += lbl_w + 8.0;
                if Self::draw_pill_button(
                    ui,
                    ("start_timer", 0),
                    RectF::new(x, frow.y, add_w, frow.h),
                    "Start Timer",
                    true,
                    false,
                ) {
                    self.add_custom_timer();
                }

                if let Some(err) = &self.timer_error {
                    let er = ui.allocate_sized(
                        Length::Fill(1.0),
                        Length::Fixed(18.0),
                        Size::new(0.0, 18.0),
                    );
                    Self::draw_aligned_text(
                        ui,
                        er,
                        err,
                        ui.fonts().caption,
                        colors.danger_text,
                        Align::Left,
                    );
                }
            });

            // Timers list
            let list_rect = ui.available_rect();
            {
                let mut p = ui.painter();
                p.fill_round_rect(list_rect, metrics.radius_window, colors.surface);
                p.stroke_round_rect(list_rect, metrics.radius_window, 1.0, colors.line);
            }
            let l_inner = inset_xy(list_rect, metrics.space_3, metrics.space_3);
            if self.timers.is_empty() {
                Self::draw_aligned_text(
                    ui,
                    RectF::new(l_inner.x, l_inner.y + 32.0, l_inner.w, 24.0),
                    "No timers yet. Choose a preset or enter a custom duration above.",
                    ui.fonts().body,
                    colors.text3,
                    Align::Center,
                );
            } else {
                let mut action: Option<(usize, u8)> = None; // 0=toggle, 1=reset, 2=dismiss, 3=remove
                let timers_snap = self.timers.clone();
                let row_h = 84.0_f32;
                ui.with_rect(l_inner, StackLayout::column(0.0), |ui| {
                    ui.scroll_area(
                        ui.make_id("timer_scroll"),
                        Size::new(l_inner.w, l_inner.h.max(80.0)),
                        |ui| {
                            for (idx, t) in timers_snap.iter().enumerate() {
                                let rr = ui.allocate_sized(
                                    Length::Fill(1.0),
                                    Length::Fixed(row_h),
                                    Size::new(0.0, row_h),
                                );
                                let border = if t.finished {
                                    colors.accent
                                } else {
                                    colors.line
                                };
                                let fill = if t.finished {
                                    colors.accent_soft
                                } else {
                                    colors.surface2
                                };
                                {
                                    let mut p = ui.painter();
                                    p.fill_round_rect(rr, metrics.radius_control, fill);
                                    p.stroke_round_rect(rr, metrics.radius_control, 1.0, border);
                                }

                                let status = if t.finished {
                                    "Finished"
                                } else if t.running {
                                    "Running"
                                } else {
                                    "Paused"
                                };
                                Self::draw_aligned_text(
                                    ui,
                                    RectF::new(rr.x + 12.0, rr.y + 8.0, rr.w - 310.0, 22.0),
                                    &format!("{}  ({})", t.label, status),
                                    ui.fonts().strong,
                                    colors.text,
                                    Align::Left,
                                );

                                let rem = format_duration_hms(t.remaining_display_secs());
                                Self::draw_aligned_text(
                                    ui,
                                    RectF::new(rr.right() - 310.0, rr.y + 6.0, 110.0, 30.0),
                                    &rem,
                                    TextStyle {
                                        family: Family::Sans,
                                        weight: Weight::BOLD,
                                        size: 22.0,
                                        ..ui.fonts().section_title
                                    },
                                    if t.finished {
                                        colors.accent_text
                                    } else {
                                        colors.text
                                    },
                                    Align::Right,
                                );

                                let bx = rr.right() - 188.0;
                                let by = rr.y + 10.0;
                                if t.finished {
                                    if Self::draw_pill_button(
                                        ui,
                                        ("t_dismiss", t.id),
                                        RectF::new(bx, by, 84.0, 28.0),
                                        "Dismiss",
                                        true,
                                        false,
                                    ) {
                                        action = Some((idx, 2));
                                    }
                                } else if Self::draw_pill_button(
                                    ui,
                                    ("t_toggle", t.id),
                                    RectF::new(bx, by, 84.0, 28.0),
                                    if t.running { "Pause" } else { "Resume" },
                                    !t.running,
                                    false,
                                ) {
                                    action = Some((idx, 0));
                                }
                                if Self::draw_pill_button(
                                    ui,
                                    ("t_reset", t.id),
                                    RectF::new(bx + 90.0, by, 56.0, 28.0),
                                    "Reset",
                                    false,
                                    false,
                                ) {
                                    action = Some((idx, 1));
                                }
                                if Self::draw_pill_button(
                                    ui,
                                    ("t_rm", t.id),
                                    RectF::new(bx + 152.0, by, 26.0, 28.0),
                                    "x",
                                    false,
                                    true,
                                ) {
                                    action = Some((idx, 3));
                                }

                                // Progress bar
                                let bar_r =
                                    RectF::new(rr.x + 12.0, rr.bottom() - 24.0, rr.w - 24.0, 14.0);
                                let frac = t.progress_fraction();
                                {
                                    let mut p = ui.painter();
                                    p.fill_round_rect(bar_r, 4.0, colors.surface3);
                                    let fill_w = (bar_r.w * frac).max(0.0);
                                    if fill_w > 1.0 {
                                        p.fill_round_rect(
                                            RectF::new(bar_r.x, bar_r.y, fill_w, bar_r.h),
                                            4.0,
                                            colors.accent,
                                        );
                                    }
                                }
                            }
                        },
                    );
                });
                if let Some((idx, op)) = action
                    && idx < self.timers.len()
                {
                    match op {
                        0 => self.timers[idx].toggle(),
                        1 => self.timers[idx].reset(),
                        2 => self.timers[idx].dismiss(),
                        3 => {
                            self.timers.remove(idx);
                        }
                        _ => {}
                    }
                }
            }
        });

        any_input_focused
    }

    fn draw_alarms_tab(&mut self, ui: &mut Ui<'_>, body: RectF, unix_secs: i64) -> bool {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        let padded = inset_xy(body, metrics.space_4, metrics.space_3);
        let mut any_input_focused = false;

        ui.with_rect(padded, StackLayout::column(12.0), |ui| {
            // Add Alarm Card
            let form_h = if self.alarm_error.is_some() {
                164.0_f32
            } else {
                140.0_f32
            };
            let card = ui.allocate_sized(
                Length::Fill(1.0),
                Length::Fixed(form_h),
                Size::new(0.0, form_h),
            );
            {
                let mut p = ui.painter();
                p.fill_round_rect(card, metrics.radius_window, colors.surface);
                p.stroke_round_rect(card, metrics.radius_window, 1.0, colors.line);
            }
            let inner = inset_xy(card, metrics.space_3, metrics.space_3);
            ui.with_rect(inner, StackLayout::column(6.0), |ui| {
                // Column labels (`text_field_with` clamps width >= 120px)
                let hrow =
                    ui.allocate_sized(Length::Fill(1.0), Length::Fixed(16.0), Size::new(0.0, 16.0));
                let num_w = 124.0_f32;
                let add_w = 112.0_f32;
                let lbl_w = (hrow.w - num_w * 2.0 - add_w - 24.0).max(124.0);
                let mut hx = hrow.x;
                for (col_lbl, col_w) in [
                    ("Hour (0-23)", num_w),
                    ("Minute (0-59)", num_w),
                    ("Label", lbl_w),
                ] {
                    Self::draw_aligned_text(
                        ui,
                        RectF::new(hx + 2.0, hrow.y, col_w - 4.0, hrow.h),
                        col_lbl,
                        ui.fonts().caption,
                        colors.text3,
                        Align::Left,
                    );
                    hx += col_w + 8.0;
                }

                // Row 1: Hour, Minute, Label, Add button
                let frow =
                    ui.allocate_sized(Length::Fill(1.0), Length::Fixed(34.0), Size::new(0.0, 34.0));
                let mut x = frow.x;

                ui.with_rect(
                    RectF::new(x, frow.y, num_w, frow.h),
                    StackLayout::row(0.0),
                    |ui| {
                        let r = ui.text_field_with(
                            "Alarm Hour",
                            &mut self.alarm_hour,
                            &TextFieldOptions::default().placeholder("HH"),
                        );
                        any_input_focused |= ui.is_focused(r.id);
                    },
                );
                x += num_w + 8.0;
                ui.with_rect(
                    RectF::new(x, frow.y, num_w, frow.h),
                    StackLayout::row(0.0),
                    |ui| {
                        let r = ui.text_field_with(
                            "Alarm Minute",
                            &mut self.alarm_minute,
                            &TextFieldOptions::default().placeholder("MM"),
                        );
                        any_input_focused |= ui.is_focused(r.id);
                    },
                );
                x += num_w + 8.0;
                ui.with_rect(
                    RectF::new(x, frow.y, lbl_w, frow.h),
                    StackLayout::row(0.0),
                    |ui| {
                        let r = ui.text_field_with(
                            "Alarm Label",
                            &mut self.alarm_label,
                            &TextFieldOptions::default().placeholder("Label"),
                        );
                        any_input_focused |= ui.is_focused(r.id);
                    },
                );
                x += lbl_w + 8.0;
                if Self::draw_pill_button(
                    ui,
                    ("add_alarm", 0),
                    RectF::new(x, frow.y, add_w, frow.h),
                    "Add Alarm",
                    true,
                    false,
                ) {
                    self.add_custom_alarm();
                }

                // Row 2: Weekday chips + quick repeat buttons
                let drow =
                    ui.allocate_sized(Length::Fill(1.0), Length::Fixed(28.0), Size::new(0.0, 28.0));
                let days = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
                let chip_w = 48.0_f32;
                let mut dx = drow.x;
                for (i, d) in days.iter().enumerate() {
                    let bit = 1u8 << i;
                    let on = (self.alarm_days_mask & bit) != 0;
                    if Self::draw_pill_button(
                        ui,
                        ("alarm_day", i as u32),
                        RectF::new(dx, drow.y, chip_w, drow.h),
                        d,
                        on,
                        false,
                    ) {
                        self.alarm_days_mask ^= bit;
                    }
                    dx += chip_w + 5.0;
                }
                dx += 10.0;
                if dx + 216.0 <= drow.right() {
                    if Self::draw_pill_button(
                        ui,
                        ("alarm_once", 10),
                        RectF::new(dx, drow.y, 58.0, drow.h),
                        "Once",
                        self.alarm_days_mask == 0,
                        false,
                    ) {
                        self.alarm_days_mask = 0;
                    }
                    dx += 64.0;
                    if Self::draw_pill_button(
                        ui,
                        ("alarm_wkd", 11),
                        RectF::new(dx, drow.y, 78.0, drow.h),
                        "Weekdays",
                        self.alarm_days_mask == 0x1F,
                        false,
                    ) {
                        self.alarm_days_mask = 0x1F;
                    }
                    dx += 84.0;
                    if Self::draw_pill_button(
                        ui,
                        ("alarm_all", 12),
                        RectF::new(dx, drow.y, 68.0, drow.h),
                        "Daily",
                        self.alarm_days_mask == 0x7F,
                        false,
                    ) {
                        self.alarm_days_mask = 0x7F;
                    }
                }

                if let Some(err) = &self.alarm_error {
                    let er = ui.allocate_sized(
                        Length::Fill(1.0),
                        Length::Fixed(18.0),
                        Size::new(0.0, 18.0),
                    );
                    Self::draw_aligned_text(
                        ui,
                        er,
                        err,
                        ui.fonts().caption,
                        colors.danger_text,
                        Align::Left,
                    );
                }
            });

            // Alarms list card
            let list_rect = ui.available_rect();
            {
                let mut p = ui.painter();
                p.fill_round_rect(list_rect, metrics.radius_window, colors.surface);
                p.stroke_round_rect(list_rect, metrics.radius_window, 1.0, colors.line);
            }
            let l_inner = inset_xy(list_rect, metrics.space_3, metrics.space_3);
            if self.config.alarms.is_empty() {
                Self::draw_aligned_text(
                    ui,
                    RectF::new(l_inner.x, l_inner.y + 32.0, l_inner.w, 24.0),
                    "No alarms scheduled. Set an hour, minute, and repeat schedule above.",
                    ui.fonts().body,
                    colors.text3,
                    Align::Center,
                );
            } else {
                let mut action: Option<(usize, u8)> = None; // 0=toggle, 1=dismiss, 2=snooze, 3=remove
                let alarms_snap = self.config.alarms.clone();
                let row_h = 68.0_f32;
                ui.with_rect(l_inner, StackLayout::column(0.0), |ui| {
                    ui.scroll_area(
                        ui.make_id("alarm_scroll"),
                        Size::new(l_inner.w, l_inner.h.max(80.0)),
                        |ui| {
                            for (idx, a) in alarms_snap.iter().enumerate() {
                                let rr = ui.allocate_sized(
                                    Length::Fill(1.0),
                                    Length::Fixed(row_h),
                                    Size::new(0.0, row_h),
                                );
                                let fill = if a.ringing {
                                    colors.accent_soft
                                } else {
                                    colors.surface2
                                };
                                let border = if a.ringing {
                                    colors.accent
                                } else {
                                    colors.line
                                };
                                {
                                    let mut p = ui.painter();
                                    p.fill_round_rect(rr, metrics.radius_control, fill);
                                    p.stroke_round_rect(rr, metrics.radius_control, 1.0, border);
                                }

                                let t_str = a.format_time(self.config.use_24h);
                                Self::draw_aligned_text(
                                    ui,
                                    RectF::new(rr.x + 14.0, rr.y + 10.0, 128.0, 32.0),
                                    &t_str,
                                    TextStyle {
                                        family: Family::Sans,
                                        weight: Weight::BOLD,
                                        size: 24.0,
                                        ..ui.fonts().section_title
                                    },
                                    if a.enabled { colors.text } else { colors.text3 },
                                    Align::Left,
                                );

                                let meta = if a.ringing {
                                    format!("{}  |  RINGING", a.label)
                                } else if a.snooze_until_unix.is_some() {
                                    format!("{}  |  Snoozed (5 min)", a.label)
                                } else {
                                    format!("{}  |  {}", a.label, a.repeat_summary())
                                };
                                Self::draw_aligned_text(
                                    ui,
                                    RectF::new(
                                        rr.x + 148.0,
                                        rr.y + 18.0,
                                        (rr.w - 376.0).max(80.0),
                                        28.0,
                                    ),
                                    &meta,
                                    ui.fonts().body,
                                    if a.ringing {
                                        colors.accent_text
                                    } else if a.enabled {
                                        colors.text2
                                    } else {
                                        colors.text3
                                    },
                                    Align::Left,
                                );

                                let by = rr.y + 19.0;
                                if a.ringing {
                                    if Self::draw_pill_button(
                                        ui,
                                        ("a_dismiss", a.id),
                                        RectF::new(rr.right() - 216.0, by, 80.0, 30.0),
                                        "Dismiss",
                                        true,
                                        false,
                                    ) {
                                        action = Some((idx, 1));
                                    }
                                    if Self::draw_pill_button(
                                        ui,
                                        ("a_snooze", a.id),
                                        RectF::new(rr.right() - 130.0, by, 88.0, 30.0),
                                        "Snooze 5m",
                                        false,
                                        false,
                                    ) {
                                        action = Some((idx, 2));
                                    }
                                } else if Self::draw_pill_button(
                                    ui,
                                    ("a_toggle", a.id),
                                    RectF::new(rr.right() - 116.0, by, 72.0, 30.0),
                                    if a.enabled { "On" } else { "Off" },
                                    a.enabled,
                                    false,
                                ) {
                                    action = Some((idx, 0));
                                }

                                if Self::draw_pill_button(
                                    ui,
                                    ("a_rm", a.id),
                                    RectF::new(rr.right() - 36.0, by, 26.0, 30.0),
                                    "x",
                                    false,
                                    true,
                                ) {
                                    action = Some((idx, 3));
                                }
                            }
                        },
                    );
                });

                if let Some((idx, op)) = action
                    && idx < self.config.alarms.len()
                {
                    match op {
                        0 => {
                            let cur = self.config.alarms[idx].enabled;
                            self.config.alarms[idx].enabled = !cur;
                            self.config.alarms[idx].snooze_until_unix = None;
                            self.config_dirty = true;
                        }
                        1 => {
                            self.config.alarms[idx].dismiss();
                            self.config_dirty = true;
                        }
                        2 => {
                            self.config.alarms[idx].snooze(unix_secs, 300);
                        }
                        3 => {
                            self.config.alarms.remove(idx);
                            self.config_dirty = true;
                        }
                        _ => {}
                    }
                }
            }
        });

        any_input_focused
    }

    fn draw_calendar_tab(&mut self, ui: &mut Ui<'_>, body: RectF, unix_secs: i64) {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        let today = self.local_tz.to_local(unix_secs).datetime.date;
        let padded = inset_xy(body, metrics.space_4, metrics.space_3);
        let wide = padded.w >= 760.0;

        let (cal_rect, info_rect) = if wide {
            let side_w = 270.0_f32;
            let gap = metrics.space_4;
            (
                RectF::new(
                    padded.x,
                    padded.y,
                    (padded.w - side_w - gap).max(360.0),
                    padded.h,
                ),
                RectF::new(padded.right() - side_w, padded.y, side_w, padded.h),
            )
        } else {
            let info_h = 132.0_f32;
            let gap = metrics.space_3;
            (
                RectF::new(
                    padded.x,
                    padded.y,
                    padded.w,
                    (padded.h - info_h - gap).max(220.0),
                ),
                RectF::new(padded.x, padded.bottom() - info_h, padded.w, info_h),
            )
        };

        // 1. Month Calendar Grid with ISO Week Numbers
        {
            let mut p = ui.painter();
            p.fill_round_rect(cal_rect, metrics.radius_window, colors.surface);
            p.stroke_round_rect(cal_rect, metrics.radius_window, 1.0, colors.line);
        }
        let c_inner = inset_xy(cal_rect, metrics.space_3, metrics.space_3);
        ui.with_rect(c_inner, StackLayout::column(8.0), |ui| {
            // Navigation bar
            let nav =
                ui.allocate_sized(Length::Fill(1.0), Length::Fixed(34.0), Size::new(0.0, 34.0));
            if Self::draw_pill_button(
                ui,
                ("cal_py", 0),
                RectF::new(nav.x, nav.y + 2.0, 36.0, 30.0),
                "<<",
                false,
                false,
            ) {
                self.step_calendar_month(-12);
            }
            if Self::draw_pill_button(
                ui,
                ("cal_pm", 1),
                RectF::new(nav.x + 42.0, nav.y + 2.0, 36.0, 30.0),
                "<",
                false,
                false,
            ) {
                self.step_calendar_month(-1);
            }
            if Self::draw_pill_button(
                ui,
                ("cal_today", 2),
                RectF::new(nav.x + 86.0, nav.y + 2.0, 66.0, 30.0),
                "Today",
                false,
                false,
            ) {
                self.cal_year = today.year();
                self.cal_month = today.month();
                self.cal_selected = today;
            }

            let wk_lbl = if self.config.week_starts_monday {
                "Mon-Sun"
            } else {
                "Sun-Sat"
            };
            if Self::draw_pill_button(
                ui,
                ("cal_wk_start", 3),
                RectF::new(nav.right() - 166.0, nav.y + 2.0, 78.0, 30.0),
                wk_lbl,
                false,
                false,
            ) {
                self.config.week_starts_monday = !self.config.week_starts_monday;
                self.config_dirty = true;
            }
            if Self::draw_pill_button(
                ui,
                ("cal_nm", 4),
                RectF::new(nav.right() - 80.0, nav.y + 2.0, 36.0, 30.0),
                ">",
                false,
                false,
            ) {
                self.step_calendar_month(1);
            }
            if Self::draw_pill_button(
                ui,
                ("cal_ny", 5),
                RectF::new(nav.right() - 38.0, nav.y + 2.0, 36.0, 30.0),
                ">>",
                false,
                false,
            ) {
                self.step_calendar_month(12);
            }

            let title = format!("{} {}", month_name(self.cal_month), self.cal_year);
            Self::draw_aligned_text(
                ui,
                RectF::new(nav.x + 156.0, nav.y, (nav.w - 326.0).max(80.0), nav.h),
                &title,
                ui.fonts().section_title,
                colors.text,
                Align::Center,
            );

            // Column headers: Wk + 7 weekdays
            let hdr =
                ui.allocate_sized(Length::Fill(1.0), Length::Fixed(24.0), Size::new(0.0, 24.0));
            let wk_col_w = 46.0_f32;
            let day_col_w = ((hdr.w - wk_col_w) / 7.0).max(32.0);
            Self::draw_aligned_text(
                ui,
                RectF::new(hdr.x, hdr.y, wk_col_w - 4.0, hdr.h),
                "Wk",
                ui.fonts().caption,
                colors.text3,
                Align::Center,
            );
            let wd_order: [Weekday; 7] = if self.config.week_starts_monday {
                [
                    Weekday::Monday,
                    Weekday::Tuesday,
                    Weekday::Wednesday,
                    Weekday::Thursday,
                    Weekday::Friday,
                    Weekday::Saturday,
                    Weekday::Sunday,
                ]
            } else {
                [
                    Weekday::Sunday,
                    Weekday::Monday,
                    Weekday::Tuesday,
                    Weekday::Wednesday,
                    Weekday::Thursday,
                    Weekday::Friday,
                    Weekday::Saturday,
                ]
            };
            for (c, wd) in wd_order.iter().enumerate() {
                let cr = RectF::new(
                    hdr.x + wk_col_w + c as f32 * day_col_w,
                    hdr.y,
                    day_col_w,
                    hdr.h,
                );
                Self::draw_aligned_text(
                    ui,
                    cr,
                    wd.short_name(),
                    ui.fonts().strong,
                    colors.text2,
                    Align::Center,
                );
            }

            // 6 rows x (Wk + 7 days)
            let grid_rect = ui.available_rect();
            let rows = build_calendar_rows(
                self.cal_year,
                self.cal_month,
                self.config.week_starts_monday,
            );
            let row_h = ((grid_rect.h - 20.0) / 6.0).max(32.0);
            for (r_idx, row) in rows.iter().enumerate() {
                let ry = grid_rect.y + r_idx as f32 * (row_h + 3.0);
                // ISO week number column
                let wk_r = RectF::new(grid_rect.x, ry, wk_col_w - 6.0, row_h);
                {
                    let mut p = ui.painter();
                    p.fill_round_rect(wk_r, 4.0, colors.surface2);
                }
                Self::draw_aligned_text(
                    ui,
                    wk_r,
                    &format!("W{:02}", row.iso_week),
                    ui.fonts().mono,
                    colors.text3,
                    Align::Center,
                );

                for (c_idx, cell) in row.days.iter().enumerate() {
                    let cx = grid_rect.x + wk_col_w + c_idx as f32 * day_col_w + 2.0;
                    let cr = RectF::new(cx, ry, (day_col_w - 4.0).max(24.0), row_h);
                    let id = ui.make_id(("cal_day", r_idx as u32 * 7 + c_idx as u32));
                    let resp = ui.interact(id, cr, true);
                    let lbl = format!(
                        "{:04}-{:02}-{:02}",
                        cell.date.year(),
                        cell.date.month(),
                        cell.date.day()
                    );
                    ui.record_widget(id, "button", lbl, cr);
                    if resp.clicked {
                        self.cal_selected = cell.date;
                        if !cell.in_month {
                            self.cal_year = cell.date.year();
                            self.cal_month = cell.date.month();
                        }
                        ui.request_repaint();
                    }

                    let is_today = cell.date == today;
                    let is_selected = cell.date == self.cal_selected;
                    let has_alarm = self
                        .config
                        .alarms
                        .iter()
                        .any(|a| a.enabled && a.matches_weekday(cell.date.weekday()));

                    let (bg, fg, border) = if is_today {
                        (colors.accent, colors.on_accent, colors.accent)
                    } else if is_selected {
                        (colors.accent_soft, colors.accent_text, colors.accent)
                    } else if resp.hovered {
                        (colors.surface3, colors.text, colors.line_strong)
                    } else if cell.in_month {
                        (colors.surface2, colors.text, colors.line)
                    } else {
                        (Color::TRANSPARENT, colors.text3, Color::TRANSPARENT)
                    };

                    {
                        let mut p = ui.painter();
                        if bg.a > 0 {
                            p.fill_round_rect(cr, metrics.radius_small, bg);
                        }
                        if border.a > 0 {
                            p.stroke_round_rect(cr, metrics.radius_small, 1.0, border);
                        }
                        if has_alarm && cell.in_month {
                            let dot =
                                RectF::new(cr.x + cr.w * 0.5 - 2.5, cr.bottom() - 7.0, 5.0, 5.0);
                            p.fill_round_rect(
                                dot,
                                2.5,
                                if is_today {
                                    colors.on_accent
                                } else {
                                    colors.accent
                                },
                            );
                        }
                    }

                    Self::draw_aligned_text(
                        ui,
                        cr,
                        &format!("{}", cell.date.day()),
                        if is_today || is_selected {
                            ui.fonts().strong
                        } else {
                            ui.fonts().body
                        },
                        fg,
                        Align::Center,
                    );
                }
            }
        });

        // 2. Selected Date Inspector Card
        {
            let mut p = ui.painter();
            p.fill_round_rect(info_rect, metrics.radius_window, colors.surface);
            p.stroke_round_rect(info_rect, metrics.radius_window, 1.0, colors.line);
        }
        let i_inner = inset_xy(info_rect, metrics.space_3, metrics.space_3);
        let sel = self.cal_selected;
        let sel_iso = sel.iso_week();
        let doy = sel.day_of_year();
        let diy = days_in_year(sel.year());
        let diff_days = today.days_until(sel);
        let rel_txt = match diff_days {
            0 => String::from("Today"),
            1 => String::from("Tomorrow"),
            -1 => String::from("Yesterday"),
            d if d > 1 => format!("In {d} days"),
            d => format!("{} days ago", -d),
        };
        let matching_alarms: Vec<String> = self
            .config
            .alarms
            .iter()
            .filter(|a| a.enabled && a.matches_weekday(sel.weekday()))
            .map(|a| format!("{}  {}", a.format_time(self.config.use_24h), a.label))
            .collect();

        ui.with_rect(i_inner, StackLayout::column(6.0), |ui| {
            let r1 =
                ui.allocate_sized(Length::Fill(1.0), Length::Fixed(24.0), Size::new(0.0, 24.0));
            Self::draw_aligned_text(
                ui,
                r1,
                sel.weekday().name(),
                ui.fonts().section_title,
                colors.accent_text,
                Align::Left,
            );
            let r2 =
                ui.allocate_sized(Length::Fill(1.0), Length::Fixed(24.0), Size::new(0.0, 24.0));
            Self::draw_aligned_text(
                ui,
                r2,
                &format!("{} {} {}", sel.day(), month_name(sel.month()), sel.year()),
                ui.fonts().strong,
                colors.text,
                Align::Left,
            );
            let r3 =
                ui.allocate_sized(Length::Fill(1.0), Length::Fixed(20.0), Size::new(0.0, 20.0));
            Self::draw_aligned_text(
                ui,
                r3,
                &format!(
                    "{rel_txt}  |  ISO Week {:02} ({})",
                    sel_iso.week, sel_iso.year
                ),
                ui.fonts().caption,
                colors.text2,
                Align::Left,
            );
            let r4 =
                ui.allocate_sized(Length::Fill(1.0), Length::Fixed(20.0), Size::new(0.0, 20.0));
            Self::draw_aligned_text(
                ui,
                r4,
                &format!("Day {doy} of {diy}"),
                ui.fonts().caption,
                colors.text3,
                Align::Left,
            );

            if wide {
                let r5 =
                    ui.allocate_sized(Length::Fill(1.0), Length::Fixed(22.0), Size::new(0.0, 22.0));
                Self::draw_aligned_text(
                    ui,
                    r5,
                    "Scheduled Alarms",
                    ui.fonts().strong,
                    colors.text2,
                    Align::Left,
                );
                if matching_alarms.is_empty() {
                    let r6 = ui.allocate_sized(
                        Length::Fill(1.0),
                        Length::Fixed(20.0),
                        Size::new(0.0, 20.0),
                    );
                    Self::draw_aligned_text(
                        ui,
                        r6,
                        "No alarms on this weekday.",
                        ui.fonts().caption,
                        colors.text3,
                        Align::Left,
                    );
                } else {
                    for line in matching_alarms.iter().take(6) {
                        let ra = ui.allocate_sized(
                            Length::Fill(1.0),
                            Length::Fixed(22.0),
                            Size::new(0.0, 22.0),
                        );
                        Self::draw_aligned_text(
                            ui,
                            ra,
                            line,
                            ui.fonts().mono,
                            colors.text,
                            Align::Left,
                        );
                    }
                }
            }
        });
    }

    fn draw_status_bar(&self, ui: &mut Ui<'_>) {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        let rect = ui.allocate_sized(Length::Fill(1.0), Length::Fixed(26.0), Size::new(0.0, 26.0));
        {
            let mut p = ui.painter();
            p.fill_rect(rect, colors.surface2);
            p.hline(rect.x, rect.y, rect.w, colors.line);
        }
        let left = match self.config.tab {
            ClockTab::Clock => "Clock  |  Ctrl+1..5 switch tabs",
            ClockTab::Stopwatch => "Stopwatch  |  Space start/pause, L lap, R reset",
            ClockTab::Timers => "Timers  |  Desktop notification on completion",
            ClockTab::Alarms => "Alarms  |  Local timezone alerts with 5-minute snooze",
            ClockTab::Calendar => "Calendar  |  ISO-8601 week numbers, Left/Right months, T today",
        };
        Self::draw_aligned_text(
            ui,
            RectF::new(rect.x + metrics.space_3, rect.y, rect.w * 0.62, rect.h),
            left,
            ui.fonts().caption,
            colors.text3,
            Align::Left,
        );
        if let Some((msg, is_err)) = &self.status_banner {
            Self::draw_aligned_text(
                ui,
                RectF::new(
                    rect.x + rect.w * 0.62,
                    rect.y,
                    rect.w * 0.38 - metrics.space_3,
                    rect.h,
                ),
                msg,
                ui.fonts().caption,
                if *is_err {
                    colors.danger_text
                } else {
                    colors.accent_text
                },
                Align::Right,
            );
        }
    }
}

impl App for ClockApp {
    fn update(&mut self, ui: &mut Ui<'_>) {
        let win_sz = ui.window_size();
        let w_u32 = (win_sz.w as u32).clamp(560, 3840);
        let h_u32 = (win_sz.h as u32).clamp(440, 2160);
        if (w_u32, h_u32) != self.last_window_size {
            self.last_window_size = (w_u32, h_u32);
            self.config.window_width = w_u32;
            self.config.window_height = h_u32;
            self.config_dirty = true;
        }

        // Advance stopwatch, timers, and alarm trigger checks
        let (unix_secs, delta_ms) = self.current_unix_and_delta_ms();
        self.stopwatch.advance_ms(delta_ms);

        let mut finished_timers: Vec<String> = Vec::new();
        for t in &mut self.timers {
            if t.advance_ms(delta_ms) {
                finished_timers.push(t.label.clone());
            }
        }
        for lbl in finished_timers {
            self.emit_notification(ui, "Timer finished", &lbl);
        }

        let local_zoned = self.local_tz.to_local(unix_secs);
        let mut fired_alarms: Vec<(String, String)> = Vec::new();
        for a in &mut self.config.alarms {
            if a.check_trigger(
                unix_secs,
                local_zoned.datetime.time.hour(),
                local_zoned.datetime.time.minute(),
                local_zoned.datetime.date.weekday(),
            ) {
                fired_alarms.push((a.format_time(self.config.use_24h), a.label.clone()));
            }
        }
        for (time_str, lbl) in fired_alarms {
            self.emit_notification(ui, "Alarm", &format!("{time_str} - {lbl}"));
        }

        // Global tab shortcuts
        if ui.input().shortcut_pressed("Ctrl+1") || ui.input().shortcut_pressed("Alt+1") {
            self.set_tab(ClockTab::Clock);
        } else if ui.input().shortcut_pressed("Ctrl+2") || ui.input().shortcut_pressed("Alt+2") {
            self.set_tab(ClockTab::Stopwatch);
        } else if ui.input().shortcut_pressed("Ctrl+3") || ui.input().shortcut_pressed("Alt+3") {
            self.set_tab(ClockTab::Timers);
        } else if ui.input().shortcut_pressed("Ctrl+4") || ui.input().shortcut_pressed("Alt+4") {
            self.set_tab(ClockTab::Alarms);
        } else if ui.input().shortcut_pressed("Ctrl+5") || ui.input().shortcut_pressed("Alt+5") {
            self.set_tab(ClockTab::Calendar);
        }

        let full = ui.available_rect();
        let mut text_focused = false;
        ui.with_rect(full, StackLayout::column(0.0), |ui| {
            self.draw_toolbar(ui);
            let body_h = (full.h - 48.0 - 26.0).max(160.0);
            let body = ui.allocate_sized(
                Length::Fill(1.0),
                Length::Fixed(body_h),
                Size::new(0.0, body_h),
            );
            {
                let bg = ui.colors().surface;
                ui.painter().fill_rect(body, bg);
            }
            match self.config.tab {
                ClockTab::Clock => text_focused = self.draw_clock_tab(ui, body, unix_secs),
                ClockTab::Stopwatch => self.draw_stopwatch_tab(ui, body),
                ClockTab::Timers => text_focused = self.draw_timers_tab(ui, body),
                ClockTab::Alarms => text_focused = self.draw_alarms_tab(ui, body, unix_secs),
                ClockTab::Calendar => self.draw_calendar_tab(ui, body, unix_secs),
            }
            self.draw_status_bar(ui);
        });

        // Enter submits Timer or Alarm forms even while an input field holds focus
        if ui.key_pressed(KEY_ENTER) || ui.key_pressed(KEY_KPENTER) {
            match self.config.tab {
                ClockTab::Timers => {
                    self.add_custom_timer();
                    ui.request_repaint();
                }
                ClockTab::Alarms => {
                    self.add_custom_alarm();
                    ui.request_repaint();
                }
                _ => {}
            }
        }

        // Keyboard shortcuts when no text input holds focus
        if !text_focused {
            let text_in = ui.input().text.clone();
            match self.config.tab {
                ClockTab::Stopwatch => {
                    if ui.key_pressed(KEY_SPACE) {
                        self.stopwatch.toggle();
                        ui.request_repaint();
                    }
                    for ch in text_in.chars() {
                        match ch {
                            'l' | 'L' => {
                                self.stopwatch.record_lap();
                                ui.request_repaint();
                            }
                            'r' | 'R' => {
                                self.stopwatch.reset();
                                ui.request_repaint();
                            }
                            _ => {}
                        }
                    }
                }
                ClockTab::Calendar => {
                    if ui.key_pressed(KEY_LEFT) {
                        self.step_calendar_month(-1);
                        ui.request_repaint();
                    } else if ui.key_pressed(KEY_RIGHT) {
                        self.step_calendar_month(1);
                        ui.request_repaint();
                    }
                    for ch in text_in.chars() {
                        if ch == 't' || ch == 'T' {
                            let today = local_zoned.datetime.date;
                            self.cal_year = today.year();
                            self.cal_month = today.month();
                            self.cal_selected = today;
                            ui.request_repaint();
                        }
                    }
                }
                ClockTab::Timers | ClockTab::Alarms => {}
                ClockTab::Clock => {
                    if ui.key_pressed(KEY_ESC) {
                        self.zone_search.clear();
                        self.world_error = None;
                        ui.request_repaint();
                    }
                }
            }
        }

        // Low-overhead adaptive repaint cadence
        let any_timer_running = self.timers.iter().any(|t| t.running);
        let focused = ui.input().window_focused;
        let delay = if self.stopwatch.running && self.config.tab == ClockTab::Stopwatch && focused {
            Duration::from_millis(50)
        } else if any_timer_running {
            Duration::from_millis(250)
        } else if focused {
            Duration::from_millis(500)
        } else {
            Duration::from_secs(5)
        };
        ui.request_repaint_after(delay);

        self.save_config_if_dirty();
    }
}

fn inset_xy(r: RectF, dx: f32, dy: f32) -> RectF {
    RectF::new(
        r.x + dx,
        r.y + dy,
        (r.w - dx * 2.0).max(0.0),
        (r.h - dy * 2.0).max(0.0),
    )
}

fn parse_nonneg_u64(s: &str) -> Result<u64, ()> {
    let t = s.trim();
    if t.is_empty() {
        return Ok(0);
    }
    t.parse::<u64>().map_err(|_| ())
}
