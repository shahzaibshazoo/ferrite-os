//! Desktop panel (bar), window switcher, system status tray, calendar, quick settings and power dialog.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use fe_display::{Request, WindowHandle, WindowId, WindowInfo};
use fe_font::{Align, Ellipsis, Wrap};
use fe_gfx::{Color, Point, RectF, Surface};
use fe_image::Image;
use fe_theme::{Accent, LogoColors, LogoStyle, Theme, ThemeId, draw_logo};
use fe_ui::{ButtonStyle, LabelStyle, MenuItem, Size, StackLayout, Ui};
use fe_util::datetime::{Date, DateTime, Weekday, days_in_month, month_name};
use fe_util::tz::TimeZone;

use crate::apps::AppRegistry;
use crate::config::{AppearanceConfig, BarEdge};
use crate::ipc::{PowerAction, SystemSnapshot};

/// Default logical height of the panel bar (44 px per DESIGN.md).
pub const BAR_HEIGHT: f32 = 44.0;

/// Actions emitted by user interactions with the bar, quick settings, calendar or power dialog.
#[derive(Clone, Debug, PartialEq)]
pub enum BarAction {
    /// Toggle the application launcher overlay.
    ToggleLauncher,
    /// Activate (focus and restore) a running window.
    ActivateWindow(WindowHandle),
    /// Minimise an already-focused running window.
    MinimiseWindow(WindowHandle),
    /// Request closing a running window.
    CloseWindow(WindowHandle),
    /// Launch a pinned or new window application command.
    LaunchApp(String),
    /// Pin an application id to the panel.
    PinApp(String),
    /// Unpin an application id from the panel.
    UnpinApp(String),
    /// Toggle the notification center drawer.
    ToggleNotifications,
    /// Switch active theme.
    SetTheme(ThemeId),
    /// Switch active accent color.
    SetAccent(Accent),
    /// Toggle Do Not Disturb mode.
    SetDoNotDisturb(bool),
    /// Toggle Night Light mode.
    SetNightLight(bool),
    /// Execute a confirmed power or session action.
    Power(PowerAction),
}

/// Active popover menu anchored to the bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BarPopover {
    /// No bar popover open.
    None,
    /// Quick settings and user/power menu.
    QuickSettings,
    /// Month calendar under/above the clock.
    Calendar,
}

#[derive(Clone, Debug)]
struct BarEntry {
    key: String,
    app_id: Option<String>,
    title: String,
    icon: String,
    exec: Option<String>,
    window: Option<WindowHandle>,
    focused: bool,
    minimized: bool,
    pinned: bool,
}

#[derive(Clone, Debug)]
struct ContextTarget {
    app_id: Option<String>,
    exec: Option<String>,
    window: Option<WindowHandle>,
    pinned: bool,
    anchor: RectF,
}

/// Desktop panel managing the launcher button, window switcher, tray indicators, popovers and power dialog.
pub struct TopBar {
    edge: BarEdge,
    windows: Vec<WindowInfo>,
    pinned_apps: Vec<String>,
    popover: BarPopover,
    power_dialog_open: bool,
    calendar_year: i32,
    calendar_month: u8,
    calendar_initialized: bool,
    context_target: Option<ContextTarget>,
    context_menu_open: bool,
    cached_logo: Option<(Color, Color, Image)>,
}

impl Default for TopBar {
    fn default() -> TopBar {
        TopBar::new(BarEdge::Bottom, Vec::new())
    }
}

impl TopBar {
    /// Creates a panel on `edge` with initial `pinned_apps`.
    pub fn new(edge: BarEdge, pinned_apps: Vec<String>) -> TopBar {
        TopBar {
            edge,
            windows: Vec::new(),
            pinned_apps,
            popover: BarPopover::None,
            power_dialog_open: false,
            calendar_year: 2026,
            calendar_month: 1,
            calendar_initialized: false,
            context_target: None,
            context_menu_open: false,
            cached_logo: None,
        }
    }

    /// Screen edge holding this bar.
    pub fn edge(&self) -> BarEdge {
        self.edge
    }

    /// Moves the bar to `edge`.
    pub fn set_edge(&mut self, edge: BarEdge) {
        self.edge = edge;
    }

    /// Builds the `fe-display` [`Request::SetReserved`] message for `window` at `scale`.
    pub fn reserved_request(&self, window: WindowId, scale: f32) -> Request {
        let s = if scale.is_finite() {
            scale.clamp(1.0, 2.0)
        } else {
            1.0
        };
        let px = (crate::config::round_f32(BAR_HEIGHT * s)).max(1) as u32;
        Request::SetReserved {
            window,
            edge: self.edge.screen_edge(),
            size: px,
        }
    }

    /// Computes the logical bar rectangle inside `screen_rect`.
    pub fn bar_rect(&self, screen_rect: RectF) -> RectF {
        let h = BAR_HEIGHT.min(screen_rect.h);
        let y = match self.edge {
            BarEdge::Top => screen_rect.y,
            BarEdge::Bottom => screen_rect.y + screen_rect.h - h,
        };
        RectF::new(screen_rect.x, y, screen_rect.w, h)
    }

    /// Computes the remaining logical desktop workspace rectangle excluding the bar.
    pub fn work_area(&self, screen_rect: RectF) -> RectF {
        let h = BAR_HEIGHT.min(screen_rect.h);
        match self.edge {
            BarEdge::Top => RectF::new(
                screen_rect.x,
                screen_rect.y + h,
                screen_rect.w,
                (screen_rect.h - h).max(0.0),
            ),
            BarEdge::Bottom => RectF::new(
                screen_rect.x,
                screen_rect.y,
                screen_rect.w,
                (screen_rect.h - h).max(0.0),
            ),
        }
    }

    /// Replaces the entire window list (on `Event::WindowList`).
    pub fn set_windows(&mut self, windows: Vec<WindowInfo>) {
        self.windows = windows;
    }

