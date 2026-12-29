//! Shared error, disk image configuration and `/boot/setup.conf` contract types.
//!
//! [`SetupConf`] defines the exact key-value contract written to `/boot/setup.conf`
//! by `xtask image` and consumed on first boot by `user/init`.

use std::collections::BTreeSet;
use std::error::Error;
use std::fmt;
use std::path::PathBuf;

use fe_util::args::ArgError;
use fe_util::config::Config;
use fe_util::tz::TimeZone;

use crate::paths::{
    BOOT_PARTITION_SIZE_BYTES, DEFAULT_DISK_SIZE_BYTES, MIN_BOOT_SIZE_BYTES, PARTITION_ALIGNMENT,
    SECTOR_SIZE, WorkspacePaths,
};

/// Process exit code for success (including `--help` and `--version`).
pub const EXIT_OK: i32 = 0;

/// Process exit code for runtime, configuration or unimplemented command errors.
pub const EXIT_FAILURE: i32 = 1;

/// Process exit code for invalid command line arguments or unknown subcommands.
pub const EXIT_USAGE: i32 = 2;

/// Default hostname applied when `hostname` is omitted from `/boot/setup.conf`.
pub const DEFAULT_HOSTNAME: &str = "ferrite";

/// Default IANA time zone when `timezone` is omitted from `/boot/setup.conf`.
pub const DEFAULT_TIMEZONE: &str = "UTC";

/// Default keyboard layout when `keyboard` is omitted from `/boot/setup.conf`.
pub const DEFAULT_KEYBOARD: &str = "us";

/// Default theme identifier when `theme` is omitted from `/boot/setup.conf`.
pub const DEFAULT_THEME: &str = "core-light";

/// Valid theme identifiers matching `fe-theme`.
pub const VALID_THEMES: &[&str] = &[
    "core-light",
    "core-dark",
    "basalt",
    "paper",
    "moss",
    "high-contrast",
];

/// Built-in user and system group names created by `fe_users::Database::init`.
///
/// These names cannot be used for the initial administrator account because
/// `Database::add_user` creates a primary group matching the username and
/// fails with `Exists` on any pre-existing system user or group.
pub const RESERVED_USERNAMES: &[&str] = &["root", "admin", "video", "gpio"];

/// Recognized keys in `/boot/setup.conf`.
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

/// Supported OpenSSH public key algorithm prefixes matching `fe-ssh`.
const SSH_KEY_TYPES: &[&str] = &["ssh-ed25519", "ecdsa-sha2-nistp256", "ssh-rsa"];

/// RSA public key modulus bit length bounds matching `fe-ssh`.
const RSA_MIN_BITS: usize = 2048;
const RSA_MAX_BITS: usize = 8192;

/// Prime field modulus `p` for NIST P-256 in big-endian byte order.
const P256_FIELD_PRIME: [u8; 32] = [
    0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
];

/// Minimum plaintext password length in characters (matches `fe-users`).
const MIN_PASSWORD_CHARS: usize = 8;

/// Maximum plaintext password length in bytes (matches `fe-users`).
const MAX_PASSWORD_BYTES: usize = 512;

/// Argon2id parameter bounds matching `fe-users`.
const MAX_ARGON2_MEMORY_KIB: u32 = 64 * 1024;
const MAX_ARGON2_PASSES: u32 = 8;
const MAX_ARGON2_LANES: u32 = 4;
const MAX_ARGON2_FIELD_LEN: usize = 128;
const MIN_ARGON2_SALT_BYTES: usize = 8;
const MIN_ARGON2_HASH_BYTES: usize = 16;
const MAX_ARGON2_RAW_BYTES: usize = 64;

/// Maximum accepted length of a single OpenSSH public key line.
const MAX_SSH_KEY_BYTES: usize = 4096;

/// Minimum ext2 data partition headroom required alongside boot and alignment.
const MIN_DATA_PARTITION_BYTES: u64 = 64 * 1024 * 1024;

/// Shared error type returned across all `xtask` modules.
#[derive(Debug)]
pub enum XtaskError {
    /// Help or version text printed to stdout with exit code 0.
    Help(String),
    /// Invalid command line usage (exit code 2).
    Usage(String),
    /// Command stub not yet implemented (exit code 1).
    NotImplemented {
        /// Subcommand name.
        command: &'static str,
        /// Short plain-English explanation.
        detail: &'static str,
    },
    /// Configuration or validation failure (exit code 1).
    Config {
        /// Field or key name.
        field: String,
        /// Plain-English explanation.
        reason: String,
    },
    /// Host file system or I/O failure (exit code 1).
    Io {
        /// File path or operation subject.
        subject: String,
        /// Underlying OS error.
        source: std::io::Error,
    },
    /// Child process or external tool failure (exit code 1).
    Process {
        /// Program name.
        program: String,
        /// Failure summary.
        reason: String,
    },
    /// General runtime error (exit code 1).
    Message {
        /// Subject of the error.
        subject: String,
        /// Plain-English explanation.
        reason: String,
    },
}

impl XtaskError {
    /// Returns the process exit code matching `DESIGN.md` section 6.
    pub fn exit_code(&self) -> i32 {
        match self {
            XtaskError::Help(_) => EXIT_OK,
            XtaskError::Usage(_) => EXIT_USAGE,
            XtaskError::NotImplemented { .. }
            | XtaskError::Config { .. }
            | XtaskError::Io { .. }
            | XtaskError::Process { .. }
            | XtaskError::Message { .. } => EXIT_FAILURE,
        }
    }

    /// Constructs a configuration validation error.
    pub fn config(field: impl Into<String>, reason: impl Into<String>) -> Self {
        Self::Config {
            field: field.into(),
            reason: reason.into(),
        }
    }

    /// Constructs a host I/O error with subject context.
    pub fn io(subject: impl Into<String>, source: std::io::Error) -> Self {
        Self::Io {
            subject: subject.into(),
            source,
        }
    }

