//! Configuration parsing and validation for `sshd` (`/etc/sshd.conf`).

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt;
use core::net::Ipv4Addr;

use fe_ulib::fs;
use fe_ulib::prelude::*;
use fe_users::valid_name;
use fe_util::config::Config as RawConfig;

/// Default configuration file path on Ferrite OS.
pub const DEFAULT_CONFIG_PATH: &str = "/etc/sshd.conf";
/// Default Ed25519 host key path.
pub const DEFAULT_HOST_KEY_PATH: &str = "/etc/ssh/host_ed25519";
/// Default SFTP subsystem binary path.
pub const DEFAULT_SFTP_SERVER: &str = "/bin/sftp-server";

/// Server configuration loaded from `/etc/sshd.conf` and command-line flags.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshdConfig {
    /// Listening TCP port (1 to 65535 in config files, 0 permitted via CLI for tests).
    pub port: u16,
    /// IPv4 address to bind.
    pub listen_address: Ipv4Addr,
    /// Path to the OpenSSH Ed25519 host private key.
    pub host_key: String,
    /// Allow password authentication via `fe-users`.
    pub password_auth: bool,
    /// Allow public key authentication via `~/.ssh/authorized_keys`.
    pub publickey_auth: bool,
    /// If non-empty, only these non-root users are allowed to log in.
    pub allowed_users: Vec<String>,
    /// Allow TCP port forwarding (`-L` and `-R`).
    pub allow_forwarding: bool,
    /// Allow `-R` remote forwards to bind non-loopback addresses.
    pub gateway_ports: bool,
    /// Maximum concurrent unauthenticated connections across all peers.
    pub max_startups: usize,
    /// Maximum concurrent unauthenticated connections from a single IPv4 peer.
    pub max_startups_per_addr: usize,
    /// Maximum total concurrent connections (authenticated plus unauthenticated).
    pub max_connections: usize,
    /// Seconds allowed for a client to complete authentication.
    pub login_grace_time: u64,
    /// Maximum authentication attempts before disconnecting.
    pub max_auth_tries: u32,
    /// Maximum concurrent SSH channels per connection.
    pub max_channels: usize,
    /// Per-channel receive window size in bytes.
    pub channel_window: u32,
    /// Keepalive interval in seconds after login (0 disables keepalives).
    pub client_alive_interval: u64,
    /// Maximum unanswered keepalives before disconnecting.
    pub client_alive_count_max: u32,
    /// Idle session timeout in seconds after login (0 disables idle timeout).
    pub idle_timeout: u64,
    /// Bytes transferred before initiating key renegotiation.
    pub rekey_bytes: u64,
    /// Seconds elapsed before initiating key renegotiation (0 disables time rekey).
    pub rekey_seconds: u64,
    /// Optional pre-authentication banner shown to clients.
    pub banner: Option<String>,
    /// Path to the `sftp-server` executable.
    pub sftp_server: String,
}

impl Default for SshdConfig {
    fn default() -> Self {
        Self {
            port: 22,
            listen_address: Ipv4Addr::UNSPECIFIED,
            host_key: String::from(DEFAULT_HOST_KEY_PATH),
            password_auth: true,
            publickey_auth: true,
            allowed_users: Vec::new(),
            allow_forwarding: true,
            gateway_ports: false,
            max_startups: 10,
            max_startups_per_addr: 3,
            max_connections: 64,
            login_grace_time: 60,
            max_auth_tries: 6,
            max_channels: 16,
            channel_window: 512 * 1024,
            client_alive_interval: 60,
            client_alive_count_max: 3,
            idle_timeout: 0,
            rekey_bytes: 1024 * 1024 * 1024,
            rekey_seconds: 3600,
            banner: None,
            sftp_server: String::from(DEFAULT_SFTP_SERVER),
        }
    }
}

/// Validation or syntax error in an `sshd` configuration file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigError {
    /// Error message in plain English.
    pub message: String,
}

impl ConfigError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl core::error::Error for ConfigError {}

