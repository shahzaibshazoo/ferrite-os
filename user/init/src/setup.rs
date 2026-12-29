//! First-boot provisioning (`/boot/setup.conf`), system settings, and clock state.

use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use fe_ulib::io::Read;

use fe_ulib::Errno;
use fe_ulib::fs;
use fe_ulib::time::SystemTime;
use fe_users::{Database, NewUser, UserChange};
use fe_util::config::Config;
use fe_util::tz::TimeZone;

use crate::log::InitLog;
use crate::sys::System;

/// Default hostname applied when omitted from configuration.
pub const DEFAULT_HOSTNAME: &str = "ferrite";
/// Default IANA time zone applied when omitted from configuration.
pub const DEFAULT_TIMEZONE: &str = "UTC";
/// Default keyboard layout applied when omitted from configuration.
pub const DEFAULT_KEYBOARD: &str = "us";
/// Default desktop theme identifier applied when omitted from configuration.
pub const DEFAULT_THEME: &str = "core-light";

/// Valid desktop theme identifiers matching `fe-theme` and `DESIGN.md`.
pub const VALID_THEMES: &[&str] = &[
    "core-light",
    "core-dark",
    "basalt",
    "paper",
    "moss",
    "high-contrast",
];

/// Recognized top-level keys in `/boot/setup.conf`.
pub const SETUP_CONF_KEYS: &[&str] = &[
    "user",
    "password_hash",
    "password",
    "ssh_key",
    "hostname",
    "timezone",
    "keyboard",
    "theme",
];

/// Supported OpenSSH public key algorithm prefixes.
const SSH_KEY_TYPES: &[&str] = &["ssh-ed25519", "ssh-rsa", "ecdsa-sha2-nistp256"];

/// Reserved system account and group names refused in `/boot/setup.conf`.
pub const RESERVED_USERNAMES: &[&str] = &["root", "admin", "video", "gpio"];

const MIN_PASSWORD_CHARS: usize = 8;
const MAX_PASSWORD_BYTES: usize = 512;
const MAX_SSH_KEY_BYTES: usize = 4096;
const MAX_SETUP_CONF_BYTES: usize = 64 * 1024;

/// Path of the first-boot setup file on the boot partition.
pub const SETUP_CONF_PATH: &str = "/boot/setup.conf";
/// Path of the scrubbed setup record kept after first boot.
pub const SETUP_DONE_PATH: &str = "/boot/setup.conf.done";
/// Path of the machine configuration file.
pub const FERRITE_CONF_PATH: &str = "/etc/ferrite.conf";
/// Path where the last known wall-clock timestamp is saved.
pub const CLOCK_FILE_PATH: &str = "/var/lib/clock";

/// Parsed and validated first-boot configuration from `/boot/setup.conf`.
#[derive(Clone, PartialEq, Eq)]
pub struct SetupConf {
    /// Administrator login name (`[a-z][a-z0-9_-]{0,31}`, not `"root"`).
    pub user: String,
    /// Precomputed argon2id PHC hash, when supplied.
    pub password_hash: Option<String>,
    /// Plaintext password bytes, when supplied in hand-authored setup files.
    pub password: Option<Vec<u8>>,
    /// Single-line OpenSSH public key, when supplied.
    pub ssh_key: Option<String>,
    /// Machine hostname.
    pub hostname: String,
    /// IANA time zone name.
    pub timezone: String,
    /// Keyboard layout identifier.
    pub keyboard: String,
    /// Canonical desktop theme identifier.
    pub theme: String,
}

impl core::fmt::Debug for SetupConf {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SetupConf")
            .field("user", &self.user)
            .field(
                "password_hash",
                &self.password_hash.as_ref().map(|_| "<redacted>"),
            )
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("ssh_key", &self.ssh_key)
            .field("hostname", &self.hostname)
            .field("timezone", &self.timezone)
            .field("keyboard", &self.keyboard)
            .field("theme", &self.theme)
            .finish()
    }
}

impl Drop for SetupConf {
    fn drop(&mut self) {
        if let Some(pass) = &mut self.password {
            pass.fill(0);
            pass.clear();
        }
    }
}

/// Validation error returned when parsing `/boot/setup.conf`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetupError {
    /// Configuration field or location that failed validation.
    pub field: String,
    /// Plain-English explanation without secret values.
    pub reason: String,
}

impl SetupError {
    fn new(field: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            reason: reason.into(),
        }
    }
}

impl core::fmt::Display for SetupError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}: {}", self.field, self.reason)
    }
}

impl SetupConf {
    /// Parses and validates `/boot/setup.conf` text in top-level `key = value` format.
    pub fn parse(text: &str) -> core::result::Result<Self, SetupError> {
        let cfg = Config::parse(text);
        if let Some(err) = cfg.errors().first() {
            return Err(SetupError::new(
                format!("setup.conf line {}", err.line),
                err.message,
            ));
        }
        if let Some(section) = cfg.sections().first() {
            return Err(SetupError::new(
                format!("setup.conf [{section}]"),
                "sections are not allowed",
            ));
        }

        let mut seen = BTreeSet::new();
        for (key, _) in cfg.section("").entries() {
            if !SETUP_CONF_KEYS.contains(&key) {
                return Err(SetupError::new(format!("setup.conf {key}"), "unknown key"));
            }
            if !seen.insert(key) {
                return Err(SetupError::new(
                    format!("setup.conf {key}"),
                    "duplicate key",
                ));
            }
        }

        let user = cfg
            .get("user")
            .ok_or_else(|| SetupError::new("setup.conf user", "missing required key"))?
            .to_string();
        let password_hash = cfg.get("password_hash").map(str::to_string);
        let password = cfg.get("password").map(|p| p.as_bytes().to_vec());
        let ssh_key = cfg.get("ssh_key").map(str::to_string);
        let hostname = cfg.str_or("hostname", DEFAULT_HOSTNAME).to_string();
        let timezone = cfg.str_or("timezone", DEFAULT_TIMEZONE).to_string();
        let keyboard = cfg.str_or("keyboard", DEFAULT_KEYBOARD).to_string();
        let raw_theme = cfg.str_or("theme", DEFAULT_THEME);
        let theme = canonical_theme(raw_theme)
            .ok_or_else(|| {
                SetupError::new(
                    "setup.conf theme",
                    "unknown theme, expected one of core-light, core-dark, basalt, paper, moss, high-contrast",
                )
            })?
            .to_string();

        let conf = Self {
            user,
            password_hash,
            password,
            ssh_key,
            hostname,
            timezone,
            keyboard,
            theme,
        };
        conf.validate()?;
        Ok(conf)
    }