    /// Constructs an unimplemented command stub error.
    pub fn not_implemented(command: &'static str, detail: &'static str) -> Self {
        Self::NotImplemented { command, detail }
    }
}

impl fmt::Display for XtaskError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            XtaskError::Help(text) | XtaskError::Usage(text) => f.write_str(text),
            XtaskError::NotImplemented { command, detail } => {
                write!(f, "xtask: {command}: {detail}")
            }
            XtaskError::Config { field, reason } => {
                write!(f, "xtask: {field}: {reason}")
            }
            XtaskError::Io { subject, source } => {
                write!(f, "xtask: {subject}: {source}")
            }
            XtaskError::Process { program, reason } => {
                write!(f, "xtask: {program}: {reason}")
            }
            XtaskError::Message { subject, reason } => {
                write!(f, "xtask: {subject}: {reason}")
            }
        }
    }
}

impl Error for XtaskError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            XtaskError::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl From<ArgError> for XtaskError {
    fn from(err: ArgError) -> Self {
        if err.exit_code() == 0 {
            XtaskError::Help(err.to_string())
        } else {
            XtaskError::Usage(err.to_string())
        }
    }
}

/// HDMI display resolution written into `config.txt` by `xtask image`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DisplayResolution {
    /// 1280 x 720 (default in QEMU and fallback on headless boards).
    #[default]
    Hd720,
    /// 1920 x 1080.
    Fhd1080,
}

impl DisplayResolution {
    /// Parses `"1280x720"` or `"1920x1080"` (case-insensitive, spaces trimmed).
    pub fn parse(text: &str) -> Result<Self, XtaskError> {
        match text.trim().to_ascii_lowercase().as_str() {
            "1280x720" | "720p" => Ok(Self::Hd720),
            "1920x1080" | "1080p" => Ok(Self::Fhd1080),
            _ => Err(XtaskError::config(
                "resolution",
                "expected 1280x720 or 1920x1080",
            )),
        }
    }

    /// Width and height in pixels.
    pub const fn dimensions(self) -> (u32, u32) {
        match self {
            Self::Hd720 => (1280, 720),
            Self::Fhd1080 => (1920, 1080),
        }
    }

    /// Canonical string representation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hd720 => "1280x720",
            Self::Fhd1080 => "1920x1080",
        }
    }
}

/// First-boot provisioning data stored in `/boot/setup.conf`.
///
/// `xtask image` writes this file with `password_hash` (argon2id PHC) and/or
/// `ssh_key`, and never writes plaintext `password`. On first boot, `user/init`
/// reads `/boot/setup.conf`, creates the administrator account and system
/// settings, strips `password_hash` and `password`, writes the redacted record
/// to `/boot/setup.conf.done` and removes `/boot/setup.conf`.
#[derive(Clone, PartialEq, Eq)]
pub struct SetupConf {
    /// Primary administrator username (`[a-z][a-z0-9_-]{0,31}`, not in [`RESERVED_USERNAMES`]).
    pub user: String,
    /// Argon2id PHC hash (`$argon2id$v=19$m=...,t=...,p=...$salt$hash`).
    pub password_hash: Option<String>,
    /// Plaintext password accepted only when parsing hand-authored files for `init`.
    /// `xtask` never serializes this field and rejects it in [`SetupConf::validate_for_write`].
    pub password: Option<String>,
    /// Single-line OpenSSH public key installed into `~/.ssh/authorized_keys`.
    pub ssh_key: Option<String>,
    /// Machine hostname written to `/etc/ferrite.conf` (default `"ferrite"`).
    pub hostname: String,
    /// IANA time zone written to `/etc/ferrite.conf` (default `"UTC"`).
    pub timezone: String,
    /// Keyboard layout written to `/etc/ferrite.conf` (default `"us"`).
    pub keyboard: String,
    /// Canonical desktop theme id written to `~/.config/appearance.conf` (default `"core-light"`).
    pub theme: String,
}

impl fmt::Debug for SetupConf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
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

impl SetupConf {
    /// Creates a new `SetupConf` with default hostname, timezone, keyboard and theme.
    pub fn new(user: impl Into<String>) -> Self {
        Self {
            user: user.into(),
            password_hash: None,
            password: None,
            ssh_key: None,
            hostname: DEFAULT_HOSTNAME.to_string(),
            timezone: DEFAULT_TIMEZONE.to_string(),
            keyboard: DEFAULT_KEYBOARD.to_string(),
            theme: DEFAULT_THEME.to_string(),
        }
    }