impl SshdConfig {
    /// Load configuration from `path`. When `path` is the default system path
    /// and does not exist yet, returns defaults. An explicitly requested
    /// missing file is an error.
    pub fn load(path: &str, required: bool) -> Result<Self, ConfigError> {
        match fs::read_to_string(path) {
            Ok(text) => Self::parse(&text),
            Err(fe_ulib::Errno::ENOENT) if !required => Ok(Self::default()),
            Err(err) => Err(ConfigError::new(format!("cannot read {path}: {err}"))),
        }
    }

    /// Parse and validate configuration text in Ferrite `key = value` format.
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let raw = RawConfig::parse(text);
        if let Some(err) = raw.errors().first() {
            return Err(ConfigError::new(format!(
                "line {}: {}",
                err.line, err.message
            )));
        }
        let sections = raw.sections();
        for section in &sections {
            if !section.is_empty() {
                return Err(ConfigError::new(format!(
                    "unexpected section [{section}] in sshd.conf"
                )));
            }
        }

        let mut cfg = Self::default();
        let root = raw.section("");
        for (key, value) in root.entries() {
            let key_lower = key.to_ascii_lowercase();
            match key_lower.as_str() {
                "port" => {
                    let port: u16 = value
                        .parse()
                        .map_err(|_| ConfigError::new(format!("invalid port: {value}")))?;
                    if port == 0 {
                        return Err(ConfigError::new("port must be between 1 and 65535"));
                    }
                    cfg.port = port;
                }
                "listen_address" | "address" => {
                    cfg.listen_address = value
                        .parse::<Ipv4Addr>()
                        .map_err(|_| ConfigError::new(format!("invalid IPv4 address: {value}")))?;
                }
                "host_key" => {
                    if value.is_empty() || value.contains('\0') {
                        return Err(ConfigError::new("host_key cannot be empty"));
                    }
                    cfg.host_key = value.to_string();
                }
                "password_auth" | "password_login" => {
                    cfg.password_auth = parse_bool(key, value)?;
                }
                "publickey_auth" | "pubkey_auth" => {
                    cfg.publickey_auth = parse_bool(key, value)?;
                }
                "permit_root_login" | "root_login" => {
                    if parse_bool(key, value)? {
                        return Err(ConfigError::new("root login is always refused"));
                    }
                }
                "allowed_users" | "allow_users" => {
                    cfg.allowed_users = parse_user_list(value)?;
                }
                "allow_forwarding" | "allow_tcp_forwarding" => {
                    cfg.allow_forwarding = parse_bool(key, value)?;
                }
                "gateway_ports" => {
                    cfg.gateway_ports = parse_bool(key, value)?;
                }
                "max_startups" => {
                    cfg.max_startups = parse_range_usize(key, value, 1, 128)?;
                }
                "max_startups_per_addr" => {
                    cfg.max_startups_per_addr = parse_range_usize(key, value, 1, 64)?;
                }
                "max_connections" => {
                    cfg.max_connections = parse_range_usize(key, value, 1, 512)?;
                }
                "login_grace_time" => {
                    cfg.login_grace_time = parse_range_u64(key, value, 5, 600)?;
                }
                "max_auth_tries" => {
                    cfg.max_auth_tries = parse_range_u64(key, value, 1, 20)? as u32;
                }
                "max_channels" => {
                    cfg.max_channels = parse_range_usize(key, value, 1, 64)?;
                }
                "channel_window" => {
                    cfg.channel_window =
                        parse_range_u64(key, value, 16 * 1024, 4 * 1024 * 1024)? as u32;
                }
                "client_alive_interval" => {
                    cfg.client_alive_interval = parse_range_u64(key, value, 0, 86_400)?;
                }
                "client_alive_count_max" => {
                    cfg.client_alive_count_max = parse_range_u64(key, value, 1, 20)? as u32;
                }
                "idle_timeout" => {
                    cfg.idle_timeout = parse_range_u64(key, value, 0, 86_400)?;
                }
                "rekey_bytes" => {
                    cfg.rekey_bytes =
                        parse_range_u64(key, value, 64 * 1024, 64 * 1024 * 1024 * 1024)?;
                }
                "rekey_seconds" => {
                    cfg.rekey_seconds = parse_range_u64(key, value, 0, 86_400 * 7)?;
                }
                "banner" => {
                    if value.is_empty() {
                        cfg.banner = None;
                    } else if value.len() > 4096 || value.contains('\0') {
                        return Err(ConfigError::new("banner text is invalid or too long"));
                    } else {
                        let mut text = value.replace("\\n", "\n");
                        if !text.ends_with('\n') {
                            text.push('\n');
                        }
                        cfg.banner = Some(text);
                    }
                }
                "sftp_server" => {
                    if value.is_empty() || value.contains('\0') {
                        return Err(ConfigError::new("sftp_server cannot be empty"));
                    }
                    cfg.sftp_server = value.to_string();
                }
                _ => {
                    return Err(ConfigError::new(format!("unknown option: {key}")));
                }
            }
        }

