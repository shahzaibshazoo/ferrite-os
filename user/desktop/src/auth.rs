//! Authentication backends, rate limiting, lock screen, greeter and first-boot assistant.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::time::Duration;

use fe_display::keyboard::Layout;
use fe_font::{Align, Ellipsis, Wrap};
use fe_gfx::{Point, RectF, Surface};
use fe_image::Image;
use fe_theme::{Accent, LogoColors, LogoStyle, ThemeId, draw_logo};
use fe_ui::key::{KEY_ENTER, KEY_KPENTER};
use fe_ui::{ButtonStyle, LabelStyle, Size, StackLayout, TextFieldOptions, Ui};
use fe_ulib::io::Write;
use fe_ulib::process::{Command, Stdio};
use fe_users::{
    Database, Error as UsersError, NewUser, Secret, Strength, User, Zeroizing, check_new_password,
    strength, valid_full_name, valid_name,
};
use fe_util::datetime::month_name;
use fe_util::tz::TimeZone;

use crate::bar::format_clock_time;
use crate::config::{AppearanceConfig, SystemConfig};
use crate::ipc::{PowerAction, SystemSnapshot};

/// Free failed password attempts before exponential delay activates.
const FREE_ATTEMPTS: u32 = 3;
/// Maximum per-attempt lockout delay in seconds (matching `fe-users` throttle policy).
const MAX_LOCKOUT_SECS: u64 = 60;
/// Quiet window after which failure counters reset (15 minutes).
const RESET_WINDOW: Duration = Duration::from_secs(15 * 60);

/// Result of verifying a user's password.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthResult {
    /// Credentials verified for `user`.
    Authenticated(User),
    /// Password was wrong or account is locked.
    Denied(String),
    /// Rate limit active. user must wait `wait_secs` seconds before retrying.
    LockedOut {
        /// Remaining seconds to wait.
        wait_secs: u64,
    },
}

/// Pluggable password verification backend (shadow DB for greeter/tests, `/bin/checkpass` for lock screen).
pub trait AuthBackend {
    /// Lists human login accounts (`uid >= 1000`, or all accounts with login shells).
    fn list_users(&self) -> Vec<User>;

    /// Verifies `password` for `username` at monotonic time `now`.
    fn verify(&mut self, username: &str, password: &[u8], now: Duration) -> AuthResult;

    /// Creates the first administrator account during first-boot setup.
    fn create_initial_admin(
        &mut self,
        username: &str,
        full_name: &str,
        password: &[u8],
    ) -> Result<User, String>;
}

#[derive(Clone, Copy, Debug)]
struct ThrottleEntry {
    failures: u32,
    last_attempt: Duration,
    blocked_until: Duration,
}

/// Monotonic in-memory rate limiter matching `fe-users::Throttle` backoff semantics
/// (3 free attempts, then 2s, 4s, 8s, 16s, 32s, capped at 60s, forgotten after 15 quiet minutes).
#[derive(Clone, Debug, Default)]
pub struct AuthRateLimiter {
    entries: BTreeMap<String, ThrottleEntry>,
}

impl AuthRateLimiter {
    /// Creates an empty rate limiter.
    pub fn new() -> AuthRateLimiter {
        AuthRateLimiter {
            entries: BTreeMap::new(),
        }
    }

    /// Checks whether `key` is currently locked out at monotonic time `now`.
    /// Returns remaining wait seconds if blocked.
    pub fn remaining_lockout(&self, key: &str, now: Duration) -> Option<u64> {
        let entry = self.entries.get(key)?;
        if now.saturating_sub(entry.last_attempt) >= RESET_WINDOW {
            return None;
        }
        if now < entry.blocked_until {
            let rem = entry.blocked_until.saturating_sub(now);
            let secs = rem.as_secs() + u64::from(rem.subsec_nanos() > 0);
            Some(secs.max(1))
        } else {
            None
        }
    }

    /// Records an attempt before verifying credentials. Returns `Err(wait_secs)` if blocked.
    pub fn begin(&mut self, key: &str, now: Duration) -> Result<(), u64> {
        if let Some(wait) = self.remaining_lockout(key, now) {
            return Err(wait);
        }
        let prev_failures = self
            .entries
            .get(key)
            .filter(|e| now.saturating_sub(e.last_attempt) < RESET_WINDOW)
            .map_or(0, |e| e.failures);
        let failures = prev_failures.saturating_add(1);
        let wait_secs = backoff_seconds(failures);
        self.entries.insert(
            key.to_string(),
            ThrottleEntry {
                failures,
                last_attempt: now,
                blocked_until: now.saturating_add(Duration::from_secs(wait_secs)),
            },
        );
        Ok(())
    }

    /// Clears recorded failures after successful authentication.
    pub fn reset(&mut self, key: &str) {
        self.entries.remove(key);
    }

    /// Recorded failure count for `key`.
    pub fn failures(&self, key: &str) -> u32 {
        self.entries.get(key).map_or(0, |e| e.failures)
    }
}

fn backoff_seconds(failures: u32) -> u64 {
    if failures < FREE_ATTEMPTS {
        return 0;
    }
    let exp = (failures - FREE_ATTEMPTS).min(10);
    (2u64 << exp).min(MAX_LOCKOUT_SECS)
}

/// Shadow-database authentication backend backed directly by `fe_users::Database` and rate limiting.
pub struct DatabaseAuthBackend {
    db: Database,
    limiter: AuthRateLimiter,
    use_disk_throttle: bool,
}

