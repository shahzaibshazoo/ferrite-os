//! Notification center, bounded toast stack and untrusted text sanitization.

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::time::Duration;

use fe_display::{Notification, Urgency};
use fe_font::{Align, Ellipsis, Wrap};
use fe_gfx::{Point, RectF};
use fe_theme::{app_icon_names, has_icon};
use fe_ui::{ButtonStyle, LabelStyle, Size, Ui};
use fe_util::datetime;

/// Maximum simultaneous visible toast cards in the notification stack.
pub const MAX_ACTIVE_TOASTS: usize = 5;
/// Maximum recent notifications retained in history.
pub const MAX_HISTORY: usize = 64;
/// Maximum characters retained in a sanitized notification title.
pub const MAX_TITLE_CHARS: usize = 120;
/// Maximum characters retained in a sanitized notification body.
pub const MAX_BODY_CHARS: usize = 400;

/// Auto-expire timeout for low-urgency notifications.
pub const LOW_TTL: Duration = Duration::from_secs(4);
/// Auto-expire timeout for normal-urgency notifications.
pub const NORMAL_TTL: Duration = Duration::from_secs(6);

/// One sanitized notification entry tracked by [`NotificationCenter`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotificationItem {
    /// Compositor notification id.
    pub id: u32,
    /// Sanitized source application identifier.
    pub app_id: String,
    /// Sanitized single-line title.
    pub title: String,
    /// Sanitized multi-line body.
    pub body: String,
    /// Validated `fe-theme` icon name.
    pub icon: String,
    /// Urgency level controlling accent color and expiry.
    pub urgency: Urgency,
    /// Monotonic elapsed timestamp when posted.
    pub posted_at: Duration,
    /// Remaining time before auto-expire (`None` for critical notifications).
    pub remaining: Option<Duration>,
    /// Wall-clock Unix timestamp in seconds when posted (for relative age in history).
    pub unix_secs: i64,
    /// True while the pointer hovers over the toast card, pausing auto-expire.
    pub hovered: bool,
    /// True when the notification has been seen or dismissed from the active stack.
    pub read: bool,
}

impl NotificationItem {
    /// Default auto-expire duration for a given [`Urgency`].
    pub fn default_ttl(urgency: Urgency) -> Option<Duration> {
        match urgency {
            Urgency::Low => Some(LOW_TTL),
            Urgency::Normal => Some(NORMAL_TTL),
            Urgency::Critical => None,
        }
    }
}

/// Actions emitted when the user interacts with notifications.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotificationAction {
    /// User clicked the notification body to inspect or focus its source application.
    Activated {
        /// Notification id.
        id: u32,
        /// Source application id.
        app_id: String,
    },
    /// Notification was dismissed or expired and should be closed on the compositor.
    Closed(u32),
}

/// Bounded notification queue and history center.
#[derive(Clone, Debug, Default)]
pub struct NotificationCenter {
    active: VecDeque<NotificationItem>,
    history: VecDeque<NotificationItem>,
    do_not_disturb: bool,
    panel_open: bool,
    next_local_id: u32,
}

impl NotificationCenter {
    /// Creates an empty notification center.
    pub fn new() -> NotificationCenter {
        NotificationCenter {
            active: VecDeque::new(),
            history: VecDeque::new(),
            do_not_disturb: false,
            panel_open: false,
            next_local_id: 1,
        }
    }

    /// Active visible toasts in newest-first order.
    pub fn active(&self) -> &VecDeque<NotificationItem> {
        &self.active
    }

    /// Recent notification history in newest-first order.
    pub fn history(&self) -> &VecDeque<NotificationItem> {
        &self.history
    }

    /// Number of unread notifications in history.
    pub fn unread_count(&self) -> usize {
        self.history.iter().filter(|n| !n.read).count()
    }

    /// Whether Do Not Disturb mode is active.
    pub fn do_not_disturb(&self) -> bool {
        self.do_not_disturb
    }

    /// Enables or disables Do Not Disturb mode.
    pub fn set_do_not_disturb(&mut self, enabled: bool) {
        self.do_not_disturb = enabled;
    }

    /// Whether the notification center drawer is open.
    pub fn is_panel_open(&self) -> bool {
        self.panel_open
    }

    /// Opens or closes the notification center drawer. Opening marks history entries read.
    pub fn set_panel_open(&mut self, open: bool) {
        self.panel_open = open;
        if open {
            for item in &mut self.history {
                item.read = true;
            }
        }
    }

    /// Toggles the notification center drawer.
    pub fn toggle_panel(&mut self) {
        self.set_panel_open(!self.panel_open);
    }