    /// Validates all parsed fields against the `DESIGN.md` `/boot/setup.conf` contract.
    pub fn validate(&self) -> core::result::Result<(), SetupError> {
        if !valid_username(&self.user) {
            return Err(SetupError::new(
                "setup.conf user",
                "must match [a-z][a-z0-9_-]{0,31} and cannot be root, admin, or video",
            ));
        }
        if self.password_hash.is_some() && self.password.is_some() {
            return Err(SetupError::new(
                "setup.conf password",
                "cannot set both password and password_hash",
            ));
        }
        if let Some(hash) = &self.password_hash
            && !valid_argon2id_phc(hash)
        {
            return Err(SetupError::new(
                "setup.conf password_hash",
                "invalid argon2id PHC hash",
            ));
        }
        if let Some(pass) = &self.password {
            let text = core::str::from_utf8(pass).map_err(|_| {
                SetupError::new("setup.conf password", "password must be valid UTF-8")
            })?;
            if !valid_plaintext_password(text) {
                return Err(SetupError::new(
                    "setup.conf password",
                    "password must be 8 characters to 512 bytes with no control characters",
                ));
            }
        }
        if let Some(key) = &self.ssh_key
            && !valid_ssh_public_key(key)
        {
            return Err(SetupError::new(
                "setup.conf ssh_key",
                "invalid single-line OpenSSH public key",
            ));
        }
        if self.password_hash.is_none() && self.password.is_none() && self.ssh_key.is_none() {
            return Err(SetupError::new(
                "setup.conf",
                "at least one of password_hash, password or ssh_key is required",
            ));
        }
        if !valid_hostname(&self.hostname) {
            return Err(SetupError::new(
                "setup.conf hostname",
                "must be 1 to 63 ASCII letters, digits or hyphens and cannot start or end with a hyphen",
            ));
        }
        if TimeZone::find(&self.timezone).is_none() {
            return Err(SetupError::new(
                "setup.conf timezone",
                "unknown IANA time zone",
            ));
        }
        if !valid_keyboard(&self.keyboard) {
            return Err(SetupError::new(
                "setup.conf keyboard",
                "must match [a-z][a-z0-9_-]{0,31}",
            ));
        }
        if canonical_theme(&self.theme).is_none() {
            return Err(SetupError::new(
                "setup.conf theme",
                "unknown theme, expected one of core-light, core-dark, basalt, paper, moss, high-contrast",
            ));
        }
        Ok(())
    }

    /// Formats the scrubbed `/boot/setup.conf.done` content with all password fields removed.
    pub fn to_done_string(&self) -> core::result::Result<String, SetupError> {
        let theme = canonical_theme(&self.theme).unwrap_or(DEFAULT_THEME);
        let mut cfg = Config::parse("# Applied on first boot, secrets removed\n");
        let set = |cfg: &mut Config, key: &str, val: &str| {
            cfg.set(key, val)
                .map_err(|e| SetupError::new(format!("setup.conf.done {key}"), e.message))
        };
        set(&mut cfg, "user", &self.user)?;
        if let Some(key) = &self.ssh_key {
            set(&mut cfg, "ssh_key", key.trim())?;
        }
        set(&mut cfg, "hostname", &self.hostname)?;
        set(&mut cfg, "timezone", &self.timezone)?;
        set(&mut cfg, "keyboard", &self.keyboard)?;
        set(&mut cfg, "theme", theme)?;
        Ok(cfg.to_string())
    }
}

/// Active machine settings loaded from `/etc/ferrite.conf`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemSettings {
    /// Applied machine hostname.
    pub hostname: String,
    /// Applied IANA time zone name.
    pub timezone: String,
    /// Applied keyboard layout name.
    pub keyboard: String,
}

impl Default for SystemSettings {
    fn default() -> Self {
        Self {
            hostname: String::from(DEFAULT_HOSTNAME),
            timezone: String::from(DEFAULT_TIMEZONE),
            keyboard: String::from(DEFAULT_KEYBOARD),
        }
    }
}

/// Outcome of inspecting `/boot/setup.conf` on boot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SetupOutcome {
    /// `/boot/setup.conf` was not present.
    NotPresent,
    /// `/boot/setup.conf` was left untouched because `/data` fell back to tmpfs.
    SkippedTmpfs,
    /// `/boot/setup.conf` was applied for the named administrator account.
    Applied {
        /// Created or updated administrator username.
        user: String,
    },
    /// `/boot/setup.conf` was present but invalid or could not be applied.
    Failed(String),
}

/// Checks whether a username matches `fe-users` rules and is not a reserved system name.
pub fn valid_username(name: &str) -> bool {
    !RESERVED_USERNAMES.contains(&name) && fe_users::valid_name(name)
}

/// Checks whether a hostname is a valid RFC 1123 label (1 to 63 ASCII bytes).
pub fn valid_hostname(host: &str) -> bool {
    let bytes = host.as_bytes();
    if bytes.is_empty() || bytes.len() > 63 {
        return false;
    }
    if bytes[0] == b'-' || bytes[bytes.len() - 1] == b'-' {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
}

/// Checks whether a keyboard layout name matches `[a-z][a-z0-9_-]{0,31}`.
pub fn valid_keyboard(layout: &str) -> bool {
    if layout.is_empty() || layout.len() > 32 {
        return false;
    }
    let mut bytes = layout.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_lowercase())
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Normalizes a theme name or id to its canonical `fe-theme` identifier.
pub fn canonical_theme(name: &str) -> Option<&'static str> {
    let norm = |c: char| match c {
        ' ' | '_' => '-',
        c => c.to_ascii_lowercase(),
    };
    VALID_THEMES
        .iter()
        .copied()
        .find(|id| name.trim().chars().map(norm).eq(id.chars().map(norm)))
}

/// Checks plaintext password bounds matching `fe-users`.
pub fn valid_plaintext_password(password: &str) -> bool {
    password.len() <= MAX_PASSWORD_BYTES
        && password.chars().count() >= MIN_PASSWORD_CHARS
        && !password.chars().any(char::is_control)
}