    /// Inserts or updates one window entry (on `Event::WindowChanged`).
    pub fn upsert_window(&mut self, info: WindowInfo) {
        if let Some(existing) = self.windows.iter_mut().find(|w| w.window == info.window) {
            *existing = info;
        } else {
            self.windows.push(info);
        }
    }

    /// Removes one window entry (on `Event::WindowRemoved`).
    pub fn remove_window(&mut self, handle: WindowHandle) {
        self.windows.retain(|w| w.window != handle);
    }

    /// Active window list reported by the compositor.
    pub fn windows(&self) -> &[WindowInfo] {
        &self.windows
    }

    /// Replaces the pinned application list.
    pub fn set_pinned_apps(&mut self, pinned: Vec<String>) {
        self.pinned_apps = pinned;
    }

    /// Pinned application ids.
    pub fn pinned_apps(&self) -> &[String] {
        &self.pinned_apps
    }

    /// Pins `app_id` if not already pinned.
    pub fn pin_app(&mut self, app_id: &str) -> bool {
        let clean = app_id.trim().to_ascii_lowercase();
        if clean.is_empty() || self.pinned_apps.contains(&clean) || self.pinned_apps.len() >= 16 {
            return false;
        }
        self.pinned_apps.push(clean);
        true
    }

    /// Unpins `app_id` if pinned.
    pub fn unpin_app(&mut self, app_id: &str) -> bool {
        let clean = app_id.trim().to_ascii_lowercase();
        let before = self.pinned_apps.len();
        self.pinned_apps.retain(|p| p != &clean);
        self.pinned_apps.len() != before
    }

    /// Currently open bar popover.
    pub fn active_popover(&self) -> BarPopover {
        self.popover
    }

    /// Opens or closes a bar popover.
    pub fn set_popover(&mut self, popover: BarPopover) {
        self.popover = popover;
    }

    /// Closes any open bar popovers, context menu and power dialog.
    pub fn close_all_popups(&mut self) {
        self.popover = BarPopover::None;
        self.power_dialog_open = false;
        self.context_menu_open = false;
        self.context_target = None;
    }

    /// True when the power confirmation dialog is open.
    pub fn is_power_dialog_open(&self) -> bool {
        self.power_dialog_open
    }

    /// True when any bar popover, context menu, or power dialog needs an overlay surface above windows.
    pub fn has_active_overlay(&self) -> bool {
        self.context_menu_open || self.popover != BarPopover::None || self.power_dialog_open
    }

    /// Opens or closes the power confirmation dialog.
    pub fn set_power_dialog_open(&mut self, open: bool) {
        self.power_dialog_open = open;
        if open {
            self.popover = BarPopover::None;
        }
    }

    fn ensure_logo(&mut self, theme: &Theme) -> Option<&Image> {
        let logo_colors = LogoColors::from_theme(theme);
        let matches = self
            .cached_logo
            .as_ref()
            .is_some_and(|(r, w, _)| *r == logo_colors.ring && *w == logo_colors.wire);
        if !matches {
            let side = 28i32;
            let mut surface = Surface::new(side, side);
            {
                let mut canvas = surface.canvas();
                draw_logo(
                    &mut canvas,
                    RectF::new(0.0, 0.0, side as f32, side as f32),
                    LogoStyle::Flat,
                    logo_colors,
                );
            }
            let mut pixels = Vec::with_capacity((side * side) as usize);
            for y in 0..side {
                pixels.extend_from_slice(&surface.row(y)[..side as usize]);
            }
            if let Ok(img) = Image::from_pixels(side as u32, side as u32, pixels) {
                self.cached_logo = Some((logo_colors.ring, logo_colors.wire, img));
            }
        }
        self.cached_logo.as_ref().map(|(_, _, img)| img)
    }

    fn build_entries(&self, registry: &AppRegistry) -> Vec<BarEntry> {
        let mut entries = Vec::new();
        let mut used_windows: Vec<WindowHandle> = Vec::new();

        for pinned_id in &self.pinned_apps {
            let app = registry.by_id(pinned_id);
            let matching_win = self.windows.iter().find(|w| {
                !used_windows.contains(&w.window)
                    && app.is_some_and(|a| a.matches_app_id(&w.app_id))
            });
            if let Some(win) = matching_win {
                used_windows.push(win.window);
                let icon = if !win.icon.is_empty() {
                    win.icon.clone()
                } else {
                    app.map_or_else(|| String::from("generic"), |a| a.icon.clone())
                };
                entries.push(BarEntry {
                    key: format!("win:{}", win.window),
                    app_id: Some(pinned_id.clone()),
                    title: if win.title.is_empty() {
                        app.map_or_else(|| pinned_id.clone(), |a| a.name.clone())
                    } else {
                        win.title.clone()
                    },
                    icon,
                    exec: app.map(|a| a.exec.clone()),
                    window: Some(win.window),
                    focused: win.focused,
                    minimized: win.state.minimized,
                    pinned: true,
                });
            } else if let Some(app) = app {
                entries.push(BarEntry {
                    key: format!("pin:{}", app.id),
                    app_id: Some(app.id.clone()),
                    title: app.name.clone(),
                    icon: app.icon.clone(),
                    exec: Some(app.exec.clone()),
                    window: None,
                    focused: false,
                    minimized: false,
                    pinned: true,
                });
            }
        }

        for win in &self.windows {
            if used_windows.contains(&win.window) {
                continue;
            }
            let app = registry.by_app_id(&win.app_id);
            let icon = if !win.icon.is_empty() {
                win.icon.clone()
            } else {
                app.map_or_else(|| String::from("generic"), |a| a.icon.clone())
            };
            let title = if win.title.is_empty() {
                app.map_or_else(|| win.app_id.clone(), |a| a.name.clone())
            } else {
                win.title.clone()
            };
            entries.push(BarEntry {
                key: format!("win:{}", win.window),
                app_id: app.map(|a| a.id.clone()),
                title,
                icon,
                exec: app.map(|a| a.exec.clone()),
                window: Some(win.window),
                focused: win.focused,
                minimized: win.state.minimized,
                pinned: false,
            });
        }

        entries
    }