    /// Posts a notification from the compositor (or locally) after sanitizing untrusted fields.
    /// Returns the assigned notification id and any evicted notification ids.
    pub fn post(
        &mut self,
        id: Option<u32>,
        app_id: &str,
        notif: &Notification,
        now_elapsed: Duration,
        now_unix_secs: i64,
    ) -> (u32, Vec<u32>) {
        let assigned_id = id.unwrap_or_else(|| {
            let v = self.next_local_id;
            self.next_local_id = self.next_local_id.wrapping_add(1).max(1);
            v
        });
        let title = sanitize_title(&notif.title);
        let body = sanitize_body(&notif.body);
        let clean_app = sanitize_title(app_id);
        let icon = sanitize_icon(&notif.icon, notif.urgency);

        let item = NotificationItem {
            id: assigned_id,
            app_id: clean_app,
            title: if title.is_empty() {
                String::from("Notification")
            } else {
                title
            },
            body,
            icon,
            urgency: notif.urgency,
            posted_at: now_elapsed,
            remaining: NotificationItem::default_ttl(notif.urgency),
            unix_secs: now_unix_secs,
            hovered: false,
            read: self.panel_open,
        };

        // Deduplicate by id if the compositor re-sent an update.
        self.active.retain(|n| n.id != assigned_id);
        self.history.retain(|n| n.id != assigned_id);

        let mut evicted = Vec::new();
        let show_toast = !self.do_not_disturb || notif.urgency == Urgency::Critical;
        if show_toast {
            self.active.push_front(item.clone());
            while self.active.len() > MAX_ACTIVE_TOASTS {
                if let Some(pos) = self
                    .active
                    .iter()
                    .rposition(|n| n.urgency != Urgency::Critical)
                {
                    if let Some(removed) = self.active.remove(pos) {
                        evicted.push(removed.id);
                    }
                } else if let Some(removed) = self.active.pop_back() {
                    evicted.push(removed.id);
                }
            }
        }

        self.history.push_front(item);
        while self.history.len() > MAX_HISTORY {
            self.history.pop_back();
        }
        (assigned_id, evicted)
    }

    /// Advances toast expiry timers by `dt` and returns ids of notifications that expired.
    pub fn tick(&mut self, dt: Duration) -> Vec<u32> {
        if dt.is_zero() || self.active.is_empty() {
            return Vec::new();
        }
        let mut expired = Vec::new();
        for item in &mut self.active {
            if item.hovered {
                continue;
            }
            if let Some(rem) = &mut item.remaining {
                *rem = rem.saturating_sub(dt);
                if rem.is_zero() {
                    expired.push(item.id);
                }
            }
        }
        if !expired.is_empty() {
            self.active.retain(|item| !expired.contains(&item.id));
        }
        expired
    }

    /// Shortest remaining toast timeout so the event loop can schedule a wakeup.
    pub fn next_expiry_delay(&self) -> Option<Duration> {
        self.active
            .iter()
            .filter(|n| !n.hovered)
            .filter_map(|n| n.remaining)
            .min()
    }

    /// Dismisses a notification from the active toast stack (keeping it in history as read).
    pub fn dismiss_toast(&mut self, id: u32) -> bool {
        let before = self.active.len();
        self.active.retain(|n| n.id != id);
        if let Some(h) = self.history.iter_mut().find(|n| n.id == id) {
            h.read = true;
        }
        self.active.len() != before
    }

    /// Removes a notification completely from both active toasts and history.
    pub fn remove(&mut self, id: u32) -> bool {
        let a = self.active.len();
        let h = self.history.len();
        self.active.retain(|n| n.id != id);
        self.history.retain(|n| n.id != id);
        self.active.len() != a || self.history.len() != h
    }

    /// Clears all active toasts and notification history, returning removed ids.
    pub fn clear_all(&mut self) -> Vec<u32> {
        let mut ids: Vec<u32> = self.active.iter().map(|n| n.id).collect();
        for item in &self.history {
            if !ids.contains(&item.id) {
                ids.push(item.id);
            }
        }
        self.active.clear();
        self.history.clear();
        ids
    }

    /// Total logical height needed for currently active toasts (including top/bottom margins).
    pub fn toast_stack_height(&self, max_h: f32) -> f32 {
        if self.active.is_empty() {
            return 0.0;
        }
        let margin = 12.0f32;
        let gap = 8.0f32;
        let mut y = margin;
        for item in &self.active {
            let card_h = if item.body.is_empty() { 52.0 } else { 78.0 };
            if y + card_h > max_h - margin && y > margin {
                break;
            }
            y += card_h + gap;
        }
        (y - gap + margin).min(max_h)
    }