/// Validates an argon2id PHC string using `fe-users` canonical format and cost limits.
pub fn valid_argon2id_phc(text: &str) -> bool {
    fe_users::validate_password_hash(text).is_ok()
}

/// Validates a single-line OpenSSH public key (`<type> <base64> [comment]`).
pub fn valid_ssh_public_key(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_SSH_KEY_BYTES
        || trimmed.chars().any(char::is_control)
    {
        return false;
    }
    let mut parts = trimmed.split_whitespace();
    let (Some(kind), Some(blob)) = (parts.next(), parts.next()) else {
        return false;
    };
    if !SSH_KEY_TYPES.contains(&kind) {
        return false;
    }
    decoded_base64_len(blob, true).is_some_and(|n| n >= 16)
}

fn is_b64_char(b: u8) -> bool {
    b.is_ascii_uppercase() || b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'+' || b == b'/'
}

/// Validates standard base64 text and returns the decoded byte length.
fn decoded_base64_len(text: &str, allow_padding: bool) -> Option<usize> {
    if text.is_empty() {
        return None;
    }
    let bytes = text.as_bytes();
    let pad = if allow_padding {
        let p = bytes.iter().rev().take_while(|&&b| b == b'=').count();
        if p > 2 || (p > 0 && !bytes.len().is_multiple_of(4)) {
            return None;
        }
        p
    } else {
        if bytes.contains(&b'=') {
            return None;
        }
        0
    };
    let data = &bytes[..bytes.len() - pad];
    if data.is_empty() || !data.iter().all(|&b| is_b64_char(b)) {
        return None;
    }
    let rem = data.len() % 4;
    if rem == 1 {
        return None;
    }
    let extra = match rem {
        0 => 0,
        2 => 1,
        3 => 2,
        _ => return None,
    };
    Some((data.len() / 4) * 3 + extra)
}

/// Restores the wall clock from `/var/lib/clock` when the kernel clock is behind.
pub fn restore_clock(sys: &mut dyn System, log: &mut InitLog) -> bool {
    let path = sys.resolve(CLOCK_FILE_PATH);
    let text = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(Errno::ENOENT) => return false,
        Err(e) => {
            log.warn(
                sys.now_monotonic(),
                &format!("Could not read {CLOCK_FILE_PATH}: {e}"),
            );
            return false;
        }
    };
    let Some(saved) = parse_clock_timestamp(&text) else {
        log.warn(
            sys.now_monotonic(),
            &format!("Ignoring invalid timestamp in {CLOCK_FILE_PATH}"),
        );
        return false;
    };
    let current = sys.now_realtime();
    if current.unix_nanos() < saved.unix_nanos() {
        match sys.set_clock(saved) {
            Ok(()) => {
                log.info(
                    sys.now_monotonic(),
                    &format!(
                        "Restored clock from {CLOCK_FILE_PATH} to {}",
                        (saved.unix_nanos() / 1_000_000_000)
                    ),
                );
                return true;
            }
            Err(e) => {
                log.warn(
                    sys.now_monotonic(),
                    &format!("Could not set wall clock: {e}"),
                );
            }
        }
    }
    false
}

/// Saves the current wall clock to `/var/lib/clock` during shutdown.
pub fn save_clock(sys: &dyn System, log: &mut InitLog) {
    let now = sys.now_realtime();
    let secs = now.unix_nanos() / 1_000_000_000;
    if secs <= 0 {
        return;
    }
    let dir = sys.resolve("/var/lib");
    let _ = fs::create_dir_all(&dir);
    let path = sys.resolve(CLOCK_FILE_PATH);
    let body = format!("{secs}\n");
    if let Err(e) = write_atomic(&path, body.as_bytes(), 0o644) {
        log.warn(
            sys.now_monotonic(),
            &format!("Could not save clock to {CLOCK_FILE_PATH}: {e}"),
        );
    } else {
        log.info(
            sys.now_monotonic(),
            &format!("Saved wall clock ({secs}) to {CLOCK_FILE_PATH}"),
        );
    }
}

fn parse_clock_timestamp(text: &str) -> Option<SystemTime> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (secs_str, nanos) = match trimmed.split_once('.') {
        Some((s, frac)) => {
            if frac.is_empty() || frac.len() > 9 || !frac.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let mut padded = String::from(frac);
            while padded.len() < 9 {
                padded.push('0');
            }
            let ns: u32 = padded.parse().ok()?;
            (s, ns)
        }
        None => (trimmed, 0),
    };
    if secs_str.is_empty() || !secs_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let secs: i64 = secs_str.parse().ok()?;
    if secs <= 0 {
        return None;
    }
    Some(SystemTime::from_unix_nanos(
        secs.saturating_mul(1_000_000_000)
            .saturating_add(i64::from(nanos)),
    ))
}

/// Ensures `/etc/passwd`, `/etc/group`, and `/etc/shadow` exist via `fe-users`.
pub fn ensure_user_database(sys: &dyn System, log: &mut InitLog) {
    let db = Database::at(sys.root());
    if let Err(e) = db.init() {
        log.warn(
            sys.now_monotonic(),
            &format!("Could not initialize account database: {e}"),
        );
    }
}

/// Returns true when at least one non-root user account exists in `/etc/passwd`.
pub fn has_non_root_account(root: &str) -> bool {
    let db = Database::at(root);
    match db.users() {
        Ok(users) => users.iter().any(|u| u.uid != 0),
        Err(_) => false,
    }
}