        cfg.validate()?;
        Ok(cfg)
    }

    /// Check cross-field invariants.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.host_key.is_empty() || self.host_key.contains('\0') {
            return Err(ConfigError::new("host_key cannot be empty or contain NUL"));
        }
        if self.sftp_server.is_empty() || self.sftp_server.contains('\0') {
            return Err(ConfigError::new(
                "sftp_server cannot be empty or contain NUL",
            ));
        }
        if !self.password_auth && !self.publickey_auth {
            return Err(ConfigError::new(
                "at least one authentication method must be enabled",
            ));
        }
        if self.max_startups_per_addr > self.max_startups {
            return Err(ConfigError::new(
                "max_startups_per_addr cannot exceed max_startups",
            ));
        }
        if self.max_startups > self.max_connections {
            return Err(ConfigError::new(
                "max_startups cannot exceed max_connections",
            ));
        }
        for user in &self.allowed_users {
            if user == "root" {
                return Err(ConfigError::new("root login is always refused"));
            }
            if !valid_name(user) {
                return Err(ConfigError::new(format!("invalid user name: {user}")));
            }
        }
        Ok(())
    }

    /// Build a `fe_ssh::Config` reflecting these settings.
    pub fn to_ssh_config(&self) -> fe_ssh::Config {
        fe_ssh::Config {
            software_version: String::from("FerriteSSH_1.0"),
            banner: self.banner.clone(),
            password_auth: self.password_auth,
            publickey_auth: self.publickey_auth,
            none_auth: false,
            forwarding: self.allow_forwarding,
            max_auth_tries: self.max_auth_tries,
            max_channels: self.max_channels,
            window: self.channel_window,
            rekey_bytes: self.rekey_bytes,
            rekey_seconds: self.rekey_seconds,
        }
    }

    /// Returns true if `username` is permitted by `allowed_users` and is not root.
    pub fn user_allowed(&self, username: &str) -> bool {
        if username == "root" || !valid_name(username) {
            return false;
        }
        if self.allowed_users.is_empty() {
            return true;
        }
        self.allowed_users.iter().any(|u| u == username)
    }
}

fn parse_bool(key: &str, value: &str) -> Result<bool, ConfigError> {
    match value.to_ascii_lowercase().as_str() {
        "yes" | "true" | "1" | "on" => Ok(true),
        "no" | "false" | "0" | "off" => Ok(false),
        _ => Err(ConfigError::new(format!(
            "invalid boolean for {key}: {value}"
        ))),
    }
}

fn parse_range_u64(key: &str, value: &str, min: u64, max: u64) -> Result<u64, ConfigError> {
    let n: u64 = value
        .parse()
        .map_err(|_| ConfigError::new(format!("invalid integer for {key}: {value}")))?;
    if n < min || n > max {
        return Err(ConfigError::new(format!(
            "{key} must be between {min} and {max}"
        )));
    }
    Ok(n)
}