impl DatabaseAuthBackend {
    /// Connects to the account database rooted at `root_dir` (`"/"` on the live system).
    pub fn new(root_dir: &str) -> DatabaseAuthBackend {
        DatabaseAuthBackend {
            db: Database::at(root_dir),
            limiter: AuthRateLimiter::new(),
            use_disk_throttle: true,
        }
    }

    /// Disables the OS `/run/auth` throttle (keeps monotonic in-memory rate limiting for deterministic tests).
    pub fn with_disk_throttle(mut self, enabled: bool) -> DatabaseAuthBackend {
        self.use_disk_throttle = enabled;
        self
    }

    /// Underlying `fe-users` [`Database`].
    pub fn database(&self) -> &Database {
        &self.db
    }

    /// Active rate limiter.
    pub fn limiter(&self) -> &AuthRateLimiter {
        &self.limiter
    }
}

impl AuthBackend for DatabaseAuthBackend {
    fn list_users(&self) -> Vec<User> {
        self.db
            .users()
            .unwrap_or_default()
            .into_iter()
            .filter(|u| u.uid >= 1000 && u.uid < 60000)
            .collect()
    }

    fn verify(&mut self, username: &str, password: &[u8], now: Duration) -> AuthResult {
        if username.trim().is_empty() {
            return AuthResult::Denied(String::from("Select a user account."));
        }
        if let Err(wait_secs) = self.limiter.begin(username, now) {
            return AuthResult::LockedOut { wait_secs };
        }
        let disk_throttle = if self.use_disk_throttle {
            self.db.throttle().ok()
        } else {
            None
        };
        let throttle_key = format!("user-{username}");
        if let Some(ref th) = disk_throttle
            && let Err(UsersError::TooSoon(wait_secs)) = th.begin(&throttle_key)
        {
            return AuthResult::LockedOut { wait_secs };
        }

        match self.db.authenticate(username, password) {
            Ok(Some(user)) => {
                self.limiter.reset(username);
                if let Some(ref th) = disk_throttle {
                    let _ = th.success(&throttle_key);
                }
                AuthResult::Authenticated(user)
            }
            Ok(None) => AuthResult::Denied(String::from("Wrong password.")),
            Err(UsersError::TooSoon(wait_secs)) => AuthResult::LockedOut { wait_secs },
            Err(_) => AuthResult::Denied(String::from("Could not verify password.")),
        }
    }

    fn create_initial_admin(
        &mut self,
        username: &str,
        full_name: &str,
        password: &[u8],
    ) -> Result<User, String> {
        let _ = self.db.init();
        let mut new_user = NewUser::new(username);
        new_user.full_name = full_name;
        new_user.password = Some(password);
        new_user.admin = true;
        new_user.create_home = true;
        self.db
            .add_user(&new_user)
            .map(|added| added.user)
            .map_err(|e| format!("Could not create account: {e}"))
    }
}

/// Lock-screen authentication backend delegating password verification to `/bin/checkpass`
/// (standard input pipe, exit status 0 on match) so unprivileged user sessions never read `/etc/shadow`.
pub struct CheckpassAuthBackend {
    helper_path: String,
    active_user: User,
    limiter: AuthRateLimiter,
}

impl CheckpassAuthBackend {
    /// Creates a `/bin/checkpass` backend for `active_user`.
    pub fn new(active_user: User) -> CheckpassAuthBackend {
        CheckpassAuthBackend {
            helper_path: String::from("/bin/checkpass"),
            active_user,
            limiter: AuthRateLimiter::new(),
        }
    }

    /// Overrides the helper executable path (for testing with a mock binary).
    pub fn with_helper(mut self, helper_path: impl Into<String>) -> CheckpassAuthBackend {
        self.helper_path = helper_path.into();
        self
    }
}

impl AuthBackend for CheckpassAuthBackend {
    fn list_users(&self) -> Vec<User> {
        vec![self.active_user.clone()]
    }

    fn verify(&mut self, username: &str, password: &[u8], now: Duration) -> AuthResult {
        if username != self.active_user.name {
            return AuthResult::Denied(String::from("Wrong user for active session."));
        }
        if let Err(wait_secs) = self.limiter.begin(username, now) {
            return AuthResult::LockedOut { wait_secs };
        }
        let mut cmd = Command::new(&self.helper_path);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let Ok(mut child) = cmd.spawn() else {
            return AuthResult::Denied(String::from("Password helper is unavailable."));
        };
        if let Some(mut stdin) = child.stdin.take() {
            let mut payload: Secret = Zeroizing::new(Vec::with_capacity(password.len() + 1));
            payload.extend_from_slice(password);
            payload.push(b'\n');
            let _ = stdin.write_all(&payload);
            drop(payload);
        }
        match child.wait() {
            Ok(status) if status.success() => {
                self.limiter.reset(username);
                AuthResult::Authenticated(self.active_user.clone())
            }
            _ => AuthResult::Denied(String::from("Wrong password.")),
        }
    }

    fn create_initial_admin(
        &mut self,
        _username: &str,
        _full_name: &str,
        _password: &[u8],
    ) -> Result<User, String> {
        Err(String::from(
            "Cannot create accounts from a locked session.",
        ))
    }
}