    /// Compact logical window dimensions for `WindowKind::Notification` so active toasts and
    /// the notification drawer do not occupy or capture pointer input over the full screen.
    pub fn preferred_window_size(&self, max_w: f32, max_h: f32) -> fe_ui::Size {
        let width = 364.0f32.min(max_w).max(240.0);
        let toasts_h = self.toast_stack_height(max_h);
        let height = if self.panel_open {
            let panel_h = 396.0f32;
            (toasts_h + panel_h + if toasts_h > 0.0 { 8.0 } else { 0.0 })
                .min(max_h)
                .max(220.0)
        } else {
            toasts_h.max(76.0).min(max_h)
        };
        fe_ui::Size::new(width, height)
    }

    /// Renders active toast cards stacked in the upper-right area of `screen_rect`.
    /// Returns any user actions (activated or dismissed).
    pub fn show_toasts(&mut self, ui: &mut Ui<'_>, screen_rect: RectF) -> Vec<NotificationAction> {
        if self.active.is_empty() {
            return Vec::new();
        }
        let metrics = *ui.metrics();
        let colors = *ui.colors();
        let fonts = *ui.fonts();
        let shadow = ui.theme().shadows.popup;

        let toast_w = 340.0f32.min((screen_rect.w - metrics.space_4 * 2.0).max(200.0));
        let margin = metrics.space_3;
        let x = (screen_rect.x + screen_rect.w - toast_w - margin).max(screen_rect.x + margin);
        let mut y = screen_rect.y + margin;

        let mut actions = Vec::new();
        let mut to_dismiss = Vec::new();

        for item in &mut self.active {
            let has_body = !item.body.is_empty();
            let card_h = if has_body { 78.0 } else { 52.0 };
            if y + card_h > screen_rect.y + screen_rect.h - margin {
                break;
            }
            let card_rect = RectF::new(x, y, toast_w, card_h);
            let close_size = 24.0;
            let close_rect = RectF::new(
                card_rect.x + card_rect.w - close_size - metrics.space_2,
                card_rect.y + metrics.space_2,
                close_size,
                close_size,
            );

            let card_id = ui.make_id(("toast_card", item.id));
            let close_id = ui.make_id(("toast_close", item.id));

            let close_resp = ui.interact(close_id, close_rect, true);
            ui.record_widget(
                close_id,
                "button",
                format!("Dismiss {}", item.title),
                close_rect,
            );

            let card_resp = ui.interact(card_id, card_rect, true);
            ui.record_widget(card_id, "toast", item.title.clone(), card_rect);
            item.hovered = card_resp.hovered || close_resp.hovered;

            let stripe_color = match item.urgency {
                Urgency::Low => colors.info,
                Urgency::Normal => colors.accent,
                Urgency::Critical => colors.danger,
            };
            let bg = if card_resp.hovered && !close_resp.hovered {
                colors.surface3
            } else {
                colors.surface
            };

            {
                let mut p = ui.painter();
                p.shadow(card_rect, metrics.radius_window, shadow);
                p.fill_round_rect(card_rect, metrics.radius_window, bg);
                p.stroke_round_rect(
                    card_rect,
                    metrics.radius_window,
                    metrics.line,
                    colors.line_strong,
                );
                // Left urgency stripe
                p.fill_round_rect(
                    RectF::new(
                        card_rect.x + 3.0,
                        card_rect.y + 8.0,
                        3.0,
                        card_rect.h - 16.0,
                    ),
                    1.5,
                    stripe_color,
                );
                // Leading icon
                let icon_rect = RectF::new(card_rect.x + 14.0, card_rect.y + 14.0, 20.0, 20.0);
                if has_icon(&item.icon) {
                    p.icon(&item.icon, icon_rect, stripe_color);
                } else {
                    p.app_icon(&item.icon, icon_rect);
                }
                // Title
                let text_x = card_rect.x + 42.0;
                let text_w = (card_rect.w - 42.0 - close_size - metrics.space_3).max(40.0);
                p.text_layout(
                    Point::new(text_x, card_rect.y + 12.0),
                    &item.title,
                    fonts.strong,
                    &crate::config::layout_opts(
                        Some(text_w),
                        Ellipsis::End,
                        Align::Left,
                        Wrap::None,
                    ),
                );
                // Body
                if has_body {
                    let mut body_style = fonts.caption;
                    body_style.color = colors.text2.premultiplied();
                    p.text_layout(
                        Point::new(text_x, card_rect.y + 34.0),
                        &item.body,
                        body_style,
                        &crate::config::layout_opts(
                            Some(text_w),
                            Ellipsis::End,
                            Align::Left,
                            Wrap::Word,
                        ),
                    );
                }
                // Dismiss button
                if close_resp.hovered {
                    p.fill_round_rect(close_rect, metrics.radius_small, colors.hover);
                }
                p.icon(
                    "close",
                    RectF::new(close_rect.x + 4.0, close_rect.y + 4.0, 16.0, 16.0),
                    colors.text2,
                );
            }

            if close_resp.clicked {
                to_dismiss.push(item.id);
                actions.push(NotificationAction::Closed(item.id));
            } else if card_resp.clicked {
                to_dismiss.push(item.id);
                actions.push(NotificationAction::Activated {
                    id: item.id,
                    app_id: item.app_id.clone(),
                });
                actions.push(NotificationAction::Closed(item.id));
            }

            y += card_h + metrics.space_2;
        }

        for id in to_dismiss {
            self.dismiss_toast(id);
        }

        if let Some(delay) = self.next_expiry_delay() {
            ui.request_repaint_after(delay);
        }

        actions
    }