fn parse_range_usize(key: &str, value: &str, min: usize, max: usize) -> Result<usize, ConfigError> {
    let n: usize = value
        .parse()
        .map_err(|_| ConfigError::new(format!("invalid integer for {key}: {value}")))?;
    if n < min || n > max {
        return Err(ConfigError::new(format!(
            "{key} must be between {min} and {max}"
        )));
    }
    Ok(n)
}

fn parse_user_list(value: &str) -> Result<Vec<String>, ConfigError> {
    let mut users = Vec::new();
    for raw in value.split(|c: char| c == ',' || c.is_ascii_whitespace()) {
        let name = raw.trim();
        if name.is_empty() {
            continue;
        }
        if name == "root" {
            return Err(ConfigError::new("root login is always refused"));
        }
        if !valid_name(name) {
            return Err(ConfigError::new(format!(
                "invalid user name in allowed_users: {name}"
            )));
        }
        if !users.iter().any(|u| u == name) {
            users.push(name.to_string());
        }
    }
    Ok(users)
}

/// Runtime options passed via CLI arguments and environment variables.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeOptions {
    /// Path to configuration file.
    pub config_path: String,
    /// True if `--config` was explicitly provided on the command line.
    pub config_explicit: bool,
    /// Only check configuration and exit.
    pub test_only: bool,
    /// Run a single accepted connection on `session_fd`.
    pub session_mode: bool,
    /// Connected socket descriptor passed to `--session`.
    pub session_fd: Option<i32>,
    /// Optional status pipe descriptor notified once auth succeeds.
    pub auth_fd: Option<i32>,
    /// CLI override for TCP listening port (0 picks a free port).
    pub port_override: Option<u16>,
    /// CLI override for listening IPv4 address.
    pub listen_override: Option<Ipv4Addr>,
    /// CLI override for host key path.
    pub host_key_override: Option<String>,
    /// CLI override for SFTP server executable path.
    pub sftp_server_override: Option<String>,
    /// Account/log/state root directory (defaults to `/`).
    pub root_dir: String,
    /// Skip `setuid`/`setgid` (for unprivileged host test runs).
    pub no_switch_user: bool,
    /// Disable auth failure sleep delays (still tracks failures).
    pub no_auth_delay: bool,
    /// Optional file path where the bound listening port is written.
    pub port_file: Option<String>,
    /// Show usage help and exit 0.
    pub show_help: bool,
}

impl Default for RuntimeOptions {
    fn default() -> Self {
        Self {
            config_path: String::from(DEFAULT_CONFIG_PATH),
            config_explicit: false,
            test_only: false,
            session_mode: false,
            session_fd: None,
            auth_fd: None,
            port_override: None,
            listen_override: None,
            host_key_override: None,
            sftp_server_override: None,
            root_dir: String::from("/"),
            no_switch_user: false,
            no_auth_delay: false,
            port_file: None,
            show_help: false,
        }
    }
}

/// Returns `true` if `root_dir` resolves to the live system root (`/`).
pub fn is_system_root(root_dir: &str) -> bool {
    if root_dir.is_empty() {
        return true;
    }
    if fe_ulib::path::normalize(root_dir) == "/" {
        return true;
    }
    fs::canonicalize(root_dir).is_ok_and(|c| c == "/")
}

impl RuntimeOptions {
    /// Parse command-line arguments (excluding argv[0]).
    ///
    /// Test-only flags (`--root`, `--no-switch-user`, `--no-auth-delay`,
    /// `--port-file`) are compiled out on bare-metal Ferrite (`target_os = "none"`),
    /// environment variable overrides are never honored, and `--no-switch-user`
    /// is refused when running as root against `/`.
    pub fn parse<I, S>(args: I) -> Result<Self, ConfigError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut opts = Self::default();