/// Computes 1 or 2 uppercase initials for a user's circular avatar.
pub fn user_initials(username: &str, full_name: &str) -> String {
    let source = if full_name.trim().is_empty() {
        username.trim()
    } else {
        full_name.trim()
    };
    let mut out = String::new();
    for part in source.split_whitespace().take(2) {
        if let Some(ch) = part.chars().next() {
            for upper in ch.to_uppercase() {
                out.push(upper);
            }
        }
    }
    if out.len() < 2 {
        for ch in source.chars().skip(1) {
            if ch.is_alphanumeric() {
                for upper in ch.to_uppercase() {
                    out.push(upper);
                }
                break;
            }
        }
    }
    if out.is_empty() {
        String::from("?")
    } else {
        out
    }
}

/// Explicitly wipes a `String` password buffer by copying into a `Zeroizing` vector and clearing
/// its memory before freeing.
pub fn scrub_password_string(password: &mut String) {
    let len = password.len();
    if len > 0 {
        let mut owned: Secret = Zeroizing::new(core::mem::take(password).into_bytes());
        for b in owned.iter_mut() {
            *b = 0;
        }
        drop(owned);
    } else {
        password.clear();
    }
}

/// Constant-time byte slice equality check for password confirmation fields.
pub fn constant_time_bytes_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Outcome returned by [`AuthScreen::show`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthScreenAction {
    /// User authenticated cleanly (unlock session or start greeter session).
    Authenticated(User),
    /// Power button activated from the greeter.
    Power(PowerAction),
}

/// Mode of the full-screen authentication overlay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthScreenMode {
    /// Boot login greeter selecting from all regular users.
    Greeter,
    /// Session lock screen locked to one active user.
    LockScreen,
}

/// Full-screen login greeter and lock screen with password zeroization and rate limiting.
pub struct AuthScreen {
    mode: AuthScreenMode,
    users: Vec<User>,
    selected_user: usize,
    password: Zeroizing<String>,
    error_message: Option<String>,
    lockout_until: Option<Duration>,
    focus_password_pending: bool,
    scrub_widget_state: bool,
}

impl AuthScreen {
    /// Creates an authentication screen in `mode` populated with `users`.
    pub fn new(mode: AuthScreenMode, users: Vec<User>) -> AuthScreen {
        AuthScreen {
            mode,
            users,
            selected_user: 0,
            password: Zeroizing::new(String::with_capacity(64)),
            error_message: None,
            lockout_until: None,
            focus_password_pending: true,
            scrub_widget_state: false,
        }
    }

    /// Active mode (`Greeter` or `LockScreen`).
    pub fn mode(&self) -> AuthScreenMode {
        self.mode
    }

    /// Replaces the displayed user list (preserving selection when possible).
    pub fn set_users(&mut self, users: Vec<User>) {
        self.users = users;
        if self.selected_user >= self.users.len() {
            self.selected_user = 0;
        }
    }

    /// Currently selected user account.
    pub fn selected_user(&self) -> Option<&User> {
        self.users.get(self.selected_user)
    }

    /// Selects a user by username.
    pub fn select_user(&mut self, username: &str) -> bool {
        if let Some(idx) = self.users.iter().position(|u| u.name == username) {
            self.selected_user = idx;
            self.clear_password();
            self.error_message = None;
            true
        } else {
            false
        }
    }

    /// Current error message shown below the password field.
    pub fn error_message(&self) -> Option<&str> {
        self.error_message.as_deref()
    }

    /// Current password buffer length (for verification that scrubbing leaves 0 bytes).
    pub fn password_len(&self) -> usize {
        self.password.len()
    }

    /// Explicitly zeroes and clears the in-memory password buffer and schedules widget state scrub.
    pub fn clear_password(&mut self) {
        scrub_password_string(&mut self.password);
        self.scrub_widget_state = true;
    }

    /// Prepares the lock screen cleanly when entering locked state.
    pub fn reset_for_lock(&mut self, active_user: User) {
        self.mode = AuthScreenMode::LockScreen;
        self.users = vec![active_user];
        self.selected_user = 0;
        self.clear_password();
        self.error_message = None;
        self.lockout_until = None;
        self.focus_password_pending = true;
    }

    /// Attempts authentication with the currently entered password, always scrubbing the password
    /// buffer immediately afterward regardless of outcome.
    pub fn submit(
        &mut self,
        backend: &mut dyn AuthBackend,
        now: Duration,
    ) -> Option<AuthScreenAction> {
        let username = match self.selected_user() {
            Some(u) => u.name.clone(),
            None => {
                self.clear_password();
                self.error_message = Some(String::from("No user account available."));
                return None;
            }
        };

        let secret: Secret = Zeroizing::new(self.password.as_bytes().to_vec());
        self.clear_password();

        let result = backend.verify(&username, &secret, now);
        drop(secret);

        match result {
            AuthResult::Authenticated(user) => {
                self.error_message = None;
                self.lockout_until = None;
                Some(AuthScreenAction::Authenticated(user))
            }
            AuthResult::Denied(msg) => {
                self.error_message = Some(msg);
                self.focus_password_pending = true;
                None
            }
            AuthResult::LockedOut { wait_secs } => {
                self.lockout_until = Some(now.saturating_add(Duration::from_secs(wait_secs)));
                self.error_message = Some(format!(
                    "Too many attempts. Wait {wait_secs} seconds before trying again."
                ));
                self.focus_password_pending = true;
                None
            }
        }
    }