/// Applies `/boot/setup.conf` on first boot when `/data` is a persistent mount,
/// then syncs storage, scrubs secrets into `/boot/setup.conf.done`, syncs again,
/// and removes `/boot/setup.conf` only after `sync()` succeeds.
pub fn apply_setup_conf(
    sys: &mut dyn System,
    persistent_data: bool,
    log: &mut InitLog,
) -> SetupOutcome {
    let setup_path = sys.resolve(SETUP_CONF_PATH);
    let meta = match fs::metadata(&setup_path) {
        Ok(m) => m,
        Err(Errno::ENOENT) => return SetupOutcome::NotPresent,
        Err(e) => {
            let msg = format!("Could not inspect {SETUP_CONF_PATH}: {e}");
            log.warn(sys.now_monotonic(), &msg);
            return SetupOutcome::Failed(msg);
        }
    };
    if !persistent_data {
        log.warn(
            sys.now_monotonic(),
            "Refusing to apply /boot/setup.conf while /data is on tmpfs fallback, leaving /boot/setup.conf untouched",
        );
        return SetupOutcome::SkippedTmpfs;
    }
    if meta.len() > MAX_SETUP_CONF_BYTES as u64 {
        let msg = format!("{SETUP_CONF_PATH} exceeds {MAX_SETUP_CONF_BYTES} bytes");
        log.warn(sys.now_monotonic(), &msg);
        return SetupOutcome::Failed(msg);
    }
    let raw = match read_bounded(&setup_path, MAX_SETUP_CONF_BYTES) {
        Ok(bytes) => bytes,
        Err(ReadBoundedError::TooLarge) => {
            let msg = format!("{SETUP_CONF_PATH} exceeds {MAX_SETUP_CONF_BYTES} bytes");
            log.warn(sys.now_monotonic(), &msg);
            return SetupOutcome::Failed(msg);
        }
        Err(ReadBoundedError::Io(Errno::ENOENT)) => return SetupOutcome::NotPresent,
        Err(ReadBoundedError::Io(e)) => {
            let msg = format!("Could not read {SETUP_CONF_PATH}: {e}");
            log.warn(sys.now_monotonic(), &msg);
            return SetupOutcome::Failed(msg);
        }
    };
    let text = match core::str::from_utf8(&raw) {
        Ok(s) => s,
        Err(_) => {
            let msg = format!("{SETUP_CONF_PATH} is not valid UTF-8");
            log.warn(sys.now_monotonic(), &msg);
            return SetupOutcome::Failed(msg);
        }
    };

    let conf = match SetupConf::parse(text) {
        Ok(c) => c,
        Err(e) => {
            let msg = format!("Invalid {SETUP_CONF_PATH}: {e}");
            log.warn(sys.now_monotonic(), &msg);
            return SetupOutcome::Failed(msg);
        }
    };

    let db = Database::at(sys.root());
    if let Err(e) = db.init() {
        let msg = format!("Could not initialize account database: {e}");
        log.warn(sys.now_monotonic(), &msg);
        return SetupOutcome::Failed(msg);
    }

    let user = match provision_admin_user(&db, &conf) {
        Ok(u) => u,
        Err(msg) => {
            log.warn(sys.now_monotonic(), &msg);
            return SetupOutcome::Failed(msg);
        }
    };

    if let Some(ssh_key) = &conf.ssh_key
        && let Err(msg) = install_ssh_key(sys, &user.home, user.uid, user.gid, ssh_key)
    {
        log.warn(sys.now_monotonic(), &msg);
        return SetupOutcome::Failed(msg);
    }

    if let Err(msg) = write_appearance_theme(sys, &user.home, user.uid, user.gid, &conf.theme) {
        log.warn(sys.now_monotonic(), &msg);
        return SetupOutcome::Failed(msg);
    }

    if let Err(msg) = update_ferrite_conf(sys, &conf.hostname, &conf.timezone, &conf.keyboard) {
        log.warn(sys.now_monotonic(), &msg);
        return SetupOutcome::Failed(msg);
    }

    // Flush persistent account and configuration changes to /data before touching /boot.
    if let Err(e) = sys.sync() {
        let msg = format!(
            "Could not sync storage after applying {SETUP_CONF_PATH}: {e}, leaving {SETUP_CONF_PATH} untouched"
        );
        log.warn(sys.now_monotonic(), &msg);
        return SetupOutcome::Failed(msg);
    }

    let done_text = match conf.to_done_string() {
        Ok(s) => s,
        Err(e) => {
            let msg = format!("Could not format {SETUP_DONE_PATH}: {e}");
            log.warn(sys.now_monotonic(), &msg);
            return SetupOutcome::Failed(msg);
        }
    };

    let done_path = sys.resolve(SETUP_DONE_PATH);
    if let Err(e) = write_atomic(&done_path, done_text.as_bytes(), 0o644) {
        let msg = format!("Could not write {SETUP_DONE_PATH}: {e}");
        log.warn(sys.now_monotonic(), &msg);
        return SetupOutcome::Failed(msg);
    }
    if let Err(e) = sys.sync() {
        let msg = format!(
            "Could not sync storage after writing {SETUP_DONE_PATH}: {e}, leaving {SETUP_CONF_PATH} untouched"
        );
        log.warn(sys.now_monotonic(), &msg);
        return SetupOutcome::Failed(msg);
    }

    if let Err(e) = fs::remove_file(&setup_path) {
        let msg = format!("Could not remove {SETUP_CONF_PATH}: {e}");
        log.warn(sys.now_monotonic(), &msg);
        return SetupOutcome::Failed(msg);
    }
    let _ = sys.sync();

    log.info(
        sys.now_monotonic(),
        &format!(
            "Applied {SETUP_CONF_PATH} for admin user '{}' (host={}, tz={}, kb={}, theme={})",
            conf.user, conf.hostname, conf.timezone, conf.keyboard, conf.theme
        ),
    );
    SetupOutcome::Applied {
        user: conf.user.clone(),
    }
}

fn provision_admin_user(
    db: &Database,
    conf: &SetupConf,
) -> core::result::Result<fe_users::User, String> {
    let existing = db
        .user(&conf.user)
        .map_err(|e| format!("Failed reading account '{}': {e}", conf.user))?;

    if let Some(existing_user) = existing {
        let add_admin = ["admin", "gpio"];
        db.update_user(
            &conf.user,
            &UserChange {
                add_groups: &add_admin,
                ..UserChange::default()
            },
        )
        .map_err(|e| format!("Failed adding '{}' to admin group: {e}", conf.user))?;
        if let Some(hash) = &conf.password_hash {
            db.set_password_hash(&conf.user, hash)
                .map_err(|e| format!("Failed setting password hash for '{}': {e}", conf.user))?;
        } else if let Some(pass) = &conf.password {
            db.set_password(&conf.user, pass)
                .map_err(|e| format!("Failed setting password for '{}': {e}", conf.user))?;
        }
        Ok(existing_user)
    } else {
        let mut req = NewUser::new(&conf.user);
        req.admin = true;
        req.groups = &["gpio"];
        req.create_home = true;
        let added = if let Some(hash) = &conf.password_hash {
            db.add_user_with_hash(&req, hash)
                .map_err(|e| format!("Failed creating admin user '{}': {e}", conf.user))?
        } else {
            req.password = conf.password.as_deref();
            db.add_user(&req)
                .map_err(|e| format!("Failed creating admin user '{}': {e}", conf.user))?
        };
        Ok(added.user)
    }
}