    /// Renders the Notification Center history drawer anchored above/below the bar.
    pub fn show_panel(
        &mut self,
        ui: &mut Ui<'_>,
        panel_rect: RectF,
        now_unix_secs: i64,
    ) -> Vec<NotificationAction> {
        if !self.panel_open {
            return Vec::new();
        }
        let metrics = *ui.metrics();
        let colors = *ui.colors();
        let shadow = ui.theme().shadows.dialog;
        {
            let mut p = ui.painter();
            p.shadow(panel_rect, metrics.radius_window, shadow);
            p.fill_round_rect(panel_rect, metrics.radius_window, colors.surface2);
            p.stroke_round_rect(
                panel_rect,
                metrics.radius_window,
                metrics.line,
                colors.line_strong,
            );
        }

        let mut actions = Vec::new();
        let inner = panel_rect.inset(metrics.space_3);
        let layout = fe_ui::StackLayout::column(metrics.space_2);
        ui.with_rect(inner, layout, |ui| {
            ui.row(|ui| {
                ui.label_styled("Notifications", LabelStyle::DialogTitle);
                ui.space(metrics.space_2);
                if ui.button_styled("Clear all", ButtonStyle::Flat).clicked {
                    for id in self.clear_all() {
                        actions.push(NotificationAction::Closed(id));
                    }
                }
            });
            ui.separator();

            if self.history.is_empty() {
                ui.empty_state(
                    "bell",
                    "No notifications",
                    "New messages and alerts will appear here.",
                );
            } else {
                let mut remove_ids = Vec::new();
                for item in self.history.iter().take(8) {
                    let age = if now_unix_secs > 0 && item.unix_secs > 0 {
                        datetime::relative(item.unix_secs, now_unix_secs)
                    } else {
                        String::new()
                    };
                    let row_w = ui.available_size().w;
                    let row_h = if item.body.is_empty() { 44.0 } else { 62.0 };
                    let row_rect = ui.allocate(Size::new(row_w, row_h));
                    let rid = ui.make_id(("notif_history_row", item.id));
                    let resp = ui.interact(rid, row_rect, true);
                    ui.record_widget(rid, "button", item.title.clone(), row_rect);

                    let close_rect = RectF::new(
                        row_rect.x + row_rect.w - 24.0 - metrics.space_1,
                        row_rect.y + 6.0,
                        24.0,
                        24.0,
                    );
                    let cid = ui.make_id(("notif_history_close", item.id));
                    let close_resp = ui.interact(cid, close_rect, true);

                    let bg = if resp.hovered {
                        colors.surface3
                    } else {
                        colors.surface
                    };
                    let fonts = *ui.fonts();
                    {
                        let mut p = ui.painter();
                        p.fill_round_rect(row_rect, metrics.radius_control, bg);
                        p.stroke_round_rect(
                            row_rect,
                            metrics.radius_control,
                            metrics.line,
                            colors.line,
                        );
                        let title_w = (row_rect.w - 40.0).max(40.0);
                        p.text_layout(
                            Point::new(row_rect.x + 10.0, row_rect.y + 8.0),
                            &item.title,
                            fonts.strong,
                            &crate::config::layout_opts(
                                Some(title_w),
                                Ellipsis::End,
                                Align::Left,
                                Wrap::None,
                            ),
                        );
                        if !item.body.is_empty() {
                            let mut style = fonts.caption;
                            style.color = colors.text2.premultiplied();
                            p.text_layout(
                                Point::new(row_rect.x + 10.0, row_rect.y + 28.0),
                                &item.body,
                                style,
                                &crate::config::layout_opts(
                                    Some(title_w),
                                    Ellipsis::End,
                                    Align::Left,
                                    Wrap::None,
                                ),
                            );
                        }
                        if !age.is_empty() {
                            let mut style = fonts.caption;
                            style.color = colors.text3.premultiplied();
                            p.text_layout(
                                Point::new(row_rect.x + 10.0, row_rect.y + row_h - 16.0),
                                &age,
                                style,
                                &crate::config::layout_opts(
                                    Some(title_w),
                                    Ellipsis::End,
                                    Align::Left,
                                    Wrap::None,
                                ),
                            );
                        }
                        p.icon(
                            "close",
                            RectF::new(close_rect.x + 4.0, close_rect.y + 4.0, 16.0, 16.0),
                            colors.text2,
                        );
                    }

                    if close_resp.clicked {
                        remove_ids.push(item.id);
                        actions.push(NotificationAction::Closed(item.id));
                    } else if resp.clicked {
                        actions.push(NotificationAction::Activated {
                            id: item.id,
                            app_id: item.app_id.clone(),
                        });
                    }
                }
                for id in remove_ids {
                    self.remove(id);
                }
            }
        });
        actions
    }
}