    /// Renders the full-screen greeter or lock screen card on top of the wallpaper.
    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ui: &mut Ui<'_>,
        screen_rect: RectF,
        snapshot: &SystemSnapshot,
        appearance: &AppearanceConfig,
        timezone: &TimeZone,
        backend: &mut dyn AuthBackend,
    ) -> Option<AuthScreenAction> {
        let metrics = *ui.metrics();
        let colors = *ui.colors();
        let fonts = *ui.fonts();
        let shadow = ui.theme().shadows.dialog;
        let now = ui.input().elapsed;

        // Subtle scrim over wallpaper for high legibility.
        {
            let mut p = ui.painter();
            p.fill_rect(screen_rect, colors.scrim);
        }

        // Update live lockout countdown message.
        if let Some(until) = self.lockout_until {
            if now >= until {
                self.lockout_until = None;
                self.error_message = None;
            } else {
                let rem = until.saturating_sub(now);
                let secs = (rem.as_secs() + u64::from(rem.subsec_nanos() > 0)).max(1);
                self.error_message = Some(format!(
                    "Too many attempts. Wait {secs} seconds before trying again."
                ));
                ui.request_repaint_after(Duration::from_secs(1));
            }
        }

        // Top clock and date block.
        let local = timezone.to_local(snapshot.unix_secs);
        let time_str = format_clock_time(local.datetime, appearance.clock_24h);
        let date_str = format!(
            "{}, {} {} {}",
            local.datetime.date.weekday().name(),
            month_name(local.datetime.date.month()),
            local.datetime.date.day(),
            local.datetime.date.year()
        );
        let clock_y = screen_rect.y + (screen_rect.h * 0.12).clamp(24.0, 96.0);
        {
            let mut p = ui.painter();
            let mut big = fonts.page_title;
            big.size = 44.0;
            big.color = colors.on_accent.premultiplied();
            p.text_layout(
                Point::new(screen_rect.x, clock_y),
                &time_str,
                big,
                &crate::config::layout_opts(
                    Some(screen_rect.w),
                    Ellipsis::None,
                    Align::Center,
                    Wrap::None,
                ),
            );
            let mut sub = fonts.emphasis;
            sub.color = colors.on_accent.premultiplied();
            p.text_layout(
                Point::new(screen_rect.x, clock_y + 52.0),
                &date_str,
                sub,
                &crate::config::layout_opts(
                    Some(screen_rect.w),
                    Ellipsis::None,
                    Align::Center,
                    Wrap::None,
                ),
            );
        }

        // Centered auth card.
        let card_w = 380.0f32.min((screen_rect.w - 32.0).max(280.0));
        let card_h = if self.users.len() > 1 { 340.0 } else { 290.0 };
        let card_rect = RectF::new(
            screen_rect.x + (screen_rect.w - card_w) * 0.5,
            (clock_y + 104.0).min(screen_rect.y + screen_rect.h - card_h - 56.0),
            card_w,
            card_h,
        );

        {
            let mut p = ui.painter();
            p.shadow(card_rect, metrics.radius_window, shadow);
            p.fill_round_rect(card_rect, metrics.radius_window, colors.surface);
            p.stroke_round_rect(
                card_rect,
                metrics.radius_window,
                metrics.line,
                colors.line_strong,
            );
        }

        let mut action = None;
        let mut trigger_submit = false;
        let inner = card_rect.inset(metrics.space_4);

        ui.with_rect(inner, StackLayout::column(metrics.space_3), |ui| {
            // User avatar circle and name (or selector when multiple users exist).
            let active = self.users.get(self.selected_user).cloned();
            if let Some(ref u) = active {
                let initials = user_initials(&u.name, &u.full_name);
                let display = if u.full_name.is_empty() {
                    u.name.clone()
                } else {
                    u.full_name.clone()
                };
                let hdr_rect = ui.allocate(Size::new(ui.available_size().w, 56.0));
                {
                    let mut p = ui.painter();
                    let center = Point::new(hdr_rect.x + 28.0, hdr_rect.y + 28.0);
                    p.fill_circle(center, 24.0, colors.accent);
                    let mut init_style = fonts.section_title;
                    init_style.color = colors.on_accent.premultiplied();
                    p.text_layout(
                        Point::new(hdr_rect.x + 4.0, hdr_rect.y + 15.0),
                        &initials,
                        init_style,
                        &crate::config::layout_opts(
                            Some(48.0),
                            Ellipsis::None,
                            Align::Center,
                            Wrap::None,
                        ),
                    );
                    p.text_layout(
                        Point::new(hdr_rect.x + 64.0, hdr_rect.y + 10.0),
                        &display,
                        fonts.section_title,
                        &crate::config::layout_opts(
                            Some((hdr_rect.w - 68.0).max(40.0)),
                            Ellipsis::End,
                            Align::Left,
                            Wrap::None,
                        ),
                    );
                    let role_line = match self.mode {
                        AuthScreenMode::Greeter => format!("@{}", u.name),
                        AuthScreenMode::LockScreen => format!("Locked ({})", u.name),
                    };
                    let mut sub_style = fonts.caption;
                    sub_style.color = colors.text2.premultiplied();
                    p.text_layout(
                        Point::new(hdr_rect.x + 64.0, hdr_rect.y + 34.0),
                        &role_line,
                        sub_style,
                        &crate::config::layout_opts(
                            Some((hdr_rect.w - 68.0).max(40.0)),
                            Ellipsis::End,
                            Align::Left,
                            Wrap::None,
                        ),
                    );
                }
            } else {
                ui.label_styled("No user account found", LabelStyle::SectionTitle);
            }

            // Account switcher chips when greeter has multiple accounts.
            if self.mode == AuthScreenMode::Greeter && self.users.len() > 1 {
                let users_copy = self.users.clone();
                ui.row(|ui| {
                    for (idx, u) in users_copy.iter().enumerate() {
                        let style = if idx == self.selected_user {
                            ButtonStyle::Primary
                        } else {
                            ButtonStyle::Normal
                        };
                        if ui.button_styled(&u.name, style).clicked {
                            self.selected_user = idx;
                            self.clear_password();
                            self.error_message = None;
                        }
                    }
                });
            }

            // Password field (always masked. state scrubbed when cleared).
            let pw_label = "Password";
            let pw_id = ui.make_id(("text_field", pw_label));
            if self.scrub_widget_state {
                ui.state_mut().remove(pw_id);
                self.scrub_widget_state = false;
            }
            if self.focus_password_pending {
                ui.request_focus(pw_id);
                self.focus_password_pending = false;
            }
            let opts = TextFieldOptions::default()
                .placeholder("Enter password")
                .icon("key")
                .password(true);
            ui.text_field_with(pw_label, &mut self.password, &opts);

            if ui.key_pressed(KEY_ENTER) || ui.key_pressed(KEY_KPENTER) {
                trigger_submit = true;
            }

            if let Some(ref err) = self.error_message {
                ui.label_styled(err, LabelStyle::Danger);
            }

            let submit_label = match self.mode {
                AuthScreenMode::Greeter => "Sign in",
                AuthScreenMode::LockScreen => "Unlock",
            };
            if ui.primary_button(submit_label).clicked {
                trigger_submit = true;
            }
        });

        if trigger_submit {
            action = self.submit(backend, now);
            let pw_id = ui.make_id(("text_field", "Password"));
            ui.state_mut().remove(pw_id);
            self.scrub_widget_state = false;
        }

        // Bottom strip: network status (in a high-contrast surface pill) + greeter power buttons.
        let footer_rect = RectF::new(
            screen_rect.x + metrics.space_4,
            screen_rect.y + screen_rect.h - 44.0,
            (screen_rect.w - metrics.space_8).max(200.0),
            36.0,
        );
        let net_label = format!("Network: {}", snapshot.network.summary());
        ui.with_rect(footer_rect, StackLayout::row(metrics.space_3), |ui| {
            let pill_w = (net_label.len() as f32 * 7.2 + 24.0).clamp(140.0, 340.0);
            let pill_rect = ui.allocate(Size::new(pill_w, 28.0));
            {
                let mut p = ui.painter();
                p.fill_round_rect(pill_rect, metrics.radius_control, colors.surface2);
                p.stroke_round_rect(pill_rect, metrics.radius_control, metrics.line, colors.line);
                let mut style = fonts.caption;
                style.color = colors.text.premultiplied();
                p.text_layout(
                    Point::new(pill_rect.x + 10.0, pill_rect.y + 6.0),
                    &net_label,
                    style,
                    &crate::config::layout_opts(
                        Some((pill_rect.w - 20.0).max(40.0)),
                        Ellipsis::End,
                        Align::Left,
                        Wrap::None,
                    ),
                );
            }
            if self.mode == AuthScreenMode::Greeter {
                if ui.button_styled("Restart", ButtonStyle::Normal).clicked {
                    action = Some(AuthScreenAction::Power(PowerAction::Reboot));
                }
                if ui.button_styled("Power off", ButtonStyle::Danger).clicked {
                    action = Some(AuthScreenAction::Power(PowerAction::PowerOff));
                }
            }
        });

        action
    }
}