fn install_ssh_key(
    sys: &dyn System,
    home: &str,
    uid: u32,
    gid: u32,
    ssh_key: &str,
) -> core::result::Result<(), String> {
    let trimmed = ssh_key.trim();
    let home_host = sys.resolve(home);
    let _ = fs::create_dir_all(&home_host);
    let ssh_dir = format!("{home_host}/.ssh");
    fs::create_dir_all(&ssh_dir).map_err(|e| format!("Could not create {home}/.ssh: {e}"))?;
    let _ = fs::set_permissions(&ssh_dir, fs::Permissions::from_mode(0o700));
    let _ = fs::chown(&ssh_dir, Some(uid), Some(gid));

    let auth_path = format!("{ssh_dir}/authorized_keys");
    let mut existing = match fs::read_to_string(&auth_path) {
        Ok(s) => s,
        Err(Errno::ENOENT) => String::new(),
        Err(e) => return Err(format!("Could not read {home}/.ssh/authorized_keys: {e}")),
    };
    if !existing.lines().any(|line| line.trim() == trimmed) {
        if !existing.is_empty() && !existing.ends_with('\n') {
            existing.push('\n');
        }
        existing.push_str(trimmed);
        existing.push('\n');
    }
    write_atomic(&auth_path, existing.as_bytes(), 0o600)
        .map_err(|e| format!("Could not write {home}/.ssh/authorized_keys: {e}"))?;
    let _ = fs::chown(&auth_path, Some(uid), Some(gid));
    Ok(())
}

fn write_appearance_theme(
    sys: &dyn System,
    home: &str,
    uid: u32,
    gid: u32,
    theme: &str,
) -> core::result::Result<(), String> {
    let canonical = canonical_theme(theme).unwrap_or(DEFAULT_THEME);
    let config_dir = sys.resolve(&format!("{home}/.config"));
    fs::create_dir_all(&config_dir).map_err(|e| format!("Could not create {home}/.config: {e}"))?;
    let _ = fs::chown(&config_dir, Some(uid), Some(gid));

    let appearance_path = format!("{config_dir}/appearance.conf");
    let existing = match fs::read_to_string(&appearance_path) {
        Ok(s) => s,
        Err(Errno::ENOENT) => String::from("# Ferrite desktop appearance settings\n"),
        Err(e) => return Err(format!("Could not read appearance.conf: {e}")),
    };
    let mut cfg = Config::parse(&existing);
    cfg.set("theme", canonical)
        .map_err(|e| format!("Could not set theme in appearance.conf: {}", e.message))?;
    write_atomic(&appearance_path, cfg.to_string().as_bytes(), 0o644)
        .map_err(|e| format!("Could not write appearance.conf: {e}"))?;
    let _ = fs::chown(&appearance_path, Some(uid), Some(gid));
    Ok(())
}

/// Updates `hostname`, `timezone`, and `keyboard` in `/etc/ferrite.conf`, preserving other entries.
pub fn update_ferrite_conf(
    sys: &dyn System,
    hostname: &str,
    timezone: &str,
    keyboard: &str,
) -> core::result::Result<(), String> {
    let etc_dir = sys.resolve("/etc");
    let _ = fs::create_dir_all(&etc_dir);
    let conf_path = sys.resolve(FERRITE_CONF_PATH);
    let existing = match fs::read_to_string(&conf_path) {
        Ok(s) => s,
        Err(Errno::ENOENT) => String::from("# Ferrite OS system configuration\n"),
        Err(e) => return Err(format!("Could not read {FERRITE_CONF_PATH}: {e}")),
    };
    let mut cfg = Config::parse(&existing);
    cfg.set("hostname", hostname).map_err(|e| {
        format!(
            "Could not update hostname in {FERRITE_CONF_PATH}: {}",
            e.message
        )
    })?;
    cfg.set("timezone", timezone).map_err(|e| {
        format!(
            "Could not update timezone in {FERRITE_CONF_PATH}: {}",
            e.message
        )
    })?;
    cfg.set("keyboard", keyboard).map_err(|e| {
        format!(
            "Could not update keyboard in {FERRITE_CONF_PATH}: {}",
            e.message
        )
    })?;
    write_atomic(&conf_path, cfg.to_string().as_bytes(), 0o644)
        .map_err(|e| format!("Could not write {FERRITE_CONF_PATH}: {e}"))?;
    Ok(())
}

/// Reads `/etc/ferrite.conf` and applies hostname, timezone, and keyboard settings.
pub fn apply_system_settings(sys: &mut dyn System, log: &mut InitLog) -> SystemSettings {
    let conf_path = sys.resolve(FERRITE_CONF_PATH);
    let text = match fs::read_to_string(&conf_path) {
        Ok(s) => s,
        Err(Errno::ENOENT) => String::new(),
        Err(e) => {
            log.warn(
                sys.now_monotonic(),
                &format!("Could not read {FERRITE_CONF_PATH}: {e}"),
            );
            String::new()
        }
    };
    let cfg = Config::parse(&text);
    for err in cfg.errors() {
        log.warn(
            sys.now_monotonic(),
            &format!("{FERRITE_CONF_PATH} line {}: {}", err.line, err.message),
        );
    }

    let hostname = match cfg.get("hostname") {
        Some(h) if valid_hostname(h) => String::from(h),
        Some(bad) => {
            log.warn(
                sys.now_monotonic(),
                &format!("Ignoring invalid hostname '{bad}', using '{DEFAULT_HOSTNAME}'"),
            );
            String::from(DEFAULT_HOSTNAME)
        }
        None => String::from(DEFAULT_HOSTNAME),
    };

    let timezone = match cfg.get("timezone") {
        Some(tz) if TimeZone::find(tz).is_some() => String::from(tz),
        Some(bad) => {
            log.warn(
                sys.now_monotonic(),
                &format!("Ignoring unknown timezone '{bad}', using '{DEFAULT_TIMEZONE}'"),
            );
            String::from(DEFAULT_TIMEZONE)
        }
        None => String::from(DEFAULT_TIMEZONE),
    };

    let keyboard = match cfg.get("keyboard") {
        Some(kb) if valid_keyboard(kb) => String::from(kb),
        Some(bad) => {
            log.warn(
                sys.now_monotonic(),
                &format!("Ignoring invalid keyboard '{bad}', using '{DEFAULT_KEYBOARD}'"),
            );
            String::from(DEFAULT_KEYBOARD)
        }
        None => String::from(DEFAULT_KEYBOARD),
    };

    if let Err(e) = sys.set_hostname(&hostname) {
        log.warn(
            sys.now_monotonic(),
            &format!("Could not set hostname '{hostname}': {e}"),
        );
    }
    sys.set_env("TZ", &timezone);
    sys.set_env("FERRITE_KEYBOARD", &keyboard);

    log.info(
        sys.now_monotonic(),
        &format!("Applied system settings (hostname={hostname}, timezone={timezone}, keyboard={keyboard})"),
    );

    SystemSettings {
        hostname,
        timezone,
        keyboard,
    }
}