    /// Renders the bar strip across `bar_rect`, plus any open popovers (Quick Settings, Calendar,
    /// context menu) and Power dialog inside `screen_rect`.
    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ui: &mut Ui<'_>,
        screen_rect: RectF,
        registry: &AppRegistry,
        snapshot: &SystemSnapshot,
        appearance: &AppearanceConfig,
        timezone: &TimeZone,
        unread_notifications: usize,
        launcher_open: bool,
        user_name: &str,
    ) -> Vec<BarAction> {
        let mut actions = self.show_strip(
            ui,
            screen_rect,
            registry,
            snapshot,
            appearance,
            timezone,
            unread_notifications,
            launcher_open,
        );
        actions.extend(self.show_overlays(
            ui,
            screen_rect,
            snapshot,
            appearance,
            timezone,
            user_name,
        ));
        actions
    }

    /// Renders only the 44 px panel strip inside `screen_rect` (either a dedicated 44 px
    /// `WindowKind::Bar` window or the full composite screen).
    #[allow(clippy::too_many_arguments)]
    pub fn show_strip(
        &mut self,
        ui: &mut Ui<'_>,
        screen_rect: RectF,
        registry: &AppRegistry,
        snapshot: &SystemSnapshot,
        appearance: &AppearanceConfig,
        timezone: &TimeZone,
        unread_notifications: usize,
        launcher_open: bool,
    ) -> Vec<BarAction> {
        let mut actions = Vec::new();
        let bar_rect = self.bar_rect(screen_rect);
        let metrics = *ui.metrics();
        let colors = *ui.colors();
        let fonts = *ui.fonts();
        let theme = *ui.theme();

        // Bar background and crisp 1 px separator line.
        {
            let mut p = ui.painter();
            p.fill_rect(bar_rect, colors.surface2);
            let line_y = match self.edge {
                BarEdge::Bottom => bar_rect.y,
                BarEdge::Top => bar_rect.y + bar_rect.h - 1.0,
            };
            p.hline(bar_rect.x, line_y, bar_rect.w, colors.line);
        }

        let pad_x = metrics.space_2;
        let btn_h = 32.0;
        let btn_y = bar_rect.y + (bar_rect.h - btn_h) * 0.5;

        // 1. Left: Launcher button with Ferrite logo.
        let launcher_w = 40.0;
        let launcher_rect = RectF::new(bar_rect.x + pad_x, btn_y, launcher_w, btn_h);
        let launcher_id = ui.make_id("bar_launcher_button");
        let launcher_resp = ui.interact(launcher_id, launcher_rect, true);
        ui.record_widget(launcher_id, "button", "Launcher", launcher_rect);
        let logo_img = self.ensure_logo(&theme).cloned();
        {
            let bg = if launcher_open {
                colors.accent_soft
            } else if launcher_resp.pressed {
                colors.pressed
            } else if launcher_resp.hovered {
                colors.hover
            } else {
                Color::TRANSPARENT
            };
            let mut p = ui.painter();
            if bg.a > 0 {
                p.fill_round_rect(launcher_rect, metrics.radius_control, bg);
            }
            if launcher_open {
                p.stroke_round_rect(
                    launcher_rect,
                    metrics.radius_control,
                    metrics.line,
                    colors.accent,
                );
            }
            let icon_rect = RectF::new(
                launcher_rect.x + (launcher_rect.w - 22.0) * 0.5,
                launcher_rect.y + (launcher_rect.h - 22.0) * 0.5,
                22.0,
                22.0,
            );
            if let Some(ref img) = logo_img {
                p.image(icon_rect, img);
            } else {
                p.icon("ferrite", icon_rect, colors.accent);
            }
        }
        if launcher_resp.clicked {
            self.popover = BarPopover::None;
            actions.push(BarAction::ToggleLauncher);
        }

        // 2. Right: Status tray (laid out right-to-left so center window list gets remaining space).
        let local = timezone.to_local(snapshot.unix_secs);
        let time_str = format_clock_time(local.datetime, appearance.clock_24h);
        let date_str = format!(
            "{} {} {}",
            local.datetime.date.weekday().short_name(),
            month_name(local.datetime.date.month())
                .get(..3)
                .unwrap_or("Jan"),
            local.datetime.date.day()
        );
        if !self.calendar_initialized && snapshot.unix_secs > 0 {
            self.calendar_year = local.datetime.date.year();
            self.calendar_month = local.datetime.date.month();
            self.calendar_initialized = true;
        }

        let mut right_x = bar_rect.x + bar_rect.w - pad_x;

        // 2a. User / Quick settings & Power menu button
        let power_w = 36.0;
        right_x -= power_w;
        let power_rect = RectF::new(right_x, btn_y, power_w, btn_h);
        let power_id = ui.make_id("bar_power_menu");
        let power_resp = ui.interact(power_id, power_rect, true);
        ui.record_widget(power_id, "button", "Power menu", power_rect);
        {
            let active = self.popover == BarPopover::QuickSettings;
            let bg = if active {
                colors.accent_soft
            } else if power_resp.hovered {
                colors.hover
            } else {
                Color::TRANSPARENT
            };
            let mut p = ui.painter();
            if bg.a > 0 {
                p.fill_round_rect(power_rect, metrics.radius_control, bg);
            }
            p.icon(
                "power",
                RectF::new(power_rect.x + 10.0, power_rect.y + 8.0, 16.0, 16.0),
                if active { colors.accent } else { colors.text },
            );
        }
        if power_resp.clicked {
            self.popover = if self.popover == BarPopover::QuickSettings {
                BarPopover::None
            } else {
                BarPopover::QuickSettings
            };
        }

        right_x -= metrics.space_1;

        // 2b. Clock & date button
        let clock_w = 108.0;
        right_x -= clock_w;
        let clock_rect = RectF::new(right_x, btn_y, clock_w, btn_h);
        let clock_id = ui.make_id("bar_clock_button");
        let clock_resp = ui.interact(clock_id, clock_rect, true);
        ui.record_widget(clock_id, "button", "Clock", clock_rect);
        {
            let active = self.popover == BarPopover::Calendar;
            let bg = if active {
                colors.accent_soft
            } else if clock_resp.hovered {
                colors.hover
            } else {
                Color::TRANSPARENT
            };
            let mut p = ui.painter();
            if bg.a > 0 {
                p.fill_round_rect(clock_rect, metrics.radius_control, bg);
            }
            p.text_layout(
                Point::new(clock_rect.x + 4.0, clock_rect.y + 2.0),
                &time_str,
                fonts.strong,
                &crate::config::layout_opts(
                    Some(clock_rect.w - 8.0),
                    Ellipsis::None,
                    Align::Center,
                    Wrap::None,
                ),
            );
            let mut d_style = fonts.caption;
            d_style.color = colors.text2.premultiplied();
            p.text_layout(
                Point::new(clock_rect.x + 4.0, clock_rect.y + 17.0),
                &date_str,
                d_style,
                &crate::config::layout_opts(
                    Some(clock_rect.w - 8.0),
                    Ellipsis::None,
                    Align::Center,
                    Wrap::None,
                ),
            );
        }
        if clock_resp.clicked {
            self.popover = if self.popover == BarPopover::Calendar {
                BarPopover::None
            } else {
                BarPopover::Calendar
            };
        }

        right_x -= metrics.space_1;

        // 2c. Notifications bell indicator
        let bell_w = if unread_notifications > 0 { 46.0 } else { 32.0 };
        right_x -= bell_w;
        let bell_rect = RectF::new(right_x, btn_y, bell_w, btn_h);
        let bell_id = ui.make_id("bar_notifications_button");
        let bell_resp = ui.interact(bell_id, bell_rect, true);
        ui.record_widget(bell_id, "button", "Notifications", bell_rect);
        {
            let mut p = ui.painter();
            if bell_resp.hovered {
                p.fill_round_rect(bell_rect, metrics.radius_control, colors.hover);
            }
            let icon_name = if appearance.do_not_disturb {
                "bell-off"
            } else {
                "bell"
            };
            p.icon(
                icon_name,
                RectF::new(bell_rect.x + 8.0, bell_rect.y + 8.0, 16.0, 16.0),
                if unread_notifications > 0 {
                    colors.copper
                } else {
                    colors.text2
                },
            );
            if unread_notifications > 0 {
                let badge_text = if unread_notifications > 9 {
                    String::from("9+")
                } else {
                    format!("{unread_notifications}")
                };
                let mut b_style = fonts.caption;
                b_style.color = colors.copper_text.premultiplied();
                p.text(
                    Point::new(bell_rect.x + 26.0, bell_rect.y + 9.0),
                    badge_text,
                    b_style,
                );
            }
        }
        if bell_resp.clicked {
            self.popover = BarPopover::None;
            actions.push(BarAction::ToggleNotifications);
        }

        right_x -= metrics.space_1;

        // 2d. CPU & Temperature indicator
        let show_metrics = screen_rect.w >= 640.0;
        if show_metrics {
            let temp_text = match snapshot.metrics.temp_celsius_rounded() {
                Some(c) => format!("{}% {}C", snapshot.metrics.cpu_percent, c),
                None => format!("{}%", snapshot.metrics.cpu_percent),
            };
            let cpu_w = 82.0;
            right_x -= cpu_w;
            let cpu_rect = RectF::new(right_x, btn_y, cpu_w, btn_h);
            let cpu_id = ui.make_id("bar_cpu_temp");
            let cpu_resp = ui.interact(cpu_id, cpu_rect, false);
            ui.record_widget(cpu_id, "status", format!("CPU {temp_text}"), cpu_rect);
            {
                let mut p = ui.painter();
                let (bg, fg) = if snapshot.metrics.is_hot() {
                    (colors.danger_soft, colors.danger_text)
                } else if snapshot.metrics.is_warm() {
                    (colors.warn_soft, colors.warn_text)
                } else if cpu_resp.hovered {
                    (colors.hover, colors.text)
                } else {
                    (Color::TRANSPARENT, colors.text2)
                };
                if bg.a > 0 {
                    p.fill_round_rect(cpu_rect, metrics.radius_control, bg);
                }
                let icon_name = if snapshot.metrics.is_warm() {
                    "temperature"
                } else {
                    "processor"
                };
                p.icon(
                    icon_name,
                    RectF::new(cpu_rect.x + 6.0, cpu_rect.y + 8.0, 16.0, 16.0),
                    fg,
                );
                let mut style = fonts.caption;
                style.color = fg.premultiplied();
                p.text_layout(
                    Point::new(cpu_rect.x + 25.0, cpu_rect.y + 9.0),
                    &temp_text,
                    style,
                    &crate::config::layout_opts(
                        Some(cpu_rect.w - 28.0),
                        Ellipsis::None,
                        Align::Left,
                        Wrap::None,
                    ),
                );
            }
            right_x -= metrics.space_1;
        }

        // 2e. Network indicator
        let net_w = 32.0;
        right_x -= net_w;
        let net_rect = RectF::new(right_x, btn_y, net_w, btn_h);
        let net_id = ui.make_id("bar_network");
        let net_resp = ui.interact(net_id, net_rect, true);
        ui.record_widget(
            net_id,
            "button",
            format!("Network {}", snapshot.network.summary()),
            net_rect,
        );
        {
            let mut p = ui.painter();
            if net_resp.hovered {
                p.fill_round_rect(net_rect, metrics.radius_control, colors.hover);
            }
            let (icon_name, color) = if snapshot.network.connected {
                ("ethernet", colors.ok)
            } else {
                ("ethernet-off", colors.text3)
            };
            p.icon(
                icon_name,
                RectF::new(net_rect.x + 8.0, net_rect.y + 8.0, 16.0, 16.0),
                color,
            );
        }
        if net_resp.clicked {
            self.popover = if self.popover == BarPopover::QuickSettings {
                BarPopover::None
            } else {
                BarPopover::QuickSettings
            };
        }

        // 3. Center: Pinned and running window switcher buttons.
        let list_start_x = launcher_rect.x + launcher_rect.w + metrics.space_2;
        let list_max_x = (right_x - metrics.space_2).max(list_start_x);
        let entries = self.build_entries(registry);
        let available_w = (list_max_x - list_start_x).max(0.0);
        if !entries.is_empty() && available_w >= 40.0 {
            let gap = metrics.space_1;
            let count = entries.len() as f32;
            let item_w = ((available_w - gap * (count - 1.0)) / count).clamp(44.0, 164.0);
            let show_title = item_w >= 84.0;
            let mut x = list_start_x;

            for entry in entries {
                if x + item_w > list_max_x + 1.0 {
                    break;
                }
                let item_rect = RectF::new(x, btn_y, item_w, btn_h);
                let id = ui.make_id(("bar_entry", &entry.key));
                let resp = ui.interact(id, item_rect, true);
                ui.record_widget(id, "button", entry.title.clone(), item_rect);

                let bg = if entry.focused {
                    colors.surface
                } else if resp.pressed {
                    colors.pressed
                } else if resp.hovered {
                    colors.hover
                } else if entry.window.is_some() {
                    colors.surface3
                } else {
                    Color::TRANSPARENT
                };

                {
                    let mut p = ui.painter();
                    if bg.a > 0 {
                        p.fill_round_rect(item_rect, metrics.radius_control, bg);
                    }
                    if entry.focused {
                        p.stroke_round_rect(
                            item_rect,
                            metrics.radius_control,
                            metrics.line,
                            colors.line_strong,
                        );
                    }
                    let icon_x = if show_title {
                        item_rect.x + 8.0
                    } else {
                        item_rect.x + (item_rect.w - 20.0) * 0.5
                    };
                    p.app_icon(
                        &entry.icon,
                        RectF::new(icon_x, item_rect.y + 6.0, 20.0, 20.0),
                    );
                    if show_title {
                        let mut style = if entry.focused {
                            fonts.strong
                        } else {
                            fonts.body
                        };
                        if entry.minimized {
                            style.color = colors.text3.premultiplied();
                        }
                        p.text_layout(
                            Point::new(item_rect.x + 34.0, item_rect.y + 8.0),
                            &entry.title,
                            style,
                            &crate::config::layout_opts(
                                Some((item_rect.w - 40.0).max(20.0)),
                                Ellipsis::End,
                                Align::Left,
                                Wrap::None,
                            ),
                        );
                    }
                    // Running indicator dot/pill at bottom edge of button.
                    if entry.window.is_some() {
                        let ind_w = if entry.focused { 18.0 } else { 6.0 };
                        let ind_color = if entry.focused {
                            colors.accent
                        } else if entry.minimized {
                            colors.text3
                        } else {
                            colors.text2
                        };
                        p.fill_round_rect(
                            RectF::new(
                                item_rect.x + (item_rect.w - ind_w) * 0.5,
                                item_rect.y + item_rect.h - 3.0,
                                ind_w,
                                2.0,
                            ),
                            1.0,
                            ind_color,
                        );
                    }
                }

                if resp.clicked {
                    self.popover = BarPopover::None;
                    if let Some(handle) = entry.window {
                        if entry.focused && !entry.minimized {
                            actions.push(BarAction::MinimiseWindow(handle));
                        } else {
                            actions.push(BarAction::ActivateWindow(handle));
                        }
                    } else if let Some(ref exec) = entry.exec {
                        actions.push(BarAction::LaunchApp(exec.clone()));
                    }
                } else if resp.secondary_clicked {
                    // Store anchor y relative to bar_rect.y so it maps cleanly into full-screen overlay coordinates.
                    let rel_anchor = RectF::new(
                        item_rect.x,
                        item_rect.y - bar_rect.y,
                        item_rect.w,
                        item_rect.h,
                    );
                    self.context_target = Some(ContextTarget {
                        app_id: entry.app_id.clone(),
                        exec: entry.exec.clone(),
                        window: entry.window,
                        pinned: entry.pinned,
                        anchor: rel_anchor,
                    });
                    self.context_menu_open = true;
                }

                x += item_w + gap;
            }
        }

        actions
    }

    /// Renders open bar popovers (context menu, Quick Settings, Calendar) and the Power dialog
    /// inside full `screen_rect` (used by the live `WindowKind::Overlay` window and `show()`).
    pub fn show_overlays(
        &mut self,
        ui: &mut Ui<'_>,
        screen_rect: RectF,
        snapshot: &SystemSnapshot,
        appearance: &AppearanceConfig,
        timezone: &TimeZone,
        user_name: &str,
    ) -> Vec<BarAction> {
        let mut actions = Vec::new();
        let bar_rect = self.bar_rect(screen_rect);
        let local = timezone.to_local(snapshot.unix_secs);

        // 4. Context menu on bar item (Pin/Unpin, New window, Close).
        if self.context_menu_open
            && let Some(target) = self.context_target.clone()
        {
            let screen_anchor = RectF::new(
                target.anchor.x,
                bar_rect.y + target.anchor.y,
                target.anchor.w,
                target.anchor.h,
            );
            let mut items = Vec::new();
            let mut kinds: Vec<u8> = Vec::new();
            if target.app_id.is_some() {
                if target.pinned {
                    items.push(MenuItem::new("Unpin from panel").icon("pin"));
                    kinds.push(1);
                } else {
                    items.push(MenuItem::new("Pin to panel").icon("pin"));
                    kinds.push(2);
                }
            }
            if target.exec.is_some() {
                items.push(MenuItem::new("New window").icon("new"));
                kinds.push(3);
            }
            if target.window.is_some() {
                items.push(MenuItem::new("Close window").icon("close"));
                kinds.push(4);
            }
            if let Some(idx) = ui.context_menu_at(
                fe_ui::Id::new("bar.win_ctx_menu"),
                screen_anchor,
                &mut self.context_menu_open,
                &items,
            ) && let Some(&kind) = kinds.get(idx)
            {
                match kind {
                    1 => {
                        if let Some(id) = target.app_id {
                            actions.push(BarAction::UnpinApp(id));
                        }
                    }
                    2 => {
                        if let Some(id) = target.app_id {
                            actions.push(BarAction::PinApp(id));
                        }
                    }
                    3 => {
                        if let Some(exec) = target.exec {
                            actions.push(BarAction::LaunchApp(exec));
                        }
                    }
                    4 => {
                        if let Some(handle) = target.window {
                            actions.push(BarAction::CloseWindow(handle));
                        }
                    }
                    _ => {}
                }
            }
            if !self.context_menu_open {
                self.context_target = None;
            }
        }

        // 5. Popovers (Quick Settings / Power menu or Calendar).
        match self.popover {
            BarPopover::QuickSettings => {
                let pop_w = 320.0f32.min((screen_rect.w - 16.0).max(240.0));
                let pop_h = 376.0f32.min((screen_rect.h - BAR_HEIGHT - 16.0).max(260.0));
                let pop_rect = self.popover_rect(screen_rect, bar_rect, pop_w, pop_h);
                self.show_quick_settings(
                    ui,
                    pop_rect,
                    snapshot,
                    appearance,
                    user_name,
                    &mut actions,
                );
            }
            BarPopover::Calendar => {
                let pop_w = 276.0f32.min((screen_rect.w - 16.0).max(220.0));
                let pop_h = 272.0f32.min((screen_rect.h - BAR_HEIGHT - 16.0).max(220.0));
                let pop_rect = self.popover_rect(screen_rect, bar_rect, pop_w, pop_h);
                self.show_calendar(ui, pop_rect, local.datetime.date);
            }
            BarPopover::None => {}
        }

        // 6. Power confirmation dialog.
        if self.power_dialog_open {
            self.show_power_dialog(ui, screen_rect, &mut actions);
        }

        actions
    }

    fn popover_rect(&self, screen_rect: RectF, bar_rect: RectF, w: f32, h: f32) -> RectF {
        let margin = 8.0;
        let x = (screen_rect.x + screen_rect.w - w - margin).max(screen_rect.x + margin);
        let y = match self.edge {
            BarEdge::Bottom => (bar_rect.y - h - margin).max(screen_rect.y + margin),
            BarEdge::Top => {
                (bar_rect.y + bar_rect.h + margin).min(screen_rect.y + screen_rect.h - h - margin)
            }
        };
        RectF::new(x, y, w, h)
    }

    fn show_quick_settings(
        &mut self,
        ui: &mut Ui<'_>,
        rect: RectF,
        snapshot: &SystemSnapshot,
        appearance: &AppearanceConfig,
        user_name: &str,
        actions: &mut Vec<BarAction>,
    ) {
        let metrics = *ui.metrics();
        let colors = *ui.colors();
        let shadow = ui.theme().shadows.dialog;
        {
            let mut p = ui.painter();
            p.shadow(rect, metrics.radius_window, shadow);
            p.fill_round_rect(rect, metrics.radius_window, colors.surface2);
            p.stroke_round_rect(
                rect,
                metrics.radius_window,
                metrics.line,
                colors.line_strong,
            );
        }

        let inner = rect.inset(metrics.space_3);
        ui.with_rect(inner, StackLayout::column(metrics.space_2), |ui| {
            // Header: user & host
            let header = if user_name.is_empty() {
                snapshot.hostname.clone()
            } else {
                format!("{user_name} on {}", snapshot.hostname)
            };
            ui.label_styled(&header, LabelStyle::DialogTitle);

            // Network line
            let net_line = format!("Network: {}", snapshot.network.summary());
            ui.label_styled(&net_line, LabelStyle::Caption);

            ui.separator();

            // Theme selector
            ui.label_styled("Theme", LabelStyle::Strong);
            let mut theme_idx = ThemeId::ALL
                .iter()
                .position(|&t| t == appearance.theme)
                .unwrap_or(0);
            let theme_row_w = ui.available_size().w;
            ui.row(|ui| {
                let col_w = ((theme_row_w - metrics.space_1 * 2.0) / 3.0).max(60.0);
                for (idx, &tid) in ThemeId::ALL.iter().take(3).enumerate() {
                    let r = ui.allocate(Size::new(col_w, 26.0));
                    let id = ui.make_id(("qs_theme", tid.id()));
                    let resp = ui.interact(id, r, true);
                    ui.record_widget(id, "button", tid.name(), r);
                    paint_pill_choice(ui, r, tid.name(), idx == theme_idx, resp.hovered);
                    if resp.clicked {
                        theme_idx = idx;
                        actions.push(BarAction::SetTheme(tid));
                    }
                }
            });
            ui.row(|ui| {
                let col_w = ((theme_row_w - metrics.space_1 * 2.0) / 3.0).max(60.0);
                for (offset, &tid) in ThemeId::ALL.iter().skip(3).enumerate() {
                    let idx = offset + 3;
                    let r = ui.allocate(Size::new(col_w, 26.0));
                    let id = ui.make_id(("qs_theme", tid.id()));
                    let resp = ui.interact(id, r, true);
                    ui.record_widget(id, "button", tid.name(), r);
                    paint_pill_choice(ui, r, tid.name(), idx == theme_idx, resp.hovered);
                    if resp.clicked {
                        theme_idx = idx;
                        actions.push(BarAction::SetTheme(tid));
                    }
                }
            });

            // Accent selector
            ui.label_styled("Accent", LabelStyle::Strong);
            ui.row(|ui| {
                for &acc in &Accent::ALL {
                    let swatch_rect = ui.allocate(Size::new(28.0, 28.0));
                    let id = ui.make_id(("qs_accent", acc.id()));
                    let resp = ui.interact(id, swatch_rect, true);
                    ui.record_widget(id, "button", format!("Accent {}", acc.name()), swatch_rect);
                    let c = acc.color_in(appearance.theme);
                    let selected = acc == appearance.accent;
                    {
                        let mut p = ui.painter();
                        p.fill_circle(
                            Point::new(
                                swatch_rect.x + swatch_rect.w * 0.5,
                                swatch_rect.y + swatch_rect.h * 0.5,
                            ),
                            10.0,
                            c,
                        );
                        if selected || resp.hovered {
                            p.stroke_circle(
                                Point::new(
                                    swatch_rect.x + swatch_rect.w * 0.5,
                                    swatch_rect.y + swatch_rect.h * 0.5,
                                ),
                                12.5,
                                2.0,
                                if selected {
                                    colors.text
                                } else {
                                    colors.line_strong
                                },
                            );
                        }
                    }
                    if resp.clicked {
                        actions.push(BarAction::SetAccent(acc));
                    }
                }
            });

            // Toggles
            let mut dnd = appearance.do_not_disturb;
            if ui.toggle("Do not disturb", &mut dnd).changed {
                actions.push(BarAction::SetDoNotDisturb(dnd));
            }
            let mut nl = appearance.night_light;
            if ui.toggle("Night light", &mut nl).changed {
                actions.push(BarAction::SetNightLight(nl));
            }

            ui.separator();

            // User and power actions
            ui.row(|ui| {
                if ui.button_styled("Lock", ButtonStyle::Normal).clicked {
                    self.popover = BarPopover::None;
                    actions.push(BarAction::Power(PowerAction::Lock));
                }
                if ui.button_styled("Log out", ButtonStyle::Normal).clicked {
                    self.popover = BarPopover::None;
                    actions.push(BarAction::Power(PowerAction::Logout));
                }
                if ui.button_styled("Power...", ButtonStyle::Danger).clicked {
                    self.popover = BarPopover::None;
                    self.power_dialog_open = true;
                }
            });
        });
    }

    fn show_calendar(&mut self, ui: &mut Ui<'_>, rect: RectF, today: Date) {
        let metrics = *ui.metrics();
        let colors = *ui.colors();
        let fonts = *ui.fonts();
        let shadow = ui.theme().shadows.dialog;
        {
            let mut p = ui.painter();
            p.shadow(rect, metrics.radius_window, shadow);
            p.fill_round_rect(rect, metrics.radius_window, colors.surface2);
            p.stroke_round_rect(
                rect,
                metrics.radius_window,
                metrics.line,
                colors.line_strong,
            );
        }

        let inner = rect.inset(metrics.space_3);
        ui.with_rect(inner, StackLayout::column(metrics.space_2), |ui| {
            let title = format!("{} {}", month_name(self.calendar_month), self.calendar_year);
            ui.row(|ui| {
                if ui.button_styled("<", ButtonStyle::Flat).clicked {
                    if self.calendar_month == 1 {
                        self.calendar_month = 12;
                        self.calendar_year = self.calendar_year.saturating_sub(1);
                    } else {
                        self.calendar_month -= 1;
                    }
                }
                ui.label_styled(&title, LabelStyle::Strong);
                if ui.button_styled(">", ButtonStyle::Flat).clicked {
                    if self.calendar_month == 12 {
                        self.calendar_month = 1;
                        self.calendar_year = self.calendar_year.saturating_add(1);
                    } else {
                        self.calendar_month += 1;
                    }
                }
            });

            // Weekday header (Mon..Sun)
            let grid_w = ui.available_size().w;
            let cell_w = crate::config::floor_f32(grid_w / 7.0).max(24.0);
            let cell_h = 26.0;
            let hdr_rect = ui.allocate(Size::new(cell_w * 7.0, 20.0));
            {
                let mut p = ui.painter();
                let mut style = fonts.caption;
                style.color = colors.text3.premultiplied();
                for (i, wd) in Weekday::ALL.iter().enumerate() {
                    let label = wd.short_name().get(..2).unwrap_or("Mo");
                    p.text_layout(
                        Point::new(hdr_rect.x + i as f32 * cell_w, hdr_rect.y + 2.0),
                        label,
                        style,
                        &crate::config::layout_opts(
                            Some(cell_w),
                            Ellipsis::None,
                            Align::Center,
                            Wrap::None,
                        ),
                    );
                }
            }

            let first =
                Date::new(self.calendar_year, self.calendar_month, 1).unwrap_or(Date::EPOCH);
            let start_col = (first.weekday().number_from_monday().saturating_sub(1)) as usize;
            let total_days = days_in_month(self.calendar_year, self.calendar_month) as usize;
            let body_rect = ui.allocate(Size::new(cell_w * 7.0, cell_h * 6.0));
            {
                let mut p = ui.painter();
                for d in 1..=total_days {
                    let slot = start_col + (d - 1);
                    let col = slot % 7;
                    let row = slot / 7;
                    let cr = RectF::new(
                        body_rect.x + col as f32 * cell_w,
                        body_rect.y + row as f32 * cell_h,
                        cell_w,
                        cell_h,
                    );
                    let is_today = today.year() == self.calendar_year
                        && today.month() == self.calendar_month
                        && usize::from(today.day()) == d;
                    if is_today {
                        p.fill_round_rect(cr.inset(2.0), metrics.radius_small, colors.accent);
                    }
                    let mut style = fonts.caption;
                    style.color = if is_today {
                        colors.on_accent.premultiplied()
                    } else {
                        colors.text.premultiplied()
                    };
                    p.text_layout(
                        Point::new(cr.x, cr.y + 6.0),
                        format!("{d}"),
                        style,
                        &crate::config::layout_opts(
                            Some(cr.w),
                            Ellipsis::None,
                            Align::Center,
                            Wrap::None,
                        ),
                    );
                }
            }
        });
    }

    fn show_power_dialog(
        &mut self,
        ui: &mut Ui<'_>,
        screen_rect: RectF,
        actions: &mut Vec<BarAction>,
    ) {
        let metrics = *ui.metrics();
        let colors = *ui.colors();
        let shadow = ui.theme().shadows.dialog;
        {
            let mut p = ui.painter();
            p.fill_rect(screen_rect, colors.scrim);
        }

        let dlg_w = 420.0f32.min((screen_rect.w - 32.0).max(280.0));
        let dlg_h = 310.0f32.min((screen_rect.h - 32.0).max(240.0));
        let dlg_rect = RectF::new(
            screen_rect.x + (screen_rect.w - dlg_w) * 0.5,
            screen_rect.y + (screen_rect.h - dlg_h) * 0.5,
            dlg_w,
            dlg_h,
        );

        {
            let mut p = ui.painter();
            p.shadow(dlg_rect, metrics.radius_window, shadow);
            p.fill_round_rect(dlg_rect, metrics.radius_window, colors.surface);
            p.stroke_round_rect(
                dlg_rect,
                metrics.radius_window,
                metrics.line,
                colors.line_strong,
            );
        }

        let inner = dlg_rect.inset(metrics.space_4);
        ui.with_rect(inner, StackLayout::column(metrics.space_2), |ui| {
            ui.label_styled("Session and power", LabelStyle::SectionTitle);
            ui.separator();

            for &pa in &[
                PowerAction::Lock,
                PowerAction::Logout,
                PowerAction::Reboot,
                PowerAction::PowerOff,
            ] {
                let row_w = ui.available_size().w;
                let row_rect = ui.allocate(Size::new(row_w, 44.0));
                let id = ui.make_id(("power_dialog_action", pa.label()));
                let resp = ui.interact(id, row_rect, true);
                ui.record_widget(id, "button", pa.label(), row_rect);

                let is_danger = matches!(pa, PowerAction::PowerOff);
                let bg = if resp.pressed {
                    colors.pressed
                } else if resp.hovered {
                    if is_danger {
                        colors.danger_soft
                    } else {
                        colors.hover
                    }
                } else {
                    colors.surface2
                };
                let fonts = *ui.fonts();
                {
                    let mut p = ui.painter();
                    p.fill_round_rect(row_rect, metrics.radius_control, bg);
                    p.stroke_round_rect(
                        row_rect,
                        metrics.radius_control,
                        metrics.line,
                        if is_danger && resp.hovered {
                            colors.danger
                        } else {
                            colors.line
                        },
                    );
                    p.icon(
                        pa.icon(),
                        RectF::new(row_rect.x + 12.0, row_rect.y + 12.0, 20.0, 20.0),
                        if is_danger {
                            colors.danger
                        } else {
                            colors.accent
                        },
                    );
                    let mut title_style = fonts.strong;
                    if is_danger {
                        title_style.color = colors.danger_text.premultiplied();
                    }
                    p.text_layout(
                        Point::new(row_rect.x + 42.0, row_rect.y + 6.0),
                        pa.label(),
                        title_style,
                        &crate::config::layout_opts(
                            Some(row_rect.w - 52.0),
                            Ellipsis::End,
                            Align::Left,
                            Wrap::None,
                        ),
                    );
                    let mut desc_style = fonts.caption;
                    desc_style.color = colors.text2.premultiplied();
                    p.text_layout(
                        Point::new(row_rect.x + 42.0, row_rect.y + 24.0),
                        pa.description(),
                        desc_style,
                        &crate::config::layout_opts(
                            Some(row_rect.w - 52.0),
                            Ellipsis::End,
                            Align::Left,
                            Wrap::None,
                        ),
                    );
                }
                if resp.clicked {
                    self.power_dialog_open = false;
                    actions.push(BarAction::Power(pa));
                }
            }

            if ui.button_styled("Cancel", ButtonStyle::Flat).clicked
                || ui.key_pressed(fe_ui::key::KEY_ESC)
            {
                self.power_dialog_open = false;
            }
        });
    }
}