/// Step index of the first-boot setup assistant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FirstBootStep {
    /// Welcome screen with Ferrite logo.
    Welcome = 0,
    /// Keyboard layout selection.
    Keyboard = 1,
    /// Searchable time zone selection.
    Timezone = 2,
    /// Computer hostname entry.
    Hostname = 3,
    /// Administrator user name and password creation.
    Account = 4,
    /// Theme and accent live preview.
    Appearance = 5,
    /// Summary and finish.
    Summary = 6,
}

impl FirstBootStep {
    /// Step title displayed at the top of the wizard card.
    pub const fn title(self) -> &'static str {
        match self {
            FirstBootStep::Welcome => "Welcome to Ferrite OS",
            FirstBootStep::Keyboard => "Keyboard layout",
            FirstBootStep::Timezone => "Time zone",
            FirstBootStep::Hostname => "Computer name",
            FirstBootStep::Account => "Create administrator account",
            FirstBootStep::Appearance => "Appearance",
            FirstBootStep::Summary => "Ready to finish",
        }
    }

    fn next(self) -> Option<FirstBootStep> {
        match self {
            FirstBootStep::Welcome => Some(FirstBootStep::Keyboard),
            FirstBootStep::Keyboard => Some(FirstBootStep::Timezone),
            FirstBootStep::Timezone => Some(FirstBootStep::Hostname),
            FirstBootStep::Hostname => Some(FirstBootStep::Account),
            FirstBootStep::Account => Some(FirstBootStep::Appearance),
            FirstBootStep::Appearance => Some(FirstBootStep::Summary),
            FirstBootStep::Summary => None,
        }
    }

    fn prev(self) -> Option<FirstBootStep> {
        match self {
            FirstBootStep::Welcome => None,
            FirstBootStep::Keyboard => Some(FirstBootStep::Welcome),
            FirstBootStep::Timezone => Some(FirstBootStep::Keyboard),
            FirstBootStep::Hostname => Some(FirstBootStep::Timezone),
            FirstBootStep::Account => Some(FirstBootStep::Hostname),
            FirstBootStep::Appearance => Some(FirstBootStep::Account),
            FirstBootStep::Summary => Some(FirstBootStep::Appearance),
        }
    }
}