/// Atomically writes `data` to `path` with the given permission mode via
/// temporary sibling file, `sync_all`, atomic `rename`, and parent directory sync.
pub enum ReadBoundedError {
    TooLarge,
    Io(Errno),
}

fn read_bounded(path: &str, max_bytes: usize) -> core::result::Result<Vec<u8>, ReadBoundedError> {
    let mut file = fs::File::open(path).map_err(ReadBoundedError::Io)?;
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = file.read(&mut buf).map_err(ReadBoundedError::Io)?;
        if n == 0 {
            break;
        }
        if out.len().saturating_add(n) > max_bytes {
            return Err(ReadBoundedError::TooLarge);
        }
        out.extend_from_slice(&buf[..n]);
    }
    Ok(out)
}

pub(crate) fn write_atomic(path: &str, data: &[u8], mode: u32) -> fe_ulib::Result<()> {
    fs::write_atomic_mode(path, data, mode)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::mock::MockSystem;
    use fe_users::PasswordState;

    const SAMPLE_SSH_KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMockKeyDataForInitTestingOnly0123456789ab test@ferrite";

    fn generate_real_argon2id_hash(root: &str, password: &[u8]) -> String {
        let db = Database::at(root);
        db.init().unwrap();
        let mut req = NewUser::new("helper");
        req.create_home = false;
        req.password = Some(password);
        db.add_user(&req).unwrap();
        let shadow = fs::read_to_string(&format!("{root}/etc/shadow")).unwrap();
        shadow
            .lines()
            .find_map(|line| {
                let mut parts = line.split(':');
                let name = parts.next()?;
                let hash = parts.next()?;
                (name == "helper").then(|| String::from(hash))
            })
            .unwrap()
    }

    #[test]
    fn applies_setup_conf_with_password_hash_and_scrubs_secrets() {
        let helper_sys = MockSystem::new("setup_hash_gen");
        let hash = generate_real_argon2id_hash(helper_sys.root(), b"correct horse battery");

        let mut sys = MockSystem::new("setup_hash_apply");
        let mut log = InitLog::new(false);
        fs::create_dir_all(&sys.resolve("/boot")).unwrap();
        fs::create_dir_all(&sys.resolve("/etc")).unwrap();
        fs::create_dir_all(&sys.resolve("/home")).unwrap();

        let conf_text = format!(
            "user = alice\n\
             password_hash = {hash}\n\
             ssh_key = {SAMPLE_SSH_KEY}\n\
             hostname = pi-lab\n\
             timezone = Europe/Berlin\n\
             keyboard = de\n\
             theme = core-dark\n"
        );
        fs::write(&sys.resolve(SETUP_CONF_PATH), &conf_text).unwrap();

        let outcome = apply_setup_conf(&mut sys, true, &mut log);
        assert_eq!(
            outcome,
            SetupOutcome::Applied {
                user: String::from("alice")
            }
        );

        // User exists, is admin, and authenticates with the hashed password.
        let db = Database::at(sys.root());
        let user = db.user("alice").unwrap().expect("alice created");
        assert!(db.is_admin(&user).unwrap());
        assert_eq!(db.password_state("alice").unwrap(), PasswordState::Set);
        assert!(
            db.authenticate("alice", b"correct horse battery")
                .unwrap()
                .is_some()
        );
        assert!(
            db.authenticate("alice", b"wrong password")
                .unwrap()
                .is_none()
        );
        assert!(has_non_root_account(sys.root()));

        // /etc/shadow keeps 0600 permissions.
        let shadow_meta = fs::metadata(&sys.resolve("/etc/shadow")).unwrap();
        assert_eq!(shadow_meta.mode() & 0o777, 0o600);

        // SSH key and appearance theme installed.
        let auth_keys =
            fs::read_to_string(&sys.resolve("/home/alice/.ssh/authorized_keys")).unwrap();
        assert!(auth_keys.contains(SAMPLE_SSH_KEY));
        let appearance =
            fs::read_to_string(&sys.resolve("/home/alice/.config/appearance.conf")).unwrap();
        assert_eq!(Config::parse(&appearance).get("theme"), Some("core-dark"));

        // setup.conf removed and setup.conf.done has no secrets.
        assert!(!fs::exists(&sys.resolve(SETUP_CONF_PATH)));
        let done = fs::read_to_string(&sys.resolve(SETUP_DONE_PATH)).unwrap();
        assert!(!done.contains("password_hash"));
        assert!(!done.contains(&hash));
        let done_cfg = Config::parse(&done);
        assert_eq!(done_cfg.get("user"), Some("alice"));
        assert_eq!(done_cfg.get("hostname"), Some("pi-lab"));
        assert_eq!(done_cfg.get("timezone"), Some("Europe/Berlin"));
        assert_eq!(done_cfg.get("keyboard"), Some("de"));
        assert_eq!(done_cfg.get("theme"), Some("core-dark"));
        assert_eq!(done_cfg.get("ssh_key"), Some(SAMPLE_SSH_KEY));
        assert!(sys.sync_count >= 2);

        // Applying /etc/ferrite.conf pushes hostname, timezone, and keyboard.
        let settings = apply_system_settings(&mut sys, &mut log);
        assert_eq!(settings.hostname, "pi-lab");
        assert_eq!(settings.timezone, "Europe/Berlin");
        assert_eq!(settings.keyboard, "de");
        assert_eq!(sys.hostnames.last().map(String::as_str), Some("pi-lab"));
        assert_eq!(
            sys.env_vars.get("TZ").map(String::as_str),
            Some("Europe/Berlin")
        );
        assert_eq!(
            sys.env_vars.get("FERRITE_KEYBOARD").map(String::as_str),
            Some("de")
        );
    }

    #[test]
    fn applies_setup_conf_with_plaintext_password_and_defaults() {
        let mut sys = MockSystem::new("setup_plain");
        let mut log = InitLog::new(false);
        fs::create_dir_all(&sys.resolve("/boot")).unwrap();
        fs::create_dir_all(&sys.resolve("/etc")).unwrap();
        fs::create_dir_all(&sys.resolve("/home")).unwrap();

        fs::write(
            &sys.resolve(SETUP_CONF_PATH),
            "user = bob\npassword = super-secret-pass\n",
        )
        .unwrap();

        let outcome = apply_setup_conf(&mut sys, true, &mut log);
        assert_eq!(
            outcome,
            SetupOutcome::Applied {
                user: String::from("bob")
            }
        );

        let db = Database::at(sys.root());
        assert!(
            db.authenticate("bob", b"super-secret-pass")
                .unwrap()
                .is_some()
        );
        let done = fs::read_to_string(&sys.resolve(SETUP_DONE_PATH)).unwrap();
        assert!(!done.contains("super-secret-pass"));
        assert!(!done.contains("password"));
        let done_cfg = Config::parse(&done);
        assert_eq!(done_cfg.get("hostname"), Some(DEFAULT_HOSTNAME));
        assert_eq!(done_cfg.get("timezone"), Some(DEFAULT_TIMEZONE));
        assert_eq!(done_cfg.get("keyboard"), Some(DEFAULT_KEYBOARD));
        assert_eq!(done_cfg.get("theme"), Some(DEFAULT_THEME));
    }

    #[test]
    fn applies_setup_conf_with_ssh_key_only() {
        let mut sys = MockSystem::new("setup_ssh_only");
        let mut log = InitLog::new(false);
        fs::create_dir_all(&sys.resolve("/boot")).unwrap();
        fs::create_dir_all(&sys.resolve("/etc")).unwrap();
        fs::create_dir_all(&sys.resolve("/home")).unwrap();

        let text = format!("user = carol\nssh_key = {SAMPLE_SSH_KEY}\ntheme = High Contrast\n");
        fs::write(&sys.resolve(SETUP_CONF_PATH), &text).unwrap();

        assert_eq!(
            apply_setup_conf(&mut sys, true, &mut log),
            SetupOutcome::Applied {
                user: String::from("carol")
            }
        );
        let db = Database::at(sys.root());
        assert_eq!(db.password_state("carol").unwrap(), PasswordState::Locked);
        assert!(db.authenticate("carol", b"anything").unwrap().is_none());
        let appearance =
            fs::read_to_string(&sys.resolve("/home/carol/.config/appearance.conf")).unwrap();
        assert_eq!(
            Config::parse(&appearance).get("theme"),
            Some("high-contrast")
        );
    }

    #[test]
    fn rejects_invalid_setup_conf_variants() {
        let cases = [
            "password = longenough\n",
            "user = root\npassword = longenough\n",
            "user = alice\n",
            "user = alice\npassword = short\n",
            "user = alice\npassword = longenough\npassword_hash = $argon2id$v=19$m=19456,t=2,p=1$YWJjZGVmZ2g$YWJjZGVmZ2hpamtsbW5vcA\n",
            "user = alice\npassword_hash = $argon2id$v=19$m=999999,t=2,p=1$YWJjZGVmZ2g$YWJjZGVmZ2hpamtsbW5vcA\n",
            "user = alice\nssh_key = not-a-key\n",
            "user = alice\npassword = longenough\nhostname = -bad-\n",
            "user = alice\npassword = longenough\ntimezone = Mars/Olympus\n",
            "user = alice\npassword = longenough\nkeyboard = US!\n",
            "user = alice\npassword = longenough\ntheme = neon-glow\n",
            "user = alice\npassword = longenough\nunknown = 1\n",
            "user = alice\nuser = bob\npassword = longenough\n",
            "[section]\nuser = alice\npassword = longenough\n",
        ];
        for (idx, text) in cases.iter().enumerate() {
            assert!(
                SetupConf::parse(text).is_err(),
                "case {idx} should fail: {text}"
            );
        }
    }

    #[test]
    fn rejects_reserved_group_usernames_and_noncanonical_argon2id_hashes() {
        let helper = MockSystem::new("setup_noncanon_hash");
        let valid_hash = generate_real_argon2id_hash(helper.root(), b"valid-passphrase");
        // Corrupt the last base64 character so trailing unused bits are non-zero.
        let mut bad_last_chars = valid_hash.clone();
        let last = bad_last_chars.pop().unwrap();
        let corrupted = if last == 'A' { 'B' } else { 'Z' };
        bad_last_chars.push(corrupted);
        assert!(
            fe_users::validate_password_hash(&bad_last_chars).is_err(),
            "corrupted hash should be rejected by fe-users"
        );

        let bad_cases = [
            "user = root\npassword = longenough\n".to_string(),
            "user = admin\npassword = longenough\n".to_string(),
            "user = video\npassword = longenough\n".to_string(),
            // Memory cost below fe-users minimum (8192 KiB).
            "user = alice\npassword_hash = $argon2id$v=19$m=4096,t=2,p=1$YWJjZGVmZ2hpamts$YWJjZGVmZ2hpamtsbW5vcHFyc3R1dnd4\n".to_string(),
            // Time cost below fe-users minimum (2 passes).
            "user = alice\npassword_hash = $argon2id$v=19$m=19456,t=1,p=1$YWJjZGVmZ2hpamts$YWJjZGVmZ2hpamtsbW5vcHFyc3R1dnd4\n".to_string(),
            // Non-zero trailing base64 bits on the hash tail.
            format!("user = alice\npassword_hash = {bad_last_chars}\n"),
        ];
        for (idx, text) in bad_cases.iter().enumerate() {
            assert!(
                SetupConf::parse(text).is_err(),
                "reserved/hash case {idx} should fail: {text}"
            );
        }
    }

    #[test]
    fn skips_setup_conf_when_data_is_not_persistent() {
        let helper = MockSystem::new("setup_tmpfs_hash");
        let hash = generate_real_argon2id_hash(helper.root(), b"tmpfs-skip-pass");

        let mut sys = MockSystem::new("setup_tmpfs_unit");
        let mut log = InitLog::new(false);
        fs::create_dir_all(&sys.resolve("/boot")).unwrap();
        fs::create_dir_all(&sys.resolve("/etc")).unwrap();
        fs::create_dir_all(&sys.resolve("/home")).unwrap();

        let conf_text = format!("user = alice\npassword_hash = {hash}\n");
        fs::write(&sys.resolve(SETUP_CONF_PATH), &conf_text).unwrap();

        let outcome = apply_setup_conf(&mut sys, false, &mut log);
        assert_eq!(outcome, SetupOutcome::SkippedTmpfs);
        assert!(fs::exists(&sys.resolve(SETUP_CONF_PATH)));
        assert!(!fs::exists(&sys.resolve(SETUP_DONE_PATH)));
        assert!(!has_non_root_account(sys.root()));
    }

    #[test]
    fn preserves_setup_conf_when_sync_fails() {
        let helper = MockSystem::new("setup_sync_fail_hash");
        let hash = generate_real_argon2id_hash(helper.root(), b"sync-failure-pass");

        let mut sys = MockSystem::new("setup_sync_fail");
        let mut log = InitLog::new(false);
        sys.fail_sync = Some(Errno::EIO);
        fs::create_dir_all(&sys.resolve("/boot")).unwrap();
        fs::create_dir_all(&sys.resolve("/etc")).unwrap();
        fs::create_dir_all(&sys.resolve("/home")).unwrap();

        let conf_text = format!("user = alice\npassword_hash = {hash}\n");
        fs::write(&sys.resolve(SETUP_CONF_PATH), &conf_text).unwrap();

        let outcome = apply_setup_conf(&mut sys, true, &mut log);
        assert!(
            matches!(outcome, SetupOutcome::Failed(_)),
            "expected Failed when sync returns EIO, got {outcome:?}"
        );
        assert!(
            fs::exists(&sys.resolve(SETUP_CONF_PATH)),
            "/boot/setup.conf must remain untouched when sync() fails"
        );
    }

    #[test]
    fn repairs_existing_root_owned_home_during_first_boot_setup() {
        let helper = MockSystem::new("setup_home_repair_hash");
        let hash = generate_real_argon2id_hash(helper.root(), b"repair-home-pass");

        let mut sys = MockSystem::new("setup_home_repair");
        let mut log = InitLog::new(false);
        fs::create_dir_all(&sys.resolve("/boot")).unwrap();
        fs::create_dir_all(&sys.resolve("/etc")).unwrap();
        fs::create_dir_all(&sys.resolve("/home/alice")).unwrap();
        fs::set_permissions(
            &sys.resolve("/home/alice"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        fs::write(&sys.resolve("/home/alice/existing.txt"), "keep-me\n").unwrap();

        fs::write(
            &sys.resolve(SETUP_CONF_PATH),
            format!("user = alice\npassword_hash = {hash}\n"),
        )
        .unwrap();

        let outcome = apply_setup_conf(&mut sys, true, &mut log);
        assert_eq!(
            outcome,
            SetupOutcome::Applied {
                user: String::from("alice")
            }
        );

        let db = Database::at(sys.root());
        let user = db.user("alice").unwrap().expect("alice created");
        assert!(
            db.authenticate("alice", b"repair-home-pass")
                .unwrap()
                .is_some()
        );
        let home_meta = fs::metadata(&sys.resolve("/home/alice")).unwrap();
        assert_eq!(home_meta.mode() & 0o777, 0o700);
        if fe_ulib::process::getuid() == 0 {
            assert_eq!(home_meta.uid(), user.uid);
            assert_eq!(home_meta.gid(), user.gid);
        }
        assert_eq!(
            fs::read_to_string(&sys.resolve("/home/alice/existing.txt")).unwrap(),
            "keep-me\n"
        );
    }

    #[test]
    fn restores_and_saves_wall_clock() {
        let mut sys = MockSystem::new("setup_clock");
        let mut log = InitLog::new(false);
        fs::create_dir_all(&sys.resolve("/var/lib")).unwrap();
        fs::write(&sys.resolve(CLOCK_FILE_PATH), "1735689600\n").unwrap();

        // System clock starts at epoch 0 -> restores to saved time.
        sys.realtime = SystemTime::from_unix_nanos(100 * 1_000_000_000);
        assert!(restore_clock(&mut sys, &mut log));
        assert_eq!(
            (sys.now_realtime().unix_nanos() / 1_000_000_000),
            1_735_689_600
        );

        // If clock is already ahead, do not step backward.
        sys.realtime = SystemTime::from_unix_nanos(1_800_000_000 * 1_000_000_000);
        assert!(!restore_clock(&mut sys, &mut log));
        assert_eq!(
            (sys.now_realtime().unix_nanos() / 1_000_000_000),
            1_800_000_000
        );

        // Save clock writes updated timestamp.
        save_clock(&sys, &mut log);
        let saved = fs::read_to_string(&sys.resolve(CLOCK_FILE_PATH)).unwrap();
        assert_eq!(saved.trim(), "1800000000");
    }

    #[test]
    fn oversized_setup_conf_is_rejected_and_tmpfs_skips_before_reading() {
        let mut sys = MockSystem::new("setup_oversized");
        let mut log = InitLog::new(false);
        let big = alloc::vec![b'a'; MAX_SETUP_CONF_BYTES + 128];
        fs::write(&sys.resolve(SETUP_CONF_PATH), &big).unwrap();

        // Tmpfs fallback skips before size check or reading into RAM.
        let skipped = apply_setup_conf(&mut sys, false, &mut log);
        assert_eq!(skipped, SetupOutcome::SkippedTmpfs);
        assert!(fs::metadata(&sys.resolve(SETUP_CONF_PATH)).is_ok());

        // Persistent data rejects oversized file cleanly without removing it.
        let failed = apply_setup_conf(&mut sys, true, &mut log);
        assert!(matches!(failed, SetupOutcome::Failed(_)));
        assert!(fs::metadata(&sys.resolve(SETUP_CONF_PATH)).is_ok());
    }

    #[test]
    fn setup_conf_rejects_unsupported_ssh_key_types() {
        let err = SetupConf::parse(
            "user = alice\nssh_key = ecdsa-sha2-nistp384 AAAAE2VjZHNhLXNoYTItbmlzdHAzODQAAAAIbmlzdHAzODQ=\n",
        )
        .unwrap_err();
        assert_eq!(err.field, "setup.conf ssh_key");
    }
}