fn paint_pill_choice(ui: &mut Ui<'_>, rect: RectF, label: &str, selected: bool, hovered: bool) {
    let metrics = *ui.metrics();
    let colors = *ui.colors();
    let fonts = *ui.fonts();
    let bg = if selected {
        colors.accent_soft
    } else if hovered {
        colors.hover
    } else {
        colors.surface
    };
    let border = if selected { colors.accent } else { colors.line };
    let mut p = ui.painter();
    p.fill_round_rect(rect, metrics.radius_control, bg);
    p.stroke_round_rect(rect, metrics.radius_control, metrics.line, border);
    let mut style = fonts.caption;
    style.color = if selected {
        colors.accent_text.premultiplied()
    } else {
        colors.text.premultiplied()
    };
    p.text_layout(
        Point::new(rect.x + 4.0, rect.y + 6.0),
        label,
        style,
        &crate::config::layout_opts(
            Some((rect.w - 8.0).max(16.0)),
            Ellipsis::End,
            Align::Center,
            Wrap::None,
        ),
    );
}

/// Formats a clock string in 24-hour (`HH:MM`) or 12-hour (`H:MM AM/PM`) notation.
pub fn format_clock_time(dt: DateTime, clock_24h: bool) -> String {
    let h = dt.time.hour();
    let m = dt.time.minute();
    if clock_24h {
        format!("{h:02}:{m:02}")
    } else {
        let suffix = if h < 12 { "AM" } else { "PM" };
        let h12 = match h % 12 {
            0 => 12,
            v => v,
        };
        format!("{h12}:{m:02} {suffix}")
    }
}