/// Completed output from the first-boot assistant.
#[derive(Clone, Debug, PartialEq)]
pub struct FirstBootComplete {
    /// Newly created administrator account.
    pub user: User,
    /// Configured machine settings.
    pub system: SystemConfig,
    /// Configured initial appearance settings.
    pub appearance: AppearanceConfig,
}

/// Interactive first-boot setup wizard shown when no human user account exists.
pub struct FirstBootWizard {
    step: FirstBootStep,
    keyboard: Layout,
    tz_query: String,
    timezone: String,
    hostname: String,
    full_name: String,
    username: String,
    password: Zeroizing<String>,
    confirm_password: Zeroizing<String>,
    theme: ThemeId,
    accent: Accent,
    error: Option<String>,
    cached_logo: Option<(fe_gfx::Color, fe_gfx::Color, Image)>,
}

impl Default for FirstBootWizard {
    fn default() -> FirstBootWizard {
        FirstBootWizard::new()
    }
}

impl FirstBootWizard {
    /// Creates a wizard starting at the Welcome step.
    pub fn new() -> FirstBootWizard {
        FirstBootWizard {
            step: FirstBootStep::Welcome,
            keyboard: Layout::Us,
            tz_query: String::new(),
            timezone: String::from("UTC"),
            hostname: String::from("ferrite"),
            full_name: String::new(),
            username: String::new(),
            password: Zeroizing::new(String::with_capacity(64)),
            confirm_password: Zeroizing::new(String::with_capacity(64)),
            theme: ThemeId::CoreLight,
            accent: Accent::Enamel,
            error: None,
            cached_logo: None,
        }
    }

    /// Current wizard step.
    pub fn step(&self) -> FirstBootStep {
        self.step
    }

    /// Current validation error, if any.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Selected appearance preview theme and accent.
    pub fn preview_theme(&self) -> (ThemeId, Accent) {
        (self.theme, self.accent)
    }

    /// Moves back one step if possible.
    pub fn go_back(&mut self) -> bool {
        if let Some(prev) = self.step.prev() {
            self.step = prev;
            self.error = None;
            true
        } else {
            false
        }
    }

    /// Validates the current step and advances to the next step if valid.
    pub fn validate_and_advance(&mut self) -> bool {
        if let Err(msg) = self.validate_step() {
            self.error = Some(msg);
            return false;
        }
        self.error = None;
        if let Some(next) = self.step.next() {
            self.step = next;
            true
        } else {
            false
        }
    }

    /// Validates the inputs of the active step.
    pub fn validate_step(&self) -> Result<(), String> {
        match self.step {
            FirstBootStep::Welcome | FirstBootStep::Keyboard | FirstBootStep::Appearance => Ok(()),
            FirstBootStep::Timezone => {
                if TimeZone::find(&self.timezone).is_some() {
                    Ok(())
                } else {
                    Err(String::from("Choose a valid time zone."))
                }
            }
            FirstBootStep::Hostname => {
                if is_valid_hostname(&self.hostname) {
                    Ok(())
                } else {
                    Err(String::from(
                        "Use 1 to 63 letters, digits or hyphens, not starting or ending with a hyphen.",
                    ))
                }
            }
            FirstBootStep::Account => {
                if !self.full_name.is_empty() && !valid_full_name(&self.full_name) {
                    return Err(String::from("Full name contains invalid characters."));
                }
                if !valid_name(&self.username) {
                    return Err(String::from(
                        "User name must start with a lowercase letter and use letters, digits, hyphens or underscores.",
                    ));
                }
                if let Err(e) = check_new_password(self.password.as_bytes()) {
                    return Err(format!("Password is not valid: {e}"));
                }
                if !constant_time_bytes_eq(
                    self.password.as_bytes(),
                    self.confirm_password.as_bytes(),
                ) {
                    return Err(String::from("Passwords do not match."));
                }
                Ok(())
            }
            FirstBootStep::Summary => Ok(()),
        }
    }