    /// Parses and validates `/boot/setup.conf` text in `key = value` format.
    pub fn parse(text: &str) -> Result<Self, XtaskError> {
        let cfg = Config::parse(text);
        if let Some(err) = cfg.errors().first() {
            return Err(XtaskError::config(
                format!("setup.conf line {}", err.line),
                err.message,
            ));
        }
        if let Some(section) = cfg.sections().first() {
            return Err(XtaskError::config(
                format!("setup.conf [{section}]"),
                "sections are not allowed",
            ));
        }

        let mut seen = BTreeSet::new();
        for (key, _) in cfg.section("").entries() {
            if !SETUP_CONF_KEYS.contains(&key) {
                return Err(XtaskError::config(
                    format!("setup.conf {key}"),
                    "unknown key",
                ));
            }
            if !seen.insert(key) {
                return Err(XtaskError::config(
                    format!("setup.conf {key}"),
                    "duplicate key",
                ));
            }
        }

        let user = cfg
            .get("user")
            .ok_or_else(|| XtaskError::config("setup.conf user", "missing required key"))?
            .to_string();
        let password_hash = cfg.get("password_hash").map(str::to_string);
        let password = cfg.get("password").map(str::to_string);
        let ssh_key = cfg.get("ssh_key").map(str::to_string);
        let hostname = cfg.str_or("hostname", DEFAULT_HOSTNAME).to_string();
        let timezone = cfg.str_or("timezone", DEFAULT_TIMEZONE).to_string();
        let keyboard = cfg.str_or("keyboard", DEFAULT_KEYBOARD).to_string();
        let raw_theme = cfg.str_or("theme", DEFAULT_THEME);
        let theme = canonical_theme(raw_theme)
            .ok_or_else(|| {
                XtaskError::config(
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

    /// Validates all fields for reading by `init` (allows `password_hash`, `password`, or `ssh_key`).
    pub fn validate(&self) -> Result<(), XtaskError> {
        self.validate_inner(true)
    }

    fn validate_inner(&self, require_auth: bool) -> Result<(), XtaskError> {
        if !valid_username(&self.user) {
            return Err(XtaskError::config(
                "setup.conf user",
                "must match [a-z][a-z0-9_-]{0,31} and cannot be a reserved name (root, admin, video)",
            ));
        }
        if self.password_hash.is_some() && self.password.is_some() {
            return Err(XtaskError::config(
                "setup.conf password",
                "cannot set both password and password_hash",
            ));
        }
        if let Some(hash) = &self.password_hash
            && !valid_argon2id_phc(hash)
        {
            return Err(XtaskError::config(
                "setup.conf password_hash",
                "invalid argon2id PHC hash",
            ));
        }
        if let Some(pass) = &self.password
            && !valid_plaintext_password(pass)
        {
            return Err(XtaskError::config(
                "setup.conf password",
                "password must be 8 characters to 512 bytes with no control characters",
            ));
        }
        if let Some(key) = &self.ssh_key
            && !valid_ssh_public_key(key)
        {
            return Err(XtaskError::config(
                "setup.conf ssh_key",
                "invalid OpenSSH public key, expected ssh-ed25519, ecdsa-sha2-nistp256 or 2048 to 8192 bit ssh-rsa",
            ));
        }
        if require_auth
            && self.password_hash.is_none()
            && self.password.is_none()
            && self.ssh_key.is_none()
        {
            return Err(XtaskError::config(
                "setup.conf",
                "at least one of password_hash or ssh_key is required",
            ));
        }
        if !valid_hostname(&self.hostname) {
            return Err(XtaskError::config(
                "setup.conf hostname",
                "must be 1 to 63 ASCII letters, digits or hyphens and cannot start or end with a hyphen",
            ));
        }
        if TimeZone::find(&self.timezone).is_none() {
            return Err(XtaskError::config(
                "setup.conf timezone",
                "unknown IANA time zone",
            ));
        }
        if !valid_keyboard(&self.keyboard) {
            return Err(XtaskError::config(
                "setup.conf keyboard",
                "must match [a-z][a-z0-9_-]{0,31}",
            ));
        }
        if canonical_theme(&self.theme).is_none() {
            return Err(XtaskError::config(
                "setup.conf theme",
                "unknown theme, expected one of core-light, core-dark, basalt, paper, moss, high-contrast",
            ));
        }
        Ok(())
    }

    /// Strict validation before `xtask image` writes `/boot/setup.conf`.
    ///
    /// Rejects plaintext `password` so secrets are never written unhashed.
    pub fn validate_for_write(&self) -> Result<(), XtaskError> {
        if self.password.is_some() {
            return Err(XtaskError::config(
                "setup.conf password",
                "xtask never writes plaintext passwords, use password_hash",
            ));
        }
        self.validate()
    }

    /// Serializes `/boot/setup.conf` after enforcing [`SetupConf::validate_for_write`].
    pub fn to_config_string(&self) -> Result<String, XtaskError> {
        self.validate_for_write()?;
        let theme = canonical_theme(&self.theme).unwrap_or(DEFAULT_THEME);
        let mut cfg = Config::parse("# Ferrite OS first-boot setup\n");
        let set = |cfg: &mut Config, k: &str, v: &str| {
            cfg.set(k, v)
                .map_err(|e| XtaskError::config(format!("setup.conf {k}"), e.to_string()))
        };
        set(&mut cfg, "user", &self.user)?;
        if let Some(hash) = &self.password_hash {
            set(&mut cfg, "password_hash", hash)?;
        }
        if let Some(key) = &self.ssh_key {
            set(&mut cfg, "ssh_key", key)?;
        }
        set(&mut cfg, "hostname", &self.hostname)?;
        set(&mut cfg, "timezone", &self.timezone)?;
        set(&mut cfg, "keyboard", &self.keyboard)?;
        set(&mut cfg, "theme", theme)?;
        Ok(cfg.to_string())
    }

    /// Returns a redacted copy suitable for `/boot/setup.conf.done` with secrets cleared.
    pub fn redacted(&self) -> Self {
        let mut copy = self.clone();
        copy.password_hash = None;
        copy.password = None;
        copy
    }

    /// Serializes the redacted `/boot/setup.conf.done` record (no password or hash).
    pub fn to_done_string(&self) -> Result<String, XtaskError> {
        let theme = canonical_theme(&self.theme).unwrap_or(DEFAULT_THEME);
        let mut cfg = Config::parse("# Applied on first boot, secrets removed\n");
        let set = |cfg: &mut Config, k: &str, v: &str| {
            cfg.set(k, v)
                .map_err(|e| XtaskError::config(format!("setup.conf.done {k}"), e.to_string()))
        };
        set(&mut cfg, "user", &self.user)?;
        set(&mut cfg, "hostname", &self.hostname)?;
        set(&mut cfg, "timezone", &self.timezone)?;
        set(&mut cfg, "keyboard", &self.keyboard)?;
        set(&mut cfg, "theme", theme)?;
        Ok(cfg.to_string())
    }
}

/// Shared disk image creation settings consumed by `xtask image`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageConfig {
    /// Destination path of the MBR disk image.
    pub output: PathBuf,
    /// Total image size in bytes.
    pub size_bytes: u64,
    /// FAT32 boot partition size in bytes.
    pub boot_size_bytes: u64,
    /// HDMI display resolution written to `config.txt`.
    pub resolution: DisplayResolution,
    /// Optional first-boot configuration written to `/boot/setup.conf`.
    pub setup: Option<SetupConf>,
    /// Prompt on the terminal without echo to hash a password into `setup`.
    ///
    /// Set by default whenever `--user` is given without `--password-hash`
    /// (including with `--ssh-key` so `sudo` works on the board), unless
    /// `--no-password` is explicitly passed alongside `--ssh-key`.
    pub prompt_password: bool,
    /// Whether to write a sparse image file when supported by the host OS.
    pub sparse: bool,
}

impl ImageConfig {
    /// Builds default image settings for the given workspace paths.
    pub fn default_for(paths: &WorkspacePaths) -> Self {
        Self {
            output: paths.disk_image(),
            size_bytes: DEFAULT_DISK_SIZE_BYTES,
            boot_size_bytes: BOOT_PARTITION_SIZE_BYTES,
            resolution: DisplayResolution::default(),
            setup: None,
            prompt_password: false,
            sparse: true,
        }
    }

    /// Validates sizes, alignment and optional `/boot/setup.conf` before image creation.
    pub fn validate(&self) -> Result<(), XtaskError> {
        if self.boot_size_bytes < MIN_BOOT_SIZE_BYTES {
            return Err(XtaskError::config(
                "boot-size",
                "boot partition must be at least 64 MiB",
            ));
        }
        if !self.boot_size_bytes.is_multiple_of(SECTOR_SIZE) {
            return Err(XtaskError::config(
                "boot-size",
                "boot partition size must be a multiple of 512 bytes",
            ));
        }
        let min_total = self
            .boot_size_bytes
            .checked_add(PARTITION_ALIGNMENT)
            .and_then(|v| v.checked_add(MIN_DATA_PARTITION_BYTES))
            .ok_or_else(|| XtaskError::config("size", "image size overflow"))?;
        if self.size_bytes < min_total {
            return Err(XtaskError::config(
                "size",
                "image must fit partition alignment, boot partition and at least 64 MiB data",
            ));
        }
        if !self.size_bytes.is_multiple_of(SECTOR_SIZE) {
            return Err(XtaskError::config(
                "size",
                "image size must be a multiple of 512 bytes",
            ));
        }
        if let Some(setup) = &self.setup {
            if self.prompt_password {
                if setup.password.is_some() {
                    return Err(XtaskError::config(
                        "setup.conf password",
                        "xtask never writes plaintext passwords",
                    ));
                }
                setup.validate_inner(false)?;
            } else {
                setup.validate_for_write()?;
            }
        }
        Ok(())
    }
}

/// Parses a human-readable byte size such as `512M`, `1G`, `2GiB` or raw bytes.
pub fn parse_byte_size(text: &str) -> Result<u64, XtaskError> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(XtaskError::config("size", "empty size value"));
    }
    let split = trimmed
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(trimmed.len());
    let (digits, unit) = trimmed.split_at(split);
    if digits.is_empty() {
        return Err(XtaskError::config("size", "missing numeric size"));
    }
    let base: u64 = digits
        .parse()
        .map_err(|_| XtaskError::config("size", "invalid size number"))?;
    let mult: u64 = match unit.to_ascii_lowercase().as_str() {
        "" | "b" => 1,
        "k" | "kb" | "kib" => 1024,
        "m" | "mb" | "mib" => 1024 * 1024,
        "g" | "gb" | "gib" => 1024 * 1024 * 1024,
        _ => {
            return Err(XtaskError::config(
                "size",
                "unknown unit, expected B, K, M or G",
            ));
        }
    };
    base.checked_mul(mult)
        .ok_or_else(|| XtaskError::config("size", "size overflows 64 bits"))
}

/// Checks whether a username matches `fe-users` rules and is not a reserved
/// system account or group name created by `fe_users::Database::init`
/// (`root`, `admin`, `video`).
pub fn valid_username(name: &str) -> bool {
    if RESERVED_USERNAMES.contains(&name) || name.is_empty() || name.len() > 32 {
        return false;
    }
    let mut bytes = name.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_lowercase())
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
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

/// Validates an argon2id PHC string matching `fe-users` parameter and length limits.
pub fn valid_argon2id_phc(text: &str) -> bool {
    let Some(rest) = text.strip_prefix("$argon2id$v=19$") else {
        return false;
    };
    let mut parts = rest.split('$');
    let (Some(params), Some(salt), Some(hash), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    if salt.len() > MAX_ARGON2_FIELD_LEN || hash.len() > MAX_ARGON2_FIELD_LEN {
        return false;
    }
    let mut params = params.split(',');
    let (Some(m), Some(t), Some(p), None) =
        (params.next(), params.next(), params.next(), params.next())
    else {
        return false;
    };
    let (Some(memory), Some(passes), Some(lanes)) = (
        parse_u32_param(m, "m="),
        parse_u32_param(t, "t="),
        parse_u32_param(p, "p="),
    ) else {
        return false;
    };
    if !(1..=MAX_ARGON2_LANES).contains(&lanes)
        || !(8 * lanes..=MAX_ARGON2_MEMORY_KIB).contains(&memory)
        || !(1..=MAX_ARGON2_PASSES).contains(&passes)
    {
        return false;
    }
    let Some(salt_len) = decoded_base64_len(salt, false) else {
        return false;
    };
    let Some(hash_len) = decoded_base64_len(hash, false) else {
        return false;
    };
    (MIN_ARGON2_SALT_BYTES..=MAX_ARGON2_RAW_BYTES).contains(&salt_len)
        && (MIN_ARGON2_HASH_BYTES..=MAX_ARGON2_RAW_BYTES).contains(&hash_len)
}

/// Validates a single-line OpenSSH public key (`<type> <base64> [comment]`)
/// matching the key types and wire structure accepted by `fe-ssh`.
pub fn valid_ssh_public_key(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_SSH_KEY_BYTES
        || trimmed.chars().any(char::is_control)
    {
        return false;
    }
    let mut parts = trimmed.split_whitespace();
    let (Some(kind), Some(blob_b64)) = (parts.next(), parts.next()) else {
        return false;
    };
    if !SSH_KEY_TYPES.contains(&kind) {
        return false;
    }
    let Some(blob) = decode_base64(blob_b64, true) else {
        return false;
    };
    valid_ssh_key_blob(kind, &blob)
}

struct SshWireReader<'a> {
    data: &'a [u8],
}

impl<'a> SshWireReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data }
    }

    fn read_u32(&mut self) -> Option<u32> {
        let (head, tail) = self.data.split_at_checked(4)?;
        self.data = tail;
        let bytes: [u8; 4] = head.try_into().ok()?;
        Some(u32::from_be_bytes(bytes))
    }

    fn read_string(&mut self) -> Option<&'a [u8]> {
        let len = usize::try_from(self.read_u32()?).ok()?;
        let (head, tail) = self.data.split_at_checked(len)?;
        self.data = tail;
        Some(head)
    }

    /// Reads a non-negative RFC 4251 mpint and strips leading zero bytes.
    fn read_mpint(&mut self) -> Option<&'a [u8]> {
        let mut raw = self.read_string()?;
        if raw.first().is_some_and(|b| b & 0x80 != 0) {
            return None;
        }
        while let Some((0, rest)) = raw.split_first() {
            raw = rest;
        }
        Some(raw)
    }

    fn is_empty(&self) -> bool {
        self.data.is_empty()
    }
}