        let mut iter = args.into_iter();
        while let Some(raw) = iter.next() {
            let arg = raw.as_ref();
            match arg {
                "-h" | "--help" => {
                    opts.show_help = true;
                    return Ok(opts);
                }
                "-t" | "--test" => opts.test_only = true,
                "--session" => opts.session_mode = true,
                #[cfg(not(target_os = "none"))]
                "--no-switch-user" => opts.no_switch_user = true,
                #[cfg(not(target_os = "none"))]
                "--no-auth-delay" => opts.no_auth_delay = true,
                "-f" | "--config" => {
                    let v = next_val(arg, &mut iter)?;
                    opts.config_path = v;
                    opts.config_explicit = true;
                }
                "-p" | "--port" => {
                    let v = next_val(arg, &mut iter)?;
                    let port: u16 = v
                        .parse()
                        .map_err(|_| ConfigError::new(format!("invalid port: {v}")))?;
                    opts.port_override = Some(port);
                }
                "--listen" => {
                    let v = next_val(arg, &mut iter)?;
                    let ip: Ipv4Addr = v
                        .parse()
                        .map_err(|_| ConfigError::new(format!("invalid IPv4 address: {v}")))?;
                    opts.listen_override = Some(ip);
                }
                "--host-key" => {
                    opts.host_key_override = Some(next_val(arg, &mut iter)?);
                }
                "--sftp-server" => {
                    opts.sftp_server_override = Some(next_val(arg, &mut iter)?);
                }
                #[cfg(not(target_os = "none"))]
                "--root" => {
                    let v = next_val(arg, &mut iter)?;
                    if v.is_empty() || v.contains('\0') {
                        return Err(ConfigError::new("--root cannot be empty or contain NUL"));
                    }
                    opts.root_dir = v;
                }
                #[cfg(not(target_os = "none"))]
                "--port-file" => {
                    let v = next_val(arg, &mut iter)?;
                    if v.is_empty() || v.contains('\0') {
                        return Err(ConfigError::new(
                            "--port-file cannot be empty or contain NUL",
                        ));
                    }
                    opts.port_file = Some(v);
                }
                "--fd" => {
                    let v = next_val(arg, &mut iter)?;
                    let fd: i32 = v
                        .parse()
                        .map_err(|_| ConfigError::new(format!("invalid descriptor: {v}")))?;
                    if fd < 3 {
                        return Err(ConfigError::new("session descriptor must be >= 3"));
                    }
                    opts.session_fd = Some(fd);
                }
                "--auth-fd" => {
                    let v = next_val(arg, &mut iter)?;
                    let fd: i32 = v
                        .parse()
                        .map_err(|_| ConfigError::new(format!("invalid auth descriptor: {v}")))?;
                    if fd < 3 {
                        return Err(ConfigError::new("auth descriptor must be >= 3"));
                    }
                    opts.auth_fd = Some(fd);
                }
                other => {
                    return Err(ConfigError::new(format!("unknown argument: {other}")));
                }
            }
        }
        if opts.session_mode && opts.session_fd.is_none() {
            return Err(ConfigError::new("--session requires --fd <N>"));
        }
        if opts.session_fd.is_some() && opts.session_fd == opts.auth_fd {
            return Err(ConfigError::new(
                "--fd and --auth-fd must be distinct descriptors",
            ));
        }
        #[cfg(not(target_os = "none"))]
        if opts.no_switch_user
            && (fe_ulib::process::getuid() == 0 || fe_ulib::process::getruid() == 0)
            && is_system_root(&opts.root_dir)
        {
            return Err(ConfigError::new(
                "--no-switch-user is refused as root on /; specify a non-root --root test directory",
            ));
        }
        Ok(opts)
    }

    /// Apply CLI overrides onto a loaded `SshdConfig`.
    pub fn apply_to(&self, cfg: &mut SshdConfig) -> Result<(), ConfigError> {
        if let Some(port) = self.port_override {
            cfg.port = port;
        }
        if let Some(ip) = self.listen_override {
            cfg.listen_address = ip;
        }
        if let Some(ref key) = self.host_key_override {
            cfg.host_key = key.clone();
        }
        if let Some(ref sftp) = self.sftp_server_override {
            cfg.sftp_server = sftp.clone();
        }
        cfg.validate()
    }
}