/// Sanitizes an untrusted single-line notification title: removes ANSI escape sequences,
/// control characters and Unicode bidi override characters, collapses whitespace, and caps length.
pub fn sanitize_title(raw: &str) -> String {
    let stripped = strip_escape_sequences(raw);
    let mut out = String::new();
    let mut count = 0usize;
    let mut prev_space = true;
    for ch in stripped.chars() {
        if count >= MAX_TITLE_CHARS {
            break;
        }
        if is_forbidden_bidi(ch) {
            continue;
        }
        if ch.is_control() {
            if matches!(ch, '\n' | '\r' | '\t') && !prev_space {
                out.push(' ');
                count += 1;
                prev_space = true;
            }
            continue;
        }
        if ch == ' ' {
            if !prev_space {
                out.push(' ');
                count += 1;
                prev_space = true;
            }
        } else {
            out.push(ch);
            count += 1;
            prev_space = false;
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Sanitizes an untrusted multi-line notification body: removes ANSI escape sequences,
/// control characters and Unicode bidi overrides, preserves single line breaks, and caps length.
pub fn sanitize_body(raw: &str) -> String {
    let stripped = strip_escape_sequences(raw);
    let mut out = String::new();
    let mut count = 0usize;
    let mut consecutive_newlines = 0u8;
    let mut total_newlines = 0usize;
    for ch in stripped.chars() {
        if count >= MAX_BODY_CHARS {
            break;
        }
        if is_forbidden_bidi(ch) {
            continue;
        }
        match ch {
            '\r' => continue,
            '\n' => {
                if !out.is_empty() && consecutive_newlines < 2 {
                    if total_newlines < 3 {
                        out.push('\n');
                        total_newlines += 1;
                    } else {
                        out.push(' ');
                    }
                    count += 1;
                    consecutive_newlines += 1;
                }
            }
            '\t' => {
                out.push(' ');
                count += 1;
                consecutive_newlines = 0;
            }
            c if c.is_control() => continue,
            c => {
                out.push(c);
                count += 1;
                consecutive_newlines = 0;
            }
        }
    }
    out.trim().to_string()
}

/// Validates a notification icon name against known `fe-theme` icons and app icons.
pub fn sanitize_icon(raw: &str, urgency: Urgency) -> String {
    let clean = raw.trim().to_ascii_lowercase();
    if !clean.is_empty()
        && clean.len() <= 64
        && (has_icon(&clean) || app_icon_names().any(|n| n == clean))
    {
        return clean;
    }
    match urgency {
        Urgency::Low | Urgency::Normal => String::from("info"),
        Urgency::Critical => String::from("error"),
    }
}

/// Strips ANSI CSI (`ESC [ ...`) and OSC (`ESC ] ... BEL/ST`) escape sequences from untrusted text.
fn strip_escape_sequences(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    // CSI: parameter bytes 0x30..=0x3F, intermediate 0x20..=0x2F, final 0x40..=0x7E
                    for c in chars.by_ref() {
                        let b = c as u32;
                        if (0x40..=0x7E).contains(&b) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    // OSC terminated by BEL (0x07) or ST (ESC \)
                    let mut prev_esc = false;
                    for c in chars.by_ref() {
                        if c == '\x07' || (prev_esc && c == '\\') {
                            break;
                        }
                        prev_esc = c == '\x1b';
                    }
                }
                _ => {}
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn is_forbidden_bidi(ch: char) -> bool {
    matches!(
        ch,
        '\u{061C}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
    )
}