fn valid_ssh_key_blob(expected_kind: &str, blob: &[u8]) -> bool {
    let mut reader = SshWireReader::new(blob);
    let Some(inner_kind) = reader.read_string() else {
        return false;
    };
    if inner_kind != expected_kind.as_bytes() {
        return false;
    }
    let ok = match expected_kind {
        "ssh-ed25519" => reader.read_string().is_some_and(|key| key.len() == 32),
        "ecdsa-sha2-nistp256" => {
            let curve_ok = reader.read_string() == Some(b"nistp256".as_slice());
            let point_ok = reader
                .read_string()
                .is_some_and(valid_p256_uncompressed_point);
            curve_ok && point_ok
        }
        "ssh-rsa" => {
            let (Some(e), Some(n)) = (reader.read_mpint(), reader.read_mpint()) else {
                return false;
            };
            valid_rsa_params(e, n)
        }
        _ => false,
    };
    ok && reader.is_empty()
}

fn valid_p256_uncompressed_point(point: &[u8]) -> bool {
    if point.len() != 65 || point[0] != 0x04 {
        return false;
    }
    let x = &point[1..33];
    let y = &point[33..65];
    if x.iter().all(|&b| b == 0) && y.iter().all(|&b| b == 0) {
        return false;
    }
    x < P256_FIELD_PRIME.as_slice() && y < P256_FIELD_PRIME.as_slice()
}