fn next_val<I, S>(flag: &str, iter: &mut I) -> Result<String, ConfigError>
where
    I: Iterator<Item = S>,
    S: AsRef<str>,
{
    iter.next()
        .map(|s| s.as_ref().to_string())
        .ok_or_else(|| ConfigError::new(format!("missing value for {flag}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_specification() {
        let cfg = SshdConfig::default();
        assert_eq!(cfg.port, 22);
        assert_eq!(cfg.listen_address, Ipv4Addr::UNSPECIFIED);
        assert_eq!(cfg.host_key, "/etc/ssh/host_ed25519");
        assert!(cfg.password_auth);
        assert!(cfg.publickey_auth);
        assert_eq!(cfg.max_startups, 10);
        assert_eq!(cfg.max_startups_per_addr, 3);
        assert_eq!(cfg.login_grace_time, 60);
        assert_eq!(cfg.max_auth_tries, 6);
        assert!(cfg.user_allowed("alice"));
        assert!(!cfg.user_allowed("root"));
    }

    #[test]
    fn parses_full_valid_config() {
        let text = "\
# Ferrite sshd config
port = 2222
address = 127.0.0.1
host_key = /tmp/host_ed25519
password_login = no
publickey_auth = yes
permit_root_login = no
allowed_users = alice, bob
allow_forwarding = yes
gateway_ports = no
max_startups = 8
max_startups_per_addr = 2
max_connections = 32
login_grace_time = 45
max_auth_tries = 4
max_channels = 8
channel_window = 262144
client_alive_interval = 30
client_alive_count_max = 5
idle_timeout = 300
rekey_bytes = 1048576
rekey_seconds = 1800
banner = Welcome to Ferrite
sftp_server = /bin/sftp-server
";
        let cfg = SshdConfig::parse(text).expect("valid config");
        assert_eq!(cfg.port, 2222);
        assert_eq!(cfg.listen_address, Ipv4Addr::LOCALHOST);
        assert!(!cfg.password_auth);
        assert!(cfg.publickey_auth);
        assert_eq!(cfg.allowed_users, vec!["alice", "bob"]);
        assert_eq!(cfg.max_startups, 8);
        assert_eq!(cfg.max_startups_per_addr, 2);
        assert_eq!(cfg.idle_timeout, 300);
        assert_eq!(cfg.banner.as_deref(), Some("Welcome to Ferrite\n"));
        assert!(cfg.user_allowed("alice"));
        assert!(cfg.user_allowed("bob"));
        assert!(!cfg.user_allowed("charlie"));
        assert!(!cfg.user_allowed("root"));
    }

    #[test]
    fn refuses_root_login_and_invalid_options() {
        assert!(SshdConfig::parse("permit_root_login = yes\n").is_err());
        assert!(SshdConfig::parse("allowed_users = alice root\n").is_err());
        assert!(SshdConfig::parse("port = 0\n").is_err());
        assert!(SshdConfig::parse("address = not-an-ip\n").is_err());
        assert!(SshdConfig::parse("password_auth = no\npublickey_auth = no\n").is_err());
        assert!(SshdConfig::parse("max_startups = 2\nmax_startups_per_addr = 5\n").is_err());
        assert!(SshdConfig::parse("unknown_key = 1\n").is_err());
        assert!(SshdConfig::parse("[section]\nport = 22\n").is_err());
    }

    #[test]
    fn parses_cli_options() {
        let opts = RuntimeOptions::parse([
            "--config",
            "/tmp/c.conf",
            "--port",
            "0",
            "--listen",
            "127.0.0.1",
            "--root",
            "/tmp/root",
            "--no-switch-user",
            "--port-file",
            "/tmp/port",
        ])
        .expect("valid cli");
        assert_eq!(opts.config_path, "/tmp/c.conf");
        assert!(opts.config_explicit);
        assert_eq!(opts.port_override, Some(0));
        assert_eq!(opts.listen_override, Some(Ipv4Addr::LOCALHOST));
        assert!(opts.no_switch_user);

        let mut cfg = SshdConfig::default();
        opts.apply_to(&mut cfg).expect("apply");
        assert_eq!(cfg.port, 0);
        assert_eq!(cfg.listen_address, Ipv4Addr::LOCALHOST);

        assert!(RuntimeOptions::parse(["--session"]).is_err());
        assert!(RuntimeOptions::parse(["--session", "--fd", "2"]).is_err());
        let sess = RuntimeOptions::parse(["--session", "--fd", "3", "--auth-fd", "4"]).unwrap();
        assert!(sess.session_mode);
        assert_eq!(sess.session_fd, Some(3));
        assert_eq!(sess.auth_fd, Some(4));
    }

    #[test]
    fn ignores_fe_sshd_env_vars_and_refuses_no_switch_user_on_system_root() {
        // SAFETY: unit test cleans up env vars before returning.
        fe_ulib::env::set_var("FE_SSHD_NO_SWITCH_USER", "1");
        fe_ulib::env::set_var("FE_SSHD_ROOT", "/tmp/evil-root");
        fe_ulib::env::set_var("FE_SSHD_SFTP_SERVER", "/tmp/evil-sftp");
        fe_ulib::env::set_var("FE_SSHD_NO_AUTH_DELAY", "1");
        let parsed = RuntimeOptions::parse::<[&str; 0], _>([]);
        fe_ulib::env::remove_var("FE_SSHD_NO_SWITCH_USER");
        fe_ulib::env::remove_var("FE_SSHD_ROOT");
        fe_ulib::env::remove_var("FE_SSHD_SFTP_SERVER");
        fe_ulib::env::remove_var("FE_SSHD_NO_AUTH_DELAY");

        let opts = parsed.expect("empty args must parse");
        assert!(
            !opts.no_switch_user,
            "FE_SSHD_NO_SWITCH_USER must be ignored"
        );
        assert_eq!(opts.root_dir, "/", "FE_SSHD_ROOT must be ignored");
        assert!(
            opts.sftp_server_override.is_none(),
            "FE_SSHD_SFTP_SERVER must be ignored"
        );
        assert!(!opts.no_auth_delay, "FE_SSHD_NO_AUTH_DELAY must be ignored");

        if fe_ulib::process::getuid() == 0 || fe_ulib::process::getruid() == 0 {
            assert!(
                RuntimeOptions::parse(["--no-switch-user"]).is_err(),
                "root must refuse --no-switch-user on /"
            );
            assert!(
                RuntimeOptions::parse(["--no-switch-user", "--root", "/"]).is_err(),
                "root must refuse --no-switch-user on explicit /"
            );
            assert!(
                RuntimeOptions::parse(["--no-switch-user", "--root", "/tmp/.."]).is_err(),
                "root must refuse --no-switch-user when --root normalizes to /"
            );
        }
    }

    #[test]
    fn rejects_colliding_fds_and_invalid_cli_paths_in_validate() {
        assert!(
            RuntimeOptions::parse(["--session", "--fd", "3", "--auth-fd", "3"]).is_err(),
            "duplicate --fd and --auth-fd must be rejected"
        );
        let opts = RuntimeOptions::parse(["--host-key", ""]).unwrap();
        let mut cfg = SshdConfig::default();
        assert!(
            opts.apply_to(&mut cfg).is_err(),
            "empty --host-key must fail validate()"
        );
        let opts2 = RuntimeOptions::parse(["--sftp-server", ""]).unwrap();
        let mut cfg2 = SshdConfig::default();
        assert!(
            opts2.apply_to(&mut cfg2).is_err(),
            "empty --sftp-server must fail validate()"
        );
        let bad_nul = SshdConfig {
            host_key: String::from("/etc/ssh/\0key"),
            ..Default::default()
        };
        assert!(bad_nul.validate().is_err());
        let bad_sftp_nul = SshdConfig {
            sftp_server: String::from("/bin/sftp\0"),
            ..Default::default()
        };
        assert!(bad_sftp_nul.validate().is_err());
    }
}