    /// Commits the first-boot configuration: creates the admin user, saves `/etc/ferrite.conf`
    /// and user `~/.config/appearance.conf`, and scrubs all password buffers.
    pub fn finish(
        &mut self,
        backend: &mut dyn AuthBackend,
        root_dir: &str,
    ) -> Result<FirstBootComplete, String> {
        // Re-validate all critical inputs before committing.
        if TimeZone::find(&self.timezone).is_none() {
            return Err(String::from("Invalid time zone."));
        }
        if !is_valid_hostname(&self.hostname) {
            return Err(String::from("Invalid computer name."));
        }
        if !self.full_name.is_empty() && !valid_full_name(&self.full_name) {
            return Err(String::from("Full name contains invalid characters."));
        }
        if !valid_name(&self.username) {
            return Err(String::from("Invalid user name."));
        }
        if let Err(e) = check_new_password(self.password.as_bytes()) {
            return Err(format!("Password is not valid: {e}"));
        }
        if !constant_time_bytes_eq(self.password.as_bytes(), self.confirm_password.as_bytes()) {
            return Err(String::from("Passwords do not match."));
        }

        let pw: Secret = Zeroizing::new(self.password.as_bytes().to_vec());
        let user = backend.create_initial_admin(&self.username, &self.full_name, &pw)?;
        drop(pw);
        scrub_password_string(&mut self.password);
        scrub_password_string(&mut self.confirm_password);

        let system = SystemConfig {
            hostname: self.hostname.clone(),
            timezone: self.timezone.clone(),
            keyboard: self.keyboard.name().to_string(),
            theme: self.theme.id().to_string(),
        };
        let _ = system.save_to_root(root_dir);

        let appearance = AppearanceConfig {
            theme: self.theme,
            accent: self.accent,
            ..AppearanceConfig::default()
        };
        let config_dir =
            crate::config::join_under_root(root_dir, &format!("{}/.config", user.home));
        let home_conf = crate::config::join_under_root(
            root_dir,
            &format!("{}/.config/appearance.conf", user.home),
        );
        appearance
            .save_file(&home_conf)
            .map_err(|e| format!("Could not save initial appearance settings ({e:?})."))?;
        // Transfer ownership from root to the newly created user (tolerate EPERM in unprivileged host tests).
        for target in [&config_dir, &home_conf] {
            if let Err(e) = fe_ulib::fs::chown(target, Some(user.uid), Some(user.gid))
                && e != fe_ulib::Errno::EPERM
            {
                return Err(format!("Could not set ownership on {target} ({e:?})."));
            }
        }

        Ok(FirstBootComplete {
            user,
            system,
            appearance,
        })
    }

    /// Programmatically sets account fields (useful for deterministic tests).
    pub fn set_account_fields(&mut self, full_name: &str, username: &str, pw: &str, confirm: &str) {
        self.full_name = full_name.to_string();
        self.username = username.to_string();
        *self.password = pw.to_string();
        *self.confirm_password = confirm.to_string();
    }

    /// Programmatically sets hostname and timezone (useful for deterministic tests).
    pub fn set_system_fields(&mut self, hostname: &str, timezone: &str, keyboard: Layout) {
        self.hostname = hostname.to_string();
        self.timezone = timezone.to_string();
        self.keyboard = keyboard;
    }