fn valid_rsa_params(e: &[u8], n: &[u8]) -> bool {
    if e.is_empty() || e.len() > 8 {
        return false;
    }
    let e_val = e.iter().fold(0u64, |acc, &b| (acc << 8) | u64::from(b));
    if e_val < 3 || e_val.is_multiple_of(2) {
        return false;
    }
    let bits = n
        .first()
        .map_or(0, |top| n.len() * 8 - top.leading_zeros() as usize);
    (RSA_MIN_BITS..=RSA_MAX_BITS).contains(&bits)
}

fn parse_u32_param(field: &str, prefix: &str) -> Option<u32> {
    let value = field.strip_prefix(prefix)?;
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

fn b64_digit(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Decodes strict standard base64, rejecting invalid padding or non-zero trailing bits.
fn decode_base64(text: &str, allow_padding: bool) -> Option<Vec<u8>> {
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
    let core = &bytes[..bytes.len() - pad];
    if core.is_empty() {
        return None;
    }
    let rem = core.len() % 4;
    if rem == 1 {
        return None;
    }
    if pad > 0 && rem + pad != 4 {
        return None;
    }
    let full_groups = core.len() / 4;
    let tail = match rem {
        0 => 0,
        2 => 1,
        3 => 2,
        _ => return None,
    };
    let mut out = Vec::with_capacity(full_groups * 3 + tail);
    let (chunks, remainder) = core.as_chunks::<4>();
    for chunk in chunks {
        let d0 = b64_digit(chunk[0])?;
        let d1 = b64_digit(chunk[1])?;
        let d2 = b64_digit(chunk[2])?;
        let d3 = b64_digit(chunk[3])?;
        out.push((d0 << 2) | (d1 >> 4));
        out.push(((d1 & 0x0F) << 4) | (d2 >> 2));
        out.push(((d2 & 0x03) << 6) | d3);
    }
    match remainder {
        [] => {}
        [c0, c1] => {
            let d0 = b64_digit(*c0)?;
            let d1 = b64_digit(*c1)?;
            if d1 & 0x0F != 0 {
                return None;
            }
            out.push((d0 << 2) | (d1 >> 4));
        }
        [c0, c1, c2] => {
            let d0 = b64_digit(*c0)?;
            let d1 = b64_digit(*c1)?;
            let d2 = b64_digit(*c2)?;
            if d2 & 0x03 != 0 {
                return None;
            }
            out.push((d0 << 2) | (d1 >> 4));
            out.push(((d1 & 0x0F) << 4) | (d2 >> 2));
        }
        _ => return None,
    }
    Some(out)
}

/// Validates standard base64 and returns the decoded byte count.
fn decoded_base64_len(text: &str, allow_padding: bool) -> Option<usize> {
    decode_base64(text, allow_padding).map(|v| v.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$AAAAAAAAAAAAAAAAAAAAAA$BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBA";
    const SAMPLE_SSH_KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl alice@laptop";

    #[test]
    fn setup_conf_parse_full_and_round_trip() {
        let input = format!(
            "# first boot\n\
             user = alice\n\
             password_hash = {SAMPLE_HASH}\n\
             ssh_key = \"{SAMPLE_SSH_KEY}\"\n\
             hostname = pi4-lab\n\
             timezone = Europe/Berlin\n\
             keyboard = de\n\
             theme = Core Dark\n"
        );
        let parsed = SetupConf::parse(&input).expect("valid setup.conf");
        assert_eq!(parsed.user, "alice");
        assert_eq!(parsed.password_hash.as_deref(), Some(SAMPLE_HASH));
        assert_eq!(parsed.password, None);
        assert_eq!(parsed.ssh_key.as_deref(), Some(SAMPLE_SSH_KEY));
        assert_eq!(parsed.hostname, "pi4-lab");
        assert_eq!(parsed.timezone, "Europe/Berlin");
        assert_eq!(parsed.keyboard, "de");
        assert_eq!(parsed.theme, "core-dark");

        let rendered = parsed.to_config_string().expect("serialize setup.conf");
        assert!(!rendered.contains("password ="));
        let reparsed = SetupConf::parse(&rendered).expect("round-trip setup.conf");
        assert_eq!(reparsed, parsed);
    }

    #[test]
    fn setup_conf_applies_defaults_with_ssh_key_only() {
        let input = format!("user = bob\nssh_key = \"{SAMPLE_SSH_KEY}\"\n");
        let parsed = SetupConf::parse(&input).expect("ssh_key only is valid");
        assert_eq!(parsed.user, "bob");
        assert_eq!(parsed.password_hash, None);
        assert_eq!(parsed.hostname, DEFAULT_HOSTNAME);
        assert_eq!(parsed.timezone, DEFAULT_TIMEZONE);
        assert_eq!(parsed.keyboard, DEFAULT_KEYBOARD);
        assert_eq!(parsed.theme, DEFAULT_THEME);
    }

    #[test]
    fn setup_conf_allows_plaintext_for_init_parse_but_forbids_write() {
        let input = "user = carol\npassword = correct-horse-battery\n";
        let parsed = SetupConf::parse(input).expect("init may parse plaintext");
        assert_eq!(parsed.password.as_deref(), Some("correct-horse-battery"));
        assert!(parsed.validate_for_write().is_err());
        assert!(parsed.to_config_string().is_err());

        let done = parsed.to_done_string().expect("redacted done file");
        assert!(!done.contains("correct-horse-battery"));
        assert!(!done.contains("password"));
        assert!(done.contains("user = carol"));
    }

    #[test]
    fn setup_conf_rejects_invalid_inputs() {
        let cases = [
            // Missing auth
            "user = alice\n",
            // Missing user
            "hostname = pi4\n",
            // Root user forbidden
            &format!("user = root\npassword_hash = {SAMPLE_HASH}\n"),
            // Uppercase username
            &format!("user = Alice\npassword_hash = {SAMPLE_HASH}\n"),
            // Bad hash
            "user = alice\npassword_hash = $2b$12$notargon2\n",
            // Short password
            "user = alice\npassword = short\n",
            // Both password and password_hash
            &format!("user = alice\npassword = longenough\npassword_hash = {SAMPLE_HASH}\n"),
            // Bad ssh key
            "user = alice\nssh_key = not-a-key\n",
            // Bad hostname
            &format!("user = alice\npassword_hash = {SAMPLE_HASH}\nhostname = -bad\n"),
            // Unknown timezone
            &format!("user = alice\npassword_hash = {SAMPLE_HASH}\ntimezone = Mars/Olympus\n"),
            // Bad keyboard
            &format!("user = alice\npassword_hash = {SAMPLE_HASH}\nkeyboard = US!\n"),
            // Unknown theme
            &format!("user = alice\npassword_hash = {SAMPLE_HASH}\ntheme = neon\n"),
            // Unknown key
            &format!("user = alice\npassword_hash = {SAMPLE_HASH}\nextra = 1\n"),
            // Duplicate key
            &format!("user = alice\nuser = bob\npassword_hash = {SAMPLE_HASH}\n"),
            // Section forbidden
            &format!("[boot]\nuser = alice\npassword_hash = {SAMPLE_HASH}\n"),
            // Syntax error
            &format!("user = alice\npassword_hash = {SAMPLE_HASH}\nbroken line\n"),
        ];
        for case in cases {
            assert!(
                SetupConf::parse(case).is_err(),
                "expected rejection for:\n{case}"
            );
        }
    }

    #[test]
    fn setup_conf_debug_redacts_secrets() {
        let mut conf = SetupConf::new("alice");
        conf.password_hash = Some(SAMPLE_HASH.to_string());
        conf.password = Some("super-secret-pass".to_string());
        let dbg = format!("{conf:?}");
        assert!(!dbg.contains("super-secret-pass"));
        assert!(!dbg.contains(SAMPLE_HASH));
        assert!(dbg.contains("<redacted>"));
    }

    #[test]
    fn image_config_and_byte_size_validation() {
        let paths = WorkspacePaths::new("/repo", "/target");
        let mut cfg = ImageConfig::default_for(&paths);
        assert_eq!(cfg.output, PathBuf::from("/target/ferrite.img"));
        assert!(cfg.validate().is_ok());

        cfg.size_bytes = 128 * 1024 * 1024;
        assert!(cfg.validate().is_err());

        assert_eq!(parse_byte_size("1G").unwrap(), 1024 * 1024 * 1024);
        assert_eq!(parse_byte_size("256MiB").unwrap(), 256 * 1024 * 1024);
        assert_eq!(parse_byte_size("512").unwrap(), 512);
        assert!(parse_byte_size("12T").is_err());
        assert!(parse_byte_size("").is_err());

        assert_eq!(
            DisplayResolution::parse("1280x720").unwrap(),
            DisplayResolution::Hd720
        );
        assert_eq!(
            DisplayResolution::parse("1920x1080").unwrap(),
            DisplayResolution::Fhd1080
        );
        assert!(DisplayResolution::parse("800x600").is_err());
    }

    fn test_put_string(out: &mut Vec<u8>, data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(data);
    }

    fn test_put_mpint(out: &mut Vec<u8>, mut data: &[u8]) {
        while let Some((0, rest)) = data.split_first() {
            data = rest;
        }
        let pad = data.first().is_some_and(|b| b & 0x80 != 0);
        let len = data.len() + usize::from(pad);
        out.extend_from_slice(&(len as u32).to_be_bytes());
        if pad {
            out.push(0);
        }
        out.extend_from_slice(data);
    }

    fn test_b64_encode(data: &[u8]) -> String {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in data.chunks(3) {
            let mut v = 0u32;
            for (i, &b) in chunk.iter().enumerate() {
                v |= u32::from(b) << (16 - 8 * i);
            }
            let chars = chunk.len() + 1;
            for i in 0..4 {
                if i < chars {
                    out.push(TABLE[((v >> (18 - 6 * i)) & 0x3F) as usize] as char);
                } else {
                    out.push('=');
                }
            }
        }
        out
    }

    fn make_rsa_key_line(
        outer: &str,
        inner: &str,
        e: &[u8],
        mod_bits: usize,
        extra: &[u8],
    ) -> String {
        let mut n = vec![0u8; mod_bits.div_ceil(8)];
        let top_bit = (mod_bits - 1) % 8;
        n[0] = 1u8 << top_bit;
        if let Some(last) = n.last_mut() {
            *last |= 1;
        }
        let mut blob = Vec::new();
        test_put_string(&mut blob, inner.as_bytes());
        test_put_mpint(&mut blob, e);
        test_put_mpint(&mut blob, &n);
        blob.extend_from_slice(extra);
        format!("{outer} {} rsa-test", test_b64_encode(&blob))
    }

    fn make_ed25519_key_line(outer: &str, inner: &str, key_bytes: &[u8], extra: &[u8]) -> String {
        let mut blob = Vec::new();
        test_put_string(&mut blob, inner.as_bytes());
        test_put_string(&mut blob, key_bytes);
        blob.extend_from_slice(extra);
        format!("{outer} {} ed-test", test_b64_encode(&blob))
    }

    fn make_ecdsa_key_line(
        outer: &str,
        inner: &str,
        curve: &str,
        point: &[u8],
        extra: &[u8],
    ) -> String {
        let mut blob = Vec::new();
        test_put_string(&mut blob, inner.as_bytes());
        test_put_string(&mut blob, curve.as_bytes());
        test_put_string(&mut blob, point);
        blob.extend_from_slice(extra);
        format!("{outer} {} ec-test", test_b64_encode(&blob))
    }

    #[test]
    fn ssh_public_key_accepts_valid_ed25519_ecdsa_p256_and_rsa_2048_4096() {
        let ed_real = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGjVQ9ftb6+nDoGjEy8aXKb0l7ipjo0mpBVUG5770qGD test-key";
        let ec_real = "ecdsa-sha2-nistp256 AAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIbmlzdHAyNTYAAABBBGdMM5FL6sLKXz6mgnlunZSKwUIyK0moa2tTsFkfUcNUDnWIyfxho7Gm6u7qihSebobeaAb++xQYDRnekWC2R/k= ec-test";
        let rsa_2048_real = "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQCxtNeT5Lbc6NwQSZ24A8C4YJPNCN6kTEubpXP5ksPWRIFgG075Pj5XhBGEZiRt4yCCQkCqdmpbR555ZjM1c+BAWKaSeegxZ7pMkVKquChqdR2830YNlNaH6fUz0n6BlptEUsJwVXLq0aNL0vSuF37ezAsWLoelMUH9fbpAqInbJA6BuzcdhANOcNZZlcjAe43ZGFxnLrUAM4POuo5LlrsQY7cEX0+43+mIpClzebRI5rgLBaXkFQLwuLSQheuRwYvzdtwVb90EIjS2Ua74cEA1S25JbuJTm9o7JqnXwoi8kxgBQwS/WP4rOgxYKRiuLQLEhfVU324Minqq8aiwDMvX rsa-test";
        let rsa_4096 = make_rsa_key_line("ssh-rsa", "ssh-rsa", &[0x01, 0x00, 0x01], 4096, &[]);
        let rsa_8192 = make_rsa_key_line("ssh-rsa", "ssh-rsa", &[0x01, 0x00, 0x01], 8192, &[]);
        let rsa_e3 = make_rsa_key_line("ssh-rsa", "ssh-rsa", &[3], 2048, &[]);

        for key in [
            SAMPLE_SSH_KEY,
            ed_real,
            ec_real,
            rsa_2048_real,
            &rsa_4096,
            &rsa_8192,
            &rsa_e3,
        ] {
            assert!(valid_ssh_public_key(key), "expected valid key: {key}");
        }
    }

    #[test]
    fn ssh_public_key_rejects_unsupported_and_malformed_keys() {
        let mut valid_p256_point = [0u8; 65];
        valid_p256_point[0] = 0x04;
        valid_p256_point[1] = 0x01;
        valid_p256_point[33] = 0x02;

        let mut p384_point = [0u8; 97];
        p384_point[0] = 0x04;
        p384_point[1] = 0x01;
        let ecdsa_p384 = make_ecdsa_key_line(
            "ecdsa-sha2-nistp384",
            "ecdsa-sha2-nistp384",
            "nistp384",
            &p384_point,
            &[],
        );
        let sk_ed = make_ed25519_key_line(
            "sk-ssh-ed25519@openssh.com",
            "sk-ssh-ed25519@openssh.com",
            &[7u8; 32],
            &[],
        );

        let rsa_1024_real = "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAAAgQDuowJQoEbAwHT0c9F0MFk3COjBFEp0MBvLaZP2jLFN25dlM7WLnRyV60ZQ0NU1bh9mRwq9sf+h6VjGxcGcQBcS5qtiFaXe2PJ5uYvbQNvh4YH2UrELYKxgttJU6Wn6fodvOkHK2Su8whFrBh3axE5wiMrS64uBwpciSEXta4gEdw== short";
        let rsa_2047 = make_rsa_key_line("ssh-rsa", "ssh-rsa", &[0x01, 0x00, 0x01], 2047, &[]);
        let rsa_8193 = make_rsa_key_line("ssh-rsa", "ssh-rsa", &[0x01, 0x00, 0x01], 8193, &[]);
        let rsa_e2 = make_rsa_key_line("ssh-rsa", "ssh-rsa", &[2], 2048, &[]);
        let rsa_e1 = make_rsa_key_line("ssh-rsa", "ssh-rsa", &[1], 2048, &[]);
        let rsa_e_even = make_rsa_key_line("ssh-rsa", "ssh-rsa", &[6], 2048, &[]);
        let rsa_trailing = make_rsa_key_line("ssh-rsa", "ssh-rsa", &[0x01, 0x00, 0x01], 2048, &[0]);

        let ed_short = make_ed25519_key_line("ssh-ed25519", "ssh-ed25519", &[1u8; 31], &[]);
        let ed_long = make_ed25519_key_line("ssh-ed25519", "ssh-ed25519", &[1u8; 33], &[]);
        let ed_trailing = make_ed25519_key_line("ssh-ed25519", "ssh-ed25519", &[1u8; 32], &[9]);
        let ed_mismatch = make_ed25519_key_line("ssh-ed25519", "ssh-rsa", &[1u8; 32], &[]);
        let rsa_mismatch = make_ed25519_key_line("ssh-rsa", "ssh-ed25519", &[1u8; 32], &[]);

        let ec_wrong_curve = make_ecdsa_key_line(
            "ecdsa-sha2-nistp256",
            "ecdsa-sha2-nistp256",
            "nistp384",
            &valid_p256_point,
            &[],
        );
        let mut compressed = [0u8; 33];
        compressed[0] = 0x02;
        let ec_compressed = make_ecdsa_key_line(
            "ecdsa-sha2-nistp256",
            "ecdsa-sha2-nistp256",
            "nistp256",
            &compressed,
            &[],
        );
        let mut bad_prefix = valid_p256_point;
        bad_prefix[0] = 0x02;
        let ec_bad_prefix = make_ecdsa_key_line(
            "ecdsa-sha2-nistp256",
            "ecdsa-sha2-nistp256",
            "nistp256",
            &bad_prefix,
            &[],
        );
        let ec_trailing = make_ecdsa_key_line(
            "ecdsa-sha2-nistp256",
            "ecdsa-sha2-nistp256",
            "nistp256",
            &valid_p256_point,
            &[0],
        );

        let mut neg_rsa = Vec::new();
        test_put_string(&mut neg_rsa, b"ssh-rsa");
        test_put_string(&mut neg_rsa, &[0x83]); // negative mpint for e
        test_put_mpint(&mut neg_rsa, &[0x01; 256]);
        let rsa_neg_e = format!("ssh-rsa {} neg", test_b64_encode(&neg_rsa));

        let mut zero_point = [0u8; 65];
        zero_point[0] = 0x04;
        let ec_zero_point = make_ecdsa_key_line(
            "ecdsa-sha2-nistp256",
            "ecdsa-sha2-nistp256",
            "nistp256",
            &zero_point,
            &[],
        );

        let mut max_point = [0xffu8; 65];
        max_point[0] = 0x04;
        let ec_out_of_field = make_ecdsa_key_line(
            "ecdsa-sha2-nistp256",
            "ecdsa-sha2-nistp256",
            "nistp256",
            &max_point,
            &[],
        );

        let truncated_blob = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAA";
        let header_only = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5";
        let short_junk = "ssh-ed25519 AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

        for bad in [
            rsa_neg_e.as_str(),
            ec_zero_point.as_str(),
            ec_out_of_field.as_str(),
            ecdsa_p384.as_str(),
            sk_ed.as_str(),
            rsa_1024_real,
            rsa_2047.as_str(),
            rsa_8193.as_str(),
            rsa_e2.as_str(),
            rsa_e1.as_str(),
            rsa_e_even.as_str(),
            rsa_trailing.as_str(),
            ed_short.as_str(),
            ed_long.as_str(),
            ed_trailing.as_str(),
            ed_mismatch.as_str(),
            rsa_mismatch.as_str(),
            ec_wrong_curve.as_str(),
            ec_compressed.as_str(),
            ec_bad_prefix.as_str(),
            ec_trailing.as_str(),
            truncated_blob,
            header_only,
            short_junk,
        ] {
            assert!(!valid_ssh_public_key(bad), "expected rejection for: {bad}");
        }
    }

    #[test]
    fn valid_username_rejects_all_database_init_reserved_names() {
        for reserved in ["root", "admin", "video"] {
            assert!(
                !valid_username(reserved),
                "expected reserved name '{reserved}' to be rejected"
            );
            let conf = format!("user = {reserved}\npassword_hash = {SAMPLE_HASH}\n");
            assert!(
                SetupConf::parse(&conf).is_err(),
                "expected setup.conf with user '{reserved}' to be rejected"
            );
        }
        for allowed in ["alice", "bob", "admin1", "video0", "rooter"] {
            assert!(
                valid_username(allowed),
                "expected username '{allowed}' to be accepted"
            );
        }
    }
}