    /// Renders the first-boot wizard centered in `screen_rect`.
    pub fn show(
        &mut self,
        ui: &mut Ui<'_>,
        screen_rect: RectF,
        backend: &mut dyn AuthBackend,
        root_dir: &str,
    ) -> Option<FirstBootComplete> {
        let metrics = *ui.metrics();
        let colors = *ui.colors();
        let shadow = ui.theme().shadows.dialog;
        let theme = *ui.theme();

        let card_w = 560.0f32.min((screen_rect.w - 32.0).max(320.0));
        let card_h = 460.0f32.min((screen_rect.h - 32.0).max(320.0));
        let card_rect = RectF::new(
            screen_rect.x + (screen_rect.w - card_w) * 0.5,
            screen_rect.y + (screen_rect.h - card_h) * 0.5,
            card_w,
            card_h,
        );

        {
            let mut p = ui.painter();
            p.fill_rect(screen_rect, colors.scrim);
            p.shadow(card_rect, metrics.radius_window, shadow);
            p.fill_round_rect(card_rect, metrics.radius_window, colors.surface);
            p.stroke_round_rect(
                card_rect,
                metrics.radius_window,
                metrics.line,
                colors.line_strong,
            );
        }

        let mut completed = None;
        let inner = card_rect.inset(metrics.space_4);

        let logo_img = if self.step == FirstBootStep::Welcome {
            let lc = LogoColors::from_theme(&theme);
            let same = self
                .cached_logo
                .as_ref()
                .is_some_and(|(r, w, _)| *r == lc.ring && *w == lc.wire);
            if !same {
                let side = 64i32;
                let mut surf = Surface::new(side, side);
                {
                    let mut c = surf.canvas();
                    draw_logo(
                        &mut c,
                        RectF::new(0.0, 0.0, side as f32, side as f32),
                        LogoStyle::Flat,
                        lc,
                    );
                }
                let mut px = Vec::with_capacity((side * side) as usize);
                for y in 0..side {
                    px.extend_from_slice(&surf.row(y)[..side as usize]);
                }
                if let Ok(img) = Image::from_pixels(side as u32, side as u32, px) {
                    self.cached_logo = Some((lc.ring, lc.wire, img));
                }
            }
            self.cached_logo.as_ref().map(|(_, _, img)| img.clone())
        } else {
            None
        };

        ui.with_rect(inner, StackLayout::column(metrics.space_3), |ui| {
            let step_caption = format!("Step {} of 7", (self.step as u8) + 1);
            ui.label_styled(&step_caption, LabelStyle::Caption);
            ui.label_styled(self.step.title(), LabelStyle::SectionTitle);
            ui.separator();

            match self.step {
                FirstBootStep::Welcome => {
                    if let Some(ref img) = logo_img {
                        let r = ui.allocate(Size::new(64.0, 64.0));
                        let mut p = ui.painter();
                        p.image(r, img);
                    }
                    ui.label("Set up keyboard, time zone, computer name, your administrator account and appearance.");
                }
                FirstBootStep::Keyboard => {
                    ui.label("Choose the keyboard layout attached to this computer.");
                    for chunk in Layout::ALL.chunks(5) {
                        ui.row(|ui| {
                            for &lay in chunk {
                                let st = if lay == self.keyboard {
                                    ButtonStyle::Primary
                                } else {
                                    ButtonStyle::Normal
                                };
                                if ui.button_styled(lay.name(), st).clicked {
                                    self.keyboard = lay;
                                }
                            }
                        });
                    }
                }
                FirstBootStep::Timezone => {
                    ui.search_field(&mut self.tz_query, "Filter time zones");
                    let q = self.tz_query.trim().to_ascii_lowercase();
                    let matches: Vec<&'static str> = fe_util::tz::names()
                        .filter(|n| q.is_empty() || n.to_ascii_lowercase().contains(&q))
                        .take(6)
                        .collect();
                    for tz in matches {
                        let selected = self.timezone == tz;
                        if ui.list_item(tz, Some("clock"), selected).clicked {
                            self.timezone = tz.to_string();
                        }
                    }
                }
                FirstBootStep::Hostname => {
                    ui.label("Name this computer on the local network.");
                    ui.text_field("Computer name", &mut self.hostname);
                }
                FirstBootStep::Account => {
                    ui.text_field("Full name", &mut self.full_name);
                    ui.text_field("User name", &mut self.username);
                    let pw_opts = TextFieldOptions::default()
                        .placeholder("At least 8 characters")
                        .password(true);
                    ui.text_field_with("New password", &mut self.password, &pw_opts);
                    let cf_opts = TextFieldOptions::default()
                        .placeholder("Repeat password")
                        .password(true);
                    ui.text_field_with("Confirm password", &mut self.confirm_password, &cf_opts);
                    let st = strength(&self.password, &self.username);
                    let hint = format!("Password strength: {}", st.label());
                    let style = match st {
                        Strength::TooShort | Strength::Weak => LabelStyle::Danger,
                        Strength::Fair => LabelStyle::Warn,
                        Strength::Good | Strength::Strong => LabelStyle::Ok,
                    };
                    ui.label_styled(&hint, style);
                }
                FirstBootStep::Appearance => {
                    ui.label("Choose a theme and accent color.");
                    ui.row(|ui| {
                        for &tid in ThemeId::ALL.iter().take(3) {
                            let s = if tid == self.theme {
                                ButtonStyle::Primary
                            } else {
                                ButtonStyle::Normal
                            };
                            if ui.button_styled(tid.name(), s).clicked {
                                self.theme = tid;
                            }
                        }
                    });
                    ui.row(|ui| {
                        for &tid in ThemeId::ALL.iter().skip(3) {
                            let s = if tid == self.theme {
                                ButtonStyle::Primary
                            } else {
                                ButtonStyle::Normal
                            };
                            if ui.button_styled(tid.name(), s).clicked {
                                self.theme = tid;
                            }
                        }
                    });
                    ui.row(|ui| {
                        for &acc in &Accent::ALL {
                            let s = if acc == self.accent {
                                ButtonStyle::Primary
                            } else {
                                ButtonStyle::Normal
                            };
                            if ui.button_styled(acc.name(), s).clicked {
                                self.accent = acc;
                            }
                        }
                    });
                }
                FirstBootStep::Summary => {
                    ui.label(&format!("Keyboard: {}", self.keyboard.name()));
                    ui.label(&format!("Time zone: {}", self.timezone));
                    ui.label(&format!("Computer name: {}", self.hostname));
                    ui.label(&format!("Administrator: {}", self.username));
                    ui.label(&format!(
                        "Appearance: {} / {}",
                        self.theme.name(),
                        self.accent.name()
                    ));
                }
            }

            if let Some(ref err) = self.error {
                ui.label_styled(err, LabelStyle::Danger);
            }

            let prev_step = self.step;
            ui.separator();
            ui.row(|ui| {
                if self.step.prev().is_some() && ui.button("Back").clicked {
                    self.go_back();
                }
                if self.step == FirstBootStep::Summary {
                    if ui.primary_button("Finish").clicked {
                        match self.finish(backend, root_dir) {
                            Ok(done) => completed = Some(done),
                            Err(msg) => self.error = Some(msg),
                        }
                    }
                } else if ui.primary_button("Next").clicked {
                    self.validate_and_advance();
                }
            });
            if (prev_step == FirstBootStep::Account && self.step != FirstBootStep::Account)
                || completed.is_some()
            {
                let pw_id = ui.make_id(("text_field", "New password"));
                let cf_id = ui.make_id(("text_field", "Confirm password"));
                ui.state_mut().remove(pw_id);
                ui.state_mut().remove(cf_id);
            }
        });

        completed
    }
}

/// Checks RFC 1123 hostname validity (1..=63 ASCII alphanumerics or hyphens, no leading/trailing hyphen).
pub fn is_valid_hostname(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 63 {
        return false;
    }
    if bytes[0] == b'-' || bytes[bytes.len() - 1] == b'-' {
        return false;
    }
    bytes
        .iter()
        .all(|&b| b.is_ascii_alphanumeric() || b == b'-')
}
